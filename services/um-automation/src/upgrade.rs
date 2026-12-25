//! Upgrade-until-cutoff: replacing a copy that is worse than the profile asked for.
//!
//! Ported from `app/src/lib/automation/upgrade.ts`. Once an item has imported, a profile with
//! `upgrade_allowed` keeps looking for a better release until the copy on disk reaches the cutoff.
//! At the cutoff it is good enough and left alone — with one exception, a PROPER or REPACK, which
//! is the same quality done right and replaces an at-cutoff copy too.
//!
//! **Movies only, deliberately.** A movie is one file, so a replacement is a clean swap: the
//! library keys on `file_path`, so the upgrade's file is a distinct row and the old row and file can
//! go without touching it. A season pack overlaps the episodes already on disk in ways that cannot
//! be resolved by comparing paths, so TV upgrades are out of scope here as they are on the old app.
//!
//! **Two phases, and the order is the whole safety story.** [`plan`] decides what to grab and the
//! caller records a `pending_upgrades` row; nothing is deleted. [`complete`] runs later, and only
//! once a *new* library path has appeared for the title does it delete the old torrent and the old
//! file. An upgrade that never downloads therefore costs disk space, never the copy the user had.
//!
//! The comparison is two-keyed throughout: quality tier weight first, then custom-format score. A
//! same-tier release with a better format score (HDR, a better group, a proper) is an upgrade; a
//! lower tier never is, whatever it scores.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tracing::{info, warn};
use um_clients::indexer::{IndexerService, SearchParams};
use um_db::{queries, writes, SqlitePool};
use um_rank::grabber::{parse_conditions, ProfileScoring};
use um_rank::{evaluate_gates, filter_by_scope, ScopeItem};
use um_rank::{find_best_release, revision_level, score_with_profile, Candidate, TierTable};

use crate::client::TorrentPurger;
use um_grab::context::{blocklist, gate_config, tier_table, ProfileContext};
use um_jobs::sanitize;

/// A PROPER surfaces within days of the release it fixes. Past this, an at-cutoff copy stops being
/// searched at all — otherwise every finished movie in the library would hit the indexers on every
/// scan, forever. Below-cutoff upgrades have no such window: they are still wrong.
const PROPER_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// An upgrade that has been "downloading" for this long is given up on, and the old copy kept.
const PENDING_UPGRADE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// How many items one scan looks at. A library of thousands must not put a search per title
/// through the indexers in a single tick; the rest are picked up on the next one, and the rotation
/// is fair because the least recently scanned go first.
const DEFAULT_SCAN_LIMIT: i64 = 25;

/// Where a release sits on the two axes an upgrade is judged on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QualitySnapshot {
    pub tier_weight: i64,
    pub format_score: i64,
}

/// Score a release title against a profile.
pub fn snapshot_for(
    title: &str,
    formats: &[um_rank::ProfileFormat],
    tiers: &TierTable,
    size_bytes: Option<u64>,
) -> QualitySnapshot {
    let scored = score_with_profile(title, formats, tiers, size_bytes);
    QualitySnapshot {
        tier_weight: scored.quality_tier_weight,
        format_score: scored.total_score,
    }
}

/// Whether the current copy is already as good as the profile asked for.
///
/// Tier weight decides it outright; only at an equal tier does the format score break the tie.
pub fn meets_cutoff(current: QualitySnapshot, cutoff: QualitySnapshot) -> bool {
    match current.tier_weight.cmp(&cutoff.tier_weight) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Equal => current.format_score >= cutoff.format_score,
        std::cmp::Ordering::Less => false,
    }
}

/// Whether a candidate is strictly better than what is on disk. Ties are not upgrades: re-grabbing
/// an equal release costs a download and changes nothing.
pub fn is_upgrade(candidate: QualitySnapshot, current: QualitySnapshot) -> bool {
    match candidate.tier_weight.cmp(&current.tier_weight) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Equal => candidate.format_score > current.format_score,
        std::cmp::Ordering::Less => false,
    }
}

/// Why an item was looked at and left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeSkip {
    /// The profile does not allow upgrades.
    NotAllowed,
    /// Already at or above the cutoff, and too old for a proper to be worth waiting for.
    GoodEnough,
    /// Searched, but nothing came back that beats what is on disk.
    NothingBetter,
    /// Candidates qualified, but auto-pick would take none of them — every one is dead.
    NoneGrabbable,
}

/// Everything the decision needs that would otherwise be a query.
pub struct UpgradeInputs<'a> {
    /// The release title of the copy currently on disk.
    pub current_title: &'a str,
    /// When it was grabbed, in unix milliseconds. Bounds the proper window.
    pub grabbed_at: i64,
    pub now_ms: i64,
    pub upgrade_allowed: bool,
    pub cutoff: QualitySnapshot,
    pub profile_conditions: &'a str,
    pub formats: &'a [um_rank::ProfileFormat],
    pub tiers: &'a TierTable,
    pub language: &'a str,
    pub audio_mode: &'a str,
}

/// What the scan concluded for one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradePlan {
    /// Index into the candidate pool of the release to grab.
    pub best: Option<usize>,
    pub skip: Option<UpgradeSkip>,
    /// Where the current copy sits, for the record the caller writes.
    pub current: QualitySnapshot,
}

/// Decide whether to upgrade this item, and to what. Pure: no clock, no database, no indexers.
///
/// `candidates` are expected to be scope-filtered and gate-passing already, exactly as the grab loop
/// hands them over — this is the layer that asks "is it *better*", not "is it allowed".
pub fn plan(inputs: &UpgradeInputs<'_>, candidates: &[Candidate<'_>]) -> UpgradePlan {
    let current = snapshot_for(inputs.current_title, inputs.formats, inputs.tiers, None);
    let skip = |skip| UpgradePlan {
        best: None,
        skip: Some(skip),
        current,
    };

    if !inputs.upgrade_allowed {
        return skip(UpgradeSkip::NotAllowed);
    }

    let good_enough = meets_cutoff(current, inputs.cutoff);
    // A copy grabbed long ago has had every proper it is going to get.
    let proper_eligible = inputs.now_ms - inputs.grabbed_at <= PROPER_WINDOW_MS;
    if good_enough && !proper_eligible {
        return skip(UpgradeSkip::GoodEnough);
    }

    let current_revision = revision_level(inputs.current_title);
    let qualifying: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            let scored = snapshot_for(
                candidate.title,
                inputs.formats,
                inputs.tiers,
                Some(candidate.size),
            );
            // A proper swap is allowed to be an equal-tier sideways move, because the point of it
            // is that the encode was broken rather than that it was low quality.
            let proper_upgrade = proper_eligible
                && scored.tier_weight >= current.tier_weight
                && revision_level(candidate.title) > current_revision;
            if good_enough {
                proper_upgrade
            } else {
                proper_upgrade || is_upgrade(scored, current)
            }
        })
        .map(|(index, _)| index)
        .collect();

    if qualifying.is_empty() {
        return skip(UpgradeSkip::NothingBetter);
    }

    // Auto-pick among what qualifies, on the same ranking the grab loop uses: the best upgrade
    // nobody is seeding is not an upgrade.
    let pool: Vec<Candidate<'_>> = qualifying.iter().map(|index| candidates[*index]).collect();
    let conditions = parse_conditions(inputs.profile_conditions);
    let picked = find_best_release(
        &pool,
        &conditions,
        ProfileScoring {
            formats: inputs.formats,
            tiers: inputs.tiers,
        },
        inputs.language,
        None,
        inputs.audio_mode,
        Some(um_rank::MediaType::Movie),
    );

    match picked {
        Some(index) => UpgradePlan {
            best: Some(qualifying[index]),
            skip: None,
            current,
        },
        None => skip(UpgradeSkip::NoneGrabbable),
    }
}

/// Finish the upgrades whose replacement has landed, returning how many were completed.
///
/// The rule this enforces is one sentence long and worth stating on its own: **an old file is only
/// ever deleted after a new one has been confirmed present.** Everything else here is bookkeeping
/// around that.
///
/// A row whose item never came back to `imported` is left alone until it passes the TTL, at which
/// point it is marked failed and the old copy is kept. Nothing about a failed upgrade destroys what
/// the user already had.
pub async fn complete(
    pool: &SqlitePool,
    client: &dyn TorrentPurger,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let pending = queries::pending_upgrades::pending(pool).await?;
    let mut completed = 0;

    for row in pending {
        // A malformed paths column means "no old paths recorded", which is the safe reading: it
        // deletes nothing rather than guessing at filenames.
        let old_paths: Vec<String> = serde_json::from_str(&row.old_file_paths).unwrap_or_default();

        let status = queries::monitored_items::by_id(pool, row.item_id)
            .await?
            .map(|item| item.status);
        if status.as_deref() != Some("imported") {
            if now_ms - row.created_at > PENDING_UPGRADE_TTL_MS {
                writes::pending_upgrades::finish(pool, row.id, "failed", now_ms).await?;
                warn!(
                    upgrade_id = row.id,
                    item_id = row.item_id,
                    "upgrade never imported; giving up and keeping the old copy"
                );
            }
            continue;
        }

        let current_paths = queries::media::movie_file_paths(pool, row.tmdb_id).await?;
        let old_set: HashSet<&str> = old_paths.iter().map(String::as_str).collect();
        // On disk as well as in the library: a row can outlive its file.
        let new_paths: Vec<&String> = current_paths
            .iter()
            .filter(|path| !old_set.contains(path.as_str()) && Path::new(path).is_file())
            .collect();
        let old_hash = row.old_info_hash.as_deref().filter(|hash| !hash.is_empty());

        if new_paths.is_empty() {
            // Either the replacement overwrote the old file under the same name, or the library
            // has not matched the new file to this title yet: a scan adds the row, and the nightly
            // enrichment gives it its TMDB id. Only the first is finished. The reference took both
            // for the first and deleted the old torrent with its files.
            if !old_paths
                .iter()
                .any(|path| written_since(path, row.created_at))
            {
                if now_ms - row.created_at > PENDING_UPGRADE_TTL_MS {
                    writes::pending_upgrades::finish(pool, row.id, "failed", now_ms).await?;
                    warn!(
                        upgrade_id = row.id,
                        item_id = row.item_id,
                        "no replacement ever appeared in the library; keeping the old copy"
                    );
                }
                continue;
            }
            // The old torrent is seeding a file that is now the replacement's, so it goes and the
            // file stays.
            if let Some(hash) = old_hash {
                if let Err(err) = client.delete_torrent_only(hash).await {
                    warn!(hash = %hash, error = %err, "could not remove the superseded torrent");
                }
            }
            writes::pending_upgrades::finish(pool, row.id, "completed", now_ms).await?;
            completed += 1;
            continue;
        }

        // With no old paths on record nothing is known to be replaced, the torrent's files
        // included.
        if let Some(hash) = old_hash.filter(|_| !old_paths.is_empty()) {
            match may_delete_old_torrent(pool, client, row.item_id, hash, &old_set).await {
                Ok(true) => delete_old_torrent(client, hash).await,
                Ok(false) => info!(
                    item_id = row.item_id,
                    hash = %hash,
                    "kept the old torrent; it holds more than the replaced film"
                ),
                Err(err) => {
                    warn!(item_id = row.item_id, error = %err, "cannot tell what the old torrent holds; finishing the upgrade later");
                    continue;
                }
            }
        }
        let replacement = queries::media::items_at_path(pool, new_paths[0])
            .await?
            .into_iter()
            .next();
        for path in &old_paths {
            // Only a path the library still lists and the new release did not claim. Defensive:
            // both conditions should already hold, and the cost of being wrong is a deleted file.
            if current_paths.contains(path) && !new_paths.contains(&path) {
                if let Err(err) = remove_file(path) {
                    // Still there, so still in the library.
                    warn!(path = %path, error = %err, "could not delete the superseded file");
                    continue;
                }
            }
            for stale in queries::media::items_at_path(pool, path).await? {
                // How far everyone had got in the film is not the old file's to take with it.
                if let Some(new) = &replacement {
                    writes::media::carry_over(pool, &stale, new, false).await?;
                }
                writes::media::forget_item(pool, &stale).await?;
            }
        }

        writes::pending_upgrades::finish(pool, row.id, "completed", now_ms).await?;
        info!(
            upgrade_id = row.id,
            item_id = row.item_id,
            removed = old_paths.len(),
            "upgrade complete"
        );
        completed += 1;
    }

    Ok(completed)
}

/// Whether this item is waiting for an upgrade that is not in the library yet.
///
/// The copy an upgrade replaces is still in the library while the replacement downloads, so "the
/// library has this title" says nothing about the replacement. Whoever imports an item on that
/// evidence asks this first, or the completion pass is told of an import that never happened.
pub async fn replacement_outstanding(pool: &SqlitePool, item_id: i64) -> anyhow::Result<bool> {
    if !queries::pending_upgrades::is_in_flight(pool, item_id).await? {
        return Ok(false);
    }
    for row in queries::pending_upgrades::pending(pool).await? {
        if row.item_id != item_id {
            continue;
        }
        let old_paths: Vec<String> = serde_json::from_str(&row.old_file_paths).unwrap_or_default();
        // With no old paths on record there is nothing to tell the two copies apart by.
        let landed = !old_paths.is_empty()
            && queries::media::movie_file_paths(pool, row.tmdb_id)
                .await?
                .iter()
                .any(|path| !old_paths.contains(path));
        return Ok(!landed);
    }
    Ok(false)
}

/// Whether the file at a path was written after a moment, in unix milliseconds.
fn written_since(path: &str, since_ms: i64) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .is_some_and(|at| at.as_millis() as i64 > since_ms)
}

/// Whether the old torrent holds nothing but what is being replaced. A pack can hold other films in
/// the library, or be what another item was filled from, and deleting it would delete those.
async fn may_delete_old_torrent(
    pool: &SqlitePool,
    client: &dyn TorrentPurger,
    item_id: i64,
    hash: &str,
    old_paths: &HashSet<&str>,
) -> anyhow::Result<bool> {
    if queries::grab_history::held_by_another(pool, item_id, hash).await? {
        return Ok(false);
    }
    let torrents = client.list_torrents().await?;
    let Some(torrent) = torrents
        .iter()
        .find(|torrent| torrent.hash.eq_ignore_ascii_case(hash))
    else {
        return Ok(true);
    };
    let others: Vec<PathBuf> = queries::media::file_paths(pool)
        .await?
        .into_iter()
        .filter(|(_, path)| !old_paths.contains(path.as_str()))
        .map(|(_, path)| PathBuf::from(path))
        .collect();
    Ok(!um_storage::content_holds_any(
        &torrent.content_path,
        &torrent.save_path,
        &torrent.name,
        &others,
    ))
}

/// Best-effort, with files: the old release is being replaced, so its data goes with it. A client
/// that refuses is logged and the rest of the completion still runs — a torrent left seeding is
/// tidier to fix than a half-finished upgrade.
async fn delete_old_torrent(client: &dyn TorrentPurger, hash: &str) {
    if let Err(err) = client.delete_torrent_and_files(hash).await {
        warn!(hash = %hash, error = %err, "could not delete the superseded torrent");
    }
}

/// Delete a file, treating "it was already gone" as success — the library row still needs clearing.
fn remove_file(path: &str) -> std::io::Result<()> {
    match std::fs::remove_file(Path::new(path)) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Look for a better release for the movies whose profile allows one, grabbing what it finds.
///
/// Returns how many upgrades were grabbed. Each one leaves a `pending_upgrades` row; [`complete`]
/// does the replacement once the new file lands, and nothing on disk is touched here.
///
/// Every item looked at has its scan cursor moved, including the ones nothing came of, so the
/// rotation keeps turning instead of stalling on whichever title is unlucky.
pub async fn scan(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let items = queries::monitored_items::due_for_upgrade_scan(pool, DEFAULT_SCAN_LIMIT).await?;
    Ok(scan_items(pool, indexer, client, items, now_ms)
        .await?
        .upgraded)
}

/// What one upgrade scan did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct ScanCounts {
    /// Items looked at.
    pub scanned: u64,
    /// Upgrades grabbed.
    pub upgraded: u64,
    /// Items nothing came of.
    pub skipped: u64,
}

/// Scan one imported movie on demand, as the admin page's per-item button does. An item that is
/// not an imported movie is not scanned at all (`scanned: 0`), as in the reference.
pub async fn scan_item(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    item_id: i64,
    now_ms: i64,
) -> anyhow::Result<ScanCounts> {
    let item = queries::monitored_items::by_id(pool, item_id)
        .await?
        .filter(|item| item.r#type == "movie" && item.status == "imported");
    scan_items(pool, indexer, client, item.into_iter().collect(), now_ms).await
}

/// Scan the batch the scheduler would, and say how it went: the admin page's "scan now".
pub async fn scan_due(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    now_ms: i64,
) -> anyhow::Result<ScanCounts> {
    let items = queries::monitored_items::due_for_upgrade_scan(pool, DEFAULT_SCAN_LIMIT).await?;
    scan_items(pool, indexer, client, items, now_ms).await
}

async fn scan_items(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    items: Vec<um_models::MonitoredItem>,
    now_ms: i64,
) -> anyhow::Result<ScanCounts> {
    let mut counts = ScanCounts {
        scanned: items.len() as u64,
        ..ScanCounts::default()
    };
    if items.is_empty() {
        return Ok(counts);
    }

    let tiers = tier_table(pool).await?;
    let blocked = blocklist(pool).await?;
    let gates = gate_config(pool, um_rank::MediaType::Movie).await?;

    for item in items {
        writes::monitored_items::touch_upgrade_scan(pool, item.id, now_ms).await?;
        match scan_one(
            pool, indexer, client, &item, &tiers, &blocked, gates, now_ms,
        )
        .await
        {
            Ok(true) => counts.upgraded += 1,
            Ok(false) => counts.skipped += 1,
            // Per item: one title whose search failed must not end the scan for the rest.
            Err(err) => {
                counts.skipped += 1;
                warn!(
                    item_id = item.id,
                    title = %sanitize(&item.title),
                    error = %err,
                    "upgrade scan failed for this item"
                )
            }
        }
    }
    Ok(counts)
}

#[allow(clippy::too_many_arguments)]
async fn scan_one(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn um_clients::download::DownloadClient,
    item: &um_models::MonitoredItem,
    tiers: &TierTable,
    blocked: &HashSet<String>,
    gates: um_rank::GateConfig,
    now_ms: i64,
) -> anyhow::Result<bool> {
    // Two upgrades in flight for one movie means two torrents and two sets of recorded old paths,
    // and whichever finishes second finds its record already closed.
    if queries::pending_upgrades::is_in_flight(pool, item.id).await? {
        return Ok(false);
    }

    let profile = queries::quality::profile_by_id(pool, item.quality_profile_id).await?;
    let Some(profile) = profile.filter(|profile| profile.upgrade_allowed != 0) else {
        return Ok(false);
    };
    // Imported with no grab recorded: there is nothing to compare a candidate against.
    let Some(current) = queries::grab_history::latest_live_for_item(pool, item.id).await? else {
        return Ok(false);
    };
    let Some(tmdb_id) = item.tmdb_id else {
        return Ok(false);
    };

    let cutoff_weight = match profile.cutoff_quality_id {
        Some(tier_id) => queries::quality::tier_weight(pool, tier_id)
            .await?
            .unwrap_or(0),
        None => 0,
    };
    let context = ProfileContext::load(pool, item.quality_profile_id).await?;
    let inputs = UpgradeInputs {
        current_title: &current.release_title,
        grabbed_at: current.grabbed_at,
        now_ms,
        upgrade_allowed: true,
        cutoff: QualitySnapshot {
            tier_weight: cutoff_weight,
            format_score: profile.cutoff_format_score,
        },
        profile_conditions: &context.conditions,
        formats: &context.formats,
        tiers,
        language: &item.language,
        audio_mode: &item.audio_mode,
    };

    // Cheap checks first: an at-cutoff copy past its proper window needs no search at all, and this
    // runs against every imported movie in the library.
    if plan(&inputs, &[]).skip == Some(UpgradeSkip::GoodEnough) {
        return Ok(false);
    }

    // Snapshot what is on disk *before* grabbing. After the replacement imports, the library rows
    // this names are the only record of what it replaced.
    //
    // No copy means the film was deleted, and an upgrade would download it again. More than one
    // means nothing says which of them the recorded grab is, and finishing would delete them all.
    let old_paths = queries::media::movie_file_paths(pool, tmdb_id).await?;
    if old_paths.len() != 1 {
        return Ok(false);
    }

    let scope = ScopeItem {
        media_type: &item.r#type,
        title: &item.title,
        year: item.year.map(|year| year as i32),
        scope_type: item.scope_type.as_deref(),
        scope_seasons: item.scope_seasons.as_deref(),
        scope_episodes: item.scope_episodes.as_deref(),
    };
    let (query, cats) = um_rank::grabber::build_search_params(&scope);
    let results = indexer
        .search(&SearchParams {
            q: Some(query),
            cats: Some(cats),
            ..SearchParams::default()
        })
        .await?;
    let results =
        um_grab::search::keep_named(results, &item.title, item.alternative_titles.as_deref());
    if results.is_empty() {
        return Ok(false);
    }

    // The same two filters the grab loop applies before anything is ranked: this release has to be
    // the film we are holding, and it has to pass the hard gates.
    let candidates: Vec<um_rank::Candidate<'_>> = results
        .iter()
        .map(|result| um_rank::Candidate {
            title: &result.title,
            info_hash: &result.info_hash,
            size: result.size,
            seeders: result.seeders,
        })
        .collect();
    let Some(in_scope) = filter_by_scope(&candidates, &scope) else {
        return Ok(false);
    };
    let eligible: Vec<usize> = in_scope
        .into_iter()
        .filter(|&index| evaluate_gates(&candidates[index], gates, blocked).is_empty())
        // The same torrent under another name is not an upgrade: finishing it would delete it.
        .filter(|&index| {
            candidates[index].info_hash.is_empty()
                || !candidates[index]
                    .info_hash
                    .eq_ignore_ascii_case(&current.info_hash)
        })
        .collect();
    let pool_view: Vec<um_rank::Candidate<'_>> =
        eligible.iter().map(|&index| candidates[index]).collect();

    let decision = plan(&inputs, &pool_view);
    let Some(local) = decision.best else {
        return Ok(false);
    };
    let release = &results[eligible[local]];

    um_grab::commit(pool, client, item, release, now_ms).await?;
    let info_hash = um_clients::indexer::infohash::resolve_info_hash(
        Some(&release.info_hash),
        &release.magnet_url,
        &release.guid,
    );
    writes::pending_upgrades::open(
        pool,
        item.id,
        tmdb_id,
        "movie",
        Some(current.info_hash.as_str()).filter(|hash| !hash.is_empty()),
        &serde_json::to_string(&old_paths)?,
        packed_score(decision.current),
        &info_hash,
        &release.title,
        now_ms,
    )
    .await?;

    info!(
        item_id = item.id,
        title = %sanitize(&item.title),
        replacing = old_paths.len(),
        release = %sanitize(&release.title),
        "grabbing an upgrade"
    );
    Ok(true)
}

/// The old copy's quality as one number, for the record only.
///
/// Nothing reads it back for a decision — the comparison is redone from the release name — so the
/// packing only has to be stable and readable in a log.
fn packed_score(snapshot: QualitySnapshot) -> i64 {
    snapshot.tier_weight * 100_000 + snapshot.format_score
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-08-21T12:00:00Z in milliseconds.
    const NOW_MS: i64 = 1_787_400_000_000;
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;

    /// The seeded ladder, cut down to the rungs these tests move between.
    fn tiers() -> TierTable {
        TierTable::from_rows([
            ("WEBDL-720p".to_string(), 8, 8),
            ("WEBDL-1080p".to_string(), 13, 12),
            ("Bluray-1080p".to_string(), 14, 13),
            ("Bluray-2160p".to_string(), 18, 17),
        ])
    }

    /// One custom format worth 25, matching HDR releases.
    fn formats() -> Vec<um_rank::ProfileFormat> {
        vec![um_rank::ProfileFormat {
            format_id: 1,
            name: "HDR".to_string(),
            specs: r#"[{"type":"flag","value":"hdr"}]"#.to_string(),
            score: 25,
        }]
    }

    fn inputs<'a>(
        current_title: &'a str,
        cutoff: QualitySnapshot,
        formats: &'a [um_rank::ProfileFormat],
        tiers: &'a TierTable,
    ) -> UpgradeInputs<'a> {
        UpgradeInputs {
            current_title,
            grabbed_at: NOW_MS - DAY_MS,
            now_ms: NOW_MS,
            upgrade_allowed: true,
            cutoff,
            profile_conditions: "[]",
            formats,
            tiers,
            language: "any",
            audio_mode: "any",
        }
    }

    fn candidate(title: &str) -> Candidate<'_> {
        Candidate {
            title,
            info_hash: "aabbcc",
            size: 8_000_000_000,
            seeders: 40,
        }
    }

    /// Bluray-1080p, the cutoff most of these run against.
    fn bluray_cutoff() -> QualitySnapshot {
        QualitySnapshot {
            tier_weight: 13,
            format_score: 0,
        }
    }

    #[test]
    fn a_better_tier_is_an_upgrade_and_a_worse_one_never_is() {
        let webdl = QualitySnapshot {
            tier_weight: 12,
            format_score: 0,
        };
        let bluray = QualitySnapshot {
            tier_weight: 13,
            format_score: 0,
        };
        assert!(is_upgrade(bluray, webdl));
        assert!(!is_upgrade(webdl, bluray));
        // Even loaded with formats: a lower tier is not an upgrade at any score.
        assert!(!is_upgrade(
            QualitySnapshot {
                tier_weight: 12,
                format_score: 900
            },
            bluray
        ));
    }

    #[test]
    fn at_the_same_tier_the_format_score_decides_and_a_tie_is_not_an_upgrade() {
        let plain = QualitySnapshot {
            tier_weight: 13,
            format_score: 0,
        };
        let hdr = QualitySnapshot {
            tier_weight: 13,
            format_score: 25,
        };
        assert!(is_upgrade(hdr, plain));
        assert!(
            !is_upgrade(plain, plain),
            "re-grabbing an equal is not a gain"
        );
    }

    #[test]
    fn the_cutoff_is_met_at_the_line_not_only_above_it() {
        let cutoff = QualitySnapshot {
            tier_weight: 13,
            format_score: 25,
        };
        assert!(meets_cutoff(cutoff, cutoff));
        assert!(meets_cutoff(
            QualitySnapshot {
                tier_weight: 14,
                format_score: 0
            },
            cutoff,
        ));
        assert!(!meets_cutoff(
            QualitySnapshot {
                tier_weight: 13,
                format_score: 24
            },
            cutoff,
        ));
    }

    #[test]
    fn a_below_cutoff_copy_is_upgraded_to_the_best_qualifying_release() {
        let (formats, tiers) = (formats(), tiers());
        let candidates = [
            // The same 720p copy that is already on disk.
            candidate("Arrival.2016.720p.WEB-DL.x264"),
            candidate("Arrival.2016.1080p.BluRay.x264"),
            candidate("Arrival.2016.1080p.WEB-DL.x264"),
        ];

        let plan = plan(
            &inputs(
                "Arrival.2016.720p.WEB-DL.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &candidates,
        );

        assert_eq!(plan.best, Some(1), "the Bluray, not the WEB-DL");
        assert_eq!(plan.skip, None);
        assert_eq!(plan.current.tier_weight, 8);
    }

    #[test]
    fn a_release_at_the_same_tier_is_not_grabbed_again() {
        let (formats, tiers) = (formats(), tiers());
        let candidates = [candidate("Arrival.2016.1080p.WEB-DL.h264-OTHER")];

        let plan = plan(
            &inputs(
                "Arrival.2016.1080p.WEB-DL.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &candidates,
        );
        assert_eq!(plan.skip, Some(UpgradeSkip::NothingBetter));
        assert_eq!(plan.best, None);
    }

    #[test]
    fn a_format_bump_at_the_same_tier_is_an_upgrade() {
        let (formats, tiers) = (formats(), tiers());
        // Same tier, but the profile pays 25 for HDR, so this is worth the download.
        let candidates = [candidate("Arrival.2016.1080p.WEB-DL.HDR.x265")];

        let plan = plan(
            &inputs(
                "Arrival.2016.1080p.WEB-DL.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &candidates,
        );
        assert_eq!(plan.best, Some(0));
    }

    #[test]
    fn a_copy_that_meets_the_cutoff_is_left_alone() {
        let (formats, tiers) = (formats(), tiers());
        let candidates = [candidate("Arrival.2016.2160p.BluRay.x265")];

        // At cutoff and grabbed six months ago: past the proper window, nothing to do. A 2160p
        // release is available and is *not* taken — the cutoff is what the user asked for.
        let mut inputs = inputs(
            "Arrival.2016.1080p.BluRay.x264",
            bluray_cutoff(),
            &formats,
            &tiers,
        );
        inputs.grabbed_at = NOW_MS - 180 * DAY_MS;

        let plan = plan(&inputs, &candidates);
        assert_eq!(plan.skip, Some(UpgradeSkip::GoodEnough));
    }

    #[test]
    fn a_proper_replaces_an_at_cutoff_copy_inside_the_window() {
        let (formats, tiers) = (formats(), tiers());
        let candidates = [
            // A better tier, which an at-cutoff item does not want.
            candidate("Arrival.2016.2160p.BluRay.x265"),
            // The same release, done right.
            candidate("Arrival.2016.PROPER.1080p.BluRay.x264"),
        ];

        let plan = plan(
            &inputs(
                "Arrival.2016.1080p.BluRay.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &candidates,
        );
        assert_eq!(plan.best, Some(1), "the proper, not the bigger tier");
    }

    #[test]
    fn a_proper_is_no_longer_wanted_once_the_window_has_passed() {
        let (formats, tiers) = (formats(), tiers());
        let candidates = [candidate("Arrival.2016.PROPER.1080p.BluRay.x264")];
        let mut inputs = inputs(
            "Arrival.2016.1080p.BluRay.x264",
            bluray_cutoff(),
            &formats,
            &tiers,
        );
        inputs.grabbed_at = NOW_MS - 31 * DAY_MS;

        assert_eq!(
            plan(&inputs, &candidates).skip,
            Some(UpgradeSkip::GoodEnough)
        );
    }

    #[test]
    fn a_proper_of_a_worse_tier_is_not_a_proper_upgrade() {
        let (formats, tiers) = (formats(), tiers());
        // A PROPER of a lower-quality release is not the same file done right.
        let candidates = [candidate("Arrival.2016.PROPER.1080p.WEB-DL.x264")];

        let plan = plan(
            &inputs(
                "Arrival.2016.1080p.BluRay.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &candidates,
        );
        assert_eq!(plan.skip, Some(UpgradeSkip::NothingBetter));
    }

    #[test]
    fn a_second_proper_still_counts_when_the_copy_is_already_a_proper() {
        let (formats, tiers) = (formats(), tiers());
        let candidates = [
            candidate("Arrival.2016.PROPER.1080p.BluRay.x264"),
            candidate("Arrival.2016.PROPER2.1080p.BluRay.x264"),
        ];

        let plan = plan(
            &inputs(
                "Arrival.2016.PROPER.1080p.BluRay.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &candidates,
        );
        assert_eq!(
            plan.best,
            Some(1),
            "only a higher revision is a step forward"
        );
    }

    #[test]
    fn a_profile_that_does_not_allow_upgrades_never_searches() {
        let (formats, tiers) = (formats(), tiers());
        let candidates = [candidate("Arrival.2016.2160p.BluRay.x265")];
        let mut inputs = inputs(
            "Arrival.2016.1080p.WEB-DL.x264",
            bluray_cutoff(),
            &formats,
            &tiers,
        );
        inputs.upgrade_allowed = false;

        assert_eq!(
            plan(&inputs, &candidates).skip,
            Some(UpgradeSkip::NotAllowed)
        );
    }

    #[test]
    fn a_dead_upgrade_is_not_an_upgrade() {
        let (formats, tiers) = (formats(), tiers());
        let dead = Candidate {
            seeders: 0,
            ..candidate("Arrival.2016.1080p.BluRay.x264")
        };

        let plan = plan(
            &inputs(
                "Arrival.2016.1080p.WEB-DL.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &[dead],
        );
        assert_eq!(plan.skip, Some(UpgradeSkip::NoneGrabbable));
    }

    #[test]
    fn an_empty_search_is_nothing_better_rather_than_an_error() {
        let (formats, tiers) = (formats(), tiers());
        let plan = plan(
            &inputs(
                "Arrival.2016.1080p.WEB-DL.x264",
                bluray_cutoff(),
                &formats,
                &tiers,
            ),
            &[],
        );
        assert_eq!(plan.skip, Some(UpgradeSkip::NothingBetter));
    }
}
