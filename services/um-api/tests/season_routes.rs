//! Admin season and arc grabs: `POST /api/grab/season` and `GET /api/grab/season/status`.
//!
//! This route bypasses the request and approval flow and commands the download client directly, so
//! most of what is asserted here is what it refuses. The `episodes` fan-out needs an indexer and a
//! download client the test router has neither of; everything up to that point is covered, and the
//! `auto` mode — which deliberately searches nothing — is covered end to end.

mod common;

use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use sqlx::{Row, SqlitePool};
use um_db::testing::TestDb;

use common::*;

async fn seed(pool: &SqlitePool) {
    insert_user(pool, "u1", "alice", 0).await;
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_session(pool, "s-alice", "u1").await;
    insert_session(pool, "s-admin", "admin1").await;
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

async fn insert_episode_item(
    pool: &SqlitePool,
    id: i64,
    tmdb_id: i64,
    episodes: &str,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      monitored, status, scope_type, scope_episodes, scope_key,
                                      language, audio_mode, created_at, updated_at)
         VALUES (?, 'tv', 'A Show', ?, 1, '', 1, ?, 'episodes', ?, ?, 'any', 'any', 0, 0)",
    )
    .bind(id)
    .bind(tmdb_id)
    .bind(status)
    .bind(episodes)
    .bind(format!("key-{id}"))
    .execute(pool)
    .await
    .expect("insert item");
}

// ── Grabbing ───────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_season_grab_is_admin_only_and_refuses_the_origin_first() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let body = json!({ "tmdbId": 55, "title": "A Show", "seasonNumber": 2 }).to_string();
    let (as_user, _) = send(
        &app,
        request(
            "POST",
            "/api/grab/season",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&body),
        ),
    )
    .await;
    let (cross, _) = send(
        &app,
        cross_origin("POST", "/api/grab/season", Some("s-admin"), Some(&body)),
    )
    .await;

    assert_eq!(as_user, 403);
    assert_eq!(cross, 403);
    // Nothing was queued by either.
    let items: i64 = sqlx::query("SELECT COUNT(*) FROM monitored_items")
        .fetch_one(db.pool())
        .await
        .expect("count")
        .get(0);
    assert_eq!(items, 0);
}

#[tokio::test]
async fn a_grab_needs_a_title_and_a_scope() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for (body, expected) in [
        (
            json!({ "title": "A Show", "seasonNumber": 2 }),
            "tmdbId and title are required",
        ),
        (
            json!({ "tmdbId": 55, "seasonNumber": 2 }),
            "tmdbId and title are required",
        ),
        (
            json!({ "tmdbId": 55, "title": "A Show" }),
            "Either seasonNumber or arc is required",
        ),
        // Season 0 is not a season.
        (
            json!({ "tmdbId": 55, "title": "A Show", "seasonNumber": 0 }),
            "Either seasonNumber or arc is required",
        ),
    ] {
        let (status, payload) = send(
            &app,
            admin("POST", "/api/grab/season", Some(&body.to_string())),
        )
        .await;
        assert_eq!(status, 400, "body {body}");
        assert_eq!(payload["error"], expected);
    }
}

#[tokio::test]
async fn auto_mode_queues_the_item_and_searches_nothing() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/grab/season",
            Some(&json!({ "tmdbId": 55, "title": "A Show", "seasonNumber": 2 }).to_string()),
        ),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["result"], "pending_confirm");
    let item_id = body["itemId"].as_i64().expect("itemId");

    // Created `wanted` with the season scope: the confirmation modal does the pack search, and
    // cancelling there leaves this for the grab tick.
    let row =
        sqlx::query("SELECT status, scope_type, scope_seasons FROM monitored_items WHERE id = ?")
            .bind(item_id)
            .fetch_one(db.pool())
            .await
            .expect("item");
    assert_eq!(row.get::<String, _>("status"), "wanted");
    assert_eq!(row.get::<String, _>("scope_type"), "seasons");
    assert_eq!(row.get::<String, _>("scope_seasons"), "[2]");
}

#[tokio::test]
async fn an_arc_grab_carries_its_label_and_episodes() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/grab/season",
            Some(
                &json!({
                    "tmdbId": 55,
                    "title": "One Piece",
                    "arc": { "name": "Impel Down", "episodes": [{ "s": 13, "e": 422 }] },
                })
                .to_string(),
            ),
        ),
    )
    .await;

    assert_eq!(status, 200);
    let item_id = body["itemId"].as_i64().expect("itemId");
    let row = sqlx::query(
        "SELECT scope_type, scope_episodes, scope_label FROM monitored_items WHERE id = ?",
    )
    .bind(item_id)
    .fetch_one(db.pool())
    .await
    .expect("item");
    assert_eq!(row.get::<String, _>("scope_type"), "episodes");
    assert!(row.get::<String, _>("scope_episodes").contains("422"));
    assert_eq!(
        row.get::<Option<String>, _>("scope_label").as_deref(),
        Some("Impel Down")
    );
}

#[tokio::test]
async fn an_arc_wins_over_a_season_number() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (_, body) = send(
        &app,
        admin(
            "POST",
            "/api/grab/season",
            Some(
                &json!({
                    "tmdbId": 55, "title": "One Piece", "seasonNumber": 13,
                    "arc": { "name": "Impel Down", "episodes": [{ "s": 13, "e": 422 }] },
                })
                .to_string(),
            ),
        ),
    )
    .await;

    let item_id = body["itemId"].as_i64().expect("itemId");
    let scope: String = sqlx::query("SELECT scope_type FROM monitored_items WHERE id = ?")
        .bind(item_id)
        .fetch_one(db.pool())
        .await
        .expect("item")
        .get(0);
    assert_eq!(scope, "episodes");
}

#[tokio::test]
async fn a_grab_leaves_an_approved_request_behind() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    send(
        &app,
        admin(
            "POST",
            "/api/grab/season",
            Some(&json!({ "tmdbId": 55, "title": "A Show", "seasonNumber": 2 }).to_string()),
        ),
    )
    .await;

    // So an admin's direct grab still shows on the Requests page, at the scope it was grabbed at.
    let row = sqlx::query("SELECT user_id, status, scope_type, scope_seasons FROM media_requests")
        .fetch_one(db.pool())
        .await
        .expect("request");
    assert_eq!(row.get::<String, _>("user_id"), "admin1");
    assert_eq!(row.get::<String, _>("status"), "approved");
    assert_eq!(row.get::<String, _>("scope_seasons"), "[2]");
}

#[tokio::test]
async fn a_second_grab_updates_the_request_rather_than_colliding() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for season in [2, 3] {
        let (status, _) = send(
            &app,
            admin(
                "POST",
                "/api/grab/season",
                Some(
                    &json!({ "tmdbId": 55, "title": "A Show", "seasonNumber": season }).to_string(),
                ),
            ),
        )
        .await;
        assert_eq!(status, 200, "season {season}");
    }

    // One row, pointed at what was grabbed most recently — not a UNIQUE violation.
    let rows: i64 = sqlx::query("SELECT COUNT(*) FROM media_requests")
        .fetch_one(db.pool())
        .await
        .expect("count")
        .get(0);
    assert_eq!(rows, 1);
    let seasons: String = sqlx::query("SELECT scope_seasons FROM media_requests")
        .fetch_one(db.pool())
        .await
        .expect("row")
        .get(0);
    assert_eq!(seasons, "[3]");
}

#[tokio::test]
async fn an_override_url_must_be_a_magnet_or_http() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for url in ["file:///etc/passwd", "ftp://example.test/x", ""] {
        let (status, body) = send(
            &app,
            admin(
                "POST",
                "/api/grab/season",
                Some(
                    &json!({
                        "tmdbId": 55, "title": "A Show", "seasonNumber": 2,
                        "override": { "magnetUrl": url },
                    })
                    .to_string(),
                ),
            ),
        )
        .await;
        assert_eq!(status, 400, "url {url:?}");
        assert!(body["error"]
            .as_str()
            .expect("error")
            .contains("magnet link or http(s)"));
    }
}

// ── Status ─────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn season_status_needs_both_parameters() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    for uri in [
        "/api/grab/season/status",
        "/api/grab/season/status?tmdbId=55",
        "/api/grab/season/status?season=2",
        "/api/grab/season/status?tmdbId=abc&season=2",
    ] {
        let (status, _) = send(&app, admin("GET", uri, None)).await;
        assert_eq!(status, 400, "uri {uri}");
    }
}

#[tokio::test]
async fn season_status_counts_only_this_seasons_episodes() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    insert_episode_item(&db, 1, 55, r#"[{"s":2,"e":1}]"#, "grabbed").await;
    insert_episode_item(&db, 2, 55, r#"[{"s":2,"e":2}]"#, "imported").await;
    insert_episode_item(&db, 3, 55, r#"[{"s":2,"e":3}]"#, "wanted").await;
    // Another season, and a row whose scope column will not parse.
    insert_episode_item(&db, 4, 55, r#"[{"s":3,"e":1}]"#, "grabbed").await;
    insert_episode_item(&db, 5, 55, "not json", "grabbed").await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin("GET", "/api/grab/season/status?tmdbId=55&season=2", None),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["total"], 3);
    // Both grabbed and imported count as done.
    assert_eq!(body["grabbed"], 2);
}

#[tokio::test]
async fn season_status_is_admin_only() {
    let db = TestDb::new().await.expect("db");
    seed(&db).await;
    let app = app(db.pool().clone());

    let (status, _) = send(
        &app,
        request(
            "GET",
            "/api/grab/season/status?tmdbId=55&season=2",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, 403);
}
