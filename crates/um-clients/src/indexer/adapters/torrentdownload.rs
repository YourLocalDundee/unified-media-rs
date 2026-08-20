//! TorrentDownload — general meta-search engine, HTML scrape.
//!
//! Each row's detail link is literally `/{infoHash}/{slug}`, so like LimeTorrents the hash is on
//! the search page and no detail-page hop is needed.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::html::{find, find_text, parse_count, parse_size_binary, selector, text};
use super::js::encode_uri_component;
use super::{NativeAdapter, SearchParams, SearchResult};

const BASE_URL: &str = "https://www.torrentdownload.info";

fn map_category(name: &str) -> Option<&'static str> {
    Some(match name {
        "movies" | "movie" => "2000",
        "tv" | "television" => "5000",
        "anime" => "5070",
        "music" | "audio" => "3000",
        "games" | "game" => "1000",
        "apps" | "applications" | "software" => "4000",
        "books" | "ebooks" => "7000",
        "adult" | "xxx" => "6000",
        _ => return None,
    })
}

struct Selectors {
    row: Selector,
    title_link: Selector,
    category: Selector,
    cell: Selector,
    seeders: Selector,
    leechers: Selector,
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    row: selector("table.table2 > tbody > tr:has(span.smallish)"),
    title_link: selector("div.tt-name > a"),
    category: selector("span.smallish"),
    cell: selector("td"),
    seeders: selector(".tdseed"),
    leechers: selector(".tdleech"),
});

/// The info hash out of a `/{40-hex}/{slug}` href.
fn hash_from_href(href: &str) -> Option<String> {
    let rest = href.strip_prefix('/')?;
    let candidate = rest.get(..40)?;
    if !candidate.chars().all(|c| c.is_ascii_hexdigit()) || !rest[40..].starts_with('/') {
        return None;
    }
    Some(candidate.to_lowercase())
}

pub struct TorrentDownload;

impl NativeAdapter for TorrentDownload {
    fn search_type(&self) -> &'static str {
        "torrentdownload"
    }

    fn indexer_name(&self) -> &'static str {
        "TorrentDownload"
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!("{BASE_URL}/search?q={}", encode_uri_component(q)))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(body);
        let selectors = &*SELECTORS;

        document
            .select(&selectors.row)
            .filter_map(|row| {
                let link = find(row, &selectors.title_link).first().copied()?;
                let info_hash = hash_from_href(link.value().attr("href")?)?;
                let title = {
                    let trimmed = text(link).trim().to_string();
                    if trimmed.is_empty() {
                        "Untitled".to_string()
                    } else {
                        trimmed
                    }
                };

                // The category cell mixes in counts and separators; only the letters identify it.
                let category: String = find_text(row, &selectors.category)
                    .chars()
                    .filter(char::is_ascii_alphabetic)
                    .collect::<String>()
                    .to_lowercase();

                let cells = find(row, &selectors.cell);
                let cell_text =
                    |index: usize| cells.get(index).map(|cell| text(*cell)).unwrap_or_default();

                Some(SearchResult {
                    magnet_url: format!(
                        "magnet:?xt=urn:btih:{info_hash}&dn={}",
                        encode_uri_component(&title)
                    ),
                    download_url: String::new(),
                    size: parse_size_binary(&cell_text(2)),
                    seeders: parse_count(&find_text(row, &selectors.seeders)),
                    leechers: parse_count(&find_text(row, &selectors.leechers)),
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: cell_text(1).trim().to_string(),
                    categories: map_category(&category)
                        .map(|c| vec![c.to_string()])
                        .unwrap_or_default(),
                    title,
                    info_hash,
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
