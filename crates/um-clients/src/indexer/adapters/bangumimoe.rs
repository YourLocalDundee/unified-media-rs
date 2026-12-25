//! Bangumi Moe — anime-focused public tracker with a JSON API that takes a POST, not a REST GET.
//! The response carries a ready-made `magnet` field.

use serde::Deserialize;

use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};

const SEARCH_URL: &str = "https://bangumi.moe/api/v2/torrent/search";

/// bangumi.moe's own `category_tag_id` values (Mongo ObjectIds) mapped onto the standard Torznab
/// IDs used elsewhere. An unrecognised tag is left unclassified.
fn map_category(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "549ef207fe682f7549f1ea90" => "5070", // Anime
        "54967e14ff43b99e284d0bf7" => "5070", // Anime Pack
        "549cc9369310bc7d04cddf9f" => "2000", // Anime Movie
        "549eef6ffe682f7549f1ea8b" => "3000", // Music
        "549eefebfe682f7549f1ea8c" => "7000", // Comic
        _ => return None,
    })
}

/// Sizes here carry both decimal and binary units, unlike Nyaa's binary-only feed.
fn parse_size(raw: &str) -> u64 {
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
        // No bare "B": the old app's pattern is `[KMGT]i?B`, which cannot produce one.
        "KB" => 1000.0,
        "KIB" => 1024.0,
        "MB" => 1000f64.powi(2),
        "MIB" => 1024f64.powi(2),
        "GB" => 1000f64.powi(3),
        "GIB" => 1024f64.powi(3),
        "TB" => 1000f64.powi(4),
        "TIB" => 1024f64.powi(4),
        _ => return 0,
    };
    (value * multiplier).round() as u64
}

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default, deserialize_with = "super::js::rows")]
    torrents: Option<Vec<Torrent>>,
}

#[derive(Debug, Deserialize)]
struct Torrent {
    #[serde(default)]
    title: String,
    #[serde(default)]
    magnet: String,
    #[serde(rename = "infoHash", default)]
    info_hash: String,
    #[serde(default)]
    category_tag_id: String,
    #[serde(default)]
    size: String,
    #[serde(default)]
    seeders: u32,
    #[serde(default)]
    leechers: u32,
    #[serde(default)]
    publish_time: String,
}

pub struct BangumiMoe;

impl NativeAdapter for BangumiMoe {
    fn search_type(&self) -> &'static str {
        "bangumimoe"
    }

    fn indexer_name(&self) -> &'static str {
        "Bangumi Moe"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        params.q.as_ref()?;
        Some(SEARCH_URL.to_string())
    }

    fn json_body(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(serde_json::json!({ "query": q }).to_string())
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(response) = serde_json::from_str::<Response>(body) else {
            return Vec::new();
        };
        response
            .torrents
            .unwrap_or_default()
            .into_iter()
            .map(|torrent| SearchResult {
                title: torrent.title,
                info_hash: torrent.info_hash.to_lowercase(),
                magnet_url: torrent.magnet,
                download_url: String::new(),
                size: parse_size(&torrent.size),
                seeders: torrent.seeders,
                leechers: torrent.leechers,
                indexer_name: self.indexer_name().to_string(),
                publish_date: torrent.publish_time,
                categories: map_category(&torrent.category_tag_id)
                    .map(|c| vec![c.to_string()])
                    .unwrap_or_default(),
                ..SearchResult::default()
            })
            .collect()
    }
}
