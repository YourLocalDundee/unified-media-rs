//! The `IndexerClient` trait.
//!
//! One instance per configured indexer row, built by [`crate::indexer::registry`]. Torznab-shaped
//! trackers all share [`crate::indexer::torznab::TorznabClient`], driven entirely by the row's
//! config; a genuinely custom source (the native adapters — YTS's JSON API, EZTV's IMDB-keyed
//! feed, the HTML scrapers) gets its own implementation of this trait and nothing else changes.
//!
//! `async_trait` is used rather than native `async fn` in traits because the fan-out holds
//! `Arc<dyn IndexerClient>` and native async fns are not dyn-compatible.

use std::time::{Duration, Instant};

use async_trait::async_trait;

use super::error::Result;
use super::types::{HealthStatus, IndexerCategory, IndexerHealth, SearchParams, SearchResult};

#[async_trait]
pub trait IndexerClient: Send + Sync {
    /// `indexers.id` of the row this client was built from.
    fn id(&self) -> i64;

    /// `indexers.name` — used for metric labels, logs, and stamped on every result.
    fn name(&self) -> &str;

    /// `indexers.search_type`.
    fn search_type(&self) -> &str;

    /// How long the fan-out gives this client before cancelling it. See
    /// [`crate::indexer::registry::timeout_for_search_type`] for why it varies.
    fn timeout(&self) -> Duration;

    /// Run one search. Errors are real failures (auth, rate limit, network, non-2xx) and feed the
    /// circuit breaker. An empty result set from a healthy response is `Ok(vec![])`, never an
    /// error — the TS side is explicit about that distinction and the backoff logic depends on it.
    async fn search(&self, params: &SearchParams) -> Result<Vec<SearchResult>>;

    /// Categories the indexer advertises. Only Torznab has a caps endpoint; everything else keeps
    /// the default empty answer.
    async fn caps(&self) -> Result<Vec<IndexerCategory>> {
        Ok(Vec::new())
    }

    /// Probe for the admin "test" button. The default runs a real search rather than auto-passing,
    /// matching `testIndexer`'s treatment of native adapters: `q=the` is a near-universal hit and
    /// the stub IMDB ID covers adapters that ignore `q`.
    async fn health(&self) -> IndexerHealth {
        let params = SearchParams {
            q: Some("the".to_string()),
            imdbid: Some("tt0111161".to_string()),
            ..SearchParams::default()
        };
        let start = Instant::now();
        match self.search(&params).await {
            Ok(results) => IndexerHealth {
                status: HealthStatus::Ok,
                response_time_ms: start.elapsed().as_millis() as u64,
                result_count: Some(results.len()),
                error_message: None,
                categories: None,
            },
            Err(err) => IndexerHealth {
                status: HealthStatus::Error,
                response_time_ms: start.elapsed().as_millis() as u64,
                result_count: None,
                error_message: Some(err.to_string()),
                categories: None,
            },
        }
    }
}
