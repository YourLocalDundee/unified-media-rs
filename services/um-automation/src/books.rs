//! Books: find a release for each approved book, and move finished downloads into the Books folder.
//!
//! One job, two passes, every five minutes:
//!
//! 1. **Grab.** Each `approved` book is searched for by title and author in the format asked for
//!    ([`um_rank::books`] decides what matches), and the best release goes to the download client.
//!    A book nothing was found for is searched again after [`RESEARCH_AFTER_MS`].
//! 2. **Import.** Each `grabbed` book whose torrent has finished is moved by the client into
//!    `<books root>/<Author>/<Title (Year)>` (with ` (Audiobook)` for audiobooks), so the library
//!    holds the only copy. A torrent that disappeared before finishing is blocklisted and the book
//!    searched for again.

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
    let grabbed = grab(pool, indexer, client, now_ms).await?;
    let imported = import(pool, client, root, now_ms).await?;
    Ok(grabbed + imported)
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
    let blocked: HashSet<String> = queries::grab_blocklist::all(pool)
        .await?
        .into_iter()
        .map(|entry| entry.info_hash.to_lowercase())
        .collect();

    let mut grabbed = 0;
    for book in waiting {
        if book
            .last_searched_at
            .is_some_and(|at| now_ms - at < RESEARCH_AFTER_MS)
        {
            continue;
        }
        let Some(format) = BookFormat::parse(&book.format) else {
            continue;
        };
        let results = search(indexer, &book, format).await;
        let results: Vec<SearchResult> = results
            .into_iter()
            .filter(|result| !blocked.contains(&result.info_hash.to_lowercase()))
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
        let Some(best) = pick(&wanted, &releases).map(|index| &results[index]) else {
            info!(book = book.id, title = %book.title, found = results.len(), "no release for this book yet");
            books::searched(pool, book.id, now_ms).await?;
            continue;
        };

        let url = if best.magnet_url.is_empty() {
            best.download_url.clone()
        } else {
            best.magnet_url.clone()
        };
        if let Err(err) = client
            .add_torrent(&AddTorrentPayload {
                urls: Some(url),
                category: Some("books".to_string()),
                ..AddTorrentPayload::default()
            })
            .await
        {
            warn!(book = book.id, error = %err, "could not add the book's torrent");
            books::searched(pool, book.id, now_ms).await?;
            continue;
        }
        let info_hash = um_clients::indexer::infohash::resolve_info_hash(
            Some(&best.info_hash),
            &best.magnet_url,
            &best.guid,
        );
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
    for book in downloading {
        let Some(hash) = book.info_hash.as_deref().filter(|hash| !hash.is_empty()) else {
            books::regrab(pool, book.id, now_ms).await?;
            continue;
        };
        let Some(torrent) = torrents
            .iter()
            .find(|torrent| torrent.hash.eq_ignore_ascii_case(hash))
        else {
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
            continue;
        }

        let target = target_dir(root, &book);
        std::fs::create_dir_all(&target)?;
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
        books::available(pool, book.id, &target.to_string_lossy(), now_ms).await?;
        info!(book = book.id, title = %book.title, target = %target.display(), "book moved into the library");
        imported += 1;
    }
    Ok(imported)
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
