//! The player's manual subtitle picker, `routes::media_subtitles`: the gates, and what each route
//! answers before it would reach OpenSubtitles.

mod common;

use axum::http::StatusCode;
use serde_json::json;
use um_db::testing::TestDb;

use common::*;

async fn setup() -> (TestDb, axum::Router) {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let app = app(db.pool().clone());
    (db, app)
}

#[tokio::test]
async fn search_needs_a_session_a_media_id_and_a_key() {
    let (_db, app) = setup().await;
    let (status, _) = send(
        &app,
        request(
            "GET",
            "/api/media/subtitles/search?mediaId=m1",
            None,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/media/subtitles/search",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(
        (status, body["error"].clone()),
        (StatusCode::BAD_REQUEST, json!("mediaId is required"))
    );

    let (status, body) = send(
        &app,
        request(
            "GET",
            "/api/media/subtitles/search?mediaId=m1",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body["error"],
        "Subtitle search is not configured (OPENSUBTITLES_API_KEY unset)."
    );
}

#[tokio::test]
async fn grab_is_a_signed_in_write_from_the_app_itself() {
    let (_db, app) = setup().await;
    let body = r#"{"mediaId":"m1","fileId":1,"language":"en"}"#;
    let (status, _) = send(
        &app,
        cross_origin(
            "POST",
            "/api/media/subtitles/grab",
            Some("s-alice"),
            Some(body),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/media/subtitles/grab",
            None,
            Some(ORIGIN),
            Some(body),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/media/subtitles/grab",
            Some("s-alice"),
            Some(ORIGIN),
            Some(body),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body["error"],
        "Subtitle download is not configured (OPENSUBTITLES_API_KEY unset)."
    );
}
