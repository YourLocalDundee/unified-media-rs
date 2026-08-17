//! `indexers` — the indexer catalogue that Phase 1 (um-indexer) fans out over.

use serde::{Deserialize, Serialize};

/// One configured indexer. Managed only at `/admin/indexers`; seeded from the built-in catalog
/// with `INSERT OR IGNORE`, protected by the `idx_indexers_name` unique index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Indexer {
    pub id: i64,
    pub name: String,
    pub torznab_url: String,
    /// Empty string, not NULL, when the indexer needs no key.
    pub api_key: String,
    /// 0/1.
    pub enabled: i64,
    pub last_health_check: Option<i64>,
    /// Free text written by the health probe: `ok`, or an error string.
    pub health_status: Option<String>,
    /// 0/1.
    pub requires_auth: i64,
    /// 0/1.
    pub requires_flaresolverr: i64,
    /// `torznab` for the generic client; anything else selects a custom adapter.
    pub search_type: String,
    pub description: Option<String>,
    /// JSON blob of credentials awaiting a successful test.
    pub pending_credentials: Option<String>,
    pub base_url: Option<String>,
    /// Failures in a row; reset to 0 on any success.
    pub consecutive_failures: i64,
    /// Unix-ms until which exponential backoff keeps this indexer out of searches. NULL = not
    /// backed off.
    pub disabled_until: Option<i64>,
    /// Searches per minute. 0 = unlimited.
    pub rate_limit_per_min: i64,
    /// 0 = unlimited.
    pub rate_limit_queries_per_day: i64,
    /// 0 = unlimited.
    pub rate_limit_grabs_per_day: i64,
    pub daily_query_count: i64,
    pub daily_grab_count: i64,
    /// UTC day the daily counters belong to; empty string before the first reset.
    pub daily_stats_date: String,
    /// JSON `IndexerCategory[]` from the Torznab `t=caps` probe. NULL = never probed.
    pub caps_categories: Option<String>,
    pub caps_checked_at: Option<i64>,
}

impl Indexer {
    /// Whether this indexer is currently usable for a search: enabled and not inside a backoff
    /// window. Mirrors the `getSearchableIndexers()` predicate in `lib/indexer/config.ts`.
    pub fn is_searchable_at(&self, now_ms: i64) -> bool {
        self.enabled != 0 && self.disabled_until.is_none_or(|until| until <= now_ms)
    }
}
