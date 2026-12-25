//! The grab loop: finding a release for everything that wants one.
//!
//! Ported from `grabItem` in `app/src/lib/automation/grabber.ts`. The search and the decision are
//! both in the shared `um-grab` crate, because `um-api`'s confirmation routes run the same
//! pipeline; what is left here is the loop around it — the claim, the retry, and the per-item
//! error handling, all of which belong to a background job rather than to a request.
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

use tracing::{info, warn};
use um_clients::indexer::IndexerService;
use um_db::{queries, writes, SqlitePool};

use um_grab::{commit, general_search_and_score, record_results, shared_inputs};
use um_jobs::sanitize;

/// A claim is held across a search and a client add — seconds. Anything older than this belongs to
/// a process that died mid-grab.
const STALE_CLAIM_MS: i64 = 15 * 60 * 1000;

/// How many wanted items one tick will look at. The old app has no limit; this bounds a single tick so a
/// backlog of hundreds cannot outrun the five-minute interval and stack ticks against the
/// indexers. The least recently tried go first, so a longer backlog is worked through in turn.
const MAX_ITEMS_PER_TICK: i64 = 200;

/// What happened to one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Grabbed,
    /// Searched and found nothing worth taking, or the claim was lost to another caller.
    NotFound,
    /// Something failed; the item keeps its place in the queue.
    Failed,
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

    let shared = shared_inputs(pool).await?;

    let mut grabbed = 0;
    for item in wanted {
        let title = sanitize(&item.title);
        match grab_one(pool, indexer, client, &item, &shared, now_ms).await {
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

async fn grab_one(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    item: &um_models::MonitoredItem,
    shared: &um_grab::SharedInputs,
    now_ms: i64,
) -> anyhow::Result<Outcome> {
    grab_item(pool, indexer, client, item, shared, false, now_ms).await
}

/// Search for one item and grab the best release, as one grab tick does for each wanted item.
///
/// `force` is the admin's "grab now": it skips the claim, so an item in any status is searched,
/// as the reference's `grabItem(item, { force: true })` does. Without it the claim is the
/// double-grab guard, and losing it is an ordinary `NotFound`: another caller — the approve path,
/// or an overlapping tick — is already working on this item.
pub async fn grab_item(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    item: &um_models::MonitoredItem,
    shared: &um_grab::SharedInputs,
    force: bool,
    now_ms: i64,
) -> anyhow::Result<Outcome> {
    if !force && !writes::monitored_items::claim_for_grab(pool, item.id, now_ms).await? {
        return Ok(Outcome::NotFound);
    }

    // Always the general search, whatever the item's scope, as the reference's `grabItem` does. The
    // pack searches are for the confirmation modal: they have no episode filter, year pin, delay
    // gate or daily cap, and nobody is looking at what this picks.
    let searched = general_search_and_score(
        pool,
        indexer,
        item,
        &shared.tiers,
        &shared.blocked,
        &shared.capped,
        now_ms,
    )
    .await?;

    let winner = searched.decision.best.map(|index| &searched.results[index]);
    record_results(
        pool,
        item.id,
        &searched.results,
        &searched.decision.scored,
        winner,
        searched.decision.skip_reason,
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

/// An admin's "grab now" for one item, whatever its status, in the words the admin routes answer
/// with: `grabbed`, `not_found` or `error`. A failure is logged and answered, not raised.
pub async fn grab_now(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    item: &um_models::MonitoredItem,
    now_ms: i64,
) -> &'static str {
    let outcome = async {
        let shared = shared_inputs(pool).await?;
        grab_item(pool, indexer, client, item, &shared, true, now_ms).await
    }
    .await;
    match outcome {
        Ok(Outcome::Grabbed) => "grabbed",
        Ok(Outcome::NotFound) => "not_found",
        Ok(Outcome::Failed) => "error",
        Err(err) => {
            warn!(item_id = item.id, error = %err, "forced grab failed");
            "error"
        }
    }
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
