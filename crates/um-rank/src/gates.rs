//! The hard decision gates, ported from `app/src/lib/automation/gates.ts`.
//!
//! A release is judged in two stages. These gates are the first: pass/fail conditions that make a
//! release ungrabbable whatever its quality — blocklisted, dead, a sample, or absurdly oversized.
//! A gated release is never auto-grabbed, and carries machine-readable reasons so the UI can say
//! why nothing downloaded. Ranking (`crate::grabber`) is the second stage and only sees releases
//! that passed.
//!
//! The interactive picker still lists gated releases with their reasons and an admin can
//! override-grab any of them; only the automatic path excludes them.
//!
//! Thresholds are runtime settings on the old app (`gate_min_seeders`, `gate_max_size_movie_gb`,
//! `gate_max_size_tv_gb`, where 0 disables the size cap). Resolving them is a database read, so it
//! stays with the caller — this module takes the resolved [`GateConfig`].

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::js::re;
use crate::Candidate;

/// Why a release failed. The order of the enum is the evaluation order, and the order reasons come
/// back in is part of the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateReason {
    Blocklisted,
    Dead,
    Sample,
    Oversize,
}

impl GateReason {
    /// The human label the UI shows, kept beside the variant so the two cannot drift.
    pub fn label(self) -> &'static str {
        match self {
            GateReason::Blocklisted => "Blocklisted (previously failed)",
            GateReason::Dead => "No seeders",
            GateReason::Sample => "Sample file",
            GateReason::Oversize => "Exceeds max size",
        }
    }
}

/// Resolved gate thresholds for one media type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateConfig {
    #[serde(rename = "minSeeders")]
    pub min_seeders: u32,
    /// Bytes. 0 disables the cap.
    #[serde(rename = "maxSizeBytes")]
    pub max_size_bytes: u64,
}

// "sample" as a whole token — delimited by non-letters or the ends of the string — so it catches
// "Movie.2020.SAMPLE.mkv" and "[sample]" but not "Resample" or a group named "EXAMPLE".
//
// The delimiter classes stay Unicode-mode (a negated ASCII class could match invalid UTF-8, which
// the regex crate rejects); only the literal is ASCII-folded. That is exactly the JS behaviour,
// where a non-`/u` `[^a-z]` with the `i` flag excludes both cases of the ASCII letters and nothing
// else.
static SAMPLE_RE: LazyLock<Regex> =
    LazyLock::new(|| re("(?:^|[^a-zA-Z])(?i-u:sample)(?:[^a-zA-Z]|$)"));

/// Run every hard gate against one release, returning the reasons it failed. Empty means it
/// passed.
///
/// `blocked` is a pre-loaded set of lowercased blocklisted info hashes, so the check is O(1) per
/// candidate and the database is read once per search rather than once per release.
pub fn evaluate_gates(
    result: &Candidate<'_>,
    config: GateConfig,
    blocked: &HashSet<String>,
) -> Vec<GateReason> {
    let mut reasons = Vec::new();

    if !result.info_hash.is_empty() && blocked.contains(&result.info_hash.to_lowercase()) {
        reasons.push(GateReason::Blocklisted);
    }
    if result.seeders < config.min_seeders {
        reasons.push(GateReason::Dead);
    }
    if SAMPLE_RE.is_match(result.title) {
        reasons.push(GateReason::Sample);
    }
    if config.max_size_bytes > 0 && result.size > 0 && result.size > config.max_size_bytes {
        reasons.push(GateReason::Oversize);
    }

    reasons
}

/// Stable identity for a candidate across the passing/gated split: the info hash, or the title
/// when the indexer exposed no hash.
pub fn gate_key<'a>(result: &Candidate<'a>) -> &'a str {
    if result.info_hash.is_empty() {
        result.title
    } else {
        result.info_hash
    }
}

/// Split a candidate list into the releases that pass every gate and the reasons the rest failed,
/// keyed by [`gate_key`]. The caller loads the config and blocklist once and shares them across
/// partitions in the same request.
pub fn partition_by_gates<'a>(
    results: &[Candidate<'a>],
    config: GateConfig,
    blocked: &HashSet<String>,
) -> (Vec<Candidate<'a>>, Vec<(&'a str, Vec<GateReason>)>) {
    let mut passing = Vec::new();
    let mut gated = Vec::new();
    for result in results {
        let reasons = evaluate_gates(result, config, blocked);
        if reasons.is_empty() {
            passing.push(*result);
        } else {
            gated.push((gate_key(result), reasons));
        }
    }
    (passing, gated)
}
