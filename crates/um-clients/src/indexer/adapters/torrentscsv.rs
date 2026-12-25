//! Torrents-CSV — general-purpose public search engine with a JSON API.
//!
//! No account, no FlareSolverr, and no category data at all, so results are left unclassified
//! rather than guessing a category the source does not provide.

use serde::Deserialize;

use super::js::{encode_uri_component, to_utc_string};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};

const SEARCH_URL: &str = "https://torrents-csv.com/service/search";

const TRACKERS: &str = "tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=udp%3A%2F%2Fopen.stealth.si%3A80%2Fannounce&tr=udp%3A%2F%2Ftracker.torrent.eu.org%3A451%2Fannounce";

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default, deserialize_with = "super::js::rows")]
    torrents: Option<Vec<Row>>,
}

#[derive(Debug, Deserialize)]
struct Row {
    #[serde(default)]
    infohash: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    created_unix: i64,
    #[serde(default)]
    seeders: u32,
    #[serde(default)]
    leechers: u32,
}

pub struct TorrentsCsv;

impl NativeAdapter for TorrentsCsv {
    fn search_type(&self) -> &'static str {
        "torrentscsv"
    }

    fn indexer_name(&self) -> &'static str {
        "TorrentsCSV"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!("{SEARCH_URL}?q={}", encode_uri_component(q)))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(response) = serde_json::from_str::<Response>(body) else {
            return Vec::new();
        };
        response
            .torrents
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                let info_hash = row.infohash.to_lowercase();
                SearchResult {
                    magnet_url: format!(
                        "magnet:?xt=urn:btih:{info_hash}&dn={}&{TRACKERS}",
                        encode_uri_component(&row.name)
                    ),
                    title: row.name,
                    info_hash,
                    download_url: String::new(),
                    size: row.size_bytes,
                    seeders: row.seeders,
                    leechers: row.leechers,
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: to_utc_string(row.created_unix),
                    categories: Vec::new(),
                    ..SearchResult::default()
                }
            })
            .collect()
    }
}
