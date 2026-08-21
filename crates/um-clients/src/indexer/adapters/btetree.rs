//! BT.etree — live-music (bootleg FLAC) tracker, HTML scrape.
//!
//! The community serves plain `.torrent` files through `download.php` rather than magnets, and no
//! info hash appears anywhere on the page — getting one would mean downloading and bencode-parsing
//! the torrent itself. Download-URL-only results are expected here.
//!
//! The site put itself behind Cloudflare at some point after the adapter was written, and a plain
//! fetch has answered every request with an interstitial since — which is why it went quietly dead
//! rather than loudly broken. FlareSolverr clears the challenge, so it goes straight through the
//! solver.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::html::{find, find_attr, parse_count, parse_size_binary, selector, text};
use super::js::encode_uri_component;
use super::{NativeAdapter, SearchParams, SearchResult, Transport};

const BASE_URL: &str = "https://bt.etree.org";

struct Selectors {
    row: Selector,
    download: Selector,
    title: Selector,
    cell: Selector,
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    row: selector(r##"table[bgcolor="#CCCCCC"] tbody tr"##),
    download: selector(r#"a[href^="download.php"]"#),
    title: selector("a.details_link"),
    cell: selector("td"),
});

pub struct BtEtree;

impl NativeAdapter for BtEtree {
    fn search_type(&self) -> &'static str {
        "btetree"
    }

    fn indexer_name(&self) -> &'static str {
        "BT.etree"
    }

    fn transport(&self) -> Transport {
        Transport::FlareSolverr
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{BASE_URL}/?searchzzzz={}&cat=0&sort=seeders",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(body);
        let selectors = &*SELECTORS;

        document
            .select(&selectors.row)
            .filter_map(|row| {
                let href = find_attr(row, &selectors.download, "href")?;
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

                Some(SearchResult {
                    title,
                    info_hash: String::new(),
                    magnet_url: String::new(),
                    download_url: format!("{BASE_URL}/{href}"),
                    size: parse_size_binary(&cell_text(5)),
                    seeders: parse_count(cell_text(7).trim()),
                    leechers: parse_count(cell_text(8).trim()),
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: cell_text(4).trim().to_string(),
                    categories: vec!["3000".to_string()],
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
