//! Behaviour tests for the Deluge download client, against a mock deluge-web.
//!
//! Nothing here talks to a real client. The mock keeps just enough state to be logged in to and
//! attached to a daemon, because most of what can go wrong here is in that handshake.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use um_clients::download::{
    AddTorrentPayload, DelugeClient, DownloadClient, DownloadError, TorrentFilter, TorrentState,
    TorrentStatus,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// How the mock answers one method: a result, or an error message.
type Answer = Result<Value, &'static str>;

#[derive(Default)]
struct State {
    /// The only cookie accepted. Changes at each login.
    session: Option<String>,
    logins: usize,
    attached: bool,
    hosts: Vec<Value>,
    /// Answers for everything that is not the handshake. The last one repeats.
    answers: HashMap<&'static str, Vec<Answer>>,
    calls: Vec<(String, Value)>,
}

#[derive(Clone)]
struct Deluge(Arc<Mutex<State>>);

impl Deluge {
    async fn start(answers: &[(&'static str, Vec<Answer>)]) -> (MockServer, Self) {
        let deluge = Self(Arc::new(Mutex::new(State {
            hosts: vec![json!(["host-id", "127.0.0.1", 58846, "Online"])],
            answers: answers.iter().cloned().collect(),
            ..State::default()
        })));
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/json"))
            .respond_with(deluge.clone())
            .mount(&server)
            .await;
        (server, deluge)
    }

    fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.0.lock().unwrap())
    }

    fn methods(&self) -> Vec<String> {
        self.with(|state| state.calls.iter().map(|(name, _)| name.clone()).collect())
    }

    /// The parameters of every call to one method.
    fn params(&self, name: &str) -> Vec<Value> {
        self.with(|state| {
            state
                .calls
                .iter()
                .filter(|(called, _)| called == name)
                .map(|(_, params)| params.clone())
                .collect()
        })
    }
}

impl Respond for Deluge {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = request.body_json().expect("a JSON body");
        assert_eq!(body["id"], 1);
        let name = body["method"].as_str().unwrap().to_string();
        let params = body["params"].clone();
        let cookie = request
            .headers
            .get("cookie")
            .map(|value| value.to_str().unwrap().to_string());

        let mut state = self.0.lock().unwrap();
        state.calls.push((name.clone(), params.clone()));
        let signed_in = cookie.is_some() && cookie == state.session;
        let mut response = ResponseTemplate::new(200);
        let answer: Answer = match name.as_str() {
            "auth.login" if params == json!(["secret"]) => {
                state.logins += 1;
                let session = format!("_session_id=s{}", state.logins);
                response = response.insert_header(
                    "set-cookie",
                    format!("{session}; Expires=Thu, 24 Dec 2026 00:00:00 GMT; Path=/json")
                        .as_str(),
                );
                state.session = Some(session);
                Ok(json!(true))
            }
            "auth.login" => Ok(json!(false)),
            "auth.check_session" => Ok(json!(signed_in)),
            _ if !signed_in => Err("Not authenticated"),
            "web.connected" => Ok(json!(state.attached)),
            "web.get_hosts" => Ok(json!(state.hosts)),
            "web.connect" => {
                state.attached = true;
                Ok(json!(["core.add_torrent_magnet"]))
            }
            _ => {
                let answers = state
                    .answers
                    .get_mut(name.as_str())
                    .unwrap_or_else(|| panic!("unexpected call to {name}"));
                if answers.len() > 1 {
                    answers.remove(0)
                } else {
                    answers[0].clone()
                }
            }
        };
        response.set_body_json(match answer {
            Ok(result) => json!({ "id": 1, "result": result, "error": null }),
            Err(message) => {
                json!({ "id": 1, "result": null, "error": { "message": message, "code": 2 } })
            }
        })
    }
}

fn client(server: &MockServer) -> DelugeClient {
    client_with(server, "secret")
}

fn client_with(server: &MockServer, password: &str) -> DelugeClient {
    DelugeClient::new(
        format!("{}/", server.uri()),
        Some(password.to_string()),
        reqwest::Client::new(),
    )
}

fn hashes(list: &[&str]) -> Vec<String> {
    list.iter().map(|hash| hash.to_string()).collect()
}

fn magnet() -> AddTorrentPayload {
    AddTorrentPayload {
        urls: Some("magnet:?xt=urn:btih:aa".to_string()),
        category: Some("tv".to_string()),
        ..AddTorrentPayload::default()
    }
}

#[tokio::test]
async fn the_first_call_logs_in_and_attaches_and_later_ones_only_check() {
    let (server, deluge) = Deluge::start(&[("core.pause_torrent", vec![Ok(Value::Null)])]).await;
    let client = client(&server);
    client.pause_torrents(&hashes(&["AA"])).await.unwrap();
    assert_eq!(
        deluge.methods(),
        [
            "auth.login",
            "web.connected",
            "web.get_hosts",
            "web.connect",
            "core.pause_torrent"
        ]
    );
    assert_eq!(deluge.params("web.connect"), [json!(["host-id"])]);

    deluge.with(|state| state.calls.clear());
    client.pause_torrents(&hashes(&["AA"])).await.unwrap();
    assert_eq!(
        deluge.methods(),
        ["auth.check_session", "web.connected", "core.pause_torrent"]
    );
}

#[tokio::test]
async fn a_wrong_password_is_a_login_error() {
    let (server, deluge) = Deluge::start(&[]).await;
    let err = client_with(&server, "wrong")
        .torrents(&TorrentFilter::default())
        .await
        .unwrap_err();
    assert!(matches!(err, DownloadError::Login(_)), "{err}");
    assert_eq!(deluge.methods(), ["auth.login"]);
}

#[tokio::test]
async fn no_daemon_to_attach_to_is_an_error() {
    let (server, deluge) = Deluge::start(&[]).await;
    deluge.with(|state| state.hosts.clear());
    let err = client(&server)
        .torrents(&TorrentFilter::default())
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("no daemon hosts available"),
        "{err}"
    );
}

#[tokio::test]
async fn an_expired_session_is_logged_in_again() {
    let (server, deluge) = Deluge::start(&[("core.resume_torrent", vec![Ok(Value::Null)])]).await;
    let client = client(&server);
    client.resume_torrents(&hashes(&["aa"])).await.unwrap();
    deluge.with(|state| state.session = None);
    client.resume_torrents(&hashes(&["aa"])).await.unwrap();
    assert_eq!(deluge.with(|state| state.logins), 2);
}

#[tokio::test]
async fn a_call_that_fails_for_a_session_reason_is_retried_once_from_a_new_login() {
    let (server, deluge) = Deluge::start(&[(
        "core.pause_torrent",
        vec![Err("Not connected to a daemon"), Ok(Value::Null)],
    )])
    .await;
    client(&server)
        .pause_torrents(&hashes(&["aa"]))
        .await
        .unwrap();
    assert_eq!(deluge.with(|state| state.logins), 2);
    assert_eq!(deluge.params("core.pause_torrent").len(), 2);

    let (server, deluge) =
        Deluge::start(&[("core.pause_torrent", vec![Err("Not connected to a daemon")])]).await;
    let err = client(&server)
        .pause_torrents(&hashes(&["aa"]))
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Deluge core.pause_torrent: Not connected to a daemon"
    );
    assert_eq!(deluge.params("core.pause_torrent").len(), 2);
}

#[tokio::test]
async fn any_other_failure_is_not_retried() {
    let (server, deluge) =
        Deluge::start(&[("core.pause_torrent", vec![Err("Unknown method")])]).await;
    let err = client(&server)
        .pause_torrents(&hashes(&["aa"]))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "Deluge core.pause_torrent: Unknown method");
    assert_eq!(deluge.params("core.pause_torrent").len(), 1);
}

#[tokio::test]
async fn an_http_failure_names_the_method_and_the_status() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;
    let err = client(&server)
        .torrents(&TorrentFilter::default())
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "Deluge auth.login: 502");
}

#[tokio::test]
async fn a_listing_is_normalised_and_filtered() {
    let (server, deluge) = Deluge::start(&[(
        "web.update_ui",
        vec![Ok(json!({ "connected": true, "torrents": {
            "AABB": { "name": "A Release", "state": "Downloading", "progress": 50.0,
                      "download_payload_rate": 2048, "upload_payload_rate": 10,
                      "total_size": 5_000_000_000_i64, "total_done": 2_500_000_000_i64,
                      "eta": 60, "save_path": "/srv/media", "time_added": 1_755_000_000.75,
                      "label": "tv" },
            "bb": { "state": "Seeding", "progress": 100.0, "eta": 0 },
            "cc": { "state": "Paused" },
            "dd": { "state": "Moving" },
            "ee": { "state": "Allocating" },
            "ff": { "state": "Error" },
            "gg": { "state": "Something new" },
        } }))],
    )])
    .await;
    let client = client(&server);

    let torrents = client.torrents(&TorrentFilter::default()).await.unwrap();
    let first = &torrents[0];
    assert_eq!(first.hash, "aabb");
    assert_eq!(first.name, "A Release");
    assert_eq!(first.progress, 0.5);
    assert_eq!((first.dlspeed, first.upspeed), (2048, 10));
    assert_eq!(
        (first.size, first.downloaded),
        (5_000_000_000, 2_500_000_000)
    );
    assert_eq!(first.eta, 60);
    assert_eq!(first.category, "tv");
    assert_eq!(first.save_path, "/srv/media");
    assert_eq!(first.added_on, 1_755_000_000);
    assert_eq!(torrents[1].eta, -1, "0 is not a time left");
    let states: Vec<TorrentState> = torrents.iter().map(|torrent| torrent.state).collect();
    assert_eq!(
        states,
        [
            TorrentState::Downloading,
            TorrentState::Uploading,
            TorrentState::Paused,
            TorrentState::Checking,
            TorrentState::Checking,
            TorrentState::Error,
            TorrentState::Unknown,
        ]
    );

    for (status, expected) in [
        (TorrentStatus::Downloading, "aabb"),
        (TorrentStatus::Completed, "bb"),
        (TorrentStatus::Active, "aabb"),
        (TorrentStatus::Paused, "cc"),
        (TorrentStatus::Stopped, "cc"),
    ] {
        let listed = client
            .torrents(&TorrentFilter {
                status,
                ..TorrentFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(listed.len(), 1, "{status:?}");
        assert_eq!(listed[0].hash, expected, "{status:?}");
    }

    let asked = &deluge.params("web.update_ui")[0];
    assert_eq!(asked[0].as_array().unwrap().len(), 11);
    assert_eq!(asked[1], json!({}));
}

#[tokio::test]
async fn a_poll_is_a_full_snapshot_with_the_totals() {
    let (server, _) = Deluge::start(&[
        (
            "web.update_ui",
            vec![Ok(json!({
                "torrents": { "aa": { "name": "A" } },
                "stats": { "download_rate": 1.5, "upload_rate": 2 },
            }))],
        ),
        ("core.get_free_space", vec![Ok(json!(5))]),
        (
            "core.get_session_status",
            vec![Ok(json!({ "total_download": 3, "total_upload": 4 }))],
        ),
    ])
    .await;
    let result = client(&server).poll_maindata(9).await.unwrap();
    assert!(result.is_full_update);
    assert_eq!(result.rid, 0);
    assert_eq!(result.torrents["aa"].name.as_deref(), Some("A"));
    let state = result.server_state;
    assert_eq!(
        [
            state.dl_speed,
            state.up_speed,
            state.dl_total,
            state.up_total,
            state.free_space
        ],
        [Some(1), Some(2), Some(3), Some(4), Some(5)]
    );
}

#[tokio::test]
async fn unreadable_totals_do_not_cost_the_speeds() {
    let (server, _) = Deluge::start(&[
        (
            "web.update_ui",
            vec![Ok(json!({ "stats": { "download_rate": 7 } }))],
        ),
        ("core.get_free_space", vec![Err("no")]),
        ("core.get_session_status", vec![Err("no")]),
    ])
    .await;
    let info = client(&server).transfer_info().await.unwrap();
    assert_eq!((info.dl_speed, info.free_space, info.dl_total), (7, 0, 0));
}

#[tokio::test]
async fn magnets_and_urls_are_added_by_different_methods() {
    let (server, deluge) = Deluge::start(&[
        ("core.add_torrent_magnet", vec![Ok(json!("aa"))]),
        ("core.add_torrent_url", vec![Ok(json!("bb"))]),
    ])
    .await;
    let client = client(&server);
    client.add_torrent(&magnet()).await.unwrap();
    client
        .add_torrent(&AddTorrentPayload {
            urls: Some("https://example.com/a.torrent".to_string()),
            save_path: Some("/srv/x".to_string()),
            paused: Some(true),
            ..AddTorrentPayload::default()
        })
        .await
        .unwrap();
    assert_eq!(
        deluge.params("core.add_torrent_magnet"),
        [json!(["magnet:?xt=urn:btih:aa", {}])]
    );
    assert_eq!(
        deluge.params("core.add_torrent_url"),
        [json!(["https://example.com/a.torrent",
                { "download_location": "/srv/x", "add_paused": true }])]
    );
}

#[tokio::test]
async fn a_duplicate_add_is_not_an_error_but_a_refused_one_is() {
    for (message, accepted) in [
        ("Torrent already in session (aa).", true),
        ("Unable to add magnet", false),
    ] {
        let (server, _) = Deluge::start(&[("core.add_torrent_magnet", vec![Err(message)])]).await;
        let added = client(&server).add_torrent(&magnet()).await;
        assert_eq!(added.is_ok(), accepted, "{message}");
    }
}

#[tokio::test]
async fn one_failed_delete_does_not_stop_the_rest() {
    let (server, deluge) = Deluge::start(&[(
        "core.remove_torrent",
        vec![Err("Torrent aa not found"), Ok(json!(true))],
    )])
    .await;
    client(&server)
        .delete_torrents(&hashes(&["AA", "BB"]), true)
        .await
        .expect("failures are logged");
    assert_eq!(
        deluge.params("core.remove_torrent"),
        [json!(["aa", true]), json!(["bb", true])]
    );
}

#[tokio::test]
async fn nothing_to_do_sends_nothing() {
    let (server, deluge) = Deluge::start(&[]).await;
    let client = client(&server);
    client.delete_torrents(&[], true).await.unwrap();
    client.pause_torrents(&[]).await.unwrap();
    client.resume_torrents(&[]).await.unwrap();
    client
        .add_torrent(&AddTorrentPayload::default())
        .await
        .unwrap();
    assert!(deluge.methods().is_empty());
}
