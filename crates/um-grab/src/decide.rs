//! The grab decision chain: given a monitored item and everything an indexer search returned,
//! work out which release to grab, or why none was grabbed.
//!
//! Ported from `searchAndScoreItem` in `app/src/lib/automation/grabber.ts`. The pieces it is built
//! from — scope filtering, the hard gates, auto-pick ranking — are in `um-rank` and were gated on
//! the 56,408-case corpus; this is the order they run in and what happens between them.
//!
//! It does no I/O. Everything it needs — the profile, its custom formats, the quality tiers, the
//! blocklist, which releases have been seen before, which indexers have hit their daily cap —
//! arrives as an argument. That is what makes the decision testable without a database, and it
//! keeps every query in one place in the caller rather than scattered through the chain.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use um_rank::{
    auto_pick_score, detect_suspicious_upscale, evaluate_gates, filter_by_scope, find_best_release,
    gate_key, grabber::parse_conditions, grabber::ProfileScoring, parse_release_name, Candidate,
    GateConfig, GateReason, MediaType, ProfileFormat, ScopeItem, TierTable,
};

/// Why no release was grabbed. `None` alongside a winner means the grab went ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Indexers returned zero hits.
    NoResults,
    /// Hits found, none matched the scope filter.
    ScopeMismatch,
    /// Scope-matched hits exist but every one is dead, so auto-pick will not take any.
    NoSeeders,
    /// Scope-matched hits exist but every one failed a hard gate.
    Gated,
    /// The scope columns are empty or malformed, so the search was never made.
    DegenerateScope,
}

/// One candidate with everything the decision worked out about it, in the shape the old app persists to
/// `grab_results.candidates` and the admin picker reads back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredCandidate {
    /// Index into the pool the decision was given.
    #[serde(skip)]
    pub index: usize,
    pub score: i64,
    /// True only for the release that will actually be sent to the download client.
    pub selected: bool,
    /// Hard-gate failures. Empty means it passed every gate and is auto-grabbable. A gated release
    /// still appears here, with its reasons, so the picker can say why it was not taken.
    pub gates: Vec<GateReason>,
    /// Fake-2160p suspicion. Informational only: it costs a ranking penalty and shows a warning,
    /// and never makes a release ungrabbable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upscale_warning: Option<String>,
}

/// What the decision concluded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    /// Every scope-matched candidate, scored, in pool order.
    pub scored: Vec<ScoredCandidate>,
    /// Index into the pool of the release to grab.
    pub best: Option<usize>,
    pub skip_reason: Option<SkipReason>,
}

/// Everything the decision needs that would otherwise be a query.
pub struct DecisionInputs<'a> {
    /// The item's quality profile. A missing profile is the caller's problem to substitute — see
    /// [`fallback_profile`].
    pub profile_id: i64,
    /// The profile's `conditions` column, verbatim. Malformed JSON is treated as no conditions,
    /// which is what the old app does rather than failing the grab.
    pub profile_conditions: &'a str,
    pub delay_minutes: i64,
    pub formats: &'a [ProfileFormat],
    pub tiers: &'a TierTable,
    /// Lowercased blocklisted info hashes.
    pub blocked: &'a HashSet<String>,
    pub gate_config: GateConfig,
    pub language: &'a str,
    pub audio_mode: &'a str,
    /// When each release was first seen, keyed by [`gate_key`]. Absent means "seen now".
    pub first_seen: &'a HashMap<String, i64>,
    pub now_ms: i64,
    /// Whether the indexer a pool entry came from has hit its daily grab cap, by pool index.
    ///
    /// A closure rather than a set of names because a [`Candidate`] carries no indexer identity —
    /// ranking and gating have no use for one — and the caller already holds the rows that map a
    /// result to its indexer. Their releases stay visible in the picker either way; the cap only
    /// takes them out of the automatic pick.
    pub grab_limited: &'a dyn Fn(usize) -> bool,
}

/// The profile an item falls back to when the one it names has been deleted.
///
/// Id 0 with no conditions: a deleted profile must not permanently block an item from ever being
/// scored or grabbed.
pub fn fallback_profile() -> (i64, &'static str, i64) {
    (0, "[]", 0)
}

/// Whether an item's scope is degenerate — `episodes` or `seasons` scope with nothing in it.
///
/// Worth checking before searching rather than after: `build_search_params` falls back to a
/// title-only query for an empty scope, which returns unrelated content that then has to be
/// thrown away. Bailing out early saves the indexers the request.
pub fn is_degenerate_scope(item: &ScopeItem<'_>) -> bool {
    if item.media_type != "tv" {
        return false;
    }
    match item.scope_type.unwrap_or("full") {
        "episodes" => scope_list_len(item.scope_episodes) == 0,
        "seasons" => scope_list_len(item.scope_seasons) == 0,
        _ => false,
    }
}

fn scope_list_len(column: Option<&str>) -> usize {
    let Some(raw) = column.filter(|raw| !raw.is_empty()) else {
        return 0;
    };
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => items.len(),
        _ => 0,
    }
}

/// Score a search result pool for one item and pick the release to grab.
///
/// `pool` is what the indexers returned, before any scope filtering.
pub fn decide(
    pool: &[Candidate<'_>],
    item: &ScopeItem<'_>,
    media_type: MediaType,
    inputs: &DecisionInputs<'_>,
) -> Decision {
    if pool.is_empty() {
        return Decision {
            scored: Vec::new(),
            best: None,
            skip_reason: Some(SkipReason::NoResults),
        };
    }

    // Scope filter. `None` is the not-found sentinel and must not fall back to whatever else the
    // indexers happened to return — that is the bug the sentinel exists to prevent.
    let Some(in_scope) = filter_by_scope(pool, item) else {
        return Decision {
            // Everything is still reported, scored -1, so the picker can show what was found and
            // why none of it was taken.
            scored: (0..pool.len())
                .map(|index| ScoredCandidate {
                    index,
                    score: -1,
                    selected: false,
                    gates: Vec::new(),
                    upscale_warning: None,
                })
                .collect(),
            best: None,
            skip_reason: Some(SkipReason::ScopeMismatch),
        };
    };

    let conditions = parse_conditions(inputs.profile_conditions);
    let profile = ProfileScoring {
        formats: inputs.formats,
        tiers: inputs.tiers,
    };

    // Every scope-matched candidate is scored with the same rank the auto-pick uses, so the order
    // the picker displays is the order the decision made.
    let mut scored: Vec<ScoredCandidate> = in_scope
        .iter()
        .map(|&index| {
            let candidate = &pool[index];
            let meta = parse_release_name(candidate.title);
            ScoredCandidate {
                index,
                score: auto_pick_score(
                    candidate,
                    &conditions,
                    profile,
                    inputs.language,
                    inputs.audio_mode,
                    Some(media_type),
                ),
                selected: false,
                gates: evaluate_gates(candidate, inputs.gate_config, inputs.blocked),
                upscale_warning: detect_suspicious_upscale(
                    meta.resolution.as_deref(),
                    media_type,
                    candidate.size as f64,
                    candidate.title,
                )
                .reason
                .map(str::to_string),
            }
        })
        .collect();

    let gated_count = scored.iter().filter(|c| !c.gates.is_empty()).count();
    let passing: Vec<usize> = scored
        .iter()
        .filter(|c| c.gates.is_empty())
        .map(|c| c.index)
        .collect();

    // The delay gate: a release has to have been visible for the profile's delay before it can be
    // auto-grabbed. A delay of 0 skips the check entirely, so the common case costs nothing.
    let delay_ms = inputs.delay_minutes.max(0) * 60_000;
    let grabbable: Vec<usize> = passing
        .into_iter()
        .filter(|&index| {
            if delay_ms == 0 {
                return true;
            }
            match inputs.first_seen.get(gate_key(&pool[index])) {
                Some(&first_seen) => inputs.now_ms - first_seen >= delay_ms,
                // Never seen before means it is being seen now, so it has waited no time at all.
                None => false,
            }
        })
        // An indexer at its daily grab cap keeps its releases in the picker but out of the
        // automatic pick.
        .filter(|&index| !(inputs.grab_limited)(index))
        .collect();

    let candidates: Vec<Candidate<'_>> = grabbable.iter().map(|&index| pool[index]).collect();
    let best_local = find_best_release(
        &candidates,
        &conditions,
        profile,
        inputs.language,
        // The gates already ran above, so running them again inside the pick would be redundant.
        None,
        inputs.audio_mode,
        Some(media_type),
    );
    let best = best_local.map(|local| grabbable[local]);

    let skip_reason = match best {
        Some(winner) => {
            if let Some(entry) = scored.iter_mut().find(|c| c.index == winner) {
                entry.selected = true;
            }
            None
        }
        None => {
            // Everything was gated, or nothing was alive. "Every gate failure was `dead`" reads as
            // no seeders rather than as a gate, because that is the more useful thing to be told.
            if scored.iter().all(|c| !c.gates.is_empty()) && gated_count > 0 {
                let all_dead = scored
                    .iter()
                    .flat_map(|c| c.gates.iter())
                    .all(|reason| *reason == GateReason::Dead);
                Some(if all_dead {
                    SkipReason::NoSeeders
                } else {
                    SkipReason::Gated
                })
            } else {
                Some(SkipReason::NoSeeders)
            }
        }
    };

    Decision {
        scored,
        best,
        skip_reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiers() -> TierTable {
        TierTable::from_rows([("WEBDL-1080p".to_string(), 12, 12)])
    }

    fn inputs<'a>(
        blocked: &'a HashSet<String>,
        first_seen: &'a HashMap<String, i64>,
        grab_limited: &'a dyn Fn(usize) -> bool,
        tiers: &'a TierTable,
        conditions: &'a str,
        delay_minutes: i64,
    ) -> DecisionInputs<'a> {
        DecisionInputs {
            profile_id: 1,
            profile_conditions: conditions,
            delay_minutes,
            formats: &[],
            tiers,
            blocked,
            gate_config: GateConfig {
                min_seeders: 1,
                max_size_bytes: 100 * 1024 * 1024 * 1024,
            },
            language: "any",
            audio_mode: "any",
            first_seen,
            now_ms: 1_000_000,
            grab_limited,
        }
    }

    fn movie<'a>(title: &'a str) -> ScopeItem<'a> {
        ScopeItem {
            media_type: "movie",
            title,
            year: None,
            scope_type: Some("movie"),
            scope_seasons: None,
            scope_episodes: None,
        }
    }

    fn candidate<'a>(title: &'a str, hash: &'a str, seeders: u32) -> Candidate<'a> {
        Candidate {
            title,
            info_hash: hash,
            size: 2 * 1024 * 1024 * 1024,
            seeders,
        }
    }

    #[test]
    fn an_empty_pool_is_no_results() {
        let (blocked, seen, tiers) = (HashSet::new(), HashMap::new(), tiers());
        let never = |_: usize| false;
        let decision = decide(
            &[],
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &seen, &never, &tiers, "[]", 0),
        );
        assert_eq!(decision.skip_reason, Some(SkipReason::NoResults));
        assert!(decision.best.is_none());
    }

    #[test]
    fn it_picks_the_best_live_release_and_marks_it_selected() {
        let (blocked, seen, tiers) = (HashSet::new(), HashMap::new(), tiers());
        let never = |_: usize| false;
        let pool = [
            candidate("A.Film.2019.720p.WEB-DL.x264-AAA", "aa", 10),
            candidate("A.Film.2019.1080p.WEB-DL.x264-BBB", "bb", 10),
        ];
        let decision = decide(
            &pool,
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &seen, &never, &tiers, "[]", 0),
        );
        assert_eq!(
            decision.best,
            Some(1),
            "1080p out-ranks 720p at equal seeds"
        );
        assert_eq!(decision.skip_reason, None);
        assert!(decision.scored[1].selected);
        assert!(!decision.scored[0].selected);
    }

    #[test]
    fn a_dead_pool_reports_no_seeders_rather_than_gated() {
        let (blocked, seen, tiers) = (HashSet::new(), HashMap::new(), tiers());
        let never = |_: usize| false;
        let pool = [candidate("A.Film.2019.1080p.WEB-DL", "aa", 0)];
        let decision = decide(
            &pool,
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &seen, &never, &tiers, "[]", 0),
        );
        assert_eq!(decision.skip_reason, Some(SkipReason::NoSeeders));
        assert_eq!(decision.scored[0].gates, [GateReason::Dead]);
    }

    #[test]
    fn a_sample_is_gated_and_reported_as_such() {
        let (blocked, seen, tiers) = (HashSet::new(), HashMap::new(), tiers());
        let never = |_: usize| false;
        let pool = [candidate("A.Film.2019.1080p.WEB-DL.sample.mkv", "aa", 20)];
        let decision = decide(
            &pool,
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &seen, &never, &tiers, "[]", 0),
        );
        assert_eq!(decision.skip_reason, Some(SkipReason::Gated));
        assert!(decision.best.is_none());
        // Still reported, with its reason, so the picker can explain itself.
        assert_eq!(decision.scored[0].gates, [GateReason::Sample]);
    }

    #[test]
    fn a_blocklisted_release_is_kept_out_of_the_pick_but_still_listed() {
        let blocked: HashSet<String> = ["aa".to_string()].into_iter().collect();
        let (seen, tiers) = (HashMap::new(), tiers());
        let never = |_: usize| false;
        let pool = [
            candidate("A.Film.2019.2160p.BluRay.REMUX", "aa", 99),
            candidate("A.Film.2019.1080p.WEB-DL", "bb", 5),
        ];
        let decision = decide(
            &pool,
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &seen, &never, &tiers, "[]", 0),
        );
        assert_eq!(decision.best, Some(1), "the better release is blocklisted");
        assert_eq!(decision.scored[0].gates, [GateReason::Blocklisted]);
    }

    #[test]
    fn the_delay_gate_holds_a_release_until_it_has_been_seen_long_enough() {
        let blocked = HashSet::new();
        let tiers = tiers();
        let never = |_: usize| false;
        let pool = [candidate("A.Film.2019.1080p.WEB-DL", "aa", 10)];

        // First sighting: nothing has waited yet.
        let decision = decide(
            &pool,
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &HashMap::new(), &never, &tiers, "[]", 30),
        );
        assert!(decision.best.is_none(), "a release seen just now must wait");

        // Seen 31 minutes ago, against a 30-minute delay.
        let seen: HashMap<String, i64> = [("aa".to_string(), 1_000_000 - 31 * 60_000)]
            .into_iter()
            .collect();
        let decision = decide(
            &pool,
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &seen, &never, &tiers, "[]", 30),
        );
        assert_eq!(decision.best, Some(0));
    }

    #[test]
    fn a_grab_capped_indexer_is_skipped_by_the_pick_only() {
        let (blocked, seen, tiers) = (HashSet::new(), HashMap::new(), tiers());
        // The better release came from an indexer that has hit its daily cap.
        let capped = |index: usize| index == 0;
        let pool = [
            candidate("A.Film.2019.2160p.BluRay.REMUX", "aa", 50),
            candidate("A.Film.2019.1080p.WEB-DL", "bb", 50),
        ];
        let decision = decide(
            &pool,
            &movie("A Film"),
            MediaType::Movie,
            &inputs(&blocked, &seen, &capped, &tiers, "[]", 0),
        );
        assert_eq!(decision.best, Some(1));
        // It is still listed and still ungated — the cap is not a gate.
        assert!(decision.scored[0].gates.is_empty());
    }

    #[test]
    fn nothing_matching_the_scope_is_reported_rather_than_grabbing_something_else() {
        let (blocked, seen, tiers) = (HashSet::new(), HashMap::new(), tiers());
        let never = |_: usize| false;
        let item = ScopeItem {
            media_type: "tv",
            title: "One Piece",
            year: None,
            scope_type: Some("episodes"),
            scope_seasons: None,
            scope_episodes: Some(r#"[{"s":13,"e":422}]"#),
        };
        // A real release of the wrong episode. Falling back to it is the bug the sentinel exists
        // to prevent.
        let pool = [candidate("One Piece - 999 [1080p]", "aa", 40)];
        let decision = decide(
            &pool,
            &item,
            MediaType::Tv,
            &inputs(&blocked, &seen, &never, &tiers, "[]", 0),
        );
        assert_eq!(decision.skip_reason, Some(SkipReason::ScopeMismatch));
        assert!(decision.best.is_none());
        assert_eq!(decision.scored[0].score, -1, "reported, not ranked");
    }

    #[test]
    fn a_degenerate_scope_is_caught_before_any_search() {
        let empty = ScopeItem {
            media_type: "tv",
            title: "One Piece",
            year: None,
            scope_type: Some("episodes"),
            scope_seasons: None,
            scope_episodes: Some("[]"),
        };
        assert!(is_degenerate_scope(&empty));

        let malformed = ScopeItem {
            scope_episodes: Some("not json"),
            ..empty
        };
        assert!(is_degenerate_scope(&malformed));

        let real = ScopeItem {
            scope_episodes: Some(r#"[{"s":1,"e":1}]"#),
            ..empty
        };
        assert!(!is_degenerate_scope(&real));

        // A movie has no scope columns to be degenerate.
        assert!(!is_degenerate_scope(&movie("A Film")));
    }

    #[test]
    fn a_missing_profile_falls_back_to_one_that_grabs_anything() {
        let (id, conditions, delay) = fallback_profile();
        assert_eq!(id, 0);
        assert_eq!(delay, 0);
        // A deleted profile must not block an item from ever being grabbed.
        assert!(parse_conditions(conditions).is_empty());
    }
}
