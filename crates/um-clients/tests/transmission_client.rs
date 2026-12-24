//! Behaviour tests for the Transmission download client, against a mock server.
//!
//! Nothing here talks to a real client. The write paths are asserted by what they send.

use serde_json::{json, Value};
use um_clients::download::{
    AddTorrentPayload, DownloadClient, DownloadError, TorrentFilter, TorrentState, TorrentStatus,
    TransmissionClient,
};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn client(server: &MockServer) -> TransmissionClient {
    TransmissionClient::new(
        // A trailing slash on the configured URL must not double up in the path.
        format!("{}/", server.uri()),
        None,
        None,
        reqwest::Client::new(),
    )
}

/// Answer one RPC method with these `arguments`.
async fn answer(server: &MockServer, rpc: &str, arguments: Value) {
    reply(
        server,
        rpc,
        ResponseTemplate::new(200)
            .set_body_json(json!({ "result": "success", "arguments": arguments })),
    )
    .await;
}

async fn reply(server: &MockServer, rpc: &str, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(body_partial_json(json!({ "method": rpc })))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn sent(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("recording is on")
        .iter()
        .map(|request| request.body_json().expect("a JSON body"))
        .collect()
}

fn hashes(list: &[&str]) -> Vec<String> {
    list.iter().map(|hash| hash.to_string()).collect()
}

#[tokio::test]
async fn a_409_supplies_the_session_id_and_the_call_is_retried_with_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let id = request
                .headers
                .get("x-transmission-session-id")
                .expect("the header is always sent");
            if id == "current" {
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "result": "success", "arguments": { "torrents": [] } }))
            } else {
                assert_eq!(id, "", "nothing is known before the first answer");
                ResponseTemplate::new(409).insert_header("X-Transmission-Session-Id", "current")
            }
        })
        .mount(&server)
        .await;

    let client = client(&server);
    client.torrents(&TorrentFilter::default()).await.unwrap();
    client.torrents(&TorrentFilter::default()).await.unwrap();
    // Refused, retried, and then the id is remembered.
    assert_eq!(sent(&server).await.len(), 3);
}

#[tokio::test]
async fn a_second_409_is_an_error_and_not_a_loop() {
    let server = MockServer::start().await;
    reply(&server, "torrent-get", ResponseTemplate::new(409)).await;

    let err = client(&server)
        .torrents(&TorrentFilter::default())
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "Transmission torrent-get: 409");
    assert_eq!(sent(&server).await.len(), 2);
}

#[tokio::test]
async fn basic_auth_is_sent_only_with_a_username() {
    let server = MockServer::start().await;
    Mock::given(header("authorization", "Basic am9lOnNlY3JldA=="))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": "success" })))
        .mount(&server)
        .await;
    let with = |username: Option<&str>| {
        TransmissionClient::new(
            server.uri(),
            username.map(str::to_string),
            Some("secret".to_string()),
            reqwest::Client::new(),
        )
    };

    with(Some("joe"))
        .pause_torrents(&hashes(&["aa"]))
        .await
        .expect("the credentials match");
    for username in [None, Some("")] {
        assert!(with(username)
            .pause_torrents(&hashes(&["aa"]))
            .await
            .is_err());
    }
    let requests = server.received_requests().await.unwrap();
    assert!(requests[1..]
        .iter()
        .all(|request| !request.headers.contains_key("authorization")));
}

#[tokio::test]
async fn a_listing_is_normalised() {
    let server = MockServer::start().await;
    answer(
        &server,
        "torrent-get",
        json!({ "torrents": [
            { "hashString": "ABCDEF", "name": "A Release", "status": 4, "percentDone": 0.5,
              "rateDownload": 2048, "rateUpload": 10, "totalSize": 5_000_000_000_i64,
              "downloadedEver": 2_500_000_000_i64, "eta": 60, "downloadDir": "/srv/media",
              "addedDate": 1_755_000_000, "labels": ["tv"] },
            { "hashString": "bb", "eta": -2 },
        ] }),
    )
    .await;

    let torrents = client(&server)
        .torrents(&TorrentFilter::default())
        .await
        .unwrap();
    let first = &torrents[0];
    assert_eq!(first.hash, "abcdef");
    assert_eq!(first.name, "A Release");
    assert_eq!(first.state, TorrentState::Downloading);
    assert_eq!(first.progress, 0.5);
    assert_eq!((first.dlspeed, first.upspeed), (2048, 10));
    assert_eq!(
        (first.size, first.downloaded),
        (5_000_000_000, 2_500_000_000)
    );
    assert_eq!(first.eta, 60);
    assert_eq!(first.save_path, "/srv/media");
    assert_eq!(first.added_on, 1_755_000_000);
    assert_eq!(first.category, "", "labels are not a category");

    let bare = &torrents[1];
    assert_eq!(bare.state, TorrentState::Unknown);
    assert_eq!(bare.eta, -1, "-2 is unknown too");
    assert_eq!((bare.name.as_str(), bare.size), ("", 0));

    let asked = &sent(&server).await[0]["arguments"]["fields"];
    assert_eq!(asked.as_array().unwrap().len(), 11);
}

#[tokio::test]
async fn every_status_number_maps_to_its_state() {
    let server = MockServer::start().await;
    let torrents: Vec<Value> = (0..8)
        .map(|status| json!({ "hashString": status.to_string(), "status": status }))
        .collect();
    answer(&server, "torrent-get", json!({ "torrents": torrents })).await;

    let states: Vec<TorrentState> = client(&server)
        .torrents(&TorrentFilter::default())
        .await
        .unwrap()
        .into_iter()
        .map(|torrent| torrent.state)
        .collect();
    assert_eq!(
        states,
        [
            TorrentState::Paused,
            TorrentState::Queued,
            TorrentState::Checking,
            TorrentState::Queued,
            TorrentState::Downloading,
            TorrentState::Queued,
            TorrentState::Uploading,
            TorrentState::Unknown,
        ]
    );
}

#[tokio::test]
async fn the_status_filter_is_applied_here() {
    let server = MockServer::start().await;
    answer(
        &server,
        "torrent-get",
        json!({ "torrents": [
            { "hashString": "stopped", "status": 0, "percentDone": 0.2 },
            { "hashString": "moving", "status": 4, "percentDone": 0.2, "rateDownload": 5 },
            { "hashString": "stuck", "status": 4, "percentDone": 0.2 },
            { "hashString": "seeding", "status": 6, "percentDone": 1, "rateUpload": 5 },
        ] }),
    )
    .await;
    let client = client(&server);

    for (status, expected) in [
        (
            TorrentStatus::All,
            vec!["stopped", "moving", "stuck", "seeding"],
        ),
        (TorrentStatus::Downloading, vec!["moving", "stuck"]),
        (TorrentStatus::Completed, vec!["seeding"]),
        (TorrentStatus::Active, vec!["moving", "seeding"]),
        (TorrentStatus::Paused, vec!["stopped"]),
        (TorrentStatus::Stopped, vec!["stopped"]),
    ] {
        let listed: Vec<String> = client
            .torrents(&TorrentFilter {
                status,
                ..TorrentFilter::default()
            })
            .await
            .unwrap()
            .into_iter()
            .map(|torrent| torrent.hash)
            .collect();
        assert_eq!(listed, expected, "{status:?}");
    }
}

#[tokio::test]
async fn a_poll_is_always_a_full_snapshot() {
    let server = MockServer::start().await;
    answer(
        &server,
        "torrent-get",
        json!({ "torrents": [{ "hashString": "AA", "name": "A", "status": 6 }] }),
    )
    .await;
    answer(
        &server,
        "session-stats",
        json!({ "downloadSpeed": 1, "uploadSpeed": 2,
                "cumulative-stats": { "downloadedBytes": 3, "uploadedBytes": 4 } }),
    )
    .await;
    answer(
        &server,
        "session-get",
        json!({ "download-dir-free-space": 5 }),
    )
    .await;

    let result = client(&server).poll_maindata(41).await.unwrap();
    assert!(result.is_full_update);
    assert_eq!(result.rid, 0);
    assert!(result.removed.is_empty());
    assert_eq!(result.torrents["aa"].name.as_deref(), Some("A"));
    assert_eq!(result.torrents["aa"].state, Some(TorrentState::Uploading));
    let server_state = result.server_state;
    assert_eq!(
        [
            server_state.dl_speed,
            server_state.up_speed,
            server_state.dl_total,
            server_state.up_total,
            server_state.free_space
        ],
        [Some(1), Some(2), Some(3), Some(4), Some(5)]
    );
}

#[tokio::test]
async fn unreadable_free_space_does_not_cost_the_speeds() {
    let server = MockServer::start().await;
    answer(&server, "session-stats", json!({ "downloadSpeed": 7 })).await;
    reply(&server, "session-get", ResponseTemplate::new(500)).await;

    let info = client(&server).transfer_info().await.unwrap();
    assert_eq!((info.dl_speed, info.free_space, info.dl_total), (7, 0, 0));
}

#[tokio::test]
async fn an_add_sends_only_what_was_given() {
    let server = MockServer::start().await;
    answer(&server, "torrent-add", json!({})).await;
    let client = client(&server);

    client
        .add_torrent(&AddTorrentPayload {
            urls: Some("magnet:?xt=urn:btih:aa".to_string()),
            category: Some("tv".to_string()),
            ..AddTorrentPayload::default()
        })
        .await
        .unwrap();
    client
        .add_torrent(&AddTorrentPayload {
            urls: Some("https://example.com/a.torrent".to_string()),
            save_path: Some("/srv/x".to_string()),
            paused: Some(false),
            ..AddTorrentPayload::default()
        })
        .await
        .unwrap();

    let sent = sent(&server).await;
    assert_eq!(
        sent[0]["arguments"],
        json!({ "filename": "magnet:?xt=urn:btih:aa" })
    );
    assert_eq!(
        sent[1]["arguments"],
        json!({ "filename": "https://example.com/a.torrent", "download-dir": "/srv/x",
                "paused": false })
    );
}

#[tokio::test]
async fn a_duplicate_add_is_not_an_error_but_a_refused_one_is() {
    for (result, accepted) in [
        ("Duplicate torrent", true),
        ("invalid or corrupt torrent", false),
    ] {
        let server = MockServer::start().await;
        reply(
            &server,
            "torrent-add",
            ResponseTemplate::new(200).set_body_json(json!({ "result": result })),
        )
        .await;
        let added = client(&server)
            .add_torrent(&AddTorrentPayload {
                urls: Some("magnet:?x".to_string()),
                ..AddTorrentPayload::default()
            })
            .await;
        assert_eq!(added.is_ok(), accepted, "{result}");
        if let Err(err) = added {
            assert_eq!(
                err.to_string(),
                "Transmission torrent-add: invalid or corrupt torrent"
            );
        }
    }
}

#[tokio::test]
async fn delete_pause_and_resume_name_their_torrents_in_lowercase() {
    let server = MockServer::start().await;
    for rpc in ["torrent-remove", "torrent-stop", "torrent-start"] {
        answer(&server, rpc, json!({})).await;
    }
    let client = client(&server);
    let list = hashes(&["AA", "bb"]);
    client.delete_torrents(&list, true).await.unwrap();
    client.pause_torrents(&list).await.unwrap();
    client.resume_torrents(&list).await.unwrap();

    assert_eq!(
        sent(&server).await,
        [
            json!({ "method": "torrent-remove",
                    "arguments": { "ids": ["aa", "bb"], "delete-local-data": true } }),
            json!({ "method": "torrent-stop", "arguments": { "ids": ["aa", "bb"] } }),
            json!({ "method": "torrent-start", "arguments": { "ids": ["aa", "bb"] } }),
        ]
    );
}

/// Transmission reads a request that names no torrents as meaning every torrent.
#[tokio::test]
async fn an_empty_list_sends_nothing() {
    let server = MockServer::start().await;
    let client = client(&server);
    client.delete_torrents(&[], true).await.unwrap();
    client.pause_torrents(&[]).await.unwrap();
    client.resume_torrents(&[]).await.unwrap();
    assert!(sent(&server).await.is_empty());
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_decode_error() {
    let server = MockServer::start().await;
    reply(
        &server,
        "torrent-get",
        ResponseTemplate::new(200).set_body_string("<html>"),
    )
    .await;
    let err = client(&server)
        .torrents(&TorrentFilter::default())
        .await
        .unwrap_err();
    assert!(matches!(err, DownloadError::Decode(_)), "{err}");
}
