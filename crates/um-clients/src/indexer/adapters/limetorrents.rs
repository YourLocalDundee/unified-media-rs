//! LimeTorrents — general public tracker, HTML scrape.
//!
//! Each row's download icon links straight at `itorrents.net/torrent/{HASH}.torrent`, so the info
//! hash is on the search page itself and no detail-page hop is needed.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::html::{find, find_attr, find_text, parse_count, parse_size_binary, selector, text};
use super::js::encode_uri_component;
use super::{NativeAdapter, SearchParams, SearchResult};

const BASE_URL: &str = "https://www.limetorrents.fun";

fn map_category(name: &str) -> Option<&'static str> {
    Some(match name {
        "tv shows" => "5000",
        "movies" => "2000",
        "music" => "3000",
        "anime" => "5070",
        "e-books" => "7000",
        _ => return None,
    })
}

struct Selectors {
    row: Selector,
    itorrents_link: Selector,
    title_link: Selector,
    cell: Selector,
    seeders: Selector,
    leechers: Selector,
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    row: selector(".table2 > tbody > tr[bgcolor]"),
    itorrents_link: selector(r#"a[href*="itorrents"]"#),
    title_link: selector("div.tt-name > a"),
    cell: selector("td"),
    seeders: selector(".tdseed"),
    leechers: selector(".tdleech"),
});

/// The 40-hex info hash out of an `itorrents.net/torrent/{HASH}.torrent` link.
fn hash_from_itorrents(href: &str) -> Option<String> {
    let start = href.find("/torrent/")? + "/torrent/".len();
    let candidate = href.get(start..start + 40)?;
    candidate
        .chars()
        .all(|c| c.is_ascii_hexdigit())
        .then(|| candidate.to_lowercase())
}

/// `dateText.match(/in (.+)$/i)` — the category trails the date as "… in TV shows".
pub(super) fn after_in(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(3)).find_map(|i| {
        text.get(i..i + 3)
            .filter(|window| window.eq_ignore_ascii_case("in "))
            .and_then(|_| text.get(i + 3..))
            .filter(|rest| !rest.is_empty())
    })
}

pub struct LimeTorrents;

impl NativeAdapter for LimeTorrents {
    fn search_type(&self) -> &'static str {
        "limetorrents"
    }

    fn indexer_name(&self) -> &'static str {
        "LimeTorrents"
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{BASE_URL}/search/all/{}/seeds/1/",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(body);
        let selectors = &*SELECTORS;

        document
            .select(&selectors.row)
            .filter_map(|row| {
                let href = find_attr(row, &selectors.itorrents_link, "href")?;
                let info_hash = hash_from_itorrents(&href)?;

                // The last link in the name cell is the release title; earlier ones are decorations.
                let title = find(row, &selectors.title_link)
                    .last()
                    .map(|link| text(*link).trim().to_string())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "Untitled".to_string());

                let cells = find(row, &selectors.cell);
                let cell_text = |index: usize| {
                    cells
                        .get(index)
                        .map(|cell| text(*cell).trim().to_string())
                        .unwrap_or_default()
                };
                let date_text = cell_text(1);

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
                    categories: after_in(&date_text)
                        .map(|c| c.trim().to_lowercase())
                        .as_deref()
                        .and_then(map_category)
                        .map(|c| vec![c.to_string()])
                        .unwrap_or_default(),
                    publish_date: date_text,
                    title,
                    info_hash,
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
