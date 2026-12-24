//! Which client the environment selects, and which calls go to UMT whatever it selects.
//!
//! Every variable is handed in rather than set on the process, so these can run in parallel.

use serde_json::json;
use um_clients::download::{
    AddTorrentPayload, ConfiguredClient, DownloadClient, DownloadError, TorrentDetail,
    TorrentFilter,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn configured(vars: &[(&str, &str)]) -> Option<ConfiguredClient> {
    ConfiguredClient::from_vars(
        |key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.to_string())
        },
        reqwest::Client::new(),
    )
}

/// A server that answers as UMT, Transmission and Deluge at once; the paths requested say which
/// one it was taken for.
async fn server() -> MockServer {
    let server = MockServer::start().await;
    for (at, response) in [
        (
            "/api/v2/auth/login",
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=x; path=/")
                .set_body_string("Ok."),
        ),
        (
            "/transmission/rpc",
            ResponseTemplate::new(200).set_body_json(json!({ "result": "success" })),
        ),
        (
            "/json",
            ResponseTemplate::new(200).set_body_json(json!({ "result": true, "error": null })),
        ),
        (
            "/api/v2/torrents/add",
            ResponseTemplate::new(200).set_body_string("Ok."),
        ),
        (
            "/api/v2/torrents/setLocation",
            ResponseTemplate::new(200).set_body_string(""),
        ),
        (
            "/api/v2/torrents/bottomPrio",
            ResponseTemplate::new(200).set_body_string(""),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(at))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{ "hash": "from-umt", "state": "stalledDL" }])),
        )
        .mount(&server)
        .await;
    server
}

async fn paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| request.url.path().to_string())
        .collect()
}

async fn add(client: &ConfiguredClient) -> Result<(), DownloadError> {
    client
        .add_torrent(&AddTorrentPayload {
            urls: Some("magnet:?x".to_string()),
            ..AddTorrentPayload::default()
        })
        .await
}

#[tokio::test]
async fn umt_is_the_default_and_needs_an_address() {
    assert!(configured(&[]).is_none());
    assert!(configured(&[("UMT_URL", " ")]).is_none());
    assert!(configured(&[("DOWNLOAD_CLIENT", "umt")]).is_none());

    let server = server().await;
    let client = configured(&[("UMT_URL", &server.uri())]).expect("configured");
    assert!(client.is_umt());
    add(&client).await.unwrap();
    assert_eq!(
        paths(&server).await,
        ["/api/v2/auth/login", "/api/v2/torrents/add"]
    );
}

#[tokio::test]
async fn the_other_clients_need_no_address_and_fall_back_to_the_umt_one() {
    for (kind, url_key, endpoint) in [
        ("transmission", "TRANSMISSION_URL", "/transmission/rpc"),
        ("deluge", "DELUGE_URL", "/json"),
    ] {
        let bare = configured(&[("DOWNLOAD_CLIENT", kind)]).expect("has a default address");
        assert!(!bare.is_umt());

        let (own, umt) = (server().await, server().await);
        let client = configured(&[
            ("DOWNLOAD_CLIENT", kind),
            (url_key, &own.uri()),
            ("UMT_URL", &umt.uri()),
        ])
        .unwrap();
        add(&client).await.unwrap();
        assert!(paths(&own).await.iter().all(|path| path == endpoint));
        assert!(paths(&umt).await.is_empty(), "{kind} has its own address");

        let client = configured(&[("DOWNLOAD_CLIENT", kind), ("UMT_URL", &umt.uri())]).unwrap();
        add(&client).await.unwrap();
        assert!(paths(&umt).await.iter().all(|path| path == endpoint));
        assert!(!paths(&umt).await.is_empty(), "{kind} fell back");
    }
}

/// The variables fall back only when unset, so an empty username turns the login off.
#[tokio::test]
async fn credentials_fall_back_only_when_unset() {
    let server = server().await;
    let uri = server.uri();
    let base = [
        ("DOWNLOAD_CLIENT", "transmission"),
        ("UMT_URL", uri.as_str()),
        ("UMT_USERNAME", "admin"),
        ("UMT_PASSWORD", "secret"),
    ];
    for (extra, expected) in [
        (None, Some("Basic YWRtaW46c2VjcmV0")),
        (
            Some(("TRANSMISSION_USERNAME", "joe")),
            Some("Basic am9lOnNlY3JldA=="),
        ),
        (Some(("TRANSMISSION_USERNAME", "")), None),
    ] {
        let vars: Vec<_> = base.into_iter().chain(extra).collect();
        add(&configured(&vars).unwrap()).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let sent = requests.last().unwrap().headers.get("authorization");
        assert_eq!(
            sent.map(|value| value.to_str().unwrap()),
            expected,
            "{extra:?}"
        );
    }
}

#[tokio::test]
async fn the_detailed_listing_and_moves_go_to_umt_whichever_client_is_selected() {
    let (own, umt) = (server().await, server().await);
    let client = configured(&[
        ("DOWNLOAD_CLIENT", "transmission"),
        ("TRANSMISSION_URL", &own.uri()),
        ("UMT_URL", &umt.uri()),
    ])
    .unwrap();
    let hashes = ["aa".to_string()];

    let detailed = client.detailed_torrents().await.unwrap();
    assert_eq!(detailed[0].hash, "from-umt");
    client.set_location(&hashes, "/srv/media").await.unwrap();
    client.queue_last(&hashes).await.unwrap();
    assert!(paths(&own).await.is_empty());

    // The listing the UI shape is made from, and the deletes, are the selected client's.
    let before = paths(&umt).await.len();
    assert!(client
        .torrents(&TorrentFilter::default())
        .await
        .unwrap()
        .is_empty());
    client.delete_torrents(&hashes, false).await.unwrap();
    assert_eq!(paths(&own).await.len(), 2);
    assert_eq!(paths(&umt).await.len(), before);
}

#[tokio::test]
async fn an_unknown_client_fails_where_it_is_used_and_says_so() {
    let umt = server().await;
    let client = configured(&[("DOWNLOAD_CLIENT", "rtorrent"), ("UMT_URL", &umt.uri())])
        .expect("not refused at startup");
    assert!(client.selected().is_err());
    let err = add(&client).await.unwrap_err();
    assert_eq!(err.to_string(), "Unknown download client type: rtorrent");
    // What never went through the selection still works.
    assert_eq!(client.detailed_torrents().await.unwrap().len(), 1);
}
