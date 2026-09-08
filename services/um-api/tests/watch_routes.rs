//! Watch state end to end: `POST /api/media/progress` and `GET /api/media/resume`.
//!
//! Driven with `oneshot` against the real router, as `auth_routes.rs` and `media_routes.rs` are.
//! Sessions are inserted directly rather than earned through `/api/auth/login`, because these
//! tests need to name a session id and because a bcrypt verify per request would dominate the
//! runtime for no added coverage — sign-in itself is `auth_routes.rs`'s subject.
//!
//! The assertions that matter most here are the ones about *whose* row moved. These are the first
//! user-scoped writes in the service, and a handler that read a user id out of the request body
//! would pass every status-code test in this file and fail
//! `one_user_cannot_move_another_users_resume_point`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use tower::ServiceExt;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;
use um_db::testing::TestDb;

const ORIGIN: &str = "https://app.example.dev";
/// One second of playback, in the 100-nanosecond ticks every position in this app uses.
const SECOND: i64 = 10_000_000;

fn app(pool: SqlitePool) -> axum::Router {
    let auth = AuthContext {
        pool,
        proxy: ProxyConfig {
            trusted_proxy_count: 1,
        },
        admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
        origins: AllowedOrigins::new([ORIGIN]),
        secure_cookies: true,
    };
    router(Arc::new(AppState::new(auth)))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

async fn insert_user(pool: &SqlitePool, id: &str, username: &str, force_pw_change: i64) {
    sqlx::query(
        "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                            is_active, force_pw_change)
         VALUES (?, ?, ?, 'x', 'user', 0, 0, 1, ?)",
    )
    .bind(id)
    .bind(username)
    .bind(format!("{username}@example.test"))
    .bind(force_pw_change)
    .execute(pool)
    .await
    .expect("insert user");
}

/// A session that resolves as current: created now, so the rotation clock has not run out and the
/// id the test holds stays the id the server knows.
async fn insert_session(pool: &SqlitePool, id: &str, user_id: &str) {
    let now = now_ms();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, ip_address, user_agent, device_name, created_at,
                               expires_at, last_seen)
         VALUES (?, ?, '10.0.0.5', 'curl/8', 'Unknown device', ?, ?, ?)",
    )
    .bind(id)
    .bind(user_id)
    .bind(now)
    .bind(now + 30 * 24 * 60 * 60 * 1000)
    .bind(now)
    .execute(pool)
    .await
    .expect("insert session");
}

#[allow(clippy::too_many_arguments)]
async fn insert_item(
    pool: &SqlitePool,
    id: &str,
    media_type: &str,
    title: &str,
    series_id: Option<&str>,
    season: Option<i64>,
    episode: Option<i64>,
    runtime_ticks: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, series_id, season_number, episode_number,
                                  runtime_ticks, file_path, added_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, '/media/file.mkv', 0, 0)",
    )
    .bind(id)
    .bind(media_type)
    .bind(title)
    .bind(series_id)
    .bind(season)
    .bind(episode)
    .bind(runtime_ticks)
    .execute(pool)
    .await
    .expect("insert media item");
}

async fn insert_watch_state(
    pool: &SqlitePool,
    user_id: &str,
    media_id: &str,
    position_ticks: i64,
    played: i64,
    updated_at: i64,
) {
    sqlx::query(
        "INSERT INTO media_watch_state (user_id, media_id, position_ticks, played, play_count,
                                        updated_at)
         VALUES (?, ?, ?, ?, 0, ?)",
    )
    .bind(user_id)
    .bind(media_id)
    .bind(position_ticks)
    .bind(played)
    .bind(updated_at)
    .execute(pool)
    .await
    .expect("insert watch state");
}

/// A progress beacon, with every knob the tests need to vary.
fn progress_request(cookie: Option<&str>, origin: Option<&str>, body: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/media/progress")
        .header("content-type", "application/json");
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", format!("unified-session={cookie}"));
    }
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    builder.body(Body::from(body.to_string())).expect("build")
}

async fn send(pool: &SqlitePool, request: Request<Body>) -> (StatusCode, Value) {
    let response = app(pool.clone()).oneshot(request).await.expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A beacon from `s1`, the ordinary signed-in case.
async fn beacon(pool: &SqlitePool, body: Value) -> (StatusCode, Value) {
    send(
        pool,
        progress_request(Some("s1"), Some(ORIGIN), &body.to_string()),
    )
    .await
}

async fn get(pool: &SqlitePool, uri: &str, cookie: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", format!("unified-session={cookie}"));
    }
    send(pool, builder.body(Body::empty()).expect("build")).await
}

/// One user, one session, one movie with a one-hour runtime.
async fn seed(pool: &SqlitePool) {
    insert_user(pool, "u1", "joe", 0).await;
    insert_session(pool, "s1", "u1").await;
    insert_item(
        pool,
        "m1",
        "movie",
        "Arrival",
        None,
        None,
        None,
        Some(3600 * SECOND),
    )
    .await;
}

async fn watch_state(pool: &SqlitePool, user_id: &str, media_id: &str) -> Option<(i64, i64, i64)> {
    sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT position_ticks, played, play_count FROM media_watch_state
         WHERE user_id = ? AND media_id = ?",
    )
    .bind(user_id)
    .bind(media_id)
    .fetch_optional(pool)
    .await
    .expect("read watch state")
}

// -------------------------------------------------------------------------------------------
// POST /api/media/progress — who may reach it
// -------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_progress_beacon_needs_a_session() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    let (status, body) = send(
        db.pool(),
        progress_request(
            None,
            Some(ORIGIN),
            &json!({ "mediaId": "m1", "positionTicks": SECOND }).to_string(),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "Unauthorized" }));
    assert_eq!(watch_state(db.pool(), "u1", "m1").await, None);
}

#[tokio::test]
async fn a_cross_origin_beacon_is_refused_before_the_session_is_considered() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    // Signed in, wrong origin.
    let (status, body) = send(
        db.pool(),
        progress_request(
            Some("s1"),
            Some("https://evil.example"),
            &json!({ "mediaId": "m1", "positionTicks": SECOND }).to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));

    // Anonymous and cross-origin is the *same* 403, not a 401: the reference runs
    // `verifyOrigin()` above `requireAuth()`, so a cross-origin probe never learns whether the
    // browser it came from was signed in.
    let (status, body) = send(
        db.pool(),
        progress_request(
            None,
            Some("https://evil.example"),
            &json!({ "mediaId": "m1", "positionTicks": SECOND }).to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({ "error": "Forbidden" }));

    assert_eq!(watch_state(db.pool(), "u1", "m1").await, None);
}

#[tokio::test]
async fn an_account_owing_a_password_change_can_neither_report_progress_nor_resume() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 1).await;
    insert_session(db.pool(), "s1", "u1").await;
    insert_item(db.pool(), "m1", "movie", "Arrival", None, None, None, None).await;

    // The reference's `requireAuth()` funnels such a session to /change-password, so neither
    // route is reachable until the password is changed.
    let (status, _) = beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": SECOND }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(watch_state(db.pool(), "u1", "m1").await, None);

    let (status, _) = get(db.pool(), "/api/media/resume", Some("s1")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// -------------------------------------------------------------------------------------------
// POST /api/media/progress — the body
// -------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_beacon_missing_either_required_field_is_refused() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    let expected = json!({ "error": "mediaId and positionTicks are required" });
    for body in [
        json!({ "mediaId": "m1" }),
        json!({ "positionTicks": SECOND }),
        // `!mediaId` in the reference, so an empty string is as absent as a missing key.
        json!({ "mediaId": "", "positionTicks": SECOND }),
        json!({}),
    ] {
        let (status, answer) = beacon(db.pool(), body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer, expected, "{body}");
    }
    assert_eq!(watch_state(db.pool(), "u1", "m1").await, None);
}

#[tokio::test]
async fn a_body_that_is_not_json_gets_the_references_own_message() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    let (status, body) = send(
        db.pool(),
        progress_request(Some("s1"), Some(ORIGIN), "not json at all"),
    )
    .await;

    // Not axum's `Json` rejection, which renders a plain-text body no other route here produces.
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "Invalid request" }));
}

#[tokio::test]
async fn a_beacon_without_a_json_content_type_is_still_read() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    // The reference calls `req.json()`, which parses whatever the body holds and never looks at
    // the header. A content-type-gated extractor would silently answer 400 here.
    let request = Request::builder()
        .method("POST")
        .uri("/api/media/progress")
        .header("cookie", "unified-session=s1")
        .header("origin", ORIGIN)
        .body(Body::from(
            json!({ "mediaId": "m1", "positionTicks": SECOND }).to_string(),
        ))
        .expect("build");

    let (status, body) = send(db.pool(), request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(
        watch_state(db.pool(), "u1", "m1").await,
        Some((SECOND, 0, 0))
    );
}

// -------------------------------------------------------------------------------------------
// POST /api/media/progress — what it writes
// -------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_beacon_records_the_position_against_the_sessions_own_user() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    let (status, body) = beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 90 * SECOND }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));

    assert_eq!(
        watch_state(db.pool(), "u1", "m1").await,
        Some((90 * SECOND, 0, 0))
    );
}

#[tokio::test]
async fn one_user_cannot_move_another_users_resume_point() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    insert_watch_state(db.pool(), "u2", "m1", 42 * SECOND, 0, 100).await;

    // Every field a caller could use to name someone else, offered at once.
    let (status, _) = beacon(
        db.pool(),
        json!({
            "mediaId": "m1",
            "positionTicks": 5 * SECOND,
            "userId": "u2",
            "user_id": "u2",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(
        watch_state(db.pool(), "u2", "m1").await,
        Some((42 * SECOND, 0, 0)),
        "the other account's row must not have moved"
    );
    assert_eq!(
        watch_state(db.pool(), "u1", "m1").await,
        Some((5 * SECOND, 0, 0))
    );
}

#[tokio::test]
async fn marking_an_item_played_counts_a_play_and_a_later_beacon_does_not_unmark_it() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    let (status, _) = beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 3600 * SECOND, "played": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        watch_state(db.pool(), "u1", "m1").await,
        Some((3600 * SECOND, 1, 1))
    );

    // A second finish adds to the count rather than replacing it.
    beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 3600 * SECOND, "played": true }),
    )
    .await;
    assert_eq!(
        watch_state(db.pool(), "u1", "m1").await,
        Some((3600 * SECOND, 1, 2))
    );

    // An ordinary beacon arriving afterwards moves the position and nothing else — it must not
    // silently un-finish an item the player has already completed.
    beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 10 * SECOND }),
    )
    .await;
    assert_eq!(
        watch_state(db.pool(), "u1", "m1").await,
        Some((10 * SECOND, 1, 2))
    );
}

/// The history row for one (user, item), as JSON so a whole row can be asserted at once.
async fn watch_event(pool: &SqlitePool, user_id: &str, item_id: &str) -> Option<Value> {
    let row = sqlx::query(
        "SELECT item_title, series_title, item_type, season_num, episode_num, progress_pct,
                duration_sec, watched_sec, completed
         FROM watch_events WHERE user_id = ? AND item_id = ?",
    )
    .bind(user_id)
    .bind(item_id)
    .fetch_optional(pool)
    .await
    .expect("read watch event")?;

    Some(json!({
        "item_title": row.get::<String, _>("item_title"),
        "series_title": row.get::<Option<String>, _>("series_title"),
        "item_type": row.get::<String, _>("item_type"),
        "season_num": row.get::<Option<i64>, _>("season_num"),
        "episode_num": row.get::<Option<i64>, _>("episode_num"),
        "progress_pct": row.get::<Option<f64>, _>("progress_pct"),
        "duration_sec": row.get::<Option<i64>, _>("duration_sec"),
        "watched_sec": row.get::<Option<i64>, _>("watched_sec"),
        "completed": row.get::<Option<i64>, _>("completed"),
    }))
}

#[tokio::test]
async fn a_beacon_feeds_the_history_row_the_history_route_reads() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 900 * SECOND }),
    )
    .await;

    assert_eq!(
        watch_event(db.pool(), "u1", "m1").await,
        Some(json!({
            "item_title": "Arrival",
            "series_title": null,
            "item_type": "movie",
            "season_num": null,
            "episode_num": null,
            // 900s of 3600s.
            "progress_pct": 25.0,
            "duration_sec": 3600,
            "watched_sec": 900,
            "completed": 0,
        }))
    );
}

#[tokio::test]
async fn an_episodes_history_row_carries_its_series_title() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    insert_item(
        db.pool(),
        "sr1",
        "series",
        "Better Call Saul",
        None,
        None,
        None,
        None,
    )
    .await;
    insert_item(
        db.pool(),
        "e1",
        "episode",
        "Uno",
        Some("sr1"),
        Some(1),
        Some(1),
        Some(2700 * SECOND),
    )
    .await;

    beacon(
        db.pool(),
        json!({ "mediaId": "e1", "positionTicks": 2700 * SECOND, "played": true }),
    )
    .await;

    assert_eq!(
        watch_event(db.pool(), "u1", "e1").await,
        Some(json!({
            "item_title": "Uno",
            "series_title": "Better Call Saul",
            "item_type": "episode",
            "season_num": 1,
            "episode_num": 1,
            "progress_pct": 100.0,
            "duration_sec": 2700,
            "watched_sec": 2700,
            "completed": 1,
        }))
    );
}

#[tokio::test]
async fn an_item_with_no_runtime_records_no_percentage_rather_than_zero() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Unmeasured",
        None,
        None,
        None,
        None,
    )
    .await;

    beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 60 * SECOND }),
    )
    .await;

    let event = watch_event(db.pool(), "u1", "m1").await.expect("an event");
    // Null, not 0 — the activity views would render a zero as "0% of 0s".
    assert_eq!(event["progress_pct"], Value::Null);
    assert_eq!(event["duration_sec"], Value::Null);
    assert_eq!(event["watched_sec"], json!(60));
}

#[tokio::test]
async fn a_position_past_the_end_is_reported_as_a_hundred_percent() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 4000 * SECOND }),
    )
    .await;

    let event = watch_event(db.pool(), "u1", "m1").await.expect("an event");
    assert_eq!(event["progress_pct"], json!(100.0));
}

#[tokio::test]
async fn scrubbing_backwards_does_not_shrink_the_recorded_history() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 3600 * SECOND, "played": true }),
    )
    .await;
    beacon(
        db.pool(),
        json!({ "mediaId": "m1", "positionTicks": 60 * SECOND }),
    )
    .await;

    let event = watch_event(db.pool(), "u1", "m1").await.expect("an event");
    // The live position follows the player, but what was watched is monotonic.
    assert_eq!(event["watched_sec"], json!(3600));
    assert_eq!(event["completed"], json!(1));
    // The percentage is not monotonic: it tracks the current position, as the reference's does.
    // Compared with a tolerance because 60/3600 is not exact in binary.
    let pct = event["progress_pct"].as_f64().expect("a percentage");
    assert!((pct - 100.0 / 60.0).abs() < 1e-9, "{pct}");
}

#[tokio::test]
async fn an_item_outside_the_library_still_records_a_position_but_no_history() {
    let db = TestDb::new().await.unwrap();
    seed(db.pool()).await;

    let (status, body) = beacon(
        db.pool(),
        json!({ "mediaId": "ghost", "positionTicks": 30 * SECOND }),
    )
    .await;

    // History logging is best-effort in the reference and must never fail playback.
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(
        watch_state(db.pool(), "u1", "ghost").await,
        Some((30 * SECOND, 0, 0))
    );
    assert_eq!(watch_event(db.pool(), "u1", "ghost").await, None);
}

// -------------------------------------------------------------------------------------------
// GET /api/media/resume
// -------------------------------------------------------------------------------------------

/// Four items and a mixed bag of watch states for `u1`.
async fn seed_resume(pool: &SqlitePool) {
    insert_user(pool, "u1", "joe", 0).await;
    insert_session(pool, "s1", "u1").await;
    insert_user(pool, "u2", "ada", 0).await;
    insert_session(pool, "s2", "u2").await;

    insert_item(pool, "m1", "movie", "Arrival", None, None, None, None).await;
    insert_item(pool, "m2", "movie", "Zodiac", None, None, None, None).await;
    insert_item(pool, "m3", "movie", "Finished", None, None, None, None).await;
    insert_item(pool, "m4", "movie", "Never started", None, None, None, None).await;
    insert_item(pool, "sr1", "series", "A series", None, None, None, None).await;

    insert_watch_state(pool, "u1", "m1", 100, 0, 300).await;
    insert_watch_state(pool, "u1", "m2", 100, 0, 400).await;
    // Finished, so not resumable.
    insert_watch_state(pool, "u1", "m3", 100, 1, 500).await;
    // Opened but never advanced.
    insert_watch_state(pool, "u1", "m4", 0, 0, 600).await;
    // A container has no file to resume, and the type filter keeps it out.
    insert_watch_state(pool, "u1", "sr1", 100, 0, 700).await;
    // Another account's row.
    insert_watch_state(pool, "u2", "m3", 100, 0, 800).await;
}

fn titles(body: &Value) -> Vec<String> {
    body.as_array()
        .expect("array body")
        .iter()
        .map(|item| item["title"].as_str().expect("title").to_string())
        .collect()
}

#[tokio::test]
async fn resume_lists_only_what_the_caller_is_part_way_through() {
    let db = TestDb::new().await.unwrap();
    seed_resume(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/resume", Some("s1")).await;
    assert_eq!(status, StatusCode::OK);
    // Most recently touched first. A finished item, one never advanced, a series container and
    // another account's row are all absent.
    assert_eq!(titles(&body), ["Zodiac", "Arrival"]);
}

#[tokio::test]
async fn resume_is_scoped_to_the_caller() {
    let db = TestDb::new().await.unwrap();
    seed_resume(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/resume", Some("s2")).await;
    assert_eq!(status, StatusCode::OK);
    // `u2` is part-way through the item `u1` has finished, and sees only its own state.
    assert_eq!(titles(&body), ["Finished"]);
}

#[tokio::test]
async fn resume_needs_a_session() {
    let db = TestDb::new().await.unwrap();
    seed_resume(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/resume", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({ "error": "Unauthorized" }));
}

#[tokio::test]
async fn the_resume_limit_follows_the_references_number_coercion() {
    let db = TestDb::new().await.unwrap();
    seed_resume(db.pool()).await;

    // `Number('')` is 0, and `LIMIT 0` is an empty list. Preserved.
    let (_, body) = get(db.pool(), "/api/media/resume?limit=", Some("s1")).await;
    assert_eq!(titles(&body), Vec::<String>::new());

    let (_, body) = get(db.pool(), "/api/media/resume?limit=0", Some("s1")).await;
    assert_eq!(titles(&body), Vec::<String>::new());

    let (_, body) = get(db.pool(), "/api/media/resume?limit=1", Some("s1")).await;
    assert_eq!(titles(&body), ["Zodiac"]);

    // Departures, both measured against the running app rather than inferred. The reference
    // clamps with `Math.min(…, 50)` and nothing else, so a non-numeric or fractional limit
    // reaches better-sqlite3 unusable and answers 500, and a negative one becomes a negative
    // SQLite LIMIT, which means no limit at all. Here each of the three answers something a
    // caller can use.
    for uri in [
        "/api/media/resume?limit=abc",
        "/api/media/resume?limit=1.5",
        "/api/media/resume?limit=-5",
        "/api/media/resume?limit=999",
    ] {
        let (status, _) = get(db.pool(), uri, Some("s1")).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
    }
    // Non-numeric falls back to the default of 12.
    let (_, body) = get(db.pool(), "/api/media/resume?limit=abc", Some("s1")).await;
    assert_eq!(titles(&body), ["Zodiac", "Arrival"]);
    // Fractional truncates.
    let (_, body) = get(db.pool(), "/api/media/resume?limit=1.5", Some("s1")).await;
    assert_eq!(titles(&body), ["Zodiac"]);
    // Negative clamps to zero rather than reading the whole table.
    let (_, body) = get(db.pool(), "/api/media/resume?limit=-5", Some("s1")).await;
    assert_eq!(titles(&body), Vec::<String>::new());
}

#[tokio::test]
async fn the_resume_limit_is_capped_at_fifty() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    for i in 0..60 {
        let id = format!("m{i}");
        insert_item(
            db.pool(),
            &id,
            "movie",
            &format!("Film {i:02}"),
            None,
            None,
            None,
            None,
        )
        .await;
        insert_watch_state(db.pool(), "u1", &id, 100, 0, i64::from(i)).await;
    }

    let (_, body) = get(db.pool(), "/api/media/resume?limit=999", Some("s1")).await;
    assert_eq!(body.as_array().expect("array").len(), 50);

    // And the default, when nothing is asked for.
    let (_, body) = get(db.pool(), "/api/media/resume", Some("s1")).await;
    assert_eq!(body.as_array().expect("array").len(), 12);
}
