//! Nyaa — anime-focused public indexer with an RSS feed carrying `nyaa:` namespace extensions for
//! seeder, leecher, hash and size data.

use super::js::encode_uri_component;
use super::rss::{field, items};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::js_parse_int_or_zero;

const NYAA_RSS: &str = "https://nyaa.si/?page=rss";

pub struct Nyaa;

/// Parse a size string like `1.0 GiB` or `512 MiB` into bytes. Anything else is 0 — the feed is the
/// only source for size here, so a shape this does not recognise has no fallback.
pub(super) fn parse_binary_size(raw: &str) -> u64 {
    let trimmed = raw.trim();
    let split = trimmed
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit() && *c != '.')
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(split);
    let Ok(value) = number.parse::<f64>() else {
        return 0;
    };
    let multiplier = match unit.trim().to_ascii_uppercase().as_str() {
        "GIB" => 1024f64.powi(3),
        "MIB" => 1024f64.powi(2),
        "KIB" => 1024.0,
        "B" => 1.0,
        // The old app anchors its pattern with ^...$, so a trailing unit it does not know is no match.
        _ => return 0,
    };
    (value * multiplier).round() as u64
}

impl NativeAdapter for Nyaa {
    fn search_type(&self) -> &'static str {
        "nyaa"
    }

    fn indexer_name(&self) -> &'static str {
        "Nyaa"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Rss
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{NYAA_RSS}&q={}&c=0_0&f=0",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        items(body)
            .iter()
            .map(|item| {
                let title = field(item, "title").to_string();
                let info_hash = field(item, "nyaa:infoHash").to_lowercase();
                SearchResult {
                    magnet_url: if info_hash.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "magnet:?xt=urn:btih:{info_hash}&dn={}",
                            encode_uri_component(&title)
                        )
                    },
                    download_url: field(item, "link").to_string(),
                    size: parse_binary_size(field(item, "nyaa:size")),
                    seeders: js_parse_int_or_zero(field(item, "nyaa:seeders")) as u32,
                    leechers: js_parse_int_or_zero(field(item, "nyaa:leechers")) as u32,
                    indexer_name: self.indexer_name().to_string(),
                    // The feed's pubDate is not read on the old app, so neither is it here.
                    publish_date: String::new(),
                    categories: vec!["5070".to_string()],
                    title,
                    info_hash,
                    ..SearchResult::default()
                }
            })
            .collect()
    }
}
