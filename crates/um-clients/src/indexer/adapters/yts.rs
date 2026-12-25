//! YTS — movie-only public indexer with a JSON API. No auth, no FlareSolverr.
//!
//! The endpoint has moved twice: yts.mx stopped resolving entirely in July 2026, the mirror chain
//! redirects to yts.gg, and yts.gg's own API response carries a notice that the base URL is moving
//! to movies-api.accel.li. That last one is what this uses. If it breaks again, following the
//! mirrors' redirects and reading the API's own migration notice is the fastest way to find it.

use serde::Deserialize;

use super::js::{encode_uri_component, to_utc_string};
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};

const YTS_API: &str = "https://movies-api.accel.li/api/v2/list_movies.json";

const TRACKERS: &str = "tr=udp%3A%2F%2Fopen.demonii.com%3A1337%2Fannounce&tr=udp%3A%2F%2Ftracker.openbittorrent.com%3A80&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=udp%3A%2F%2Ftracker.leechers-paradise.org%3A6969";

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default)]
    status: String,
    #[serde(default)]
    data: Option<Data>,
}

#[derive(Debug, Deserialize)]
struct Data {
    #[serde(default, deserialize_with = "super::js::rows")]
    movies: Option<Vec<Movie>>,
}

#[derive(Debug, Deserialize)]
struct Movie {
    #[serde(default)]
    title: String,
    #[serde(default)]
    year: i64,
    #[serde(default)]
    imdb_code: String,
    #[serde(default, deserialize_with = "super::js::rows")]
    torrents: Option<Vec<Torrent>>,
}

#[derive(Debug, Deserialize)]
struct Torrent {
    #[serde(default)]
    url: String,
    #[serde(default)]
    quality: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    seeds: u32,
    #[serde(default)]
    peers: u32,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    hash: String,
    #[serde(default)]
    date_uploaded_unix: i64,
}

pub struct Yts;

impl NativeAdapter for Yts {
    fn search_type(&self) -> &'static str {
        "yts"
    }

    fn indexer_name(&self) -> &'static str {
        "YTS"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        Some(format!(
            "{YTS_API}?query_term={}&limit=20&sort_by=seeds",
            encode_uri_component(q)
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(response) = serde_json::from_str::<Response>(body) else {
            return Vec::new();
        };
        if response.status != "ok" {
            return Vec::new();
        }
        let Some(movies) = response.data.and_then(|d| d.movies) else {
            return Vec::new();
        };

        let mut results = Vec::new();
        for movie in movies {
            for torrent in movie.torrents.unwrap_or_default() {
                let dn = encode_uri_component(&format!("{} {}", movie.title, torrent.quality));
                results.push(SearchResult {
                    title: format!(
                        "{} ({}) [{}] [{}]",
                        movie.title, movie.year, torrent.quality, torrent.kind
                    ),
                    info_hash: torrent.hash.to_lowercase(),
                    magnet_url: format!("magnet:?xt=urn:btih:{}&dn={dn}&{TRACKERS}", torrent.hash),
                    // The API supplies the real download link, so this does not break again the
                    // next time the download host moves without the API host moving with it.
                    download_url: torrent.url,
                    size: torrent.size_bytes,
                    seeders: torrent.seeds,
                    leechers: torrent.peers,
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: to_utc_string(torrent.date_uploaded_unix),
                    categories: vec!["2000".to_string()],
                    imdb_id: Some(movie.imdb_code.clone()),
                    ..SearchResult::default()
                });
            }
        }
        results
    }
}
