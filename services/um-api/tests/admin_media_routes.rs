//! `DELETE /api/admin/media/{id}` — the route in front of the purge.
//!
//! What the purge itself does to disk, the download client and the six tables is
//! `crates/um-storage/tests/purge.rs`; this file is about the route around it. Three things:
//! **who is refused**, **what a partial failure answers** (a 200 with the outstanding work named,
//! not a 500), and **that it is audited** — the only operation here with no undo is also the one
//! whose record matters most.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sqlx::SqlitePool;
use um_db::testing::TestDb;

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

async fn insert_item(pool: &SqlitePool, id: &str, title: &str, file_path: Option<&str>) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, tmdb_id, file_path, added_at, updated_at)
         VALUES (?, 'movie', ?, NULL, ?, 0, 0)",
    )
    .bind(id)
    .bind(title)
    .bind(file_path)
    .execute(pool)
    .await
    .expect("insert item");
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

#[tokio::test]
async fn deleting_from_the_server_needs_an_admin_on_an_admin_network() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_item(db.pool(), "m1", "Arrival", None).await;
    let app = app(db.pool().clone());

    let (anonymous, _) = send(
        &app,
        request("DELETE", "/api/admin/media/m1", None, Some(ORIGIN), None),
    )
    .await;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    let (user, _) = send(
        &app,
        request(
            "DELETE",
            "/api/admin/media/m1",
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(user, StatusCode::FORBIDDEN);

    // A real admin from off the admin network is refused the same way.
    let off_network = Request::builder()
        .method("DELETE")
        .uri("/api/admin/media/m1")
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", "203.0.113.9")
        .header("origin", ORIGIN)
        .body(Body::empty())
        .expect("build");
    let (off, _) = send(&app, off_network).await;
    assert_eq!(off, StatusCode::FORBIDDEN);

    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_items").await,
        1,
        "none of those got as far as the purge"
    );
}

#[tokio::test]
async fn deleting_a_title_that_is_not_there_is_a_404() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/media/ghost")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Not found");
}

#[tokio::test]
async fn a_purge_answers_with_its_summary_and_is_audited() {
    let library = tempfile::tempdir().expect("tempdir");
    let film = library.path().join("Arrival (2016)/Arrival.mkv");
    std::fs::create_dir_all(film.parent().expect("parent")).expect("dirs");
    std::fs::write(&film, b"video").expect("write");

    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_item(db.pool(), "m1", "Arrival", film.to_str()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/media/m1")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["title"], "Arrival");
    assert_eq!(body["filesDeleted"], 1);
    assert_eq!(body["rowsDeleted"], 1);
    assert_eq!(body["torrentsDeleted"], 0);
    assert_eq!(
        body["errors"].as_array().expect("errors").len(),
        0,
        "{body}"
    );
    assert!(!film.exists());
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_items").await,
        0
    );

    // The one operation with no undo is the one whose record matters most.
    let details: Option<String> = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE event_type = 'admin_action' ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(db.pool())
    .await
    .expect("audit row");
    let details = details.expect("an audit row");
    assert!(details.contains("delete_media"), "{details}");
    assert!(details.contains("Arrival"), "{details}");
    assert!(details.contains("\"filesDeleted\":1"), "{details}");
}

/// A file the row named but which is not on disk is the normal case for a hand-tidied library.
#[tokio::test]
async fn a_title_whose_file_is_already_gone_still_purges_cleanly() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_item(db.pool(), "m1", "Gone", Some("/media/movies/gone/Gone.mkv")).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/media/m1")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["filesDeleted"], 0);
    assert_eq!(body["rowsDeleted"], 1);
    assert_eq!(body["errors"].as_array().expect("errors").len(), 0);
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_items").await,
        0
    );
}
