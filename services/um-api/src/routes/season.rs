//! Admin season and arc grabs: `POST /api/grab/season` and `GET /api/grab/season/status`.
//!
//! The one route that **bypasses the request and approval flow entirely** and commands the
//! download client directly, which is why it is admin-only, origin-checked and rate-limited on the
//! tighter grab budget rather than the decision one.
//!
//! ### What it is asked to grab
//!
//! Either a plain season (`seasonNumber`) or a named story arc (`arc: { name, episodes }`) — a run
//! of absolute-numbered episodes such as One Piece's "Impel Down", eps 422–456. The arc payload
//! comes from the client, and it is shape-checked here even though the caller is an admin: an
//! entry that is not a `{ s, e }` pair is dropped rather than trusted into a scope column.
//!
//! ### Three modes, and only one of them grabs on its own
//!
//! * **`override`** — the admin picked a release by hand. Sent straight to the download client.
//! * **`auto`** (the default) — creates the `wanted` item and returns `pending_confirm` with its
//!   id. It **does not search or grab**; the client opens the confirmation modal against that item,
//!   where the pack-aware search runs. Cancelling there leaves the item `wanted` for the grab tick,
//!   which is what a "no pack found" result used to do anyway.
//! * **`episodes`** — the bulk fan-out. Covering packs *are* grabbed here without confirmation,
//!   because there is no single release to confirm; then one `wanted` item is created per episode
//!   no pack covered, and the tick picks those up.
//!
//! The pack preference in `episodes` mode is the point of it: fanning out per-episode torrents for
//! episodes a pack already contains means downloading the same content twice.
//!
//! ### Every grab leaves a request behind
//!
//! Whatever the mode, a `media_requests` row is written at `approved`, so an admin's direct grab
//! shows on the Requests page with the scope it was grabbed at. It merges into an existing row for
//! the same title rather than colliding with it, and a failure to write it **never fails the
//! grab** — the torrent is already moving by then, and losing the bookkeeping is the smaller harm.

use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireAdmin};
use um_auth::middleware::now_ms;
use um_clients::download::AddTorrentPayload;
use um_clients::indexer::infohash::resolve_info_hash;
use um_db::writes::monitored_items::NewItem;
use um_db::writes::requests_api::NewRequest;

use crate::routes::account::json_body;
use crate::routes::requests::ADMIN_GRAB;
use crate::routes::{admin_gate, error, server_error};
use crate::state::AppState;

/// An arc name is stored, so it is bounded before it reaches a column.
const MAX_ARC_LABEL: usize = 120;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/grab/season", post(season))
        .route("/api/grab/season/status", get(season_status))
}

/// One episode of a scope: its season and its episode number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Episode {
    season: i64,
    episode: i64,
}

impl Episode {
    fn pair(&self) -> (i64, i64) {
        (self.season, self.episode)
    }
}

/// What the caller asked to be grabbed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scope {
    Season(i64),
    Arc {
        label: String,
        episodes: Vec<Episode>,
    },
}

impl Scope {
    fn scope_type(&self) -> &'static str {
        match self {
            Scope::Season(_) => "seasons",
            Scope::Arc { .. } => "episodes",
        }
    }

    fn label(&self) -> Option<&str> {
        match self {
            Scope::Season(_) => None,
            Scope::Arc { label, .. } => Some(label),
        }
    }

    fn seasons_json(&self) -> Option<String> {
        match self {
            Scope::Season(number) => Some(json!([number]).to_string()),
            Scope::Arc { .. } => None,
        }
    }

    fn episodes_json(&self) -> Option<String> {
        match self {
            Scope::Season(_) => None,
            Scope::Arc { episodes, .. } => Some(episodes_json(episodes)),
        }
    }
}

fn episodes_json(episodes: &[Episode]) -> String {
    let entries: Vec<Value> = episodes
        .iter()
        .map(|ep| json!({ "s": ep.season, "e": ep.episode }))
        .collect();
    json!(entries).to_string()
}

/// A client-supplied arc, shape-checked.
///
/// Admin-gated is not the same as trusted: an entry missing either number is dropped, and an arc
/// with nothing usable left is no arc at all. The name is truncated because it is stored.
fn parse_arc(raw: Option<&Value>) -> Option<Scope> {
    let raw = raw?;
    let name = raw.get("name").and_then(Value::as_str)?;
    let Some(Value::Array(entries)) = raw.get("episodes") else {
        return None;
    };
    let episodes: Vec<Episode> = entries
        .iter()
        .filter_map(|entry| {
            Some(Episode {
                season: entry.get("s").and_then(Value::as_i64)?,
                episode: entry.get("e").and_then(Value::as_i64)?,
            })
        })
        .collect();
    if episodes.is_empty() {
        return None;
    }
    let label: String = name.chars().take(MAX_ARC_LABEL).collect();
    Some(Scope::Arc { label, episodes })
}

async fn season(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match admin_gate(&state, &headers, session, &ADMIN_GRAB) {
        Ok(session) => session,
        Err(refusal) => return *refusal,
    };

    let Some(mut body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid body");
    };
    if let Err(expired) = state.links.open(&mut body) {
        return expired.response();
    }

    let Some(tmdb_id) = body.get("tmdbId").and_then(Value::as_i64) else {
        return error(StatusCode::BAD_REQUEST, "tmdbId and title are required");
    };
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty());
    let Some(title) = title else {
        return error(StatusCode::BAD_REQUEST, "tmdbId and title are required");
    };
    let year = body.get("year").and_then(Value::as_i64);

    // An arc wins over a season number when both are sent, matching the reference's order.
    let scope = match parse_arc(body.get("arc")) {
        Some(arc) => arc,
        None => match body.get("seasonNumber").and_then(Value::as_i64) {
            Some(number) if number >= 1 => Scope::Season(number),
            _ => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "Either seasonNumber or arc is required",
                )
            }
        },
    };

    let language = trimmed_or_any(&body, "language");
    let audio_mode = trimmed_or_any(&body, "audioMode");
    // The seeded "Any" profile is the fallback, and a profile that has since been deleted falls
    // back to it too rather than leaving the item unable to be scored.
    let profile_id = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .unwrap_or(1);

    let context = GrabContext {
        tmdb_id,
        title: title.to_string(),
        year,
        language,
        audio_mode,
        profile_id,
        user_id: session.user_id.clone(),
    };

    if let Some(override_release) = body.get("override").filter(|value| !value.is_null()) {
        return override_grab(&state, &context, &scope, override_release).await;
    }
    if body.get("mode").and_then(Value::as_str) == Some("episodes") {
        return fan_out(&state, &context, &scope).await;
    }
    auto_grab(&state, &context, &scope).await
}

/// Everything the three modes share about what is being grabbed.
struct GrabContext {
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
    language: String,
    audio_mode: String,
    profile_id: i64,
    user_id: String,
}

/// Create the item for a scope, with the scope columns filled in.
#[allow(clippy::too_many_arguments)]
async fn create_item(
    state: &AppState,
    context: &GrabContext,
    scope_type: &str,
    scope_seasons: Option<&str>,
    scope_episodes: Option<&str>,
    scope_label: Option<&str>,
    now: i64,
) -> Result<i64, um_db::error::DbError> {
    let seasons_value: Option<Value> = scope_seasons.and_then(|raw| serde_json::from_str(raw).ok());
    let episodes_value: Option<Value> =
        scope_episodes.and_then(|raw| serde_json::from_str(raw).ok());
    let scope_key = um_rank::compute_scope_key(
        "tv",
        Some(scope_type),
        seasons_value.as_ref(),
        episodes_value.as_ref(),
    );

    let created = um_db::writes::monitored_items::create(
        &state.pool,
        &NewItem {
            media_type: "tv",
            title: &context.title,
            tmdb_id: Some(context.tmdb_id),
            year: context.year,
            quality_profile_id: context.profile_id,
            scope_type,
            scope_key: &scope_key,
            scope_seasons,
            scope_episodes,
            scope_label,
            monitor_future: false,
            language: &context.language,
            audio_mode: &context.audio_mode,
        },
        now,
    )
    .await?;
    Ok(created.id())
}

/// The admin picked a release outright: hand it over and record it.
async fn override_grab(
    state: &AppState,
    context: &GrabContext,
    scope: &Scope,
    release: &Value,
) -> Response {
    let text = |key: &str| release.get(key).and_then(Value::as_str).unwrap_or_default();
    let magnet = text("magnetUrl");
    let download = text("downloadUrl");
    let url = if magnet.is_empty() { download } else { magnet }.trim();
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
            category: Some("tv".to_string()),
            ..AddTorrentPayload::default()
        })
        .await
    {
        return server_error("adding an override torrent", err);
    }

    let now = now_ms();
    let item_id = match create_item(
        state,
        context,
        scope.scope_type(),
        scope.seasons_json().as_deref(),
        scope.episodes_json().as_deref(),
        scope.label(),
        now,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return server_error("queueing an overridden grab", err),
    };

    let release_title = Some(text("title"))
        .filter(|t| !t.is_empty())
        .unwrap_or("manual override");
    let indexer = Some(text("indexerName"))
        .filter(|t| !t.is_empty())
        .unwrap_or("manual");
    if let Err(err) = um_db::writes::grab_history::record(
        &state.pool,
        item_id,
        indexer,
        release_title,
        &resolve_info_hash(Some(text("infoHash")), url, ""),
        now,
    )
    .await
    {
        return server_error("recording an override grab", err);
    }
    if let Err(err) =
        um_db::writes::monitored_items::set_status(&state.pool, item_id, "grabbed", now).await
    {
        return server_error("marking an item grabbed", err);
    }

    record_request(state, context, scope, now).await;
    Json(json!({
        "result": "grabbed",
        "release": { "title": release_title, "indexer": indexer },
    }))
    .into_response()
}

/// Create the item and hand off to the confirmation modal. Nothing is searched or grabbed.
async fn auto_grab(state: &AppState, context: &GrabContext, scope: &Scope) -> Response {
    let now = now_ms();
    let item_id = match create_item(
        state,
        context,
        scope.scope_type(),
        scope.seasons_json().as_deref(),
        scope.episodes_json().as_deref(),
        scope.label(),
        now,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return server_error("queueing a season grab", err),
    };
    record_request(state, context, scope, now).await;
    Json(json!({ "result": "pending_confirm", "itemId": item_id })).into_response()
}

/// Grab covering packs, then queue one item per episode none of them covered.
async fn fan_out(state: &AppState, context: &GrabContext, scope: &Scope) -> Response {
    let episodes = match scope {
        Scope::Arc { episodes, .. } => episodes.clone(),
        Scope::Season(number) => {
            let Some(tmdb) = state.tmdb.as_ref() else {
                return error(StatusCode::SERVICE_UNAVAILABLE, "TMDB is not configured");
            };
            match tmdb.season_episode_numbers(context.tmdb_id, *number).await {
                Ok(numbers) => numbers
                    .into_iter()
                    .map(|episode| Episode {
                        season: *number,
                        episode,
                    })
                    .collect(),
                Err(err) => return server_error("reading a season from TMDB", err),
            }
        }
    };
    if episodes.is_empty() {
        return error(
            StatusCode::NOT_FOUND,
            "No episodes found for this scope on TMDB",
        );
    }

    let Some(indexer) = state.indexer.as_ref() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "No indexer is configured");
    };
    let Some(client) = state.downloads.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No download client is configured",
        );
    };

    let now = now_ms();
    let shared = match um_grab::shared_inputs(&state.pool).await {
        Ok(shared) => shared,
        Err(err) => return server_error("loading the grab inputs", err),
    };
    let wanted: Vec<(i64, i64)> = episodes.iter().map(Episode::pair).collect();
    let absolute = absolute_seasons(state, context.tmdb_id, &episodes).await;
    let (chosen, _) = match um_grab::find_covering_packs(
        &state.pool,
        indexer,
        &context.title,
        &wanted,
        &absolute,
        context.profile_id,
        &context.language,
        &context.audio_mode,
        &shared.tiers,
    )
    .await
    {
        Ok(found) => found,
        Err(err) => return server_error("searching for covering packs", err),
    };

    // Each chosen pack becomes its own grabbed item, scoped to what it covers, so the importer can
    // find every pack by its own hash.
    let mut packs_grabbed = 0_u32;
    // What the packs that were really taken cover. An episode of one that failed is searched for on
    // its own like any other.
    let mut covered: HashSet<(i64, i64)> = HashSet::new();
    for pack in &chosen {
        let url = if pack.release.magnet_url.is_empty() {
            pack.release.download_url.clone()
        } else {
            pack.release.magnet_url.clone()
        };
        let info_hash = resolve_info_hash(Some(&pack.release.info_hash), &url, "");
        let covered_eps: Vec<Episode> = episodes
            .iter()
            .copied()
            .filter(|ep| pack.covers.contains(&ep.pair()))
            .collect();

        // One pack failing must not abandon the rest, so every step here is per-pack.
        let placed = client
            .add_torrent(&AddTorrentPayload {
                urls: Some(url),
                category: Some("tv".to_string()),
                ..AddTorrentPayload::default()
            })
            .await;
        if let Err(err) = placed {
            tracing::warn!(pack = %pack.release.title, error = %err, "covering pack failed");
            continue;
        }
        let item_id = match create_item(
            state,
            context,
            "episodes",
            None,
            Some(&episodes_json(&covered_eps)),
            scope.label(),
            now,
        )
        .await
        {
            Ok(id) => id,
            Err(err) => {
                tracing::warn!(pack = %pack.release.title, error = %err, "could not queue a pack");
                continue;
            }
        };
        let _ = um_db::writes::grab_history::record(
            &state.pool,
            item_id,
            &pack.release.indexer_name,
            &pack.release.title,
            &info_hash,
            now,
        )
        .await;
        let _ =
            um_db::writes::monitored_items::set_status(&state.pool, item_id, "grabbed", now).await;
        packs_grabbed += 1;
        covered.extend(covered_eps.iter().map(Episode::pair));
    }

    // One wanted item per episode no pack covered; the tick grabs those singles.
    let gaps: Vec<Episode> = episodes
        .iter()
        .copied()
        .filter(|ep| !covered.contains(&ep.pair()))
        .collect();
    let mut queued = 0_u32;
    let mut failed = 0_u32;
    for gap in &gaps {
        match create_item(
            state,
            context,
            "episodes",
            None,
            Some(&episodes_json(std::slice::from_ref(gap))),
            scope.label(),
            now,
        )
        .await
        {
            Ok(_) => queued += 1,
            Err(err) => {
                // Counted rather than swallowed: a season half-queued is worth knowing about.
                tracing::warn!(season = gap.season, episode = gap.episode, error = %err, "could not queue an episode");
                failed += 1;
            }
        }
    }

    record_request(state, context, scope, now).await;
    Json(json!({
        "result": "episodes_queued",
        // `scheduled` says plainly that the gap singles were queued for a search rather than
        // downloaded; the pack counts are what is actually moving now.
        "status": "scheduled",
        "packsGrabbed": packs_grabbed,
        "coveredByPacks": covered.len(),
        "queued": queued,
        "failed": failed,
        "total": episodes.len(),
    }))
    .into_response()
}

/// The seasons among these whose numbering runs on from the season before (season two starting at
/// 62), so a pack is told by its numbers alone. One TMDB cannot answer for counts as starting at
/// one, which costs a search per episode rather than the wrong season.
async fn absolute_seasons(state: &AppState, tmdb_id: i64, episodes: &[Episode]) -> Vec<i64> {
    let mut seasons: Vec<i64> = episodes
        .iter()
        .filter(|ep| ep.season > 1 && ep.episode <= 99)
        .map(|ep| ep.season)
        .collect();
    seasons.sort_unstable();
    seasons.dedup();
    let Some(tmdb) = state.tmdb.as_ref() else {
        return Vec::new();
    };
    let mut absolute = Vec::new();
    for season in seasons {
        match tmdb.season_episode_numbers(tmdb_id, season).await {
            Ok(numbers) if numbers.iter().min().is_some_and(|first| *first > 1) => {
                absolute.push(season)
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(season, error = %err, "could not read how a season is numbered")
            }
        }
    }
    absolute
}

/// Leave a request row behind so the grab shows on the Requests page.
///
/// Never fails the grab. By the time this runs the torrent is already moving, and losing the
/// bookkeeping is a smaller harm than reporting a failure for something that succeeded.
async fn record_request(state: &AppState, context: &GrabContext, scope: &Scope, now: i64) {
    let existing = um_db::queries::requests_api::request_by_tmdb(
        &state.pool,
        &context.user_id,
        context.tmdb_id,
        "tv",
    )
    .await;

    let result = match existing {
        Ok(Some((id, _))) => {
            // Merge into the row that is already there rather than colliding with it.
            um_db::writes::requests_api::set_scope(
                &state.pool,
                id,
                scope.scope_type(),
                scope.seasons_json().as_deref(),
                scope.episodes_json().as_deref(),
                scope.label(),
                now,
            )
            .await
            .map(|_| ())
        }
        Ok(None) => {
            let new = NewRequest {
                user_id: &context.user_id,
                tmdb_id: context.tmdb_id,
                media_type: "tv",
                title: &context.title,
                year: context.year,
                poster_path: None,
                overview: None,
                seasons: None,
                request_type: "longterm",
                scope_type: scope.scope_type().to_string(),
                scope_seasons: scope.seasons_json(),
                scope_episodes: scope.episodes_json(),
                scope_label: scope.label(),
                monitor_future: false,
                now,
            };
            match um_db::writes::requests_api::create_request(&state.pool, &new).await {
                Ok(id) => {
                    um_db::writes::media_requests::set_status(&state.pool, id, "approved", now)
                        .await
                        .map(|_| ())
                }
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    };

    if let Err(err) = result {
        tracing::warn!(error = %err, tmdb_id = context.tmdb_id, "could not record an admin grab as a request");
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct StatusQuery {
    #[serde(rename = "tmdbId")]
    tmdb_id: Option<String>,
    season: Option<String>,
}

/// How far an episode-by-episode season grab has got.
async fn season_status(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Query(query): Query<StatusQuery>,
) -> Response {
    let tmdb_id = query.tmdb_id.as_deref().and_then(parsed);
    let season = query.season.as_deref().and_then(parsed);
    let (Some(tmdb_id), Some(season)) = (tmdb_id, season) else {
        return error(StatusCode::BAD_REQUEST, "tmdbId and season are required");
    };

    let items = match um_db::queries::monitored_items::by_tmdb(&state.pool, tmdb_id, "tv").await {
        Ok(items) => items,
        Err(err) => return server_error("reading a season's items", err),
    };

    // Only the per-episode rows of this season count. A malformed scope column is skipped rather
    // than failing the count — it cannot be one of this season's episodes if it cannot be read.
    let mine: Vec<_> = items
        .iter()
        .filter(|item| item.scope_type.as_deref() == Some("episodes"))
        .filter(|item| {
            item.scope_episodes
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|value| value.as_array().cloned())
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry.get("s").and_then(Value::as_i64) == Some(season))
                })
        })
        .collect();

    let grabbed = mine
        .iter()
        .filter(|item| item.status == "grabbed" || item.status == "imported")
        .count();

    Json(json!({ "total": mine.len(), "grabbed": grabbed })).into_response()
}

fn parsed(raw: &str) -> Option<i64> {
    let value = crate::routes::params::js_parse_int(raw);
    value.is_finite().then_some(value as i64)
}

/// `body.field || 'any'` — an absent or blank value means no constraint.
fn trimmed_or_any(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("any")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arc_needs_a_name_and_usable_episodes() {
        let good = json!({ "name": "Impel Down", "episodes": [{ "s": 13, "e": 422 }] });
        assert_eq!(
            parse_arc(Some(&good)),
            Some(Scope::Arc {
                label: "Impel Down".to_string(),
                episodes: vec![Episode {
                    season: 13,
                    episode: 422
                }],
            })
        );

        // Admin-gated is not trusted: a malformed entry is dropped, and an arc with nothing left
        // is no arc.
        assert_eq!(
            parse_arc(Some(&json!({ "name": "X", "episodes": [] }))),
            None
        );
        assert_eq!(
            parse_arc(Some(&json!({ "name": "X", "episodes": [{ "s": 1 }] }))),
            None
        );
        assert_eq!(
            parse_arc(Some(&json!({ "episodes": [{ "s": 1, "e": 2 }] }))),
            None
        );
        assert_eq!(parse_arc(None), None);
    }

    #[test]
    fn a_partly_malformed_arc_keeps_what_parses() {
        let mixed = json!({
            "name": "Arc",
            "episodes": [{ "s": 1, "e": 2 }, { "s": 1 }, "nonsense", { "s": 1, "e": 3 }],
        });
        let Some(Scope::Arc { episodes, .. }) = parse_arc(Some(&mixed)) else {
            panic!("expected an arc");
        };
        assert_eq!(episodes.len(), 2);
    }

    #[test]
    fn an_arc_label_is_bounded_because_it_is_stored() {
        let long = "x".repeat(500);
        let Some(Scope::Arc { label, .. }) = parse_arc(Some(&json!({
            "name": long,
            "episodes": [{ "s": 1, "e": 1 }],
        }))) else {
            panic!("expected an arc");
        };
        assert_eq!(label.chars().count(), MAX_ARC_LABEL);
    }

    #[test]
    fn a_scope_carries_only_the_columns_it_owns() {
        let season = Scope::Season(2);
        assert_eq!(season.scope_type(), "seasons");
        assert_eq!(season.seasons_json().as_deref(), Some("[2]"));
        assert_eq!(season.episodes_json(), None);
        assert_eq!(season.label(), None);

        let arc = Scope::Arc {
            label: "Impel Down".to_string(),
            episodes: vec![Episode {
                season: 13,
                episode: 422,
            }],
        };
        assert_eq!(arc.scope_type(), "episodes");
        assert_eq!(arc.seasons_json(), None);
        assert_eq!(
            arc.episodes_json().as_deref(),
            Some(r#"[{"e":422,"s":13}]"#)
        );
        assert_eq!(arc.label(), Some("Impel Down"));
    }
}
