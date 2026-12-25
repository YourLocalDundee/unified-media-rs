//! The database-only `/api/media` routes in `routes::library`.
//!
//! Three auth levels in one module, so every route's gate is asserted here as well as its answer.
//! The two `PATCH` overrides are also in `refusal_ordering.rs`, which is the only place the
//! origin-before-session property is stated.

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
    insert_user(pool, "u2", "bob", 0).await;
    insert_session(pool, "s-admin", "admin1").await;
    insert_session(pool, "s-alice", "u1").await;
    insert_session(pool, "s-bob", "u2").await;
}

#[allow(clippy::too_many_arguments)]
async fn item(
    pool: &SqlitePool,
    id: &str,
    kind: &str,
    title: &str,
    series_id: Option<&str>,
    season: Option<i64>,
    episode: Option<i64>,
    poster: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, series_id, season_number, episode_number,
                                  poster_path, added_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, 0, 0)",
    )
    .bind(id)
    .bind(kind)
    .bind(title)
    .bind(series_id)
    .bind(season)
    .bind(episode)
    .bind(poster)
    .execute(pool)
    .await
    .expect("insert item");
}

async fn watched(pool: &SqlitePool, user_id: &str, media_id: &str, position: i64, played: i64) {
    sqlx::query(
        "INSERT INTO media_watch_state (user_id, media_id, position_ticks, played, play_count,
                                        updated_at)
         VALUES (?, ?, ?, ?, 0, 0)",
    )
    .bind(user_id)
    .bind(media_id)
    .bind(position)
    .bind(played)
    .execute(pool)
    .await
    .expect("insert watch state");
}

/// A series with two seasons of two episodes each, plus a numberless season row.
async fn series(pool: &SqlitePool) {
    item(
        pool,
        "show",
        "series",
        "A Show",
        None,
        None,
        None,
        Some("/show.jpg"),
    )
    .await;
    item(
        pool,
        "s1",
        "season",
        "Season 1",
        Some("show"),
        Some(1),
        None,
        None,
    )
    .await;
    item(
        pool,
        "s2",
        "season",
        "Season 2",
        Some("show"),
        Some(2),
        None,
        None,
    )
    .await;
    item(
        pool,
        "s-none",
        "season",
        "Specials",
        Some("show"),
        None,
        None,
        None,
    )
    .await;
    item(
        pool,
        "s-orphan",
        "season",
        "Lost",
        None,
        Some(1),
        None,
        None,
    )
    .await;
    // Inserted out of order, so the ORDER BY is what puts them right.
    item(
        pool,
        "e102",
        "episode",
        "A Show",
        Some("show"),
        Some(1),
        Some(2),
        None,
    )
    .await;
    item(
        pool,
        "e101",
        "episode",
        "A Show",
        Some("show"),
        Some(1),
        Some(1),
        Some("/e101.jpg"),
    )
    .await;
    item(
        pool,
        "e201",
        "episode",
        "A Show",
        Some("show"),
        Some(2),
        Some(1),
        None,
    )
    .await;
    item(
        pool,
        "e202",
        "episode",
        "A Show",
        Some("show"),
        Some(2),
        Some(2),
        None,
    )
    .await;
}

fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    request("GET", uri, cookie, None, None)
}

fn admin_get(uri: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .body(Body::empty())
        .expect("build")
}

fn admin_patch(uri: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method("PATCH")
        .uri(uri)
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .expect("build")
}

async fn app_with(pool: &SqlitePool) -> axum::Router {
    seed(pool).await;
    series(pool).await;
    app(pool.clone())
}

// ── stats ──────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn stats_count_movies_episodes_and_series_but_not_seasons() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    item(db.pool(), "m1", "movie", "A Film", None, None, None, None).await;

    let (status, body) = send(&app, admin_get("/api/media/stats")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "movies": 1, "episodes": 4, "series": 1 }));

    let (status, _) = send(&app, get("/api/media/stats", Some("s-alice"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(&app, get("/api/media/stats", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── a season's episodes ────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_seasons_episodes_come_in_order_with_the_callers_own_progress() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    watched(db.pool(), "u1", "e101", 0, 1).await;
    watched(db.pool(), "u1", "e102", 500, 0).await;
    // Somebody else's progress must not show through.
    watched(db.pool(), "u2", "e102", 900, 1).await;

    let (status, body) = send(&app, get("/api/media/seasons/s1/episodes", Some("s-alice"))).await;
    assert_eq!(status, StatusCode::OK);
    let episodes = body.as_array().expect("array");
    let ids: Vec<&str> = episodes.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["e101", "e102"]);

    assert_eq!(episodes[0]["played"], 1);
    assert_eq!(episodes[0]["position_ticks"], 0);
    assert_eq!(episodes[1]["played"], 0);
    assert_eq!(episodes[1]["position_ticks"], 500);
    // The series' poster rides along for episodes that have none of their own.
    assert_eq!(episodes[0]["poster_path"], "/e101.jpg");
    assert_eq!(episodes[1]["poster_path"], Value::Null);
    assert_eq!(episodes[1]["series_poster_path"], "/show.jpg");
    for key in [
        "title",
        "episode_title",
        "episode_number",
        "season_number",
        "overview",
        "runtime_ticks",
        "series_id",
    ] {
        assert!(episodes[0].get(key).is_some(), "missing {key}");
    }
}

#[tokio::test]
async fn a_season_that_cannot_be_placed_is_an_empty_list_not_a_404() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;

    for id in ["nope", "s-orphan", "s-none", "e101"] {
        let (status, body) = send(
            &app,
            get(
                &format!("/api/media/seasons/{id}/episodes"),
                Some("s-alice"),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{id}");
        assert_eq!(body, json!([]), "{id}");
    }
}

#[tokio::test]
async fn episodes_need_a_session() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    let (status, _) = send(&app, get("/api/media/seasons/s1/episodes", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── a series' seasons and episodes ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_series_seasons_are_counted_from_its_episodes_without_a_session() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;

    let (status, body) = send(&app, get("/api/media/series/show/seasons", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!([
            { "season_number": 1, "episode_count": 2, "poster_path": "/e101.jpg" },
            // No episode of this one has a poster, so it is the show's.
            { "season_number": 2, "episode_count": 2, "poster_path": "/show.jpg" },
        ])
    );
    let (status, body) = send(&app, get("/api/media/series/nope/seasons", None)).await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
}

#[tokio::test]
async fn a_series_episodes_are_public_and_carry_progress_only_for_a_viewer() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    watched(db.pool(), "u1", "e102", 500, 0).await;
    let ids = |body: &Value| -> Vec<String> {
        body.as_array()
            .expect("array")
            .iter()
            .map(|e| e["id"].as_str().unwrap().to_owned())
            .collect()
    };

    let uri = "/api/media/series/show/episodes?season=1";
    let (status, body) = send(&app, get(uri, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&body), ["e101", "e102"]);
    assert_eq!(body[1]["position_ticks"], 0);
    // Clients pick the playable rows by it.
    assert_eq!(body[0]["type"], "episode");
    assert_eq!(body[1]["series_poster_path"], "/show.jpg");

    let (_, body) = send(&app, get(uri, Some("s-alice"))).await;
    assert_eq!(body[1]["position_ticks"], 500);

    // Without a season, or with something that is not one, the whole series in order.
    for uri in [
        "/api/media/series/show/episodes",
        "/api/media/series/show/episodes?season=x",
    ] {
        let (_, body) = send(&app, get(uri, None)).await;
        assert_eq!(ids(&body), ["e101", "e102", "e201", "e202"], "{uri}");
    }
}

// ── next episode ───────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_next_episode_crosses_into_the_next_season() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;

    let (status, body) = send(&app, get("/api/media/series/e102/next-episode", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "id": "e201", "title": "A Show", "seasonEpisode": "S02 E01" })
    );
}

#[tokio::test]
async fn the_next_episode_skips_what_the_viewer_has_already_finished() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    watched(db.pool(), "u1", "e102", 0, 1).await;
    watched(db.pool(), "u1", "e201", 0, 1).await;

    let (_, body) = send(
        &app,
        get("/api/media/series/e101/next-episode", Some("s-alice")),
    )
    .await;
    assert_eq!(body["id"], "e202");

    // Only for that viewer: anonymous and another user still get the next in order.
    let (_, body) = send(&app, get("/api/media/series/e101/next-episode", None)).await;
    assert_eq!(body["id"], "e102");
    let (_, body) = send(
        &app,
        get("/api/media/series/e101/next-episode", Some("s-bob")),
    )
    .await;
    assert_eq!(body["id"], "e102");
}

#[tokio::test]
async fn no_next_episode_is_null() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;

    // The last episode, a series id (the route wants an episode), and an unknown id.
    for id in ["e202", "show", "nope"] {
        let (status, body) = send(
            &app,
            get(&format!("/api/media/series/{id}/next-episode"), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{id}");
        assert_eq!(body, Value::Null, "{id}");
    }
}

#[tokio::test]
async fn an_episode_without_numbers_has_no_season_episode_label() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    item(
        db.pool(),
        "e-bonus",
        "episode",
        "Bonus",
        Some("show"),
        Some(3),
        None,
        None,
    )
    .await;

    let (_, body) = send(&app, get("/api/media/series/e202/next-episode", None)).await;
    assert_eq!(body["id"], "e-bonus");
    // Absent, not null: the reference's `undefined` is dropped by JSON.stringify.
    assert!(body.get("seasonEpisode").is_none(), "{body}");
}

// ── match-torrent ──────────────────────────────────────────────────────────────────────────────

async fn matched(app: &axum::Router, name: &str) -> Value {
    let uri = format!("/api/media/match-torrent?name={}", urlencode(name));
    let (status, body) = send(app, get(&uri, Some("s-alice"))).await;
    assert_eq!(status, StatusCode::OK, "{name}");
    body
}

fn urlencode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn a_release_name_finds_the_title_it_names() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    item(
        db.pool(),
        "m1",
        "movie",
        "The Matrix",
        None,
        None,
        None,
        None,
    )
    .await;

    assert_eq!(
        matched(&app, "The.Matrix.1080p.BluRay.x264-GRP").await,
        json!({ "id": "m1", "title": "The Matrix" })
    );
    assert_eq!(matched(&app, "the matrix").await["id"], "m1");
}

/// Real release names: a year or an episode number after the title.
#[tokio::test]
async fn a_year_or_an_episode_number_does_not_hide_the_title() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    for (id, kind, title, year) in [
        ("r-m1", "movie", "The Matrix", 1999),
        ("r-m2", "movie", "Blade Runner 2049", 2017),
        ("r-m3", "movie", "It", 2017),
        ("r-m4", "movie", "Dune", 1984),
        ("r-m5", "movie", "Dune", 2021),
        ("r-s1", "series", "Marvel's Agents of S.H.I.E.L.D.", 2013),
        ("r-s2", "series", "Pok\u{e9}mon", 1997),
    ] {
        sqlx::query(
            "INSERT INTO media_items (id, type, title, year, added_at, updated_at)
             VALUES (?, ?, ?, ?, 0, 0)",
        )
        .bind(id)
        .bind(kind)
        .bind(title)
        .bind(year)
        .execute(db.pool())
        .await
        .expect("insert item");
    }
    for (name, id) in [
        ("The.Matrix.1999.1080p.BluRay.x264-GRP", "r-m1"),
        ("Blade.Runner.2049.2017.2160p.UHD", "r-m2"),
        ("It.2017.1080p.WEB-DL", "r-m3"),
        ("Dune.1984.1080p.BluRay", "r-m4"),
        ("Dune (2021) [2160p]", "r-m5"),
        ("Marvels.Agents.of.S.H.I.E.L.D.S02E05.720p.HDTV", "r-s1"),
        ("Pokemon.S01.1080p.WEB-DL", "r-s2"),
    ] {
        assert_eq!(matched(&app, name).await["id"], id, "{name}");
    }
    // A remake that is not in the library is not the one that is.
    for name in ["The.Matrix.2031.1080p", "Itchy.S01E01.720p", "2017.1080p"] {
        assert_eq!(matched(&app, name).await, Value::Null, "{name}");
    }
}

#[tokio::test]
async fn every_kind_of_miss_is_null() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    item(
        db.pool(),
        "m1",
        "movie",
        "The Matrix",
        None,
        None,
        None,
        None,
    )
    .await;

    // No match, all tokens, and too long.
    assert_eq!(matched(&app, "Some.Other.Film.720p").await, Value::Null);
    assert_eq!(matched(&app, "1080p.BluRay").await, Value::Null);
    assert_eq!(matched(&app, &"a".repeat(301)).await, Value::Null);
    // No name at all.
    let (status, body) = send(&app, get("/api/media/match-torrent", Some("s-alice"))).await;
    assert_eq!((status, body), (StatusCode::OK, Value::Null));
}

/// The cap is `String.length`, which counts UTF-16 units: 150 astral characters are 300 units and
/// pass, one more is 302 and does not.
#[tokio::test]
async fn the_length_cap_counts_utf16_units() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    let title = "🎬".repeat(150);
    item(
        db.pool(),
        "m-emoji",
        "movie",
        &title,
        None,
        None,
        None,
        None,
    )
    .await;

    assert_eq!(matched(&app, &title).await["id"], "m-emoji");
    assert_eq!(matched(&app, &"🎬".repeat(151)).await, Value::Null);
}

/// A `%` in a release name matches a literal `%`, not every title in the library.
#[tokio::test]
async fn a_wildcard_in_the_name_does_not_widen_the_match() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    item(
        db.pool(),
        "m1",
        "movie",
        "The Matrix",
        None,
        None,
        None,
        None,
    )
    .await;

    assert_eq!(matched(&app, "%").await, Value::Null);
    item(
        db.pool(),
        "m2",
        "movie",
        "100% Wolf",
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(matched(&app, "100%").await["id"], "m2");
}

#[tokio::test]
async fn matching_needs_a_session() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    let (status, _) = send(&app, get("/api/media/match-torrent?name=x", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── display mode ───────────────────────────────────────────────────────────────────────────────

async fn display_mode(pool: &SqlitePool, tmdb_id: i64) -> Option<String> {
    sqlx::query_scalar("SELECT mode FROM show_display_prefs WHERE tmdb_id = ?")
        .bind(tmdb_id)
        .fetch_optional(pool)
        .await
        .expect("read display mode")
}

#[tokio::test]
async fn a_display_mode_is_set_and_then_replaced() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;

    let (status, body) = send(
        &app,
        admin_patch("/api/media/display-mode/1399", r#"{"mode":"arcs"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "tmdbId": 1399, "mode": "arcs" }));
    assert_eq!(display_mode(db.pool(), 1399).await.as_deref(), Some("arcs"));

    // `parseInt`, so trailing junk after the digits is ignored.
    let (status, body) = send(
        &app,
        admin_patch("/api/media/display-mode/1399x", r#"{"mode":"seasons"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tmdbId"], 1399);
    assert_eq!(
        display_mode(db.pool(), 1399).await.as_deref(),
        Some("seasons")
    );
}

#[tokio::test]
async fn a_display_mode_has_to_be_one_of_the_two() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;

    let (status, body) = send(
        &app,
        admin_patch("/api/media/display-mode/abc", r#"{"mode":"arcs"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid tmdbId");

    for bad in [
        "",
        "null",
        "[]",
        r#"{}"#,
        r#"{"mode":"ARCS"}"#,
        r#"{"mode":1}"#,
    ] {
        let (status, body) = send(&app, admin_patch("/api/media/display-mode/5", bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        assert_eq!(body["error"], "mode must be 'arcs' or 'seasons'", "{bad:?}");
    }
    assert_eq!(display_mode(db.pool(), 5).await, None);
}

// ── subtitle numbering ─────────────────────────────────────────────────────────────────────────

async fn want(pool: &SqlitePool, media_item_id: &str, status: &str) {
    sqlx::query(
        "INSERT INTO subtitle_wants (media_item_id, title, status, created_at, updated_at)
         VALUES (?, 'x', ?, 0, 0)",
    )
    .bind(media_item_id)
    .bind(status)
    .execute(pool)
    .await
    .expect("insert want");
}

async fn numbering(pool: &SqlitePool, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT subtitle_numbering FROM media_items WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read numbering")
}

/// The reference's query for this panel cannot run — see `queries::library::numbering_panel` —
/// so this pins what it was written to return.
#[tokio::test]
async fn the_numbering_panel_lists_series_with_skips_or_a_settled_mode() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    want(db.pool(), "e101", "skipped").await;
    want(db.pool(), "e102", "downloaded").await;

    item(db.pool(), "busy", "series", "Busy", None, None, None, None).await;
    item(
        db.pool(),
        "b1",
        "episode",
        "Busy",
        Some("busy"),
        Some(1),
        Some(1),
        None,
    )
    .await;
    item(
        db.pool(),
        "b2",
        "episode",
        "Busy",
        Some("busy"),
        Some(1),
        Some(2),
        None,
    )
    .await;
    want(db.pool(), "b1", "skipped").await;
    want(db.pool(), "b2", "skipped").await;

    item(
        db.pool(),
        "settled",
        "series",
        "Settled",
        None,
        None,
        None,
        None,
    )
    .await;
    sqlx::query("UPDATE media_items SET subtitle_numbering = 'absolute' WHERE id = 'settled'")
        .execute(db.pool())
        .await
        .expect("settle");
    // Neither skipped nor settled: not listed.
    item(
        db.pool(),
        "quiet",
        "series",
        "Quiet",
        None,
        None,
        None,
        None,
    )
    .await;

    let (status, body) = send(&app, admin_get("/api/media/series/subtitle-numbering")).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().expect("array");
    let ids: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["busy", "show", "settled"], "most-skipped first");

    assert_eq!(rows[1]["skipped_count"], 1);
    assert_eq!(rows[1]["total_count"], 2);
    assert_eq!(rows[1]["subtitle_numbering"], Value::Null);
    assert_eq!(rows[2]["subtitle_numbering"], "absolute");
    assert_eq!(rows[2]["skipped_count"], 0);
    assert!(rows[0].get("tmdb_id").is_some());
    assert_eq!(rows[0]["title"], "Busy");

    let (status, _) = send(
        &app,
        get("/api/media/series/subtitle-numbering", Some("s-alice")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn numbering_is_set_and_cleared_on_a_series() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;
    let uri = "/api/media/series/show/subtitle-numbering";

    let (status, body) = send(&app, admin_patch(uri, r#"{"mode":"absolute"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "id": "show", "mode": "absolute" }));
    assert_eq!(
        numbering(db.pool(), "show").await.as_deref(),
        Some("absolute")
    );

    // null clears back to auto-detect, and says so.
    let (status, body) = send(&app, admin_patch(uri, r#"{"mode":null}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "id": "show", "mode": null }));
    assert_eq!(numbering(db.pool(), "show").await, None);
}

#[tokio::test]
async fn numbering_refuses_what_is_not_a_mode_or_not_a_series() {
    let db = TestDb::new().await.expect("db");
    let app = app_with(db.pool()).await;

    let (status, body) = send(
        &app,
        admin_patch("/api/media/series/show/subtitle-numbering", "{not json"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid request body");

    // Absent is not null, and a JSON null body — a 500 in the reference — is a refusal here.
    for bad in [r#"{}"#, r#"{"mode":"seasons"}"#, "null", "[]"] {
        let (status, body) = send(
            &app,
            admin_patch("/api/media/series/show/subtitle-numbering", bad),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(
            body["error"], "mode must be 'season', 'absolute', or null",
            "{bad}"
        );
    }

    // An episode is a media item but not a series.
    let (status, body) = send(
        &app,
        admin_patch(
            "/api/media/series/e101/subtitle-numbering",
            r#"{"mode":"season"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Series not found");
}
