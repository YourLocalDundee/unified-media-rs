//! Playback and liveness, `routes::playback`: health, direct play with byte ranges, a want's
//! subtitle as WebVTT, and the pass-through to um-media (a wiremock server here).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sqlx::SqlitePool;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

async fn library_file(pool: &SqlitePool, id: &str, path: &str) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at)
         VALUES (?, 'movie', 'Film', ?, 0, 0)",
    )
    .bind(id)
    .bind(path)
    .execute(pool)
    .await
    .expect("insert item");
}

async fn body_bytes(response: axum::response::Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec()
}

fn get(uri: &str, range: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().uri(uri);
    if let Some(range) = range {
        builder = builder.header("range", range);
    }
    builder.body(Body::empty()).expect("build")
}

#[tokio::test]
async fn health_answers_with_the_database_state() {
    let db = TestDb::new().await.expect("db");
    let app = app(db.pool().clone());
    let (status, body) = send(&app, get("/api/health", None)).await;
    // The test process has no MEDIA_ROOTS, so the database alone decides.
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["db"], true);
    assert_eq!(body["status"], "ok");
    assert!(body["timestamp"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn direct_play_serves_whole_files_and_ranges() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("film.mkv");
    std::fs::write(&file, b"0123456789").expect("write");
    library_file(db.pool(), "m1", file.to_str().unwrap()).await;
    let app = app(db.pool().clone());

    let response = raw(&app, get("/api/media/stream/m1", None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "video/x-matroska");
    assert_eq!(body_bytes(response).await, b"0123456789");

    let response = raw(&app, get("/api/media/stream/m1", Some("bytes=2-4"))).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 2-4/10");
    assert_eq!(body_bytes(response).await, b"234");

    let response = raw(&app, get("/api/media/stream/m1", Some("bytes=-3"))).await;
    assert_eq!(body_bytes(response).await, b"789");

    let response = raw(&app, get("/api/media/stream/m1", Some("bytes=20-"))).await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()["content-range"], "bytes */10");

    assert_eq!(
        raw(&app, get("/api/media/stream/nope", None))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    library_file(db.pool(), "gone", "/no/such/file.mkv").await;
    assert_eq!(
        raw(&app, get("/api/media/stream/gone", None))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_downloaded_srt_is_served_as_webvtt_to_a_signed_in_viewer() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let dir = tempfile::tempdir().expect("dir");
    let srt = dir.path().join("film.en.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").expect("write");
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO subtitle_wants (media_item_id, title, language, status, subtitle_path,
                                     created_at, updated_at)
         VALUES ('m1', 'Film', 'en', 'downloaded', ?, 0, 0) RETURNING id",
    )
    .bind(srt.to_str().unwrap())
    .fetch_one(db.pool())
    .await
    .expect("insert want");
    let app = app(db.pool().clone());
    let uri = format!("/api/media/subtitles/want/{id}");

    let response = raw(&app, request("GET", &uri, Some("s-alice"), None, None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/vtt; charset=utf-8"
    );
    let text = String::from_utf8(body_bytes(response).await).unwrap();
    assert!(text.starts_with("WEBVTT"), "{text}");
    assert!(text.contains("00:00:01.000 --> 00:00:02.000"), "{text}");

    assert_eq!(
        raw(&app, request("GET", &uri, None, None, None))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let missing = raw(
        &app,
        request(
            "GET",
            "/api/media/subtitles/want/999",
            Some("s-alice"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn hls_and_subtitle_tracks_come_from_the_media_service() {
    let media = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/hls/m1/a0/master.m3u8"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw("#EXTM3U\n", "application/vnd.apple.mpegurl"),
        )
        .mount(&media)
        .await;
    Mock::given(method("GET"))
        .and(path("/subtitles/embedded/m1/3"))
        .respond_with(ResponseTemplate::new(404).set_body_string("no track"))
        .mount(&media)
        .await;
    let db = TestDb::new().await.expect("db");
    let url = media.uri();
    let app = app_with_state(db.pool().clone(), |state| state.with_media_url(Some(url)));

    let response = raw(&app, get("/api/media/hls/m1/a0/master.m3u8", None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(body_bytes(response).await, b"#EXTM3U\n");

    let response = raw(&app, get("/api/media/subtitles/embedded/m1/3", None)).await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "the service's status passes through"
    );

    let bare = common::app(db.pool().clone());
    assert_eq!(
        raw(&bare, get("/api/media/hls/m1/a0/master.m3u8", None))
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn the_software_preference_and_the_not_ready_answer_both_pass_through() {
    let media = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/hls/m1/a0h720/master.m3u8"))
        .and(query_param("hw", "software"))
        .respond_with(ResponseTemplate::new(200).set_body_string("#EXTM3U\n"))
        .mount(&media)
        .await;
    Mock::given(method("GET"))
        .and(path("/hls/m1/a0h720/seg00009.ts"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("x-transcode-status", "segment-not-ready")
                .insert_header("retry-after", "5"),
        )
        .mount(&media)
        .await;
    let db = TestDb::new().await.expect("db");
    let url = media.uri();
    let app = app_with_state(db.pool().clone(), |state| state.with_media_url(Some(url)));

    let uri = "/api/media/hls/m1/a0h720/master.m3u8?hw=software";
    assert_eq!(raw(&app, get(uri, None)).await.status(), StatusCode::OK);

    let response = raw(&app, get("/api/media/hls/m1/a0h720/seg00009.ts", None)).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.headers()["x-transcode-status"],
        "segment-not-ready"
    );
    assert_eq!(response.headers()["retry-after"], "5");
}

#[tokio::test]
async fn a_redirect_to_another_audio_track_reaches_the_player() {
    let media = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/hls/m1/a5/master.m3u8"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "../a0/master.m3u8"))
        .mount(&media)
        .await;
    Mock::given(method("GET"))
        .and(path("/hls/m1/a0/master.m3u8"))
        .respond_with(ResponseTemplate::new(200).set_body_string("#EXTM3U\n"))
        .mount(&media)
        .await;
    let db = TestDb::new().await.expect("db");
    let url = media.uri();
    let app = app_with_state(db.pool().clone(), |state| state.with_media_url(Some(url)));

    // Followed here instead, the player would have a playlist for a0 under the address of a5 and
    // every segment in it would be looked for under a5.
    let response = raw(&app, get("/api/media/hls/m1/a5/master.m3u8", None)).await;
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(response.headers()["location"], "../a0/master.m3u8");
}

#[tokio::test]
async fn a_subtitle_that_is_not_plain_utf_8_is_still_served() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let dir = tempfile::tempdir().expect("dir");
    let app = app(db.pool().clone());
    for (name, bytes, starts, has) in [
        // Latin-1: the e-acute is one byte, which is not UTF-8.
        (
            "latin1.srt",
            &b"1\n00:00:01,000 --> 00:00:02,000\nCaf\xe9\n"[..],
            "WEBVTT",
            "Caf\u{fffd}",
        ),
        // A byte-order mark in front of a header that is already there.
        (
            "bom.vtt",
            &b"\xef\xbb\xbfWEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHello\n"[..],
            "WEBVTT\n\n00:00:01.000",
            "Hello",
        ),
    ] {
        let file = dir.path().join(name);
        std::fs::write(&file, bytes).expect("write");
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO subtitle_wants (media_item_id, title, language, status, subtitle_path,
                                         created_at, updated_at)
             VALUES (?, 'Film', 'en', 'downloaded', ?, 0, 0) RETURNING id",
        )
        .bind(name)
        .bind(file.to_str().unwrap())
        .fetch_one(db.pool())
        .await
        .expect("insert want");

        let uri = format!("/api/media/subtitles/want/{id}");
        let response = raw(&app, request("GET", &uri, Some("s-alice"), None, None)).await;
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        let text = String::from_utf8(body_bytes(response).await).unwrap();
        assert!(text.starts_with(starts), "{name}: {text:?}");
        assert!(text.contains(has), "{name}: {text:?}");
        assert_eq!(text.matches("WEBVTT").count(), 1, "{name}: {text:?}");
    }
}
