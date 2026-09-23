//! `POST /api/admin/indexers/compare`.
//!
//! The comparison itself is `um-indexer`'s — it owns the adapters, the breaker and the rate
//! limiter the probe has to stay clear of — so what `um-api` owns is the gate in front of it: who
//! may ask, what a well-formed question is, and that the service's answer arrives unaltered,
//! including its refusals. The service here is a wiremock server standing in for `um-indexer`.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;
use um_clients::indexer::IndexerService;
use um_db::testing::TestDb;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

const ROUTE: &str = "/api/admin/indexers/compare";

async fn seed(pool: &SqlitePool) {
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_user(pool, "u1", "alice", 0).await;
    insert_session(pool, "s-admin", "admin1").await;
    insert_session(pool, "s-alice", "u1").await;
}

/// The router under test, with `um-indexer` at `indexer_url` when one is given.
fn app_with_indexer(pool: SqlitePool, indexer_url: Option<String>) -> axum::Router {
    let auth = AuthContext {
        pool,
        proxy: ProxyConfig {
            trusted_proxy_count: 1,
        },
        admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
        origins: AllowedOrigins::new([ORIGIN]),
        secure_cookies: true,
    };
    let indexer = indexer_url.map(|url| IndexerService::new(url, reqwest::Client::new()));
    router(Arc::new(AppState::new(auth).with_indexer(indexer)))
}

fn admin(body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(ROUTE)
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .expect("build")
}

/// A stand-in `um-indexer` that must not be called at all.
async fn untouchable_service() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn the_comparison_is_admin_only() {
    let service = untouchable_service().await;
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app_with_indexer(db.pool().clone(), Some(service.uri()));
    let body = r#"{"indexerAId":1,"indexerBId":2,"q":"x"}"#;

    let (anonymous, _) = send(&app, request("POST", ROUTE, None, Some(ORIGIN), Some(body))).await;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    let (user, _) = send(
        &app,
        request("POST", ROUTE, Some("s-alice"), Some(ORIGIN), Some(body)),
    )
    .await;
    assert_eq!(user, StatusCode::FORBIDDEN);
    // wiremock asserts on drop that neither refusal cost an outbound search.
}

/// Every refusal the reference makes before it searches, made here before the service is asked.
#[tokio::test]
async fn a_malformed_question_is_refused_without_asking_the_service() {
    let service = untouchable_service().await;
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app_with_indexer(db.pool().clone(), Some(service.uri()));

    for (body, error) in [
        ("not json", "Invalid request"),
        (
            r#"{"indexerBId":2,"q":"x"}"#,
            "indexerAId and indexerBId are required",
        ),
        // `typeof === 'number'` in the reference: a numeric string is a caller bug, not an id.
        (
            r#"{"indexerAId":"1","indexerBId":2,"q":"x"}"#,
            "indexerAId and indexerBId are required",
        ),
        (
            r#"{"indexerAId":1,"indexerBId":2}"#,
            "At least one of q or imdbid is required",
        ),
        // Falsy in the reference, so an empty string is no query at all.
        (
            r#"{"indexerAId":1,"indexerBId":2,"q":"","imdbid":""}"#,
            "At least one of q or imdbid is required",
        ),
        (
            r#"{"indexerAId":1,"indexerBId":2,"q":7}"#,
            "At least one of q or imdbid is required",
        ),
    ] {
        let (status, answer) = send(&app, admin(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer["error"], error, "{body}");
    }
}

#[tokio::test]
async fn the_question_is_passed_on_and_the_answer_passed_back() {
    let answer = json!({
        "a": { "indexerId": 1, "indexerName": "Native", "status": "ok", "resultCount": 3 },
        "b": { "indexerId": 2, "indexerName": "Torznab", "status": "error", "resultCount": 0 },
        "hashOverlapCount": null,
    });
    let service = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/compare"))
        // What was absent or empty goes across as null rather than as "", so the service never
        // has to decide again what the gate already decided.
        .and(body_json(json!({
            "indexerAId": 1,
            "indexerBId": 2,
            "q": null,
            "imdbid": "tt0133093",
            "cats": "2000",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(&answer))
        .expect(1)
        .mount(&service)
        .await;

    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app_with_indexer(db.pool().clone(), Some(service.uri()));

    let (status, body) = send(
        &app,
        admin(r#"{"indexerAId":1,"indexerBId":2,"q":"","imdbid":"tt0133093","cats":"2000"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, answer);
}

/// The service's own refusal, with its own status, rather than a 502 the caller has to guess at.
#[tokio::test]
async fn an_unknown_indexer_is_the_services_404() {
    let service = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/compare"))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(json!({ "error": "Indexer not found" })),
        )
        .mount(&service)
        .await;

    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app_with_indexer(db.pool().clone(), Some(service.uri()));

    let (status, body) = send(&app, admin(r#"{"indexerAId":1,"indexerBId":9999,"q":"x"}"#)).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Indexer not found");
}

#[tokio::test]
async fn no_indexer_service_is_a_503_not_a_crash() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app_with_indexer(db.pool().clone(), None);

    let (status, body): (StatusCode, Value) =
        send(&app, admin(r#"{"indexerAId":1,"indexerBId":2,"q":"x"}"#)).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "No indexer service is configured");
}

#[tokio::test]
async fn a_service_that_does_not_answer_is_a_502() {
    // Not a dropped MockServer: wiremock pools its servers, and the port goes straight to another
    // test's mock. Nothing listens on port 1, so the connection is refused outright.
    let url = "http://127.0.0.1:1".to_owned();
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app_with_indexer(db.pool().clone(), Some(url));

    let (status, body) = send(&app, admin(r#"{"indexerAId":1,"indexerBId":2,"q":"x"}"#)).await;

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "The indexer service did not answer");
}
