//! The admin queue and what a requester can watch: approve, decline, grab, grab-results,
//! progress, and `GET /api/jobs/{id}`.
//!
//! The approve route carries the most load-bearing rule in the group — **only a pending request
//! can be approved** — and the reason is a slot leak rather than tidiness: re-approving an
//! `available` quick request resets its status, frees it from the auto-delete sweep, and the
//! user's 48-hour slot is never given back. That has its own test.

mod common;

use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use sqlx::{Row, SqlitePool};
use um_db::testing::TestDb;

use common::*;

async fn seed(pool: &SqlitePool) {
    insert_user(pool, "u1", "alice", 0).await;
    insert_user(pool, "u2", "bob", 0).await;
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_session(pool, "s-alice", "u1").await;
    insert_session(pool, "s-bob", "u2").await;
    insert_session(pool, "s-admin", "admin1").await;
}

async fn insert_request(
    pool: &SqlitePool,
    id: i64,
    user_id: &str,
    status: &str,
    request_type: &str,
    preferred: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO media_requests
            (id, user_id, tmdb_id, media_type, title, year, status, request_type, request_method,
             language, audio_mode, preferred_release, scope_type, created_at, updated_at)
         VALUES (?, ?, ?, 'movie', 'A Film', 1999, ?, ?, 'auto-pick',
                 'any', 'any', ?, 'movie', 0, 0)",
    )
    .bind(id)
    .bind(user_id)
    .bind(500 + id)
    .bind(status)
    .bind(request_type)
    .bind(preferred)
    .execute(pool)
    .await
    .expect("insert request");
}

fn admin(method: &str, uri: &str, body: Option<&str>) -> Request<Body> {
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

async fn status_of(pool: &SqlitePool, id: i64) -> String {
    sqlx::query("SELECT status FROM media_requests WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("row")
        .get(0)
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    sqlx::query(sql)
        .fetch_one(pool)
        .await
        .expect("count")
        .get(0)
}

// ── Approve ────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn approving_queues_the_item_and_asks_for_confirmation() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "pending", "longterm", None).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/requests/1/approve", Some("{}"))).await;

    assert_eq!(status, 200);
    assert_eq!(body["status"], "approved");
    // No confirmed pick, so nothing is searched or grabbed — the client opens the modal against
    // this item instead.
    let item_id = body["itemId"].as_i64().expect("itemId");
    assert!(body.get("pickGrabbed").is_none());
    let state: String = sqlx::query("SELECT status FROM monitored_items WHERE id = ?")
        .bind(item_id)
        .fetch_one(db.pool())
        .await
        .expect("item")
        .get(0);
    assert_eq!(state, "wanted");
}

#[tokio::test]
async fn only_a_pending_request_can_be_approved() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for (id, status_value) in [
        (1_i64, "approved"),
        (2, "available"),
        (3, "declined"),
        (4, "expired"),
    ] {
        insert_request(&db, id, "u1", status_value, "quick", None).await;
        let (status, body) = send(
            &app,
            admin("POST", &format!("/api/requests/{id}/approve"), Some("{}")),
        )
        .await;

        // Re-approving an `available` quick request would free it from the auto-delete sweep and
        // leak the user's slot.
        assert_eq!(status, 409, "status {status_value}");
        assert!(body["error"]
            .as_str()
            .expect("error")
            .contains(&format!("already {status_value}")));
        assert_eq!(status_of(&db, id).await, status_value, "unchanged");
    }
    // None of them queued anything.
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 0);
}

#[tokio::test]
async fn approving_a_quick_request_flags_it_so_the_slot_comes_back() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "pending", "quick", None).await;
    let app = app(db.pool().clone());

    let (status, _) = send(&app, admin("POST", "/api/requests/1/approve", Some("{}"))).await;

    assert_eq!(status, 200);
    // The sweep sets auto_delete_at from request_type, but the delete job keys on auto_approved.
    // Without the flag the timer runs and the file is never removed.
    let flag: i64 = sqlx::query("SELECT auto_approved FROM media_requests WHERE id = 1")
        .fetch_one(db.pool())
        .await
        .expect("row")
        .get(0);
    assert_eq!(flag, 1);
}

#[tokio::test]
async fn a_long_term_request_is_not_flagged_auto_approved() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "pending", "longterm", None).await;
    let app = app(db.pool().clone());

    send(&app, admin("POST", "/api/requests/1/approve", Some("{}"))).await;

    let flag: i64 = sqlx::query("SELECT auto_approved FROM media_requests WHERE id = 1")
        .fetch_one(db.pool())
        .await
        .expect("row")
        .get(0);
    assert_eq!(flag, 0, "an admin approved it, not the system");
}

#[tokio::test]
async fn a_preferred_pick_claims_the_item_before_the_response_returns() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let pick = json!({
        "magnetUrl": "magnet:?xt=1", "downloadUrl": "", "infoHash": "abc",
        "indexerName": "Some Indexer", "releaseTitle": "A.Film.1999", "seeders": 9, "size": 1024,
    })
    .to_string();
    insert_request(&db, 1, "u1", "pending", "longterm", Some(&pick)).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/requests/1/approve", Some("{}"))).await;

    assert_eq!(status, 200);
    // `pickGrabbed: true` is the claim: it is set only when this handler moved the row from
    // `wanted` to `grabbing` itself, synchronously, before answering. That is the assertion worth
    // making — the row is never visible to the grab tick as `wanted` after approval.
    assert_eq!(body["pickGrabbed"], true);
    assert!(body["preferredRelease"].is_object());
    // The row's status afterwards is deliberately not asserted. The grab runs in the background
    // and this router has no download client, so it fails and releases the claim back to
    // `wanted` — correct behaviour, and a race against any assertion made here.
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 1);
}

#[tokio::test]
async fn ignore_preferred_falls_back_to_the_confirmation_modal() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let pick = json!({ "magnetUrl": "magnet:?xt=1", "infoHash": "abc" }).to_string();
    insert_request(&db, 1, "u1", "pending", "longterm", Some(&pick)).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/requests/1/approve",
            Some(&json!({ "ignorePreferred": true }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert!(body.get("pickGrabbed").is_none(), "nothing was dispatched");
    assert!(body["itemId"].is_i64());
    // The pick is still reported, so the admin can see what was set aside.
    assert!(body["preferredRelease"].is_object());
}

#[tokio::test]
async fn approving_is_admin_only_and_refuses_the_origin_first() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "pending", "longterm", None).await;
    let app = app(db.pool().clone());

    let (as_user, _) = send(
        &app,
        request(
            "POST",
            "/api/requests/1/approve",
            Some("s-alice"),
            Some(ORIGIN),
            Some("{}"),
        ),
    )
    .await;
    let (cross, _) = send(
        &app,
        cross_origin(
            "POST",
            "/api/requests/1/approve",
            Some("s-admin"),
            Some("{}"),
        ),
    )
    .await;

    assert_eq!(as_user, 403);
    assert_eq!(cross, 403);
    assert_eq!(status_of(&db, 1).await, "pending");
}

// ── Decline ────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn declining_moves_the_status_and_returns_the_row() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "pending", "longterm", None).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/requests/1/decline", None)).await;

    assert_eq!(status, 200);
    assert_eq!(body["status"], "declined");
    assert_eq!(status_of(&db, 1).await, "declined");
}

#[tokio::test]
async fn declining_something_that_is_not_there_is_not_found() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(&app, admin("POST", "/api/requests/999/decline", None)).await;
    assert_eq!(status, 404);
}

// ── Grab results ───────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn grab_results_say_so_when_nothing_has_been_attempted() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "approved", "longterm", None).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/requests/1/grab-results", None)).await;

    assert_eq!(status, 200);
    assert!(body["results"].is_null());
    assert_eq!(body["message"], "No grab attempted yet");
}

#[tokio::test]
async fn grab_results_come_back_for_the_resolved_item() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "approved", "longterm", None).await;
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      monitored, status, scope_type, scope_key, language,
                                      audio_mode, created_at, updated_at)
         VALUES (4, 'movie', 'A Film', 501, 1, '', 1, 'wanted', 'movie', 'movie', 'any', 'any', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("item");
    sqlx::query(
        "INSERT INTO grab_results (monitored_item_id, searched_at, candidates, selected_hash,
                                   total_found, skip_reason)
         VALUES (4, 100, '[]', 'abc', 3, 'gated')",
    )
    .execute(db.pool())
    .await
    .expect("results");
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/requests/1/grab-results", None)).await;

    assert_eq!(status, 200);
    assert_eq!(body["results"]["selected_hash"], "abc");
    assert_eq!(body["results"]["skip_reason"], "gated");
}

// ── Progress ───────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn progress_is_empty_before_anything_is_grabbed() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "approved", "longterm", None).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/requests/1/progress",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["grabbed"], false);
    assert!(body["hash"].is_null());
}

#[tokio::test]
async fn progress_reports_grabbed_when_the_client_is_unreachable() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "approved", "longterm", None).await;
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      monitored, status, scope_type, scope_key, language,
                                      audio_mode, created_at, updated_at)
         VALUES (4, 'movie', 'A Film', 501, 1, '', 1, 'grabbed', 'movie', 'movie', 'any', 'any', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("item");
    sqlx::query(
        "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
         VALUES (4, 'Some Indexer', 'A.Film.1999', 'abc123', 500)",
    )
    .execute(db.pool())
    .await
    .expect("history");
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/requests/1/progress",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(status, 200);
    // No download client configured, so nothing is known about it — but it was grabbed, and the
    // UI should say "grabbed / searching" rather than "searching".
    assert_eq!(body["grabbed"], true);
    assert_eq!(body["hash"], "abc123");
    assert!(body["progress"].is_null());
    assert_eq!(body["indexer"], "Some Indexer");
    assert_eq!(body["releaseTitle"], "A.Film.1999");
}

#[tokio::test]
async fn another_users_progress_is_not_found() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "approved", "longterm", None).await;
    let app = app(db.pool().clone());

    let (theirs, _) = send(
        &app,
        request("GET", "/api/requests/1/progress", Some("s-bob"), None, None),
    )
    .await;
    let (missing, _) = send(
        &app,
        request(
            "GET",
            "/api/requests/999/progress",
            Some("s-bob"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(theirs, 404);
    assert_eq!(missing, 404);
}

// ── Re-grab ────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_override_url_must_be_a_magnet_or_http() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "approved", "longterm", None).await;
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      monitored, status, scope_type, scope_key, language,
                                      audio_mode, created_at, updated_at)
         VALUES (4, 'movie', 'A Film', 501, 1, '', 1, 'wanted', 'movie', 'movie', 'any', 'any', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("item");
    let app = app(db.pool().clone());

    // Admin-gated is not enough: an unchecked URL lets any scheme reach the download client.
    for url in [
        "file:///etc/passwd",
        "ftp://example.test/x.torrent",
        "javascript:alert(1)",
    ] {
        let (status, body) = send(
            &app,
            admin(
                "POST",
                "/api/requests/1/grab",
                Some(&json!({ "magnetUrl": url }).to_string()),
            ),
        )
        .await;
        assert_eq!(status, 400, "url {url}");
        assert!(body["error"]
            .as_str()
            .expect("error")
            .contains("magnet link or http(s)"));
    }
}

#[tokio::test]
async fn re_grabbing_needs_an_item_to_grab_for() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", "approved", "longterm", None).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/requests/1/grab", Some("{}"))).await;

    assert_eq!(status, 404);
    assert_eq!(body["error"], "No monitored item found for this request");
}

#[tokio::test]
async fn an_admin_may_re_grab_a_request_in_any_status() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    // An `available` request whose arc never actually grabbed still needs a way to be retried.
    insert_request(&db, 1, "u1", "available", "longterm", None).await;
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      monitored, status, scope_type, scope_key, language,
                                      audio_mode, created_at, updated_at)
         VALUES (4, 'movie', 'A Film', 501, 1, '', 1, 'grabbed', 'movie', 'movie', 'any', 'any', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("item");
    let app = app(db.pool().clone());

    let (status, _) = send(&app, admin("POST", "/api/requests/1/grab", Some("{}"))).await;

    // Past every guard and into the search, which this router has no indexer for.
    assert_eq!(status, 503);
}

// ── Jobs ───────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_unknown_job_is_not_found() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request("GET", "/api/jobs/deadbeef", Some("s-alice"), None, None),
    )
    .await;

    // Nothing enqueues yet, so every id is unknown — which is what an empty queue means.
    assert_eq!(status, 404);
    assert_eq!(body["error"], "Job not found");
}

#[tokio::test]
async fn reading_a_job_needs_a_session() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(&app, request("GET", "/api/jobs/deadbeef", None, None, None)).await;
    assert_eq!(status, 401);
}
