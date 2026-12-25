//! SolidTorrents — general public search engine with a JSON API.
//!
//! The API returns an info hash but no magnet, so one is built from the hash plus the standard
//! tracker set, the same way the Torrents-CSV adapter does it.
//!
//! Their server was returning 5xx when the corpus was captured, so there is no recorded output to
//! check this against.

use serde::Deserialize;

use super::js::{date_string_to_utc_string, encode_uri_component};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::normalize_info_hash;

const SEARCH_URL: &str = "https://solidtorrents.to/api/v1/search";

const TRACKERS: &str = "tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=udp%3A%2F%2Fopen.stealth.si%3A80%2Fannounce&tr=udp%3A%2F%2Ftracker.torrent.eu.org%3A451%2Fannounce";

/// The site's own XXX bucket, dropped rather than surfaced.
const ADULT_CATEGORY: i64 = 5;

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default, deserialize_with = "super::js::rows")]
    results: Option<Vec<Row>>,
}

#[derive(Debug, Deserialize)]
struct Row {
    #[serde(default)]
    infohash: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    seeders: Option<u32>,
    #[serde(default)]
    leechers: Option<u32>,
    #[serde(default)]
    category: Option<i64>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
}

pub struct SolidTorrents;

impl NativeAdapter for SolidTorrents {
    fn search_type(&self) -> &'static str {
        "solidtorrents"
    }

    fn indexer_name(&self) -> &'static str {
        "SolidTorrents"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{SEARCH_URL}?q={}&sort=seeders",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(response) = serde_json::from_str::<Response>(body) else {
            return Vec::new();
        };

        response
            .results
            .unwrap_or_default()
            .into_iter()
            .filter_map(|row| {
                let title = row.title.unwrap_or_default().trim().to_string();
                let info_hash = normalize_info_hash(row.infohash.as_deref().unwrap_or_default());
                if title.is_empty() || info_hash.is_empty() {
                    return None;
                }
                if row.category == Some(ADULT_CATEGORY) {
                    return None;
                }
                Some(SearchResult {
                    magnet_url: format!(
                        "magnet:?xt=urn:btih:{info_hash}&dn={}&{TRACKERS}",
                        encode_uri_component(&title)
                    ),
                    download_url: String::new(),
                    size: row.size.unwrap_or(0),
                    seeders: row.seeders.unwrap_or(0),
                    leechers: row.leechers.unwrap_or(0),
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: match row.created_at {
                        Some(created) if !created.is_empty() => date_string_to_utc_string(&created),
                        _ => String::new(),
                    },
                    categories: Vec::new(),
                    title,
                    info_hash,
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
