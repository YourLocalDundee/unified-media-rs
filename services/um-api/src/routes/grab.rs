//! Grab confirmation: `GET /api/grab/candidates` and `POST /api/grab/confirm`.
//!
//! The flow a user walks when a request has been approved: see what the indexers have, then say
//! which release to take. Both run **the same pipeline the five-minute grab job runs**, out of
//! `um-grab` — that is the whole reason it is a crate. A second implementation here would show one
//! ranking in the modal and grab by another.
//!
//! ### Two ways to name the item, because the client has two things to hand
//!
//! `itemId` when the caller already has one — the create-then-confirm flows hand it back from
//! `POST /api/requests`. Otherwise `tmdbId` and `type`, which resolve through
//! [`um_grab::pick_for_request`]: a series can have several monitored items and the oldest is
//! usually a stale whole-series container, so the liveliest and most specific one wins.
//!
//! ### Why confirm is the most dangerous route in this service
//!
//! It is the only place a **non-admin** can drive external indexer searches and a write to the
//! download client. Four things stand between a caller and that:
//!
//! 1. **Origin, then session** — the usual order, so a cross-origin probe learns nothing.
//! 2. **A rate limit**, 20 an hour per user, matching the two sibling user-initiated grab routes.
//! 3. **Ownership.** A `monitored_item` has no owner — it is shared infrastructure keyed by
//!    `tmdb_id` — so without this any signed-in user could grab any title in the system. A
//!    non-admin must hold a request of their own for the title.
//! 4. **One release per item.** An item already `grabbing` or `grabbed` is refused 409. This is the
//!    other half of the 2026-08-16 double-grab: a hand-picked release grabbed at approval, then the
//!    auto-pick confirmed from this modal against the same item. An admin can override with
//!    `force: true`.
//!
//! The release is then **re-scored against a fresh search** rather than trusted from the body. A
//! release can die or be blocklisted between being shown and being confirmed, and the client's
//! snapshot cannot know that.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;
use um_auth::session::SessionData;
use um_clients::indexer::{IndexerService, SearchResult};
use um_db::queries::grab_results::GrabResultRow;
use um_grab::{
    commit, record_results, search_candidates_for_item, shared_inputs, SearchedCandidates,
};
use um_models::MonitoredItem;

use crate::routes::account::{json_body, mutating_session, Refusal};
use crate::routes::{error, server_error};
use crate::state::AppState;

/// `20` confirmations an hour, per user — the reference's ceiling, and the same one
/// `POST /api/requests` uses.
const CONFIRM_LIMIT: u32 = 20;
const CONFIRM_WINDOW_MS: i64 = 60 * 60 * 1000;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/grab/candidates", get(candidates))
        .route("/api/grab/confirm", post(confirm))
}

#[derive(Debug, Default, Deserialize)]
pub struct CandidatesQuery {
    #[serde(rename = "itemId")]
    item_id: Option<String>,
    #[serde(rename = "tmdbId")]
    tmdb_id: Option<String>,
    r#type: Option<String>,
    refresh: Option<String>,
}

/// One candidate as the picker renders it.
///
/// The shape `grab_results.candidates` holds, so a cached row and a fresh search render
/// identically — which is what lets the client treat the two the same.
#[derive(Debug, Serialize, Deserialize)]
struct Candidate {
    result: Value,
    score: i64,
    #[serde(default)]
    selected: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    gates: Vec<Value>,
    // Rows written before this was renamed still read under the old key.
    #[serde(
        default,
        rename = "upscaleWarning",
        alias = "upscale_warning",
        skip_serializing_if = "Option::is_none"
    )]
    upscale_warning: Option<String>,
}

impl Candidate {
    /// Tier 2 is anything gated or dead; tier 1 is the pool the auto-pick draws from.
    fn is_tier2(&self) -> bool {
        !self.gates.is_empty() || self.seeders() <= 0
    }

    fn seeders(&self) -> i64 {
        self.result
            .get("seeders")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    }
}

/// What the indexers have for this item — cached, or freshly searched.
///
/// No origin check: a read, and the reference guards only its mutating handlers.
async fn candidates(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Query(query): Query<CandidatesQuery>,
) -> Response {
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let item = match locate(
        &state,
        query.item_id.as_deref(),
        query.tmdb_id.as_deref(),
        query.r#type.as_deref(),
    )
    .await
    {
        Ok(Ok(item)) => item,
        Ok(Err(refusal)) => return refusal,
        Err(err) => return server_error("resolving a monitored item", err),
    };

    let shared = json!({
        "itemId": item.id,
        "language": item.language,
        "audioMode": item.audio_mode,
        "profileId": item.quality_profile_id,
    });

    // `refresh=true` is a live re-search. It is deliberately **not** written to `grab_results`:
    // that table is the automation's history, and a preview someone opened must not rewrite the
    // record of what the job last decided.
    if query.refresh.as_deref() == Some("true") {
        let searched = match search(&state, &item).await {
            Ok(Ok(searched)) => searched,
            Ok(Err(refusal)) => return refusal,
            Err(err) => return server_error("searching for candidates", err),
        };
        let rendered = render_fresh(&searched);
        return tiers_response(&state, shared, rendered, false, None, None);
    }

    match um_db::queries::grab_results::latest(&state.pool, item.id).await {
        // A brand-new item that has never been searched. Expected for the create-then-confirm
        // flows, where the client's next move is Refresh rather than an error.
        Ok(None) => tiers_response(&state, shared, Vec::new(), true, None, None),
        Ok(Some(row)) => {
            let cached = parse_candidates(&row);
            let selected = row.selected_hash.clone();
            let skip = row.skip_reason.clone();
            tiers_response(&state, shared, cached, false, selected, skip)
        }
        Err(err) => server_error("reading the last search", err),
    }
}

/// Split into the two tiers and answer.
fn tiers_response(
    state: &AppState,
    shared: Value,
    candidates: Vec<Candidate>,
    needs_search: bool,
    selected_hash: Option<String>,
    skip_reason: Option<String>,
) -> Response {
    let (tier1, tier2): (Vec<Candidate>, Vec<Candidate>) =
        candidates.into_iter().partition(|c| !c.is_tier2());
    let mut tier1 = tier1;
    let mut tier2 = tier2;
    // Highest score first, stable so equal scores keep the order they were recorded in.
    tier1.sort_by_key(|c| std::cmp::Reverse(c.score));
    tier2.sort_by_key(|c| std::cmp::Reverse(c.score));

    let Value::Object(mut body) = shared else {
        return server_error("building a candidates response", "shared was not an object");
    };
    body.insert("tier1".into(), json!(tier1));
    body.insert("tier2".into(), json!(tier2));
    body.insert("needsSearch".into(), json!(needs_search));
    if let Some(hash) = selected_hash {
        body.insert("selectedHash".into(), json!(hash));
    }
    if let Some(reason) = skip_reason {
        body.insert("skipReason".into(), json!(reason));
    }
    Json(state.links.sealed(Value::Object(body))).into_response()
}

/// The recorded candidates of a search, or none when the column will not parse.
///
/// A malformed row is an empty picker rather than a 500: the column is written by this service and
/// a bad one is a bug worth logging, but it must not make the modal unopenable.
fn parse_candidates(row: &GrabResultRow) -> Vec<Candidate> {
    match serde_json::from_str::<Vec<Candidate>>(&row.candidates) {
        Ok(candidates) => candidates,
        Err(err) => {
            tracing::warn!(error = %err, item_id = row.monitored_item_id, "unreadable grab results");
            Vec::new()
        }
    }
}

/// A fresh search, in the same shape the recorded ones have.
fn render_fresh(searched: &SearchedCandidates) -> Vec<Candidate> {
    searched
        .decision
        .scored
        .iter()
        .map(|scored| Candidate {
            result: serde_json::to_value(&searched.results[scored.index]).unwrap_or(Value::Null),
            score: scored.score,
            selected: scored.selected,
            gates: scored
                .gates
                .iter()
                .map(|gate| serde_json::to_value(gate).unwrap_or(Value::Null))
                .collect(),
            upscale_warning: scored.upscale_warning.clone(),
        })
        .collect()
}

/// Confirm one release and hand it to the download client.
async fn confirm(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    let decision = state.rate_limiter.check(
        &format!("grab-confirm:{}", session.user_id),
        CONFIRM_LIMIT,
        CONFIRM_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(
                "retry-after",
                (decision.retry_after_ms / 1000).max(1).to_string(),
            )],
            Json(json!({ "error": "Too many grab attempts. Try again later." })),
        )
            .into_response();
    }

    let Some(mut body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    if let Err(expired) = state.links.open(&mut body) {
        return expired.response();
    }

    let item_id = body
        .get("itemId")
        .and_then(Value::as_i64)
        .map(|id| id.to_string());
    let tmdb_id = body
        .get("tmdbId")
        .and_then(Value::as_i64)
        .map(|id| id.to_string());
    let media_type = body.get("type").and_then(Value::as_str).map(str::to_owned);
    let item = match locate(
        &state,
        item_id.as_deref(),
        tmdb_id.as_deref(),
        media_type.as_deref(),
    )
    .await
    {
        Ok(Ok(item)) => item,
        Ok(Err(refusal)) => return refusal,
        Err(err) => return server_error("resolving a monitored item", err),
    };

    // A monitored item belongs to nobody, so without this any signed-in caller could grab any
    // title in the system.
    if !session.is_admin() {
        match owns_a_request_for(&state, &session, &item).await {
            Ok(true) => {}
            Ok(false) => return error(StatusCode::FORBIDDEN, "Forbidden"),
            Err(err) => return server_error("checking who asked for this title", err),
        }
    }

    // One release per item. An admin may override deliberately; nobody else may.
    let admin_regrab =
        session.is_admin() && body.get("force").and_then(Value::as_bool) == Some(true);
    if !admin_regrab && (item.status == "grabbing" || item.status == "grabbed") {
        return error(
            StatusCode::CONFLICT,
            "A download for this item is already in progress — nothing else was grabbed.",
        );
    }

    let Some(release) = valid_release(body.get("release")) else {
        return error(
            StatusCode::BAD_REQUEST,
            "A valid release object is required",
        );
    };

    // Re-scored against a fresh search rather than trusted from the body: a release can go dead or
    // be blocklisted between being shown and being confirmed. This doubles as the `grab_results`
    // write for the confirmation, in the same shape the job records, so the "why did this grab"
    // history stays one story.
    let searched = match search(&state, &item).await {
        Ok(Ok(searched)) => searched,
        Ok(Err(refusal)) => return refusal,
        Err(err) => return server_error("searching for candidates", err),
    };

    let key = release_key(&release);
    let matched = searched
        .decision
        .scored
        .iter()
        .find(|scored| release_key(&searched.results[scored.index]) == key);

    // Gated or dead, or outside the current scoped search entirely — a hand-typed manual result
    // reaches here with no match at all and is treated as tier 2, needing the same explicit
    // override, so nothing ungated commits by accident.
    let is_tier2 = match matched {
        Some(scored) => !scored.gates.is_empty() || release.seeders == 0,
        None => true,
    };
    if is_tier2 && body.get("override").and_then(Value::as_bool) != Some(true) {
        return error(
            StatusCode::CONFLICT,
            "This release is gated or has no seeders — pass override:true to grab it anyway.",
        );
    }

    if let Err(err) =
        record_confirmation(&state, &item, &searched, &release, matched.map(|s| s.index)).await
    {
        return server_error("recording a confirmed grab", err);
    }

    let Some(client) = state.downloads.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No download client is configured",
        );
    };
    if let Err(err) = commit(&state.pool, client.as_ref(), &item, &release, now_ms()).await {
        // The reference reports the client's own message here, and it is the useful thing to
        // show: "the torrent was rejected" and "the client is unreachable" need different actions.
        tracing::error!(error = %err, item_id = item.id, "confirmed grab failed");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }

    Json(json!({ "grabbed": true, "title": release.title })).into_response()
}

/// Write the confirmation into `grab_results`, marking the release that was taken.
///
/// A release the search did not find is appended as a synthetic candidate, so the history reflects
/// what was actually grabbed rather than only what was offered.
async fn record_confirmation(
    state: &AppState,
    item: &MonitoredItem,
    searched: &SearchedCandidates,
    release: &SearchResult,
    matched: Option<usize>,
) -> anyhow::Result<()> {
    let mut results = searched.results.clone();
    let mut scored = searched.decision.scored.clone();

    let index = match matched {
        Some(index) => index,
        None => {
            results.push(release.clone());
            let index = results.len() - 1;
            scored.push(um_grab::ScoredCandidate {
                index,
                score: 0,
                selected: false,
                gates: Vec::new(),
                upscale_warning: None,
            });
            index
        }
    };
    for candidate in &mut scored {
        candidate.selected = candidate.index == index;
    }

    record_results(
        &state.pool,
        item.id,
        &results,
        &scored,
        Some(release),
        // Something was taken, so there is no reason nothing was.
        None,
        now_ms(),
    )
    .await
}

/// Does this caller hold a request of their own for this title?
async fn owns_a_request_for(
    state: &AppState,
    session: &SessionData,
    item: &MonitoredItem,
) -> Result<bool, um_db::error::DbError> {
    let Some(tmdb_id) = item.tmdb_id else {
        // No tmdb id means nothing can be tied to it, so nobody owns it.
        return Ok(false);
    };
    Ok(um_db::queries::requests_api::request_by_tmdb(
        &state.pool,
        &session.user_id,
        tmdb_id,
        &item.r#type,
    )
    .await?
    .is_some())
}

/// The item named by `itemId`, or by `tmdbId` and `type`.
async fn locate(
    state: &AppState,
    item_id: Option<&str>,
    tmdb_id: Option<&str>,
    media_type: Option<&str>,
) -> Result<Result<MonitoredItem, Response>, um_db::error::DbError> {
    if let Some(raw) = item_id {
        let Some(id) = parsed_id(raw) else {
            return Ok(Err(error(StatusCode::BAD_REQUEST, "Invalid itemId")));
        };
        return Ok(um_db::queries::monitored_items::by_id(&state.pool, id)
            .await?
            .ok_or_else(not_found));
    }

    match (tmdb_id, media_type) {
        (Some(raw), Some(media_type @ ("movie" | "tv"))) => {
            let Some(tmdb_id) = parsed_id(raw) else {
                return Ok(Err(error(StatusCode::BAD_REQUEST, "Invalid tmdbId")));
            };
            let items =
                um_db::queries::monitored_items::by_tmdb(&state.pool, tmdb_id, media_type).await?;
            Ok(um_grab::pick_for_request(items).ok_or_else(not_found))
        }
        _ => Ok(Err(error(
            StatusCode::BAD_REQUEST,
            "itemId or (tmdbId & type) is required",
        ))),
    }
}

/// Run the shared pipeline for an item.
async fn search(
    state: &AppState,
    item: &MonitoredItem,
) -> anyhow::Result<Result<SearchedCandidates, Response>> {
    let Some(indexer) = state.indexer.as_ref() else {
        return Ok(Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No indexer is configured",
        )));
    };
    Ok(Ok(run_search(&state.pool, indexer, item).await?))
}

async fn run_search(
    pool: &um_db::SqlitePool,
    indexer: &IndexerService,
    item: &MonitoredItem,
) -> anyhow::Result<SearchedCandidates> {
    let shared = shared_inputs(pool).await?;
    search_candidates_for_item(
        pool,
        indexer,
        item,
        &shared.tiers,
        &shared.blocked,
        &shared.capped,
        now_ms(),
    )
    .await
}

/// Everything the reference's `isValidRelease` requires, and nothing more.
///
/// A body that is missing any of these is a 400 rather than a partial grab: the download client
/// needs a URL, and the history row needs a title and an indexer to be worth anything.
fn valid_release(value: Option<&Value>) -> Option<SearchResult> {
    let value = value?;
    let title = value.get("title").and_then(Value::as_str)?;
    if title.is_empty() {
        return None;
    }
    let info_hash = value.get("infoHash").and_then(Value::as_str)?;
    let magnet_url = value.get("magnetUrl").and_then(Value::as_str)?;
    let download_url = value.get("downloadUrl").and_then(Value::as_str)?;
    // `!!(magnetUrl || downloadUrl)` — both keys must be present and at least one non-empty.
    if magnet_url.is_empty() && download_url.is_empty() {
        return None;
    }
    let size = value.get("size").and_then(Value::as_i64)?;
    let seeders = value.get("seeders").and_then(Value::as_i64)?;
    let indexer_name = value.get("indexerName").and_then(Value::as_str)?;

    Some(SearchResult {
        title: title.to_string(),
        info_hash: info_hash.to_string(),
        magnet_url: magnet_url.to_string(),
        download_url: download_url.to_string(),
        size: size.max(0) as u64,
        seeders: seeders.max(0) as u32,
        indexer_name: indexer_name.to_string(),
        ..SearchResult::default()
    })
}

/// How a client-supplied release is matched against a freshly-scored one.
///
/// The info hash when there is one, the title otherwise — the same identity `gate_key` uses, and
/// the same fallback, because a hash-less indexer result has nothing else to be known by.
fn release_key(release: &SearchResult) -> &str {
    if release.info_hash.is_empty() {
        &release.title
    } else {
        &release.info_hash
    }
}

fn parsed_id(raw: &str) -> Option<i64> {
    let parsed = crate::routes::params::js_parse_int(raw);
    parsed.is_finite().then_some(parsed as i64)
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Not found")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_needs_every_field_the_client_promises() {
        let full = json!({
            "title": "A.Film.1999.1080p",
            "infoHash": "abc",
            "magnetUrl": "magnet:?xt=1",
            "downloadUrl": "",
            "size": 1024,
            "seeders": 5,
            "indexerName": "Some Indexer",
        });
        assert!(valid_release(Some(&full)).is_some());

        for missing in [
            "title",
            "infoHash",
            "magnetUrl",
            "downloadUrl",
            "size",
            "seeders",
            "indexerName",
        ] {
            let mut body = full.clone();
            body.as_object_mut().expect("object").remove(missing);
            assert!(
                valid_release(Some(&body)).is_none(),
                "missing {missing} should be refused"
            );
        }
    }

    #[test]
    fn a_release_with_neither_url_is_refused() {
        let body = json!({
            "title": "A.Film", "infoHash": "abc", "magnetUrl": "", "downloadUrl": "",
            "size": 1, "seeders": 1, "indexerName": "X",
        });
        assert!(valid_release(Some(&body)).is_none());
        assert!(valid_release(None).is_none());
    }

    #[test]
    fn a_release_is_known_by_its_hash_then_its_title() {
        let hashed = SearchResult {
            info_hash: "abc".into(),
            title: "T".into(),
            ..SearchResult::default()
        };
        let hashless = SearchResult {
            info_hash: String::new(),
            title: "T".into(),
            ..SearchResult::default()
        };
        assert_eq!(release_key(&hashed), "abc");
        assert_eq!(release_key(&hashless), "T");
    }

    #[test]
    fn tier_two_is_anything_gated_or_dead() {
        let gated = Candidate {
            result: json!({ "seeders": 10 }),
            score: 5,
            selected: false,
            gates: vec![json!("dead")],
            upscale_warning: None,
        };
        let dead = Candidate {
            result: json!({ "seeders": 0 }),
            score: 5,
            selected: false,
            gates: Vec::new(),
            upscale_warning: None,
        };
        let healthy = Candidate {
            result: json!({ "seeders": 3 }),
            score: 5,
            selected: false,
            gates: Vec::new(),
            upscale_warning: None,
        };
        assert!(gated.is_tier2());
        assert!(dead.is_tier2());
        assert!(!healthy.is_tier2());
    }
}
