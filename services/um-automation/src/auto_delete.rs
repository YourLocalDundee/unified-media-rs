//! Auto-delete: giving back the slot a quick request borrowed.
//!
//! Ported from `app/src/lib/automation/auto-delete.ts`. A quick request keeps its copy for 48 hours
//! after the download finished; once `auto_delete_at` passes, the files go, the library rows go, and
//! the request is marked expired.
//!
//! This is the only job in the pipeline that deletes a user's media, so most of it is the guards
//! around that:
//!
//! * **Only quick requests.** `auto_approved = 1` is what marks one. A long-term request that
//!   somehow acquired an `auto_delete_at` is not acted on.
//! * **Only content this request brought in.** A library row added before the request was made is
//!   something the user already had, and is never touched. That is also what keeps a single-episode
//!   request from taking every episode that shares the series' TMDB id.
//! * **Only content nobody else is waiting on.** If any other live request references the title,
//!   the slot is freed and the files stay.
//! * **Every name the file has.** The same data linked into finished downloads or the Jellyfin
//!   mirror is removed too (`um_storage::remove_other_links`); the reference removed only the
//!   library's name, and the space never came back.
//! * **Only directories strictly inside a media root.** The empty-directory sweep walks upward one
//!   level, so without that boundary it could remove the root itself.
//!
//! Writes come last on purpose. A crash halfway through leaves `auto_delete_at` in the past, so the
//! next hourly run repeats the whole thing — at the cost of re-deleting files that are already gone,
//! which is free.

use std::collections::BTreeSet;
use std::path::Path;

use tracing::{info, warn};
use um_db::{queries, writes, SqlitePool};

use um_storage::{
    file_identity, link_roots_from_env, prune_videoless, remove_described, remove_other_links,
    MediaRoots,
};

/// Run one pass, returning how many requests were expired.
pub async fn run(pool: &SqlitePool, roots: &MediaRoots, now_ms: i64) -> anyhow::Result<u64> {
    let expired = queries::media_requests::due_for_deletion(pool, now_ms).await?;
    let mut freed = 0;

    for request in expired {
        // Somebody else is still waiting on this title — another user's request, or a long-term one
        // for the same thing. Free the slot, keep the files.
        if queries::media_requests::another_live_request(
            pool,
            request.tmdb_id,
            &request.media_type,
            request.id,
        )
        .await?
        {
            writes::media_requests::expire(pool, request.id).await?;
            info!(
                request_id = request.id,
                tmdb_id = request.tmdb_id,
                "freed the slot but kept the files; another request still wants this title"
            );
            freed += 1;
            continue;
        }

        let items =
            queries::media::items_for_request(pool, request.tmdb_id, &request.media_type).await?;
        let (_, seasons, episodes) = queries::media_requests::scope(pool, request.id).await?;
        let mut kept_a_file = false;
        let mut directories = BTreeSet::new();
        let mut identities = std::collections::HashSet::new();

        for item in items {
            // Library the user already had before they made this request.
            if item.added_at < request.created_at {
                continue;
            }
            match item.kind.as_str() {
                // Another part of the show, which this request did not ask for.
                "episode"
                    if !um_rank::grabber::scope_covers(
                        seasons.as_deref(),
                        episodes.as_deref(),
                        item.season_number,
                        item.episode_number,
                    ) =>
                {
                    continue
                }
                // The show itself goes only when nothing of it is left. Its episodes came first.
                "series" if queries::media::has_episodes(pool, &item.id).await? => continue,
                _ => {}
            }
            if let Some(path) = item.file_path.as_deref().filter(|path| !path.is_empty()) {
                let path = Path::new(path);
                // Before the delete: the file's other names (finished downloads, the Jellyfin
                // mirror) are found by what it is, not what it is called.
                let identity = file_identity(path);
                match std::fs::remove_file(path) {
                    Ok(()) => {
                        identities.extend(identity);
                        remove_described(path);
                        if let Some(parent) = path.parent() {
                            directories.insert(parent.to_path_buf());
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        // Already gone — still sweep its directory, and still clear the row.
                        if let Some(parent) = path.parent() {
                            directories.insert(parent.to_path_buf());
                        }
                    }
                    Err(err) => {
                        // Still on disk, so it is still in the library and still this request's.
                        warn!(path = %path.display(), error = %err, "could not delete; trying again next time");
                        kept_a_file = true;
                        continue;
                    }
                }
            }
            // The row goes whether or not the file was there; an orphaned row is worse than none.
            writes::media::forget_item(pool, &item.id).await?;
        }

        // No folder is left behind holding only the deleted title's info files and artwork.
        for directory in &directories {
            prune_videoless(roots, directory);
        }
        // Expired means gone: every other name the same data has goes with it, or the space
        // never comes back.
        let (links, errors) = remove_other_links(&identities, &link_roots_from_env());
        for error in errors {
            warn!(%error, "could not remove another name for an expired file");
        }
        if links > 0 {
            info!(
                request_id = request.id,
                links, "removed the expired files' other names"
            );
        }

        if kept_a_file {
            continue;
        }
        writes::media_requests::expire(pool, request.id).await?;
        info!(
            request_id = request.id,
            tmdb_id = request.tmdb_id,
            "quick request expired and its files removed"
        );
        freed += 1;
    }

    Ok(freed)
}
