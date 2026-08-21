//! Behaviour tests for the UMT download client, against a mock server.
//!
//! These cover the things that are easy to get subtly wrong and impossible to see from a unit test
//! of the parsing: which cookie is picked up, when a session is reused, what happens on a 403, and
//! the two version differences between qBittorrent v4 and v5.
//!
//! Nothing here talks to a real client. The write paths (add, delete, pause, resume) are asserted
//! by what they *send*, since running them against the live client would move real torrents around.

use um_clients::download::{
    AddTorrentPayload, DownloadClient, DownloadError, TorrentDetail, TorrentFilter, TorrentState,
    TorrentStatus, UmtClient,
};
use wiremock::matchers::{body_string_contains, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const V5_COOKIE: &str = "QBT_SID_8080=abcdef123; HttpOnly; path=/";
const V4_COOKIE: &str = "SID=oldstyle456; HttpOnly; path=/";

async fn login_ok(server: &MockServer, cookie: &'static str) {
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", cookie)
                .set_body_string("Ok."),
        )
        .mount(server)
        .await;
}

fn client(server: &MockServer) -> UmtClient {
    UmtClient::new(
        // A trailing slash on the configured URL must not double up in every path.
        format!("{}/", server.uri()),
        Some("admin".to_string()),
        Some("secret".to_string()),
        reqwest::Client::new(),
    )
}

#[tokio::test]
async fn it_authenticates_and_sends_the_v5_session_cookie() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("filter", "all"))
        .and(header("cookie", "QBT_SID_8080=abcdef123"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"[{"hash":"aa","name":"A Release","state":"stalledUP","progress":1.0,
                 "dlspeed":0,"upspeed":1024,"size":100,"downloaded":100,"eta":8640000,
                 "category":"movies","save_path":"/srv/media","added_on":1755000000}]"#,
        ))
        .mount(&server)
        .await;

    let torrents = client(&server)
        .torrents(&TorrentFilter::default())
        .await
        .expect("listing");
    assert_eq!(torrents.len(), 1);
    assert_eq!(torrents[0].state, TorrentState::Stalled);
    assert_eq!(torrents[0].save_path, "/srv/media");
    assert_eq!(torrents[0].added_on, 1_755_000_000);
}

#[tokio::test]
async fn it_accepts_the_v4_cookie_name_too() {
    let server = MockServer::start().await;
    login_ok(&server, V4_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/transfer/info"))
        .and(header("cookie", "SID=oldstyle456"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"dl_info_speed":10,"ul_info_speed":20,"dl_info_data":30,"ul_info_data":40,
                "free_space_on_disk":50}"#,
        ))
        .mount(&server)
        .await;

    // Only the legacy `ul_` spellings are present here; they must not be lost.
    let info = client(&server)
        .transfer_info()
        .await
        .expect("transfer info");
    assert_eq!(info.up_speed, 20);
    assert_eq!(info.up_total, 40);
}

#[tokio::test]
async fn wrong_credentials_are_a_200_with_a_body_saying_so() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .mount(&server)
        .await;

    let err = client(&server)
        .transfer_info()
        .await
        .expect_err("a rejected login must not look like success");
    assert!(matches!(err, DownloadError::Login(_)), "got {err:?}");
}

#[tokio::test]
async fn it_logs_in_once_and_reuses_the_session() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/transfer/info"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&server)
        .await;

    let client = client(&server);
    for _ in 0..3 {
        client.transfer_info().await.expect("transfer info");
    }

    let logins = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|r: &&Request| r.url.path() == "/api/v2/auth/login")
        .count();
    assert_eq!(logins, 1, "the session should be cached across calls");
}

#[tokio::test]
async fn a_403_re_authenticates_once_and_retries() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    // The first call is rejected; the retry after re-login succeeds.
    Mock::given(method("GET"))
        .and(path("/api/v2/transfer/info"))
        .respond_with(ResponseTemplate::new(403))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/transfer/info"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"dl_info_speed":7}"#))
        .mount(&server)
        .await;

    let info = client(&server)
        .transfer_info()
        .await
        .expect("after re-auth");
    assert_eq!(info.dl_speed, 7);

    let logins = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|r: &&Request| r.url.path() == "/api/v2/auth/login")
        .count();
    assert_eq!(logins, 2, "exactly one re-login, not a storm");
}

#[tokio::test]
async fn a_persistent_403_gives_up_rather_than_looping() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/transfer/info"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;

    let err = client(&server)
        .transfer_info()
        .await
        .expect_err("still 403");
    assert!(
        matches!(err, DownloadError::Http { status: 403, .. }),
        "got {err:?}"
    );
    let logins = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|r: &&Request| r.url.path() == "/api/v2/auth/login")
        .count();
    assert_eq!(logins, 2, "one retry only");
}

#[tokio::test]
async fn a_duplicate_add_is_success_not_a_failure() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(409))
        .mount(&server)
        .await;

    // Several per-episode items resolving to one range pack produce exactly this: the first add
    // wins and the rest conflict. The content is downloading either way.
    client(&server)
        .add_torrent(&AddTorrentPayload {
            urls: Some("magnet:?xt=urn:btih:aa".to_string()),
            ..AddTorrentPayload::default()
        })
        .await
        .expect("a duplicate add is a no-op grab");
}

#[tokio::test]
async fn adding_sends_both_spellings_of_the_paused_flag() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains("stopped=true"))
        .and(body_string_contains("paused=true"))
        .and(body_string_contains("savepath=%2Fsrv%2Fmedia"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;

    client(&server)
        .add_torrent(&AddTorrentPayload {
            urls: Some("magnet:?xt=urn:btih:aa".to_string()),
            save_path: Some("/srv/media".to_string()),
            paused: Some(true),
            ..AddTorrentPayload::default()
        })
        .await
        .expect("add");
}

#[tokio::test]
async fn pause_and_resume_use_the_v5_endpoint_names() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    for endpoint in ["stop", "start"] {
        Mock::given(method("POST"))
            .and(path(format!("/api/v2/torrents/{endpoint}")))
            .and(body_string_contains("hashes=aa%7Cbb"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&server)
            .await;
    }

    let client = client(&server);
    let hashes = vec!["aa".to_string(), "bb".to_string()];
    client.pause_torrents(&hashes).await.expect("pause");
    client.resume_torrents(&hashes).await.expect("resume");
}

#[tokio::test]
async fn an_incremental_poll_reports_only_what_changed() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/sync/maindata"))
        .and(query_param("rid", "4"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"rid":5,"full_update":false,
                "torrents":{"aa":{"progress":0.5,"state":"downloading"}},
                "torrents_removed":["bb"],
                "server_state":{"dl_info_speed":900}}"#,
        ))
        .mount(&server)
        .await;

    let result = client(&server).poll_maindata(4).await.expect("maindata");
    assert_eq!(result.rid, 5);
    assert!(!result.is_full_update);
    assert_eq!(result.removed, ["bb"]);

    let delta = &result.torrents["aa"];
    assert_eq!(delta.progress, Some(0.5));
    assert_eq!(delta.state, Some(TorrentState::Downloading));
    // Fields the server left out stay absent, so a merge does not wipe them.
    assert_eq!(delta.name, None);
    assert_eq!(delta.size, None);
    assert_eq!(result.server_state.dl_speed, Some(900));
    assert_eq!(result.server_state.up_speed, None);
}

#[tokio::test]
async fn a_filter_is_passed_through_to_the_client() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("filter", "downloading"))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
        .mount(&server)
        .await;

    let torrents = client(&server)
        .torrents(&TorrentFilter {
            status: TorrentStatus::Downloading,
            ..TorrentFilter::default()
        })
        .await
        .expect("listing");
    assert!(torrents.is_empty());
}

#[tokio::test]
async fn the_detailed_listing_keeps_the_peer_counts_and_the_raw_state() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"[{"hash":"AA","name":"Stuck","state":"metaDL","progress":0.0,"added_on":1755000000,
                 "num_seeds":0,"num_leechs":0},
                {"hash":"bb","name":"Fine","state":"downloading","progress":0.4,
                 "added_on":1755000100,"num_seeds":12,"num_leechs":3}]"#,
        ))
        .mount(&server)
        .await;

    let torrents = client(&server).detailed_torrents().await.expect("listing");
    assert_eq!(torrents.len(), 2);
    // metaDL and downloading both normalise to Downloading; here they stay distinguishable.
    assert_eq!(torrents[0].state, "metaDL");
    assert_eq!(torrents[0].num_seeds, 0);
    assert_eq!(torrents[0].num_leechs, 0);
    assert_eq!(torrents[1].state, "downloading");
    assert_eq!(torrents[1].num_seeds, 12);
    // Case is left exactly as the client reported it; matching is the caller's job.
    assert_eq!(torrents[0].hash, "AA");
}

#[tokio::test]
async fn a_client_that_omits_the_peer_counts_reads_as_zero_not_as_a_failure() {
    let server = MockServer::start().await;
    login_ok(&server, V5_COOKIE).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"[{"hash":"cc","name":"Sparse","state":"stalledDL"}]"#),
        )
        .mount(&server)
        .await;

    let torrents = client(&server).detailed_torrents().await.expect("listing");
    assert_eq!(torrents[0].num_seeds, 0);
    assert_eq!(torrents[0].added_on, 0);
    assert_eq!(torrents[0].progress, 0.0);
}
