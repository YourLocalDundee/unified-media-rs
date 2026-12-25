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

use std::collections::HashSet;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use um_auth::extract::{MaybeSession, RequireAdmin, RequireUser};
use um_auth::middleware::now_ms;
use um_auth::session::SessionData;
use um_clients::download::AddTorrentPayload;
use um_clients::indexer::infohash::resolve_info_hash;
use um_clients::tmdb::MediaKind;
use um_db::queries::requests_api::RequestRecord;
use um_db::writes::monitored_items::NewItem;
use um_db::writes::requests_api::NewRequest;

use crate::routes::account::{json_body, mutating_session, Refusal};
use crate::routes::{admin_gate, error, server_error, AdminLimit};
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
        .route("/api/requests/{id}/approve", post(approve))
        .route("/api/requests/{id}/decline", post(decline))
        .route("/api/requests/{id}/grab", post(regrab))
        .route("/api/requests/{id}/grab-results", get(grab_results))
        .route("/api/requests/{id}/progress", get(progress))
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
        Ok(rows) => Json(state.links.sealed(rows)).into_response(),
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
        Ok(Ok(request)) => Json(state.links.sealed(request)).into_response(),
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
        Ok(hashes) if !hashes.is_empty() => {
            remove_torrents(&state, request.tmdb_id, &request.media_type, &hashes).await
        }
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

/// Remove the torrents behind a deleted request, and the data of the ones that never made it
/// into the library.
///
/// A torrent whose files are in the library (the client moved them there when it finished) is
/// removed from the client and its files are kept: deleting a request is not deleting the title,
/// which "delete from server" does. Any other torrent — still downloading, finished but never
/// imported, failed — is removed with its data, so nothing is left in the downloads folder. The
/// reference kept the files in both cases.
///
/// A torrent another title also holds, such as a pack of several films, is not touched at all.
///
/// **Files go only when it is certain they are not the library's.** With no `MEDIA_ROOTS`, a client
/// that cannot list its torrents, or one that does not say where a torrent's files are, they stay.
///
/// **Never fails the request.** The rows are about to go either way, and a torrent left in the
/// client is a smaller problem than a request the user cannot delete.
async fn remove_torrents(state: &AppState, tmdb_id: i64, media_type: &str, hashes: &[String]) {
    let Some(client) = state.downloads.as_ref() else {
        tracing::warn!(
            count = hashes.len(),
            "no download client configured; torrents behind this request were left in place"
        );
        return;
    };
    let mut ours = Vec::new();
    for hash in hashes {
        match um_db::queries::grab_history::other_titles_holding(
            &state.pool,
            tmdb_id,
            media_type,
            hash,
        )
        .await
        {
            Ok(others) if others.is_empty() => ours.push(hash.clone()),
            Ok(_) => tracing::info!(%hash, "another title holds this torrent too; left in place"),
            Err(err) => {
                tracing::warn!(error = %err, %hash, "could not tell whose torrent this is; left in place")
            }
        }
    }
    let disposable = match disposable_torrents(state, client.as_ref()).await {
        Ok(disposable) => disposable,
        Err(reason) => {
            tracing::warn!(%reason, "keeping the files of every torrent behind this request");
            HashSet::new()
        }
    };
    let (remove, keep): (Vec<String>, Vec<String>) = ours
        .into_iter()
        .partition(|hash| disposable.contains(&hash.to_lowercase()));
    for (batch, delete_files) in [(keep, false), (remove, true)] {
        if batch.is_empty() {
            continue;
        }
        if let Err(err) = client.delete_torrents(&batch, delete_files).await {
            tracing::warn!(error = %err, count = batch.len(), delete_files, "torrent cleanup failed");
        }
    }
}

/// The client's torrents, by lowercase hash, whose files are certainly outside the library.
async fn disposable_torrents(
    state: &AppState,
    client: &dyn um_clients::download::TorrentDetail,
) -> Result<HashSet<String>, String> {
    let roots = &state.media_roots;
    if roots.is_empty() {
        return Err("MEDIA_ROOTS is not set".to_owned());
    }
    let library: Vec<PathBuf> = um_db::queries::media::file_paths(&state.pool)
        .await
        .map_err(|err| format!("reading the library: {err}"))?
        .into_iter()
        .map(|(_, path)| PathBuf::from(path))
        .collect();
    let torrents = client
        .torrents(&um_clients::download::TorrentFilter::default())
        .await
        .map_err(|err| format!("listing torrents: {err}"))?;
    Ok(torrents
        .into_iter()
        .filter(|torrent| {
            !torrent.save_path.is_empty()
                && !roots.contains(FsPath::new(&torrent.save_path))
                && !roots.contains(FsPath::new(&torrent.content_path))
                && !um_storage::torrent_holds_any(torrent, &library)
        })
        .map(|torrent| torrent.hash.to_lowercase())
        .collect())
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

    let Some(mut body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    if let Err(expired) = state.links.open(&mut body) {
        return expired.response();
    }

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
        if let Some(approved) = approve_if_trusted(&state, &session.user_id, id).await {
            return approved;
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

    if let Some(approved) = approve_if_trusted(&state, &session.user_id, id).await {
        return approved;
    }
    created(&state, id, None).await
}

/// A trusted user's new request is approved on the spot, exactly as the admin's approve button
/// would (`approve_pending`), and answered 201 like any other new request. `None` means the user
/// is not trusted and the request waits for an admin as before.
async fn approve_if_trusted(state: &Arc<AppState>, user_id: &str, id: i64) -> Option<Response> {
    match um_db::queries::users::is_trusted(&state.pool, user_id).await {
        Ok(true) => {}
        Ok(false) => return None,
        Err(err) => return Some(server_error("checking whether an account is trusted", err)),
    }
    let request = match um_db::queries::requests_api::request_by_id(&state.pool, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return Some(not_found()),
        Err(err) => return Some(server_error("reading a new request", err)),
    };
    let mut response = approve_pending(state, id, request, &json!({})).await;
    if response.status() == StatusCode::OK {
        *response.status_mut() = StatusCode::CREATED;
    }
    Some(response)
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
        return (StatusCode::CREATED, Json(state.links.sealed(row))).into_response();
    };

    let mut body = match serde_json::to_value(&row) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    body.insert("itemId".to_string(), json!(item_id));
    (
        StatusCode::CREATED,
        Json(state.links.sealed(Value::Object(body))),
    )
        .into_response()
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
/// Once approved, the title's alternative names are fetched in the background; see
/// [`prefetch_alternative_titles`].
async fn try_auto_approve(
    state: &Arc<AppState>,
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
            scope_label: None,
            monitor_future: request.monitor_future.unwrap_or(0) != 0,
            language: &request.language,
            audio_mode: &request.audio_mode,
        },
        now,
    )
    .await?;

    um_db::writes::requests_api::approve_auto(&state.pool, id, now).await?;
    prefetch_alternative_titles(
        Arc::clone(state),
        item.id(),
        request.tmdb_id,
        &request.media_type,
    );
    Ok(Some(item.id()))
}

/// Fetch a title's alternative names from TMDB and store them on its item, without waiting.
///
/// The grab search falls back to these when the primary title finds nothing, so they are fetched
/// at approval to be ready whether the user confirms a release now or the grab tick gets to it
/// later. Nothing here can fail the request: with no TMDB client, a failed fetch or a failed write,
/// the column stays empty and the search has no fallback.
///
/// An item that already has titles is left alone, and an empty answer is not stored, so the next
/// approval that reuses the item tries again. As in the reference, only automatic approval does
/// this; the admin's approve route does not.
fn prefetch_alternative_titles(state: Arc<AppState>, item_id: i64, tmdb_id: i64, media_type: &str) {
    let kind = if media_type == "movie" {
        MediaKind::Movie
    } else {
        MediaKind::Tv
    };
    tokio::spawn(async move {
        if let Err(err) = store_alternative_titles(&state, item_id, tmdb_id, kind).await {
            tracing::warn!(item_id, error = %err, "alternative title prefetch failed");
        }
    });
}

async fn store_alternative_titles(
    state: &AppState,
    item_id: i64,
    tmdb_id: i64,
    kind: MediaKind,
) -> anyhow::Result<()> {
    let Some(tmdb) = state.tmdb.as_ref() else {
        return Ok(());
    };
    let Some(item) = um_db::queries::monitored_items::by_id(&state.pool, item_id).await? else {
        return Ok(());
    };
    let already_stored = item
        .alternative_titles
        .is_some_and(|titles| !titles.is_empty());
    if already_stored || tmdb_id == 0 {
        return Ok(());
    }

    let titles = tmdb.alternative_titles(tmdb_id, kind).await;
    if titles.is_empty() {
        return Ok(());
    }
    let titles = serde_json::to_string(&titles)?;
    um_db::writes::monitored_items::set_alternative_titles(&state.pool, item_id, &titles, now_ms())
        .await?;
    Ok(())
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

// ── The admin queue ────────────────────────────────────────────────────────────────────────────

/// `60` approvals every five minutes, per admin — a database write each.
///
/// Approving and declining hold **separate** buckets of 60, as they do in the reference, rather
/// than one shared bucket: an admin working through a backlog of declines must not arrive at the
/// one request they meant to approve with the allowance already spent.
const ADMIN_APPROVE: AdminLimit = AdminLimit {
    bucket: "admin-approve",
    limit: 60,
    window_ms: ADMIN_WINDOW_MS,
    message: "Too many requests",
};
/// `60` declines every five minutes, per admin, in its own bucket.
const ADMIN_DECLINE: AdminLimit = AdminLimit {
    bucket: "admin-decline",
    limit: 60,
    window_ms: ADMIN_WINDOW_MS,
    message: "Too many requests",
};
/// `30` grab triggers every five minutes, per admin. Tighter, because each one costs an external
/// fan-out across every indexer rather than a row.
pub(crate) const ADMIN_GRAB: AdminLimit = AdminLimit {
    bucket: "admin-grab",
    limit: 30,
    window_ms: ADMIN_WINDOW_MS,
    message: "Too many requests",
};
const ADMIN_WINDOW_MS: i64 = 5 * 60 * 1000;

/// Approve a pending request: queue the item, and grab a pre-picked release if there is one.
///
/// **Only a pending request can be approved.** Re-approving one that is already approved,
/// available, declined or expired would re-create the monitored item, reset the status — freeing
/// an `available` quick request from the auto-delete sweep and leaking the user's slot — and fire a
/// second grab. Re-grabbing something already approved is what `POST /api/requests/{id}/grab` is
/// for.
///
/// ### Exactly one dispatch
///
/// A pre-picked release is grabbed only if this handler can claim the item itself — `wanted` to
/// `grabbing`, in one statement, **before the response is sent**. That ordering is the whole point.
/// The claim used to live inside the fire-and-forget grab, which left a real window: the row was
/// inserted `wanted`, the response returned, and the five-minute grab tick could pick it up and
/// auto-pick its own release while the preferred grab was still starting. Claiming here means the
/// row is never visible to the tick as `wanted` after approval.
///
/// A claim that fails means another path already owns this grab, so this one stands down rather
/// than adding a second torrent — and says so with `pickGrabbed: false` rather than leaving a
/// silently un-grabbed pick to be discovered later.
async fn approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let session = match admin_gate(&state, &headers, session, &ADMIN_APPROVE) {
        Ok(session) => session,
        Err(refusal) => return *refusal,
    };
    let _ = &session;

    let Some(id) = request_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    // An unreadable body is an empty one here, not a 400: the reference's `.catch(() => ({}))`,
    // and every field it might carry is optional.
    let mut body = json_body(&body).unwrap_or_else(|| json!({}));
    if let Err(expired) = state.links.open(&mut body) {
        return expired.response();
    }

    let request = match um_db::queries::requests_api::request_by_id(&state.pool, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return not_found(),
        Err(err) => return server_error("reading a request", err),
    };

    if request.status != "pending" {
        return error(
            StatusCode::CONFLICT,
            &format!(
                "Request is already {}; only pending requests can be approved.",
                request.status
            ),
        );
    }

    approve_pending(&state, id, request, &body).await
}

/// The approval itself, shared by the admin's approve route and by a trusted user's request
/// (approved as it is made). `request` must be pending; the callers check.
async fn approve_pending(
    state: &Arc<AppState>,
    id: i64,
    request: um_db::queries::requests_api::RequestRecord,
    body: &Value,
) -> Response {
    let now = now_ms();
    let scope_key = scope_key_for(&request);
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
            scope_label: None,
            monitor_future: request.monitor_future.unwrap_or(0) != 0,
            language: &request.language,
            audio_mode: &request.audio_mode,
        },
        now,
    )
    .await;
    let item_id = match item {
        Ok(created) => created.id(),
        Err(err) => return server_error("queueing an approved request", err),
    };

    if let Err(err) =
        um_db::writes::media_requests::set_status(&state.pool, id, "approved", now).await
    {
        return server_error("approving a request", err);
    }
    // A quick request approved by hand needs the flag as well as the status, or its slot leaks.
    if request.request_type.as_deref() == Some("quick") {
        if let Err(err) = um_db::writes::media_requests::mark_auto_approved(&state.pool, id).await {
            return server_error("flagging an auto-approved request", err);
        }
    }

    // The admin's own override wins over whatever the user picked; `ignorePreferred` drops both.
    let preferred = request
        .preferred_release
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let ignore_preferred = body.get("ignorePreferred").and_then(Value::as_bool) == Some(true);
    let pick = body
        .get("overrideRelease")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| {
            if ignore_preferred {
                None
            } else {
                preferred.clone()
            }
        });

    let mut extra = serde_json::Map::new();
    extra.insert(
        "preferredRelease".to_string(),
        preferred.clone().unwrap_or(Value::Null),
    );

    match pick {
        Some(pick) => {
            // The claim decides whether this response owns the grab. Nothing is dispatched if it
            // does not.
            let claimed =
                match um_db::writes::monitored_items::claim_for_grab(&state.pool, item_id, now)
                    .await
                {
                    Ok(claimed) => claimed,
                    Err(err) => return server_error("claiming an item for a preferred grab", err),
                };
            if claimed {
                dispatch_preferred_grab(state.clone(), item_id, request.media_type.clone(), pick);
            } else {
                tracing::info!(
                    request_id = id,
                    item_id,
                    "preferred grab skipped; the item is not claimable"
                );
            }
            extra.insert("pickGrabbed".to_string(), json!(claimed));
        }
        // No confirmed pick, so nothing is searched or grabbed here — the client opens the
        // confirmation modal against this item instead.
        None => {
            extra.insert("itemId".to_string(), json!(item_id));
        }
    }

    reread_with(state, id, extra).await
}

/// Grab a pre-picked release in the background, releasing the claim if it fails.
///
/// Fire-and-forget, as the reference is: the admin's answer does not wait on the download client,
/// and a failure is not their problem to see. Releasing the claim back to `wanted` is what lets the
/// five-minute tick retry — scoped to this item by id, because the earlier `tmdb_id + type` form
/// could release a different scope's row.
fn dispatch_preferred_grab(state: Arc<AppState>, item_id: i64, media_type: String, pick: Value) {
    tokio::spawn(async move {
        let now = now_ms();
        let result = place_preferred(&state, item_id, &media_type, &pick, now).await;
        if let Err(err) = result {
            tracing::warn!(item_id, error = %err, "preferred grab failed; the tick will retry");
            if let Err(err) =
                um_db::writes::monitored_items::release_grab_claim(&state.pool, item_id, now).await
            {
                tracing::warn!(item_id, error = %err, "could not release a grab claim");
            }
        }
    });
}

async fn place_preferred(
    state: &AppState,
    item_id: i64,
    media_type: &str,
    pick: &Value,
    now: i64,
) -> anyhow::Result<()> {
    let field = |key: &str| {
        pick.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let magnet_url = field("magnetUrl");
    let download_url = field("downloadUrl");
    let url = if magnet_url.is_empty() {
        download_url.clone()
    } else {
        magnet_url.clone()
    };
    if url.is_empty() {
        anyhow::bail!("the picked release carries no usable URL");
    }

    let client = state
        .downloads
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("no download client is configured"))?;
    client
        .add_torrent(&AddTorrentPayload {
            urls: Some(url.clone()),
            category: Some(media_type.to_string()),
            ..AddTorrentPayload::default()
        })
        .await?;

    let info_hash = resolve_info_hash(Some(&field("infoHash")), &url, "");
    let release_title = field("releaseTitle");
    let indexer_name = field("indexerName");
    um_db::writes::grab_history::record(
        &state.pool,
        item_id,
        &indexer_name,
        &release_title,
        &info_hash,
        now,
    )
    .await?;
    um_db::writes::monitored_items::set_status(&state.pool, item_id, "grabbed", now).await?;

    // Recorded as a one-candidate search, so the admin history shows what was taken even though
    // nothing was searched for.
    let candidates = json!([{ "result": pick, "score": 0, "selected": true }]).to_string();
    um_db::writes::grab_results::record(
        &state.pool,
        item_id,
        now,
        &candidates,
        Some(info_hash.as_str()).filter(|hash| !hash.is_empty()),
        1,
        None,
    )
    .await?;
    Ok(())
}

/// Decline a request.
async fn decline(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    if let Err(refusal) = admin_gate(&state, &headers, session, &ADMIN_DECLINE) {
        return *refusal;
    }

    let Some(id) = request_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };

    match um_db::queries::requests_api::request_by_id(&state.pool, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(err) => return server_error("reading a request", err),
    }

    // Any status may be declined — the reference has no guard here, and an admin declining
    // something already available is them deciding, not a mistake to catch.
    if let Err(err) =
        um_db::writes::media_requests::set_status(&state.pool, id, "declined", now_ms()).await
    {
        return server_error("declining a request", err);
    }

    reread_with(&state, id, serde_json::Map::new()).await
}

/// What the last search found for this request's item.
async fn grab_results(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Path(id): Path<String>,
) -> Response {
    let Some(id) = request_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };

    let request = match um_db::queries::requests_api::request_by_id(&state.pool, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a request", err),
    };

    // Resolved exactly as the re-search route resolves it, so an admin looking at candidates and
    // an admin re-searching are looking at the same item.
    let item = match um_db::queries::monitored_items::by_tmdb(
        &state.pool,
        request.tmdb_id,
        &request.media_type,
    )
    .await
    {
        Ok(items) => um_grab::pick_for_request(items),
        Err(err) => return server_error("resolving a monitored item", err),
    };

    let Some(item) = item else {
        return Json(json!({ "results": null, "message": "No grab attempted yet" }))
            .into_response();
    };

    match um_db::queries::grab_results::latest(&state.pool, item.id).await {
        Ok(results) => Json(state.links.sealed(json!({ "results": results }))).into_response(),
        Err(err) => server_error("reading the last search", err),
    }
}

/// How the download for this request is going.
///
/// Owner-or-admin, and a request belonging to somebody else is the same 404 a missing one gets —
/// the rule the whole group follows.
async fn progress(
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

    let request = match visible_request(&state, &session, id).await {
        Ok(Ok(request)) => request,
        Ok(Err(_)) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a request", err),
    };

    let grab = match um_db::queries::grab_history::latest_for_title(
        &state.pool,
        request.tmdb_id,
        &request.media_type,
    )
    .await
    {
        Ok(grab) => grab,
        Err(err) => return server_error("reading the grab history", err),
    };

    let Some(grab) = grab.filter(|grab| !grab.info_hash.is_empty()) else {
        return Json(json!({
            "grabbed": false, "hash": null, "progress": null, "state": null,
            "dlspeed": null, "eta": null, "indexer": null, "releaseTitle": null,
        }))
        .into_response();
    };

    // Grabbed, but nothing known about it yet. The two cases below both land here: the client is
    // unreachable, and the client no longer holds the hash. They differ only in `state`, and the
    // difference matters to the UI — "searching" versus "already imported".
    let grabbed = |state_value: Value| {
        Json(json!({
            "grabbed": true,
            "hash": grab.info_hash,
            "progress": null,
            "state": state_value,
            "dlspeed": null,
            "eta": null,
            "indexer": grab.indexer,
            "releaseTitle": grab.release_title,
        }))
        .into_response()
    };

    let Some(client) = state.downloads.as_ref() else {
        return grabbed(Value::Null);
    };
    let torrents = match client.detailed_torrents().await {
        Ok(torrents) => torrents,
        // Unreachable: grabbed with nothing known, so the UI shows "grabbed / searching" rather
        // than pretending the download does not exist.
        Err(err) => {
            tracing::warn!(error = %err, "could not read torrents for a progress report");
            return grabbed(Value::Null);
        }
    };

    let found = torrents
        .into_iter()
        .find(|torrent| torrent.hash.eq_ignore_ascii_case(&grab.info_hash));
    let Some(torrent) = found else {
        // The client has forgotten it, which for a finished download means it was imported and
        // removed. A synthetic state, because the client has none to report.
        return grabbed(json!("imported"));
    };

    Json(json!({
        "grabbed": true,
        "hash": torrent.hash,
        "progress": torrent.progress,
        "state": torrent.state,
        "dlspeed": torrent.dlspeed,
        // The client's unknown-ETA sentinel means "no idea", which is a null rather than a number
        // a hundred days out.
        "eta": if torrent.eta == UNKNOWN_ETA { Value::Null } else { json!(torrent.eta) },
        "indexer": grab.indexer,
        "releaseTitle": grab.release_title,
    }))
    .into_response()
}

/// qBittorrent's "I do not know" ETA, in seconds — a hundred days.
const UNKNOWN_ETA: i64 = 8_640_000;

/// Re-search, or place a release an admin named outright.
///
/// Admin-gated whatever the request's status, deliberately: a request that reads `available`
/// because an arc never actually grabbed still needs a way to be retried, and an `approved`-only
/// guard left that action dead.
async fn regrab(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(refusal) = admin_gate(&state, &headers, session, &ADMIN_GRAB) {
        return *refusal;
    }

    let Some(id) = request_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let mut body = json_body(&body).unwrap_or_else(|| json!({}));
    if let Err(expired) = state.links.open(&mut body) {
        return expired.response();
    }

    let request = match um_db::queries::requests_api::request_by_id(&state.pool, id).await {
        Ok(Some(request)) => request,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a request", err),
    };

    let item = match um_db::queries::monitored_items::by_tmdb(
        &state.pool,
        request.tmdb_id,
        &request.media_type,
    )
    .await
    {
        Ok(items) => um_grab::pick_for_request(items),
        Err(err) => return server_error("resolving a monitored item", err),
    };
    let Some(item) = item else {
        return error(
            StatusCode::NOT_FOUND,
            "No monitored item found for this request",
        );
    };

    match body.get("magnetUrl").and_then(Value::as_str) {
        Some(raw) => place_override(&state, &item, &body, raw).await,
        None => re_search(&state, &item).await,
    }
}

/// Hand the download client a URL an admin supplied.
///
/// **The URL is validated even though this route is admin-gated.** An unchecked `urls` value lets
/// any scheme reach the download client, and the client will act on schemes that are not torrents
/// at all. Only a magnet link or an http(s) URL is accepted.
async fn place_override(
    state: &AppState,
    item: &um_models::MonitoredItem,
    body: &Value,
    raw_url: &str,
) -> Response {
    let url = raw_url.trim();
    let lowered = url.to_ascii_lowercase();
    if !(lowered.starts_with("magnet:?")
        || lowered.starts_with("http://")
        || lowered.starts_with("https://"))
    {
        return error(
            StatusCode::BAD_REQUEST,
            "Override URL must be a magnet link or http(s) URL",
        );
    }

    let Some(client) = state.downloads.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No download client is configured",
        );
    };
    if let Err(err) = client
        .add_torrent(&AddTorrentPayload {
            urls: Some(url.to_string()),
            category: Some(item.r#type.clone()),
            ..AddTorrentPayload::default()
        })
        .await
    {
        return server_error("adding an override torrent", err);
    }

    let now = now_ms();
    let text = |key: &str, fallback: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(fallback)
            .to_string()
    };
    if let Err(err) = um_db::writes::grab_history::record(
        &state.pool,
        item.id,
        &text("indexerName", "manual"),
        &text("title", "manual override"),
        &resolve_info_hash(Some(&text("infoHash", "")), url, ""),
        now,
    )
    .await
    {
        return server_error("recording an override grab", err);
    }
    if let Err(err) =
        um_db::writes::monitored_items::set_status(&state.pool, item.id, "grabbed", now).await
    {
        return server_error("marking an item grabbed", err);
    }

    Json(json!({ "status": "grabbed" })).into_response()
}

/// Search again and take the winner, bypassing the `wanted` claim.
///
/// The claim is skipped on purpose: this is an explicit admin re-search of an item that is already
/// `approved` or `grabbed` rather than `wanted`, so the claim the tick relies on would refuse it.
async fn re_search(state: &AppState, item: &um_models::MonitoredItem) -> Response {
    let Some(indexer) = state.indexer.as_ref() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "No indexer is configured");
    };

    let Some(downloads) = state.downloads.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No download client is configured",
        );
    };
    let client = downloads.as_ref() as &dyn um_clients::download::DownloadClient;
    let status = um_automation::grab::grab_now(&state.pool, indexer, client, item, now_ms()).await;
    Json(json!({ "status": status })).into_response()
}

/// The request as it now stands, with whatever the handler wants to say alongside it.
async fn reread_with(state: &AppState, id: i64, extra: serde_json::Map<String, Value>) -> Response {
    let row = match um_db::queries::requests_api::request_by_id(&state.pool, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(err) => return server_error("re-reading a request", err),
    };
    let Ok(Value::Object(mut body)) = serde_json::to_value(&row) else {
        return server_error("rendering a request", "not an object");
    };
    body.extend(extra);
    Json(state.links.sealed(Value::Object(body))).into_response()
}

/// The scope key an approved request's item is keyed by.
fn scope_key_for(request: &um_db::queries::requests_api::RequestRecord) -> String {
    let seasons: Option<Value> = request
        .scope_seasons
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    let episodes: Option<Value> = request
        .scope_episodes
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    um_rank::compute_scope_key(
        &request.media_type,
        request.scope_type.as_deref(),
        seasons.as_ref(),
        episodes.as_ref(),
    )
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
