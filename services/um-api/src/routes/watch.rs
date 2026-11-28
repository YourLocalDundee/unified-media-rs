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
//!
//! Both routes sit behind the reference's `requireAuth()`, which refuses an account that owes a
//! password change as well as one with no session at all. The preamble that reproduces that lives
//! in [`crate::routes::account`], next to the ten other routes it governs, and is used from here
//! rather than written twice.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;
use um_db::writes::watch::WatchEvent;

use crate::routes::account::{json_body, mutating_session, required_field, Refusal};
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

/// Record where the caller has got to.
///
/// The order of refusals is the reference's: `verifyOrigin()`, then `requireAuth()`, then the
/// body. That order is why this takes [`MaybeSession`] and tests by hand rather than taking
/// [`RequireUser`] — an extractor rejection runs before the handler body, which would answer 401
/// to a cross-origin request the reference answers 403 to, before it has established whether the
/// browser it came from was signed in at all.
///
/// The body is read as bytes and parsed here rather than through a typed extractor, for the two
/// reasons `account.rs` gives at length: the reference's `req.json()` ignores the content type,
/// and a typed rejection renders a body no other route in this service produces.
async fn progress(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    // A body that is not JSON at all gets its own message. `/api/party` deliberately does not do
    // this — it folds a parse failure into "mediaId is required" — and the two are copied rather
    // than made consistent.
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    // `!mediaId` in the reference, so an empty string counts as absent.
    let media_id = required_field(&body, "mediaId");
    let (Some(media_id), Some(position_ticks)) = (media_id, ticks(body.get("positionTicks")))
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "mediaId and positionTicks are required",
        );
    };
    // `played` is JavaScript-truthy rather than strictly boolean, because the reference's
    // `if (played)` is.
    let played = body.get("played").is_some_and(truthy);

    let now = now_ms();
    // The user id comes from the session and from nowhere else.
    if let Err(err) = um_db::writes::watch::upsert_watch_state(
        &state.pool,
        &session.user_id,
        media_id,
        position_ticks,
        played,
        now,
    )
    .await
    {
        return server_error("recording playback progress", err);
    }

    record_watch_event(
        &state,
        &session.user_id,
        media_id,
        position_ticks,
        played,
        now,
    )
    .await;

    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

/// A playback position from the request body.
///
/// **Requiring a number is a departure**, and only from inputs the reference cannot survive. It
/// tests `positionTicks === undefined` and passes everything else through to a column declared
/// `INTEGER NOT NULL`: an explicit `null` violates that constraint and answers 500, and a string
/// is stored as text, where SQLite's type ordering puts it above every integer — so
/// `position_ticks > 0` is then true for `"abc"` and the item joins the caller's Continue Watching
/// row with a position no player can seek to. Both are refused here with the 400 the route already
/// has for a missing field. Same class as the malformed query parameters in `PLAN.md`.
///
/// Truncated rather than passed through as a float, matching the same clamp-then-truncate
/// resolution: SQLite's affinity rules store a non-integral REAL as a REAL rather than rejecting
/// it, so the reference can and does leave fractional ticks in an integer column.
fn ticks(value: Option<&Value>) -> Option<i64> {
    Some(value?.as_f64()? as i64)
}

/// JavaScript truthiness for a JSON value.
///
/// `{ played = false }` destructuring only fills in for `undefined`, so `played: null` survives as
/// null and is then falsy at `if (played)`; `played: 0` and `played: ""` are falsy the same way,
/// and any non-empty string or number is a play.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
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
/// No origin check: the reference guards only its mutating handlers, and adding one here would
/// refuse a cross-origin read it serves.
///
/// `Number()` rather than `parseInt()`, matching this route in the reference — so `?limit=` is
/// `0` and answers an empty list, which is preserved.
///
/// **The clamp is a departure**, and the three inputs it covers were measured against the running
/// app rather than reasoned about. The reference clamps with `Math.min(…, 50)` and nothing else,
/// so:
///
/// * `?limit=abc` is `Math.min(NaN, 50)`, which better-sqlite3 will not bind — **500**.
/// * `?limit=1.5` stays fractional and will not bind either — **500**.
/// * `?limit=-5` reaches SQLite as a negative `LIMIT`, which means no limit at all, and returns
///   the caller's entire in-progress history in one response.
///
/// Clamping into `0..=50` with a fallback answers all three with something a caller can use and
/// drops the unbounded read. This is the resolution `PLAN.md` already records for
/// `/api/media/items?limit=1.5`, applied to the same failure from the other end.
async fn resume(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Query(query): Query<ResumeQuery>,
) -> Response {
    // `requireAuth()` in the reference, which funnels an account owing a password change away
    // from every route but the one that resolves it.
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let limit = clamp_or(js_number(query.limit.as_deref().unwrap_or("12")), 0, 50, 12);

    let items =
        match um_db::queries::watch::resume_items(&state.pool, &session.user_id, limit).await {
            Ok(items) => items,
            Err(err) => return server_error("reading the resume list", err),
        };
    // Each item as the reference's dashboard rendered it, which read these beside the row: how far
    // in the caller is, and for an episode its show (the card's title and fallback poster). Added
    // fields only, so a caller reading the bare rows is unaffected.
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let position =
            um_db::queries::watch::position_ticks(&state.pool, &session.user_id, &item.id)
                .await
                .unwrap_or(0);
        let series = match item.series_id.as_deref() {
            Some(id) => um_db::queries::media::item_by_id(&state.pool, id)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let mut row = serde_json::to_value(&item).unwrap_or(Value::Null);
        if let Value::Object(map) = &mut row {
            map.insert("positionTicks".into(), json!(position));
            map.insert(
                "series".into(),
                series.map_or(Value::Null, |s| {
                    json!({ "title": s.title, "poster_path": s.poster_path, "backdrop_path": s.backdrop_path })
                }),
            );
        }
        out.push(row);
    }
    Json(out).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_position_is_a_number_or_it_is_nothing() {
        assert_eq!(ticks(Some(&json!(120))), Some(120));
        // Truncated, as the query-parameter clamp is.
        assert_eq!(ticks(Some(&json!(120.9))), Some(120));
        assert_eq!(ticks(None), None);
        // The two the reference cannot survive: NOT NULL, and a string above every integer.
        assert_eq!(ticks(Some(&json!(null))), None);
        assert_eq!(ticks(Some(&json!("120"))), None);
    }

    #[test]
    fn played_follows_javascript_truthiness() {
        assert!(truthy(&json!(true)));
        assert!(truthy(&json!(1)));
        assert!(truthy(&json!("yes")));
        assert!(!truthy(&json!(false)));
        assert!(!truthy(&json!(null)));
        assert!(!truthy(&json!(0)));
        assert!(!truthy(&json!("")));
    }
}
