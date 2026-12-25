//! `/api/subtitle/*` — the admin subtitles page: the wants list, a status change or delete on one
//! want, the three manual passes (scan, recheck, download) and the OpenSubtitles account check.
//!
//! All admin. The reads go through `RequireAdmin`; the writes through `admin_refusal`, so the
//! origin is refused before the session is considered, as everywhere else. The passes are the
//! same [`um_media::subtitle_jobs::SubtitleService`] the media service runs on its schedule,
//! called on demand here.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireAdmin};
use um_auth::middleware::now_ms;

use crate::routes::account::json_body;
use crate::routes::params::js_parse_int;
use crate::routes::{admin_refusal, error, server_error};
use crate::state::AppState;

const STATUSES: [&str; 4] = ["wanted", "downloaded", "skipped", "failed"];

/// Download runs an admin may start in an hour. Each run spends OpenSubtitles' daily quota, so a
/// retry loop in the page would burn the day's allowance as surely as an attacker.
const DOWNLOAD_RUNS_PER_HOUR: u32 = 10;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/subtitle", get(list))
        .route("/api/subtitle/counts", get(counts))
        .route("/api/subtitle/{id}", patch(set_status).delete(remove))
        .route("/api/subtitle/scan", post(scan))
        .route("/api/subtitle/recheck", post(recheck))
        .route("/api/subtitle/download", post(download))
        .route("/api/subtitle/account", get(account))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    filter: Option<String>,
    offset: Option<String>,
}

/// `GET /api/subtitle?filter=&offset=` — 200 wants, newest first, after the first `offset`; an
/// unknown filter is no filter, and an offset that is not a count is none.
async fn list(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Query(query): Query<ListQuery>,
) -> Response {
    let status = query
        .filter
        .as_deref()
        .filter(|filter| STATUSES.contains(filter));
    let offset = query
        .offset
        .as_deref()
        .and_then(|offset| offset.parse::<i64>().ok())
        .map_or(0, |offset| offset.max(0));
    match um_db::queries::subtitles::list_wants(&state.pool, status, offset).await {
        Ok(rows) => Json(rows).into_response(),
        Err(err) => server_error("listing subtitle wants", err),
    }
}

/// `GET /api/subtitle/counts` — how many wants there are of each status, whatever the list's page,
/// and how long that page is.
async fn counts(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    let rows = match um_db::queries::subtitles::count_wants(&state.pool).await {
        Ok(rows) => rows,
        Err(err) => return server_error("counting subtitle wants", err),
    };
    let counts: serde_json::Map<String, Value> = STATUSES
        .iter()
        .map(|status| {
            let count = rows.iter().find(|(s, _)| s == status).map_or(0, |r| r.1);
            ((*status).to_owned(), json!(count))
        })
        .collect();
    Json(json!({
        "counts": counts,
        "total": rows.iter().map(|r| r.1).sum::<i64>(),
        "pageSize": um_db::queries::subtitles::WANTS_PAGE,
    }))
    .into_response()
}

/// `parseInt` of the path id; `None` is the reference's `isNaN` branch.
fn want_id(raw: &str) -> Option<i64> {
    let id = js_parse_int(raw);
    (id.is_finite() && id.abs() <= i64::MAX as f64).then_some(id as i64)
}

/// `PATCH /api/subtitle/{id}` — set one want's status. Answers the updated row.
async fn set_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = want_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match um_db::queries::subtitles::want_by_id(&state.pool, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a subtitle want", err),
    }
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let Some(status) = body
        .get("status")
        .and_then(Value::as_str)
        .filter(|status| STATUSES.contains(status))
    else {
        return error(StatusCode::BAD_REQUEST, "Invalid status");
    };
    if let Err(err) =
        um_db::queries::subtitles::set_status_only(&state.pool, id, status, now_ms()).await
    {
        return server_error("setting a subtitle want's status", err);
    }
    match um_db::queries::subtitles::want_by_id(&state.pool, id).await {
        Ok(row) => Json(row).into_response(),
        Err(err) => server_error("reading a subtitle want", err),
    }
}

/// `DELETE /api/subtitle/{id}` — `204` when a want was deleted, `404` when there was none.
async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(id) = want_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    match um_db::queries::subtitles::delete_want(&state.pool, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => server_error("deleting a subtitle want", err),
    }
}

/// `POST /api/subtitle/scan` — make sure every playable file wants subtitles. Runs inline, as the
/// reference does, and answers what it did.
async fn scan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(service) = state.subtitles.clone() else {
        return unconfigured();
    };
    match service.scan(now_ms()).await {
        Ok(summary) => Json(json!({
            "scanned": summary.scanned,
            "created": summary.created,
            "pruned": summary.pruned,
            "seriesRenumbered": summary.series_renumbered,
        }))
        .into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

/// `POST /api/subtitle/recheck` — put every `skipped` want back to `wanted`. Status only; the next
/// download run does the searching.
async fn recheck(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    match um_db::queries::subtitles::reset_skipped_to_wanted(&state.pool, now_ms()).await {
        Ok(reset) => Json(json!({ "reset": reset })).into_response(),
        Err(err) => server_error("resetting skipped subtitle wants", err),
    }
}

/// `POST /api/subtitle/download` — queue a download run. `202` with the job to poll.
async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    let user_id = session.user_id().unwrap_or_default().to_owned();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    if let Some(refused) = crate::routes::hourly_limit(
        &state,
        &format!("subtitle-download:{user_id}"),
        DOWNLOAD_RUNS_PER_HOUR,
        "Too many subtitle download runs. Try again later.",
    ) {
        return refused;
    }
    let Some(service) = state.subtitles.clone() else {
        return unconfigured();
    };
    let job = state
        .jobs
        .enqueue("subtitle-download", &user_id, move || async move {
            let summary = service
                .download_pending(now_ms())
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({
                "downloaded": summary.downloaded,
                "skipped": summary.skipped,
                "failed": summary.failed,
                "quotaExhausted": summary.quota_exhausted,
            }))
        });
    (
        StatusCode::ACCEPTED,
        Json(json!({ "jobId": job.id, "status": job.status })),
    )
        .into_response()
}

/// `GET /api/subtitle/account` — the OpenSubtitles account and its quota. Logs in; spends no
/// download.
async fn account(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    let config = state.opensubtitles.clone().unwrap_or_default();
    if config.api_key.is_none() {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "OPENSUBTITLES_API_KEY is not set.",
        );
    }
    if config.username.is_none() || config.password.is_none() {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "OPENSUBTITLES_USERNAME / OPENSUBTITLES_PASSWORD are not set — login is required for the VIP quota.",
        );
    }
    let client =
        um_clients::opensubtitles::OpenSubtitlesClient::new(reqwest::Client::new(), config);
    match client.user_info().await {
        Ok(Some(info)) => Json(info).into_response(),
        Ok(None) => error(
            StatusCode::BAD_GATEWAY,
            "OpenSubtitles login failed — check credentials.",
        ),
        Err(err) => error(StatusCode::BAD_GATEWAY, &err.to_string()),
    }
}

fn unconfigured() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "The subtitle service is not configured.",
    )
}
