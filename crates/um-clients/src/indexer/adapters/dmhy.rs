//! dmhy — Taiwanese anime tracker, Cloudflare-gated, so it goes through FlareSolverr.
//!
//! One of only two Tier C candidates FlareSolverr actually clears; the rest were dropped because
//! wrapping a request that can never succeed is not worth an adapter. Magnets are inline on the
//! search page once solved.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::html::{find, find_attr, parse_count, parse_size_binary, selector, text};
use super::js::encode_uri_component;
use super::mikan::btih_from_magnet;
use super::{NativeAdapter, SearchParams, SearchResult, Transport};
use crate::indexer::infohash::normalize_info_hash;

const SEARCH_URL: &str = "https://share.dmhy.org/topics/list";

fn map_category(id: &str) -> Option<&'static str> {
    Some(match id {
        // Anime / Quarterly Complete / RAW
        "2" | "31" | "7" => "5070",
        "3" => "7000", // Manga
        "4" | "43" | "44" | "15" => "3000",
        "6" | "41" | "42" => "5000",
        "9" | "17" | "18" | "19" | "20" | "21" => "1000",
        _ => return None,
    })
}

struct Selectors {
    row: Selector,
    magnet: Selector,
    title: Selector,
    cell: Selector,
    date_span: Selector,
    category_link: Selector,
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    row: selector("table tbody tr"),
    magnet: selector(r#"a[href^="magnet:?"]"#),
    title: selector(r#"a[href^="/topics/view/"]"#),
    cell: selector("td"),
    date_span: selector("span"),
    category_link: selector("td:nth-child(2) a"),
});

/// The trailing `/{digits}` of a category href.
fn category_id(href: &str) -> Option<&str> {
    let (_, tail) = href.rsplit_once('/')?;
    (!tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit())).then_some(tail)
}

/// `magnetUrl.replace(/dn=(&|$)/, "dn=<title>$1")` — the site emits an empty `dn`, which is filled
/// in with the release title so the download client shows something useful.
fn fill_display_name(magnet: &str, title: &str) -> String {
    let encoded = encode_uri_component(title);
    let mut search_from = 0;
    while let Some(found) = magnet[search_from..].find("dn=") {
        let at = search_from + found;
        let after = at + 3;
        match magnet.as_bytes().get(after) {
            None => return format!("{}dn={encoded}", &magnet[..at]),
            Some(b'&') => {
                return format!("{}dn={encoded}&{}", &magnet[..at], &magnet[after + 1..]);
            }
            _ => search_from = after,
        }
    }
    magnet.to_string()
}

pub struct Dmhy;

impl NativeAdapter for Dmhy {
    fn search_type(&self) -> &'static str {
        "dmhy"
    }

    fn indexer_name(&self) -> &'static str {
        "dmhy"
    }

    fn transport(&self) -> Transport {
        Transport::FlareSolverr
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{SEARCH_URL}?keyword={}&sort_id=0&team_id=0&order=date-desc",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(body);
        let selectors = &*SELECTORS;

        document
            .select(&selectors.row)
            .filter_map(|row| {
                let magnet_url = find_attr(row, &selectors.magnet, "href")?;
                let info_hash = normalize_info_hash(btih_from_magnet(&magnet_url)?);

                let title = find(row, &selectors.title)
                    .iter()
                    .map(|node| text(*node))
                    .collect::<String>()
                    .trim()
                    .to_string();
                if title.is_empty() {
                    return None;
                }

                let cells = find(row, &selectors.cell);
                let cell_text =
                    |index: usize| cells.get(index).map(|cell| text(*cell)).unwrap_or_default();
                // The first cell hides the full timestamp in a span: "2026/07/12 14:27".
                let full_date = cells
                    .first()
                    .map(|cell| {
                        cell.select(&selectors.date_span)
                            .map(text)
                            .collect::<String>()
                    })
                    .unwrap_or_default()
                    .trim()
                    .to_string();

                Some(SearchResult {
                    magnet_url: fill_display_name(&magnet_url, &title),
                    download_url: String::new(),
                    size: parse_size_binary(cell_text(4).trim()),
                    seeders: parse_count(cell_text(5).trim()),
                    leechers: parse_count(cell_text(6).trim()),
                    indexer_name: self.indexer_name().to_string(),
                    // The site reports Taipei time and says so nowhere, so the offset is stamped on.
                    publish_date: if full_date.is_empty() {
                        String::new()
                    } else {
                        format!("{full_date} +08:00")
                    },
                    categories: find_attr(row, &selectors.category_link, "href")
                        .as_deref()
                        .and_then(category_id)
                        .and_then(map_category)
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
