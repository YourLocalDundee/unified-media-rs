//! The general search path, recording what it found, and committing a release.
//!
//! Lifted out of `um-automation`'s grab loop when `um-api`'s confirmation routes needed the same
//! pipeline. What stayed behind is the loop itself — the claim, the retry, the per-item error
//! handling — because those belong to a background job and not to a request.
//!
//! **The one side effect of searching is the `release_seen` upsert**, and it is deliberate that a
//! preview has it too. The delay gate measures how long a release has been visible, so a release
//! first seen by someone opening the confirmation modal has its clock started there. That is the
//! reference's behaviour — `searchAndScoreItem` documents this as its only side effect, and both
//! its callers inherit it — and moving the write to the job alone would mean the modal showed a
//! release as grabbable that the job then held back for the delay.

use std::collections::HashSet;

use serde::Serialize;
use tracing::{info, warn};
use um_clients::download::AddTorrentPayload;
use um_clients::indexer::{IndexerService, SearchParams, SearchResult};
use um_db::{queries, writes, SqlitePool};
use um_jobs::sanitize;
use um_rank::{gate_key, Candidate, MediaType, ScopeItem, TierTable};

use crate::context::{gate_config, ProfileContext};
use crate::decide::{
    decide, is_degenerate_scope, Decision, DecisionInputs, ScoredCandidate, SkipReason,
};

/// How many alternative titles are tried when the primary one finds nothing.
const MAX_ALTERNATIVE_TITLES: usize = 5;

/// What a search found and what the scorer made of it.
///
/// `decision.scored` indexes into `results`, so a caller can report every candidate it was offered
/// alongside the one that was picked.
pub struct SearchedCandidates {
    pub results: Vec<SearchResult>,
    pub decision: Decision,
}

/// One candidate in the shape `grab_results.candidates` holds and the admin picker reads back.
///
/// The old app writes the whole indexer result inside each entry, so the picker can offer a release the
/// automation declined without searching again. That shape is the contract here.
#[derive(Debug, Serialize)]
struct RecordedCandidate<'a> {
    result: &'a SearchResult,
    score: i64,
    selected: bool,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    gates: &'a [um_rank::GateReason],
    #[serde(rename = "upscaleWarning", skip_serializing_if = "Option::is_none")]
    upscale_warning: Option<&'a str>,
}

pub fn skip_reason_str(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::NoResults => "no_results",
        SkipReason::ScopeMismatch => "scope_mismatch",
        SkipReason::NoSeeders => "no_seeders",
        SkipReason::Gated => "gated",
        SkipReason::DegenerateScope => "degenerate_scope",
    }
}

/// The scope-derived search and the full decision chain.
///
/// What the grab job runs for every item, and what the confirmation modal runs for every movie and
/// every TV item whose scope is not a single season or a named arc — see
/// [`crate::packs::search_shape`].
#[allow(clippy::too_many_arguments)]
pub async fn general_search_and_score(
    pool: &SqlitePool,
    indexer: &IndexerService,
    item: &um_models::MonitoredItem,
    tiers: &TierTable,
    blocked: &HashSet<String>,
    capped: &HashSet<String>,
    now_ms: i64,
) -> anyhow::Result<SearchedCandidates> {
    let scope = ScopeItem {
        media_type: &item.r#type,
        title: &item.title,
        year: item.year.map(|year| year as i32),
        scope_type: item.scope_type.as_deref(),
        scope_seasons: item.scope_seasons.as_deref(),
        scope_episodes: item.scope_episodes.as_deref(),
    };
    let media_type = if item.r#type == "movie" {
        MediaType::Movie
    } else {
        MediaType::Tv
    };

    // A scope with an empty list would fall back to a title-only query and return unrelated
    // content, so the indexers are never asked.
    if is_degenerate_scope(&scope) {
        return Ok(SearchedCandidates {
            results: Vec::new(),
            decision: Decision {
                scored: Vec::new(),
                best: None,
                skip_reason: Some(SkipReason::DegenerateScope),
            },
        });
    }

    let (query, cats) = um_rank::grabber::build_search_params(&scope);
    let results = indexer
        .search(&SearchParams {
            q: Some(query),
            cats: Some(cats.clone()),
            ..SearchParams::default()
        })
        .await?;
    // An indexer can answer a query with releases that do not name the title at all; those are
    // not results (see `um_rank::title`), and with them gone the alternatives get their turn.
    let mut results = keep_named(results, &item.title, item.alternative_titles.as_deref());

    // The primary title is whatever TMDB calls it, which for a foreign-language film is often not
    // what the trackers name it.
    if results.is_empty() {
        results = search_alternatives(indexer, item, &cats).await;
    }

    let profile = ProfileContext::load(pool, item.quality_profile_id).await?;
    let gates = gate_config(pool, media_type).await?;
    // Read before the timestamps below are written, so a release being seen for the first time has
    // waited no time at all rather than appearing to have waited since this moment.
    let first_seen = writes::release_seen::first_seen(pool, item.id).await?;

    let pool_view: Vec<Candidate<'_>> = results
        .iter()
        .map(|result| Candidate {
            title: &result.title,
            info_hash: &result.info_hash,
            size: result.size,
            seeders: result.seeders,
        })
        .collect();

    let grab_limited = |index: usize| capped.contains(&results[index].indexer_name);
    let decision = decide(
        &pool_view,
        &scope,
        media_type,
        &DecisionInputs {
            profile_id: profile.id,
            profile_conditions: &profile.conditions,
            delay_minutes: profile.delay_minutes,
            formats: &profile.formats,
            tiers,
            blocked,
            gate_config: gates,
            language: &item.language,
            audio_mode: &item.audio_mode,
            first_seen: &first_seen,
            now_ms,
            grab_limited: &grab_limited,
        },
    );

    // Now that the decision has read them, record what was offered. Written for every candidate,
    // not only the winner, because the delay gate is measured per release.
    let seen: Vec<String> = pool_view.iter().map(|c| gate_key(c).to_string()).collect();
    writes::release_seen::mark_seen(pool, item.id, &seen, now_ms).await?;

    Ok(SearchedCandidates { results, decision })
}

/// Keep the results that name the item — its title or one of its alternatives — and drop the rest.
///
/// Every automatic search goes through this before anything is filtered by scope or ranked. An
/// indexer's answer to `Shameless S01E01` once included `VisionQuest S01E01`, which had the right
/// episode number and nothing else, and it was grabbed; `um_rank::title` has the account.
pub fn keep_named(
    results: Vec<SearchResult>,
    title: &str,
    alternative_titles: Option<&str>,
) -> Vec<SearchResult> {
    let titles = um_rank::item_titles(title, alternative_titles);
    let before = results.len();
    let kept: Vec<SearchResult> = results
        .into_iter()
        .filter(|result| um_rank::names_title(&result.title, &titles))
        .collect();
    if kept.len() < before {
        info!(
            title = %sanitize(title),
            dropped = before - kept.len(),
            kept = kept.len(),
            "dropped search results that do not name the title"
        );
    }
    kept
}

/// Try the item's stored AKA titles, stopping at the first that finds a release naming the item.
///
/// An answer full of other titles is no answer, so the filter runs on each one before moving on.
async fn search_alternatives(
    indexer: &IndexerService,
    item: &um_models::MonitoredItem,
    cats: &str,
) -> Vec<SearchResult> {
    let Some(raw) = item.alternative_titles.as_deref() else {
        return Vec::new();
    };
    // A malformed column is no alternatives rather than an error: it is a fallback, and failing the
    // grab over it would be worse than not having it.
    let Ok(titles) = serde_json::from_str::<Vec<String>>(raw) else {
        return Vec::new();
    };

    for title in titles.iter().take(MAX_ALTERNATIVE_TITLES) {
        let found = indexer
            .search(&SearchParams {
                q: Some(title.clone()),
                cats: Some(cats.to_string()),
                ..SearchParams::default()
            })
            .await;
        match found {
            Ok(results) => {
                let results = keep_named(results, &item.title, Some(raw));
                if !results.is_empty() {
                    info!(item_id = item.id, alternative = %sanitize(title), "found under an alternative title");
                    return results;
                }
            }
            // One alternative failing is not worth abandoning the rest.
            Err(err) => warn!(item_id = item.id, error = %err, "alternative title search failed"),
        }
    }
    Vec::new()
}

/// Write the search's candidates, whatever the outcome.
pub async fn record_results(
    pool: &SqlitePool,
    item_id: i64,
    results: &[SearchResult],
    scored: &[ScoredCandidate],
    winner: Option<&SearchResult>,
    skip_reason: Option<SkipReason>,
    now_ms: i64,
) -> anyhow::Result<()> {
    let candidates: Vec<RecordedCandidate<'_>> = scored
        .iter()
        .map(|candidate| RecordedCandidate {
            result: &results[candidate.index],
            score: candidate.score,
            selected: candidate.selected,
            gates: &candidate.gates,
            upscale_warning: candidate.upscale_warning.as_deref(),
        })
        .collect();

    writes::grab_results::record(
        pool,
        item_id,
        now_ms,
        &serde_json::to_string(&candidates)?,
        winner.map(|release| release.info_hash.as_str()),
        candidates.len() as i64,
        skip_reason.map(skip_reason_str),
    )
    .await?;
    Ok(())
}

/// Everything the decision needs that is read once per tick rather than per item.
pub struct SharedInputs {
    pub tiers: TierTable,
    pub blocked: HashSet<String>,
    pub capped: HashSet<String>,
}

/// Load them.
pub async fn shared_inputs(pool: &SqlitePool) -> anyhow::Result<SharedInputs> {
    Ok(SharedInputs {
        tiers: crate::context::tier_table(pool).await?,
        blocked: crate::context::blocklist(pool).await?,
        capped: queries::indexers::grab_allowances(pool)
            .await?
            .into_iter()
            .filter(|(_, _, allowance)| !allowance.has_room())
            .map(|(_, name, _)| name)
            .collect(),
    })
}

/// The one place a release is committed: add it, count it, record it, then move the item.
///
/// Shared with the upgrade scan, which grabs a replacement through exactly this path and then adds
/// its own record of what is being replaced, and with the confirmation routes, where the release
/// is the one a person chose rather than the one the ranking picked.
///
/// The order matters. The history row is written before the item's status changes, so a crash
/// between them leaves a grabbed torrent with a record of what it is rather than an item at
/// `grabbed` that nothing can be traced back to.
pub async fn commit(
    pool: &SqlitePool,
    client: &dyn um_clients::download::DownloadClient,
    item: &um_models::MonitoredItem,
    release: &SearchResult,
    now_ms: i64,
) -> anyhow::Result<()> {
    // A magnet needs no second fetch and works when the indexer's download endpoint is behind
    // auth, so it is preferred wherever the indexer offered one.
    let url = if release.magnet_url.is_empty() {
        release.download_url.clone()
    } else {
        release.magnet_url.clone()
    };
    client
        .add_torrent(&AddTorrentPayload {
            urls: Some(url.clone()),
            category: Some(item.r#type.clone()),
            ..AddTorrentPayload::default()
        })
        .await?;

    if let Some(indexer_id) = queries::indexers::id_by_name(pool, &release.indexer_name).await? {
        writes::indexers::increment_daily_grab_count(pool, indexer_id).await?;
    }

    // The hash the indexer gave, or the one inside the magnet it gave instead. A hashless row would
    // leave the importer and the reaper unable to find the torrent they are waiting on.
    let info_hash = um_clients::indexer::infohash::resolve_info_hash(
        Some(&release.info_hash),
        // The same URL the client was given: some indexers put the magnet in the download field.
        &url,
        &release.guid,
    );
    writes::grab_history::record(
        pool,
        item.id,
        &release.indexer_name,
        &release.title,
        &info_hash,
        now_ms,
    )
    .await?;
    writes::monitored_items::set_status(pool, item.id, "grabbed", now_ms).await?;
    Ok(())
}
