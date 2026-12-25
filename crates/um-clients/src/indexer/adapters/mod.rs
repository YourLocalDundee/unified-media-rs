//! The native indexer adapters — every source that is not Torznab-shaped.
//!
//! Twenty-three of the twenty-four enabled indexers are these: YTS's JSON API, EZTV's IMDB-keyed
//! feed, a handful of anime RSS feeds, and a set of HTML scrapers. On the old app each is a
//! function that fetches and parses in one go. Here the two halves are separated, because that is
//! what makes them testable: [`NativeAdapter::url`] and [`NativeAdapter::parse`] are pure, so the
//! captured corpus in `tests/fixtures/indexer-adapters/` can be replayed through the parser with no
//! network at all, and [`NativeClient`] is the only part that does I/O.
//!
//! Each adapter is a faithful port, quirks included. Where a selector or a field choice looks
//! arbitrary it is because the site is arbitrary, and the corpus is what proves the port kept it.

pub mod html;
pub mod js;
pub mod rss;

mod animerss;
mod animetosho;
mod bangumimoe;
mod btetree;
mod dmhy;
mod eztv;
mod internetarchive;
mod knaben;
mod limetorrents;
mod mikan;
mod nyaa;
mod shanaproject;
mod solidtorrents;
mod subsplease;
mod thepiratebay;
mod therarbg;
mod torrentdownload;
mod torrentscsv;
mod uindex;
mod yts;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tracing::warn;

use super::client::IndexerClient;
use super::error::{IndexerError, Result};
use super::registry::{timeout_for_search_type, ClientRegistry};
use super::types::{SearchParams, SearchResult};
use crate::flaresolverr::FlareSolverrClient;

/// Matches `fetchSolvedHtml`'s 35 s default on the old app: long enough for ordinary solve-time
/// variance (uindex has measured anywhere from 15 s to 34 s), short enough to stay under the
/// registry's outer cap for Cloudflare-gated types so the inner timeout is the one that fires.
const FLARESOLVERR_SOLVE_TIMEOUT: Duration = Duration::from_secs(35);

/// How an adapter's one request is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// A plain HTTP GET, falling back to the solver if the response turns out to be a Cloudflare
    /// challenge. The fallback costs nothing while a site is unprotected and means a site that
    /// adds Cloudflare keeps working instead of going dark — which is exactly what happened to
    /// BT.etree, whose adapter simply stopped returning anything.
    Direct,
    /// Straight through FlareSolverr, for sources known to be permanently gated. Skips the wasted
    /// request the fallback would make on every single search.
    FlareSolverr,
}

/// What an adapter's source answers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFormat {
    Html,
    Json,
    Rss,
}

impl BodyFormat {
    /// Refuse a body that is not this format at all, such as an error or parking page sent with a
    /// 200. The old app's JSON and XML parsers throw on one, which counts against the indexer;
    /// read as "no results" it would count as healthy.
    fn check(self, body: &str) -> Result<()> {
        match self {
            Self::Html => Ok(()),
            Self::Json => serde_json::from_str::<serde::de::IgnoredAny>(body)
                .map(|_| ())
                .map_err(|err| IndexerError::Json(err.to_string())),
            Self::Rss => {
                let start: String = body.trim_start().chars().take(14).collect();
                let start = start.to_lowercase();
                if start.starts_with("<!doctype html") || start.starts_with("<html") {
                    Err(IndexerError::Xml("the answer is a web page".to_string()))
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// Whether a response is a Cloudflare interstitial rather than the page that was asked for.
///
/// Both halves have to hold. The status codes alone are ordinary rejections that a solver cannot
/// help with, and the markers alone could appear in a page that merely talks about Cloudflare.
pub fn is_cloudflare_challenge(status: u16, body: &str) -> bool {
    if !matches!(status, 403 | 503) {
        return false;
    }
    const MARKERS: [&str; 5] = [
        "just a moment",
        "cf-browser-verification",
        "challenge-platform",
        "__cf_chl",
        "cf_chl_opt",
    ];
    // By characters, not bytes: a byte cut can land inside one, and these pages are often Chinese.
    let head = body.chars().take(4096).collect::<String>().to_lowercase();
    MARKERS.iter().any(|marker| head.contains(marker))
}

/// One native source, split into the parts that need the network and the parts that do not.
///
/// Every adapter makes exactly one request per search, which is why this is a URL and a parser
/// rather than a request plan. If a source ever needs two round trips, that is the thing to
/// revisit.
pub trait NativeAdapter: Send + Sync {
    /// The `indexers.search_type` value that selects this adapter.
    fn search_type(&self) -> &'static str;

    /// The display name stamped on every result. The old app adapters hardcode these rather than using
    /// the row's name, and the value ends up in `grab_history`, so it is part of the contract.
    fn indexer_name(&self) -> &'static str;

    /// The URL for this search, or `None` when the adapter declines it — EZTV, for instance, only
    /// searches by IMDB ID and returns nothing at all without one.
    fn url(&self, params: &SearchParams) -> Option<String>;

    fn transport(&self) -> Transport {
        Transport::Direct
    }

    fn format(&self) -> BodyFormat {
        BodyFormat::Html
    }

    /// A JSON body to POST instead of issuing a GET. Only Bangumi Moe's API works this way.
    fn json_body(&self, _params: &SearchParams) -> Option<String> {
        None
    }

    /// Turn one response body, already known to be in [`NativeAdapter::format`], into results.
    /// Nothing found is an empty list, never an error: an empty result set from a healthy response
    /// must not feed the circuit breaker.
    fn parse(&self, body: &str) -> Vec<SearchResult>;
}

/// Wraps a [`NativeAdapter`] into an [`IndexerClient`] the fan-out can drive.
pub struct NativeClient {
    adapter: Arc<dyn NativeAdapter>,
    http: reqwest::Client,
    flaresolverr: FlareSolverrClient,
    id: i64,
    name: String,
    timeout: Duration,
}

impl NativeClient {
    /// Fetch a page through FlareSolverr.
    ///
    /// The inner solve timeout is deliberately shorter than the outer per-search-type one, so a
    /// site that cannot be solved fails fast into backoff instead of racing the fan-out's cancel.
    async fn solve(&self, url: &str) -> Result<String> {
        Ok(self
            .flaresolverr
            .solve(url, FLARESOLVERR_SOLVE_TIMEOUT)
            .await?
            .html)
    }

    pub fn new(
        adapter: Arc<dyn NativeAdapter>,
        http: reqwest::Client,
        id: i64,
        name: String,
    ) -> Self {
        let timeout = timeout_for_search_type(adapter.search_type());
        Self {
            flaresolverr: FlareSolverrClient::from_env(http.clone()),
            adapter,
            http,
            id,
            name,
            timeout,
        }
    }
}

#[async_trait]
impl IndexerClient for NativeClient {
    fn id(&self) -> i64 {
        self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn search_type(&self) -> &str {
        self.adapter.search_type()
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    async fn search(&self, params: &SearchParams) -> Result<Vec<SearchResult>> {
        // Declining a search is not a failure. EZTV without an IMDB ID never makes a request on the
        // TS side either, and recording a breaker hit for it would disable a healthy indexer.
        let Some(url) = self.adapter.url(params) else {
            return Ok(Vec::new());
        };

        let body = match self.adapter.transport() {
            Transport::Direct => {
                let request = match self.adapter.json_body(params) {
                    Some(body) => self
                        .http
                        .post(&url)
                        .header("content-type", "application/json")
                        .body(body),
                    None => self.http.get(&url),
                };
                let response = request
                    .timeout(self.timeout)
                    .send()
                    .await
                    .map_err(IndexerError::Transport)?;
                let status = response.status().as_u16();
                let body = response.text().await.map_err(IndexerError::Transport)?;

                if status / 100 == 2 {
                    body
                } else if is_cloudflare_challenge(status, &body) {
                    // The site has put itself behind Cloudflare since this adapter was written.
                    // Solving is worth one extra round trip: the alternative is an indexer that
                    // silently returns nothing until somebody notices.
                    warn!(
                        indexer = %self.name,
                        status,
                        "Cloudflare challenge on a direct fetch; retrying through FlareSolverr"
                    );
                    self.solve(&url).await?
                } else {
                    // The old app adapters throw `HTTP {status}` here, and the fan-out turns that into a
                    // breaker hit. Same text, same effect.
                    return Err(IndexerError::Http(status));
                }
            }
            Transport::FlareSolverr => self.solve(&url).await?,
        };

        self.adapter.format().check(&body)?;
        let mut results = self.adapter.parse(&body);
        for result in &mut results {
            result.indexer_id = self.id;
        }
        Ok(results)
    }
}

/// Register every ported adapter on a registry, so a row whose `search_type` names one gets a
/// [`NativeClient`] instead of falling through to Torznab.
pub fn register_all(registry: &mut ClientRegistry) {
    for adapter in all_adapters() {
        let search_type = adapter.search_type();
        registry.register(search_type, move |row, http| {
            Arc::new(NativeClient::new(
                Arc::clone(&adapter),
                http.clone(),
                row.id,
                row.name.clone(),
            )) as Arc<dyn IndexerClient>
        });
    }
}

/// Every adapter, in registry order.
pub fn all_adapters() -> Vec<Arc<dyn NativeAdapter>> {
    vec![
        Arc::new(yts::Yts),
        Arc::new(eztv::Eztv),
        Arc::new(nyaa::Nyaa),
        Arc::new(thepiratebay::ThePirateBay),
        Arc::new(bangumimoe::BangumiMoe),
        Arc::new(internetarchive::InternetArchive),
        Arc::new(subsplease::SubsPlease),
        Arc::new(knaben::Knaben),
        Arc::new(therarbg::TheRarbg),
        Arc::new(animetosho::AnimeTosho),
        Arc::new(limetorrents::LimeTorrents),
        Arc::new(torrentdownload::TorrentDownload),
        Arc::new(mikan::Mikan),
        Arc::new(animerss::TOKYO_TOSHO),
        Arc::new(animerss::ACG_RIP),
        Arc::new(animerss::ACGNX),
        Arc::new(animerss::KISSSUB),
        Arc::new(btetree::BtEtree),
        Arc::new(shanaproject::ShanaProject),
        Arc::new(dmhy::Dmhy),
        Arc::new(uindex::Uindex),
        Arc::new(solidtorrents::SolidTorrents),
        Arc::new(torrentscsv::TorrentsCsv),
    ]
}

/// Look one adapter up by `search_type`, for the replay tests and for the admin probe.
pub fn adapter_for(search_type: &str) -> Option<Arc<dyn NativeAdapter>> {
    all_adapters()
        .into_iter()
        .find(|a| a.search_type() == search_type)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::types::blank_indexer;

    #[test]
    fn every_native_search_type_has_an_adapter() {
        // The registry uses NATIVE_SEARCH_TYPES to tell a native row apart from an unknown one. If
        // an adapter is added without listing it there, a row using it falls through to the
        // Torznab client and fails on an empty URL instead of being served.
        for search_type in crate::indexer::registry::NATIVE_SEARCH_TYPES {
            assert!(
                adapter_for(search_type).is_some(),
                "{search_type} is listed as native but has no adapter"
            );
        }
        for adapter in all_adapters() {
            assert!(
                crate::indexer::registry::NATIVE_SEARCH_TYPES.contains(&adapter.search_type()),
                "{} has an adapter but is not listed as native",
                adapter.search_type()
            );
        }
    }

    #[test]
    fn registering_replaces_the_torznab_fallback_for_every_native_row() {
        let mut registry = ClientRegistry::new(reqwest::Client::new());
        register_all(&mut registry);

        for adapter in all_adapters() {
            let mut row = blank_indexer();
            row.search_type = adapter.search_type().to_string();
            row.name = format!("{} row", adapter.indexer_name());
            // A native row carries no torznab_url, so building one without a registered adapter is
            // an error rather than a client that fails on first use.
            let client = registry.build(&row).expect("a native row must build");
            assert_eq!(client.search_type(), adapter.search_type());
        }
    }

    #[test]
    fn an_adapter_declines_rather_than_guessing_when_it_cannot_search() {
        // EZTV searches by IMDB ID only. Everything else needs a query.
        let eztv = adapter_for("eztv").expect("eztv");
        assert!(eztv.url(&SearchParams::default()).is_none());
        assert!(eztv
            .url(&SearchParams {
                q: Some("the matrix".to_string()),
                ..SearchParams::default()
            })
            .is_none());
        assert!(eztv
            .url(&SearchParams {
                imdbid: Some("tt0133093".to_string()),
                ..SearchParams::default()
            })
            .is_some());

        for adapter in all_adapters() {
            if adapter.search_type() == "eztv" {
                continue;
            }
            assert!(
                adapter.url(&SearchParams::default()).is_none(),
                "{} built a URL with no query at all",
                adapter.search_type()
            );
        }
    }

    #[test]
    fn the_known_gated_sources_go_straight_to_the_solver() {
        let solved: Vec<&str> = all_adapters()
            .iter()
            .filter(|a| a.transport() == Transport::FlareSolverr)
            .map(|a| a.search_type())
            .collect();
        assert_eq!(solved, ["btetree", "dmhy", "uindex"]);
    }

    #[test]
    fn a_challenge_needs_both_the_status_and_the_markers() {
        let interstitial = "<html><head><title>Just a moment...</title></head>";
        assert!(is_cloudflare_challenge(403, interstitial));
        assert!(is_cloudflare_challenge(503, interstitial));
        // An ordinary rejection that no solver can help with.
        assert!(!is_cloudflare_challenge(403, "<html>Forbidden</html>"));
        assert!(!is_cloudflare_challenge(404, interstitial));
        assert!(!is_cloudflare_challenge(500, interstitial));
        // A page that merely mentions Cloudflare, served normally.
        assert!(!is_cloudflare_challenge(200, interstitial));
    }

    /// A parking or error page sent with a 200. Read as "no results" it would count as healthy.
    #[test]
    fn a_body_in_the_wrong_format_is_refused() {
        for adapter in all_adapters() {
            let page = adapter
                .format()
                .check("<!DOCTYPE html><html><body>Down</body></html>");
            match adapter.format() {
                BodyFormat::Html => assert!(page.is_ok()),
                _ => assert!(page.is_err(), "{}", adapter.search_type()),
            }
        }
        assert!(BodyFormat::Json.check("[]").is_ok());
        assert!(BodyFormat::Rss
            .check("<?xml version=\"1.0\"?><rss></rss>")
            .is_ok());
    }

    #[test]
    fn one_odd_row_does_not_lose_the_others() {
        let body = r#"{"torrents":[
            {"infohash":"AA","name":"One","size_bytes":1,"created_unix":1,"seeders":null,"leechers":2},
            {"infohash":"BB","name":["not","text"]},
            {"infohash":"CC","name":"Three","size_bytes":3,"created_unix":1,"seeders":4,"leechers":0}]}"#;
        let results = adapter_for("torrentscsv").expect("adapter").parse(body);
        let found: Vec<(&str, u32)> = results
            .iter()
            .map(|r| (r.title.as_str(), r.seeders))
            .collect();
        assert_eq!(found, [("One", 0), ("Three", 4)]);
    }

    #[test]
    fn a_challenge_check_survives_a_page_that_is_not_ascii() {
        let page = format!("a{}", "\u{756a}".repeat(4096));
        assert!(!is_cloudflare_challenge(403, &page));
    }
}
