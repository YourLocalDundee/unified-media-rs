//! TheRARBG — general public tracker with a JSON API reached through a `:format:json` path segment.
//!
//! The plain `.com` host is Cloudflare-gated; the `.to` host with the format suffix is not, which
//! is why this adapter needs no solver. Field names are single letters. No magnet is returned, so
//! one is built from the hash.

use serde::Deserialize;

use super::js::{encode_uri_component, rows_from, to_utc_string};
use super::knaben::contains_word;
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::normalize_info_hash;

const BASE_URL: &str = "https://therarbg.to";

const TRACKERS: &str = "tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=udp%3A%2F%2Fopen.stealth.si%3A80%2Fannounce&tr=udp%3A%2F%2Ftracker.torrent.eu.org%3A451%2Fannounce";

fn is_adult_category(category: &str) -> bool {
    let lower = category.to_lowercase();
    ["xxx", "porn", "adult", "hentai"]
        .iter()
        .any(|word| contains_word(&lower, word))
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Payload {
    Rows(Vec<serde_json::Value>),
    Wrapped {
        #[serde(default)]
        results: Option<Vec<serde_json::Value>>,
    },
}

#[derive(Debug, Deserialize)]
struct Row {
    /// name
    #[serde(default)]
    n: Option<String>,
    /// info hash
    #[serde(default)]
    h: Option<String>,
    /// size in bytes
    #[serde(default)]
    s: Option<u64>,
    /// seeders
    #[serde(default)]
    se: Option<u32>,
    /// leechers
    #[serde(default)]
    le: Option<u32>,
    /// added, Unix seconds
    #[serde(default)]
    a: Option<i64>,
    /// category
    #[serde(default)]
    c: Option<String>,
    /// imdb id
    #[serde(default)]
    i: Option<String>,
}

pub struct TheRarbg;

impl NativeAdapter for TheRarbg {
    fn search_type(&self) -> &'static str {
        "therarbg"
    }

    fn indexer_name(&self) -> &'static str {
        "TheRARBG"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{BASE_URL}/get-posts/keywords:{}:format:json/",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let rows = match serde_json::from_str::<Payload>(body) {
            Ok(Payload::Rows(rows)) => rows,
            Ok(Payload::Wrapped { results }) => results.unwrap_or_default(),
            Err(_) => return Vec::new(),
        };

        rows_from::<Row>(rows)
            .into_iter()
            .filter_map(|row| {
                let title = row.n.unwrap_or_default().trim().to_string();
                let info_hash = normalize_info_hash(row.h.as_deref().unwrap_or_default());
                if title.is_empty() || info_hash.is_empty() {
                    return None;
                }
                if row.c.as_deref().is_some_and(is_adult_category) {
                    return None;
                }
                Some(SearchResult {
                    magnet_url: format!(
                        "magnet:?xt=urn:btih:{info_hash}&dn={}&{TRACKERS}",
                        encode_uri_component(&title)
                    ),
                    download_url: String::new(),
                    size: row.s.unwrap_or(0),
                    seeders: row.se.unwrap_or(0),
                    leechers: row.le.unwrap_or(0),
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: match row.a {
                        Some(added) if added != 0 => to_utc_string(added),
                        _ => String::new(),
                    },
                    categories: Vec::new(),
                    imdb_id: row.i,
                    title,
                    info_hash,
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
