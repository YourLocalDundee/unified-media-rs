//! Release-name parsing, quality scoring and the grab-decision chain.
//!
//! This is the Phase 1.3 port of the old app `lib/automation` parse/rank modules: the parser
//! and its two scorers, the named release flags, quality-profile scoring with custom formats, the
//! hard decision gates, fake-upscale detection, scope keys and the pure core of the grabber.
//!
//! Everything here is a pure function. Nothing reads the database or the network — the caller
//! loads rows (custom formats, quality tiers, the blocklist, gate thresholds) and hands them in,
//! which is also what makes the whole surface testable against the captured TS corpus in
//! `tests/fixtures/golden-parse-rank`.
//!
//! Parity with the old app is the contract, quirks included; each module documents the ones that would
//! otherwise look like bugs to fix.

mod js;

pub mod books;
pub mod fake_upscale;
pub mod flags;
pub mod gates;
pub mod grabber;
pub mod parser;
pub mod quality;
pub mod scope_key;
pub mod title;

pub use fake_upscale::{detect_suspicious_upscale, UpscaleCheck};
pub use flags::{matching_flags, revision_level, FLAG_KEYS};
pub use gates::{evaluate_gates, gate_key, GateConfig, GateReason};
pub use grabber::{
    arc_pack_dedupe_key, arc_pack_queries, auto_pick_score, build_search_params, filter_arc_packs,
    filter_by_scope, filter_season_packs, find_best_release, season_pack_query,
    select_covering_packs, split_tiers, ChosenPack, EpisodeNumber, GateOpts, PackCandidate,
    ScopeItem, ScoredCandidate,
};
pub use parser::{
    extract_title, parse_audio_mode, parse_language, parse_release_name, score_release,
    score_release_soft, AudioMode, QualityCondition, ReleaseMeta,
};
pub use quality::{score_with_profile, ProfileFormat, ScoreResult, TierTable};
pub use scope_key::compute_scope_key;
pub use title::{item_titles, names_title, sort_key};

use serde::{Deserialize, Serialize};

/// Which library the caller is grabbing for. Only ever `movie` or `tv`; several thresholds and
/// penalties are chosen per type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Movie,
    Tv,
}

/// The fields of an indexer result that parsing, gating and ranking actually read.
///
/// Borrowed rather than owned, and deliberately not `um_clients::SearchResult`: this crate stays
/// free of the client layer so both the indexer and the automation service can hand it whatever
/// they already have — a fresh search result or a candidate row replayed out of `grab_results`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate<'a> {
    pub title: &'a str,
    /// Lowercase hex, or empty when the indexer exposed no hash.
    pub info_hash: &'a str,
    /// Bytes. 0 when the feed omitted or mangled the size.
    pub size: u64,
    pub seeders: u32,
}
