//! The importer: getting a finished download into the library.
//!
//! Ported from `app/src/lib/automation/importer.ts`. The grab loop hands a torrent to the download
//! client and stops there; this is what closes the gap between "the file exists somewhere" and "it
//! is in the library and the person who asked for it has been told".
//!
//! Every path in here obeys the contract in [`um_storage`], and a media type with no configured
//! root is refused rather than placed at a guessed path.
//!
//! Three routes in, tried in this order:
//!
//! 1. **The client still has it and it has finished.** The client moves the files itself, which
//!    costs nothing and needs no copy — the primary path.
//! 2. **The torrent is gone, but the title is already in the library.** Someone imported it by
//!    hand, or the scanner found it first. The item is marked imported and nothing is moved.
//! 3. **The torrent is gone and the title is not in the library.** The finished-downloads directory
//!    is searched for something that matches the release name, and the best match is moved into
//!    the library (the reference hard-linked it, which left a second name behind in downloads).
//!
//! An item that matches none of the three is left `grabbed` and looked at again next tick.
//!
//! **The duplicate-grab resolver runs first**, as in the old app. The import job in `main.rs` calls
//! [`crate::dedupe::resolve`] before [`run`], so an item with two finished downloads is down to one
//! by the time anything is placed. A failure there is logged and the latest grab is imported.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use tracing::{info, warn};
use um_clients::notify::MediaAvailable;
use um_db::{queries, writes, SqlitePool};

use crate::client::TorrentMover;
use crate::notify::NotifySink;
use crate::scan::LibraryScanner;
use um_storage::{MediaKind, MediaRoots};

/// Client states that mean the download is finished and every byte is on disk.
const COMPLETE_STATES: [&str; 7] = [
    "uploading",
    "stalledUP",
    "forcedUP",
    "pausedUP",
    // v5 renamed pausedUP.
    "stoppedUP",
    "queuedUP",
    "checkingUP",
];

/// How many significant tokens of the release name a directory has to share before it is accepted
/// as the same release. Four is high enough that two unrelated films never collide and low enough
/// that a renamed or re-packed directory still matches.
const MIN_MATCH_SCORE: usize = 4;

/// A token shorter than this carries no information — "the", "of", "s01".
const MIN_TOKEN_LENGTH: usize = 3;

/// Whether a torrent has everything on disk.
///
/// Progress is checked as well as state, because a torrent paused at 100% is finished whatever
/// bucket the client files it under.
pub fn is_complete(state: &str, progress: f64) -> bool {
    COMPLETE_STATES.contains(&state) || progress >= 1.0
}

/// Reduce a release name or a directory name to comparable tokens.
///
/// Trackers prepend their own name (`www.SomeSite.org    -    `) and groups prepend theirs
/// (`[GroupName] `), and the same release is punctuated with dots on one side and spaces on the
/// other. All of that is noise for matching and none of it is worth failing over.
pub fn normalise_name(name: &str) -> String {
    let trimmed = strip_group_prefix(strip_site_prefix(name));
    let mut out = String::with_capacity(trimmed.len());
    for c in trimmed.chars() {
        match c {
            '.' | '_' | '-' | '[' | ']' | '(' | ')' => out.push(' '),
            c => out.extend(c.to_lowercase()),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip a leading `www.site.tld  -  `, which several trackers add to every name they serve.
fn strip_site_prefix(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    if !lower.starts_with("www.") {
        return name;
    }
    // The prefix runs to the first space, then any run of spaces and dashes before the real name.
    let Some(space) = name.find(' ') else {
        return name;
    };
    let rest = name[space..].trim_start_matches([' ', '-']);
    if rest.is_empty() {
        name
    } else {
        rest
    }
}

/// Strip a leading `[Group] `.
fn strip_group_prefix(name: &str) -> &str {
    let Some(rest) = name.strip_prefix('[') else {
        return name;
    };
    match rest.find(']') {
        Some(close) => rest[close + 1..].trim_start(),
        None => name,
    }
}

/// How many significant tokens of `release` appear in `entry`.
pub fn match_score(release: &str, entry: &str) -> usize {
    let entry = normalise_name(entry);
    normalise_name(release)
        .split(' ')
        .filter(|token| token.len() >= MIN_TOKEN_LENGTH)
        .filter(|token| entry.contains(*token))
        .count()
}

/// The season and episode marks in a release name (`s01`, `s01e05`), sorted.
pub(crate) fn episode_marks(name: &str) -> Vec<String> {
    let mut marks: Vec<String> = normalise_name(name)
        .split(' ')
        .filter(|token| EPISODE_MARK.is_match(token))
        .map(str::to_owned)
        .collect();
    marks.sort();
    marks.dedup();
    marks
}

static EPISODE_MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^s\d{1,2}(e\d{1,3})*$").expect("episode mark"));
static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(19|20)\d{2}$").expect("year"));

/// Whether an entry carries a release's title and year, and the same season and episode.
///
/// The rest of a release name (resolution, source, codec, group) is shared by any number of other
/// films, so sharing that says nothing.
fn is_same_title(release: &str, entry: &str) -> bool {
    let (release_name, entry_name) = (normalise_name(release), normalise_name(entry));
    let words = |name: &str| -> Vec<String> {
        name.split(' ')
            .map(|word| word.chars().filter(|c| c.is_alphanumeric()).collect())
            .filter(|word: &String| !word.is_empty())
            .collect()
    };
    let (wanted, there) = (words(&release_name), words(&entry_name));
    // Up to and including the year or the episode; a title can itself start with a year.
    let end = wanted
        .iter()
        .skip(1)
        .position(|word| YEAR.is_match(word) || EPISODE_MARK.is_match(word))
        .map_or(wanted.len(), |at| at + 2);
    wanted[..end].iter().all(|word| there.contains(word))
        && episode_marks(release) == episode_marks(entry)
}

/// The entry that best matches a release name, or `None` when none is close enough.
///
/// Ties keep the first entry seen, so a directory listing that changes order does not change which
/// of two equally-good matches is taken.
pub fn best_match<'a>(release_title: &str, entries: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<(&str, usize)> = None;
    for entry in entries {
        if !is_same_title(release_title, entry) {
            continue;
        }
        let score = match_score(release_title, entry);
        if score >= MIN_MATCH_SCORE && best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((entry, score));
        }
    }
    best.map(|(entry, _)| entry)
}

/// Everything the importer needs from its surroundings.
pub struct Importer<'a> {
    pub roots: &'a MediaRoots,
    /// Where the download client leaves finished content, as this container sees it.
    pub downloads_complete: &'a Path,
    pub client: &'a dyn TorrentMover,
    pub scanner: &'a dyn LibraryScanner,
    pub sink: &'a dyn NotifySink,
}

/// Run one import pass, returning how many items reached the library.
pub async fn run(pool: &SqlitePool, importer: &Importer<'_>, now_ms: i64) -> anyhow::Result<u64> {
    let grabbed = queries::monitored_items::grabbed(pool).await?;
    if grabbed.is_empty() {
        return Ok(0);
    }

    // Superseded rows are excluded on both sides: a release the duplicate resolver already deleted
    // can still hold the highest grabbed_at, and following it would strand the item on a torrent
    // that no longer exists.
    let live: HashMap<i64, um_db::queries::grab_history::GrabbedLink> =
        queries::grab_history::grabbed_links(pool)
            .await?
            .into_iter()
            .map(|link| (link.item_id, link))
            .collect();

    let torrents = match importer.client.list_torrents().await {
        Ok(torrents) => torrents,
        Err(err) => {
            warn!(error = %err, "download client unavailable; nothing imported this tick");
            return Ok(0);
        }
    };
    let by_hash: HashMap<String, (&str, f64)> = torrents
        .iter()
        .map(|torrent| {
            (
                torrent.hash.to_lowercase(),
                (torrent.state.as_str(), torrent.progress),
            )
        })
        .collect();

    let mut imported = 0;
    let mut notifications: Vec<MediaAvailable> = Vec::new();

    for item in grabbed {
        let link = live.get(&item.id);
        let hash = link
            .map(|link| link.info_hash.as_str())
            .filter(|hash| !hash.is_empty());
        let torrent = hash.and_then(|hash| by_hash.get(&hash.to_lowercase()));

        let placed = match (hash, torrent) {
            // Route 1: the client still has it.
            (Some(hash), Some((state, progress))) => {
                if !is_complete(state, *progress) {
                    continue;
                }
                match place_with_client(importer, &item, hash).await {
                    Ok(true) => true,
                    Ok(false) => continue,
                    Err(err) => {
                        warn!(item_id = item.id, error = %err, "could not move the download");
                        continue;
                    }
                }
            }
            // Routes 2 and 3: the torrent has departed, or was never matched to a hash.
            _ => match place_without_client(pool, importer, &item).await {
                Ok(Placement::Done) => true,
                // One item's disk trouble must not hold up the ones behind it.
                Err(err) => {
                    warn!(item_id = item.id, error = %err, "could not place the finished download");
                    continue;
                }
                Ok(Placement::NotYet) => {
                    info!(
                        item_id = item.id,
                        "not with the download client and not in the library yet"
                    );
                    continue;
                }
            },
        };

        if !placed {
            continue;
        }

        writes::monitored_items::set_status(pool, item.id, "imported", now_ms).await?;
        if let Some(tmdb_id) = item.tmdb_id {
            notifications.extend(
                mark_requests_available(
                    pool,
                    tmdb_id,
                    &item.r#type,
                    item.download_completed_at.unwrap_or(now_ms),
                )
                .await?,
            );
        }
        imported += 1;
    }

    // After the loop, so a webhook that takes its timeout to fail cannot hold up an import.
    importer.sink.send_all(&notifications).await;
    Ok(imported)
}

/// Whether the departed-torrent routes got the item into the library.
enum Placement {
    Done,
    NotYet,
}

/// Route 1: ask the client to move the files, then have the library index them.
///
/// `Ok(false)` means there is nowhere configured to put this media type, which is a
/// misconfiguration to fix rather than a path to invent.
async fn place_with_client(
    importer: &Importer<'_>,
    item: &um_models::MonitoredItem,
    hash: &str,
) -> anyhow::Result<bool> {
    let Some(target) = target_for(importer.roots, item) else {
        warn!(
            item_id = item.id,
            media_type = %item.r#type,
            "no configured media root for this type; refusing to place it anywhere"
        );
        return Ok(false);
    };

    importer
        .client
        .move_torrent(hash, &target.to_string_lossy())
        .await?;
    // The client reports the move before its filesystem work is finished, so the scanner waits a
    // moment first; what it still cannot see is picked up by the library-scan job.
    importer.scanner.scan(&target).await;
    info!(item_id = item.id, target = %target.display(), "moved into the library");
    Ok(true)
}

/// Routes 2 and 3, in that order: already in the library, or findable in finished downloads.
async fn place_without_client(
    pool: &SqlitePool,
    importer: &Importer<'_>,
    item: &um_models::MonitoredItem,
) -> anyhow::Result<Placement> {
    // Route 2: the scanner or a human got there first.
    if let Some(tmdb_id) = item.tmdb_id {
        // Unless that is the copy an upgrade is still replacing.
        if crate::availability::has_arrived(pool, item, tmdb_id).await?
            && !crate::upgrade::replacement_outstanding(pool, item.id).await?
        {
            info!(item_id = item.id, tmdb_id, "already in the library");
            return Ok(Placement::Done);
        }
    }

    // Route 3: find it among the finished downloads.
    let Some(link) = queries::grab_history::latest_live_for_item(pool, item.id).await? else {
        return Ok(Placement::NotYet);
    };
    let Ok(entries) = std::fs::read_dir(importer.downloads_complete) else {
        return Ok(Placement::NotYet);
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let borrowed: Vec<&str> = names.iter().map(String::as_str).collect();
    let Some(matched) = best_match(&link.release_title, &borrowed) else {
        return Ok(Placement::NotYet);
    };

    let Some(target) = target_for(importer.roots, item) else {
        warn!(
            item_id = item.id,
            media_type = %item.r#type,
            "no configured media root for this type; refusing to place it anywhere"
        );
        return Ok(Placement::NotYet);
    };

    let source = importer.downloads_complete.join(matched);
    if !move_into(&source, &target)? {
        warn!(
            item_id = item.id,
            source = %source.display(),
            "the finished download holds no video; left where it is"
        );
        return Ok(Placement::NotYet);
    }
    importer.scanner.scan(&target).await;
    info!(
        item_id = item.id,
        source = %source.display(),
        target = %target.display(),
        "placed from finished downloads"
    );
    Ok(Placement::Done)
}

fn target_for(roots: &MediaRoots, item: &um_models::MonitoredItem) -> Option<PathBuf> {
    roots.target_dir(MediaKind::of(&item.r#type), &item.title, item.year)
}

/// Move a finished download into the library, so the library holds the only copy. `false` when it
/// holds no video (an unpacked archive, say), and then nothing is touched.
///
/// The reference hard-linked here, leaving the download folder with a second name for the same
/// data; when the library's name was later deleted, the data stayed on disk under the other one.
/// A rename is as free as a link on one filesystem; across filesystems it is a copy and then a
/// delete. Folders inside the release (one per season) are kept. What is left of it once its videos
/// have gone (samples, text files) is removed with it.
fn move_into(source: &Path, target: &Path) -> std::io::Result<bool> {
    if source.is_dir() {
        let mut videos = Vec::new();
        find_videos(source, &mut videos)?;
        for video in &videos {
            let inside = video.strip_prefix(source).unwrap_or(video);
            move_file(video, &target.join(inside))?;
        }
        if videos.is_empty() {
            return Ok(false);
        }
        // Only once every video is safely in the library.
        std::fs::remove_dir_all(source)?;
        return Ok(true);
    }

    let Some(name) = source.file_name().filter(|_| um_storage::is_video(source)) else {
        return Ok(false);
    };
    move_file(source, &target.join(name))?;
    Ok(true)
}

/// Every video in a release, samples aside. A folder that cannot be read is an error: what is in it
/// would be deleted with the rest.
fn find_videos(folder: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        let name = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "sample" && name != "samples" {
                find_videos(&path, found)?;
            }
        } else if um_storage::is_video(&path) && name != "sample" && !name.ends_with("-sample") {
            found.push(path);
        }
    }
    Ok(())
}

/// Move one file, never over another: a file already there may be a different release's.
fn move_file(source: &Path, wanted: &Path) -> std::io::Result<()> {
    if let Some(folder) = wanted.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let destination = free_name(wanted);
    if std::fs::rename(source, &destination).is_ok() {
        return Ok(());
    }
    // Copied under a name the scanner does not index, so half a file is never taken for the film.
    let mut partial = destination.clone().into_os_string();
    partial.push(".part");
    let partial = PathBuf::from(partial);
    if let Err(err) =
        std::fs::copy(source, &partial).and_then(|_| std::fs::rename(&partial, &destination))
    {
        let _ = std::fs::remove_file(&partial);
        return Err(err);
    }
    std::fs::remove_file(source)
}

/// The path itself, or with a number after its name when something is already there.
fn free_name(wanted: &Path) -> PathBuf {
    let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
    let ending = wanted
        .extension()
        .map(|ending| format!(".{}", ending.to_string_lossy()))
        .unwrap_or_default();
    std::iter::once(wanted.to_owned())
        .chain((2..).map(|n| wanted.with_file_name(format!("{stem} ({n}){ending}"))))
        .find(|path| std::fs::symlink_metadata(path).is_err())
        .expect("an endless list of names")
}

/// Flip this title's approved requests to available, returning who to tell.
///
/// The notifications are read before the update, in the status the rows are still in, so a second
/// path over the same title finds nothing and notifies nobody twice.
///
/// A quick request's 48-hour window is set here, from when the download finished (or now, when
/// that was never recorded). The reference left it to the availability sweep, which only looks at
/// items still waiting to be imported, so a quick request this path finished never expired.
async fn mark_requests_available(
    pool: &SqlitePool,
    tmdb_id: i64,
    monitored_type: &str,
    completed_at: i64,
) -> anyhow::Result<Vec<MediaAvailable>> {
    let request_type = match MediaKind::of(monitored_type) {
        MediaKind::Movie => "movie",
        MediaKind::Tv => "tv",
    };
    let waiting =
        queries::media_requests::awaiting_availability(pool, tmdb_id, request_type, "approved")
            .await?;
    let moved = writes::media_requests::mark_available(
        pool,
        tmdb_id,
        request_type,
        completed_at,
        completed_at + crate::availability::AUTO_DELETE_MS,
    )
    .await?;
    if moved == 0 {
        return Ok(Vec::new());
    }
    Ok(waiting
        .into_iter()
        .map(|request| MediaAvailable {
            title: request.title,
            year: request.year,
            media_type: request_type.to_string(),
            tmdb_id,
            poster_path: request.poster_path,
            requested_by: request.requested_by,
            user_id: request.user_id,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_torrent_is_recognised_in_every_upload_state() {
        for state in COMPLETE_STATES {
            assert!(is_complete(state, 1.0), "{state}");
        }
    }

    #[test]
    fn a_torrent_that_is_still_going_is_not_finished() {
        for state in ["downloading", "stalledDL", "metaDL", "queuedDL", "error"] {
            assert!(!is_complete(state, 0.5), "{state}");
        }
    }

    #[test]
    fn full_progress_counts_even_in_a_state_that_does_not() {
        // Paused at 100%: every byte is on disk whatever bucket the client files it under.
        assert!(is_complete("pausedDL", 1.0));
    }

    #[test]
    fn a_tracker_prefix_does_not_stop_a_release_matching_itself() {
        let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
        let entry = "www.UIndex.org    -    Arrival.2016.1080p.BluRay.x264-GROUP";
        assert_eq!(normalise_name(entry), normalise_name(release));
    }

    #[test]
    fn a_group_prefix_is_stripped_too() {
        assert_eq!(
            normalise_name("[SubGroup] Show - 01 [1080p]"),
            "show 01 1080p"
        );
    }

    #[test]
    fn dots_and_spaces_are_the_same_release() {
        assert_eq!(
            normalise_name("Arrival.2016.1080p.BluRay"),
            normalise_name("Arrival 2016 1080p BluRay")
        );
    }

    #[test]
    fn the_best_match_is_the_one_sharing_the_most_of_the_release_name() {
        let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
        let entries = [
            "Some.Other.Film.2019.1080p.WEB-DL",
            "Arrival.2016.1080p.BluRay.x264-GROUP",
            "Arrival.2016.720p.HDTV",
        ];
        assert_eq!(
            best_match(release, &entries),
            Some("Arrival.2016.1080p.BluRay.x264-GROUP")
        );
    }

    #[test]
    fn a_directory_that_only_half_matches_is_not_accepted() {
        // Two shared tokens out of a release name is a coincidence, not the same download.
        let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
        assert_eq!(best_match(release, &["Arrival.Of.The.Birds.2012"]), None);
        assert_eq!(best_match(release, &[]), None);
    }

    #[test]
    fn short_tokens_do_not_count_towards_a_match() {
        // "of", "the", "a" appear in nearly every name; matching on them would match anything.
        let release = "A.B.Of.The.2016";
        assert_eq!(best_match(release, &["Something.Of.The.Other"]), None);
    }

    #[test]
    fn a_finished_download_is_moved_into_the_library_not_linked() {
        let disk = tempfile::tempdir().expect("tempdir");
        let release = disk.path().join("downloads/Show.S01E01.1080p-GRP");
        let target = disk.path().join("tv/Show");
        std::fs::create_dir_all(release.join("Sample")).expect("mkdir");
        std::fs::create_dir_all(&target).expect("mkdir");
        std::fs::write(release.join("show.s01e01.mkv"), b"episode").expect("write");
        std::fs::write(release.join("release.nfo"), b"x").expect("write");
        std::fs::write(release.join("Sample/readme.txt"), b"x").expect("write");

        assert!(move_into(&release, &target).expect("move"));

        assert_eq!(
            std::fs::read(target.join("show.s01e01.mkv")).expect("read"),
            b"episode"
        );
        assert!(
            !release.exists(),
            "nothing of the release is left in downloads"
        );
        assert!(
            !target.join("release.nfo").exists(),
            "only the video comes across"
        );

        // A single file, not a folder.
        let single = disk.path().join("downloads/film.mkv");
        std::fs::write(&single, b"film").expect("write");
        assert!(move_into(&single, &target).expect("move"));
        assert!(target.join("film.mkv").exists() && !single.exists());
    }

    #[test]
    fn videos_inside_a_releases_own_folders_are_moved_not_deleted() {
        let disk = tempfile::tempdir().expect("tempdir");
        let release = disk.path().join("downloads/Show.S01-S02");
        let target = disk.path().join("tv/Show");
        for file in ["Season 1/e1.mkv", "Season 2/e1.m2ts", "Sample/sample.mkv"] {
            let path = release.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, file).expect("write");
        }

        assert!(move_into(&release, &target).expect("move"));
        assert!(target.join("Season 1/e1.mkv").exists());
        assert!(target.join("Season 2/e1.m2ts").exists());
        assert!(!target.join("Sample").exists() && !release.exists());
    }

    #[test]
    fn a_release_with_no_video_is_left_where_it_is() {
        let disk = tempfile::tempdir().expect("tempdir");
        let release = disk.path().join("downloads/Film.2020");
        std::fs::create_dir_all(&release).expect("mkdir");
        std::fs::write(release.join("film.rar"), b"packed").expect("write");

        assert!(!move_into(&release, &disk.path().join("movies/Film")).expect("move"));
        assert!(release.join("film.rar").exists());
    }

    #[test]
    fn a_file_already_in_the_library_is_not_overwritten() {
        let disk = tempfile::tempdir().expect("tempdir");
        let target = disk.path().join("tv/Show");
        std::fs::create_dir_all(&target).expect("mkdir");
        std::fs::write(target.join("01.mkv"), b"old").expect("write");
        let source = disk.path().join("01.mkv");
        std::fs::write(&source, b"new").expect("write");

        assert!(move_into(&source, &target).expect("move"));
        let read = |name: &str| std::fs::read(target.join(name)).expect("read");
        assert_eq!(read("01.mkv"), b"old");
        assert_eq!(read("01 (2).mkv"), b"new");
    }

    #[test]
    fn sharing_everything_but_the_title_is_not_a_match() {
        let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
        for other in [
            "Moonlight.2016.1080p.BluRay.x264-GROUP",
            "Arrival.1996.1080p.BluRay.x264-GROUP",
        ] {
            assert_eq!(best_match(release, &[other]), None, "{other}");
        }
        let episode = "Show.S01E02.1080p.WEB-DL.x264-GROUP";
        assert_eq!(
            best_match(episode, &["Show.S01E03.1080p.WEB-DL.x264-GROUP"]),
            None
        );
        let spaced = "Show S01E02 1080p WEB-DL x264-GROUP";
        assert_eq!(best_match(episode, &[spaced]), Some(spaced));
    }
}
