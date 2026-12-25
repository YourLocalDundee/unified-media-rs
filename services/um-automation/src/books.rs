//! Books: find a release for each approved book, and move finished downloads into the Books folder.
//!
//! One job, two passes, every five minutes, finished downloads first so a long list of searches
//! never holds them back:
//!
//! 1. **Import.** Each `grabbed` book whose torrent has finished is moved by the client into
//!    `<books root>/<Author>/<Title (Year)>` (with ` (Audiobook)` for audiobooks), so the library
//!    holds the only copy. A torrent that disappeared before finishing is blocklisted and the book
//!    searched for again.
//! 2. **Grab.** Up to [`SEARCHES_PER_RUN`] `approved` books are searched for by title and author in
//!    the format asked for ([`um_rank::books`] decides what matches), and the best release goes to
//!    the download client. A book nothing was found for is searched again after
//!    [`RESEARCH_AFTER_MS`]. A release another book already holds is never grabbed again: one
//!    download fills one request.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tracing::{info, warn};
use um_clients::download::{AddTorrentPayload, TorrentDetail};
use um_clients::indexer::{IndexerService, SearchParams, SearchResult};
use um_db::queries::books::{self, BookRequest};
use um_db::{queries, writes, SqlitePool};
use um_rank::books::{pick, BookFormat, BookRelease, WantedBook};
use um_storage::sanitize_segment;

use crate::import::is_complete;

/// A book nothing was found for is searched again after this long.
pub const RESEARCH_AFTER_MS: i64 = 6 * 60 * 60 * 1000;

/// A download the client does not list yet is not gone: it takes the client a moment to show a
/// torrent it was just given, and the grab and import passes run back to back. Only after this
/// long is a missing download treated as removed.
pub const MISSING_GRACE_MS: i64 = 15 * 60 * 1000;

/// How many books one run searches for. A search takes about a minute (three queries across the
/// indexers), and the job does not start again until a run ends; without a cap a long list of
/// requests keeps finished downloads waiting for hours.
pub const SEARCHES_PER_RUN: usize = 10;

/// A download the client reports as stalled (no data coming in, or still waiting for the
/// torrent's metadata) this long after it was grabbed has nobody to download from.
pub const STALLED_AFTER_MS: i64 = 30 * 60 * 1000;

/// A stalled book is searched for a live release at most this often, and at most
/// [`STALLED_SEARCHES_PER_RUN`] of them in one run.
pub const RESEARCH_STALLED_AFTER_MS: i64 = 60 * 60 * 1000;
pub const STALLED_SEARCHES_PER_RUN: usize = 5;

/// Where a book's files go: `<root>/<Author>/<Title (Year)>`, audiobooks marked as such.
pub fn target_dir(root: &Path, book: &BookRequest) -> PathBuf {
    let author = book
        .author
        .as_deref()
        .map(sanitize_segment)
        .filter(|author| !author.trim().is_empty())
        .unwrap_or_else(|| "Unknown Author".to_string());
    let mut title = sanitize_segment(&book.title);
    if let Some(year) = book.year {
        title = format!("{title} ({year})");
    }
    if book.format == "audiobook" {
        title.push_str(" (Audiobook)");
    }
    root.join(author).join(title)
}

/// Run both passes, returning how many books moved forward.
pub async fn run(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn TorrentDetail,
    root: &Path,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let imported = import(pool, indexer, client, root, now_ms).await?;
    let grabbed = grab(pool, indexer, client, now_ms).await?;
    Ok(imported + grabbed)
}

/// Releases never to grab: the blocklist.
async fn blocked_hashes(pool: &SqlitePool) -> anyhow::Result<HashSet<String>> {
    Ok(queries::grab_blocklist::all(pool)
        .await?
        .into_iter()
        .map(|entry| entry.info_hash.to_lowercase())
        .collect())
}

/// Releases other books already hold. One torrent filling two requests would have the client
/// moved back and forth between their two folders, and deleting one would delete the other.
async fn held_hashes(pool: &SqlitePool) -> anyhow::Result<HashSet<String>> {
    let mut held = HashSet::new();
    for status in ["grabbed", "available"] {
        held.extend(
            books::with_status(pool, status)
                .await?
                .into_iter()
                .filter_map(|book| book.info_hash)
                .filter(|hash| !hash.is_empty())
                .map(|hash| hash.to_lowercase()),
        );
    }
    Ok(held)
}

/// Whether a release may be grabbed. One without a hash cannot be found again in the download
/// client, so it would be taken for missing and grabbed again on every run.
fn is_usable(hash: &str, blocked: &HashSet<String>, held: &HashSet<String>) -> bool {
    !hash.is_empty() && !blocked.contains(hash) && !held.contains(hash)
}

/// The best release for `book` that is neither blocked nor held by another book.
async fn find_release(
    indexer: &IndexerService,
    book: &BookRequest,
    format: BookFormat,
    blocked: &HashSet<String>,
    held: &HashSet<String>,
) -> Option<SearchResult> {
    let results: Vec<SearchResult> = search(indexer, book, format)
        .await
        .into_iter()
        .filter(|result| is_usable(&release_hash(result), blocked, held))
        .collect();
    let releases: Vec<BookRelease<'_>> = results
        .iter()
        .map(|result| BookRelease {
            title: &result.title,
            categories: &result.categories,
            size: result.size,
            seeders: result.seeders,
        })
        .collect();
    let wanted = WantedBook {
        title: &book.title,
        author: book.author.as_deref(),
        format,
    };
    let best = pick(&wanted, &releases)?;
    results.into_iter().nth(best)
}

/// Hand a release to the download client under the books category.
async fn send(client: &dyn TorrentDetail, release: &SearchResult) -> anyhow::Result<()> {
    let url = if release.magnet_url.is_empty() {
        release.download_url.clone()
    } else {
        release.magnet_url.clone()
    };
    client
        .add_torrent(&AddTorrentPayload {
            urls: Some(url),
            category: Some("books".to_string()),
            ..AddTorrentPayload::default()
        })
        .await?;
    Ok(())
}

async fn grab(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn TorrentDetail,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let waiting = books::with_status(pool, "approved").await?;
    if waiting.is_empty() {
        return Ok(0);
    }
    let blocked = blocked_hashes(pool).await?;
    let mut held = held_hashes(pool).await?;

    let mut grabbed = 0;
    let mut searched = 0;
    for book in waiting {
        if book
            .last_searched_at
            .is_some_and(|at| now_ms - at < RESEARCH_AFTER_MS)
        {
            continue;
        }
        if searched == SEARCHES_PER_RUN {
            break;
        }
        searched += 1;
        let Some(format) = BookFormat::parse(&book.format) else {
            continue;
        };
        let Some(best) = find_release(indexer, &book, format, &blocked, &held).await else {
            info!(book = book.id, title = %book.title, "no release for this book yet");
            books::searched(pool, book.id, now_ms).await?;
            continue;
        };
        if let Err(err) = send(client, &best).await {
            warn!(book = book.id, error = %err, "could not add the book's torrent");
            books::searched(pool, book.id, now_ms).await?;
            continue;
        }
        let info_hash = release_hash(&best);
        held.insert(info_hash.clone());
        books::grabbed(
            pool,
            book.id,
            &best.title,
            &info_hash,
            &best.indexer_name,
            now_ms,
        )
        .await?;
        info!(book = book.id, title = %book.title, release = %best.title, "grabbed a book");
        grabbed += 1;
    }
    Ok(grabbed)
}

/// A release's info hash, lowercased: the indexer's own, else read from its magnet link or guid.
fn release_hash(result: &SearchResult) -> String {
    um_clients::indexer::infohash::resolve_info_hash(
        Some(&result.info_hash),
        &result.magnet_url,
        &result.guid,
    )
    .to_lowercase()
}

/// Title with the author's surname, title with the format's word, then the title alone; results
/// de-duplicated by hash.
async fn search(
    indexer: &IndexerService,
    book: &BookRequest,
    format: BookFormat,
) -> Vec<SearchResult> {
    let mut queries = Vec::new();
    if let Some(surname) = book
        .author
        .as_deref()
        .and_then(|author| author.split_whitespace().last())
    {
        queries.push(format!("{} {surname}", book.title));
    }
    // The format's own word finds what a bare title buries under films of the same name.
    queries.push(format!(
        "{} {}",
        book.title,
        match format {
            BookFormat::Ebook => "epub",
            BookFormat::Audiobook => "audiobook",
        }
    ));
    queries.push(book.title.clone());

    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for query in queries {
        match indexer
            .search(&SearchParams {
                q: Some(query),
                cats: Some(format.categories().to_string()),
                ..SearchParams::default()
            })
            .await
        {
            Ok(results) => {
                for result in results {
                    let key = if result.info_hash.is_empty() {
                        result.title.clone()
                    } else {
                        result.info_hash.to_lowercase()
                    };
                    if seen.insert(key) {
                        found.push(result);
                    }
                }
            }
            Err(err) => warn!(book = book.id, error = %err, "book search failed"),
        }
    }
    found
}

async fn import(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn TorrentDetail,
    root: &Path,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let downloading = books::with_status(pool, "grabbed").await?;
    if downloading.is_empty() {
        return Ok(0);
    }
    let torrents = match client.detailed_torrents().await {
        Ok(torrents) => torrents,
        Err(err) => {
            warn!(error = %err, "download client unavailable; no books moved this tick");
            return Ok(0);
        }
    };

    let mut imported = 0;
    let mut stalled: Vec<(BookRequest, String)> = Vec::new();
    for book in downloading {
        let Some(hash) = book.info_hash.as_deref().filter(|hash| !hash.is_empty()) else {
            books::regrab(pool, book.id, now_ms).await?;
            continue;
        };
        let Some(torrent) = torrents
            .iter()
            .find(|torrent| torrent.hash.eq_ignore_ascii_case(hash))
        else {
            if now_ms - book.updated_at < MISSING_GRACE_MS {
                continue;
            }
            // Gone before it finished: removed by hand, or reaped. Never this release again.
            writes::grab_blocklist::add(
                pool,
                hash,
                book.release_title.as_deref(),
                "book download disappeared before finishing",
                now_ms,
            )
            .await?;
            books::regrab(pool, book.id, now_ms).await?;
            info!(
                book = book.id,
                "the book's download disappeared; searching again"
            );
            continue;
        };
        if !is_complete(&torrent.state, torrent.progress) {
            if is_stalled(&torrent.state) && now_ms - book.updated_at >= STALLED_AFTER_MS {
                stalled.push((book, torrent.hash.clone()));
            }
            continue;
        }

        let target = target_dir(root, &book);
        // Done only once the client reports the files where they belong: asking it to move them
        // is not the same as their being there.
        if Path::new(&torrent.save_path) == target {
            books::available(pool, book.id, &target.to_string_lossy(), now_ms).await?;
            info!(book = book.id, title = %book.title, target = %target.display(), "book is in the library");
            imported += 1;
            continue;
        }
        // The client makes the folder itself, so it owns it and can write into it.
        if let Err(err) = client
            .set_location(
                std::slice::from_ref(&torrent.hash),
                &target.to_string_lossy(),
            )
            .await
        {
            warn!(book = book.id, error = %err, "could not move the book into the library");
            continue;
        }
        info!(book = book.id, target = %target.display(), "asked the client to move the book into the library");
    }
    unstall(pool, indexer, client, stalled, now_ms).await?;
    Ok(imported)
}

/// The client's states for a download getting nothing: no data flowing, or still waiting for the
/// torrent's metadata from peers that never come. One that stopped on an error gets nothing either.
fn is_stalled(state: &str) -> bool {
    matches!(
        state,
        "stalledDL" | "metaDL" | "forcedMetaDL" | "error" | "missingFiles"
    )
}

/// Stalled downloads must not hold up the rest. Each is searched for a live release, and swapped
/// for one when found: the stalled release is blocklisted and deleted with its files. Those with
/// no better release yet, or not due another search, go to the back of the client's queue so the
/// downloads behind them can start.
async fn unstall(
    pool: &SqlitePool,
    indexer: &IndexerService,
    client: &dyn TorrentDetail,
    stalled: Vec<(BookRequest, String)>,
    now_ms: i64,
) -> anyhow::Result<()> {
    if stalled.is_empty() {
        return Ok(());
    }
    let blocked = blocked_hashes(pool).await?;
    let mut held = held_hashes(pool).await?;
    let mut searched = 0;
    let mut to_back = Vec::new();
    for (book, hash) in stalled {
        let due = book
            .last_searched_at
            .is_none_or(|at| now_ms - at >= RESEARCH_STALLED_AFTER_MS);
        let format = BookFormat::parse(&book.format);
        if !due || searched == STALLED_SEARCHES_PER_RUN || format.is_none() {
            to_back.push(hash);
            continue;
        }
        searched += 1;
        let format = format.expect("checked above");
        let Some(better) = find_release(indexer, &book, format, &blocked, &held).await else {
            books::searched(pool, book.id, now_ms).await?;
            info!(book = book.id, title = %book.title, "download stalled; no other release yet");
            to_back.push(hash);
            continue;
        };
        if let Err(err) = send(client, &better).await {
            warn!(book = book.id, error = %err, "could not add the replacement release");
            books::searched(pool, book.id, now_ms).await?;
            to_back.push(hash);
            continue;
        }
        let new_hash = release_hash(&better);
        held.insert(new_hash.clone());
        writes::grab_blocklist::add(
            pool,
            &hash,
            book.release_title.as_deref(),
            "book download stalled; replaced by a live release",
            now_ms,
        )
        .await?;
        if let Err(err) = client
            .delete_torrents(std::slice::from_ref(&hash), true)
            .await
        {
            warn!(book = book.id, error = %err, "could not remove the stalled download");
        }
        books::grabbed(
            pool,
            book.id,
            &better.title,
            &new_hash,
            &better.indexer_name,
            now_ms,
        )
        .await?;
        info!(book = book.id, title = %book.title, release = %better.title, "stalled download replaced");
    }
    if !to_back.is_empty() {
        match client.queue_last(&to_back).await {
            Ok(()) => info!(
                count = to_back.len(),
                "stalled book downloads sent to the back of the queue"
            ),
            Err(err) => warn!(error = %err, "could not reorder the download queue"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(author: Option<&str>, year: Option<i64>, format: &str) -> BookRequest {
        BookRequest {
            id: 1,
            user_id: "u".into(),
            username: "u".into(),
            work_key: "OL1W".into(),
            title: "The Hobbit: There and Back Again".into(),
            author: author.map(str::to_owned),
            year,
            cover_id: None,
            format: format.into(),
            status: "grabbed".into(),
            release_title: None,
            info_hash: None,
            indexer: None,
            file_path: None,
            last_searched_at: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn a_release_that_could_not_be_found_again_is_never_grabbed() {
        let (blocked, held) = (
            HashSet::from(["bad".to_owned()]),
            HashSet::from(["mine".to_owned()]),
        );
        assert!(is_usable("aabb", &blocked, &held));
        for hash in ["", "bad", "mine"] {
            assert!(!is_usable(hash, &blocked, &held), "{hash:?}");
        }
    }

    #[test]
    fn a_download_that_stopped_on_an_error_is_replaced_like_a_stalled_one() {
        for state in ["error", "missingFiles", "stalledDL", "metaDL"] {
            assert!(is_stalled(state), "{state}");
        }
        assert!(!is_stalled("downloading") && !is_stalled("uploading"));
    }

    #[test]
    fn a_book_lands_under_its_author_and_title() {
        let root = Path::new("/srv/media/books");
        assert_eq!(
            target_dir(root, &book(Some("J.R.R. Tolkien"), Some(1937), "ebook")),
            root.join("J.R.R. Tolkien/The Hobbit- There and Back Again (1937)")
        );
        assert_eq!(
            target_dir(root, &book(None, None, "audiobook")),
            root.join("Unknown Author/The Hobbit- There and Back Again (Audiobook)")
        );
    }
}
