//! Mikan — Chinese anime tracker, HTML scrape.
//!
//! Magnets are inline on the search results page in a `data-clipboard-text` attribute, so one
//! request is enough. The site exposes no swarm counts at all, hence 1/1 with the same "known
//! seeded, not a literal count" caveat the Internet Archive adapter carries.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::html::{find_attr, find_text, parse_size_binary, selector, text};
use super::js::encode_uri_component;
use super::{NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::normalize_info_hash;

const SEARCH_URL: &str = "https://mikanani.me/Home/Search";

struct Selectors {
    row: Selector,
    magnet: Selector,
    title: Selector,
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    row: selector("table.table-striped tbody tr"),
    magnet: selector("a[data-clipboard-text]"),
    title: selector(r#"a[href^="/Home/Episode/"]"#),
});

/// `urn:btih:([0-9a-fA-F]{40}|[2-7A-Z]{32})` case-insensitively.
pub(super) fn btih_from_magnet(magnet: &str) -> Option<&str> {
    let lower = magnet.to_lowercase();
    let start = lower.find("urn:btih:")? + "urn:btih:".len();
    let rest = magnet.get(start..)?;
    let hex = rest
        .get(..40)
        .filter(|c| c.chars().all(|c| c.is_ascii_hexdigit()));
    if let Some(hex) = hex {
        return Some(hex);
    }
    rest.get(..32).filter(|c| {
        c.chars()
            .all(|c| c.is_ascii_alphabetic() || ('2'..='7').contains(&c))
    })
}

/// `(\d{4}/\d{1,2}/\d{1,2}\s+\d{1,2}:\d{2})` — the site's own date format, taken verbatim.
fn find_date(text: &str) -> Option<String> {
    let bytes = text.as_bytes();

    /// Consume between `min` and `max` digits from `from`, returning the end offset.
    fn digits(bytes: &[u8], from: usize, min: usize, max: usize) -> Option<usize> {
        let mut end = from;
        while end < bytes.len() && bytes[end].is_ascii_digit() && end - from < max {
            end += 1;
        }
        (end - from >= min).then_some(end)
    }

    /// One attempt at `start`. `None` means "not here", and the caller moves on rather than giving
    /// up on the whole string.
    fn attempt(bytes: &[u8], start: usize) -> Option<usize> {
        let mut cursor = digits(bytes, start, 4, 4)?;
        if bytes.get(cursor) != Some(&b'/') {
            return None;
        }
        cursor = digits(bytes, cursor + 1, 1, 2)?;
        if bytes.get(cursor) != Some(&b'/') {
            return None;
        }
        cursor = digits(bytes, cursor + 1, 1, 2)?;

        let space_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor == space_start {
            return None;
        }

        cursor = digits(bytes, cursor, 1, 2)?;
        if bytes.get(cursor) != Some(&b':') {
            return None;
        }
        digits(bytes, cursor + 1, 2, 2)
    }

    (0..bytes.len()).find_map(|start| attempt(bytes, start).map(|end| text[start..end].to_string()))
}

pub struct Mikan;

impl NativeAdapter for Mikan {
    fn search_type(&self) -> &'static str {
        "mikan"
    }

    fn indexer_name(&self) -> &'static str {
        "Mikan"
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{SEARCH_URL}?searchstr={}",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(body);
        let selectors = &*SELECTORS;

        document
            .select(&selectors.row)
            .filter_map(|row| {
                let magnet_url = find_attr(row, &selectors.magnet, "data-clipboard-text")?;
                let info_hash = normalize_info_hash(btih_from_magnet(&magnet_url)?);

                let title = find_text(row, &selectors.title).trim().to_string();
                let row_text = text(row);

                Some(SearchResult {
                    title: if title.is_empty() {
                        "Untitled".to_string()
                    } else {
                        title
                    },
                    info_hash,
                    magnet_url,
                    download_url: String::new(),
                    size: parse_size_binary(&row_text),
                    seeders: 1,
                    leechers: 1,
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: find_date(&row_text).unwrap_or_default(),
                    categories: vec!["5070".to_string()],
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
