//! The admin indexer settings, `/api/indexer/*` in `routes::indexers`.
//!
//! The test and activate routes ask um-indexer to run the check; a wiremock server stands in for
//! it here, and what is asserted is what um-api writes back and answers.

mod common;

use axum::http::StatusCode;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use um_clients::indexer::IndexerService;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

async fn indexer(pool: &SqlitePool, name: &str, key: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO indexers (name, torznab_url, api_key) VALUES (?, 'http://t/api', ?) RETURNING id",
    )
    .bind(name)
    .bind(key)
    .fetch_one(pool)
    .await
    .expect("insert indexer")
}

async fn setup(service: Option<&MockServer>) -> (TestDb, axum::Router) {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let url = service.map(MockServer::uri);
    let app = app_with_state(db.pool().clone(), |state| {
        state.with_indexer(url.map(|url| IndexerService::new(url, reqwest::Client::new())))
    });
    (db, app)
}

async fn health_service(body: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn no_answer_ever_carries_the_key() {
    let (db, app) = setup(None).await;
    let id = indexer(db.pool(), "Zeta", "secret-passkey").await;
    indexer(db.pool(), "Alpha", "").await;

    let (status, body) = send(&app, admin_request("GET", "/api/indexer", None)).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Alpha", "Zeta"], "by name");
    assert!(!body.to_string().contains("secret-passkey"));
    assert_eq!(body[1]["has_api_key"], json!(true));
    assert_eq!(body[0]["has_api_key"], json!(false));
    assert!(body[0].get("api_key").is_none());

    let (_, one) = send(
        &app,
        admin_request("GET", &format!("/api/indexer/{id}"), None),
    )
    .await;
    assert!(one.get("api_key").is_none());
    assert_eq!(one["has_api_key"], json!(true));
}

#[tokio::test]
async fn create_trims_and_requires_name_and_url() {
    let (_db, app) = setup(None).await;
    let (status, body) = send(
        &app,
        admin_request(
            "POST",
            "/api/indexer",
            Some(r#"{"name":"  Mine ","torznab_url":" http://x/api ","api_key":"k"}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "Mine");
    assert_eq!(body["torznab_url"], "http://x/api");
    assert_eq!(body["has_api_key"], json!(true));

    let (status, body) = send(
        &app,
        admin_request("POST", "/api/indexer", Some(r#"{"torznab_url":"u"}"#)),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("name is required"))
    );
    let (status, body) = send(
        &app,
        admin_request(
            "POST",
            "/api/indexer",
            Some(r#"{"name":"n","torznab_url":"  "}"#),
        ),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("torznab_url is required"))
    );
}

#[tokio::test]
async fn an_empty_key_in_an_edit_keeps_the_stored_one() {
    let (db, app) = setup(None).await;
    let id = indexer(db.pool(), "One", "keep-me").await;
    let uri = format!("/api/indexer/{id}");

    let (status, body) = send(
        &app,
        admin_request("PATCH", &uri, Some(r#"{"api_key":"  ","enabled":0,"rate_limit_per_min":5,"id":999,"health_status":"x"}"#)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], json!(0));
    assert_eq!(body["rate_limit_per_min"], json!(5));
    assert_eq!(body["id"], json!(id), "id is not editable");
    let key: String = sqlx::query_scalar("SELECT api_key FROM indexers WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(key, "keep-me");

    send(
        &app,
        admin_request("PATCH", &uri, Some(r#"{"api_key":"rotated"}"#)),
    )
    .await;
    let key: String = sqlx::query_scalar("SELECT api_key FROM indexers WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(key, "rotated");

    let (status, _) = send(
        &app,
        admin_request("PATCH", "/api/indexer/9999", Some("{}")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_is_204_then_404() {
    let (db, app) = setup(None).await;
    let id = indexer(db.pool(), "One", "").await;
    let uri = format!("/api/indexer/{id}");
    assert_eq!(
        send(&app, admin_request("DELETE", &uri, None)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, admin_request("DELETE", &uri, None)).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_test_records_the_result_and_the_categories() {
    let service = health_service(json!({
        "status": "ok", "responseTimeMs": 42,
        "categories": [{ "id": "5000", "name": "TV" }]
    }))
    .await;
    let (db, app) = setup(Some(&service)).await;
    let id = indexer(db.pool(), "One", "").await;

    let (status, body) = send(
        &app,
        admin_request("POST", &format!("/api/indexer/{id}/test"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["responseTimeMs"], json!(42));
    assert_eq!(body["errorMessage"], Value::Null);
    let (health, caps): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT health_status, caps_categories FROM indexers WHERE id = ?")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(health.as_deref(), Some("ok"));
    assert!(caps.unwrap().contains("5000"));
}

#[tokio::test]
async fn activation_saves_only_credentials_that_pass() {
    let failing =
        health_service(json!({ "status": "error", "responseTimeMs": 3, "errorMessage": "401" }))
            .await;
    let (db, app) = setup(Some(&failing)).await;
    let id = indexer(db.pool(), "One", "").await;
    let uri = format!("/api/indexer/{id}/activate");
    let creds = r#"{"credentials":{"torznab_url":"http://new/api","api_key":"k"}}"#;

    let (status, body) = send(&app, admin_request("POST", &uri, Some(creds))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "Indexer test failed: 401");
    let url: String = sqlx::query_scalar("SELECT torznab_url FROM indexers WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(url, "http://t/api", "nothing saved");

    let passing = health_service(json!({ "status": "ok", "responseTimeMs": 3 })).await;
    let (db, app) = setup(Some(&passing)).await;
    let id = indexer(db.pool(), "One", "").await;
    let uri = format!("/api/indexer/{id}/activate");
    let (status, body) = send(&app, admin_request("POST", &uri, Some(creds))).await;
    assert_eq!((status, body["ok"].clone()), (StatusCode::OK, json!(true)));
    let (url, enabled): (String, i64) =
        sqlx::query_as("SELECT torznab_url, enabled FROM indexers WHERE id = ?")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!((url.as_str(), enabled), ("http://new/api", 1));

    let (status, body) = send(
        &app,
        admin_request("POST", &uri, Some(r#"{"credentials":{}}"#)),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("torznab_url is required"))
    );
}

#[tokio::test]
async fn the_gates() {
    let (_db, app) = setup(None).await;
    assert_admin_only(
        &app,
        &[
            ("GET", "/api/indexer"),
            ("POST", "/api/indexer"),
            ("GET", "/api/indexer/1"),
            ("PATCH", "/api/indexer/1"),
            ("DELETE", "/api/indexer/1"),
            ("POST", "/api/indexer/1/test"),
            ("POST", "/api/indexer/1/activate"),
        ],
    )
    .await;
    assert_cross_origin_refused(
        &app,
        &[
            ("POST", "/api/indexer"),
            ("PATCH", "/api/indexer/1"),
            ("DELETE", "/api/indexer/1"),
            ("POST", "/api/indexer/1/test"),
            ("POST", "/api/indexer/1/activate"),
        ],
    )
    .await;
}
