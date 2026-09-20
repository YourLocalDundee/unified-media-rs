//! `POST /api/admin/notify/test` and `GET /api/admin/server-status`.
//!
//! Both exist to answer "is this configured correctly", so both have to be honest about failure
//! rather than tidy about it. The notification test fires a **real** webhook — at a wiremock
//! server here — and reports per channel; the status page reports each dependency separately and
//! never fails the whole page because one of them is down.
//!
//! The property worth protecting in the first one: **it ignores the master notification toggle.**
//! `notify_on_available` being off is exactly when somebody is setting the channels up, and a
//! test that quietly did nothing then would be worse than having no test.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sqlx::SqlitePool;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

async fn seed(pool: &SqlitePool) {
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_user(pool, "u1", "alice", 0).await;
    insert_session(pool, "s-admin", "admin1").await;
    insert_session(pool, "s-alice", "u1").await;
}

fn admin(method: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .body(Body::empty())
        .expect("build")
}

async fn set_setting(pool: &SqlitePool, key: &str, value: &str) {
    sqlx::query("INSERT OR REPLACE INTO app_settings (key, value) VALUES (?, ?)")
        .bind(key)
        .bind(value)
        .execute(pool)
        .await
        .expect("set setting");
}

// ── the notification test ──────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_notification_test_is_admin_only() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (anonymous, _) = send(
        &app,
        request("POST", "/api/admin/notify/test", None, Some(ORIGIN), None),
    )
    .await;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    let (user, _) = send(
        &app,
        request(
            "POST",
            "/api/admin/notify/test",
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(user, StatusCode::FORBIDDEN);
}

/// Nothing configured is a 400: there was nothing to test, which is not the same as a test failing.
#[tokio::test]
async fn testing_with_no_channels_configured_says_so() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/notify/test")).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["ok"], false);
    assert_eq!(
        body["error"],
        "No notification channels configured. Set a Discord webhook or ntfy URL first."
    );
}

#[tokio::test]
async fn a_working_webhook_reports_the_channel_that_took_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    set_setting(
        db.pool(),
        "notify_discord_webhook",
        &format!("{}/hook", server.uri()),
    )
    .await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/notify/test")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    let results = body["results"].as_array().expect("results");
    assert_eq!(results.len(), 1, "only the configured channel is tried");
    assert_eq!(results[0]["channel"], "discord");
    assert_eq!(results[0]["ok"], true);
    assert!(
        results[0].get("error").is_none(),
        "no error key on a success: {}",
        results[0]
    );
}

/// The whole point of the route: the master toggle must not silence the test.
#[tokio::test]
async fn the_test_fires_even_when_notifications_are_switched_off() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    set_setting(
        db.pool(),
        "notify_discord_webhook",
        &format!("{}/hook", server.uri()),
    )
    .await;
    set_setting(db.pool(), "notify_on_available", "0").await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/notify/test")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    // wiremock asserts the single expected call on drop: the webhook really was hit.
}

/// A channel that refuses is a 502 with the reason, not a 500 and not a pretended success.
#[tokio::test]
async fn a_refused_webhook_is_reported_per_channel() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    set_setting(
        db.pool(),
        "notify_discord_webhook",
        &format!("{}/hook", server.uri()),
    )
    .await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/notify/test")).await;

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["ok"], false);
    let results = body["results"].as_array().expect("results");
    assert_eq!(results[0]["ok"], false);
    assert!(
        results[0]["error"].is_string(),
        "a failure has to say what went wrong: {}",
        results[0]
    );
}

/// An ntfy URL that is not one is a per-channel failure rather than a request failure.
#[tokio::test]
async fn a_malformed_ntfy_url_fails_its_own_channel() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    set_setting(db.pool(), "notify_ntfy_url", "not-a-url").await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/notify/test")).await;

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let results = body["results"].as_array().expect("results");
    assert_eq!(results[0]["channel"], "ntfy");
    assert_eq!(results[0]["ok"], false);
}

/// Ten an hour: every call is a real webhook at somebody's real channel.
#[tokio::test]
async fn the_notification_test_is_capped_at_ten_an_hour() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    set_setting(
        db.pool(),
        "notify_discord_webhook",
        &format!("{}/hook", server.uri()),
    )
    .await;
    let app = app(db.pool().clone());

    for attempt in 0..10 {
        let (status, _) = send(&app, admin("POST", "/api/admin/notify/test")).await;
        assert_eq!(status, StatusCode::OK, "attempt {attempt}");
    }

    let response = raw(&app, admin("POST", "/api/admin/notify/test")).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().contains_key("retry-after"));
    let (_, body) = read(response).await;
    assert_eq!(
        body["error"],
        "Too many test notifications. Try again later."
    );
}

// ── the status page ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_status_page_is_admin_only() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (anonymous, _) = send(
        &app,
        request("GET", "/api/admin/server-status", None, None, None),
    )
    .await;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    let (user, _) = send(
        &app,
        request(
            "GET",
            "/api/admin/server-status",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(user, StatusCode::FORBIDDEN);
}

/// Every section is present, and a dependency that is not there does not take the page with it.
#[tokio::test]
async fn the_status_page_counts_the_database_and_survives_a_missing_dependency() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    sqlx::query(
        "INSERT INTO watch_events (user_id, item_id, item_title, item_type, started_at)
         VALUES ('u1', 'i1', 'A Film', 'movie', 1)",
    )
    .execute(db.pool())
    .await
    .expect("watch");
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/admin/server-status")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["db"]["ok"], true);
    assert_eq!(body["db"]["users"], 2);
    assert_eq!(body["db"]["sessions"], 2);
    assert_eq!(body["db"]["watches"], 1);
    assert_eq!(body["db"]["auditEntries"], 0);

    // No download client on this network: reported as down rather than raised.
    assert_eq!(body["qbit"]["ok"], false);
    assert!(body["qbit"]["version"].is_null());

    // The app section always answers, and says what is really running.
    assert!(
        body["app"]["nodeVersion"]
            .as_str()
            .expect("nodeVersion")
            .starts_with("um-api "),
        "the field keeps its name and tells the truth: {}",
        body["app"]["nodeVersion"]
    );
    assert!(body["app"]["uptimeMs"].as_i64().expect("uptimeMs") >= 0);
    assert!(body["app"]["memoryMb"].as_i64().expect("memoryMb") >= 0);
}
