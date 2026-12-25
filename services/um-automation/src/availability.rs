//! The availability sweep: noticing that a grabbed release has landed in the library.
//!
//! Ported from `app/src/lib/automation/availability.ts`. Every half hour it asks two questions, in
//! this order because the second depends on the first:
//!
//! 1. **Has the download finished?** A torrent that has moved into one of the upload states has
//!    written everything it is going to, so `download_completed_at` is stamped on the item behind
//!    it. That is the clock the auto-delete window runs from — not the time the library scan
//!    happened to notice, which can be half an hour later or, after an outage, much more.
//! 2. **Has the media scanner picked it up?** If a `media_items` row now matches the item's TMDB
//!    id, the item is `imported`, every approved request for that title becomes `available`, and
//!    the people who asked get told.
//!
//! Two things this is careful about. The match is on TMDB id, so an item without one can never be
//! confirmed — it stays `grabbed` rather than being guessed at. And notifications are collected
//! before the status update and sent after the sweep, so a webhook nobody is answering cannot hold
//! a database write open.

use std::collections::HashSet;

use tracing::{info, warn};
use um_clients::notify::MediaAvailable;
use um_db::{queries, writes, SqlitePool};

use crate::client::TorrentLister;
use crate::notify::NotifySink;

/// A quick request's copy is deleted this long after the download finished.
pub(crate) const AUTO_DELETE_MS: i64 = 48 * 60 * 60 * 1000;

/// The client states that mean "downloaded, now seeding".
///
/// All of them are upload-side, and the raw strings are needed rather than the normalised
/// [`um_clients::download::TorrentState`]: that maps `stalledUP` and `stalledDL` onto one value, so
/// a finished torrent nobody is pulling from would be indistinguishable from a dead download.
const SEEDING_STATES: [&str; 7] = [
    "uploading",
    "stalledUP",
    "queuedUP",
    "forcedUP",
    "pausedUP",
    "checkingUP",
    // v5 renamed pausedUP.
    "stoppedUP",
];

/// Whether a raw client state means the download is done.
pub fn is_seeding(state: &str) -> bool {
    SEEDING_STATES.contains(&state)
}

/// Stamp `download_completed_at` on every item whose torrent has finished.
///
/// Returns how many items were stamped by this pass — an item already stamped is not counted again,
/// because the write is guarded on the column still being NULL.
///
/// A download client that cannot be reached stamps nothing and is not an error: the sweep runs
/// again in half an hour, and the timestamps it would have written are only ever read later.
pub async fn mark_completed_downloads(
    pool: &SqlitePool,
    client: &dyn TorrentLister,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let pending = queries::grab_history::awaiting_completion(pool).await?;
    if pending.is_empty() {
        return Ok(0);
    }

    let torrents = match client.list_torrents().await {
        Ok(torrents) => torrents,
        Err(err) => {
            warn!(error = %err, "download client unavailable; no completions recorded this sweep");
            return Ok(0);
        }
    };
    let seeding: HashSet<String> = torrents
        .iter()
        .filter(|torrent| is_seeding(&torrent.state))
        .map(|torrent| torrent.hash.to_lowercase())
        .collect();

    let mut stamped = 0;
    for link in pending {
        if seeding.contains(&link.info_hash.to_lowercase())
            && writes::monitored_items::mark_download_completed(pool, link.item_id, now_ms).await?
        {
            stamped += 1;
        }
    }
    Ok(stamped)
}

/// Whether what an item asked for is in the library.
///
/// A film is, once it has a row. A show may have been there for years before this item asked for
/// more of it, so for one it takes an episode the item covers that arrived after the grab, or every
/// one of the episodes it names. The show's own row says nothing: it can outlive its episodes.
pub(crate) async fn has_arrived(
    pool: &SqlitePool,
    item: &um_models::MonitoredItem,
    tmdb_id: i64,
) -> um_db::Result<bool> {
    if item.r#type == "movie" {
        return queries::media::is_owned(pool, tmdb_id, "movie").await;
    }
    let (seasons, episodes) = (
        item.scope_seasons.as_deref(),
        item.scope_episodes.as_deref(),
    );
    let there: Vec<_> = queries::media::items_for_request(pool, tmdb_id, "tv")
        .await?
        .into_iter()
        .filter(|row| row.kind == "episode")
        .filter(|row| {
            um_rank::grabber::scope_covers(seasons, episodes, row.season_number, row.episode_number)
        })
        .collect();
    let grabbed_at = queries::grab_history::latest_live_for_item(pool, item.id)
        .await?
        .map_or(0, |grab| grab.grabbed_at);
    if there.iter().any(|row| row.added_at >= grabbed_at) {
        return Ok(true);
    }
    let named = um_rank::grabber::named_episodes(episodes);
    Ok(!named.is_empty()
        && named.iter().all(|&(season, episode)| {
            there
                .iter()
                .any(|row| (row.season_number, row.episode_number) == (Some(season), Some(episode)))
        }))
}

/// Run one sweep, returning how many items became `imported`.
pub async fn check_availability(
    pool: &SqlitePool,
    client: &dyn TorrentLister,
    sink: &dyn NotifySink,
    now_ms: i64,
) -> anyhow::Result<u64> {
    // Completions first: the auto-delete window is measured from the timestamp this writes, so a
    // sweep that imports before stamping would hand out a window starting from the wrong clock.
    if let Err(err) = mark_completed_downloads(pool, client, now_ms).await {
        // Not fatal. The library check below does not depend on it, and an item that misses a
        // stamp falls back to the current time rather than to nothing.
        warn!(error = %err, "could not record completed downloads; continuing with the sweep");
    }

    let grabbed = queries::monitored_items::grabbed_with_tmdb_id(pool).await?;
    let mut imported = 0;
    let mut pending_notifications: Vec<MediaAvailable> = Vec::new();

    for item in grabbed {
        let Some(tmdb_id) = item.tmdb_id else {
            continue;
        };
        if !has_arrived(pool, &item, tmdb_id).await? {
            continue;
        }
        // What the library has may be the copy an upgrade is still replacing.
        if crate::upgrade::replacement_outstanding(pool, item.id).await? {
            continue;
        }

        let request_type = if item.r#type == "movie" {
            "movie"
        } else {
            "tv"
        };

        // Collected before the update, in the status the requests are still in. Afterwards they are
        // `available` and there is nothing left to find, which is what keeps a second path over the
        // same title from notifying the same people twice.
        let waiting =
            queries::media_requests::awaiting_availability(pool, tmdb_id, request_type, "approved")
                .await?;

        writes::monitored_items::set_status(pool, item.id, "imported", now_ms).await?;

        // Falls back to now when the completion sweep never caught the torrent seeding — a torrent
        // deleted by hand, or one that finished during an outage. Better a window that starts late
        // than an item with no expiry at all.
        let completed_at = item.download_completed_at.unwrap_or(now_ms);
        let moved = writes::media_requests::mark_available(
            pool,
            tmdb_id,
            request_type,
            now_ms,
            completed_at + AUTO_DELETE_MS,
        )
        .await?;

        if moved > 0 {
            pending_notifications.extend(waiting.into_iter().map(|request| MediaAvailable {
                title: request.title,
                year: request.year,
                media_type: request_type.to_string(),
                tmdb_id,
                poster_path: request.poster_path,
                requested_by: request.requested_by,
                user_id: request.user_id,
            }));
        }
        info!(
            item_id = item.id,
            tmdb_id,
            requests = moved,
            "now available"
        );
        imported += 1;
    }

    // After the loop, never during it: a webhook that takes its full timeout to fail must not be
    // holding the write path open while it does.
    sink.send_all(&pending_notifications).await;
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_upload_state_counts_as_finished() {
        for state in [
            "uploading",
            "stalledUP",
            "queuedUP",
            "forcedUP",
            "pausedUP",
            "checkingUP",
            "stoppedUP",
        ] {
            assert!(is_seeding(state), "{state} is a finished download");
        }
    }

    #[test]
    fn a_download_state_is_never_mistaken_for_a_finished_one() {
        for state in [
            "downloading",
            "forcedDL",
            "metaDL",
            "stalledDL",
            "queuedDL",
            "pausedDL",
            "checkingDL",
            "error",
            "missingFiles",
            // Not a state anything reports; a new one must not read as complete.
            "somethingNew",
        ] {
            assert!(!is_seeding(state), "{state} is not a finished download");
        }
    }
}
