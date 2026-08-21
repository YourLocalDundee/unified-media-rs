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
use std::path::{Path, PathBuf};

use tracing::{info, warn};
use um_db::{queries, writes, SqlitePool};

/// Subtitle files sit beside the media file and are not tracked in `media_items`, so they are swept
/// by extension rather than by row.
const SUBTITLE_EXTENSIONS: [&str; 5] = ["srt", "vtt", "ass", "ssa", "sub"];

/// The configured library roots, and the boundary the directory sweep may not cross.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaRoots(Vec<PathBuf>);

impl MediaRoots {
    /// Parse the colon-separated form the container is configured with, e.g.
    /// `/media/movies:/media/tv`. Blank entries are dropped rather than becoming a root of `""`,
    /// which would make every path look prunable.
    pub fn parse(raw: &str) -> Self {
        MediaRoots(
            raw.split(':')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(PathBuf::from)
                .collect(),
        )
    }

    /// From `MEDIA_ROOTS`, as the TS side reads it. Unset means no roots, which means the directory
    /// sweep does nothing — the safe direction to fail in.
    pub fn from_env() -> Self {
        Self::parse(&std::env::var("MEDIA_ROOTS").unwrap_or_default())
    }

    /// Whether a directory may be removed when it is empty.
    ///
    /// True only *strictly* inside a root: a root itself is never removed, and neither is anything
    /// outside one. The comparison is on whole path components, so `/media/movies-old` is not
    /// inside `/media/movies` on a string prefix.
    pub fn is_prunable(&self, dir: &Path) -> bool {
        self.0
            .iter()
            .any(|root| dir != root.as_path() && dir.starts_with(root))
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_parse_from_the_colon_separated_form() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert!(roots.is_prunable(Path::new("/media/movies/Arrival (2016)")));
        assert!(roots.is_prunable(Path::new("/media/tv/Show/Season 1")));
    }

    #[test]
    fn a_root_itself_is_never_prunable() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert!(!roots.is_prunable(Path::new("/media/movies")));
        assert!(!roots.is_prunable(Path::new("/media/tv")));
    }

    #[test]
    fn nothing_outside_a_root_is_prunable() {
        let roots = MediaRoots::parse("/media/movies");
        assert!(!roots.is_prunable(Path::new("/media")));
        assert!(!roots.is_prunable(Path::new("/")));
        assert!(!roots.is_prunable(Path::new("/srv/other")));
        // Not a string prefix match: this is a different directory that happens to share letters.
        assert!(!roots.is_prunable(Path::new("/media/movies-archive")));
    }

    #[test]
    fn no_roots_configured_means_nothing_is_prunable() {
        // The safe direction to fail in: an unset MEDIA_ROOTS sweeps no directories at all.
        let roots = MediaRoots::parse("");
        assert!(!roots.is_prunable(Path::new("/media/movies/Arrival (2016)")));
        assert_eq!(roots, MediaRoots::default());
    }

    #[test]
    fn blank_entries_do_not_become_a_root_that_matches_everything() {
        let roots = MediaRoots::parse("/media/movies::  :");
        assert!(!roots.is_prunable(Path::new("/etc")));
        assert!(roots.is_prunable(Path::new("/media/movies/Arrival (2016)")));
    }
}
