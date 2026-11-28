//! Manual torrent search, `routes::torrent_search`, against a wiremock um-indexer.

mod common;

use axum::http::StatusCode;
use serde_json::{json, Value};
use um_clients::indexer::IndexerService;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

fn release(title: &str, hash: &str, seeders: u32, size: u64) -> Value {
    json!({
        "title": title, "infoHash": hash, "magnetUrl": "", "downloadUrl": "",
        "size": size, "seeders": seeders, "leechers": 0, "indexerName": "Test",
        "publishDate": "", "categories": []
    })
}

async fn setup(results: Value) -> (TestDb, axum::Router, MockServer) {
    let service = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": results })))
        .mount(&service)
        .await;
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    sqlx::query("INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at) VALUES ('bad', 't', 'r', 0)")
        .execute(db.pool())
        .await
        .expect("block");
    let url = service.uri();
    let app = app_with_state(db.pool().clone(), |state| {
        state.with_indexer(Some(IndexerService::new(url, reqwest::Client::new())))
    });
    (db, app, service)
}

fn user(uri: &str) -> axum::http::Request<axum::body::Body> {
    request("GET", uri, Some("s-alice"), None, None)
}

#[tokio::test]
async fn results_are_most_seeded_first_and_annotated() {
    let (_db, app, _service) = setup(json!([
        release("Film.2020.1080p.BluRay.x264-GRP", "aaa", 5, 8_000_000_000),
        release("Film.2020.2160p.WEB-DL-FAKE", "bad", 50, 1_000_000_000),
        release("Film.2020.720p.sample", "ccc", 0, 100),
    ]))
    .await;
    let (status, body) = send(&app, user("/api/torrent-search?q=Film&type=movie")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["results"].as_array().unwrap();
    assert_eq!(results[0]["infoHash"], "bad", "most seeded first");
    assert!(results[0]["gates"]
        .as_array()
        .unwrap()
        .contains(&json!("blocklisted")));
    assert!(
        results[0]["upscaleWarning"].is_string(),
        "a small 2160p is flagged"
    );
    assert!(results[1]["score"].as_i64().unwrap() > 0);
    assert_eq!(results[1]["gates"], json!([]));
    let gates = results[2]["gates"].as_array().unwrap();
    assert!(gates.contains(&json!("dead")) && gates.contains(&json!("sample")));
}

#[tokio::test]
async fn an_empty_query_is_an_empty_list() {
    let (_db, app, _service) = setup(json!([])).await;
    let (status, body) = send(&app, user("/api/torrent-search?q=%20")).await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "results": [] })));
}

#[tokio::test]
async fn torznab_needs_a_query_and_counts_what_it_finds() {
    let (_db, app, service) =
        setup(json!([release("A", "a", 1, 1), release("B", "b", 9, 1)])).await;
    let (status, body) = send(&app, user("/api/torznab/search")).await;
    assert_eq!(
        (status, body["error"].clone()),
        (
            StatusCode::BAD_REQUEST,
            json!("At least one of q or imdbid is required")
        )
    );

    let (status, body) = send(&app, user("/api/torznab/search?imdbid=tt1&season=2")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], json!(2));
    assert_eq!(body["results"][0]["title"], "B");
    let asked = service.received_requests().await.unwrap();
    assert!(asked
        .iter()
        .any(|r| r.url.query().unwrap_or("").contains("season=2")));
}

#[tokio::test]
async fn both_need_a_session() {
    let (_db, app, _service) = setup(json!([])).await;
    for uri in ["/api/torrent-search?q=x", "/api/torznab/search?q=x"] {
        let (status, _) = send(&app, request("GET", uri, None, None, None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}
