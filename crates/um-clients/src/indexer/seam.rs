//! The boundary between identity-based search work and work that has to understand a release
//! name.
//!
//! The fan-out ends where identity ends: fetch, typed results, dedupe on infohash/GUID/URL, order
//! by seeders. Anything that needs to read a *title* plugs in here, through [`ReleaseRanker`].
//!
//! Phase 1.3 filled that in. Parsing and scoring live in `um-rank`, and [`super::rank`] is the
//! [`ReleaseRanker`] built on them: quality ordering plus optional title-similarity dedup, which
//! needs parsed titles and therefore cannot live in [`super::dedupe`]. The 56,408-case corpus that
//! gated the port is in `tests/fixtures/golden-parse-rank/`.
//!
//! Still not part of this seam: the hard gates and custom-format scoring
//! (`lib/automation/gates.ts`, `lib/automation/quality.ts`, documented in
//! `docs/features/decision-engine.md`). Plan step 1.4 leaves quality-profile evaluation in the
//! automation layer, so it moves in Phase 2 and calls this service rather than living inside it.
//! `um-rank` carries the ported gate and profile logic so Phase 2 does not have to port it again,
//! but the indexer never applies it: nothing in a search takes a profile.
//!
//! The ranker is handed owned results and returns owned results, so it can drop, reorder, or
//! annotate freely — none of the client trait, the Torznab client, the registry, the fan-out, the
//! circuit breaker, or the wire shape of [`SearchResult`] changes when it does.
//!
//! [`SeederRanker`] remains the default, because it is exactly the ordering `searchAllIndexers`
//! returns today and the Phase 1.5 shadow diff depends on the default being identical.

use super::types::{SearchParams, SearchResult};

/// Final ordering/filtering stage of a search.
pub trait ReleaseRanker: Send + Sync {
    /// Called once per search with every deduplicated result, in seeder-descending order.
    fn rank(&self, params: &SearchParams, results: Vec<SearchResult>) -> Vec<SearchResult>;
}

/// TS-identical behaviour: results are already deduped and sorted by seeders, so this is a
/// pass-through. The default, and what shadow-mode diffing compares against.
#[derive(Debug, Clone, Copy, Default)]
pub struct SeederRanker;

impl ReleaseRanker for SeederRanker {
    fn rank(&self, _params: &SearchParams, results: Vec<SearchResult>) -> Vec<SearchResult> {
        results
    }
}
