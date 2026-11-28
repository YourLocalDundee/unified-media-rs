//! `POST /api/media/scan`: admin only, queued as a job the caller can follow.

mod common;

use axum::http::StatusCode;
use um_db::testing::TestDb;

use common::*;

#[tokio::test]
async fn a_scan_is_an_admin_job() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(db.pool()).await;
    let app = app(db.pool().clone());
    assert_admin_only(&app, &[("POST", "/api/media/scan")]).await;
    assert_cross_origin_refused(&app, &[("POST", "/api/media/scan")]).await;

    let (status, body) = send(&app, admin_request("POST", "/api/media/scan", None)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["jobId"].as_str().map(str::len), Some(16));

    // The job is readable by whoever started it, and finishes: with no MEDIA_ROOTS there is
    // nothing to walk and no TMDB client to ask.
    let uri = format!("/api/jobs/{}", body["jobId"].as_str().unwrap());
    let mut last = serde_json::Value::Null;
    for _ in 0..50 {
        let (status, job) = send(&app, admin_request("GET", &uri, None)).await;
        assert_eq!(status, StatusCode::OK);
        last = job;
        if last["status"] == "done" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(last["status"], "done", "{last}");
    assert_eq!(last["result"]["scanned"], 0);
}
