//! SubsPlease — a single fansub group's tracker, with a public JSON API.
//!
//! Two shapes to be careful with. The response is an object keyed by show title rather than an
//! array, so entry order is the object's insertion order. And there are no swarm counts at all:
//! 0/0 below is an honest "unknown", the same choice the Internet Archive adapter makes.

use serde::Deserialize;

use super::js::{encode_uri_component, json_object_in_order};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::{js_parse_int_or_zero, normalize_info_hash};

const SEARCH_URL: &str = "https://subsplease.org/api/";

#[derive(Debug, Deserialize)]
struct Entry {
    #[serde(default)]
    show: String,
    #[serde(default)]
    episode: String,
    #[serde(default)]
    release_date: String,
    #[serde(default)]
    downloads: Vec<Download>,
}

#[derive(Debug, Deserialize)]
struct Download {
    #[serde(default)]
    res: String,
    #[serde(default)]
    magnet: String,
}

/// The BTIH out of a magnet. SubsPlease publishes Base32 hashes, so this normalises to canonical
/// hex — otherwise the same release from a hex-encoded source would never dedupe against it.
fn info_hash_from_magnet(magnet: &str) -> String {
    let Some(start) = magnet.to_lowercase().find("urn:btih:") else {
        return String::new();
    };
    let rest = &magnet[start + "urn:btih:".len()..];
    let candidate: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    let hex = candidate.len() == 40 && candidate.chars().all(|c| c.is_ascii_hexdigit());
    let base32 = candidate.len() == 32
        && candidate
            .chars()
            .all(|c| c.is_ascii_alphabetic() || ('2'..='7').contains(&c));
    if hex || base32 {
        normalize_info_hash(&candidate)
    } else {
        String::new()
    }
}

/// `xl` is the exact-length hint some magnets carry; it is the only size the API offers.
fn size_from_magnet(magnet: &str) -> u64 {
    for (key, value) in magnet
        .split(['?', '&'])
        .filter_map(|part| part.split_once('='))
    {
        if key == "xl" && value.chars().all(|c| c.is_ascii_digit()) && !value.is_empty() {
            return js_parse_int_or_zero(value);
        }
    }
    0
}

pub struct SubsPlease;

impl NativeAdapter for SubsPlease {
    fn search_type(&self) -> &'static str {
        "subsplease"
    }

    fn indexer_name(&self) -> &'static str {
        "SubsPlease"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{SEARCH_URL}?f=search&tz=UTC&s={}",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        // Zero matches come back as `[]`, not `{}`, which the object decode simply yields nothing
        // for.
        let entries: Vec<(String, Entry)> = json_object_in_order(body);
        let mut results = Vec::new();
        for (_, entry) in entries {
            for download in entry.downloads {
                let info_hash = info_hash_from_magnet(&download.magnet);
                if info_hash.is_empty() {
                    continue;
                }
                results.push(SearchResult {
                    title: format!("{} - {} [{}p]", entry.show, entry.episode, download.res),
                    size: size_from_magnet(&download.magnet),
                    magnet_url: download.magnet,
                    download_url: String::new(),
                    seeders: 0,
                    leechers: 0,
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: entry.release_date.clone(),
                    categories: vec!["5070".to_string()],
                    info_hash,
                    ..SearchResult::default()
                });
            }
        }
        results
    }
}
