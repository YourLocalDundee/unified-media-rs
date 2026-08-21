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

use crate::paths::MediaRoots;

/// Subtitle files sit beside the media file and are not tracked in `media_items`, so they are swept
/// by extension rather than by row.
const SUBTITLE_EXTENSIONS: [&str; 5] = ["srt", "vtt", "ass", "ssa", "sub"];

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
        let mut directories = BTreeSet::new();

        for item in items {
            // Library the user already had before they made this request.
            if item.added_at < request.created_at {
                continue;
            }
            if let Some(path) = item.file_path.as_deref().filter(|path| !path.is_empty()) {
                let path = Path::new(path);
                match std::fs::remove_file(path) {
                    Ok(()) => {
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
                    Err(err) => warn!(path = %path.display(), error = %err, "could not delete"),
                }
            }
            // The row goes whether or not the file was there; an orphaned row is worse than none.
            writes::media::forget_item(pool, &item.id).await?;
        }

        for directory in &directories {
            remove_subtitles(directory);
        }
        for directory in &directories {
            prune_empty(roots, directory);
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

/// Delete the subtitle files sitting beside a media file. Best-effort throughout: a directory that
/// has already been cleaned up is the normal case, not a problem.
fn remove_subtitles(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_subtitle = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .is_some_and(|extension| SUBTITLE_EXTENSIONS.contains(&extension.as_str()));
        if is_subtitle {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Remove a directory if it is empty and inside a media root, then try its parent once — a season
/// directory emptying usually empties the show directory above it.
fn prune_empty(roots: &MediaRoots, directory: &Path) {
    let remove_if_empty = |dir: &Path| {
        if roots.is_prunable(dir) && std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none()) {
            let _ = std::fs::remove_dir(dir);
        }
    };
    remove_if_empty(directory);
    if let Some(parent) = directory.parent() {
        remove_if_empty(parent);
    }
}
