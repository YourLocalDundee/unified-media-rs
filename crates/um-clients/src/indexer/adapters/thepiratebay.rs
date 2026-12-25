//! The Pirate Bay, through apibay.org — the unofficial JSON API the site's own front end uses.
//!
//! apibay.org is not Cloudflare-gated even though thepiratebay.org is, which is why this hits the
//! API host directly rather than any TPB domain.

use serde::Deserialize;

use super::js::{encode_uri_component, rows_from, to_utc_string};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::js_parse_int_or_zero;

const APIBAY_URL: &str = "https://apibay.org/q.php";

/// A query with no matches comes back as one sentinel row with id `0`, which has to be dropped
/// rather than passed on as a real if useless result.
const NO_RESULT_SENTINEL_ID: &str = "0";

const TRACKERS: &str = "tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=udp%3A%2F%2Fopen.stealth.si%3A80%2Fannounce&tr=udp%3A%2F%2Ftracker.torrent.eu.org%3A451%2Fannounce&tr=udp%3A%2F%2Fexodus.desync.com%3A6969%2Fannounce";

/// TPB's own numeric categories, coarse-mapped onto the standard Torznab IDs used elsewhere. TPB
/// spans far more than is tracked distinctly, so anything outside movies, TV, audio and books is
/// left unclassified rather than guessed at.
fn map_category(category: &str) -> Option<&'static str> {
    Some(match category {
        "207" => "2040", // HD Movies
        "211" => "2045", // UHD Movies
        "200" | "201" | "202" | "204" | "209" | "210" | "299" => "2000",
        "208" => "5040", // HD TV
        "212" => "5045", // UHD TV
        "205" | "206" => "5000",
        "101" | "104" => "3000", // Music / FLAC
        "601" => "7000",         // E-books
        "102" => "3030",         // Audio books
        _ => return None,
    })
}

#[derive(Debug, Deserialize)]
struct Row {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    info_hash: String,
    #[serde(default)]
    leechers: String,
    #[serde(default)]
    seeders: String,
    #[serde(default)]
    size: String,
    #[serde(default)]
    added: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    imdb: Option<String>,
}

pub struct ThePirateBay;

impl NativeAdapter for ThePirateBay {
    fn search_type(&self) -> &'static str {
        "thepiratebay"
    }

    fn indexer_name(&self) -> &'static str {
        "The Pirate Bay"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!("{APIBAY_URL}?q={}&cat=", encode_uri_component(q)))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(rows) = serde_json::from_str(body).map(rows_from::<Row>) else {
            return Vec::new();
        };
        rows.into_iter()
            .filter(|row| row.id != NO_RESULT_SENTINEL_ID)
            .map(|row| {
                let info_hash = row.info_hash.to_lowercase();
                SearchResult {
                    magnet_url: format!(
                        "magnet:?xt=urn:btih:{info_hash}&dn={}&{TRACKERS}",
                        encode_uri_component(&row.name)
                    ),
                    download_url: String::new(),
                    size: js_parse_int_or_zero(&row.size),
                    seeders: js_parse_int_or_zero(&row.seeders) as u32,
                    leechers: js_parse_int_or_zero(&row.leechers) as u32,
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: to_utc_string(js_parse_int_or_zero(&row.added) as i64),
                    categories: map_category(&row.category)
                        .map(|c| vec![c.to_string()])
                        .unwrap_or_default(),
                    imdb_id: row.imdb.filter(|v| !v.is_empty() && v != "0"),
                    title: row.name,
                    info_hash,
                    ..SearchResult::default()
                }
            })
            .collect()
    }
}
