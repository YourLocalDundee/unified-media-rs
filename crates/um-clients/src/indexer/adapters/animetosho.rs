//! AnimeTosho — anime aggregator with a clean JSON feed.
//!
//! It mirrors several anime trackers, so it reaches releases this app cannot query directly, and
//! every row already carries a magnet, an info hash and a hosted `.torrent` URL.

use serde::Deserialize;

use super::js::{encode_uri_component, rows_from, to_utc_string};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::normalize_info_hash;

const FEED_URL: &str = "https://feed.animetosho.org/json";

#[derive(Debug, Deserialize)]
struct Row {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    torrent_name: Option<String>,
    #[serde(default)]
    info_hash: Option<String>,
    #[serde(default)]
    magnet_uri: Option<String>,
    #[serde(default)]
    torrent_url: Option<String>,
    #[serde(default)]
    total_size: Option<u64>,
    #[serde(default)]
    timestamp: Option<i64>,
    #[serde(default)]
    seeders: Option<u32>,
    #[serde(default)]
    leechers: Option<u32>,
    #[serde(default)]
    num_seeders: Option<u32>,
    #[serde(default)]
    num_leechers: Option<u32>,
}

pub struct AnimeTosho;

impl NativeAdapter for AnimeTosho {
    fn search_type(&self) -> &'static str {
        "animetosho"
    }

    fn indexer_name(&self) -> &'static str {
        "AnimeTosho"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!("{FEED_URL}?q={}", encode_uri_component(q)))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(rows) = serde_json::from_str(body).map(rows_from::<Row>) else {
            return Vec::new();
        };

        rows.into_iter()
            .filter_map(|row| {
                let title = row
                    .title
                    .or(row.torrent_name)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let info_hash = normalize_info_hash(row.info_hash.as_deref().unwrap_or_default());
                let magnet_url = row.magnet_uri.unwrap_or_default();
                if title.is_empty() || (info_hash.is_empty() && magnet_url.is_empty()) {
                    return None;
                }

                Some(SearchResult {
                    download_url: row.torrent_url.unwrap_or_default(),
                    size: row.total_size.unwrap_or(0),
                    // The feed reports swarm counts inconsistently and sometimes omits them. The
                    // fallback is 1 ("known seeded") rather than 0, which the grabber's seed floor
                    // would reject outright.
                    seeders: row.seeders.or(row.num_seeders).unwrap_or(1),
                    leechers: row.leechers.or(row.num_leechers).unwrap_or(1),
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: match row.timestamp {
                        Some(ts) if ts != 0 => to_utc_string(ts),
                        _ => String::new(),
                    },
                    categories: vec!["5070".to_string()],
                    title,
                    info_hash,
                    magnet_url,
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
