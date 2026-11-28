//! Building an [`IndexerClient`] for a configured `indexers` row.
//!
//! Dispatch mirrors `searchAllIndexers`/`testIndexer` on the old app: a registered client for the
//! row's `search_type` wins, and anything unregistered falls through to the generic Torznab
//! client. The one deliberate difference is that a `search_type` known to be a native adapter but
//! not registered returns [`IndexerError::UnsupportedSearchType`] instead of falling through — a
//! native row has an empty `torznab_url`, so a fall-through would only produce a confusing
//! "missing url" failure and feed the circuit breaker garbage.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::client::IndexerClient;
use super::error::{IndexerError, Result};
use super::torznab::TorznabClient;
use um_models::Indexer;

/// Every `search_type` the old app `adapterRegistry` handles natively.
///
/// All of these now have an adapter, registered by
/// [`crate::indexer::adapters::register_all`]. The list stays because it is what lets the registry
/// tell "a native source whose adapter was not registered" apart from "an unknown row that should
/// fall through to Torznab" — a service that forgets to register gets a clear error instead of a
/// confusing "missing url" failure against an empty `torznab_url`.
pub const NATIVE_SEARCH_TYPES: &[&str] = &[
    "yts",
    "eztv",
    "nyaa",
    "thepiratebay",
    "bangumimoe",
    "internetarchive",
    "subsplease",
    "torrentscsv",
    "limetorrents",
    "btetree",
    "shanaproject",
    "torrentdownload",
    "mikan",
    "dmhy",
    "uindex",
    "knaben",
    "solidtorrents",
    "therarbg",
    "animetosho",
    "tokyotosho",
    "acgrip",
    "acgnx",
    "kisssub",
];

/// Search types that go through FlareSolverr and must outlast its own ~35 s solve timeout, so the
/// inner timeout is what fires rather than a race against this outer one.
///
/// dmhy and uindex were the only two of eight Cloudflare-gated candidates that solved when they
/// were tested on the old app (2026-07-12). BT.etree joined them later, having put itself behind
/// Cloudflare after its adapter was written; it solves too (verified 2026-08-20).
const CLOUDFLARE_GATED_TYPES: &[&str] = &["btetree", "dmhy", "uindex"];

/// Not gated, just slow: large unpaginated feeds whose own fetch timeout is above the default.
const SLOW_TYPES: &[&str] = &["tokyotosho"];

/// Port of `timeoutForSearchType`.
pub fn timeout_for_search_type(search_type: &str) -> Duration {
    if CLOUDFLARE_GATED_TYPES.contains(&search_type) {
        Duration::from_secs(40)
    } else if SLOW_TYPES.contains(&search_type) {
        Duration::from_secs(25)
    } else {
        Duration::from_secs(10)
    }
}

/// Constructs a client from a row. Custom clients register one of these per `search_type`.
pub type ClientFactory =
    Arc<dyn Fn(Indexer, reqwest::Client) -> Arc<dyn IndexerClient> + Send + Sync>;

pub struct ClientRegistry {
    http: reqwest::Client,
    factories: HashMap<String, ClientFactory>,
}

impl ClientRegistry {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            factories: HashMap::new(),
        }
    }

    /// Register a custom client for one `search_type`. This is the extension point for the native
    /// adapters as they are ported — one call per adapter, nothing else changes.
    pub fn register<F>(&mut self, search_type: impl Into<String>, factory: F) -> &mut Self
    where
        F: Fn(Indexer, reqwest::Client) -> Arc<dyn IndexerClient> + Send + Sync + 'static,
    {
        self.factories.insert(search_type.into(), Arc::new(factory));
        self
    }

    pub fn is_registered(&self, search_type: &str) -> bool {
        self.factories.contains_key(search_type)
    }

    pub fn build(&self, config: &Indexer) -> Result<Arc<dyn IndexerClient>> {
        if let Some(factory) = self.factories.get(&config.search_type) {
            return Ok(factory(config.clone(), self.http.clone()));
        }

        if NATIVE_SEARCH_TYPES.contains(&config.search_type.as_str()) {
            return Err(IndexerError::UnsupportedSearchType(
                config.search_type.clone(),
            ));
        }

        let timeout = timeout_for_search_type(&config.search_type);
        Ok(Arc::new(
            TorznabClient::new(config.clone(), self.http.clone()).with_timeout(timeout),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::types::{blank_indexer, SearchParams, SearchResult};
    use async_trait::async_trait;

    struct FakeClient(Indexer);

    #[async_trait]
    impl IndexerClient for FakeClient {
        fn id(&self) -> i64 {
            self.0.id
        }
        fn name(&self) -> &str {
            &self.0.name
        }
        fn search_type(&self) -> &str {
            &self.0.search_type
        }
        fn timeout(&self) -> Duration {
            Duration::from_secs(1)
        }
        async fn search(&self, _params: &SearchParams) -> Result<Vec<SearchResult>> {
            Ok(Vec::new())
        }
    }

    fn torznab_row() -> Indexer {
        Indexer {
            id: 8,
            name: "nekoBT".to_string(),
            torznab_url: "https://nekobt.to/api/torznab/api".to_string(),
            ..blank_indexer()
        }
    }

    #[test]
    fn torznab_rows_get_the_generic_client() {
        let registry = ClientRegistry::new(reqwest::Client::new());
        let client = registry.build(&torznab_row()).expect("builds");
        assert_eq!(client.search_type(), "torznab");
        assert_eq!(client.timeout(), Duration::from_secs(10));
    }

    #[test]
    fn unknown_search_types_fall_through_to_torznab_like_the_ts_side() {
        let registry = ClientRegistry::new(reqwest::Client::new());
        let config = Indexer {
            search_type: "some-future-type".to_string(),
            ..torznab_row()
        };
        assert!(registry.build(&config).is_ok());
    }

    #[test]
    fn unported_native_types_are_reported_not_guessed_at() {
        let registry = ClientRegistry::new(reqwest::Client::new());
        let config = Indexer {
            search_type: "yts".to_string(),
            torznab_url: String::new(),
            ..torznab_row()
        };
        let Err(err) = registry.build(&config) else {
            panic!("there is no yts client yet");
        };
        assert_eq!(err.kind(), "unsupported");
    }

    #[test]
    fn a_registered_custom_client_wins() {
        let mut registry = ClientRegistry::new(reqwest::Client::new());
        registry.register("yts", |config, _http| Arc::new(FakeClient(config)));
        let config = Indexer {
            search_type: "yts".to_string(),
            ..torznab_row()
        };
        let client = registry.build(&config).expect("builds");
        assert_eq!(client.search_type(), "yts");
        assert_eq!(client.timeout(), Duration::from_secs(1));
    }

    #[test]
    fn timeouts_match_the_ts_table() {
        assert_eq!(timeout_for_search_type("dmhy"), Duration::from_secs(40));
        assert_eq!(timeout_for_search_type("uindex"), Duration::from_secs(40));
        assert_eq!(
            timeout_for_search_type("tokyotosho"),
            Duration::from_secs(25)
        );
        assert_eq!(timeout_for_search_type("torznab"), Duration::from_secs(10));
        assert_eq!(timeout_for_search_type("yts"), Duration::from_secs(10));
    }
}
