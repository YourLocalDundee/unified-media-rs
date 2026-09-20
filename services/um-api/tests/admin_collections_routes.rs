//! `/api/admin/collections` — following a franchise so its films arrive on their own.
//!
//! The sync itself belongs to the `um-collections` crate and is tested there against a TMDB stub.
//! What this file is about is the five operations around it, and three places where they do not
//! behave like the rest of the admin surface:
//!
//! * **A patch that changes nothing answers with the unchanged row**, where
//!   `PATCH /api/admin/users/{id}` answers `Nothing to update`. Both are the reference's.
//! * **The row is read before the body**, so malformed JSON at an unknown id is a 404 rather than
//!   a 400.
//! * **A delete of something that is not there is a 404 carrying `{ ok: false }`** — the same body
//!   as the success, with only the status to tell them apart.
//!
//! And one thing that matters more than any of them: **deleting a collection leaves the films it
//! added in the library.** Unfollowing a franchise says nothing about wanting rid of what it
//! already brought in.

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

async fn insert_collection(pool: &SqlitePool, id: i64, tmdb_id: i64, name: &str, enabled: i64) {
    sqlx::query(
        "INSERT INTO monitored_collections
             (id, tmdb_collection_id, name, quality_profile_id, enabled, added_count, created_at)
         VALUES (?, ?, ?, 1, ?, 0, 0)",
    )
    .bind(id)
    .bind(tmdb_id)
    .bind(name)
    .bind(enabled)
    .execute(pool)
    .await
    .expect("insert collection");
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

// ── who may ask ────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_collections_surface_is_admin_only() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 10, "A Franchise", 1).await;
    let app = app(db.pool().clone());

    let (anonymous, _) = send(
        &app,
        request("GET", "/api/admin/collections", None, None, None),
    )
    .await;
    assert_eq!(anonymous, StatusCode::UNAUTHORIZED);

    let (user, _) = send(
        &app,
        request("GET", "/api/admin/collections", Some("s-alice"), None, None),
    )
    .await;
    assert_eq!(user, StatusCode::FORBIDDEN);

    let (user_write, _) = send(
        &app,
        request(
            "DELETE",
            "/api/admin/collections/1",
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(user_write, StatusCode::FORBIDDEN);
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_collections").await,
        1
    );
}

// ── listing and creating ───────────────────────────────────────────────────────────────────────

/// Both enabled and paused collections are listed: the page is where you go to un-pause one.
#[tokio::test]
async fn the_list_carries_paused_collections_too() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 10, "Zulu Saga", 1).await;
    insert_collection(db.pool(), 2, 20, "Alpha Saga", 0).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("GET", "/api/admin/collections", None)).await;

    assert_eq!(status, StatusCode::OK);
    let names: Vec<&str> = body["collections"]
        .as_array()
        .expect("collections")
        .iter()
        .map(|c| c["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, vec!["Alpha Saga", "Zulu Saga"], "ordered by name");
}

#[tokio::test]
async fn following_a_franchise_writes_it_enabled_at_the_default_profile() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/collections",
            Some(json!({ "tmdb_collection_id": 1241, "name": "  Harry Potter  " })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["ok"], true);
    assert_eq!(
        body["collection"]["name"], "Harry Potter",
        "the name is trimmed"
    );
    assert_eq!(body["collection"]["tmdb_collection_id"], 1241);
    assert_eq!(body["collection"]["enabled"], 1);
    assert_eq!(body["collection"]["quality_profile_id"], 1);
    assert_eq!(body["collection"]["added_count"], 0);
}

#[tokio::test]
async fn a_named_quality_profile_is_kept() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (_, body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/collections",
            Some(json!({ "tmdb_collection_id": 1241, "name": "HP", "quality_profile_id": 7 })),
        ),
    )
    .await;
    assert_eq!(body["collection"]["quality_profile_id"], 7);
}

#[tokio::test]
async fn the_same_franchise_cannot_be_followed_twice() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 1241, "HP", 1).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "POST",
            "/api/admin/collections",
            Some(json!({ "tmdb_collection_id": 1241, "name": "HP again" })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "Collection is already being monitored");
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_collections").await,
        1
    );
}

/// Zero is refused along with the non-numbers, because the reference's truthiness test drops it.
#[tokio::test]
async fn a_collection_needs_a_real_tmdb_id_and_a_name() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    for body in [
        json!({ "name": "No id" }),
        json!({ "tmdb_collection_id": 0, "name": "Zero" }),
        json!({ "tmdb_collection_id": "1241", "name": "A string id" }),
        json!({ "tmdb_collection_id": 1241 }),
        json!({ "tmdb_collection_id": 1241, "name": "   " }),
        json!({ "tmdb_collection_id": 1241, "name": 5 }),
    ] {
        let (status, payload) = send(
            &app,
            admin("POST", "/api/admin/collections", Some(body.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            payload["error"], "tmdb_collection_id (number) and name (string) are required",
            "{body}"
        );
    }
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_collections").await,
        0
    );
}

// ── editing ────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_collection_can_be_paused_and_repointed() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 10, "A Franchise", 1).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin(
            "PATCH",
            "/api/admin/collections/1",
            Some(json!({ "enabled": false, "quality_profile_id": 4 })),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["collection"]["enabled"], 0);
    assert_eq!(body["collection"]["quality_profile_id"], 4);
}

/// The opposite of the user patch, and deliberately so.
#[tokio::test]
async fn a_patch_that_names_nothing_answers_with_the_unchanged_row() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 10, "A Franchise", 1).await;
    let app = app(db.pool().clone());

    // An empty patch, and one whose fields are the wrong type — the type checks drop both.
    for body in [
        json!({}),
        json!({ "enabled": 0, "quality_profile_id": "4" }),
    ] {
        let (status, payload) = send(
            &app,
            admin("PATCH", "/api/admin/collections/1", Some(body.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(payload["ok"], true, "{body}");
        assert_eq!(payload["collection"]["enabled"], 1, "{body}");
        assert_eq!(payload["collection"]["quality_profile_id"], 1, "{body}");
    }
}

/// The row is looked at before the body, and it shows.
#[tokio::test]
async fn an_unknown_collection_is_a_404_even_with_a_broken_body() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let broken = Request::builder()
        .method("PATCH")
        .uri("/api/admin/collections/99")
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .expect("build");

    let (status, body) = send(&app, broken).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Not found");
}

// ── unfollowing ────────────────────────────────────────────────────────────────────────────────

/// The property that matters most on this route.
#[tokio::test]
async fn unfollowing_takes_the_ledger_and_leaves_the_films() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 10, "A Franchise", 1).await;
    sqlx::query(
        "INSERT INTO collection_items (collection_id, tmdb_id, added_at) VALUES (1, 55, 0)",
    )
    .execute(db.pool())
    .await
    .expect("ledger row");
    sqlx::query(
        "INSERT INTO monitored_items (type, title, tmdb_id, quality_profile_id, scope_type,
                                      scope_key, status, created_at, updated_at)
         VALUES ('movie', 'A Sequel', 55, 1, 'movie', 'movie', 'wanted', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("monitored item");
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/collections/1", None)).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_collections").await,
        0
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM collection_items").await,
        0,
        "the ledger cascades"
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_items").await,
        1,
        "the films it already added stay in the library"
    );
}

#[tokio::test]
async fn deleting_an_unknown_collection_is_a_404_with_the_same_body_shape() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/collections/99", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!({ "ok": false }),
        "only the status tells them apart"
    );
}

#[tokio::test]
async fn an_id_that_is_not_a_number_is_refused_rather_than_missed() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("DELETE", "/api/admin/collections/abc", None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid id");
}

/// `parseInt` stops at the first non-digit, so this addresses collection 1 in the reference too.
#[tokio::test]
async fn an_id_with_a_trailing_tail_addresses_the_number_it_starts_with() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 10, "A Franchise", 1).await;
    let app = app(db.pool().clone());

    let (status, _) = send(&app, admin("DELETE", "/api/admin/collections/1abc", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_collections").await,
        0
    );
}

// ── syncing on demand ──────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn syncing_an_unknown_collection_is_a_404() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/collections/99/sync", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Not found");
}

/// An unconfigured dependency is not a bug in the request — the same line the grab routes take.
#[tokio::test]
async fn syncing_without_a_tmdb_client_is_a_503() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    insert_collection(db.pool(), 1, 10, "A Franchise", 1).await;
    let app = app(db.pool().clone());

    let (status, body) = send(&app, admin("POST", "/api/admin/collections/1/sync", None)).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "No TMDB client is configured");
}
