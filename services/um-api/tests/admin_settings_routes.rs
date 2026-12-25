//! `/api/admin/settings` and `/api/admin/sessions/revoke-all`.
//!
//! Two small surfaces with one thing in common: both are writes, so both check the origin before
//! the role, and both are in `refusal_ordering.rs`'s table for it.
//!
//! The settings route is an allowlist, and the two ways it can disappoint a caller are opposites.
//! An **unknown key** fails the whole request and names itself, so a typo cannot be mistaken for a
//! saved setting. A **known key with a non-string value** is skipped and the request still
//! succeeds — the reference's guard drops it after the allowlist has passed it. Both are pinned
//! below, because the second one is the kind of thing a later reader would call a bug and fix.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use um_db::testing::TestDb;

use common::*;

async fn seed(pool: &SqlitePool) {
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_user(pool, "u1", "alice", 0).await;
    insert_session(pool, "s-admin", "admin1").await;
    insert_session(pool, "s-alice", "u1").await;
}

fn admin(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN);
    if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        return builder.body(Body::from(body.to_string())).expect("build");
    }
    builder.body(Body::empty()).expect("build")
}

async fn stored(pool: &SqlitePool, key: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM app_settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .expect("read setting")
}

// ── settings ───────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn settings_are_admin_only_in_both_directions() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (read, _) = send(
        &app,
        request("GET", "/api/admin/settings", None, None, None),
    )
    .await;
    assert_eq!(read, StatusCode::UNAUTHORIZED);

    let (user_read, _) = send(
        &app,
        request("GET", "/api/admin/settings", Some("s-alice"), None, None),
    )
    .await;
    assert_eq!(user_read, StatusCode::FORBIDDEN);

    let (user_write, _) = send(
        &app,
        request(
            "PUT",
            "/api/admin/settings",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&json!({ "auto_approve": "1" }).to_string()),
        ),
    )
    .await;
    assert_eq!(user_write, StatusCode::FORBIDDEN);
    assert_eq!(stored(db.pool(), "auto_approve").await, None);
}

#[tokio::test]
async fn a_stored_setting_comes_back_as_text() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('auto_approve', '1')")
        .execute(db.pool())
        .await
        .expect("seed setting");
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/admin/settings", None)).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["auto_approve"], "1",
        "every value is text, whatever it means"
    );
}

#[tokio::test]
async fn a_put_stores_the_allowlisted_keys_and_answers_with_the_table() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "PUT",
            "/api/admin/settings",
            Some(json!({
                "auto_approve": "1",
                "gate_min_seeders": "3",
                "notify_ntfy_url": "https://ntfy.example/topic",
                "default_subtitle_lang": "en",
            })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["default_subtitle_lang"], "en");
    assert_eq!(body["auto_approve"], "1");
    assert_eq!(body["gate_min_seeders"], "3");
    assert_eq!(
        stored(db.pool(), "notify_ntfy_url").await.as_deref(),
        Some("https://ntfy.example/topic")
    );

    // Writing again replaces rather than duplicating.
    let (_, second) = send(
        &app,
        admin(
            "PUT",
            "/api/admin/settings",
            Some(json!({ "auto_approve": "0" })),
        ),
    )
    .await;
    assert_eq!(second["auto_approve"], "0");
    assert_eq!(
        second["gate_min_seeders"], "3",
        "the rest of the table is untouched"
    );
}

/// A typo must not look like a saved setting.
#[tokio::test]
async fn an_unknown_key_fails_the_whole_request_and_names_itself() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "PUT",
            "/api/admin/settings",
            Some(json!({ "auto_approve": "1", "auto_aprove": "1" })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Unknown setting key(s): auto_aprove");
    assert_eq!(
        stored(db.pool(), "auto_approve").await,
        None,
        "the whole request failed, so the good key is not stored either"
    );
}

/// The surprising half, reproduced: the allowlist passes it and the type guard then drops it.
#[tokio::test]
async fn a_known_key_with_a_non_string_value_is_skipped_and_the_request_still_succeeds() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "PUT",
            "/api/admin/settings",
            Some(json!({ "auto_approve": true, "gate_min_seeders": 3 })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({}),
        "nothing was stored, and the answer is the stored state"
    );
    assert_eq!(stored(db.pool(), "auto_approve").await, None);
    assert_eq!(stored(db.pool(), "gate_min_seeders").await, None);
}

#[tokio::test]
async fn a_body_that_is_not_an_object_is_refused() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for body in [json!([1, 2]), json!("auto_approve"), json!(null)] {
        let (status, payload) = send(
            &app,
            admin("PUT", "/api/admin/settings", Some(body.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(payload["error"], "Invalid request", "{body}");
    }
}

// ── the bulk revoke ────────────────────────────────────────────────────────────────────────────

/// Everybody else is signed out; the admin doing it is not.
#[tokio::test]
async fn revoke_all_keeps_the_acting_admins_own_session() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_session(db.pool(), "s-alice-tv", "u1").await;
    insert_user(db.pool(), "u2", "bob", 0).await;
    insert_session(db.pool(), "s-bob", "u2").await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/sessions/revoke-all", None)).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["revoked"], 3, "alice twice and bob once");

    let left: Vec<String> = sqlx::query_scalar("SELECT id FROM sessions")
        .fetch_all(db.pool())
        .await
        .expect("sessions");
    assert_eq!(left, vec!["s-admin".to_owned()]);

    // And the admin can still act, which is the point of keeping it.
    let (again, _) = send(&app, admin("GET", "/api/admin/settings", None)).await;
    assert_eq!(again, StatusCode::OK);
}

#[tokio::test]
async fn revoking_nothing_is_still_a_success() {
    let db = TestDb::new().await.expect("db");
    insert_user_as(db.pool(), "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_session(db.pool(), "s-admin", "admin1").await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/sessions/revoke-all", None)).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["revoked"], 0);
}

#[tokio::test]
async fn the_bulk_revoke_is_audited() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    send(&app, admin("POST", "/api/admin/sessions/revoke-all", None)).await;

    let event: Option<String> = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE event_type = 'admin_revoke_all_sessions'",
    )
    .fetch_optional(db.pool())
    .await
    .expect("audit row");
    assert_eq!(event.as_deref(), Some("{\"revoked\":1}"));
}
