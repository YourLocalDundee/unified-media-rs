//! Finding the library's files and giving each a `media_items` row.
//!
//! A port of the reference's `scanner.ts`. A file's row id is the first 32 hex characters of the
//! SHA-256 of its path, and a series' is the same of `series:<lowercased title>`, so both apps give
//! the same file the same id and a rescan never duplicates a row. A path already in the table is
//! skipped, which is what makes a full walk cheap enough to run on a timer.
//!
//! Which roots hold episodes is decided by the root's own name (`tv`, `shows`, `series`, `anime`,
//! `episodes`), not by the file name: a file under `/srv/media/tv` is an episode even when its name
//! does not look like one. Under a TV root the show comes from the first folder and the season from
//! the folder the file sits in, when those exist.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tracing::{info, warn};

use crate::parser::parse_filename;

/// Extensions the library plays.
pub const MEDIA_EXTENSIONS: [&str; 9] = [
    "mkv", "mp4", "avi", "mov", "m4v", "wmv", "ts", "m2ts", "iso",
];

/// How long a file plays, for its row's runtime. The real implementation is ffprobe
/// (`um_media::probe::Prober`); a test passes a constant.
#[async_trait::async_trait]
pub trait Duration: Send + Sync {
    /// Seconds, or `None` when the file cannot be read, in which case it is not added (the
    /// reference skips it and logs).
    async fn seconds(&self, path: &Path) -> Option<f64>;
}

/// [`Duration`] from ffprobe (`FFPROBE_PATH`, default `ffprobe`): the container's duration.
#[derive(Debug, Clone)]
pub struct Ffprobe {
    bin: String,
}

impl Ffprobe {
    pub fn from_env() -> Self {
        Self {
            bin: std::env::var("FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".to_owned()),
        }
    }
}

#[async_trait::async_trait]
impl Duration for Ffprobe {
    async fn seconds(&self, path: &Path) -> Option<f64> {
        let output = tokio::process::Command::new(&self.bin)
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        if !output.status.success() {
            return None;
        }
        // A file with no duration (a broken container) still gets a row, with a zero runtime,
        // which is what the reference's probe gave it.
        Some(
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse()
                .unwrap_or(0.0),
        )
    }
}

/// `sha256(text)` as hex, first 32 characters.
pub fn row_id(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

pub fn is_media_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

static TV_ROOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(tv|shows?|series|anime|episodes?)$").expect("tv root"));

pub fn is_tv_root(root: &Path) -> bool {
    root.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| TV_ROOT.is_match(&n.to_lowercase()))
}

static LEADING_GROUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[.+?\]\s*").expect("group"));
static TRAILING_TAGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\s*\[.+?\])+$").expect("tags"));
static COMPLETE_RANGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s+Complete\s*\([^)]*\)").expect("complete"));
static COMPLETE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s+Complete$").expect("complete"));
static SEASON_DIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[Ss](?:eason)?\s*0*(\d+)").expect("season"));

/// A show folder's name without release dressing: a leading `[Group]`, trailing `[tags]`, and
/// "Complete (001-500 + Movies)".
pub fn clean_show_dir_name(name: &str) -> String {
    let s = LEADING_GROUP.replace(name, "");
    let s = TRAILING_TAGS.replace(&s, "");
    let s = COMPLETE_RANGE.replace_all(&s, "");
    COMPLETE_END.replace(&s, "").trim().to_owned()
}

/// The show and season a file under a TV root belongs to, from its folders. `None` when the file
/// is not at least `show/season/file` deep under a TV root.
pub fn series_from_path(roots: &[PathBuf], path: &Path) -> Option<(String, Option<i64>)> {
    let root = roots
        .iter()
        .find(|r| is_tv_root(r) && path.starts_with(r))?;
    let rel: Vec<&str> = path
        .strip_prefix(root)
        .ok()?
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if rel.len() < 3 {
        return None;
    }
    let show_dir = rel[0];
    let season_dir = rel[rel.len() - 2];
    let title = clean_show_dir_name(show_dir);
    let title = if title.is_empty() {
        show_dir.to_owned()
    } else {
        title
    };
    let season = SEASON_DIR
        .captures(season_dir)
        .and_then(|m| m[1].parse::<i64>().ok());
    Some((title, season))
}

static SORT_ARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(The|A|An)\s+").expect("article"));

fn sort_title(title: &str) -> String {
    SORT_ARTICLE.replace(title, "").trim().to_owned()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Give one file a row, if it has none. `true` when a row was added.
pub async fn scan_file(
    pool: &SqlitePool,
    roots: &[PathBuf],
    duration: &dyn Duration,
    path: &Path,
) -> sqlx::Result<bool> {
    if !is_media_file(path) {
        return Ok(false);
    }
    let Some(file_path) = path.to_str() else {
        return Ok(false);
    };
    let exists: Option<String> =
        sqlx::query_scalar("SELECT id FROM media_items WHERE file_path = ?")
            .bind(file_path)
            .fetch_optional(pool)
            .await?;
    if exists.is_some() {
        return Ok(false);
    }
    let Some(seconds) = duration.seconds(path).await else {
        warn!(path = %file_path.replace(['\r', '\n'], " "), "could not read the file; not added");
        return Ok(false);
    };

    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let parsed = parse_filename(name);
    let now = now_ms();
    let is_episode = match roots.iter().find(|r| path.starts_with(r)) {
        Some(root) => is_tv_root(root),
        None => parsed.is_episode,
    };

    let mut title = parsed.title.clone();
    let mut season = parsed.season;
    let mut series_id = None;
    if is_episode {
        if let Some((show, dir_season)) = series_from_path(roots, path) {
            title = show;
            if dir_season.is_some_and(|s| s != 0) {
                season = dir_season;
            }
        }
        let id = row_id(&format!("series:{}", title.to_lowercase()));
        sqlx::query(
            "INSERT OR IGNORE INTO media_items
                (id, type, title, sort_title, year, file_path, added_at, updated_at, scanned_at)
             VALUES (?, 'series', ?, ?, ?, NULL, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&title)
        .bind(sort_title(&title))
        .bind(parsed.year)
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await?;
        series_id = Some(id);
    }

    sqlx::query(
        "INSERT OR REPLACE INTO media_items
            (id, type, title, sort_title, year, runtime_ticks, file_path, series_id, season_number,
             episode_number, episode_title, added_at, updated_at, scanned_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(row_id(file_path))
    .bind(if is_episode { "episode" } else { "movie" })
    .bind(&title)
    .bind(sort_title(&title))
    .bind(parsed.year)
    .bind((seconds * 10_000_000.0).round() as i64)
    .bind(file_path)
    .bind(series_id)
    .bind(season)
    .bind(parsed.episode)
    .bind(if is_episode {
        parsed.episode_title
    } else {
        None
    })
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    info!(title = %title.replace(['\r', '\n'], " "), "added to the library");
    Ok(true)
}

/// Every regular file under `dir`, depth first. An unreadable directory is skipped, as a missing
/// root is.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(&entry.path(), out);
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
}

/// Every media file under `root`.
async fn media_files(root: &Path) -> Vec<PathBuf> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        walk(&root, &mut files);
        files.retain(|file| is_media_file(file));
        files
    })
    .await
    .unwrap_or_default()
}

/// Walk every root and add whatever has no row yet. Returns how many media files were found
/// (the reference's `scanned`), whether or not they were new.
pub async fn scan_all(
    pool: &SqlitePool,
    roots: &[PathBuf],
    duration: &dyn Duration,
) -> sqlx::Result<u64> {
    let mut found = 0;
    for root in roots {
        found += scan_dir(pool, roots, duration, root).await?;
    }
    Ok(found)
}

/// Walk one directory under the roots and add whatever has no row yet: the importer's look at what
/// it has just placed. Returns how many media files were found, as [`scan_all`] does.
pub async fn scan_dir(
    pool: &SqlitePool,
    roots: &[PathBuf],
    duration: &dyn Duration,
    dir: &Path,
) -> sqlx::Result<u64> {
    let mut found = 0;
    for file in &media_files(dir).await {
        found += 1;
        scan_file(pool, roots, duration, file).await?;
    }
    Ok(found)
}

/// How long a file has to have been left alone before the timed pass takes it, the reference
/// watcher's own wait. A row is made once and never revisited, so one made from a file still being
/// copied would keep the running time of the part that was there.
pub const SETTLED_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

fn is_settled(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| {
            // A time in the future is a clock or a copied timestamp, not a write in progress.
            modified.elapsed().map_or(true, |age| age >= SETTLED_AFTER)
        })
}

/// One timed pass over the library, in place of the reference's file watcher: add whatever has no
/// row yet and is not still being written, and drop the rows of files that are gone. Returns how
/// many media files were found.
///
/// A root with no media file in it at all is left as it is. That is what a drive that is not
/// mounted looks like, and it must not empty the library.
pub async fn watch_pass(
    pool: &SqlitePool,
    roots: &[PathBuf],
    duration: &dyn Duration,
) -> sqlx::Result<u64> {
    let mut found = 0;
    for root in roots {
        let files = media_files(root).await;
        if files.is_empty() {
            continue;
        }
        found += files.len() as u64;
        for file in files.iter().filter(|file| is_settled(file)) {
            scan_file(pool, roots, duration, file).await?;
        }
        remove_missing(pool, root).await?;
    }
    Ok(found)
}

/// Delete the rows of files under `root` that no longer exist. Only a plain "not found" counts: a
/// file that cannot be looked at for another reason may well still be there.
async fn remove_missing(pool: &SqlitePool, root: &Path) -> sqlx::Result<()> {
    let paths: Vec<String> =
        sqlx::query_scalar("SELECT file_path FROM media_items WHERE file_path IS NOT NULL")
            .fetch_all(pool)
            .await?;
    for path in paths
        .iter()
        .filter(|path| Path::new(path).starts_with(root))
    {
        let gone = tokio::fs::symlink_metadata(path)
            .await
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound);
        if gone {
            sqlx::query("DELETE FROM media_items WHERE file_path = ?")
                .bind(path)
                .execute(pool)
                .await?;
            info!(path = %path.replace(['\r', '\n'], " "), "removed from the library; the file is gone");
        }
    }
    Ok(())
}

/// `MEDIA_ROOTS`, colon-separated, as the reference reads it.
pub fn roots_from_env() -> Vec<PathBuf> {
    std::env::var("MEDIA_ROOTS")
        .unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_ids_are_the_references() {
        // sha256("a")[..32] — the reference's generateId("a").
        assert_eq!(row_id("a"), "ca978112ca1bbdcafac231b39a23dc4d");
    }

    #[test]
    fn show_folders_lose_their_release_dressing() {
        assert_eq!(
            clean_show_dir_name(
                "[Group] Naruto Shippuden Complete (001-500 + Movies) [1080p][HEVC]"
            ),
            "Naruto Shippuden"
        );
        assert_eq!(clean_show_dir_name("Dragon Ball Kai"), "Dragon Ball Kai");
    }

    #[test]
    fn the_show_and_season_come_from_the_folders_under_a_tv_root() {
        let roots = vec![
            PathBuf::from("/srv/media/movies"),
            PathBuf::from("/srv/media/tv"),
        ];
        assert_eq!(
            series_from_path(
                &roots,
                Path::new("/srv/media/tv/InuYasha/Season 04/Inuyasha - S04E01.mkv")
            ),
            Some(("InuYasha".to_owned(), Some(4)))
        );
        assert_eq!(
            series_from_path(&roots, Path::new("/srv/media/tv/Show/S02/e.mkv")),
            Some(("Show".to_owned(), Some(2)))
        );
        assert_eq!(
            series_from_path(&roots, Path::new("/srv/media/tv/Show/e.mkv")),
            None,
            "too shallow"
        );
        assert_eq!(
            series_from_path(&roots, Path::new("/srv/media/movies/A/B/c.mkv")),
            None,
            "not a tv root"
        );
    }
}
