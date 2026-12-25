//! Knaben — a meta-search over a large set of public trackers, POST JSON API.
//!
//! Each hit names the tracker it came from, so one query here reaches sites this app cannot query
//! directly: 1337x and friends are Cloudflare-gated to a plain fetch, but Knaben's own crawler
//! already holds their rows.
//!
//! `hide_unsafe` in the request plus the adult filtering below keep XXX results out.

use serde::Deserialize;

use super::js::date_string_to_utc_string;
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::normalize_info_hash;

const API_URL: &str = "https://api.knaben.org/v1";

/// The Newznab-standard 6000000 block is XXX. Knaben also carries free-text categories, so both are
/// checked and either one is enough to drop a hit.
const ADULT_CATEGORY_ID: i64 = 6_000_000;

fn is_adult_category(category: &str) -> bool {
    let lower = category.to_lowercase();
    ["xxx", "porn", "adult", "hentai"]
        .iter()
        .any(|word| contains_word(&lower, word))
}

/// `\b<word>\b` against an already-lowercased haystack.
pub(super) fn contains_word(haystack: &str, word: &str) -> bool {
    let is_word_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = haystack.as_bytes();
    haystack.match_indices(word).any(|(index, _)| {
        let before_ok = index == 0 || !is_word_byte(bytes[index - 1]);
        let after = index + word.len();
        let after_ok = after >= bytes.len() || !is_word_byte(bytes[after]);
        before_ok && after_ok
    })
}

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default, deserialize_with = "super::js::rows")]
    hits: Option<Vec<Hit>>,
}

#[derive(Debug, Deserialize)]
struct Hit {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    hash: Option<String>,
    #[serde(rename = "magnetUrl", default)]
    magnet_url: Option<String>,
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    bytes: Option<u64>,
    #[serde(default)]
    seeders: Option<u32>,
    #[serde(default)]
    peers: Option<u32>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(rename = "categoryId", default)]
    category_id: Option<Vec<i64>>,
}

pub struct Knaben;

impl NativeAdapter for Knaben {
    fn search_type(&self) -> &'static str {
        "knaben"
    }

    fn indexer_name(&self) -> &'static str {
        "Knaben"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        params.q.as_ref()?;
        Some(API_URL.to_string())
    }

    fn json_body(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(
            serde_json::json!({
                "search_type": "score",
                "search_field": "title",
                "query": q,
                "order_by": "seeders",
                "order_direction": "desc",
                "size": 100,
                "hide_unsafe": true,
            })
            .to_string(),
        )
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(response) = serde_json::from_str::<Response>(body) else {
            return Vec::new();
        };

        let mut results = Vec::new();
        for hit in response.hits.unwrap_or_default() {
            let title = hit.title.unwrap_or_default().trim().to_string();
            if title.is_empty() {
                continue;
            }
            let category_ids = hit.category_id.unwrap_or_default();
            if category_ids
                .iter()
                .any(|id| (id / 1_000_000) * 1_000_000 == ADULT_CATEGORY_ID)
            {
                continue;
            }
            if hit.category.as_deref().is_some_and(is_adult_category) {
                continue;
            }

            let info_hash = normalize_info_hash(hit.hash.as_deref().unwrap_or_default());
            let magnet_url = hit.magnet_url.unwrap_or_default();
            // Nothing to grab with: no hash and no magnet means the row is unusable.
            if info_hash.is_empty() && magnet_url.is_empty() {
                continue;
            }

            results.push(SearchResult {
                title,
                info_hash,
                magnet_url,
                download_url: hit.link.unwrap_or_default(),
                size: hit.bytes.unwrap_or(0),
                seeders: hit.seeders.unwrap_or(0),
                leechers: hit.peers.unwrap_or(0),
                indexer_name: self.indexer_name().to_string(),
                publish_date: match hit.date {
                    Some(date) if !date.is_empty() => date_string_to_utc_string(&date),
                    _ => String::new(),
                },
                categories: category_ids.iter().map(i64::to_string).collect(),
                ..SearchResult::default()
            });
        }
        results
    }
}
