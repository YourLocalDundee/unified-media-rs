//! Shana Project — anime tracker, HTML scrape.
//!
//! Each row's download button links straight to a `.torrent` on the search page itself. There is no
//! magnet and no info hash anywhere, so download-URL-only results are expected here rather than a
//! sign the scrape broke; they land in the fan-out's hash-less bucket and are kept as they are.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::html::{find, find_attr, find_text, parse_size_binary, selector, text};
use super::js::encode_uri_component;
use super::{NativeAdapter, SearchParams, SearchResult};

const BASE_URL: &str = "https://www.shanaproject.com";

struct Selectors {
    row: Selector,
    download: Selector,
    title: Selector,
    size: Selector,
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    row: selector(r#"div.grid_12 > div[id^="rel"]"#),
    download: selector(r#"a[href^="/download/"]"#),
    title: selector("div.release_leftover > div.release_text_contents"),
    size: selector("div.release_size"),
});

pub struct ShanaProject;

impl NativeAdapter for ShanaProject {
    fn search_type(&self) -> &'static str {
        "shanaproject"
    }

    fn indexer_name(&self) -> &'static str {
        "Shana Project"
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{BASE_URL}/search/?title={}&subber=&sort=date&dir=Descending",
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
                    .first()
                    .map(|node| text(*node).trim().to_string())
                    .filter(|t| !t.is_empty())?;

                Some(SearchResult {
                    title,
                    info_hash: String::new(),
                    magnet_url: String::new(),
                    download_url: format!("{BASE_URL}{href}"),
                    size: parse_size_binary(find_text(row, &selectors.size).trim()),
                    seeders: 1,
                    leechers: 1,
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: String::new(),
                    categories: vec!["5070".to_string()],
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
