//! The admin subtitles page: `/api/subtitle/*` in `routes::subtitles`.
//!
//! The bare test state has no subtitle pipeline attached, so the scan and the download answer
//! `503`; what is asserted for them is their gate. The list, status change, delete and recheck
//! only touch the database and are asserted end to end.

mod common;

use axum::http::StatusCode;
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

async fn want(pool: &SqlitePool, item: &str, status: &str, created_at: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO subtitle_wants (media_item_id, media_item_type, title, media_path, language,
                                     status, created_at, updated_at)
         VALUES (?, 'Episode', ?, ?, 'en', ?, ?, ?) RETURNING id",
    )
    .bind(item)
    .bind(format!("Title {item}"))
    .bind(format!("/srv/media/tv/{item}.mkv"))
    .bind(status)
    .bind(created_at)
    .bind(created_at)
    .fetch_one(pool)
    .await
    .expect("insert want")
}

async fn setup() -> (TestDb, axum::Router) {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    let app = app(db.pool().clone());
    (db, app)
}

fn admin(method: &str, uri: &str, body: Option<&str>) -> axum::http::Request<axum::body::Body> {
    let mut req = request(method, uri, Some("s-admin"), Some(ORIGIN), body);
    req.headers_mut()
        .insert("x-forwarded-for", ADMIN_IP.parse().expect("ip"));
    req
}

#[tokio::test]
async fn the_list_is_newest_first_and_filters_by_a_known_status() {
    let (db, app) = setup().await;
    want(db.pool(), "a", "wanted", 1).await;
    want(db.pool(), "b", "failed", 2).await;
    want(db.pool(), "c", "wanted", 3).await;

    let (status, body) = send(&app, admin("GET", "/api/subtitle", None)).await;
    assert_eq!(status, StatusCode::OK);
    let items: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["media_item_id"].as_str().unwrap())
        .collect();
    assert_eq!(items, ["c", "b", "a"]);
    assert_eq!(
        body[0]["forced"],
        json!(0),
        "flags stay integers, as SELECT * sends them"
    );

    let (_, body) = send(&app, admin("GET", "/api/subtitle?filter=wanted", None)).await;
    assert_eq!(body.as_array().unwrap().len(), 2);
    let (_, body) = send(&app, admin("GET", "/api/subtitle?filter=bogus", None)).await;
    assert_eq!(
        body.as_array().unwrap().len(),
        3,
        "an unknown filter is no filter"
    );
}

#[tokio::test]
async fn more_wants_than_one_page_are_all_counted_and_all_reachable() {
    let (db, app) = setup().await;
    // All made at once, as a scan makes them, so only the id tells their order.
    for i in 0..205 {
        let status = if i % 5 == 0 { "failed" } else { "wanted" };
        want(db.pool(), &format!("m{i}"), status, 7).await;
    }

    let (status, body) = send(&app, admin("GET", "/api/subtitle/counts", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "counts": { "wanted": 164, "downloaded": 0, "skipped": 0, "failed": 41 },
            "total": 205,
            "pageSize": 200,
        })
    );

    let mut seen = std::collections::BTreeSet::new();
    for (uri, len) in [("/api/subtitle", 200), ("/api/subtitle?offset=200", 5)] {
        let (_, body) = send(&app, admin("GET", uri, None)).await;
        let page = body.as_array().unwrap();
        assert_eq!(page.len(), len, "{uri}");
        seen.extend(page.iter().map(|w| w["id"].as_i64().unwrap()));
    }
    assert_eq!(seen.len(), 205, "no want is on both pages or on neither");

    let (_, body) = send(
        &app,
        admin("GET", "/api/subtitle?filter=failed&offset=40", None),
    )
    .await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    let (_, body) = send(&app, admin("GET", "/api/subtitle?offset=-3", None)).await;
    assert_eq!(body.as_array().unwrap().len(), 200, "a bad offset is none");
}

#[tokio::test]
async fn every_route_is_admin_only() {
    let (_db, app) = setup().await;
    for (method, uri) in [
        ("GET", "/api/subtitle"),
        ("GET", "/api/subtitle/counts"),
        ("GET", "/api/subtitle/account"),
        ("PATCH", "/api/subtitle/1"),
        ("DELETE", "/api/subtitle/1"),
        ("POST", "/api/subtitle/scan"),
        ("POST", "/api/subtitle/recheck"),
        ("POST", "/api/subtitle/download"),
    ] {
        let (status, _) = send(&app, request(method, uri, None, Some(ORIGIN), None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri} anonymous");
        let (status, _) = send(
            &app,
            request(method, uri, Some("s-alice"), Some(ORIGIN), None),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri} as a user");
    }
}

#[tokio::test]
async fn a_write_from_another_origin_is_refused_before_the_session() {
    let (_db, app) = setup().await;
    for (method, uri) in [
        ("PATCH", "/api/subtitle/1"),
        ("DELETE", "/api/subtitle/1"),
        ("POST", "/api/subtitle/scan"),
        ("POST", "/api/subtitle/recheck"),
        ("POST", "/api/subtitle/download"),
    ] {
        let (status, _) = send(&app, cross_origin(method, uri, None, None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

#[tokio::test]
async fn a_status_change_answers_the_updated_row() {
    let (db, app) = setup().await;
    let id = want(db.pool(), "a", "failed", 1).await;
    let uri = format!("/api/subtitle/{id}");

    let (status, body) = send(&app, admin("PATCH", &uri, Some(r#"{"status":"wanted"}"#))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "wanted");
    assert_eq!(body["id"], json!(id));

    let (status, body) = send(&app, admin("PATCH", &uri, Some(r#"{"status":"done"}"#))).await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("Invalid status"))
    );
    let (status, _) = send(&app, admin("PATCH", &uri, Some("not json"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &app,
        admin("PATCH", "/api/subtitle/999", Some(r#"{"status":"wanted"}"#)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = send(
        &app,
        admin("PATCH", "/api/subtitle/abc", Some(r#"{"status":"wanted"}"#)),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("Invalid id"))
    );
}

#[tokio::test]
async fn delete_is_204_then_404() {
    let (db, app) = setup().await;
    let id = want(db.pool(), "a", "wanted", 1).await;
    let uri = format!("/api/subtitle/{id}");
    let (status, _) = send(&app, admin("DELETE", &uri, None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(&app, admin("DELETE", &uri, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recheck_puts_only_skipped_wants_back() {
    let (db, app) = setup().await;
    want(db.pool(), "a", "skipped", 1).await;
    want(db.pool(), "b", "skipped", 2).await;
    want(db.pool(), "c", "failed", 3).await;
    let (status, body) = send(&app, admin("POST", "/api/subtitle/recheck", None)).await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "reset": 2 })));
    let failed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM subtitle_wants WHERE status = 'failed'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(failed, 1, "failed is never retried");
}

#[tokio::test]
async fn the_passes_say_when_there_is_no_pipeline() {
    let (_db, app) = setup().await;
    for uri in ["/api/subtitle/scan", "/api/subtitle/download"] {
        let (status, _) = send(&app, admin("POST", uri, None)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
    }
    let (status, body): (StatusCode, Value) =
        send(&app, admin("GET", "/api/subtitle/account", None)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "OPENSUBTITLES_API_KEY is not set.");
}

#[tokio::test]
async fn a_scan_says_how_many_files_it_looked_at() {
    let db = TestDb::new().await.expect("db");
    seed(db.pool()).await;
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at)
         VALUES ('m1', 'movie', 'Film', '/m/film.mkv', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("insert item");
    let service = um_media::subtitle_jobs::SubtitleService::new(
        db.pool().clone(),
        um_clients::opensubtitles::OpenSubtitlesClient::new(
            reqwest::Client::new(),
            Default::default(),
        ),
        reqwest::Client::new(),
        vec!["en".to_owned()],
        false,
    );
    let app = app_with_state(db.pool().clone(), |state| {
        state.with_subtitles(Some(std::sync::Arc::new(service)), None)
    });

    let (status, body) = send(&app, admin("POST", "/api/subtitle/scan", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["scanned"], 1, "the admin page prints it: {body}");
    assert_eq!(body["created"], 1);
}
