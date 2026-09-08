//! Watch state: `POST /api/media/progress` and `GET /api/media/resume`.
//!
//! These are the first user-gated *writes* in the service, so the rule they establish is worth
//! stating plainly: **the row written is always the session's own.** The body names a `mediaId`
//! and nothing else that identifies anyone; there is no path here that reads a user id out of a
//! request. One user cannot move another's resume point, and the test file asserts it.
//!
//! Two tables move on one progress report. `media_watch_state` is the resume position — one row
//! per (user, item), overwritten in place — and `watch_events` is the history feed `/history` and
//! the admin activity views read. The second is best-effort in both directions: an item that is
//! not in the library records nothing, and a failure is logged rather than returned. That is the
//! reference's shape, and its reasoning is sound — a progress beacon that fails mid-playback is a
//! worse outcome than a history row that is briefly missing.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use um_auth::extract::RequireUser;
use um_auth::middleware::now_ms;
use um_db::writes::watch::WatchEvent;

use crate::routes::params::{clamp_or, js_number};
use crate::routes::{error, server_error};
use crate::state::AppState;

/// 100-nanosecond ticks in a second. Every playback position in this app is in ticks.
const TICKS_PER_SECOND: f64 = 10_000_000.0;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/media/progress", post(progress))
        .route("/api/media/resume", get(resume))
}

/// A progress beacon.
///
/// Every field is optional here so that a missing one produces the reference's own 400 rather
/// than a deserialization failure with a different message: the two are distinguishable, and the
/// player treats them differently.
#[derive(Debug, Deserialize)]
pub struct ProgressBody {
    #[serde(rename = "mediaId")]
    media_id: Option<String>,
    /// A JSON number, taken as `f64` because the reference never coerces it to an integer.
    #[serde(rename = "positionTicks")]
    position_ticks: Option<f64>,
    #[serde(default)]
    played: bool,
}

/// Record where the caller has got to.
///
/// The order of refusals is the reference's, with one exception noted in `party.rs` and in the
/// report: axum runs `RequireUser` as an extractor, so an anonymous cross-origin request is a 401
/// here where the reference answers the CSRF 403 first. Neither has a side effect, and the
/// session has already been resolved by the middleware either way.
async fn progress(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    headers: HeaderMap,
    body: Option<Json<ProgressBody>>,
) -> Response {
    if !state.auth.origins.permits(&headers) {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }

    // A body that is not JSON at all gets its own message. `/api/party` deliberately does not do
    // this — it folds a parse failure into "mediaId is required" — and the two are copied rather
    // than made consistent.
    let Some(Json(body)) = body else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    // `!mediaId` in the reference, so an empty string counts as absent.
    let media_id = body.media_id.filter(|id| !id.is_empty());
    let (Some(media_id), Some(position_ticks)) = (media_id, body.position_ticks) else {
        return error(
            StatusCode::BAD_REQUEST,
            "mediaId and positionTicks are required",
        );
    };
    // Truncated rather than passed through as a float. `position_ticks` is an INTEGER column, and
    // SQLite's affinity rules store a non-integral REAL as a REAL rather than rejecting it, so
    // the reference can and does leave fractional ticks in an integer column.
    let position_ticks = position_ticks as i64;

    let now = now_ms();
    // The user id comes from the session and from nowhere else.
    if let Err(err) = um_db::writes::watch::upsert_watch_state(
        &state.pool,
        &session.user_id,
        &media_id,
        position_ticks,
        body.played,
        now,
    )
    .await
    {
        return server_error("recording playback progress", err);
    }

    record_watch_event(
        &state,
        &session.user_id,
        &media_id,
        position_ticks,
        body.played,
        now,
    )
    .await;

    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

/// Refresh the caller's `watch_events` row for this item. Never fails the request.
///
/// An item that is not in the library records nothing: the row needs a title and a type, and
/// there is nothing to put in them.
async fn record_watch_event(
    state: &AppState,
    user_id: &str,
    media_id: &str,
    position_ticks: i64,
    played: bool,
    now: i64,
) {
    let subject = match um_db::queries::watch::watch_event_subject(&state.pool, media_id).await {
        Ok(Some(subject)) => subject,
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the item behind a progress report");
            return;
        }
    };

    let runtime_ticks = subject.runtime_ticks.unwrap_or(0);
    let watched_sec = (position_ticks as f64 / TICKS_PER_SECOND).round() as i64;
    // No runtime means no denominator: both the percentage and the duration stay NULL rather
    // than being reported as zero, which the activity views would render as "0% of 0s".
    let (progress_pct, duration_sec) = if runtime_ticks > 0 {
        (
            // Capped at 100. A player reporting slightly past the end is normal.
            Some((position_ticks as f64 / runtime_ticks as f64 * 100.0).min(100.0)),
            Some((runtime_ticks as f64 / TICKS_PER_SECOND).round() as i64),
        )
    } else {
        (None, None)
    };

    // An episode's history row carries its series' title as well as its own.
    let series_title = match (subject.r#type.as_str(), subject.series_id.as_deref()) {
        ("episode", Some(series_id)) => um_db::queries::watch::media_title(&state.pool, series_id)
            .await
            .unwrap_or_default(),
        _ => None,
    };

    let event = WatchEvent {
        user_id,
        item_id: media_id,
        item_title: &subject.title,
        series_title: series_title.as_deref(),
        item_type: &subject.r#type,
        season_num: subject.season_number,
        episode_num: subject.episode_number,
        progress_pct,
        duration_sec,
        watched_sec,
        completed: i64::from(played),
        at: now,
    };
    if let Err(err) = um_db::writes::watch::record_watch_event(&state.pool, &event).await {
        tracing::warn!(error = %err, "could not record a watch event");
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ResumeQuery {
    limit: Option<String>,
}

/// Continue Watching, for the caller.
///
/// `Number()` rather than `parseInt()`, matching this route in the reference — so `?limit=` is
/// `0` and answers an empty list, which is preserved.
///
/// **The lower bound is a departure.** The reference clamps with `Math.min(…, 50)` and nothing
/// else, so a negative or non-numeric `limit` reaches SQLite as a negative integer or a NULL, and
/// both mean *no limit at all* there: `?limit=abc` returns the caller's entire in-progress
/// history in one response. Clamping at zero and falling back to the default keeps the two
/// answers a caller can actually use and drops the unbounded read. This is the same departure
/// PLAN.md already records for `/api/media/items?limit=1.5`, from the other end.
async fn resume(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Query(query): Query<ResumeQuery>,
) -> Response {
    let limit = clamp_or(js_number(query.limit.as_deref().unwrap_or("12")), 0, 50, 12);

    match um_db::queries::watch::resume_items(&state.pool, &session.user_id, limit).await {
        Ok(items) => Json(items).into_response(),
        Err(err) => server_error("reading the resume list", err),
    }
}
