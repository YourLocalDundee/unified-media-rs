//! The admin automation pages, `/api/automation/*` in `routes::automation`.
//!
//! The database-backed routes are asserted end to end. The buttons that need a client (forced
//! grab, sync, upgrade scan, list sync) are asserted for their gate and for the `503` a missing
//! client gets; the work itself is um-automation's and is tested there.

mod common;

use axum::http::StatusCode;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use um_db::testing::TestDb;

use common::*;

async fn setup() -> (TestDb, axum::Router) {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let app = app(db.pool().clone());
    (db, app)
}

async fn item(pool: &SqlitePool, title: &str, tmdb: Option<i64>, created_at: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO monitored_items (type, title, tmdb_id, quality_profile_id, root_path, monitored,
                                      status, scope_type, scope_key, language, audio_mode,
                                      created_at, updated_at)
         VALUES ('movie', ?, ?, 1, '', 1, 'wanted', 'movie', 'movie', 'any', 'any', ?, ?)
         RETURNING id",
    )
    .bind(title)
    .bind(tmdb)
    .bind(created_at)
    .bind(created_at)
    .fetch_one(pool)
    .await
    .expect("insert item")
}

#[tokio::test]
async fn items_list_newest_first_with_their_latest_search() {
    let (db, app) = setup().await;
    let old = item(db.pool(), "Old", Some(1), 1).await;
    item(db.pool(), "New", Some(2), 2).await;
    for (at, reason) in [(10, "no_results"), (20, "below_cutoff")] {
        sqlx::query(
            "INSERT INTO grab_results (monitored_item_id, searched_at, total_found, skip_reason)
             VALUES (?, ?, 0, ?)",
        )
        .bind(old)
        .bind(at)
        .bind(reason)
        .execute(db.pool())
        .await
        .expect("insert result");
    }

    let (status, body) = send(&app, admin_request("GET", "/api/automation/items", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["title"], "New");
    assert_eq!(body[0]["last_searched_at"], Value::Null);
    assert_eq!(body[1]["last_searched_at"], json!(20));
    assert_eq!(body[1]["last_skip_reason"], "below_cutoff");
}

#[tokio::test]
async fn adding_an_item_validates_and_defaults() {
    let (_db, app) = setup().await;
    let (status, body) = send(
        &app,
        admin_request(
            "POST",
            "/api/automation/items",
            Some(r#"{"type":"tv","title":"  Show ","tmdb_id":5}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["title"], "Show");
    assert_eq!(body["status"], "wanted");
    assert_eq!(body["quality_profile_id"], json!(2), "the 1080p profile");
    assert_eq!(body["scope_type"], "full");

    let (status, again) = send(
        &app,
        admin_request(
            "POST",
            "/api/automation/items",
            Some(r#"{"type":"tv","title":"Show","tmdb_id":5}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(again["id"], body["id"], "fetch-or-create");

    let (status, err) = send(
        &app,
        admin_request(
            "POST",
            "/api/automation/items",
            Some(r#"{"type":"book","title":"x"}"#),
        ),
    )
    .await;
    assert_eq!(
        (status, err["error"].clone()),
        (
            StatusCode::BAD_REQUEST,
            json!("type must be \"movie\" or \"tv\"")
        )
    );
    let (status, _) = send(
        &app,
        admin_request(
            "POST",
            "/api/automation/items",
            Some(r#"{"type":"movie","title":" "}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_edit_touches_only_allowed_columns() {
    let (db, app) = setup().await;
    let id = item(db.pool(), "Film", Some(1), 1).await;
    let uri = format!("/api/automation/items/{id}");
    let (status, body) = send(
        &app,
        admin_request(
            "PATCH",
            &uri,
            Some(r#"{"status":"ignored","monitored":0,"created_at":5,"id":99}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ignored");
    assert_eq!(body["monitored"], json!(0));
    assert_eq!(body["created_at"], json!(1));
    assert_eq!(body["id"], json!(id));

    assert_eq!(
        send(
            &app,
            admin_request("PATCH", "/api/automation/items/999", Some("{}"))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&app, admin_request("DELETE", &uri, None)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, admin_request("GET", &uri, None)).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_blocklist_round_trips_lowercased() {
    let (_db, app) = setup().await;
    let (status, _) = send(
        &app,
        admin_request(
            "POST",
            "/api/automation/blocklist",
            Some(r#"{"infoHash":" ABCDEF ","title":"Bad"}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = send(
        &app,
        admin_request("GET", "/api/automation/blocklist", None),
    )
    .await;
    assert_eq!(body["blocklist"][0]["info_hash"], "abcdef");
    assert_eq!(body["blocklist"][0]["reason"], "blocked by admin");

    let (_, body) = send(
        &app,
        admin_request(
            "DELETE",
            "/api/automation/blocklist",
            Some(r#"{"infoHash":"ABCDEF"}"#),
        ),
    )
    .await;
    assert_eq!(body, json!({ "ok": true, "removed": true }));
    let (status, body) = send(
        &app,
        admin_request("DELETE", "/api/automation/blocklist", Some("{}")),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("infoHash required"))
    );
}

#[tokio::test]
async fn import_lists_are_validated_edited_and_deleted() {
    let (_db, app) = setup().await;
    let (status, body) = send(
        &app,
        admin_request(
            "POST",
            "/api/automation/import-lists",
            Some(r#"{"name":"Watch","listType":"rss","url":"https://example.com/feed","mediaType":"tv"}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["list"]["media_type"], "tv");
    assert_eq!(body["list"]["enabled"], json!(1));
    let id = body["list"]["id"].as_i64().unwrap();

    let (status, _) = send(
        &app,
        admin_request(
            "POST",
            "/api/automation/import-lists",
            Some(r#"{"name":"x","listType":"rss","url":"ftp://x"}"#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let uri = format!("/api/automation/import-lists/{id}");
    let (_, body) = send(
        &app,
        admin_request(
            "PATCH",
            &uri,
            Some(r#"{"enabled":false,"name":" Renamed "}"#),
        ),
    )
    .await;
    assert_eq!(body["list"]["enabled"], json!(0));
    assert_eq!(body["list"]["name"], "Renamed");

    let (_, body) = send(
        &app,
        admin_request("GET", "/api/automation/import-lists", None),
    )
    .await;
    assert_eq!(body["lists"].as_array().unwrap().len(), 1);
    assert_eq!(
        send(&app, admin_request("DELETE", &uri, None)).await,
        (StatusCode::OK, json!({ "ok": true }))
    );
    assert_eq!(
        send(&app, admin_request("DELETE", &uri, None)).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&app, admin_request("PATCH", &uri, Some("{}"))).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn bridge_lists_only_items_with_a_tmdb_id() {
    let (db, app) = setup().await;
    item(db.pool(), "Linked", Some(7), 1).await;
    item(db.pool(), "Loose", None, 2).await;
    let (_, body) = send(&app, admin_request("GET", "/api/automation/bridge", None)).await;
    let titles: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Linked"]);
    assert!(
        body[0].get("scope_key").is_none(),
        "the bridge projection only"
    );
}

#[tokio::test]
async fn buttons_without_a_client_say_so() {
    let (db, app) = setup().await;
    let id = item(db.pool(), "Film", Some(1), 1).await;
    for uri in [
        format!("/api/automation/items/{id}/grab"),
        "/api/automation/sync".to_owned(),
        "/api/automation/upgrades".to_owned(),
    ] {
        let (status, _) = send(&app, admin_request("POST", &uri, None)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
    }
    let (_, body) = send(&app, admin_request("GET", "/api/automation/upgrades", None)).await;
    assert_eq!(body, json!({ "upgrades": [] }));
    let (_, body) = send(&app, admin_request("GET", "/api/automation/queue", None)).await;
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn the_gates() {
    let (_db, app) = setup().await;
    let all = [
        ("GET", "/api/automation/items"),
        ("POST", "/api/automation/items"),
        ("GET", "/api/automation/items/1"),
        ("PATCH", "/api/automation/items/1"),
        ("DELETE", "/api/automation/items/1"),
        ("POST", "/api/automation/items/1/grab"),
        ("GET", "/api/automation/queue"),
        ("POST", "/api/automation/sync"),
        ("GET", "/api/automation/upgrades"),
        ("POST", "/api/automation/upgrades"),
        ("GET", "/api/automation/blocklist"),
        ("POST", "/api/automation/blocklist"),
        ("DELETE", "/api/automation/blocklist"),
        ("GET", "/api/automation/bridge"),
        ("GET", "/api/automation/import-lists"),
        ("POST", "/api/automation/import-lists"),
        ("PATCH", "/api/automation/import-lists/1"),
        ("DELETE", "/api/automation/import-lists/1"),
        ("POST", "/api/automation/import-lists/1/sync"),
    ];
    assert_admin_only(&app, &all).await;
    let writes: Vec<_> = all.iter().copied().filter(|(m, _)| *m != "GET").collect();
    assert_cross_origin_refused(&app, &writes).await;
}
