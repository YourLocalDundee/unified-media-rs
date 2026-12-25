//! The admin dashboard: stats, the monitoring roster, the two feeds, and the two CSV exports.
//!
//! The exports are most of this file, and for one reason: **a CSV is opened in a spreadsheet, and
//! a spreadsheet executes a cell that starts with `=`.** A display name somebody chose is in that
//! file, so the neutralisation is a security property rather than a formatting preference, and it
//! is asserted end to end here as well as as a unit in `routes::admin`.
//!
//! The two exports do not share an encoder, because the reference's do not: the activity export
//! quotes every cell with `JSON.stringify` and the audit export quotes only cells that need it,
//! doubling internal quotes the way CSV actually specifies. Both are reproduced, differences and
//! all, and the tests say which is which so a later tidy-up is a deliberate act.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sqlx::SqlitePool;
use um_db::testing::TestDb;

use common::*;

async fn seed(pool: &SqlitePool) {
    insert_user_as(pool, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_user(pool, "u1", "alice", 0).await;
    insert_user(pool, "u2", "bob", 0).await;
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

async fn insert_watch(
    pool: &SqlitePool,
    user_id: &str,
    title: &str,
    started_at: i64,
    watched_sec: i64,
) {
    sqlx::query(
        "INSERT INTO watch_events (user_id, item_id, item_title, item_type, started_at,
                                   watched_sec, duration_sec, completed, progress_pct)
         VALUES (?, ?, ?, 'movie', ?, ?, 7200, 0, 50.0)",
    )
    .bind(user_id)
    .bind(format!("item-{started_at}"))
    .bind(title)
    .bind(started_at)
    .bind(watched_sec)
    .execute(pool)
    .await
    .expect("insert watch");
}

async fn insert_audit(pool: &SqlitePool, user_id: Option<&str>, event: &str, created_at: i64) {
    sqlx::query(
        "INSERT INTO audit_log (user_id, username, event_type, details, ip_address, country, city,
                                created_at)
         VALUES (?, 'alice', ?, '{\"a\":1}', '10.0.0.9', 'GB', 'Dundee', ?)",
    )
    .bind(user_id)
    .bind(event)
    .bind(created_at)
    .execute(pool)
    .await
    .expect("insert audit");
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    String::from_utf8(bytes.to_vec()).expect("utf-8")
}

// ── who may ask ────────────────────────────────────────────────────────────────────────────────

/// All six are admin-and-network, and none of them is reachable by a signed-in user.
#[tokio::test]
async fn every_dashboard_read_is_admin_only() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for uri in [
        "/api/admin/stats",
        "/api/admin/monitoring",
        "/api/admin/activity",
        "/api/admin/activity/export",
        "/api/admin/audit",
        "/api/admin/audit/export",
    ] {
        let (anonymous, _) = send(&app, request("GET", uri, None, None, None)).await;
        assert_eq!(anonymous, StatusCode::UNAUTHORIZED, "{uri}");

        let (user, _) = send(&app, request("GET", uri, Some("s-alice"), None, None)).await;
        assert_eq!(user, StatusCode::FORBIDDEN, "{uri}");

        let off_network = Request::builder()
            .method("GET")
            .uri(uri)
            .header("cookie", "unified-session=s-admin")
            .header("x-forwarded-for", "203.0.113.9")
            .body(Body::empty())
            .expect("build");
        let (off, _) = send(&app, off_network).await;
        assert_eq!(off, StatusCode::FORBIDDEN, "{uri} from off-network");

        let allowed = raw(&app, admin("GET", uri)).await;
        assert_eq!(allowed.status(), StatusCode::OK, "{uri}");
    }
}

// ── the headline numbers ───────────────────────────────────────────────────────────────────────

/// Admin accounts are left out of the user count on purpose: the number means "people using
/// this", and counting the person reading the dashboard makes it less useful, not more.
#[tokio::test]
async fn the_stats_count_users_rather_than_accounts() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/admin/stats")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["totalUsers"], 2, "root is an admin and is not counted");
    assert_eq!(body["totalWatchHours"], 0);
}

/// Watch hours are rounded, not truncated, and one account with two sessions is one active user.
#[tokio::test]
async fn watch_hours_round_and_active_users_are_distinct() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    // 1h48m across two watches: 6480s is 1.8 hours, which rounds to 2 rather than truncating to 1.
    insert_watch(db.pool(), "u1", "A Film", 1_000, 3_600).await;
    insert_watch(db.pool(), "u1", "Another", 2_000, 2_880).await;
    // Alice on a second device. Two sessions, one person.
    insert_session(db.pool(), "s-alice-tv", "u1").await;
    let app = app(db.pool().clone());

    let (_, body) = send(&app, admin("GET", "/api/admin/stats")).await;

    assert_eq!(body["totalWatchHours"], 2);
    assert_eq!(
        body["activeToday"], 2,
        "alice counts once across two sessions, and the admin is the second"
    );
}

/// A session nobody has used for a day is not activity today.
#[tokio::test]
async fn a_stale_session_is_not_active_today() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_session_row(
        db.pool(),
        "s-old",
        "u2",
        now_ms() - 2 * 86_400_000,
        None,
        "curl/8",
    )
    .await;
    let app = app(db.pool().clone());

    let (_, body) = send(&app, admin("GET", "/api/admin/stats")).await;
    assert_eq!(
        body["activeToday"], 2,
        "bob's two-day-old session does not count"
    );
}

// ── the roster ─────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_roster_carries_each_accounts_aggregates() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_watch(db.pool(), "u1", "First", 1_000, 60).await;
    insert_watch(db.pool(), "u1", "Latest", 9_000, 60).await;
    insert_audit(db.pool(), Some("u1"), "login", 5_000).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/admin/monitoring")).await;

    assert_eq!(status, StatusCode::OK);
    let users = body["users"].as_array().expect("users");
    assert_eq!(users.len(), 3);
    let alice = users
        .iter()
        .find(|user| user["username"] == "alice")
        .expect("alice");

    assert_eq!(alice["watch_count"], 2);
    assert_eq!(alice["last_watch"], 9_000);
    assert_eq!(
        alice["last_watch_title"], "Latest",
        "the most recent, not the first"
    );
    assert_eq!(alice["last_ip"], "10.0.0.5");
    assert_eq!(
        alice["last_country"], "GB",
        "geolocation comes from the audit trail"
    );
    assert_eq!(alice["active_sessions"], 1);

    let bob = users
        .iter()
        .find(|user| user["username"] == "bob")
        .expect("bob");
    assert_eq!(bob["watch_count"], 0);
    assert!(bob["last_watch"].is_null());
    assert!(bob["last_watch_title"].is_null());
    assert_eq!(bob["active_sessions"], 0);
}

/// `active_sessions` counts live rows, so an expired one does not make an account look signed in.
#[tokio::test]
async fn an_expired_session_is_not_an_active_one() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    sqlx::query(
        "INSERT INTO sessions (id, user_id, ip_address, user_agent, created_at, expires_at,
                               last_seen)
         VALUES ('s-expired', 'u2', '10.0.0.7', 'curl/8', 0, 1, 1)",
    )
    .execute(db.pool())
    .await
    .expect("expired session");
    let app = app(db.pool().clone());

    let (_, body) = send(&app, admin("GET", "/api/admin/monitoring")).await;
    let bob = body["users"]
        .as_array()
        .expect("users")
        .iter()
        .find(|user| user["username"] == "bob")
        .expect("bob")
        .clone();

    assert_eq!(bob["active_sessions"], 0);
    assert_eq!(
        bob["last_ip"], "10.0.0.7",
        "but it is still the last address seen"
    );
}

// ── the feeds ──────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_activity_feed_pages_at_fifty_newest_first() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    for index in 0..60 {
        insert_watch(db.pool(), "u1", &format!("Film {index}"), 1_000 + index, 60).await;
    }
    let app = app(db.pool().clone());

    let (status, first) = send(&app, admin("GET", "/api/admin/activity?page=1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["total"], 60);
    assert_eq!(first["pages"], 2);
    let events = first["events"].as_array().expect("events");
    assert_eq!(events.len(), 50);
    assert_eq!(events[0]["item_title"], "Film 59");
    assert_eq!(
        events[0]["username"], "alice",
        "the feed carries the watcher's name"
    );

    let (_, second) = send(&app, admin("GET", "/api/admin/activity?page=2")).await;
    assert_eq!(second["events"].as_array().expect("events").len(), 10);
}

/// A reference quirk worth knowing about before trusting the number: the total counts every row
/// and the page joins, so a watch whose account is gone is counted but never shown.
#[tokio::test]
async fn an_orphaned_watch_is_counted_but_not_listed() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_watch(db.pool(), "u1", "Real", 1_000, 60).await;
    insert_watch(db.pool(), "deleted-account", "Orphan", 2_000, 60).await;
    let app = app(db.pool().clone());

    let (_, body) = send(&app, admin("GET", "/api/admin/activity")).await;

    assert_eq!(body["total"], 2, "the count is over watch_events alone");
    let events = body["events"].as_array().expect("events");
    assert_eq!(events.len(), 1, "but the feed inner-joins users");
    assert_eq!(events[0]["item_title"], "Real");
}

#[tokio::test]
async fn the_audit_feed_pages_newest_first() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    for index in 0..60 {
        insert_audit(
            db.pool(),
            Some("u1"),
            &format!("event_{index}"),
            1_000 + index,
        )
        .await;
    }
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/admin/audit")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 60);
    assert_eq!(body["pages"], 2);
    let entries = body["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 50);
    assert_eq!(entries[0]["event_type"], "event_59");
    assert_eq!(entries[0]["details"], "{\"a\":1}", "details stay JSON text");
}

#[tokio::test]
async fn an_unreadable_page_on_either_feed_falls_back_to_the_first() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for uri in ["/api/admin/activity?page=abc", "/api/admin/audit?page=-2"] {
        let (status, body) = send(&app, admin("GET", uri)).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body["page"], 1, "{uri}");
    }
}

// ── the exports ────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_activity_export_is_a_csv_download_with_a_header_row() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_watch(db.pool(), "u1", "A Film", 946_684_799_999, 120).await;
    let app = app(db.pool().clone());

    let response = raw(&app, admin("GET", "/api/admin/activity/export")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/csv");
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"watch-activity.csv\""
    );

    let text = body_text(response).await;
    let mut lines = text.lines();
    assert_eq!(
        lines.next().expect("header"),
        "username,title,type,series,season,episode,progress_pct,watched_sec,duration_sec,\
         completed,started_at"
    );
    let row = lines.next().expect("a row");
    assert!(row.starts_with("\"alice\",\"A Film\",\"movie\""), "{row}");
    assert!(
        row.ends_with("\"1999-12-31T23:59:59.999Z\""),
        "the timestamp is an ISO string, not the raw milliseconds: {row}"
    );
    // A whole float prints as a whole number, as JavaScript stringifies it.
    assert!(row.contains("\"50\""), "{row}");
}

/// The property that makes this file worth having.
#[tokio::test]
async fn a_title_that_looks_like_a_formula_cannot_run_in_a_spreadsheet() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_watch(
        db.pool(),
        "u1",
        "=HYPERLINK(\"http://evil.test\",\"click\")",
        1_000,
        60,
    )
    .await;
    let app = app(db.pool().clone());

    let text = body_text(raw(&app, admin("GET", "/api/admin/activity/export")).await).await;

    assert!(
        text.contains("\"'=HYPERLINK"),
        "the cell must be prefixed with an apostrophe before it is quoted: {text}"
    );
    assert!(
        !text.contains("\"=HYPERLINK"),
        "an unprefixed formula reached the file: {text}"
    );
    // A quote inside a cell is doubled. A backslash before it, which this used to write, ends the
    // cell there and pushes the rest of the row into the wrong columns.
    assert!(
        text.contains(r#""alice","'=HYPERLINK(""http://evil.test"",""click"")","movie""#),
        "{text}"
    );
}

#[tokio::test]
async fn the_audit_export_quotes_only_what_needs_it_and_runs_oldest_first() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_audit(db.pool(), Some("u1"), "second", 2_000).await;
    insert_audit(db.pool(), Some("u1"), "first", 1_000).await;
    let app = app(db.pool().clone());

    let response = raw(&app, admin("GET", "/api/admin/audit/export")).await;
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"audit-log.csv\""
    );
    let text = body_text(response).await;
    let lines: Vec<&str> = text.lines().collect();

    assert_eq!(
        lines[0],
        "id,event_type,user_id,username,ip,details,created_at"
    );
    assert!(lines[1].contains("first"), "oldest first: {:?}", lines[1]);
    assert!(lines[2].contains("second"));
    // `first` and `u1` need no quotes; the JSON details do, because they contain a comma-free
    // but quote-carrying string.
    assert!(
        lines[1].starts_with("2,first,u1,alice,10.0.0.9,"),
        "{}",
        lines[1]
    );
    assert!(
        lines[1].contains("\"{\"\"a\"\":1}\""),
        "an internal quote is doubled, not backslashed: {}",
        lines[1]
    );
}

/// An audit row outlives the account it is about, which is the point of an audit trail.
#[tokio::test]
async fn the_audit_export_keeps_a_row_whose_account_is_gone() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_audit(db.pool(), Some("deleted-account"), "user_deleted", 1_000).await;
    let app = app(db.pool().clone());

    let text = body_text(raw(&app, admin("GET", "/api/admin/audit/export")).await).await;

    let row = text.lines().nth(1).expect("a row");
    assert!(row.contains("user_deleted"), "{row}");
    assert!(
        row.contains("deleted-account,,"),
        "the id stays and the username is an empty cell: {row}"
    );
}

#[tokio::test]
async fn a_date_range_covers_the_whole_of_both_days() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    // 2026-01-30T23:59:59.999Z, 2026-01-31T00:00:00.000Z and 2026-02-01T00:00:00.000Z.
    insert_audit(db.pool(), Some("u1"), "before", 1_769_817_599_999).await;
    insert_audit(db.pool(), Some("u1"), "inside_start", 1_769_817_600_000).await;
    insert_audit(db.pool(), Some("u1"), "inside_end", 1_769_903_999_999).await;
    insert_audit(db.pool(), Some("u1"), "after", 1_769_904_000_000).await;
    let app = app(db.pool().clone());

    let text = body_text(
        raw(
            &app,
            admin(
                "GET",
                "/api/admin/audit/export?from=2026-01-31&to=2026-01-31",
            ),
        )
        .await,
    )
    .await;

    assert!(
        text.contains("inside_start"),
        "the day starts at midnight: {text}"
    );
    assert!(
        text.contains("inside_end"),
        "and runs to its last millisecond: {text}"
    );
    assert!(!text.contains("before"));
    assert!(!text.contains("after"));
}

/// A departure: the reference binds `NaN` and answers 500.
#[tokio::test]
async fn a_date_that_is_not_one_opens_that_end_of_the_range() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_audit(db.pool(), Some("u1"), "ancient", 1_000).await;
    insert_audit(db.pool(), Some("u1"), "recent", 1_769_904_000_000).await;
    let app = app(db.pool().clone());

    let response = raw(&app, admin("GET", "/api/admin/audit/export?from=yesterday")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(
        text.contains("ancient") && text.contains("recent"),
        "{text}"
    );
}

#[tokio::test]
async fn an_empty_export_is_its_header_row_alone() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let activity = body_text(raw(&app, admin("GET", "/api/admin/activity/export")).await).await;
    assert_eq!(
        activity,
        "username,title,type,series,season,episode,progress_pct,watched_sec,duration_sec,\
         completed,started_at\n"
    );

    let audit = body_text(raw(&app, admin("GET", "/api/admin/audit/export")).await).await;
    assert_eq!(
        audit,
        "id,event_type,user_id,username,ip,details,created_at"
    );
}

/// The dashboard reads take no origin check, matching the reference — a cross-origin read is
/// served rather than refused, and `refusal_ordering.rs` names them in its absent list for this
/// reason. Pinned here so removing the note without removing the behaviour is caught.
#[tokio::test]
async fn a_dashboard_read_is_not_origin_checked() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let cross = Request::builder()
        .method("GET")
        .uri("/api/admin/stats")
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", "https://evil.example")
        .body(Body::empty())
        .expect("build");

    let (status, _) = send(&app, cross).await;
    assert_eq!(status, StatusCode::OK);
}
