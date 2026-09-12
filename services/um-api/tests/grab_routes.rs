//! Grab confirmation end to end: `/api/grab/candidates` and `/api/grab/confirm`.
//!
//! The test router has no indexer and no download client, which bounds what this file can reach:
//! everything up to the point a search would run, plus the whole cached-candidates path, which
//! needs neither. That is the half worth the most anyway — every guard on `confirm` runs before
//! the search, and the guards are what stand between a signed-in stranger and a write to the
//! download client. A request that gets as far as the search answers 503, and this file uses that
//! as the marker for "every check passed".

mod common;

use serde_json::json;
use sqlx::SqlitePool;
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

async fn insert_item(pool: &SqlitePool, id: i64, tmdb_id: i64, status: &str, scope_type: &str) {
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      monitored, status, scope_type, scope_key, language,
                                      audio_mode, created_at, updated_at)
         VALUES (?, 'movie', 'A Film', ?, 1, '', 1, ?, ?, ?, 'any', 'any', 0, 0)",
    )
    .bind(id)
    .bind(tmdb_id)
    .bind(status)
    .bind(scope_type)
    // The scope key stands in for the scope, so two rows for one title stay distinct under
    // UNIQUE(tmdb_id, type, scope_key) the way real differing scopes would.
    .bind(scope_type)
    .execute(pool)
    .await
    .expect("insert item");
}

/// A request tying `user_id` to a title, which is what a non-admin confirm needs.
async fn insert_request(pool: &SqlitePool, id: i64, user_id: &str, tmdb_id: i64) {
    sqlx::query(
        "INSERT INTO media_requests
            (id, user_id, tmdb_id, media_type, title, status, request_type, request_method,
             language, audio_mode, created_at, updated_at)
         VALUES (?, ?, ?, 'movie', 'A Film', 'approved', 'longterm', 'auto-pick',
                 'any', 'any', 0, 0)",
    )
    .bind(id)
    .bind(user_id)
    .bind(tmdb_id)
    .execute(pool)
    .await
    .expect("insert request");
}

async fn insert_results(pool: &SqlitePool, item_id: i64, candidates: &str, selected: Option<&str>) {
    sqlx::query(
        "INSERT INTO grab_results (monitored_item_id, searched_at, candidates, selected_hash,
                                   total_found, skip_reason)
         VALUES (?, 100, ?, ?, 2, NULL)",
    )
    .bind(item_id)
    .bind(candidates)
    .bind(selected)
    .execute(pool)
    .await
    .expect("insert grab results");
}

fn release(seeders: i64) -> serde_json::Value {
    json!({
        "title": "A.Film.1999.1080p",
        "infoHash": "abc123",
        "magnetUrl": "magnet:?xt=1",
        "downloadUrl": "",
        "size": 1024,
        "seeders": seeders,
        "indexerName": "Some Indexer",
    })
}

// ── Candidates ─────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn candidates_need_a_session() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request("GET", "/api/grab/candidates?itemId=1", None, None, None),
    )
    .await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn candidates_need_something_to_look_up() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request("GET", "/api/grab/candidates", Some("s-alice"), None, None),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "itemId or (tmdbId & type) is required");

    // A tmdbId without a type is not enough either.
    let (partial, _) = send(
        &app,
        request(
            "GET",
            "/api/grab/candidates?tmdbId=55",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(partial, 400);
}

#[tokio::test]
async fn an_item_that_does_not_exist_is_not_found() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "GET",
            "/api/grab/candidates?itemId=999",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_never_searched_item_asks_the_client_to_refresh() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "wanted", "movie").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/grab/candidates?itemId=1",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(status, 200);
    // Expected for the create-then-confirm flows, not an error state.
    assert_eq!(body["needsSearch"], true);
    assert!(body["tier1"].as_array().expect("tier1").is_empty());
    assert_eq!(body["itemId"], 1);
    assert_eq!(body["language"], "any");
    assert_eq!(body["profileId"], 1);
}

#[tokio::test]
async fn cached_candidates_split_into_two_tiers_by_score() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "wanted", "movie").await;
    let candidates = json!([
        { "result": { "title": "healthy-low", "seeders": 5 }, "score": 10, "selected": false },
        { "result": { "title": "healthy-high", "seeders": 8 }, "score": 90, "selected": true },
        { "result": { "title": "gated", "seeders": 9 }, "score": 99, "gates": ["too_big"] },
        { "result": { "title": "dead", "seeders": 0 }, "score": 50 },
    ])
    .to_string();
    insert_results(&db, 1, &candidates, Some("abc123")).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/grab/candidates?itemId=1",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["needsSearch"], false);
    assert_eq!(body["selectedHash"], "abc123");

    let tier1 = body["tier1"].as_array().expect("tier1");
    assert_eq!(tier1.len(), 2, "healthy and ungated only");
    // Highest score first.
    assert_eq!(tier1[0]["result"]["title"], "healthy-high");
    assert_eq!(tier1[1]["result"]["title"], "healthy-low");

    // Gated and dead both land in tier 2, revealed only on an explicit opt-in.
    let tier2 = body["tier2"].as_array().expect("tier2");
    assert_eq!(tier2.len(), 2);
    assert_eq!(tier2[0]["result"]["title"], "gated");
}

#[tokio::test]
async fn an_unreadable_results_row_is_an_empty_picker_not_a_crash() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "wanted", "movie").await;
    insert_results(&db, 1, "not json at all", None).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/grab/candidates?itemId=1",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert!(body["tier1"].as_array().expect("tier1").is_empty());
}

#[tokio::test]
async fn resolving_by_tmdb_picks_the_liveliest_most_specific_item() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    // The stale whole-series container is older, so an `ORDER BY id` would return it.
    insert_item(&db, 1, 55, "imported", "full").await;
    insert_item(&db, 9, 55, "wanted", "episodes").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/grab/candidates?tmdbId=55&type=movie",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["itemId"], 9);
}

// ── Confirm ────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn confirming_refuses_a_cross_origin_caller_before_the_session() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let body = json!({ "itemId": 1, "release": release(5) }).to_string();
    let signed_in = send(
        &app,
        cross_origin("POST", "/api/grab/confirm", Some("s-alice"), Some(&body)),
    )
    .await;
    let signed_out = send(
        &app,
        cross_origin("POST", "/api/grab/confirm", None, Some(&body)),
    )
    .await;

    assert_eq!(signed_in.0, 403);
    assert_eq!(signed_out.0, 403);
    assert_eq!(signed_in.1, signed_out.1);
}

#[tokio::test]
async fn confirming_needs_a_valid_release() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "wanted", "movie").await;
    insert_request(&db, 1, "u1", 55).await;
    let app = app(db.pool().clone());

    let mut incomplete = release(5);
    incomplete
        .as_object_mut()
        .expect("object")
        .remove("indexerName");

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/grab/confirm",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&json!({ "itemId": 1, "release": incomplete }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 400);
    assert_eq!(body["error"], "A valid release object is required");
}

#[tokio::test]
async fn a_stranger_cannot_grab_a_title_they_never_asked_for() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "wanted", "movie").await;
    // The request belongs to alice; bob is signed in and has none.
    insert_request(&db, 1, "u1", 55).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/grab/confirm",
            Some("s-bob"),
            Some(ORIGIN),
            Some(&json!({ "itemId": 1, "release": release(5) }).to_string()),
        ),
    )
    .await;

    // A monitored item has no owner, so without this check any signed-in user could grab anything.
    assert_eq!(status, 403);
    assert_eq!(body["error"], "Forbidden");
}

#[tokio::test]
async fn an_admin_needs_no_request_of_their_own() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "wanted", "movie").await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/grab/confirm",
            Some("s-admin"),
            Some(ORIGIN),
            Some(&json!({ "itemId": 1, "release": release(5) }).to_string()),
        ),
    )
    .await;

    // Past every guard and into the search, which this router has no indexer for.
    assert_eq!(status, 503);
}

#[tokio::test]
async fn an_item_already_downloading_refuses_a_second_release() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_request(&db, 1, "u1", 55).await;
    let app = app(db.pool().clone());

    for (id, status_value) in [(1_i64, "grabbing"), (2, "grabbed")] {
        insert_item(&db, id, 55 + id, status_value, "movie").await;
        insert_request(&db, 10 + id, "u1", 55 + id).await;
        let (status, body) = send(
            &app,
            request(
                "POST",
                "/api/grab/confirm",
                Some("s-alice"),
                Some(ORIGIN),
                Some(&json!({ "itemId": id, "release": release(5) }).to_string()),
            ),
        )
        .await;

        // The other half of the 2026-08-16 double-grab.
        assert_eq!(status, 409, "status {status_value}");
        assert!(body["error"]
            .as_str()
            .expect("error")
            .contains("already in progress"));
    }
}

#[tokio::test]
async fn an_admin_can_force_a_regrab_but_a_user_cannot() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "grabbed", "movie").await;
    insert_request(&db, 1, "u1", 55).await;
    let app = app(db.pool().clone());

    let body = json!({ "itemId": 1, "release": release(5), "force": true }).to_string();

    let (as_user, _) = send(
        &app,
        request(
            "POST",
            "/api/grab/confirm",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await;
    let (as_admin, _) = send(
        &app,
        request(
            "POST",
            "/api/grab/confirm",
            Some("s-admin"),
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await;

    // `force` is admin-only: a user is still held at the conflict.
    assert_eq!(as_user, 409);
    // The admin gets past it and reaches the search.
    assert_eq!(as_admin, 503);
}

#[tokio::test]
async fn confirming_is_rate_limited_per_user() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_item(&db, 1, 55, "grabbing", "movie").await;
    insert_request(&db, 1, "u1", 55).await;
    let app = app(db.pool().clone());

    let body = json!({ "itemId": 1, "release": release(5) }).to_string();
    // The 409 below is reached only because the limiter let the call through.
    for n in 0..20 {
        let (status, _) = send(
            &app,
            request(
                "POST",
                "/api/grab/confirm",
                Some("s-alice"),
                Some(ORIGIN),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(status, 409, "attempt {n}");
    }

    let (status, payload) = send(
        &app,
        request(
            "POST",
            "/api/grab/confirm",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await;
    assert_eq!(status, 429);
    assert!(payload["error"]
        .as_str()
        .expect("error")
        .contains("Too many grab attempts"));
}
