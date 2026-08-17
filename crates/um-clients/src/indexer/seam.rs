//! Seam for Phase 1.3 (release-name parsing and ranking). Nothing here parses a release name.
//!
//! Phase 1.3 is the highest-risk logic port in the plan and is gated on golden-file tests captured
//! from real TS output before any of it is written. So the fan-out ends where identity-based work
//! ends: fetch, typed results, dedupe on infohash/GUID/URL, order by seeders. Everything that
//! needs to *understand* a title plugs in here.
//!
//! What Phase 1.3 fills in:
//!
//! - A `ParsedRelease` type (resolution, source, codec, group, edition, season/episode, proper /
//!   repack, language flags) produced from [`SearchResult::title`].
//! - An implementation of [`ReleaseRanker`] that orders results by what the parsed title says,
//!   rather than by seeders alone.
//! - Title-similarity dedup, which needs parsed titles and therefore cannot live in
//!   [`super::dedupe`].
//!
//! Not part of this seam: the hard gates and custom-format scoring
//! (`lib/automation/gates.ts`, `lib/automation/quality.ts`, documented in
//! `docs/features/decision-engine.md`). Plan step 1.4 leaves quality-profile evaluation in the
//! automation layer, so it moves in Phase 2 and calls this service rather than living inside it.
//!
//! What Phase 1.3 does **not** need to change: the client trait, the Torznab client, the registry,
//! the fan-out, the circuit breaker, or the wire shape of [`SearchResult`]. The ranker is handed
//! owned results and returns owned results, so it can drop, reorder, or annotate freely.
//!
//! Until then the service uses [`SeederRanker`], which is exactly the ordering
//! `searchAllIndexers` returns today.
//!
//! The golden fixtures that gate this work are already captured and landed:
//! `tests/fixtures/golden-parse-rank/` holds 56,408 executed TS input/output pairs, and
//! `tests/golden_parse_rank.rs` is the harness. Its pending assertions are `#[ignore]`d behind the
//! `golden-parity` feature; the README next to the fixtures documents the two edits that switch
//! them on. Write the port against those fixtures rather than against a reading of the TS.

use super::types::{SearchParams, SearchResult};

/// Final ordering/filtering stage of a search.
pub trait ReleaseRanker: Send + Sync {
    /// Called once per search with every deduplicated result, in seeder-descending order.
    fn rank(&self, params: &SearchParams, results: Vec<SearchResult>) -> Vec<SearchResult>;
}

/// Current behaviour: results are already deduped and sorted by seeders, so this is a pass-through.
#[derive(Debug, Clone, Copy, Default)]
pub struct SeederRanker;

impl ReleaseRanker for SeederRanker {
    fn rank(&self, _params: &SearchParams, results: Vec<SearchResult>) -> Vec<SearchResult> {
        results
    }
}
