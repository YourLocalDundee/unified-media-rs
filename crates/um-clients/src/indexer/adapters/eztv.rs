//! EZTV — TV-only public indexer with a JSON API, searched by IMDB ID.
//!
//! Title search there is unreliable enough to be worse than useless, so an adapter with no IMDB ID
//! declines the search outright rather than guessing.

use serde::Deserialize;

use super::js::{encode_uri_component, to_utc_string};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};
use crate::indexer::infohash::js_parse_int_or_zero;

const EZTV_API: &str = "https://eztv.re/api/get-torrents";

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default, deserialize_with = "super::js::rows")]
    torrents: Option<Vec<Torrent>>,
}

#[derive(Debug, Deserialize)]
struct Torrent {
    #[serde(default)]
    hash: String,
    #[serde(default)]
    filename: String,
    #[serde(default)]
    torrent_url: String,
    #[serde(default)]
    magnet_url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    imdb_id: String,
    #[serde(default)]
    seeds: u32,
    #[serde(default)]
    peers: u32,
    #[serde(default)]
    date_released_unix: i64,
    /// A string in the API, not a number.
    #[serde(default)]
    size_bytes: String,
}

pub struct Eztv;

impl NativeAdapter for Eztv {
    fn search_type(&self) -> &'static str {
        "eztv"
    }

    fn indexer_name(&self) -> &'static str {
        "EZTV"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let imdb_id = params.imdbid.as_ref()?;
        // The API wants the bare number.
        let numeric = imdb_id.strip_prefix("tt").unwrap_or(imdb_id);
        let numeric = numeric.strip_prefix("TT").unwrap_or(numeric);
        Some(format!(
            "{EZTV_API}?imdb_id={}&limit=30&page=1",
            encode_uri_component(numeric)
        ))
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
                title: if torrent.title.is_empty() {
                    torrent.filename
                } else {
                    torrent.title
                },
                info_hash: torrent.hash.to_lowercase(),
                magnet_url: torrent.magnet_url,
                download_url: torrent.torrent_url,
                size: js_parse_int_or_zero(&torrent.size_bytes),
                seeders: torrent.seeds,
                leechers: torrent.peers,
                indexer_name: self.indexer_name().to_string(),
                publish_date: to_utc_string(torrent.date_released_unix),
                categories: vec!["5000".to_string()],
                imdb_id: Some(format!("tt{}", torrent.imdb_id)),
                ..SearchResult::default()
            })
            .collect()
    }
}
