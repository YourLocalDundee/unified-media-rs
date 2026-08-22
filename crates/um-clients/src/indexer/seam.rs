//! The boundary between identity-based search work and work that has to understand a release
//! name.
//!
//! The fan-out ends where identity ends: fetch, typed results, dedupe on infohash/GUID/URL, order
//! by seeders. Anything that needs to read a *title* plugs in here, through [`ReleaseRanker`].
//!
//! Parsing and scoring live in `um-rank`, and [`super::rank`] is the
//! [`ReleaseRanker`] built on them: quality ordering plus optional title-similarity dedup, which
//! needs parsed titles and therefore cannot live in [`super::dedupe`]. The 56,408-case corpus that
//! gated the port is in `tests/fixtures/golden-parse-rank/`.
//!
//! Still not part of this seam: the hard gates and custom-format scoring. Those need a quality
//! profile, and a search does not have one — the automation layer holds the profile and applies
//! them to what this returns. `um-rank` carries that logic for it; the indexer never applies it.
//!
//! The ranker is handed owned results and returns owned results, so it can drop, reorder, or
//! annotate freely — none of the client trait, the Torznab client, the registry, the fan-out, the
//! circuit breaker, or the wire shape of [`SearchResult`] changes when it does.
//!
//! [`SeederRanker`] is the pass-through, for a caller that wants the fan-out's own ordering. The
//! service ranks by quality unless asked otherwise.

use super::types::{SearchParams, SearchResult};

/// Final ordering/filtering stage of a search.
pub trait ReleaseRanker: Send + Sync {
    /// Called once per search with every deduplicated result, in seeder-descending order.
    fn rank(&self, params: &SearchParams, results: Vec<SearchResult>) -> Vec<SearchResult>;
}

/// No ranking at all: results arrive deduped and sorted by seeders, so this hands them straight
/// back. What a caller asking for `rank=seeders` gets.
#[derive(Debug, Clone, Copy, Default)]
pub struct SeederRanker;

impl ReleaseRanker for SeederRanker {
    fn rank(&self, _params: &SearchParams, results: Vec<SearchResult>) -> Vec<SearchResult> {
        results
    }
}
