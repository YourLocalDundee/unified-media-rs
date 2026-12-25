//! Import lists: following someone else's list so its titles arrive on their own.
//!
//! Ported from `app/src/lib/automation/import-lists.ts`. Two kinds of source:
//!
//! * **Trakt.** A list URL, whose entries already carry TMDB ids, so nothing has to be searched
//!   for. Needs a client id in `app_settings`.
//! * **RSS.** Any feed. Each item's title is parsed into a title and a year and resolved through
//!   TMDB search, using the list's configured media type as the hint — a feed says nothing about
//!   whether its titles are films or shows.
//!
//! As with [`um_collections`], every add is a long-term monitored item and every list keeps a
//! ledger, so a title is added at most once per list and removing it from the library later does not
//! bring it back on the next sync.
//!
//! A list is capped per sync. A watchlist with a thousand entries would otherwise spend the whole
//! tick in TMDB search, and the rest of it arrives six hours later either way.

use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use tracing::{info, warn};
use um_clients::tmdb::TmdbClient;
use um_clients::trakt::TraktClient;
use um_db::queries::import_lists::ImportList;
use um_db::writes::monitored_items::NewItem;
use um_db::{queries, writes, SqlitePool};

/// How much of one list is processed per sync.
const MAX_ITEMS_PER_SYNC: usize = 100;
/// A feed nobody is serving should not hold the sync open.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Each `<item>` or Atom `<entry>`, and the `<title>` inside it.
///
/// A regex rather than the XML parser used for Torznab, on purpose: this reads feeds from anywhere,
/// and a feed with a bare `&` in a title is common enough that a strict parser would reject whole
/// lists that the old app reads without complaint. Only the title is wanted, and it is taken from a known
/// position rather than from a document that has to be valid as a whole.
static FEED_ITEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:item|entry)\b[^>]*>(.*?)</(?:item|entry)>").expect("static pattern")
});
static ITEM_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<title\b[^>]*>(?:<!\[CDATA\[)?(.*?)(?:\]\]>)?</title>")
        .expect("static pattern")
});
/// A title followed by a four-digit year: `The Film (2021)`, `The.Film.2021.1080p`.
static TITLE_AND_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)^(.*?)[\s.(\[]+((?:19|20)[0-9]{2})\b").expect("static pattern")
});

/// A title from a feed, split into what TMDB search needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedTitle {
    pub title: String,
    pub year: Option<i32>,
}

/// Undo the few XML entities that show up in feed titles.
///
/// Deliberately the same short list as the old app. A feed that arrives double-encoded is a feed
/// problem, and expanding the list here would start changing titles that are already correct.
fn decode_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .trim()
        .to_string()
}

/// Split a feed title into a title and, when it carries one, a year.
pub fn parse_feed_title(raw: &str) -> FeedTitle {
    let decoded = decode_entities(raw);
    if let Some(captures) = TITLE_AND_YEAR.captures(&decoded) {
        return FeedTitle {
            title: tidy(&captures[1]),
            year: captures[2].parse().ok(),
        };
    }
    FeedTitle {
        title: tidy(&decoded),
        year: None,
    }
}

/// Dots and underscores are word separators in a scene-style name.
fn tidy(title: &str) -> String {
    title
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every item title in a feed, up to the per-sync cap.
pub fn feed_titles(xml: &str) -> Vec<String> {
    FEED_ITEM
        .captures_iter(xml)
        .filter_map(|item| {
            ITEM_TITLE
                .captures(&item[1])
                .map(|title| title[1].trim().to_string())
        })
        .take(MAX_ITEMS_PER_SYNC)
        .collect()
}

/// One title a list wants monitored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub tmdb_id: i64,
    /// `movie` or `tv`.
    pub media_type: &'static str,
}

/// The clients a sync needs. Trakt is optional: a deployment with no client id configured can
/// still run RSS lists.
pub struct Sources<'a> {
    pub http: &'a reqwest::Client,
    pub tmdb: &'a TmdbClient,
    pub trakt: Option<&'a TraktClient>,
}

/// Read a list and turn it into TMDB ids.
async fn candidates(sources: &Sources<'_>, list: &ImportList) -> anyhow::Result<Vec<Candidate>> {
    if list.list_type == "trakt" {
        let trakt = sources
            .trakt
            .ok_or_else(|| anyhow::anyhow!("Trakt client id not configured"))?;
        return Ok(trakt
            .list(&list.url)
            .await?
            .into_iter()
            .map(|entry| Candidate {
                tmdb_id: entry.tmdb_id,
                media_type: entry.media_type,
            })
            .collect());
    }

    let response = sources
        .http
        .get(&list.url)
        .timeout(FETCH_TIMEOUT)
        .send()
        .await?;
    if !response.status().is_success() {
        anyhow::bail!("RSS HTTP {}", response.status().as_u16());
    }
    let xml = response.text().await?;

    let wants_tv = list.media_type == "tv";
    let mut found = Vec::new();
    for raw in feed_titles(&xml) {
        let parsed = parse_feed_title(&raw);
        if parsed.title.is_empty() {
            continue;
        }
        // A feed carries no ids, so the list's configured media type is the only hint there is.
        let hit = if wants_tv {
            sources
                .tmdb
                .search_tv(&parsed.title, parsed.year)
                .await
                .map(|show| show.id)
        } else {
            sources
                .tmdb
                .search_movie(&parsed.title, parsed.year)
                .await
                .map(|movie| movie.id)
        };
        // One title nobody can resolve does not spoil the rest of the feed.
        if let Some(tmdb_id) = hit {
            found.push(Candidate {
                tmdb_id,
                media_type: if wants_tv { "tv" } else { "movie" },
            });
        }
    }
    Ok(found)
}

/// The title and year a monitored item is created with.
async fn resolve(tmdb: &TmdbClient, candidate: Candidate) -> Option<(String, Option<i64>)> {
    if candidate.media_type == "movie" {
        let movie = tmdb.movie(candidate.tmdb_id).await.ok()?;
        let year = um_collections::release_year(Some(&movie.release_date));
        Some((movie.title, year))
    } else {
        let show = tmdb.tv(candidate.tmdb_id).await.ok()?;
        let year = um_collections::release_year(Some(&show.first_air_date));
        Some((show.name, year))
    }
}

/// Sync one list, returning how many titles it added.
pub async fn sync_one(
    pool: &SqlitePool,
    sources: &Sources<'_>,
    list: &ImportList,
    now_ms: i64,
) -> anyhow::Result<u64> {
    Ok(sync_counted(pool, sources, list, now_ms).await?.added)
}

/// What one sync of a list came to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Synced {
    pub added: u64,
    /// The titles looked at, already known ones included.
    pub seen: u64,
}

/// [`sync_one`], also saying how many titles the list held.
pub async fn sync_counted(
    pool: &SqlitePool,
    sources: &Sources<'_>,
    list: &ImportList,
    now_ms: i64,
) -> anyhow::Result<Synced> {
    let candidates = match candidates(sources, list).await {
        Ok(candidates) => candidates,
        Err(err) => {
            let message = err.to_string();
            warn!(list = %list.name, error = %message, "import list sync failed");
            writes::import_lists::record_sync_error(pool, list.id, now_ms, &message).await?;
            return Ok(Synced::default());
        }
    };

    let mut known: HashSet<(i64, String)> = queries::import_lists::ledger(pool, list.id)
        .await?
        .into_iter()
        .collect();

    let mut added = 0;
    let mut seen = 0;
    for candidate in candidates.into_iter().take(MAX_ITEMS_PER_SYNC) {
        seen += 1;
        if known.contains(&(candidate.tmdb_id, candidate.media_type.to_string())) {
            continue;
        }
        // A title TMDB cannot resolve is left for the next sync rather than ledgered, since there is
        // no name to monitor it under.
        let Some((title, year)) = resolve(sources.tmdb, candidate).await else {
            continue;
        };

        writes::monitored_items::create(
            pool,
            &NewItem {
                media_type: candidate.media_type,
                title: &title,
                tmdb_id: Some(candidate.tmdb_id),
                year,
                quality_profile_id: list.quality_profile_id,
                scope_type: if candidate.media_type == "movie" {
                    "movie"
                } else {
                    "full"
                },
                scope_key: um_rank::compute_scope_key(candidate.media_type, None, None, None)
                    .as_str(),
                // A list import narrows nothing and constrains nothing.
                ..Default::default()
            },
            now_ms,
        )
        .await?;
        writes::import_lists::remember(
            pool,
            list.id,
            candidate.tmdb_id,
            candidate.media_type,
            now_ms,
        )
        .await?;
        // Kept in step with the row, so two feed titles that resolve to the same TMDB id inside one
        // sync count once — which is what happens when a feed lists a film twice under two names.
        known.insert((candidate.tmdb_id, candidate.media_type.to_string()));
        added += 1;
    }

    writes::import_lists::record_sync(pool, list.id, now_ms, added as i64).await?;
    if added > 0 {
        info!(list = %list.name, added, "import list added new titles");
    }
    Ok(Synced { added, seen })
}

/// Sync every enabled list. One list failing does not stop the others.
pub async fn sync_all(
    pool: &SqlitePool,
    sources: &Sources<'_>,
    now_ms: i64,
) -> anyhow::Result<u64> {
    let lists = queries::import_lists::enabled(pool).await?;
    let mut total = 0;
    for list in lists {
        match sync_one(pool, sources, &list, now_ms).await {
            Ok(added) => total += added,
            Err(err) => warn!(
                list = %list.name,
                error = %err,
                "import list errored; continuing with the rest"
            ),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_with_a_year_in_brackets_splits_cleanly() {
        assert_eq!(
            parse_feed_title("Arrival (2016)"),
            FeedTitle {
                title: "Arrival".to_string(),
                year: Some(2016)
            }
        );
    }

    #[test]
    fn a_scene_style_title_reads_as_words() {
        assert_eq!(
            parse_feed_title("The.Big.Film.2021.1080p.WEB-DL"),
            FeedTitle {
                title: "The Big Film".to_string(),
                year: Some(2021)
            }
        );
    }

    #[test]
    fn a_title_with_no_year_keeps_all_of_itself() {
        assert_eq!(
            parse_feed_title("Some Documentary"),
            FeedTitle {
                title: "Some Documentary".to_string(),
                year: None
            }
        );
        // A number that is not a plausible year is part of the title.
        assert_eq!(
            parse_feed_title("Ocean's 11"),
            FeedTitle {
                title: "Ocean's 11".to_string(),
                year: None
            }
        );
    }

    #[test]
    fn entities_are_decoded_before_the_title_is_searched_for() {
        assert_eq!(
            parse_feed_title("Fire &amp; Ice (1983)").title,
            "Fire & Ice"
        );
        assert_eq!(
            parse_feed_title("Ocean&#039;s Eleven").title,
            "Ocean's Eleven"
        );
        assert_eq!(
            parse_feed_title("&quot;Quoted&quot; Film").title,
            "\"Quoted\" Film"
        );
    }

    #[test]
    fn every_item_in_a_feed_gives_up_its_title() {
        let xml = r#"
            <rss><channel>
              <title>The Feed Itself</title>
              <item><title>Arrival (2016)</title><link>http://example/1</link></item>
              <item><link>http://example/2</link></item>
              <item><title><![CDATA[Dune (2021)]]></title></item>
            </channel></rss>
        "#;
        // The channel's own title is not an item, and an item with no title is skipped.
        assert_eq!(feed_titles(xml), ["Arrival (2016)", "Dune (2021)"]);
    }

    #[test]
    fn an_atom_feed_reads_the_same_way() {
        let xml = r#"<feed><entry><title>Arrival (2016)</title></entry></feed>"#;
        assert_eq!(feed_titles(xml), ["Arrival (2016)"]);
    }

    #[test]
    fn a_feed_with_a_bare_ampersand_still_parses() {
        // Invalid XML, and common. A strict parser would reject the whole list.
        let xml = r#"<rss><item><title>Fire & Ice (1983)</title></item></rss>"#;
        assert_eq!(feed_titles(xml), ["Fire & Ice (1983)"]);
    }

    #[test]
    fn a_huge_feed_is_capped() {
        let items: String = (0..500)
            .map(|n| format!("<item><title>Film {n} (2020)</title></item>"))
            .collect();
        assert_eq!(feed_titles(&items).len(), MAX_ITEMS_PER_SYNC);
    }
}
