//! The stalled-torrent reaper.
//!
//! Ported from `app/src/lib/automation/reaper.ts`. A grabbed torrent can strand its monitored item
//! at `grabbed` forever in two ways, and neither of the importer's fallbacks can rescue either:
//!
//! 1. **A metadata stall.** Stuck in `metaDL` with no peers, so not one byte is ever written and
//!    there is no file for the importer to find.
//! 2. **A download stall.** It started, then stopped — `stalledDL`, or dropped into `error` /
//!    `missingFiles`. It never completes and the item never retries another release.
//!
//! For both the reaper blocklists the hash, deletes the torrent, and puts the item back to `wanted`
//! so the next grab tick picks the next-best candidate — which the blocklist entry guarantees is a
//! different release. A per-item ceiling parks the item at `failed` once enough releases have been
//! tried, so a title nobody is seeding stops looping through search, grab, stall and reap.
//!
//! **It never reaps a torrent that is making progress.** That is the whole design constraint, and
//! it is why [`plan`] is a pure function over a listing rather than a set of queries: a torrent in
//! `downloading` never reaches the stall branch, a completed torrent is in an upload state, and the
//! metadata branch additionally demands zero seeds *and* zero leechers. Everything the decision
//! rests on is an argument, so the conservatism is testable without a download client.
//!
//! Where the old app resolves its download client inside the job and bails when the configured one is
//! unimplemented, here the client arrives as an argument and that branch does not exist.

use std::collections::HashMap;

use tracing::{info, warn};
use um_clients::download::DetailedTorrent;
use um_db::queries::grab_history::GrabbedLink;
use um_db::{queries, writes, SqlitePool};

use crate::client::TorrentRemover;
use um_jobs::sanitize;

/// `metaDL`/`forcedMetaDL` zero-peer age threshold, in minutes.
const DEFAULT_METADATA_MINUTES: i64 = 60;
/// `stalledDL`/`error`/`missingFiles` age threshold for a grabbed download, in minutes.
const DEFAULT_STALL_MINUTES: i64 = 120;
/// How many releases a title may burn through before it is parked for a human.
const DEFAULT_MAX_GRAB_ATTEMPTS: i64 = 3;

/// A torrent in one of these states cannot recover on its own, so it is reaped past the stall
/// threshold however far it got. The partial data is abandoned with a torrent-only delete.
const HARD_ERROR_STATES: [&str; 2] = ["error", "missingFiles"];

/// The runtime thresholds, all three settable without a redeploy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReapConfig {
    pub metadata_minutes: i64,
    pub stall_minutes: i64,
    pub max_grab_attempts: i64,
}

impl Default for ReapConfig {
    fn default() -> Self {
        Self {
            metadata_minutes: DEFAULT_METADATA_MINUTES,
            stall_minutes: DEFAULT_STALL_MINUTES,
            max_grab_attempts: DEFAULT_MAX_GRAB_ATTEMPTS,
        }
    }
}

impl ReapConfig {
    pub async fn load(pool: &SqlitePool) -> um_db::Result<Self> {
        let defaults = Self::default();
        Ok(Self {
            metadata_minutes: queries::settings::positive_int(
                pool,
                "reaper_metadata_minutes",
                defaults.metadata_minutes,
            )
            .await?,
            stall_minutes: queries::settings::positive_int(
                pool,
                "reaper_stall_minutes",
                defaults.stall_minutes,
            )
            .await?,
            max_grab_attempts: queries::settings::positive_int(
                pool,
                "reaper_max_grab_attempts",
                defaults.max_grab_attempts,
            )
            .await?,
        })
    }
}

/// One torrent the reaper has decided to remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReapTarget {
    pub hash: String,
    /// Already stripped of CR/LF, because it is about to be logged and stored.
    pub name: String,
    /// Why, in the words that go into the blocklist row.
    pub reason: String,
    /// The item waiting on this torrent, when there is one. A metadata stall is reaped with or
    /// without an item — an orphaned pile-up is what the original reaper existed to clear.
    pub item_id: Option<i64>,
}

/// Decide what to remove. Pure: no clock, no client, no database.
///
/// `grabbed` maps a lowercased info hash to the item still waiting on it. `now_ms` and every
/// threshold are milliseconds since the epoch, matching what the app writes to `grabbed_at`.
pub fn plan(
    torrents: &[DetailedTorrent],
    grabbed: &HashMap<String, GrabbedLink>,
    config: ReapConfig,
    now_ms: i64,
) -> Vec<ReapTarget> {
    let metadata_threshold_ms = config.metadata_minutes * 60_000;
    let stall_threshold_ms = config.stall_minutes * 60_000;
    let mut targets = Vec::new();

    for torrent in torrents {
        let added_ms = if torrent.added_on > 0 {
            torrent.added_on * 1000
        } else {
            0
        };
        let link = grabbed.get(&torrent.hash.to_lowercase());

        // Class 1: metadata stuck with nobody to get it from. Zero seeds *and* zero leechers, so a
        // torrent that is merely slow to find peers is left alone.
        if matches!(torrent.state.as_str(), "metaDL" | "forcedMetaDL")
            && torrent.num_seeds == 0
            && torrent.num_leechs == 0
            && added_ms > 0
            && now_ms - added_ms > metadata_threshold_ms
        {
            targets.push(ReapTarget {
                hash: torrent.hash.clone(),
                name: sanitize(&torrent.name),
                reason: "reaped: stalled metadata, 0 peers".to_string(),
                item_id: link.map(|link| link.item_id),
            });
            continue;
        }

        // Class 2 needs a live `grabbed` item behind it, so a torrent someone added by hand and a
        // finished torrent that is only seeding are both out of reach.
        let Some(link) = link else { continue };

        let hard_error = HARD_ERROR_STATES.contains(&torrent.state.as_str());
        if !hard_error && torrent.state != "stalledDL" {
            continue;
        }
        // Everything was downloaded, so the error is about where the files are now. Removing the
        // torrent would delete them.
        if torrent.progress >= 1.0 {
            continue;
        }

        // Age from the later of our grab and the client's add, so a torrent that was re-added, or
        // grabbed just now against a client that has had it for hours, is never reaped early.
        let start = link.grabbed_at.max(added_ms);
        if now_ms - start <= stall_threshold_ms {
            continue;
        }

        targets.push(ReapTarget {
            hash: torrent.hash.clone(),
            name: sanitize(&torrent.name),
            reason: if hard_error {
                format!("reaped: {} (download error)", torrent.state)
            } else {
                "reaped: stalled download, no progress".to_string()
            },
            item_id: Some(link.item_id),
        });
    }

    targets
}

/// Run one reaping pass, returning how many torrents were removed.
///
/// A download client that cannot be reached is 0 reaped, not a failure: the job runs every ten
/// minutes, and a client that is restarting should not fill the run history with errors.
pub async fn reap(
    pool: &SqlitePool,
    client: &dyn TorrentRemover,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let config = ReapConfig::load(pool).await?;

    let torrents = match client.list_torrents().await {
        Ok(torrents) => torrents,
        Err(err) => {
            warn!(error = %err, "download client unavailable; nothing reaped this tick");
            return Ok(0);
        }
    };

    // One release can be what several items are waiting for. The latest grab decides its age, and
    // every one of them is searched for again when it goes.
    let mut grabbed: HashMap<String, GrabbedLink> = HashMap::new();
    let mut waiting: HashMap<String, Vec<i64>> = HashMap::new();
    for link in queries::grab_history::grabbed_links(pool).await? {
        if link.info_hash.is_empty() {
            continue;
        }
        let hash = link.info_hash.to_lowercase();
        waiting.entry(hash.clone()).or_default().push(link.item_id);
        match grabbed.get(&hash) {
            Some(known) if known.grabbed_at >= link.grabbed_at => {}
            _ => {
                grabbed.insert(hash, link);
            }
        }
    }

    let targets = plan(&torrents, &grabbed, config, now_ms);
    let mut reaped = 0;
    for target in targets {
        if let Err(err) = reap_one(pool, client, &target, &waiting, config, now_ms).await {
            // Per item, not per pass: one torrent the client will not let go of must not strand the
            // rest. The item stays `grabbed` and comes back next tick, and the blocklist entry —
            // written first, and idempotent — already stops it being grabbed again meanwhile.
            warn!(
                hash = %target.hash,
                name = %target.name,
                error = %err,
                "could not reap this torrent"
            );
            continue;
        }
        reaped += 1;
    }
    Ok(reaped)
}

async fn reap_one(
    pool: &SqlitePool,
    client: &dyn TorrentRemover,
    target: &ReapTarget,
    waiting: &HashMap<String, Vec<i64>>,
    config: ReapConfig,
    now_ms: i64,
) -> anyhow::Result<()> {
    // Blocklist before deleting. The order is deliberate: it is local and idempotent, so doing it
    // first means a delete that fails still leaves the failed release gated out of the next search.
    writes::grab_blocklist::add(
        pool,
        &target.hash,
        Some(&target.name),
        &target.reason,
        now_ms,
    )
    .await?;
    client.delete_torrent(&target.hash).await?;

    let items = waiting.get(&target.hash.to_lowercase());
    let Some(items) = items.filter(|items| !items.is_empty()) else {
        info!(hash = %target.hash, name = %target.name, reason = %target.reason, "removed an orphaned torrent");
        return Ok(());
    };
    for &item_id in items {
        if !back_from_upgrade(pool, item_id, &target.hash, now_ms).await? {
            search_again(pool, item_id, target, config, now_ms).await?;
        }
    }
    Ok(())
}

/// When the stalled release was an upgrade, give up on the upgrade and keep the copy the item has:
/// it goes back to `imported`. Left open, the upgrade would be finished by whatever was grabbed
/// next, and the good copy deleted for it.
async fn back_from_upgrade(
    pool: &SqlitePool,
    item_id: i64,
    hash: &str,
    now_ms: i64,
) -> anyhow::Result<bool> {
    let upgrade = queries::pending_upgrades::pending(pool)
        .await?
        .into_iter()
        .find(|row| row.item_id == item_id && row.new_info_hash.eq_ignore_ascii_case(hash));
    let Some(upgrade) = upgrade else {
        return Ok(false);
    };
    writes::pending_upgrades::finish(pool, upgrade.id, "failed", now_ms).await?;
    writes::grab_history::supersede(pool, item_id, hash, now_ms).await?;
    if queries::media::movie_file_paths(pool, upgrade.tmdb_id)
        .await?
        .is_empty()
    {
        return Ok(false);
    }
    writes::monitored_items::set_status(pool, item_id, "imported", now_ms).await?;
    info!(
        item_id,
        "the upgrade stalled; keeping the copy already in the library"
    );
    Ok(true)
}

/// Put an item back in the search queue, or park it once it has burned through its attempts.
async fn search_again(
    pool: &SqlitePool,
    item_id: i64,
    target: &ReapTarget,
    config: ReapConfig,
    now_ms: i64,
) -> anyhow::Result<()> {
    // One grab_history row per successful grab, so the row count is how many distinct releases this
    // title has tried.
    let attempts = queries::grab_history::attempts_for_item(pool, item_id).await?;
    if attempts >= config.max_grab_attempts {
        writes::monitored_items::set_status(pool, item_id, "failed", now_ms).await?;
        warn!(
            item_id,
            name = %target.name,
            attempts,
            max = config.max_grab_attempts,
            "hit the grab ceiling; parked at failed, no further auto-search"
        );
    } else {
        writes::monitored_items::set_status(pool, item_id, "wanted", now_ms).await?;
        info!(
            item_id,
            name = %target.name,
            attempts,
            max = config.max_grab_attempts,
            reason = %target.reason,
            "reset to wanted for re-search"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-08-21T12:00:00Z, in milliseconds.
    const NOW_MS: i64 = 1_787_400_000_000;
    const HOUR_MS: i64 = 3_600_000;

    fn torrent(hash: &str, state: &str, added_ms_ago: i64) -> DetailedTorrent {
        DetailedTorrent {
            hash: hash.to_string(),
            name: format!("Release {hash}"),
            state: state.to_string(),
            added_on: (NOW_MS - added_ms_ago) / 1000,
            num_seeds: 0,
            num_leechs: 0,
            progress: 0.0,
            ..DetailedTorrent::default()
        }
    }

    fn grabbed(hash: &str, item_id: i64, grabbed_ms_ago: i64) -> HashMap<String, GrabbedLink> {
        HashMap::from([(
            hash.to_lowercase(),
            GrabbedLink {
                item_id,
                info_hash: hash.to_string(),
                grabbed_at: NOW_MS - grabbed_ms_ago,
            },
        )])
    }

    #[test]
    fn a_metadata_stall_with_no_peers_is_reaped_after_the_threshold() {
        let torrents = [torrent("aa", "metaDL", 2 * HOUR_MS)];
        let targets = plan(&torrents, &HashMap::new(), ReapConfig::default(), NOW_MS);

        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].reason, "reaped: stalled metadata, 0 peers");
        // No monitored item behind it, and it goes anyway: clearing an orphaned pile-up is what
        // the reaper was originally for.
        assert_eq!(targets[0].item_id, None);
    }

    #[test]
    fn a_metadata_stall_that_found_a_peer_is_left_alone() {
        let mut with_leecher = torrent("aa", "metaDL", 2 * HOUR_MS);
        with_leecher.num_leechs = 1;
        let mut with_seed = torrent("bb", "forcedMetaDL", 2 * HOUR_MS);
        with_seed.num_seeds = 1;

        let targets = plan(
            &[with_leecher, with_seed],
            &HashMap::new(),
            ReapConfig::default(),
            NOW_MS,
        );
        assert!(
            targets.is_empty(),
            "one peer of either kind means metadata can still arrive"
        );
    }

    #[test]
    fn a_young_metadata_stall_is_left_alone() {
        let torrents = [torrent("aa", "metaDL", 59 * 60_000)];
        assert!(plan(&torrents, &HashMap::new(), ReapConfig::default(), NOW_MS).is_empty());
    }

    #[test]
    fn a_torrent_with_no_added_time_is_never_reaped_as_a_metadata_stall() {
        // added_on = 0 means the client did not say. Treating that as the epoch would make every
        // such torrent older than any threshold, which is the wrong way to be wrong.
        let mut unknown = torrent("aa", "metaDL", 0);
        unknown.added_on = 0;
        assert!(plan(&[unknown], &HashMap::new(), ReapConfig::default(), NOW_MS).is_empty());
    }

    #[test]
    fn a_stalled_download_behind_a_grabbed_item_is_reaped_and_pinned_to_it() {
        let torrents = [torrent("aa", "stalledDL", 5 * HOUR_MS)];
        let targets = plan(
            &torrents,
            &grabbed("aa", 42, 5 * HOUR_MS),
            ReapConfig::default(),
            NOW_MS,
        );

        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].reason, "reaped: stalled download, no progress");
        assert_eq!(targets[0].item_id, Some(42));
    }

    #[test]
    fn a_hard_error_says_which_state_it_was_in() {
        let torrents = [
            torrent("aa", "error", 5 * HOUR_MS),
            torrent("bb", "missingFiles", 5 * HOUR_MS),
        ];
        let mut links = grabbed("aa", 1, 5 * HOUR_MS);
        links.extend(grabbed("bb", 2, 5 * HOUR_MS));

        let targets = plan(&torrents, &links, ReapConfig::default(), NOW_MS);
        assert_eq!(targets[0].reason, "reaped: error (download error)");
        assert_eq!(targets[1].reason, "reaped: missingFiles (download error)");
    }

    #[test]
    fn a_torrent_that_is_moving_is_never_reaped_however_slowly() {
        let torrents = [
            torrent("aa", "downloading", 30 * HOUR_MS),
            torrent("bb", "forcedDL", 30 * HOUR_MS),
            torrent("cc", "uploading", 30 * HOUR_MS),
            // stalledUP is a finished torrent nobody is pulling from, not a failure.
            torrent("dd", "stalledUP", 30 * HOUR_MS),
        ];
        let mut links = grabbed("aa", 1, 30 * HOUR_MS);
        for (hash, id) in [("bb", 2), ("cc", 3), ("dd", 4)] {
            links.extend(grabbed(hash, id, 30 * HOUR_MS));
        }

        assert!(plan(&torrents, &links, ReapConfig::default(), NOW_MS).is_empty());
    }

    #[test]
    fn a_stalled_download_with_no_grabbed_item_behind_it_is_left_alone() {
        // Someone's own torrent, or one whose item already imported. Deleting it would be the
        // reaper reaching outside what the automation grabbed.
        let torrents = [torrent("aa", "stalledDL", 30 * HOUR_MS)];
        assert!(plan(&torrents, &HashMap::new(), ReapConfig::default(), NOW_MS).is_empty());
    }

    #[test]
    fn the_stall_clock_starts_at_the_later_of_the_grab_and_the_add() {
        // Added a week ago, re-grabbed a minute ago: the fresh grab is what counts, so this is not
        // a stall yet.
        let torrents = [torrent("aa", "stalledDL", 7 * 24 * HOUR_MS)];
        assert!(plan(
            &torrents,
            &grabbed("aa", 42, 60_000),
            ReapConfig::default(),
            NOW_MS
        )
        .is_empty());

        // Grabbed a week ago but only added to the client a minute ago: same rule, other way round.
        let torrents = [torrent("aa", "stalledDL", 60_000)];
        assert!(plan(
            &torrents,
            &grabbed("aa", 42, 7 * 24 * HOUR_MS),
            ReapConfig::default(),
            NOW_MS
        )
        .is_empty());
    }

    #[test]
    fn hashes_match_case_insensitively() {
        // The client reports upper-case hashes; grab_history stores whatever the indexer gave.
        let torrents = [torrent("AABBCC", "stalledDL", 5 * HOUR_MS)];
        let targets = plan(
            &torrents,
            &grabbed("aabbcc", 42, 5 * HOUR_MS),
            ReapConfig::default(),
            NOW_MS,
        );
        assert_eq!(targets[0].item_id, Some(42));
        // The hash is passed on exactly as the client gave it, since that is what the delete needs.
        assert_eq!(targets[0].hash, "AABBCC");
    }

    #[test]
    fn a_name_cannot_forge_a_log_line() {
        let mut forged = torrent("aa", "metaDL", 2 * HOUR_MS);
        forged.name = "Movie\n[reaper] item 1 reset".to_string();
        let targets = plan(&[forged], &HashMap::new(), ReapConfig::default(), NOW_MS);
        assert_eq!(targets[0].name, "Movie [reaper] item 1 reset");
    }

    #[test]
    fn the_thresholds_are_the_ones_it_was_given() {
        let config = ReapConfig {
            metadata_minutes: 5,
            stall_minutes: 10,
            max_grab_attempts: 3,
        };
        let torrents = [
            torrent("aa", "metaDL", 6 * 60_000),
            torrent("bb", "stalledDL", 11 * 60_000),
        ];
        let mut links = grabbed("bb", 7, 11 * 60_000);
        links.extend(grabbed("aa", 6, 6 * 60_000));

        assert_eq!(plan(&torrents, &links, config, NOW_MS).len(), 2);
        assert!(
            plan(&torrents, &links, ReapConfig::default(), NOW_MS).is_empty(),
            "the same torrents are young against the default thresholds"
        );
    }
}
