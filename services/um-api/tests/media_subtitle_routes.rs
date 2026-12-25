//! The player's manual subtitle picker, `routes::media_subtitles`: the gates, and what each route
//! answers before it would reach OpenSubtitles.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::json;
use um_clients::opensubtitles::{Config, OpenSubtitlesClient};
use um_db::testing::TestDb;
use um_media::subtitle_jobs::SubtitleService;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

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

#[tokio::test]
async fn a_candidate_names_its_uploader_and_format() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [
            { "id": "1", "attributes": {
                "release": "Film.1080p", "format": "ass",
                "uploader": { "uploader_id": 7, "name": "subber", "rank": "gold" },
                "files": [{ "file_id": 11, "file_name": "a.ass" }] } },
            // What most results look like: no format, and an anonymous uploader.
            { "id": "2", "attributes": {
                "uploader": { "uploader_id": null, "name": null },
                "files": [{ "file_id": 12, "file_name": "b.srt" }] } },
        ] })))
        .mount(&server)
        .await;
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, imdb_id, added_at, updated_at)
         VALUES ('m1', 'movie', 'Film', '/m/film.mkv', 'tt0133093', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("insert item");

    let config = Config {
        api_key: Some("test-key".into()),
        host: Some(server.uri().replace("http://", "")),
        ..Config::default()
    };
    let service = SubtitleService::new(
        db.pool().clone(),
        OpenSubtitlesClient::new(reqwest::Client::new(), config.clone()),
        reqwest::Client::new(),
        vec!["en".to_owned()],
        false,
    );
    let app = app_with_state(db.pool().clone(), |state| {
        state.with_subtitles(Some(Arc::new(service)), Some(config))
    });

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
    assert_eq!(status, StatusCode::OK, "{body}");
    let candidate = |file_id: i64| {
        body["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["fileId"] == file_id)
            .unwrap_or_else(|| panic!("no candidate {file_id} in {body}"))
            .clone()
    };
    assert_eq!(candidate(11)["uploader"], "subber");
    assert_eq!(candidate(11)["format"], "ass");
    assert_eq!(candidate(12)["uploader"], "");
    assert_eq!(candidate(12)["format"], "srt");
}
