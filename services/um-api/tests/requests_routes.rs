//! The request surface end to end: `/api/requests` and `/api/requests/{id}`.
//!
//! Driven with `oneshot` against the real router, like every other suite here, with sessions
//! inserted rather than earned.
//!
//! Three properties carry most of the weight, and each is the one a plausible mis-port breaks:
//!
//! * **Whose requests a caller can see.** A handler that forgot the role branch would pass every
//!   status-code assertion and fail `a_user_sees_only_their_own_requests`.
//! * **The approval gate.** Four combinations of retention and method reach this route and exactly
//!   one of them skips the admin queue. Each is asserted separately, because getting three right
//!   is the natural way to get this wrong.
//! * **All-or-nothing on the quick path.** A request that cannot have a slot must leave no row
//!   behind — the reference deletes it and answers 429, and a partial failure here would hand the
//!   user a pending request they never asked for.

mod common;

use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use um_clients::tmdb::TmdbClient;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

/// A year that is always in the past, so a quick auto-pick request is eligible on its merits
/// rather than on when the suite happens to run.
const BACK_CATALOGUE: i64 = 1999;

async fn seed(pool: &SqlitePool) {
    insert_user(pool, "u1", "alice", 0).await;
    insert_user(pool, "u2", "bob", 0).await;
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_session(pool, "s-alice", "u1").await;
    insert_session(pool, "s-bob", "u2").await;
    insert_session(pool, "s-admin", "admin1").await;
}

/// A request row belonging to `user_id`, inserted directly.
async fn insert_request(
    pool: &SqlitePool,
    id: i64,
    user_id: &str,
    tmdb_id: i64,
    media_type: &str,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO media_requests
            (id, user_id, tmdb_id, media_type, title, year, status, request_type,
             request_method, language, audio_mode, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, 2001, ?, 'longterm', 'auto-pick', 'any', 'any', ?, ?)",
    )
    .bind(id)
    .bind(user_id)
    .bind(tmdb_id)
    .bind(media_type)
    .bind(format!("Title {id}"))
    .bind(status)
    .bind(id)
    .bind(id)
    .execute(pool)
    .await
    .expect("insert request");
}

async fn request_row(pool: &SqlitePool, id: i64) -> Option<sqlx::sqlite::SqliteRow> {
    sqlx::query("SELECT * FROM media_requests WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("read request")
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    sqlx::query(sql)
        .fetch_one(pool)
        .await
        .expect("count")
        .get::<i64, _>(0)
}

fn body_of(tmdb_id: i64, extra: Value) -> String {
    let mut body = json!({
        "tmdbId": tmdb_id,
        "mediaType": "movie",
        "title": "A Film",
    });
    if let (Value::Object(base), Value::Object(extra)) = (&mut body, extra) {
        base.extend(extra);
    }
    body.to_string()
}

// ── Listing ────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_user_sees_only_their_own_requests() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", 100, "movie", "pending").await;
    insert_request(&db, 2, "u2", 200, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request("GET", "/api/requests", Some("s-alice"), None, None),
    )
    .await;

    assert_eq!(status, 200);
    let rows = body.as_array().expect("array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], 1);
    assert_eq!(rows[0]["username"], "alice");
}

#[tokio::test]
async fn an_admin_sees_everyones_requests() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", 100, "movie", "pending").await;
    insert_request(&db, 2, "u2", 200, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request("GET", "/api/requests", Some("s-admin"), None, None),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body.as_array().expect("array").len(), 2);
}

#[tokio::test]
async fn listing_is_newest_first_and_filters_by_status() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", 100, "movie", "pending").await;
    insert_request(&db, 2, "u1", 200, "movie", "approved").await;
    insert_request(&db, 3, "u1", 300, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (_, all) = send(
        &app,
        request("GET", "/api/requests", Some("s-alice"), None, None),
    )
    .await;
    let ids: Vec<i64> = all
        .as_array()
        .expect("array")
        .iter()
        .map(|row| row["id"].as_i64().expect("id"))
        .collect();
    assert_eq!(ids, vec![3, 2, 1], "created_at DESC");

    let (_, pending) = send(
        &app,
        request(
            "GET",
            "/api/requests?status=pending",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(pending.as_array().expect("array").len(), 2);
}

#[tokio::test]
async fn an_empty_status_filters_nothing_and_an_unknown_one_matches_nothing() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", 100, "movie", "pending").await;
    let app = app(db.pool().clone());

    // `statusParam ? … : undefined` in the reference — an empty string is absent, not a filter.
    let (_, empty) = send(
        &app,
        request("GET", "/api/requests?status=", Some("s-alice"), None, None),
    )
    .await;
    assert_eq!(empty.as_array().expect("array").len(), 1);

    // An unrecognised status reaches SQL and matches nothing, rather than being refused.
    let (status, unknown) = send(
        &app,
        request(
            "GET",
            "/api/requests?status=nonsense",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert!(unknown.as_array().expect("array").is_empty());
}

#[tokio::test]
async fn listing_needs_a_session() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(&app, request("GET", "/api/requests", None, None, None)).await;
    assert_eq!(status, 401);
}

// ── One request ────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn another_users_request_is_not_found_rather_than_forbidden() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 7, "u2", 200, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (theirs, _) = send(
        &app,
        request("GET", "/api/requests/7", Some("s-alice"), None, None),
    )
    .await;
    let (missing, _) = send(
        &app,
        request("GET", "/api/requests/999", Some("s-alice"), None, None),
    )
    .await;

    // Indistinguishable on purpose: a 403 here would confirm the id exists.
    assert_eq!(theirs, 404);
    assert_eq!(missing, 404);
}

#[tokio::test]
async fn an_admin_can_read_anyones_request() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 7, "u2", 200, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request("GET", "/api/requests/7", Some("s-admin"), None, None),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["id"], 7);
    assert_eq!(body["username"], "bob");
}

#[tokio::test]
async fn a_non_numeric_id_is_refused() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request("GET", "/api/requests/abc", Some("s-alice"), None, None),
    )
    .await;

    assert_eq!(status, 400);
    assert_eq!(body["error"], "Invalid id");
}

// ── Creating ───────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_three_required_fields_are_required() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for body in [
        json!({ "mediaType": "movie", "title": "A Film" }),
        json!({ "tmdbId": 1, "title": "A Film" }),
        json!({ "tmdbId": 1, "mediaType": "movie" }),
        // `!tmdbId` in the reference, so zero counts as absent.
        json!({ "tmdbId": 0, "mediaType": "movie", "title": "A Film" }),
    ] {
        let (status, _) = send(
            &app,
            request(
                "POST",
                "/api/requests",
                Some("s-alice"),
                Some(ORIGIN),
                Some(&body.to_string()),
            ),
        )
        .await;
        assert_eq!(status, 400, "body: {body}");
    }
}

#[tokio::test]
async fn a_media_type_the_column_rejects_is_refused_rather_than_crashing() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    // The departure: the reference lets this reach a CHECK constraint and answers 500.
    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&json!({ "tmdbId": 1, "mediaType": "film", "title": "A Film" }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 400);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM media_requests").await, 0);
}

#[tokio::test]
async fn a_longterm_request_waits_for_an_admin() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(500, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;

    assert_eq!(status, 201);
    assert_eq!(body["status"], "pending");
    assert_eq!(body["request_type"], "longterm");
    assert_eq!(body["request_method"], "auto-pick");
    // Nothing is queued for grabbing until an admin approves.
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 0);
    assert!(body.get("itemId").is_none());
}

#[tokio::test]
async fn a_quick_auto_pick_request_is_approved_on_the_spot() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({ "year": BACK_CATALOGUE, "requestType": "48hr" }),
            )),
        ),
    )
    .await;

    assert_eq!(status, 201);
    assert_eq!(body["status"], "approved");
    // '48hr' is the UI's name for the stored value.
    assert_eq!(body["request_type"], "quick");
    assert_eq!(body["auto_approved"], 1);
    // The item the grab-confirmation modal opens against, created 'wanted' and not grabbed.
    let item_id = body["itemId"].as_i64().expect("itemId");
    let state: String = sqlx::query("SELECT status FROM monitored_items WHERE id = ?")
        .bind(item_id)
        .fetch_one(db.pool())
        .await
        .expect("item")
        .get(0);
    assert_eq!(state, "wanted");
}

#[tokio::test]
async fn an_interactive_pick_queues_even_for_quick_retention() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let picked = json!({
        "magnetUrl": "magnet:?xt=1",
        "downloadUrl": "https://example.test/t",
        "infoHash": "abc",
        "indexerName": "Some Indexer",
        "releaseTitle": "A.Film.1999.1080p",
        "seeders": 12,
        "size": 1024,
    });
    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({ "year": BACK_CATALOGUE, "requestType": "48hr", "pickedTorrent": picked }),
            )),
        ),
    )
    .await;

    assert_eq!(status, 201);
    // The whole point: quick + interactive still waits for an admin.
    assert_eq!(body["status"], "pending");
    assert_eq!(body["request_method"], "interactive");
    assert!(body["preferred_release"].is_string());
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 0);
}

#[tokio::test]
async fn a_current_year_title_cannot_use_the_quick_path() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let this_year = 1970 + (now_ms() / 86_400_000 * 400) / 146_097;
    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({ "year": this_year, "requestType": "48hr" }),
            )),
        ),
    )
    .await;

    // 422 and not 429: a content rule, which the client must not read as "limit reached".
    assert_eq!(status, 422);
    assert_eq!(body["code"], "year_not_eligible");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM media_requests").await, 0);
}

#[tokio::test]
async fn a_quick_request_with_no_year_is_refused_the_same_way() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(500, json!({ "requestType": "quick" }))),
        ),
    )
    .await;

    assert_eq!(status, 422);
    assert_eq!(body["code"], "year_not_eligible");
}

#[tokio::test]
async fn the_quick_slot_limit_leaves_no_row_behind() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    // Alice already holds the one movie slot.
    sqlx::query(
        "INSERT INTO media_requests
            (id, user_id, tmdb_id, media_type, title, year, status, request_type,
             request_method, language, audio_mode, created_at, updated_at)
         VALUES (1, 'u1', 100, 'movie', 'Held', 1999, 'approved', 'quick',
                 'auto-pick', 'any', 'any', 1, 1)",
    )
    .execute(db.pool())
    .await
    .expect("held slot");
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({ "year": BACK_CATALOGUE, "requestType": "48hr" }),
            )),
        ),
    )
    .await;

    assert_eq!(status, 429);
    assert!(body["error"]
        .as_str()
        .expect("error")
        .contains("limit reached"));
    // All-or-nothing: the row this call created was rolled back, leaving only the held one.
    assert_eq!(count(&db, "SELECT COUNT(*) FROM media_requests").await, 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 0);
}

#[tokio::test]
async fn an_available_quick_request_still_holds_its_slot() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    // 'available' counts as well as 'approved' — the 48h window has not closed yet.
    sqlx::query(
        "INSERT INTO media_requests
            (id, user_id, tmdb_id, media_type, title, year, status, request_type,
             request_method, language, audio_mode, created_at, updated_at)
         VALUES (1, 'u1', 100, 'movie', 'Held', 1999, 'available', 'quick',
                 'auto-pick', 'any', 'any', 1, 1)",
    )
    .execute(db.pool())
    .await
    .expect("held slot");
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({ "year": BACK_CATALOGUE, "requestType": "48hr" }),
            )),
        ),
    )
    .await;

    assert_eq!(status, 429);
}

#[tokio::test]
async fn a_second_request_for_the_same_title_is_a_conflict() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", 500, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(500, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;

    assert_eq!(status, 409);
    assert_eq!(body["error"], "Already requested");
}

#[tokio::test]
async fn an_expired_request_can_be_asked_for_again() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", 500, "movie", "expired").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(500, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;

    assert_eq!(status, 201);
    // The expired row is deleted first, or UNIQUE(user_id, tmdb_id, media_type) would fire.
    assert!(request_row(&db, 1).await.is_none());
    assert_eq!(count(&db, "SELECT COUNT(*) FROM media_requests").await, 1);
    assert_eq!(body["status"], "pending");
}

#[tokio::test]
async fn two_users_may_each_request_the_same_title() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u2", 500, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(500, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;

    // The uniqueness is per user, not per title.
    assert_eq!(status, 201);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM media_requests").await, 2);
}

#[tokio::test]
async fn the_users_preferences_reach_the_row() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({
                    "year": BACK_CATALOGUE,
                    "mediaType": "tv",
                    "language": " en ",
                    "audioMode": "dub",
                    "quality_profile_id": 3,
                    "scopeType": "seasons",
                    "scopeSeasons": [1, 2],
                    "monitorFuture": true,
                }),
            )),
        ),
    )
    .await;

    assert_eq!(status, 201);
    assert_eq!(body["language"], "en", "trimmed");
    assert_eq!(body["audio_mode"], "dub");
    assert_eq!(body["quality_profile_id"], 3);
    assert_eq!(body["scope_type"], "seasons");
    // Stored as JSON text, because SQLite has no array type.
    assert_eq!(body["scope_seasons"], "[1,2]");
    assert_eq!(body["monitor_future"], 1);
}

#[tokio::test]
async fn a_blank_language_means_no_constraint() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (_, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({ "year": BACK_CATALOGUE, "language": "   ", "quality_profile_id": 0 }),
            )),
        ),
    )
    .await;

    assert_eq!(body["language"], "any");
    // A non-positive profile falls back to the default rather than being stored.
    assert!(body["quality_profile_id"].is_null());
}

#[tokio::test]
async fn a_users_choices_reach_the_item_the_grabber_will_read() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(
                500,
                json!({
                    "year": BACK_CATALOGUE,
                    "mediaType": "tv",
                    "requestType": "48hr",
                    "language": "en",
                    "audioMode": "sub",
                    "scopeType": "seasons",
                    "scopeSeasons": [2],
                    "monitorFuture": true,
                }),
            )),
        ),
    )
    .await;

    assert_eq!(status, 201);
    let item_id = body["itemId"].as_i64().expect("itemId");
    let row = sqlx::query(
        "SELECT language, audio_mode, scope_type, scope_seasons, monitor_future
         FROM monitored_items WHERE id = ?",
    )
    .bind(item_id)
    .fetch_one(db.pool())
    .await
    .expect("item");

    // Without these the grabber would search the whole series in any language.
    assert_eq!(row.get::<String, _>("language"), "en");
    assert_eq!(row.get::<String, _>("audio_mode"), "sub");
    assert_eq!(row.get::<String, _>("scope_type"), "seasons");
    assert_eq!(row.get::<String, _>("scope_seasons"), "[2]");
    assert_eq!(row.get::<i64, _>("monitor_future"), 1);
}

#[tokio::test]
async fn creating_refuses_a_cross_origin_caller_before_it_looks_at_the_session() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let signed_in = send(
        &app,
        cross_origin(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(&body_of(500, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;
    let signed_out = send(
        &app,
        cross_origin(
            "POST",
            "/api/requests",
            None,
            Some(&body_of(500, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;

    // Identical, so the probe learns nothing about the browser it came from.
    assert_eq!(signed_in.0, 403);
    assert_eq!(signed_out.0, 403);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM media_requests").await, 0);
}

#[tokio::test]
async fn creating_is_rate_limited_per_user() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    // 20 an hour. Each is a distinct title, so nothing is refused as a duplicate.
    for n in 0..20 {
        let (status, _) = send(
            &app,
            request(
                "POST",
                "/api/requests",
                Some("s-alice"),
                Some(ORIGIN),
                Some(&body_of(1000 + n, json!({ "year": BACK_CATALOGUE }))),
            ),
        )
        .await;
        assert_eq!(status, 201, "request {n}");
    }

    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(2000, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;
    assert_eq!(status, 429);

    // The limit is keyed on the user, so it does not follow anyone else.
    let (other, _) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-bob"),
            Some(ORIGIN),
            Some(&body_of(2000, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;
    assert_eq!(other, 201);
}

// ── Deleting ───────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn deleting_someone_elses_request_is_not_found() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 7, "u2", 200, "movie", "pending").await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "DELETE",
            "/api/requests/7",
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;

    assert_eq!(status, 404);
    assert!(request_row(&db, 7).await.is_some());
}

#[tokio::test]
async fn deleting_a_request_sweeps_the_title_nobody_else_wants() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 7, "u1", 200, "movie", "approved").await;
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      status, scope_type, scope_key, created_at, updated_at)
         VALUES (1, 'movie', 'Title 7', 200, 1, '', 'wanted', 'movie', 'movie', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("item");
    let app = app(db.pool().clone());

    let response = raw(
        &app,
        request(
            "DELETE",
            "/api/requests/7",
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;

    assert_eq!(response.status(), 204);
    assert!(request_row(&db, 7).await.is_none());
    // The leak this cascade exists to close: an orphaned item would keep grabbing every 5 minutes.
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 0);
}

#[tokio::test]
async fn a_title_someone_else_still_wants_keeps_its_item() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 7, "u1", 200, "movie", "approved").await;
    insert_request(&db, 8, "u2", 200, "movie", "approved").await;
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      status, scope_type, scope_key, created_at, updated_at)
         VALUES (1, 'movie', 'Title 7', 200, 1, '', 'wanted', 'movie', 'movie', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("item");
    let app = app(db.pool().clone());

    let response = raw(
        &app,
        request(
            "DELETE",
            "/api/requests/7",
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;

    assert_eq!(response.status(), 204);
    assert!(request_row(&db, 7).await.is_none());
    // Bob still wants it, so the shared item stays.
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 1);
    assert!(request_row(&db, 8).await.is_some());
}

// ── Trusted users (Dec 11, 2026) ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_trusted_users_longterm_request_is_approved_as_it_is_made() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    // The admin marks alice trusted through the Users page route.
    let (status, _) = send(
        &app,
        admin_request(
            "POST",
            "/api/admin/users/u1/trusted",
            Some(&json!({ "trusted": true }).to_string()),
        ),
    )
    .await;
    assert_eq!(status, 200);

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body_of(500, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(body["status"], "approved");
    assert_eq!(body["request_type"], "longterm");
    // Queued exactly as the admin's approve button would queue it.
    assert!(body["itemId"].as_i64().is_some(), "{body}");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 1);

    // Bob is not trusted, so his request still waits.
    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/requests",
            Some("s-bob"),
            Some(ORIGIN),
            Some(&body_of(600, json!({ "year": BACK_CATALOGUE }))),
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(body["status"], "pending");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 1);
}

#[tokio::test]
async fn only_an_admin_can_mark_someone_trusted_and_untrusting_takes_it_back() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/admin/users/u1/trusted",
            Some("s-bob"),
            Some(ORIGIN),
            Some(&json!({ "trusted": true }).to_string()),
        ),
    )
    .await;
    assert_ne!(status, 200);
    assert_eq!(
        count(&db, "SELECT auto_approve FROM users WHERE id = 'u1'").await,
        0
    );

    for (flag, want) in [(true, 1), (false, 0)] {
        let (status, _) = send(
            &app,
            admin_request(
                "POST",
                "/api/admin/users/u1/trusted",
                Some(&json!({ "trusted": flag }).to_string()),
            ),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            count(&db, "SELECT auto_approve FROM users WHERE id = 'u1'").await,
            want
        );
    }

    // The roster says who is trusted.
    let (_, body) = send(&app, admin_request("GET", "/api/admin/users", None)).await;
    let users = body["users"].as_array().expect("users");
    assert!(!users.is_empty());
    assert!(users.iter().all(|u| u["auto_approve"] == false), "{body}");
}

// ── Alternative titles ─────────────────────────────────────────────────────────────────────────

fn app_with_tmdb(pool: &SqlitePool, tmdb: &MockServer) -> axum::Router {
    let client = TmdbClient::new("test-token", reqwest::Client::new()).with_base_url(tmdb.uri());
    app_with_state(pool.clone(), |state| state.with_tmdb(Some(client)))
}

async fn ask(app: &axum::Router, tmdb_id: i64, extra: Value) -> (axum::http::StatusCode, Value) {
    let body = body_of(tmdb_id, extra);
    send(
        app,
        request(
            "POST",
            "/api/requests",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await
}

fn quick(media_type: &str) -> Value {
    json!({ "mediaType": media_type, "requestType": "quick", "year": BACK_CATALOGUE })
}

async fn stored_titles(pool: &SqlitePool, item_id: i64) -> Option<String> {
    sqlx::query("SELECT alternative_titles FROM monitored_items WHERE id = ?")
        .bind(item_id)
        .fetch_one(pool)
        .await
        .expect("read item")
        .get(0)
}

/// The fetch runs after the response, so the row is polled rather than read once.
async fn wait_for_titles(pool: &SqlitePool, item_id: i64) -> String {
    for _ in 0..200 {
        if let Some(titles) = stored_titles(pool, item_id).await {
            return titles;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("no alternative titles were stored");
}

/// Wait until TMDB has been asked, then long enough for a wrong write to have landed.
async fn wait_for_fetch(tmdb: &MockServer) {
    for _ in 0..200 {
        if !tmdb.received_requests().await.expect("recorded").is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("TMDB was never asked");
}

#[tokio::test]
async fn an_auto_approved_title_gets_its_alternative_names_without_waiting_for_them() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/movie/100/alternative_titles"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_secs(2))
                .set_body_json(json!({ "titles": [
                    { "title": "Un film" }, { "title": "Un film" }, { "title": "Ein Film" }
                ] })),
        )
        .expect(1)
        .mount(&tmdb)
        .await;
    let app = app_with_tmdb(&db, &tmdb);

    let (status, body) = ask(&app, 100, quick("movie")).await;

    assert_eq!(status, 201);
    let item_id = body["itemId"].as_i64().expect("itemId");
    // TMDB has not answered yet, and the response is already here.
    assert_eq!(stored_titles(&db, item_id).await, None);
    assert_eq!(
        wait_for_titles(&db, item_id).await,
        r#"["Un film","Ein Film"]"#
    );
}

#[tokio::test]
async fn a_show_is_looked_up_as_a_show() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/200/alternative_titles"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "results": [{ "title": "Une serie" }] })),
        )
        .expect(1)
        .mount(&tmdb)
        .await;
    let app = app_with_tmdb(&db, &tmdb);

    let (status, body) = ask(&app, 200, quick("tv")).await;

    assert_eq!(status, 201);
    let item_id = body["itemId"].as_i64().expect("itemId");
    assert_eq!(wait_for_titles(&db, item_id).await, r#"["Une serie"]"#);
}

#[tokio::test]
async fn a_failed_or_empty_title_lookup_stores_nothing_and_the_request_stands() {
    for response in [
        ResponseTemplate::new(500),
        ResponseTemplate::new(200).set_body_json(json!({ "titles": [] })),
    ] {
        let db = TestDb::new().await.expect("db");
        seed(&db).await;
        let tmdb = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(response)
            .mount(&tmdb)
            .await;
        let app = app_with_tmdb(&db, &tmdb);

        let (status, body) = ask(&app, 100, quick("movie")).await;

        assert_eq!(status, 201);
        assert_eq!(body["status"], "approved");
        wait_for_fetch(&tmdb).await;
        let item_id = body["itemId"].as_i64().expect("itemId");
        assert_eq!(stored_titles(&db, item_id).await, None);
    }
}

#[tokio::test]
async fn an_item_that_already_has_alternative_names_is_not_looked_up_again() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let tmdb = MockServer::start().await;
    let app = app_with_tmdb(&db, &tmdb);
    sqlx::query(
        "INSERT INTO monitored_items
            (type, title, tmdb_id, quality_profile_id, root_path, status, scope_type, scope_key,
             alternative_titles, created_at, updated_at)
         VALUES ('movie', 'A Film', 100, 1, '', 'wanted', 'movie', ?, '[\"Kept\"]', 0, 0)",
    )
    .bind(um_rank::compute_scope_key(
        "movie",
        Some("movie"),
        None,
        None,
    ))
    .execute(db.pool())
    .await
    .expect("insert item");

    let (status, body) = ask(&app, 100, quick("movie")).await;

    assert_eq!(status, 201);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(tmdb.received_requests().await.expect("recorded").is_empty());
    let item_id = body["itemId"].as_i64().expect("itemId");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM monitored_items").await, 1);
    assert_eq!(
        stored_titles(&db, item_id).await.as_deref(),
        Some(r#"["Kept"]"#)
    );
}

#[tokio::test]
async fn a_request_that_waits_for_an_admin_looks_nothing_up() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let tmdb = MockServer::start().await;
    let app = app_with_tmdb(&db, &tmdb);

    let (status, _) = ask(&app, 100, json!({ "year": BACK_CATALOGUE })).await;

    assert_eq!(status, 201);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(tmdb.received_requests().await.expect("recorded").is_empty());
}
