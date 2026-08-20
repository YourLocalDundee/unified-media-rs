//! Uindex — general public tracker, Cloudflare-gated, so it goes through FlareSolverr.
//!
//! Magnets are inline on the search page once solved. The selectors match the site's newer UI.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::html::{find_attr, find_text, parse_count, parse_size_binary, selector};
use super::js::encode_uri_component;
use super::mikan::btih_from_magnet;
use super::{NativeAdapter, SearchParams, SearchResult, Transport};
use crate::indexer::infohash::normalize_info_hash;

const SEARCH_URL: &str = "https://uindex.org/search.php";

fn map_category(id: &str) -> Option<&'static str> {
    Some(match id {
        "1" => "2000", // Movies
        "2" => "5000", // TV
        "3" => "1000", // Games
        "4" => "3000", // Music
        "5" => "4000", // Apps
        "6" => "6000", // XXX
        "7" => "5070", // Anime
        _ => return None,
    })
}

struct Selectors {
    row: Selector,
    magnet: Selector,
    title: Selector,
    category_link: Selector,
    size: Selector,
    seeders: Selector,
    leechers: Selector,
    uploaded: Selector,
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    row: selector("table.sr-table > tbody > tr"),
    magnet: selector("a.sr-magnet"),
    title: selector("a.sr-torrent-link"),
    category_link: selector("td.sr-col-cat a"),
    size: selector("td.sr-col-size"),
    seeders: selector("td.sr-col-seeders"),
    leechers: selector("td.sr-col-leechers"),
    uploaded: selector("td.sr-col-uploaded"),
});

/// The `c=` query parameter of a category href.
fn category_id(href: &str) -> Option<&str> {
    let start = href.find("c=")? + 2;
    let rest = &href[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

pub struct Uindex;

impl NativeAdapter for Uindex {
    fn search_type(&self) -> &'static str {
        "uindex"
    }

    fn indexer_name(&self) -> &'static str {
        "Uindex"
    }

    fn transport(&self) -> Transport {
        Transport::FlareSolverr
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{SEARCH_URL}?search={}&c=0",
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

                // The link's `title` attribute holds the untruncated name; its text is the
                // shortened one the page displays.
                let title = find_attr(row, &selectors.title, "title")
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| find_text(row, &selectors.title).trim().to_string());
                if title.is_empty() {
                    return None;
                }

                Some(SearchResult {
                    title,
                    info_hash,
                    magnet_url,
                    download_url: String::new(),
                    size: parse_size_binary(&find_text(row, &selectors.size)),
                    seeders: parse_count(find_text(row, &selectors.seeders).trim()),
                    leechers: parse_count(find_text(row, &selectors.leechers).trim()),
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: find_attr(row, &selectors.uploaded, "title")
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| find_text(row, &selectors.uploaded).trim().to_string()),
                    categories: find_attr(row, &selectors.category_link, "href")
                        .as_deref()
                        .and_then(category_id)
                        .and_then(map_category)
                        .map(|c| vec![c.to_string()])
                        .unwrap_or_default(),
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
