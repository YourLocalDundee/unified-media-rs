//! Talking to the um-indexer service over HTTP.
//!
//! The automation service does not search indexers itself. It asks um-indexer, which owns the
//! fan-out, the per-indexer timeouts, the circuit breaker and the rate limits — one process holding
//! that state, rather than two disagreeing about which tracker is currently in a backoff.
//!
//! The endpoint is the same `/search` the old app's route serves, so this client is what the automation
//! is small, and it can be pointed at either implementation.

use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

use super::types::{SearchParams, SearchResult};

/// Long enough for a fan-out across two dozen indexers, several of which are slow, and short enough
/// that a hung service does not hold a grab tick open past its next one.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(90);

/// A comparison waits for the slower of two indexers, each bounded by its own adapter timeout —
/// 40s at most, for the Cloudflare-gated ones. This clears that with room for the service's own
/// overhead, so a slow side comes back as a measured `responseTimeMs` rather than as this
/// client giving up on the whole comparison.
const COMPARE_TIMEOUT: Duration = Duration::from_secs(60);

pub type Result<T> = std::result::Result<T, ServiceError>;

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("um-indexer {status}: {message}")]
    Http { status: u16, message: String },

    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("could not decode the response: {0}")]
    Decode(String),
}

/// The `{ results, count }` envelope the route returns.
#[derive(Debug, Deserialize)]
struct SearchEnvelope {
    #[serde(default)]
    results: Vec<SearchResult>,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    #[serde(default)]
    error: String,
}

/// How results should be ordered.
///
/// The default matches the service's, so a caller that says nothing gets quality ordering rather
/// than one of the two picking for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ranking {
    /// Ordered by what the release name says about the release.
    #[default]
    Quality,
    /// Ordered by seeder count — what will download fastest, not what is worth grabbing.
    Seeders,
}

/// A client for one um-indexer instance.
pub struct IndexerService {
    http: reqwest::Client,
    base_url: String,
    ranking: Ranking,
}

impl IndexerService {
    pub fn new(base_url: impl Into<String>, http: reqwest::Client) -> Self {
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            ranking: Ranking::default(),
        }
    }

    /// Ask for a different ordering on every search this client makes.
    pub fn ranked_by(mut self, ranking: Ranking) -> Self {
        self.ranking = ranking;
        self
    }

    /// The query string for a set of parameters, in a fixed order so a log line or a cached
    /// response is comparable between runs.
    fn query(&self, params: &SearchParams) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        let mut push = |key: &'static str, value: &Option<String>| {
            if let Some(value) = value.as_deref().filter(|value| !value.is_empty()) {
                query.push((key, value.to_string()));
            }
        };
        push("q", &params.q);
        push("imdbid", &params.imdbid);
        push("cats", &params.cats);
        push("season", &params.season);
        push("ep", &params.ep);
        // Sent explicitly rather than relying on the default, so a client and a service that
        // disagree about it produce a visible parameter rather than a silent difference.
        query.push((
            "rank",
            match self.ranking {
                Ranking::Quality => "quality".to_string(),
                Ranking::Seeders => "seeders".to_string(),
            },
        ));
        query
    }

    /// Run one search.
    ///
    /// A 4xx carries the route's own message, which says what was wrong with the parameters; a
    /// caller that logs the error gets that rather than a bare status code.
    pub async fn search(&self, params: &SearchParams) -> Result<Vec<SearchResult>> {
        let response = self
            .http
            .get(format!("{}/search", self.base_url))
            .query(&self.query(params))
            .timeout(SEARCH_TIMEOUT)
            .send()
            .await?;

        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            let message = serde_json::from_str::<ErrorEnvelope>(&body)
                .map(|envelope| envelope.error)
                .unwrap_or_else(|_| body.chars().take(200).collect());
            return Err(ServiceError::Http {
                status: status.as_u16(),
                message,
            });
        }

        let envelope: SearchEnvelope =
            serde_json::from_str(&body).map_err(|err| ServiceError::Decode(err.to_string()))?;
        Ok(envelope.results)
    }

    /// The admin "test" for one indexer row, which um-indexer runs without recording anything.
    pub async fn test(
        &self,
        indexer: &um_models::Indexer,
    ) -> Result<crate::indexer::IndexerHealth> {
        let response = self
            .http
            .post(format!("{}/test", self.base_url))
            .json(indexer)
            .timeout(COMPARE_TIMEOUT)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            return Err(ServiceError::Http {
                status: status.as_u16(),
                message: text.chars().take(200).collect(),
            });
        }
        serde_json::from_str(&text).map_err(|err| ServiceError::Decode(err.to_string()))
    }

    /// Run one search against two indexers and get both sides back.
    ///
    /// The body and the answer are passed through as JSON rather than typed here: this is an
    /// admin diagnostic whose shape is the page that renders it, and a struct per side would be
    /// three types that exist only to be turned straight back into JSON. The service owns the
    /// shape; `contracts/openapi.yaml` records it.
    ///
    /// The timeout is `COMPARE_TIMEOUT`, sized against the slowest adapter rather than against a
    /// search, because the point of running a comparison is often that one side is slow.
    pub async fn compare(&self, body: &serde_json::Value) -> Result<serde_json::Value> {
        let response = self
            .http
            .post(format!("{}/compare", self.base_url))
            .json(body)
            .timeout(COMPARE_TIMEOUT)
            .send()
            .await?;

        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            let message = serde_json::from_str::<ErrorEnvelope>(&text)
                .map(|envelope| envelope.error)
                .unwrap_or_else(|_| text.chars().take(200).collect());
            return Err(ServiceError::Http {
                status: status.as_u16(),
                message,
            });
        }
        serde_json::from_str(&text).map_err(|err| ServiceError::Decode(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> IndexerService {
        IndexerService::new("http://indexer:8081/", reqwest::Client::new())
    }

    #[test]
    fn only_the_parameters_that_were_set_are_sent() {
        let params = SearchParams {
            q: Some("Arrival".to_string()),
            cats: Some("2000".to_string()),
            ..SearchParams::default()
        };
        assert_eq!(
            service().query(&params),
            [
                ("q", "Arrival".to_string()),
                ("cats", "2000".to_string()),
                ("rank", "quality".to_string()),
            ]
        );
    }

    #[test]
    fn an_empty_parameter_is_the_same_as_an_absent_one() {
        // The route treats `?q=` as no query at all, so sending one would turn a search that has an
        // imdbid into a 400.
        let params = SearchParams {
            q: Some(String::new()),
            imdbid: Some("tt2543164".to_string()),
            ..SearchParams::default()
        };
        assert_eq!(
            service().query(&params),
            [
                ("imdbid", "tt2543164".to_string()),
                ("rank", "quality".to_string()),
            ]
        );
    }

    #[test]
    fn the_ordering_is_always_stated_rather_than_left_to_a_default() {
        // Both sides default to quality, so relying on the default would work — until one of them
        // changed and the difference showed up as results in a surprising order rather than as a
        // parameter anyone could see.
        let params = SearchParams {
            q: Some("Arrival".to_string()),
            ..SearchParams::default()
        };
        assert!(service()
            .query(&params)
            .contains(&("rank", "quality".to_string())));
        assert!(service()
            .ranked_by(Ranking::Seeders)
            .query(&params)
            .contains(&("rank", "seeders".to_string())));
    }

    #[test]
    fn quality_is_what_a_caller_gets_without_asking() {
        assert_eq!(Ranking::default(), Ranking::Quality);
    }

    #[test]
    fn a_trailing_slash_on_the_base_url_does_not_double_up() {
        assert_eq!(service().base_url, "http://indexer:8081");
    }
}
