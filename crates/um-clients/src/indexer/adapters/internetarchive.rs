//! Internet Archive — archive.org's `advancedsearch.php` JSON API, filtered to items that actually
//! carry a BitTorrent file.
//!
//! The API exposes no per-item swarm counts. The hardcoded 1/1 below means "archive.org seeds this",
//! not a literal peer count: their own infrastructure guarantees availability, and inventing a
//! number would be worse than saying so.

use serde::Deserialize;

use super::js::encode_uri_component;
use super::{BodyFormat, NativeAdapter, SearchParams, SearchResult};

const SEARCH_URL: &str = "https://archive.org/advancedsearch.php";

fn map_category(mediatype: &str) -> Option<&'static str> {
    Some(match mediatype {
        "movies" => "2000",
        "audio" | "etree" => "3000",
        "texts" => "7000",
        _ => return None,
    })
}

#[derive(Debug, Deserialize)]
struct Response {
    #[serde(default)]
    response: Option<Docs>,
}

#[derive(Debug, Deserialize)]
struct Docs {
    #[serde(default, deserialize_with = "super::js::rows")]
    docs: Option<Vec<Doc>>,
}

#[derive(Debug, Deserialize)]
struct Doc {
    #[serde(default)]
    identifier: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    mediatype: Option<String>,
    #[serde(default)]
    item_size: Option<u64>,
    #[serde(default)]
    btih: Option<String>,
    #[serde(default)]
    publicdate: Option<String>,
}

pub struct InternetArchive;

impl NativeAdapter for InternetArchive {
    fn search_type(&self) -> &'static str {
        "internetarchive"
    }

    fn indexer_name(&self) -> &'static str {
        "Internet Archive"
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Json
    }

    fn url(&self, params: &SearchParams) -> Option<String> {
        let q = params.q.as_ref()?;
        let query = format!("title:({q}) AND format:(\"Archive BitTorrent\")");
        Some(format!(
            "{SEARCH_URL}?q={}&fl[]={}&sort=-publicdate&rows=100&output=json",
            encode_uri_component(&query),
            encode_uri_component("identifier,title,mediatype,item_size,btih,publicdate"),
        ))
    }

    fn parse(&self, body: &str) -> Vec<SearchResult> {
        let Ok(response) = serde_json::from_str::<Response>(body) else {
            return Vec::new();
        };
        let Some(docs) = response.response.and_then(|r| r.docs) else {
            return Vec::new();
        };

        docs.into_iter()
            .filter_map(|doc| {
                // No torrent file on the item means nothing to grab.
                let info_hash = doc.btih.filter(|h| !h.is_empty())?.to_lowercase();
                let title = doc
                    .title
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| doc.identifier.clone());
                Some(SearchResult {
                    magnet_url: format!(
                        "magnet:?xt=urn:btih:{info_hash}&dn={}",
                        encode_uri_component(&title)
                    ),
                    download_url: format!(
                        "https://archive.org/download/{}/{}_archive.torrent",
                        doc.identifier, doc.identifier
                    ),
                    size: doc.item_size.unwrap_or(0),
                    seeders: 1,
                    leechers: 1,
                    indexer_name: self.indexer_name().to_string(),
                    publish_date: doc.publicdate.unwrap_or_default(),
                    categories: doc
                        .mediatype
                        .as_deref()
                        .and_then(map_category)
                        .map(|c| vec![c.to_string()])
                        .unwrap_or_default(),
                    title,
                    info_hash,
                    ..SearchResult::default()
                })
            })
            .collect()
    }
}
