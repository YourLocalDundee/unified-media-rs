//! Wire and probe types for the native indexer system.
//!
//! The configuration side is not modelled here: an indexer *is* a row of the `indexers` table, and
//! that row lives in [`um_models::Indexer`]. Clients take one of those directly, so there is a
//! single representation of the table in the workspace. What this module owns is everything that
//! is not a table row — search parameters, results, caps categories, health probes — modelled on
//! `app/src/lib/indexer/types.ts`.
//!
//! Nothing in this crate reads or writes the database. The service loads rows through `um-db` and
//! hands them in; persisting health/backoff back to the table is left to the service (see
//! `um-indexer`'s `breaker` module).

use serde::{Deserialize, Serialize};
use um_models::Indexer;

/// An `indexers` row with every column at its SQL default, for tests and for callers that build a
/// row outside the database (a probe against an indexer the admin UI has not saved yet).
///
/// `enabled` is 1 and `search_type` is `torznab`, matching the column defaults in the baseline
/// schema.
pub fn blank_indexer() -> Indexer {
    Indexer {
        id: 0,
        name: String::new(),
        torznab_url: String::new(),
        api_key: String::new(),
        enabled: 1,
        last_health_check: None,
        health_status: None,
        requires_auth: 0,
        requires_flaresolverr: 0,
        search_type: "torznab".to_string(),
        description: None,
        pending_credentials: None,
        base_url: None,
        consecutive_failures: 0,
        disabled_until: None,
        rate_limit_per_min: 0,
        rate_limit_queries_per_day: 0,
        rate_limit_grabs_per_day: 0,
        daily_query_count: 0,
        daily_grab_count: 0,
        daily_stats_date: String::new(),
        caps_categories: None,
        caps_checked_at: None,
    }
}

/// Search parameters, mirroring `TorznabSearchParams`. At least one of `q`/`cats`/`imdbid` should
/// be set; Torznab ignores parameters it does not recognise.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchParams {
    #[serde(default)]
    pub q: Option<String>,
    /// Comma-separated Torznab category IDs, e.g. `"2000,5000"`.
    #[serde(default)]
    pub cats: Option<String>,
    #[serde(default)]
    pub imdbid: Option<String>,
    #[serde(default)]
    pub season: Option<String>,
    #[serde(default)]
    pub ep: Option<String>,
}

/// One release returned by an indexer.
///
/// The serialised shape is exactly the old app `TorznabResult` (camelCase, `imdbId` omitted when
/// absent) so a comparison against the old app's implementation is like for like.
/// `guid` and `indexer_id` are carried for dedup and metrics and are deliberately not serialised —
/// the old app type has no such fields and the wire shape is what the corpus was captured against.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub title: String,
    /// Canonical lowercase hex, normalised by [`crate::indexer::infohash::normalize_info_hash`].
    /// Empty when the indexer exposed no hash.
    pub info_hash: String,
    pub magnet_url: String,
    pub download_url: String,
    /// Bytes. 0 when the feed omitted or mangled `<size>`.
    pub size: u64,
    pub seeders: u32,
    pub leechers: u32,
    pub indexer_name: String,
    /// Raw RFC-822 string straight from `<pubDate>`, unparsed — same as the old app.
    pub publish_date: String,
    pub categories: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,

    /// RSS `<guid>`. Internal: used for infohash recovery and as a dedup fallback key.
    #[serde(skip)]
    pub guid: String,
    /// `indexers.id` of the source row. Internal: metric labels and per-indexer accounting.
    #[serde(skip)]
    pub indexer_id: i64,
}

/// A category (optionally with subcats) advertised by a Torznab `t=caps` response.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexerCategory {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subcats: Vec<SubCategory>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubCategory {
    pub id: String,
    pub name: String,
}

/// Result of a health probe, mirroring the old app `IndexerHealth`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IndexerHealth {
    pub status: HealthStatus,
    pub response_time_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<IndexerCategory>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    Ok,
    Error,
}

impl HealthStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            HealthStatus::Ok => "ok",
            HealthStatus::Error => "error",
        }
    }
}
