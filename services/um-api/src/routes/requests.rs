//! User media requests: `/api/requests` and `/api/requests/{id}`.
//!
//! The first group in this service where *what a route does* depends on the caller's role rather
//! than only on whether they have one. An admin listing requests sees everyone's; a user sees their
//! own. Both reach the same route and the same handler, and the split is one branch on
//! `session.role` — copied from the reference, where it is also one branch.
//!
//! ### A missing request and somebody else's request are the same answer
//!
//! Both are **404**, never 403. That is deliberate in the reference and worth keeping deliberate
//! here: a 403 on another user's request id confirms the id exists, which turns
//! `/api/requests/{n}` into an enumeration oracle over what everyone in the house has asked for.
//! The ownership check therefore answers with the not-found body rather than a refusal, and the
//! tests assert the status rather than the message so the two stay indistinguishable.
//!
//! ### What creates a request, and what only queues one
//!
//! Two independent dimensions decide, and the gate is one line of the reference that took a while
//! to read correctly:
//!
//! * **Retention** — `quick` (the UI calls it 48hr) or `longterm`.
//! * **Method** — `auto-pick`, or `interactive` when the user chose a release by hand.
//!
//! Immediate approval happens **only** for `quick` + `auto-pick`. An interactive pick always goes
//! to the admin queue, for either retention: the reference's own comment records that the earlier
//! quick+interactive shortcut skipped the slot accounting and added a torrent before any
//! bookkeeping, which orphaned the download when the request was later cleaned up.
//!
//! Approval here still does not grab anything. It creates the `wanted` item and moves the request
//! to `approved`; the user confirms the actual release through `/api/grab/candidates` and
//! `/api/grab/confirm`. If they never do, the five-minute grab tick picks the item up like any
//! other.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;
use um_auth::session::SessionData;
use um_db::queries::requests_api::RequestRecord;
use um_db::writes::monitored_items::NewItem;
use um_db::writes::requests_api::NewRequest;

use crate::routes::account::{json_body, mutating_session, Refusal};
use crate::routes::{error, server_error};
use crate::state::AppState;

/// Concurrent quick-retention slots, per user, per media type.
///
/// TV gets two because a household watching two shows at once is ordinary and one slot would make
/// the feature useless for series.
const QUICK_LIMIT_MOVIE: i64 = 1;
const QUICK_LIMIT_TV: i64 = 2;

/// `20` creates an hour, per user. The reference's number.
const CREATE_LIMIT: u32 = 20;
const CREATE_WINDOW_MS: i64 = 60 * 60 * 1000;

/// The profile a request falls back to when the user named none. Row 1 is "Any" in the baseline.
const DEFAULT_QUALITY_PROFILE: i64 = 1;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/requests", get(list).post(create))
        .route("/api/requests/{id}", get(detail).delete(remove))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    status: Option<String>,
}

/// List requests — everyone's for an admin, the caller's own for anyone else.
///
/// No origin check: this is a read, and the reference guards only its mutating handlers.
///
/// `?status=` with an empty value filters nothing, because the reference's `statusParam ? … :
/// undefined` treats an empty string as absent. An unrecognised status is passed through to SQL
/// and matches nothing, which answers an empty list rather than a 400 — also the reference's
/// behaviour, and the contract's enum is a description of what the UI sends rather than a
/// validation the route performs.
async fn list(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Query(query): Query<ListQuery>,
) -> Response {
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let status = query.status.as_deref().filter(|text| !text.is_empty());

    let rows = if session.is_admin() {
        um_db::queries::requests_api::all_requests(&state.pool, status).await
    } else {
        um_db::queries::requests_api::user_requests(&state.pool, &session.user_id, status).await
    };

    match rows {
        Ok(rows) => Json(rows).into_response(),
        Err(err) => server_error("listing requests", err),
    }
}

/// One request, if it is the caller's or the caller is an admin.
async fn detail(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Path(id): Path<String>,
) -> Response {
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let Some(id) = request_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };

    match visible_request(&state, &session, id).await {
        Ok(Ok(request)) => Json(request).into_response(),
        Ok(Err(refusal)) => refusal,
        Err(err) => server_error("reading a request", err),
    }
}

/// Delete a request, and the title's shared rows with it when nobody else wants them.
///
/// Refuses in the reference's order — origin, then session — so a cross-origin probe cannot learn
/// whether the browser it came from is signed in.
async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let Some(id) = request_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };

    let request = match visible_request(&state, &session, id).await {
        Ok(Ok(request)) => request,
        Ok(Err(refusal)) => return refusal,
        Err(err) => return server_error("reading a request", err),
    };

    // The co-owner guard. Anyone else still wanting this title means the shared monitored items
    // and torrents stay, and only the request row goes.
    let others = match um_db::queries::requests_api::other_requests_for(
        &state.pool,
        request.tmdb_id,
        &request.media_type,
        id,
    )
    .await
    {
        Ok(others) => others,
        Err(err) => return server_error("counting other requests for a title", err),
    };

    if others > 0 {
        return match um_db::writes::requests_api::delete_request(&state.pool, id).await {
            Ok(true) => StatusCode::NO_CONTENT.into_response(),
            Ok(false) => not_found(),
            Err(err) => server_error("deleting a request", err),
        };
    }

    // Read the hashes before anything is deleted — afterwards the join has nothing to walk — and
    // remove the torrents before the rows, so a failure here leaves a recoverable state rather
    // than rows pointing at torrents nobody will ever collect.
    match um_db::queries::requests_api::info_hashes_for(
        &state.pool,
        request.tmdb_id,
        &request.media_type,
    )
    .await
    {
        Ok(hashes) if !hashes.is_empty() => remove_torrents(&state, &hashes).await,
        Ok(_) => {}
        Err(err) => {
            // Best-effort, like the removal it feeds: a request the user asked to delete should
            // still go away when the torrent bookkeeping cannot be read.
            tracing::warn!(error = %err, "could not resolve torrents behind a deleted request");
        }
    }

    match um_db::writes::requests_api::delete_with_cascade(
        &state.pool,
        id,
        request.tmdb_id,
        &request.media_type,
    )
    .await
    {
        Ok(summary) if summary.deleted => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => not_found(),
        Err(err) => server_error("deleting a request", err),
    }
}

/// Remove torrents from the download client, keeping their files.
///
/// **Never fails the request.** The reference logs and carries on for the same reason: the rows
/// are about to go either way, and a torrent left in the client is a smaller problem than a
/// request the user cannot delete. `delete_files` is false so already-imported media on disk
/// survives — the one thing this must never take with it.
async fn remove_torrents(state: &AppState, hashes: &[String]) {
    let Some(client) = state.downloads.as_ref() else {
        tracing::warn!(
            count = hashes.len(),
            "no download client configured; torrents behind this request were left in place"
        );
        return;
    };
    if let Err(err) = client.delete_torrents(hashes, false).await {
        tracing::warn!(error = %err, count = hashes.len(), "torrent cleanup failed");
    }
}

/// Create a request, and approve it on the spot when it is the one combination that qualifies.
async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let now = now_ms();
    let decision = state.rate_limiter.check(
        &format!("create-request:{}", session.user_id),
        CREATE_LIMIT,
        CREATE_WINDOW_MS,
        now,
    );
    if !decision.allowed {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(
                "retry-after",
                (decision.retry_after_ms / 1000).max(1).to_string(),
            )],
            Json(json!({ "error": "Too many requests" })),
        )
            .into_response();
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    // `!tmdbId || !mediaType || !title` in the reference, so a zero id and an empty title are
    // absent as far as this guard is concerned.
    let tmdb_id = body.get("tmdbId").and_then(Value::as_i64).unwrap_or(0);
    let media_type = string_of(&body, "mediaType").unwrap_or_default();
    let title = string_of(&body, "title").unwrap_or_default();
    if tmdb_id == 0 || media_type.is_empty() || title.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "tmdbId, mediaType, and title are required",
        );
    }

    // **A departure**, and the same class as the malformed query parameters in `PLAN.md`. The
    // reference checks that `mediaType` is present and never that it is one of the two the column
    // allows, so `mediaType: "film"` reaches a `CHECK(media_type IN ('movie','tv'))` and answers
    // 500. Refusing it with the 400 this route already has for a bad body is the same resolution
    // applied to the same failure.
    if media_type != "movie" && media_type != "tv" {
        return error(
            StatusCode::BAD_REQUEST,
            "tmdbId, mediaType, and title are required",
        );
    }

    let year = body.get("year").and_then(Value::as_i64);

    // `'48hr'` is the UI's name for the stored value `'quick'`; anything else, including an
    // omitted field, is long-term.
    let retention = match string_of(&body, "requestType").as_deref() {
        Some("48hr") | Some("quick") => "quick",
        _ => "longterm",
    };
    // A hand-picked release makes this interactive whether or not the client said so.
    let picked = body.get("pickedTorrent").filter(|value| !value.is_null());
    let method = if string_of(&body, "requestMethod").as_deref() == Some("interactive")
        || picked.is_some()
    {
        "interactive"
    } else {
        "auto-pick"
    };

    let language = trimmed_or_any(&body, "language");
    let audio_mode = trimmed_or_any(&body, "audioMode");
    // A non-positive or absent profile falls back to the default rather than being refused.
    let quality_profile_id = body
        .get("quality_profile_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);

    let immediate = retention == "quick" && method == "auto-pick";

    // One live request per title per user. An expired one is deleted first so its slot in
    // `UNIQUE(user_id, tmdb_id, media_type)` does not collide with the new row.
    match um_db::queries::requests_api::request_by_tmdb(
        &state.pool,
        &session.user_id,
        tmdb_id,
        &media_type,
    )
    .await
    {
        Ok(Some((_, status))) if status != "expired" => {
            return error(StatusCode::CONFLICT, "Already requested");
        }
        Ok(Some((existing_id, _))) => {
            if let Err(err) =
                um_db::writes::requests_api::delete_request(&state.pool, existing_id).await
            {
                return server_error("clearing an expired request", err);
            }
        }
        Ok(None) => {}
        Err(err) => return server_error("checking for an existing request", err),
    }

    // Back-catalogue only, and only on the path that would approve without an admin looking. An
    // interactive pick is queued regardless of year, so it is not checked here.
    //
    // 422 rather than 429 on purpose: this is a content rule, not a slot limit, and the client
    // shows "limit reached" for a 429. The `code` is what lets it branch without reading prose.
    if immediate && !year.is_some_and(|year| year < current_year(now)) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "code": "year_not_eligible",
                "error": "48hr Access is only available for content released before this year. Try Long-term instead.",
            })),
        )
            .into_response();
    }

    let scope_type = string_of(&body, "scopeType").unwrap_or_else(|| {
        if media_type == "movie" {
            "movie".to_string()
        } else {
            "full".to_string()
        }
    });
    let seasons = json_text(&body, "seasons");
    let scope_seasons = json_text(&body, "scopeSeasons");
    let scope_episodes = json_text(&body, "scopeEpisodes");
    let monitor_future = body
        .get("monitorFuture")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let poster_path = string_of(&body, "posterPath");
    let overview = string_of(&body, "overview");

    let new = NewRequest {
        user_id: &session.user_id,
        tmdb_id,
        media_type: &media_type,
        title: &title,
        year,
        poster_path: poster_path.as_deref(),
        overview: overview.as_deref(),
        seasons: seasons.clone(),
        request_type: retention,
        scope_type: scope_type.clone(),
        scope_seasons: scope_seasons.clone(),
        scope_episodes: scope_episodes.clone(),
        scope_label: None,
        monitor_future,
        now,
    };
    let id = match um_db::writes::requests_api::create_request(&state.pool, &new).await {
        Ok(id) => id,
        Err(err) => return server_error("creating a request", err),
    };

    if let Err(err) = um_db::writes::requests_api::set_request_details(
        &state.pool,
        id,
        method,
        &language,
        &audio_mode,
        quality_profile_id,
        now,
    )
    .await
    {
        return server_error("recording how a request was made", err);
    }

    // An interactive pick is stored and queued. The approve route grabs exactly this release.
    if let Some(picked) = picked {
        if let Err(err) = um_db::writes::requests_api::set_preferred_release(
            &state.pool,
            id,
            &picked.to_string(),
            now,
        )
        .await
        {
            return server_error("recording a picked release", err);
        }
        return created(&state, id, None).await;
    }

    if immediate {
        return match try_auto_approve(&state, id, now).await {
            Ok(Some(item_id)) => created(&state, id, Some(item_id)).await,
            // All-or-nothing: a request that cannot have a slot leaves nothing behind.
            Ok(None) => {
                if let Err(err) = um_db::writes::requests_api::delete_request(&state.pool, id).await
                {
                    return server_error("rolling back an unapprovable request", err);
                }
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({
                        "error": "48hr Access limit reached (1 movie or 2 shows max). Try Long-term instead.",
                    })),
                )
                    .into_response()
            }
            Err(err) => server_error("auto-approving a request", err),
        };
    }

    created(&state, id, None).await
}

/// Re-read the row and answer 201, with `itemId` alongside it when one was created.
///
/// `itemId` is not a column — it is what lets the client open the grab-confirmation modal against
/// the item this call just made, so it rides on the response rather than being looked up again.
async fn created(state: &AppState, id: i64, item_id: Option<i64>) -> Response {
    let row = match um_db::queries::requests_api::request_by_id(&state.pool, id).await {
        Ok(Some(row)) => row,
        // The row was written a moment ago and read back through the same pool. Absent means the
        // user row behind the join went with it, which is a 500 and not an empty 201.
        Ok(None) => return server_error("re-reading a created request", "row vanished"),
        Err(err) => return server_error("re-reading a created request", err),
    };

    let Some(item_id) = item_id else {
        return (StatusCode::CREATED, Json(row)).into_response();
    };

    let mut body = match serde_json::to_value(&row) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    body.insert("itemId".to_string(), json!(item_id));
    (StatusCode::CREATED, Json(Value::Object(body))).into_response()
}

/// Approve a quick auto-pick request, if it has a slot.
///
/// Returns the monitored item the grab-confirmation flow opens against, or `None` when the user is
/// at their limit — which is the caller's cue to undo the request entirely.
///
/// **Nothing is grabbed here.** The item is created `wanted` and the request moves to `approved`;
/// the release is chosen later, by the user through the confirmation modal or by the grab tick if
/// they walk away.
///
/// *Unported:* the reference also kicks off a fire-and-forget TMDB fetch of alternative titles so
/// the AKA fallback is warm by the time a grab happens. It is enrichment — explicitly non-fatal,
/// never awaited, and it only makes a later search slightly better — and it belongs with the grab
/// routes that consume it rather than being bolted on here.
async fn try_auto_approve(
    state: &AppState,
    id: i64,
    now: i64,
) -> Result<Option<i64>, um_db::error::DbError> {
    let Some(request) = um_db::queries::requests_api::request_by_id(&state.pool, id).await? else {
        return Ok(None);
    };

    // Re-checked from the row rather than trusted from the caller, because this is the function
    // that decides whether a request is allowed to skip an admin.
    if request.request_type.as_deref() != Some("quick") || request.request_method != "auto-pick" {
        return Ok(None);
    }
    if !request.year.is_some_and(|year| year < current_year(now)) {
        return Ok(None);
    }

    let limit = if request.media_type == "movie" {
        QUICK_LIMIT_MOVIE
    } else {
        QUICK_LIMIT_TV
    };
    let active = um_db::queries::requests_api::active_quick_count(
        &state.pool,
        &request.user_id,
        &request.media_type,
    )
    .await?;
    if active >= limit {
        return Ok(None);
    }

    let scope_seasons: Option<Value> = request
        .scope_seasons
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok());
    let scope_episodes: Option<Value> = request
        .scope_episodes
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok());
    let scope_key = um_rank::compute_scope_key(
        &request.media_type,
        request.scope_type.as_deref(),
        scope_seasons.as_ref(),
        scope_episodes.as_ref(),
    );

    // Fetch-or-create: an item another request already queued for this exact scope is reused, so
    // the confirmation modal opens against the one item rather than a duplicate.
    let item = um_db::writes::monitored_items::create(
        &state.pool,
        &NewItem {
            media_type: &request.media_type,
            title: &request.title,
            tmdb_id: Some(request.tmdb_id),
            year: request.year,
            quality_profile_id: request
                .quality_profile_id
                .filter(|id| *id > 0)
                .unwrap_or(DEFAULT_QUALITY_PROFILE),
            scope_type: request.scope_type.as_deref().unwrap_or("full"),
            scope_key: &scope_key,
            scope_seasons: request.scope_seasons.as_deref(),
            scope_episodes: request.scope_episodes.as_deref(),
            monitor_future: request.monitor_future.unwrap_or(0) != 0,
            language: &request.language,
            audio_mode: &request.audio_mode,
        },
        now,
    )
    .await?;

    um_db::writes::requests_api::approve_auto(&state.pool, id, now).await?;
    Ok(Some(item.id()))
}

/// A request the caller is allowed to see, or the refusal to answer instead.
///
/// The outer `Result` is the database; the inner one is the answer. Somebody else's request and a
/// request that does not exist are the same 404 — see the module note.
async fn visible_request(
    state: &AppState,
    session: &SessionData,
    id: i64,
) -> Result<Result<RequestRecord, Response>, um_db::error::DbError> {
    let Some(request) = um_db::queries::requests_api::request_by_id(&state.pool, id).await? else {
        return Ok(Err(not_found()));
    };
    if !session.is_admin() && request.user_id != session.user_id {
        return Ok(Err(not_found()));
    }
    Ok(Ok(request))
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Request not found")
}

/// `parseInt(id, 10)`, refusing what the reference refuses.
///
/// The reference's `isNaN` guard rejects a non-numeric id and accepts anything starting with
/// digits, so `12abc` is request 12. That is reproduced rather than tightened: the shared
/// [`crate::routes::params::js_parse_int`] is the same coercion, and a route that accepted a
/// narrower set of ids than the reference would 400 on links the app itself produces.
fn request_id(raw: &str) -> Option<i64> {
    let parsed = crate::routes::params::js_parse_int(raw);
    parsed.is_finite().then_some(parsed as i64)
}

/// A string field, or `None` when it is absent, null, empty or not a string.
fn string_of(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// `body.field?.trim() || 'any'` — an absent, blank or whitespace-only value means no constraint.
fn trimmed_or_any(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("any")
        .to_string()
}

/// A field re-encoded as JSON text for storage, or `None` when it is absent or null.
///
/// SQLite has no array type and the reference stores these as `JSON.stringify` output, so the
/// round trip is text in and text out.
fn json_text(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .filter(|value| !value.is_null())
        .map(ToString::to_string)
}

/// The current year, from the same clock the row's timestamps come from.
///
/// Derived rather than taken from a date library: the epoch is 1970, and the only thing this feeds
/// is a `year < current` comparison where being off by a leap day cannot change the answer for any
/// title released before January.
fn current_year(now_ms: i64) -> i64 {
    let days = now_ms / 86_400_000;
    1970 + (days * 400) / 146_097
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_parsed_the_way_the_reference_parses_it() {
        assert_eq!(request_id("12"), Some(12));
        // `parseInt` stops at the first non-digit, so this is request 12 there and here.
        assert_eq!(request_id("12abc"), Some(12));
        assert_eq!(request_id("abc"), None);
        assert_eq!(request_id(""), None);
    }

    #[test]
    fn language_and_audio_fall_back_to_any() {
        let body = json!({ "language": "  ", "audioMode": "dub" });
        assert_eq!(trimmed_or_any(&body, "language"), "any");
        assert_eq!(trimmed_or_any(&body, "audioMode"), "dub");
        assert_eq!(trimmed_or_any(&body, "missing"), "any");
    }

    #[test]
    fn arrays_are_stored_as_json_text() {
        let body = json!({ "seasons": [1, 2], "scopeEpisodes": null });
        assert_eq!(json_text(&body, "seasons").as_deref(), Some("[1,2]"));
        assert_eq!(json_text(&body, "scopeEpisodes"), None);
        assert_eq!(json_text(&body, "missing"), None);
    }

    #[test]
    fn the_year_matches_the_clock_the_rows_use() {
        // 2026-09-10T00:00:00Z, and the two boundaries either side of a new year.
        assert_eq!(current_year(1_788_998_400_000), 2026);
        assert_eq!(current_year(1_767_225_599_000), 2025);
        assert_eq!(current_year(1_767_225_600_000), 2026);
        assert_eq!(current_year(0), 1970);
    }
}
