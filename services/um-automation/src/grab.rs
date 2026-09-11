//! The grab loop: finding a release for everything that wants one.
//!
//! Ported from `grabItem` and `searchAndScoreItem` in `app/src/lib/automation/grabber.ts`. The
//! decision itself is [`mod@um_grab::decide`], which is pure and was ported first; this is the loop
//! around it — the claim, the search, the writes, and the one place a torrent is handed to the
//! download client.
//!
//! Order per item, and each step is there for a reason:
//!
//! 1. **Claim the row.** `wanted` to `grabbing` in one statement. Of two callers that both saw the
//!    item wanted, exactly one proceeds; the other stops without searching.
//! 2. **Search**, by the item's scope, falling back to its stored alternative titles when the
//!    primary one returns nothing — a title TMDB knows in one language and the trackers name in
//!    another.
//! 3. **Decide**, then **record every candidate**, whether or not one was picked. A search that
//!    grabbed nothing is exactly the case someone wants explained later.
//! 4. **Grab**: add the torrent, count it against the indexer's daily allowance, write the history
//!    row, and only then move the item to `grabbed`.
//!
//! A claim is released again on every outcome that is not a grab, so the next tick retries the
//! item rather than leaving it stuck at `grabbing`.

use std::collections::HashSet;

use serde::Serialize;
use tracing::{info, warn};
use um_clients::download::AddTorrentPayload;
use um_clients::indexer::{IndexerService, SearchParams, SearchResult};
use um_db::{queries, writes, SqlitePool};
use um_rank::{gate_key, Candidate, MediaType, ScopeItem};

use um_grab::context::{blocklist, gate_config, tier_table, ProfileContext};
use um_grab::decide::{decide, is_degenerate_scope, DecisionInputs, ScoredCandidate, SkipReason};
use um_jobs::sanitize;

/// A claim is held across a search and a client add — seconds. Anything older than this belongs to
/// a process that died mid-grab.
const STALE_CLAIM_MS: i64 = 15 * 60 * 1000;

/// How many wanted items one tick will look at. The TS has no limit; this bounds a single tick so a
/// backlog of hundreds cannot outrun the five-minute interval and stack ticks against the
/// indexers.
const MAX_ITEMS_PER_TICK: i64 = 200;

/// How many alternative titles are tried when the primary one finds nothing.
const MAX_ALTERNATIVE_TITLES: usize = 5;

/// What happened to one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Grabbed,
    /// Searched and found nothing worth taking, or the claim was lost to another caller.
    NotFound,
    /// Something failed; the item keeps its place in the queue.
    Failed,
}

/// One candidate in the shape `grab_results.candidates` holds and the admin picker reads back.
///
/// The TS writes the whole indexer result inside each entry, so the picker can offer a release the
/// automation declined without searching again. That shape is the contract here.
#[derive(Debug, Serialize)]
struct RecordedCandidate<'a> {
    result: &'a SearchResult,
    score: i64,
    selected: bool,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    gates: &'a [um_rank::GateReason],
    #[serde(skip_serializing_if = "Option::is_none")]
    upscale_warning: Option<&'a str>,
}

fn skip_reason_str(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::NoResults => "no_results",
        SkipReason::ScopeMismatch => "scope_mismatch",
        SkipReason::NoSeeders => "no_seeders",
        SkipReason::Gated => "gated",
        SkipReason::DegenerateScope => "degenerate_scope",
    }
}

/// Today in UTC as `YYYY-MM-DD`, which is how the daily-stats date is stored.
///
/// Computed rather than formatted with a date library: the civil-date arithmetic is a dozen lines
/// and this is the only place in the service that needs one.
pub fn utc_date(now_ms: i64) -> String {
    let days = now_ms.div_euclid(86_400_000);
    // Days from 1970-01-01 to a civil date, via Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Run one pass over everything that wants a release, returning how many were grabbed.
pub async fn run(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    now_ms: i64,
) -> anyhow::Result<u64> {
    // Claims held by a process that died would otherwise sit at `grabbing` forever, and the loop
    // below only looks at `wanted`.
    let released =
        writes::monitored_items::release_stale_grab_claims(pool, now_ms, STALE_CLAIM_MS).await?;
    if released > 0 {
        info!(released, "released stale grab claims");
    }

    // The daily counters roll over lazily, here rather than at midnight, so a service that was down
    // over the boundary still starts the new day at zero.
    let today = utc_date(now_ms);
    for id in queries::indexers::stale_daily_stats(pool, &today).await? {
        writes::indexers::reset_daily_stats_if_stale(pool, id, &today).await?;
    }

    let wanted = queries::monitored_items::wanted(pool, MAX_ITEMS_PER_TICK).await?;
    if wanted.is_empty() {
        return Ok(0);
    }
    info!(items = wanted.len(), "grab tick");

    let tiers = tier_table(pool).await?;
    let blocked = blocklist(pool).await?;
    let capped = capped_indexers(pool).await?;

    let mut grabbed = 0;
    for item in wanted {
        let title = sanitize(&item.title);
        match grab_one(
            pool, indexer, client, &item, &tiers, &blocked, &capped, now_ms,
        )
        .await
        {
            Ok(Outcome::Grabbed) => grabbed += 1,
            Ok(outcome) => info!(item_id = item.id, title = %title, ?outcome, "nothing grabbed"),
            Err(err) => {
                // Non-fatal per item: one bad item must not end the tick for everything behind it.
                warn!(item_id = item.id, title = %title, error = %err, "grab failed");
                writes::monitored_items::release_grab_claim(pool, item.id, now_ms).await?;
            }
        }
    }
    Ok(grabbed)
}

/// The indexers that have used up their daily grab allowance, by name.
async fn capped_indexers(pool: &SqlitePool) -> anyhow::Result<HashSet<String>> {
    Ok(queries::indexers::grab_allowances(pool)
        .await?
        .into_iter()
        .filter(|(_, _, allowance)| !allowance.has_room())
        .map(|(_, name, _)| name)
        .collect())
}

#[allow(clippy::too_many_arguments)]
async fn grab_one(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    item: &um_models::MonitoredItem,
    tiers: &um_rank::TierTable,
    blocked: &HashSet<String>,
    capped: &HashSet<String>,
    now_ms: i64,
) -> anyhow::Result<Outcome> {
    // The claim is the double-grab guard. Losing it is an ordinary outcome: another caller — the
    // approve path, or an overlapping tick — is already working on this item.
    if !writes::monitored_items::claim_for_grab(pool, item.id, now_ms).await? {
        return Ok(Outcome::NotFound);
    }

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
        record_results(
            pool,
            item.id,
            &[],
            &[],
            None,
            Some(SkipReason::DegenerateScope),
            now_ms,
        )
        .await?;
        writes::monitored_items::release_grab_claim(pool, item.id, now_ms).await?;
        return Ok(Outcome::NotFound);
    }

    let (query, cats) = um_rank::grabber::build_search_params(&scope);
    let mut results = indexer
        .search(&SearchParams {
            q: Some(query),
            cats: Some(cats.clone()),
            ..SearchParams::default()
        })
        .await?;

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

    let winner = decision.best.map(|index| &results[index]);
    record_results(
        pool,
        item.id,
        &results,
        &decision.scored,
        winner,
        decision.skip_reason,
        now_ms,
    )
    .await?;

    let Some(release) = winner else {
        writes::monitored_items::release_grab_claim(pool, item.id, now_ms).await?;
        return Ok(Outcome::NotFound);
    };

    commit(pool, client, item, release, now_ms).await?;
    info!(
        item_id = item.id,
        release = %sanitize(&release.title),
        indexer = %release.indexer_name,
        "grabbed"
    );
    Ok(Outcome::Grabbed)
}

/// Try the item's stored AKA titles, stopping at the first that finds anything.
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
            Ok(results) if !results.is_empty() => {
                info!(item_id = item.id, alternative = %sanitize(title), "found under an alternative title");
                return results;
            }
            Ok(_) => {}
            // One alternative failing is not worth abandoning the rest.
            Err(err) => warn!(item_id = item.id, error = %err, "alternative title search failed"),
        }
    }
    Vec::new()
}

/// Write the search's candidates, whatever the outcome.
async fn record_results(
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

/// The one place a release is committed: add it, count it, record it, then move the item.
///
/// Shared with the upgrade scan, which grabs a replacement through exactly this path and then adds
/// its own record of what is being replaced.
///
/// The order matters. The history row is written before the item's status changes, so a crash
/// between them leaves a grabbed torrent with a record of what it is rather than an item at
/// `grabbed` that nothing can be traced back to.
pub(crate) async fn commit(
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
            urls: Some(url),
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
        &release.magnet_url,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_daily_stats_date_is_the_utc_civil_date() {
        // Midnight starts the new day, and the second before it is still the old one.
        assert_eq!(utc_date(1_787_374_800_000), "2026-08-22");
        assert_eq!(utc_date(1_787_356_800_000), "2026-08-22");
        assert_eq!(utc_date(1_787_356_799_000), "2026-08-21");
    }

    #[test]
    fn the_epoch_and_a_leap_day_both_land_where_they_should() {
        assert_eq!(utc_date(0), "1970-01-01");
        // 2024-02-29T12:00:00Z — a leap day in a leap century-adjacent year.
        assert_eq!(utc_date(1_709_208_000_000), "2024-02-29");
        assert_eq!(utc_date(1_709_294_400_000), "2024-03-01");
        // 2000-02-29: a century year that is a leap year.
        assert_eq!(utc_date(951_782_400_000), "2000-02-29");
    }
}
