//! Where the library lives on disk, and how files are taken off it.
//!
//! Two callers need this: the auto-delete job giving back the slot a quick request borrowed, and
//! `DELETE /api/admin/media/{id}` removing a title on purpose. A service cannot depend on another
//! service, so the shared half is a crate — the same move `um-grab` and `um-collections` made.
//!
//! **[`MediaRoots::is_prunable`] is the reason this is shared rather than copied.** Tidying an
//! empty directory means `rmdir`, and a `file_path` that points outside the library would
//! otherwise aim that at somewhere it has no business. The guard says what may be removed, and
//! every sweep here goes through it.

use std::path::{Path, PathBuf};

/// Characters that are not safe in a path segment on the filesystems this runs on.
const UNSAFE_IN_SEGMENT: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Make a title safe to use as a directory name, the way the old app `sanitizePath` does.
pub fn sanitize_segment(segment: &str) -> String {
    let segment = segment
        .chars()
        .map(|c| {
            if UNSAFE_IN_SEGMENT.contains(&c) {
                '-'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_string();
    // "." and ".." are not names but the folder itself and the one above it.
    if !segment.is_empty() && segment.chars().all(|c| c == '.') {
        return "-".repeat(segment.len());
    }
    segment
}

/// Which half of the library something belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Movie,
    Tv,
}

impl MediaKind {
    /// The `monitored_items.type` values, where anything that is not a movie is a show.
    pub fn of(monitored_type: &str) -> Self {
        if monitored_type == "movie" {
            MediaKind::Movie
        } else {
            MediaKind::Tv
        }
    }

    /// The directory name a root must end in to serve this kind.
    pub fn directory(self) -> &'static str {
        match self {
            MediaKind::Movie => "movies",
            MediaKind::Tv => "tv",
        }
    }
}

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

    /// From `MEDIA_ROOTS`, as the old app reads it. Unset means no roots, which means the directory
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

    /// Whether a path is inside a configured root, or is one.
    ///
    /// Unlike [`Self::is_prunable`] this counts the root itself: a torrent saving straight into a
    /// media root has its data in the library just as much as one in a subdirectory of it.
    pub fn contains(&self, path: &Path) -> bool {
        self.0.iter().any(|root| path.starts_with(root))
    }

    /// Whether anything is configured at all.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The configured root the scanner indexes for this kind of media: the one whose last segment
    /// is `movies` or `tv`.
    ///
    /// `None` when no configured root matches. The caller must refuse to place anything rather
    /// than inventing a path — see the contract at the top of this module.
    pub fn for_kind(&self, kind: MediaKind) -> Option<&Path> {
        self.0.iter().map(PathBuf::as_path).find(|root| {
            root.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(kind.directory()))
        })
    }

    /// The directory a title's files belong in, or `None` when there is no root for its kind.
    ///
    /// A movie gets `Title (Year)` — the shape the scanner and every other tool expect — and a
    /// show gets its title alone, with seasons below it.
    pub fn target_dir(&self, kind: MediaKind, title: &str, year: Option<i64>) -> Option<PathBuf> {
        let root = self.for_kind(kind)?;
        let title = sanitize_segment(title);
        Some(match (kind, year) {
            (MediaKind::Movie, Some(year)) => root.join(format!("{title} ({year})")),
            _ => root.join(title),
        })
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

    #[test]
    fn a_movie_lands_in_a_titled_directory_under_the_movies_root() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert_eq!(
            roots.target_dir(MediaKind::Movie, "Arrival", Some(2016)),
            Some(PathBuf::from("/media/movies/Arrival (2016)"))
        );
        // No year known: the title alone, rather than an empty pair of brackets.
        assert_eq!(
            roots.target_dir(MediaKind::Movie, "Arrival", None),
            Some(PathBuf::from("/media/movies/Arrival"))
        );
    }

    #[test]
    fn a_show_lands_under_the_tv_root_with_no_year() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert_eq!(
            roots.target_dir(MediaKind::Tv, "Game of Thrones", Some(2011)),
            Some(PathBuf::from("/media/tv/Game of Thrones")),
        );
    }

    #[test]
    fn a_missing_root_is_none_rather_than_a_guessed_path() {
        // Only a movies root configured. Placing a show anywhere would put it outside what the
        // scanner indexes, which fails silently — so nothing is placed at all.
        let roots = MediaRoots::parse("/media/movies");
        assert_eq!(
            roots.target_dir(MediaKind::Tv, "Game of Thrones", None),
            None
        );
        assert_eq!(roots.for_kind(MediaKind::Tv), None);
    }

    #[test]
    fn a_root_is_matched_on_its_last_segment_whatever_its_case() {
        let roots = MediaRoots::parse("/srv/library/Movies:/srv/library/TV");
        assert_eq!(
            roots.for_kind(MediaKind::Movie),
            Some(Path::new("/srv/library/Movies"))
        );
        assert_eq!(
            roots.for_kind(MediaKind::Tv),
            Some(Path::new("/srv/library/TV"))
        );
    }

    #[test]
    fn a_title_with_path_characters_in_it_cannot_escape_its_directory() {
        assert_eq!(sanitize_segment("Face/Off"), "Face-Off");
        assert_eq!(sanitize_segment("../../etc"), "..-..-etc");
        assert_eq!(sanitize_segment("  Arrival  "), "Arrival");
        // A whole name of dots would be the root itself, or the folder above it.
        assert_eq!(sanitize_segment(".."), "--");
        assert_eq!(sanitize_segment(" . "), "-");
        assert_eq!(sanitize_segment("...And Justice"), "...And Justice");
        assert_eq!(
            MediaRoots::parse("/media/movies").target_dir(MediaKind::Movie, "Face/Off", Some(1997)),
            Some(PathBuf::from("/media/movies/Face-Off (1997)"))
        );
    }
}

/// Delete the files that only describe a media file: the same name with another ending
/// (`.nfo`, `.en.srt`, `-thumb.jpg`), and its own trailer or sample. Any other video stays, and so
/// does what describes one: `Alien.Resurrection.srt` is not `Alien.mkv`'s.
pub fn remove_described(media: &Path) {
    let (Some(directory), Some(stem)) = (media.parent(), media.file_stem()) else {
        return;
    };
    let stem = stem.to_string_lossy().into_owned();
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let belongs_to = |name: &str, stem: &str| {
        name.strip_prefix(stem)
            .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('-'))
    };
    let beside: Vec<(PathBuf, String)> = entries
        .flatten()
        .filter(|entry| entry.path() != media)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (entry.path(), name)
        })
        .filter(|(_, name)| belongs_to(name, &stem))
        .collect();
    let is_extra = |path: &Path| {
        path.file_stem().is_some_and(|name| {
            let name = name.to_string_lossy().to_lowercase();
            ["-trailer", "-sample"]
                .iter()
                .any(|end| name.ends_with(end))
        })
    };
    let other_videos: Vec<String> = beside
        .iter()
        .filter(|(path, _)| is_video(path) && !is_extra(path))
        .filter_map(|(path, _)| Some(path.file_stem()?.to_string_lossy().into_owned()))
        .collect();
    for (path, name) in &beside {
        if !other_videos.iter().any(|other| belongs_to(name, other)) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Remove a folder once no video is left anywhere inside it, with whatever else it still holds
/// (info files, artwork, subtitles, samples, a release's text files), then the folders above it
/// that this leaves without video. Stops at, and never removes, a media root.
///
/// A deleted title leaves no folder behind: a folder in the library means the title is there.
pub fn prune_videoless(roots: &MediaRoots, directory: &Path) {
    let mut current = Some(directory);
    while let Some(dir) = current {
        if !roots.is_prunable(dir) {
            break;
        }
        if dir.exists() {
            if has_video(dir) {
                break;
            }
            if std::fs::remove_dir_all(dir).is_err() {
                break;
            }
        }
        current = dir.parent();
    }
}

// ── one file, however many names ───────────────────────────────────────────────────────────────

/// What counts as the media itself when deciding whether a folder still holds anything.
pub const VIDEO_EXTENSIONS: [&str; 11] = [
    "mkv", "mp4", "avi", "mov", "m4v", "ts", "m2ts", "iso", "wmv", "webm", "mpg",
];

pub fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| VIDEO_EXTENSIONS.contains(&extension.as_str()))
}

/// The other places a library file may also be named: the finished-downloads folder (a download
/// that was linked rather than moved, by this app before 2026-11-29 or by a tool before it) and
/// the Jellyfin mirror, which is hard links by design. `MEDIA_LINK_ROOTS`, colon-separated.
///
/// A hard link is a second name for the same data, and the space only comes back when the last
/// name goes. Deleting only the library's name is how 187 GB of "deleted" titles stayed on disk.
pub fn link_roots_from_env() -> Vec<PathBuf> {
    std::env::var("MEDIA_LINK_ROOTS")
        .unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// What identifies a file's data whatever it is called. Read it before deleting the file.
pub fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_file().then(|| (meta.dev(), meta.ino()))
}

/// Whether a folder may still hold a video. It is asked before the folder is removed whole, so what
/// cannot be read, and a link to another folder, count as yes.
fn has_video(directory: &Path) -> bool {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(err) => return err.kind() != std::io::ErrorKind::NotFound,
    };
    entries.into_iter().any(|entry| {
        let Ok(entry) = entry else { return true };
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => has_video(&path),
            Ok(kind) if kind.is_symlink() => is_video(&path) || path.is_dir(),
            Ok(_) => is_video(&path),
            Err(_) => true,
        }
    })
}

fn find_links(
    directory: &Path,
    identities: &std::collections::HashSet<(u64, u64)>,
    found: &mut Vec<PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => find_links(&path, identities, found),
            Ok(kind)
                if kind.is_file()
                    && file_identity(&path).is_some_and(|id| identities.contains(&id)) =>
            {
                found.push(path);
            }
            _ => {}
        }
    }
}

/// Delete every other name the given files have under `link_roots`, and what that leaves behind.
///
/// Beside each name removed, the files that only described it go too (same name, other ending:
/// `.nfo`, `.en.srt`, `-thumb.jpg`). A folder left with no video anywhere inside it is removed
/// whole — a release folder's samples and text files are not worth keeping without the release —
/// and so are the folders above it that this empties. A link root itself is never removed.
///
/// Returns how many names were deleted, and what could not be.
pub fn remove_other_links(
    identities: &std::collections::HashSet<(u64, u64)>,
    link_roots: &[PathBuf],
) -> (u64, Vec<String>) {
    let (mut removed, mut errors) = (0, Vec::new());
    if identities.is_empty() {
        return (removed, errors);
    }
    for root in link_roots {
        let mut links = Vec::new();
        find_links(root, identities, &mut links);
        let mut directories = std::collections::BTreeSet::new();
        for link in links {
            match std::fs::remove_file(&link) {
                Ok(()) => removed += 1,
                Err(err) => {
                    errors.push(format!("link {}: {err}", link.display()));
                    continue;
                }
            }
            remove_described(&link);
            let Some(directory) = link.parent() else {
                continue;
            };
            directories.insert(directory.to_path_buf());
        }
        for directory in directories {
            let mut current = directory.as_path();
            while current != root.as_path() && current.starts_with(root) && !has_video(current) {
                if let Err(err) = std::fs::remove_dir_all(current) {
                    errors.push(format!("folder {}: {err}", current.display()));
                    break;
                }
                match current.parent() {
                    Some(parent) => current = parent,
                    None => break,
                }
            }
        }
    }
    (removed, errors)
}

// ── removing a title on purpose ────────────────────────────────────────────────────────────────

/// What a purge did, for the admin who asked for it.
///
/// `errors` is a list rather than a failure: a purge that cleared the database but could not reach
/// the download client has still done most of its job, and the admin needs to know which part is
/// outstanding rather than be told the whole thing failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct PurgeSummary {
    pub title: String,
    #[serde(rename = "filesDeleted")]
    pub files_deleted: u64,
    #[serde(rename = "torrentsDeleted")]
    pub torrents_deleted: u64,
    #[serde(rename = "rowsDeleted")]
    pub rows_deleted: u64,
    pub errors: Vec<String>,
}

/// Remove a library title from disk, from the download client, and from the database.
///
/// `None` means no such item. Everything else is a summary, including a partial one.
///
/// **Destructive and irreversible.** The caller gates it on an admin session and an origin check;
/// this function assumes that has already happened.
///
/// The order is deliberate and is the reference's: files, then torrents, then rows. The rows are
/// what say where the files were, so deleting them first would strand anything the unlink missed
/// with nothing left pointing at it.
///
/// Three properties worth keeping:
///
/// * **File deletion is scoped to the explicit id** and, for a series, its children — never to a
///   `tmdb_id + type` match. That scoping is an audit finding recorded in the reference.
/// * **Directories are only tidied inside a media root**, through [`MediaRoots::is_prunable`]. The
///   reference tidies unguarded; a `file_path` pointing outside the library would aim `rmdir`
///   somewhere it has no business.
/// * **A missing file is not an error.** The row is being removed either way, and a file that has
///   already gone is the normal case for a title someone tidied by hand.
///
/// "Deleted from the server" means every name the file has: the same data linked into the
/// finished-downloads folder or the Jellyfin mirror is removed with it
/// ([`link_roots_from_env`], [`remove_other_links`]).
pub async fn purge_media_item(
    pool: &um_db::SqlitePool,
    roots: &MediaRoots,
    downloads: Option<&dyn um_clients::download::DownloadClient>,
    id: &str,
) -> um_db::Result<Option<PurgeSummary>> {
    purge_media_item_with_links(pool, roots, &link_roots_from_env(), downloads, id).await
}

/// [`purge_media_item`] with the link roots given rather than read from the environment.
pub async fn purge_media_item_with_links(
    pool: &um_db::SqlitePool,
    roots: &MediaRoots,
    link_roots: &[PathBuf],
    downloads: Option<&dyn um_clients::download::DownloadClient>,
    id: &str,
) -> um_db::Result<Option<PurgeSummary>> {
    let Some(target) = um_db::queries::media::purge_target(pool, id).await? else {
        return Ok(None);
    };
    let mut summary = PurgeSummary {
        title: target.title.clone(),
        ..Default::default()
    };

    let rows = um_db::queries::media::purge_rows(pool, id, target.kind == "series").await?;

    // ── 1. the files, and the directories they leave behind ────────────────────────────────
    let mut directories = std::collections::BTreeSet::new();
    let mut identities = std::collections::HashSet::new();
    let mut deleted_paths: Vec<PathBuf> = Vec::new();
    for row in &rows {
        let Some(path) = row.file_path.as_deref().filter(|path| !path.is_empty()) else {
            continue;
        };
        let path = std::path::Path::new(path);
        if let Some(parent) = path.parent() {
            directories.insert(parent.to_path_buf());
        }
        // Before the unlink: afterwards there is nothing left to ask.
        identities.extend(file_identity(path));
        deleted_paths.push(path.to_path_buf());
        remove_described(path);
        match std::fs::remove_file(path) {
            Ok(()) => summary.files_deleted += 1,
            // Already gone. The row still goes, and the directory is still swept.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => summary
                .errors
                .push(format!("file {}: {err}", path.display())),
        }
    }
    // A folder left with no video goes whole, info files and artwork with it, and so does the
    // show folder above it once its last season has gone.
    for directory in &directories {
        prune_videoless(roots, directory);
    }
    // The same data under its other names: finished downloads and the Jellyfin mirror.
    let (links, link_errors) = remove_other_links(&identities, link_roots);
    summary.files_deleted += links;
    summary.errors.extend(link_errors);

    // ── 2. the torrents, best effort ───────────────────────────────────────────────────────
    // By the title's record (the download history of its catalog entry), and by where the files
    // were: a title the scan added before it was matched to the catalog has no catalog id, and
    // without the second its torrent and request would outlive it.
    let mut hashes: Vec<String> = match target.tmdb_id {
        Some(tmdb_id) => {
            um_db::queries::grab_history::hashes_for_title(pool, tmdb_id, target.media_type())
                .await?
        }
        None => Vec::new(),
    };
    let mut found_by_path: Vec<String> = Vec::new();
    match downloads {
        Some(client) => {
            match client
                .torrents(&um_clients::download::TorrentFilter::default())
                .await
            {
                Ok(torrents) => {
                    // A season pack holds the show's other episodes: deleting one of them must not
                    // take the pack, and the rest of the season with it.
                    let row_ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
                    let others: Vec<PathBuf> = um_db::queries::media::file_paths(pool)
                        .await?
                        .into_iter()
                        .filter(|(id, _)| !row_ids.contains(&id.as_str()))
                        .map(|(_, path)| PathBuf::from(path))
                        .filter(|path| path.exists())
                        .collect();
                    for torrent in torrents {
                        if torrent_holds_any(&torrent, &others) {
                            hashes.retain(|hash| !hash.eq_ignore_ascii_case(&torrent.hash));
                            continue;
                        }
                        if torrent_holds_any(&torrent, &deleted_paths) {
                            found_by_path.push(torrent.hash.to_lowercase());
                        }
                    }
                }
                Err(err) => {
                    // Nothing says what else these torrents hold, so they are left alone.
                    hashes.clear();
                    summary.errors.push(format!("torrent list: {err}"));
                }
            }
            // A pack another title is still waiting for is left for that title. Once that one is in
            // the library, its own file is what the check above goes by.
            if let Some(tmdb_id) = target.tmdb_id {
                let mut waited_for = Vec::new();
                for hash in hashes.iter().chain(&found_by_path) {
                    let others = um_db::queries::grab_history::other_titles_holding(
                        pool,
                        tmdb_id,
                        target.media_type(),
                        hash,
                    )
                    .await?;
                    if others.iter().any(|status| status != "imported") {
                        waited_for.push(hash.to_lowercase());
                    }
                }
                hashes.retain(|hash| !waited_for.contains(&hash.to_lowercase()));
                found_by_path.retain(|hash| !waited_for.contains(hash));
            }
            for hash in &found_by_path {
                if !hashes.iter().any(|h| h.eq_ignore_ascii_case(hash)) {
                    hashes.push(hash.clone());
                }
            }
            if !hashes.is_empty() {
                match client.delete_torrents(&hashes, true).await {
                    Ok(()) => summary.torrents_deleted = hashes.len() as u64,
                    // Unreachable client or a hash the client has never heard of: report it and
                    // finish the purge. Leaving the rows behind would be worse.
                    Err(err) => summary.errors.push(format!("torrent: {err}")),
                }
            }
        }
        None => {
            if !hashes.is_empty() {
                summary.errors.push(
                    "torrent: no download client is configured, so its torrents were left alone"
                        .to_owned(),
                );
            }
        }
    }

    // ── 3. the rows ────────────────────────────────────────────────────────────────────────
    let row_ids: Vec<String> = rows.into_iter().map(|row| row.id).collect();
    summary.rows_deleted =
        um_db::writes::media::purge(pool, &row_ids, target.tmdb_id, target.media_type()).await?;
    // The request and download records of torrents found only by their files.
    um_db::writes::media::forget_by_hashes(pool, &found_by_path).await?;

    tracing::info!(
        item = %id,
        title = %summary.title,
        files = summary.files_deleted,
        torrents = summary.torrents_deleted,
        rows = summary.rows_deleted,
        "purged a library title"
    );
    Ok(Some(summary))
}

/// Whether a torrent holds any of `paths`: its single file is one of them, or one of them lies
/// inside its folder. The client's own content path decides; the save folder plus the torrent's
/// name is only the fallback for a client that reports none, since the two can differ (a torrent
/// called "Big Buck Bunny 1080p 30fps" whose file is `bbb_sunflower_1080p_30fps_normal.mp4`).
///
/// Exact on purpose. Several torrents can share a save folder (a show's season packs), and only
/// the one whose own content is the deleted file may go.
pub fn torrent_holds_any(torrent: &um_clients::download::Torrent, paths: &[PathBuf]) -> bool {
    content_holds_any(
        &torrent.content_path,
        &torrent.save_path,
        &torrent.name,
        paths,
    )
}

/// [`torrent_holds_any`] on the three fields it reads, which every listing of a client has.
pub fn content_holds_any(
    content_path: &str,
    save_path: &str,
    name: &str,
    paths: &[PathBuf],
) -> bool {
    let content = if !content_path.is_empty() {
        PathBuf::from(content_path)
    } else if !save_path.is_empty() && !name.is_empty() {
        Path::new(save_path).join(name)
    } else {
        return false;
    };
    paths.iter().any(|path| path.starts_with(&content))
}

#[cfg(test)]
mod torrent_path_tests {
    use super::*;
    use um_clients::download::Torrent;

    fn torrent(save_path: &str, name: &str, content_path: &str) -> Torrent {
        Torrent {
            hash: "h".into(),
            name: name.into(),
            state: um_clients::download::TorrentState::Uploading,
            progress: 1.0,
            dlspeed: 0,
            upspeed: 0,
            size: 0,
            downloaded: 0,
            eta: -1,
            category: String::new(),
            save_path: save_path.into(),
            content_path: content_path.into(),
            added_on: 0,
        }
    }

    #[test]
    fn only_the_torrent_whose_content_is_the_file_matches() {
        let dir = "/srv/media/movies/Big Buck Bunny (2008)";
        let file = format!("{dir}/bbb_sunflower_1080p_30fps_normal.mp4");
        let deleted = [PathBuf::from(&file)];
        // The real case: the torrent's name is not its file's name.
        assert!(torrent_holds_any(
            &torrent(dir, "Big Buck Bunny 1080p 30fps", &file),
            &deleted
        ));
        assert!(!torrent_holds_any(
            &torrent(dir, "Big Buck Bunny 1080p 30fps", ""),
            &deleted
        ));
        // No content path: the save folder plus name still finds it.
        assert!(torrent_holds_any(
            &torrent(dir, "bbb_sunflower_1080p_30fps_normal.mp4", ""),
            &deleted
        ));
        // A folder torrent holding the file; another torrent in the same folder is left alone.
        let episode = [PathBuf::from("/srv/media/tv/Show/S01.Pack/Show.S01E02.mkv")];
        assert!(torrent_holds_any(
            &torrent(
                "/srv/media/tv/Show",
                "S01.Pack",
                "/srv/media/tv/Show/S01.Pack"
            ),
            &episode
        ));
        assert!(!torrent_holds_any(
            &torrent(
                "/srv/media/tv/Show",
                "S02.Pack",
                "/srv/media/tv/Show/S02.Pack"
            ),
            &episode
        ));
        assert!(!torrent_holds_any(&torrent("", "", ""), &deleted));
    }
}

// ── books ──────────────────────────────────────────────────────────────────────────────────────

/// Where books go when `BOOKS_ROOT` is not set.
pub const DEFAULT_BOOKS_ROOT: &str = "/srv/media/books";

/// The Books folder: `BOOKS_ROOT`, or [`DEFAULT_BOOKS_ROOT`].
pub fn books_root() -> PathBuf {
    std::env::var("BOOKS_ROOT")
        .ok()
        .filter(|root| !root.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_BOOKS_ROOT))
}

/// Remove a book's folder and everything in it, then its author's folder if that leaves it empty.
///
/// Only a folder strictly inside `root` is touched; anything else is refused. A folder that is
/// already gone is not an error.
pub fn remove_book_folder(root: &Path, folder: &Path) -> std::io::Result<()> {
    if folder == root || !folder.starts_with(root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not inside the Books folder",
        ));
    }
    match std::fs::remove_dir_all(folder) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    if let Some(author) = folder.parent().filter(|parent| *parent != root) {
        if std::fs::read_dir(author).is_ok_and(|mut entries| entries.next().is_none()) {
            let _ = std::fs::remove_dir(author);
        }
    }
    Ok(())
}

#[cfg(test)]
mod book_tests {
    use super::*;

    #[test]
    fn a_book_folder_goes_with_its_empty_author_folder() {
        let disk = tempfile::tempdir().expect("tempdir");
        let root = disk.path().join("books");
        let book = root.join("Tolkien/The Hobbit (1937)");
        let other = root.join("Tolkien/The Silmarillion (1977)");
        let lone = root.join("Le Guin/A Wizard of Earthsea (1968)");
        for dir in [&book, &other, &lone] {
            std::fs::create_dir_all(dir).expect("mkdir");
            std::fs::write(dir.join("book.epub"), b"x").expect("write");
        }

        remove_book_folder(&root, &book).expect("remove");
        assert!(
            !book.exists() && other.exists(),
            "the author keeps their other book"
        );

        remove_book_folder(&root, &lone).expect("remove");
        assert!(
            !root.join("Le Guin").exists(),
            "an author with no books left goes"
        );
        assert!(root.exists());

        remove_book_folder(&root, &book).expect("already gone is fine");
        assert!(remove_book_folder(&root, &root).is_err());
        assert!(remove_book_folder(&root, disk.path()).is_err());
    }
}
