//! Golden-file parity harness for release-name parsing, ranking and the decision gate chain.
//!
//! Every expectation in `tests/fixtures/golden-parse-rank/golden/` is the return value of the real
//! TypeScript function, executed against real captured inputs. Nothing was predicted by reading
//! the source. See the fixture README for provenance and how to regenerate.
//!
//! # What runs today
//!
//! Three groups of tests live here:
//!
//! 1. **Fixture integrity** — always runs. Loads every golden file and its input tables, checks the
//!    case counts and that every index referenced by a case is in range. This is what stops a
//!    half-copied or truncated corpus from looking green.
//! 2. **Live parity** — always runs. The pieces Phase 1.2 already landed (`normalize_info_hash`,
//!    `parse_xml`, `parse_caps_xml`, the category tree) are asserted against the captured TS output
//!    right now, for real.
//! 3. **Full parity** — every function Phase 1.3 ported (parsing, scoring, ranking, gates, scope
//!    keys, pack coverage) plus the Phase 2.2 TMDB arc resolution, through [`ParseRankPort`] as
//!    implemented by [`UmRank`] over `um-rank`.
//!
//! # The `golden-parity` feature
//!
//! Group 3 runs behind the `golden-parity` feature, which CI enables:
//! `cargo test -p um-clients --features golden-parity`. Without it those tests are `#[ignore]`d,
//! so a plain `cargo test` still compiles them but does not spend the ~56k assertions on them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use um_clients::indexer::categories::{child_category_ids, resolve_categories_for_indexer};
use um_clients::indexer::infohash::normalize_info_hash;
use um_clients::indexer::torznab::{parse_caps_xml, parse_xml};

// ═══════════════════════════════════════════════════════════════════════════
// Fixture loading
// ═══════════════════════════════════════════════════════════════════════════

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/golden-parse-rank")
        .canonicalize()
        .expect("fixture directory is missing — see tests/fixtures/golden-parse-rank/README.md")
}

fn read_json(rel: &str) -> Value {
    let path = fixture_root().join(rel);
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path:?}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parsing {path:?}: {e}"))
}

/// One golden file. `cases` is interpreted per fixture; `case_shape` in the file documents how.
#[derive(Debug, Deserialize)]
struct Golden {
    fixture: String,
    case_count: usize,
    cases: Vec<Value>,
}

fn golden(name: &str) -> Golden {
    let v = read_json(&format!("golden/{name}.json"));
    let g: Golden = serde_json::from_value(v).unwrap_or_else(|e| panic!("golden/{name}.json: {e}"));
    assert_eq!(
        g.case_count,
        g.cases.len(),
        "{}: case_count disagrees with the number of cases",
        g.fixture
    );
    g
}

fn release_names() -> Vec<String> {
    serde_json::from_value(read_json("inputs/release_names.json")["names"].take())
        .expect("inputs/release_names.json :: names")
}

fn torznab_results() -> Vec<Value> {
    serde_json::from_value(read_json("inputs/torznab_results.json")["results"].take())
        .expect("inputs/torznab_results.json :: results")
}

fn scoring_config() -> Value {
    read_json("inputs/scoring_config.json")
}

fn scope_inputs() -> Value {
    read_json("inputs/scope_inputs.json")
}

// ═══════════════════════════════════════════════════════════════════════════
// Parity types — the shapes Phase 1.3 has to produce
// ═══════════════════════════════════════════════════════════════════════════

/// `ReleaseMeta` from `lib/automation/types.ts`, in its captured JSON shape.
///
/// Deriving `Deserialize` here is deliberate: it pins the field names and null-vs-absent handling
/// this app must reproduce, and the integrity test below fails if a captured record stops
/// fitting it. `Serialize` is what lets the adapter cross-check that the production type in
/// `um-rank` serialises to the same shape (see `transcode`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseMeta {
    pub resolution: Option<String>,
    pub codec: Option<String>,
    pub source: Option<String>,
    pub group: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub year: Option<i32>,
    #[serde(rename = "parsedTitle")]
    pub parsed_title: Option<String>,
    pub language: Option<String>,
    #[serde(rename = "audioMode")]
    pub audio_mode: Option<AudioMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioMode {
    Dub,
    Sub,
}

/// `GateReason` from `lib/automation/gates.ts`. The order a gate list comes back in is the
/// evaluation order and is part of the contract, so this is compared as a sequence, not a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GateReason {
    Blocklisted,
    Dead,
    Sample,
    Oversize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct GateConfig {
    #[serde(rename = "minSeeders")]
    pub min_seeders: u32,
    /// 0 disables the cap.
    #[serde(rename = "maxSizeBytes")]
    pub max_size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct QualityCondition {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
    pub required: bool,
    #[serde(default)]
    pub negate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Movie,
    Tv,
}

/// Result of `scoreWithProfile`, flattened to the fields the golden file records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileScore {
    pub quality_tier_id: Option<i64>,
    pub quality_tier_weight: i64,
    pub total_score: i64,
    /// `custom_formats[].id` of every format that matched, in the order the old app scorer emitted them.
    pub matched_format_ids: Vec<i64>,
}

/// One candidate as `splitTiers` sees it: a pool index, its rank score, and its gate failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierCandidate {
    pub index: usize,
    pub score: i64,
    pub gates: Vec<GateReason>,
}

/// One pack chosen by `selectCoveringPacks`, plus the requested numbers it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenPack {
    pub release_title: String,
    pub covers: Vec<i64>,
}

/// `SeriesArc` from `lib/media-server/tmdb.ts`, in its captured JSON shape (Phase 2.2).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeriesArc {
    pub id: String,
    pub order: i64,
    pub name: String,
    #[serde(rename = "episodeCount")]
    pub episode_count: usize,
    pub episodes: Vec<ArcEpisode>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArcEpisode {
    pub s: i64,
    pub e: i64,
    pub name: Option<String>,
    #[serde(rename = "airDate")]
    pub air_date: Option<String>,
    #[serde(rename = "stillPath")]
    pub still_path: Option<String>,
    pub overview: Option<String>,
    pub runtime: Option<i64>,
    #[serde(rename = "voteAverage")]
    pub vote_average: Option<f64>,
}

// ═══════════════════════════════════════════════════════════════════════════
// The port under test
// ═══════════════════════════════════════════════════════════════════════════

/// Everything Phase 1.3 (and Phase 2.3, for the profile scorer) has to provide for the pending
/// fixtures to assert against.
///
/// This is a test-only trait on purpose. It is the parity contract, not a design constraint on the
/// production API — implement it as a thin adapter over whatever shape the real code takes.
#[allow(dead_code)]
pub trait ParseRankPort {
    fn parse_release_name(&self, name: &str) -> ReleaseMeta;
    fn extract_title(&self, name: &str) -> Option<String>;
    fn parse_language(&self, name: &str) -> Option<String>;
    fn parse_audio_mode(&self, name: &str) -> Option<AudioMode>;

    /// `None` is a hard rejection and must never be treated as a low score.
    fn score_release(&self, meta: &ReleaseMeta, conditions: &[QualityCondition]) -> Option<i64>;
    fn score_release_soft(&self, meta: &ReleaseMeta, conditions: &[QualityCondition]) -> i64;

    /// Keys of every flag in `FLAG_PATTERNS` that matches, in `scoring_config.flag_order` order.
    fn matching_flags(&self, name: &str) -> Vec<String>;

    fn score_with_profile(
        &self,
        release_title: &str,
        profile_id: i64,
        size_bytes: Option<u64>,
    ) -> ProfileScore;

    fn evaluate_gates(
        &self,
        result: &Value,
        config: GateConfig,
        blocked: &HashSet<String>,
    ) -> Vec<GateReason>;
    fn gate_key(&self, result: &Value) -> String;

    /// `size_bytes` is a float because the capture's size grid probes the 2160p floors at exact
    /// equality, and the episode floor (0.6 GB) is not a whole number of bytes. Truncating it to an
    /// integer would move the boundary cases off the boundary.
    fn detect_suspicious_upscale(
        &self,
        resolution: Option<&str>,
        media_type: MediaType,
        size_bytes: f64,
        title: &str,
    ) -> bool;

    fn compute_scope_key(
        &self,
        media_type: &str,
        scope_type: Option<&str>,
        scope_seasons: Option<&Value>,
        scope_episodes: Option<&Value>,
    ) -> String;

    fn build_search_params(&self, item: &Value) -> (String, String);
    /// `None` is the `not_found` sentinel and is distinct from an empty list.
    fn filter_by_scope(&self, pool: &[Value], item: &Value) -> Option<Vec<usize>>;

    fn auto_pick_score(
        &self,
        result: &Value,
        conditions: &[QualityCondition],
        profile_id: i64,
        language: &str,
        audio_mode: &str,
        media_type: Option<MediaType>,
    ) -> i64;

    /// Index into `pool` of the auto-pick winner, or `None` when the pool is empty or the winner
    /// is dead. `profile` is a `quality_profiles` row; its `conditions` column may be malformed
    /// JSON, which the old app swallows into "no conditions".
    fn find_best_release(
        &self,
        pool: &[Value],
        profile: &Value,
        language: &str,
        gate_type: Option<MediaType>,
        audio_mode: &str,
    ) -> Option<usize>;

    /// Returns `(tier1, tier2)`, each sorted by score descending.
    fn split_tiers(&self, scored: &[TierCandidate]) -> (Vec<TierCandidate>, Vec<TierCandidate>);

    /// Returns the chosen packs and the union of covered numbers (sorted ascending).
    fn select_covering_packs(
        &self,
        requested_nums: &[i64],
        candidates: &[Value],
    ) -> (Vec<ChosenPack>, Vec<i64>);

    /// Phase 2.2. `episode_groups` is the captured groupings list and `group_detail` maps a group
    /// id to that group's detail payload — the two documents `getArcs` fetches. An implementation
    /// resolves the type-5 grouping and flattens it, making no network call; a group id with no
    /// detail entry is the failed-fetch path and yields no arcs.
    fn resolve_arcs(&self, episode_groups: &Value, group_detail: &Value) -> Vec<SeriesArc>;
}

// ═══════════════════════════════════════════════════════════════════════════
// The Phase 1.3 adapter
// ═══════════════════════════════════════════════════════════════════════════

/// [`ParseRankPort`] over the real implementation in `um-rank` (and, for the arcs fixture,
/// `um_clients::tmdb`).
///
/// The adapter exists because the trait is written in the shape the *fixtures* were captured in —
/// JSON values, profile ids, indices into shared input tables — while the production API takes
/// borrowed candidates and pre-loaded rows. Everything database-backed in the old app is loaded here
/// from `inputs/scoring_config.json`, which is what the capture ran against.
pub struct UmRank {
    tiers: um_rank::TierTable,
    /// `quality_profile_formats` joined to `custom_formats`, per profile, in the order the capture's
    /// query returned them.
    formats: HashMap<i64, Vec<um_rank::ProfileFormat>>,
    /// The resolved `getGateConfig(type)` output for each media type.
    gate_configs: HashMap<&'static str, um_rank::GateConfig>,
    /// Seeders per index in `torznab_results`. `splitTiers` reads the pool its candidates came
    /// from, which [`TierCandidate`] does not carry.
    seeders: Vec<u32>,
}

impl UmRank {
    fn from_fixtures() -> Self {
        let cfg = scoring_config();

        let tiers = um_rank::TierTable::from_rows(
            cfg["quality_tiers"].as_array().unwrap().iter().map(|tier| {
                (
                    tier["name"].as_str().unwrap().to_string(),
                    tier["id"].as_i64().unwrap(),
                    tier["weight"].as_i64().unwrap(),
                )
            }),
        );

        let specs_by_id: HashMap<i64, (String, String)> = cfg["custom_formats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|format| {
                (
                    format["id"].as_i64().unwrap(),
                    (
                        format["name"].as_str().unwrap().to_string(),
                        format["specs"].to_string(),
                    ),
                )
            })
            .collect();

        let formats = cfg["profile_format_scores"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(profile_id, pairs)| {
                let rows = pairs
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|pair| {
                        let format_id = pair[0].as_i64().unwrap();
                        let (name, specs) = specs_by_id[&format_id].clone();
                        um_rank::ProfileFormat {
                            format_id,
                            name,
                            specs,
                            score: pair[1].as_i64().unwrap(),
                        }
                    })
                    .collect();
                (profile_id.parse().unwrap(), rows)
            })
            .collect();

        let gate_configs = cfg["gate_configs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| {
                let id = match entry["id"].as_str()? {
                    "movie-default" => "movie",
                    "tv-default" => "tv",
                    _ => return None,
                };
                Some((id, serde_json::from_value(entry["config"].clone()).unwrap()))
            })
            .collect();

        let seeders = torznab_results()
            .iter()
            .map(|result| result["seeders"].as_u64().unwrap_or(0) as u32)
            .collect();

        UmRank {
            tiers,
            formats,
            gate_configs,
            seeders,
        }
    }

    fn profile(&self, profile_id: i64) -> um_rank::grabber::ProfileScoring<'_> {
        um_rank::grabber::ProfileScoring {
            formats: self.formats.get(&profile_id).map_or(&[], Vec::as_slice),
            tiers: &self.tiers,
        }
    }
}

/// The fields of a captured `TorznabResult` the port reads.
fn candidate(result: &Value) -> um_rank::Candidate<'_> {
    um_rank::Candidate {
        title: result["title"].as_str().unwrap_or_default(),
        info_hash: result["infoHash"].as_str().unwrap_or_default(),
        size: result["size"].as_u64().unwrap_or_default(),
        seeders: result["seeders"].as_u64().unwrap_or_default() as u32,
    }
}

/// A captured `monitored_items` row, as the scope functions see it.
fn scope_item(item: &Value) -> um_rank::ScopeItem<'_> {
    um_rank::ScopeItem {
        media_type: item["type"].as_str().unwrap_or_default(),
        title: item["title"].as_str().unwrap_or_default(),
        year: item["year"].as_i64().map(|year| year as i32),
        scope_type: item["scope_type"].as_str(),
        scope_seasons: item["scope_seasons"].as_str(),
        scope_episodes: item["scope_episodes"].as_str(),
    }
}

/// Re-read a value through its serialised form. The two sides of each of these pairs are declared
/// independently — the parity type here from the captured JSON, the production type in `um-rank` —
/// so round-tripping asserts the wire shapes agree as well as the values.
fn transcode<T: serde::Serialize, U: serde::de::DeserializeOwned>(value: &T) -> U {
    serde_json::from_value(serde_json::to_value(value).expect("serialise"))
        .expect("parity type and production type must share a serialised shape")
}

fn to_conditions(conditions: &[QualityCondition]) -> Vec<um_rank::QualityCondition> {
    conditions.iter().map(transcode).collect()
}

fn to_media_type(media_type: MediaType) -> um_rank::MediaType {
    match media_type {
        MediaType::Movie => um_rank::MediaType::Movie,
        MediaType::Tv => um_rank::MediaType::Tv,
    }
}

impl ParseRankPort for UmRank {
    fn parse_release_name(&self, name: &str) -> ReleaseMeta {
        transcode(&um_rank::parse_release_name(name))
    }

    fn extract_title(&self, name: &str) -> Option<String> {
        um_rank::extract_title(name)
    }

    fn parse_language(&self, name: &str) -> Option<String> {
        um_rank::parse_language(name).map(str::to_string)
    }

    fn parse_audio_mode(&self, name: &str) -> Option<AudioMode> {
        um_rank::parse_audio_mode(name).map(|mode| transcode(&mode))
    }

    fn score_release(&self, meta: &ReleaseMeta, conditions: &[QualityCondition]) -> Option<i64> {
        um_rank::score_release(&transcode(meta), &to_conditions(conditions))
    }

    fn score_release_soft(&self, meta: &ReleaseMeta, conditions: &[QualityCondition]) -> i64 {
        um_rank::score_release_soft(&transcode(meta), &to_conditions(conditions))
    }

    fn matching_flags(&self, name: &str) -> Vec<String> {
        um_rank::matching_flags(name)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    fn score_with_profile(
        &self,
        release_title: &str,
        profile_id: i64,
        size_bytes: Option<u64>,
    ) -> ProfileScore {
        let profile = self.profile(profile_id);
        let scored =
            um_rank::score_with_profile(release_title, profile.formats, profile.tiers, size_bytes);
        ProfileScore {
            quality_tier_id: scored.quality_tier_id,
            quality_tier_weight: scored.quality_tier_weight,
            total_score: scored.total_score,
            matched_format_ids: scored
                .matched_formats
                .iter()
                .map(|format| format.format_id)
                .collect(),
        }
    }

    fn evaluate_gates(
        &self,
        result: &Value,
        config: GateConfig,
        blocked: &HashSet<String>,
    ) -> Vec<GateReason> {
        um_rank::evaluate_gates(&candidate(result), transcode(&config), blocked)
            .iter()
            .map(transcode)
            .collect()
    }

    fn gate_key(&self, result: &Value) -> String {
        um_rank::gate_key(&candidate(result)).to_string()
    }

    fn detect_suspicious_upscale(
        &self,
        resolution: Option<&str>,
        media_type: MediaType,
        size_bytes: f64,
        title: &str,
    ) -> bool {
        um_rank::detect_suspicious_upscale(resolution, to_media_type(media_type), size_bytes, title)
            .suspicious
    }

    fn compute_scope_key(
        &self,
        media_type: &str,
        scope_type: Option<&str>,
        scope_seasons: Option<&Value>,
        scope_episodes: Option<&Value>,
    ) -> String {
        um_rank::compute_scope_key(media_type, scope_type, scope_seasons, scope_episodes)
    }

    fn build_search_params(&self, item: &Value) -> (String, String) {
        um_rank::build_search_params(&scope_item(item))
    }

    fn filter_by_scope(&self, pool: &[Value], item: &Value) -> Option<Vec<usize>> {
        let candidates: Vec<um_rank::Candidate<'_>> = pool.iter().map(candidate).collect();
        um_rank::filter_by_scope(&candidates, &scope_item(item))
    }

    fn auto_pick_score(
        &self,
        result: &Value,
        conditions: &[QualityCondition],
        profile_id: i64,
        language: &str,
        audio_mode: &str,
        media_type: Option<MediaType>,
    ) -> i64 {
        um_rank::auto_pick_score(
            &candidate(result),
            &to_conditions(conditions),
            self.profile(profile_id),
            language,
            audio_mode,
            media_type.map(to_media_type),
        )
    }

    fn find_best_release(
        &self,
        pool: &[Value],
        profile: &Value,
        language: &str,
        gate_type: Option<MediaType>,
        audio_mode: &str,
    ) -> Option<usize> {
        let candidates: Vec<um_rank::Candidate<'_>> = pool.iter().map(candidate).collect();
        let conditions =
            um_rank::grabber::parse_conditions(profile["conditions"].as_str().unwrap_or_default());
        let profile_id = profile["id"].as_i64().unwrap();

        // `loadBlocklist()` reads `grab_blocklist`, which the capture's seed step never wrote to —
        // `scoring_config.blocked_hashes` is a constructed set for the gate fixture only. So the
        // blocklist this path saw was empty.
        let blocked = HashSet::new();
        let gate = gate_type.map(|media_type| um_rank::GateOpts {
            media_type: to_media_type(media_type),
            config: self.gate_configs[match media_type {
                MediaType::Movie => "movie",
                MediaType::Tv => "tv",
            }],
            blocked: &blocked,
        });

        um_rank::find_best_release(
            &candidates,
            &conditions,
            self.profile(profile_id),
            language,
            gate,
            audio_mode,
            None,
        )
    }

    fn split_tiers(&self, scored: &[TierCandidate]) -> (Vec<TierCandidate>, Vec<TierCandidate>) {
        let input: Vec<um_rank::ScoredCandidate<usize>> = scored
            .iter()
            .map(|c| um_rank::ScoredCandidate {
                item: c.index,
                score: c.score,
                gates: c.gates.iter().map(transcode).collect(),
                seeders: self.seeders[c.index],
            })
            .collect();
        let back = |tier: Vec<um_rank::ScoredCandidate<usize>>| -> Vec<TierCandidate> {
            tier.into_iter()
                .map(|c| TierCandidate {
                    index: c.item,
                    score: c.score,
                    gates: c.gates.iter().map(transcode).collect(),
                })
                .collect()
        };
        let (tier1, tier2) = um_rank::split_tiers(input);
        (back(tier1), back(tier2))
    }

    fn select_covering_packs(
        &self,
        requested_nums: &[i64],
        candidates: &[Value],
    ) -> (Vec<ChosenPack>, Vec<i64>) {
        let packs: Vec<um_rank::PackCandidate<'_, &str>> = candidates
            .iter()
            .map(|c| um_rank::PackCandidate {
                title: c["title"].as_str().unwrap(),
                seeders: c["seeders"].as_u64().unwrap() as u32,
                score: c["score"].as_i64().unwrap(),
                release: c["release"].as_str().unwrap(),
            })
            .collect();
        // The old app knew numbers only, which is what a season of absolute numbers still does.
        let requested: Vec<(i64, i64)> = requested_nums.iter().map(|&n| (1, n)).collect();
        let (chosen, covered) = um_rank::select_covering_packs(&requested, &[1], packs);
        let numbers = |pairs: Vec<(i64, i64)>| pairs.into_iter().map(|(_, n)| n).collect();
        (
            chosen
                .into_iter()
                .map(|pack| ChosenPack {
                    release_title: pack.release.to_string(),
                    covers: numbers(pack.covers),
                })
                .collect(),
            numbers(covered),
        )
    }

    fn resolve_arcs(&self, episode_groups: &Value, group_detail: &Value) -> Vec<SeriesArc> {
        let Some(group_id) = um_clients::tmdb::select_arc_group(episode_groups) else {
            return Vec::new();
        };
        // The captured payloads are keyed by group id, mirroring the second fetch `getArcs` makes.
        // A missing entry is the 404 scenario, which `getArcs` swallows into "no arcs" so the
        // caller falls back to plain seasons.
        let Some(detail) = group_detail.get(group_id) else {
            return Vec::new();
        };
        um_clients::tmdb::flatten_arc_groups(detail)
            .iter()
            .map(transcode)
            .collect()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// SWITCH-ON POINT (Phase 1.3): switched on — the pending tests run against um-rank.
// ─────────────────────────────────────────────────────────────────────────────
type Port = UmRank;

fn port() -> Port {
    UmRank::from_fixtures()
}

/// Applied to every full-parity test: it runs only under `--features golden-parity`, so a plain
/// `cargo test` stays fast while CI asserts the whole corpus.
macro_rules! pending_parity {
    ($(#[$meta:meta])* fn $name:ident() $body:block) => {
        #[test]
        #[cfg_attr(
            not(feature = "golden-parity"),
            ignore = "corpus parity — run with --features golden-parity"
        )]
        $(#[$meta])*
        fn $name() $body
    };
}

// ═══════════════════════════════════════════════════════════════════════════
// 1. Fixture integrity — always runs
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn manifest_matches_the_files_on_disk() {
    let manifest = read_json("manifest.json");
    let root = fixture_root();
    for group in ["inputs", "golden"] {
        let listed: Vec<String> = serde_json::from_value(manifest[group].clone())
            .unwrap_or_else(|e| panic!("manifest.{group}: {e}"));
        assert!(!listed.is_empty(), "manifest.{group} is empty");
        for name in &listed {
            let path = root.join(group).join(name);
            assert!(
                path.is_file(),
                "manifest lists {group}/{name} but it is missing"
            );
        }
        let on_disk = std::fs::read_dir(root.join(group))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .count();
        assert_eq!(
            on_disk,
            listed.len(),
            "{group}/ has files the manifest does not list"
        );
    }
}

#[test]
fn the_corpus_covers_the_release_shapes_that_break_naive_parsers() {
    let names = release_names();
    assert!(
        names.len() > 1_000,
        "corpus shrank unexpectedly: {}",
        names.len()
    );

    // Each probe is a lowercase substring that must appear somewhere in the corpus. These are the
    // categories the port is most likely to get wrong; if a future trim drops one, this fails.
    let probes = [
        ("season pack", "s02.1080p.bluray"),
        ("arc/range pack", "422-458"),
        ("batch pack", "[batch]"),
        ("absolute numbering", "one piece - 1071"),
        ("multi-audio", "multi-audio"),
        ("dual audio", "dual-audio"),
        ("hdr", "hdr"),
        ("dolby vision", "dv.hdr"),
        ("remux", "remux"),
        ("extended edition", "extended"),
        ("directors cut", "directors.cut"),
        ("remastered", "remastered"),
        ("imax", "imax"),
        ("unrated", "unrated"),
        ("hardcoded subs", "korsub"),
        ("hc subs", "hcsub"),
        ("aka title", "aka"),
        ("sample", "sample"),
        ("cam/ts junk", "hdcam"),
        ("nxnn numbering", "3x04"),
        ("anime group tag", "[subsplease]"),
        ("no quality anchors", "a.movie.with.no.quality.tags"),
    ];
    let haystack: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    for (label, probe) in probes {
        assert!(
            haystack.iter().any(|n| n.contains(probe)),
            "corpus lost coverage for {label} (probe {probe:?})"
        );
    }
}

#[test]
fn every_captured_release_meta_fits_the_parity_type() {
    let g = golden("parse_release_name");
    let names = release_names();
    assert_eq!(
        g.cases.len(),
        names.len(),
        "parse_release_name is positional over release_names"
    );
    for (i, case) in g.cases.iter().enumerate() {
        let _: ReleaseMeta = serde_json::from_value(case.clone())
            .unwrap_or_else(|e| panic!("case {i} ({:?}) does not fit ReleaseMeta: {e}", names[i]));
    }
}

#[test]
fn every_case_index_is_in_range() {
    let names = release_names();
    let results = torznab_results();

    for name in [
        "extract_title",
        "parse_language",
        "parse_audio_mode",
        "flag_patterns",
    ] {
        assert_eq!(
            golden(name).cases.len(),
            names.len(),
            "{name} must be positional over release_names"
        );
    }
    assert_eq!(
        golden("gate_key").cases.len(),
        results.len(),
        "gate_key must be positional over torznab_results"
    );

    // [name_index, ...] fixtures
    for name in [
        "score_release",
        "score_release_soft",
        "score_with_profile",
        "detect_suspicious_upscale",
    ] {
        for (i, c) in golden(name).cases.iter().enumerate() {
            let n = c[0]
                .as_u64()
                .unwrap_or_else(|| panic!("{name} case {i}: first element is not an index"));
            assert!(
                (n as usize) < names.len(),
                "{name} case {i}: name index {n} out of range"
            );
        }
    }
    // [result_index, ...] fixtures
    for name in ["evaluate_gates", "auto_pick_score"] {
        for (i, c) in golden(name).cases.iter().enumerate() {
            let r = c[0]
                .as_u64()
                .unwrap_or_else(|| panic!("{name} case {i}: first element is not an index"));
            assert!(
                (r as usize) < results.len(),
                "{name} case {i}: result index {r} out of range"
            );
        }
    }
}

#[test]
fn gate_reasons_and_flag_keys_deserialize_to_the_parity_enums() {
    for c in golden("evaluate_gates").cases {
        let _: Vec<GateReason> = serde_json::from_value(c[2].clone())
            .expect("gate reasons must fit the GateReason enum");
    }
    let cfg = scoring_config();
    let flag_order: Vec<String> = serde_json::from_value(cfg["flag_order"].clone()).unwrap();
    let known: HashSet<&str> = flag_order.iter().map(String::as_str).collect();
    for c in golden("flag_patterns").cases {
        let hits: Vec<String> = serde_json::from_value(c).unwrap();
        for h in hits {
            assert!(
                known.contains(h.as_str()),
                "flag_patterns emitted unknown flag {h:?}"
            );
        }
    }
}

#[test]
fn gate_configs_and_conditions_deserialize_to_the_parity_types() {
    let cfg = scoring_config();
    for entry in cfg["gate_configs"].as_array().expect("gate_configs") {
        let _: GateConfig = serde_json::from_value(entry["config"].clone()).expect("GateConfig");
    }
    for entry in cfg["condition_sets"].as_array().expect("condition_sets") {
        let _: Vec<QualityCondition> =
            serde_json::from_value(entry["conditions"].clone()).expect("QualityCondition");
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 2. Live parity — always runs, against code Phase 1.2 already landed
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn live_parity_normalize_info_hash() {
    let inputs: Vec<String> =
        serde_json::from_value(scope_inputs()["hash_inputs"].clone()).expect("hash_inputs");
    let g = golden("normalize_info_hash");
    assert_eq!(g.cases.len(), inputs.len());
    for (raw, expected) in inputs.iter().zip(g.cases.iter()) {
        let expected = expected
            .as_str()
            .expect("normalize_info_hash output is a string");
        assert_eq!(
            normalize_info_hash(raw),
            expected,
            "normalize_info_hash({raw:?})"
        );
    }
}

#[test]
fn live_parity_child_category_ids() {
    for c in golden("child_category_ids").cases {
        let parent = c[0].as_str().unwrap();
        let expected: Vec<String> = serde_json::from_value(c[1].clone()).unwrap();
        assert_eq!(
            child_category_ids(parent),
            expected,
            "child_category_ids({parent:?})"
        );
    }
}

#[test]
fn live_parity_resolve_categories_for_indexer() {
    let inputs = scope_inputs();
    let caps: Vec<Value> = serde_json::from_value(inputs["caps_documents"].clone()).unwrap();
    let requested: Vec<String> = serde_json::from_value(inputs["caps_requested"].clone()).unwrap();

    for c in golden("resolve_categories_for_indexer").cases {
        let (ci, ri) = (
            c[0].as_u64().unwrap() as usize,
            c[1].as_u64().unwrap() as usize,
        );
        let expected = c[2].as_str().unwrap();
        let caps_doc = caps[ci].as_str();
        assert_eq!(
            resolve_categories_for_indexer(caps_doc, &requested[ri]),
            expected,
            "resolve_categories_for_indexer({caps_doc:?}, {:?})",
            requested[ri]
        );
    }
}

/// Expand the oversize document, which is stored as a generator directive rather than 5 MB of
/// literal padding.
fn expand_xml(doc: &Value) -> String {
    if let Some(gen) = doc.get("generate") {
        let pad_char = gen["pad_char"].as_str().unwrap();
        let pad_len = gen["pad_len"].as_u64().unwrap() as usize;
        format!(
            "{}{}{}",
            gen["prefix"].as_str().unwrap(),
            pad_char.repeat(pad_len),
            gen["suffix"].as_str().unwrap()
        )
    } else {
        doc["xml"].as_str().unwrap().to_string()
    }
}

#[test]
fn live_parity_parse_xml() {
    let docs: Vec<Value> = serde_json::from_value(read_json("inputs/torznab_xml.json")).unwrap();
    let by_id: HashMap<&str, &Value> = docs
        .iter()
        .map(|d| (d["id"].as_str().unwrap(), d))
        .collect();

    for c in golden("parse_xml").cases {
        let id = c[0].as_str().unwrap();
        let expected = &c[1];
        let xml = expand_xml(by_id[id]);
        // The old app parser returns [] where this one returns Err (oversize / malformed); the
        // client folds that Err into an empty result set, so that is what parity compares.
        let got = parse_xml(&xml, "fixture-indexer", 0).unwrap_or_default();
        let got = serde_json::to_value(&got).unwrap();
        assert_eq!(&got, expected, "parse_xml document {id:?}");
    }
}

#[test]
fn live_parity_parse_caps_xml() {
    let docs: Vec<Value> = serde_json::from_value(read_json("inputs/caps_xml.json")).unwrap();
    let by_id: HashMap<&str, &Value> = docs
        .iter()
        .map(|d| (d["id"].as_str().unwrap(), d))
        .collect();

    for c in golden("parse_caps_xml").cases {
        let id = c[0].as_str().unwrap();
        let expected = &c[1];
        let xml = by_id[id]["xml"].as_str().unwrap();
        let got = parse_caps_xml(xml).unwrap_or_default();
        let got = serde_json::to_value(&got).unwrap();
        assert_eq!(&got, expected, "parse_caps_xml document {id:?}");
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 3. Full parity — compiled always, run under --features golden-parity
// ═══════════════════════════════════════════════════════════════════════════

pending_parity! {
    fn parity_parse_release_name() {
        let p = port();
        let names = release_names();
        for (i, expected) in golden("parse_release_name").cases.iter().enumerate() {
            let expected: ReleaseMeta = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(p.parse_release_name(&names[i]), expected, "parseReleaseName({:?})", names[i]);
        }
    }
}

pending_parity! {
    fn parity_extract_title() {
        let p = port();
        let names = release_names();
        for (i, expected) in golden("extract_title").cases.iter().enumerate() {
            let expected: Option<String> = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(p.extract_title(&names[i]), expected, "extractTitle({:?})", names[i]);
        }
    }
}

pending_parity! {
    fn parity_parse_language() {
        let p = port();
        let names = release_names();
        for (i, expected) in golden("parse_language").cases.iter().enumerate() {
            let expected: Option<String> = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(p.parse_language(&names[i]), expected, "parseLanguage({:?})", names[i]);
        }
    }
}

pending_parity! {
    fn parity_parse_audio_mode() {
        let p = port();
        let names = release_names();
        for (i, expected) in golden("parse_audio_mode").cases.iter().enumerate() {
            let expected: Option<AudioMode> = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(p.parse_audio_mode(&names[i]), expected, "parseAudioMode({:?})", names[i]);
        }
    }
}

pending_parity! {
    fn parity_flag_patterns() {
        let p = port();
        let names = release_names();
        for (i, expected) in golden("flag_patterns").cases.iter().enumerate() {
            let expected: Vec<String> = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(p.matching_flags(&names[i]), expected, "FLAG_PATTERNS({:?})", names[i]);
        }
    }
}

/// Condition sets keyed by the id used in the score fixtures.
fn condition_sets() -> HashMap<String, Vec<QualityCondition>> {
    let cfg = scoring_config();
    cfg["condition_sets"]
        .as_array()
        .expect("condition_sets")
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap().to_string(),
                serde_json::from_value(e["conditions"].clone()).unwrap(),
            )
        })
        .collect()
}

pending_parity! {
    fn parity_score_release() {
        let p = port();
        let names = release_names();
        let sets = condition_sets();
        for c in golden("score_release").cases {
            let n = c[0].as_u64().unwrap() as usize;
            let set_id = c[1].as_str().unwrap();
            let expected: Option<i64> = serde_json::from_value(c[2].clone()).unwrap();
            let meta = p.parse_release_name(&names[n]);
            assert_eq!(
                p.score_release(&meta, &sets[set_id]),
                expected,
                "scoreRelease({:?}, {set_id})",
                names[n]
            );
        }
    }
}

pending_parity! {
    fn parity_score_release_soft() {
        let p = port();
        let names = release_names();
        let sets = condition_sets();
        for c in golden("score_release_soft").cases {
            let n = c[0].as_u64().unwrap() as usize;
            let set_id = c[1].as_str().unwrap();
            let expected = c[2].as_i64().unwrap();
            let meta = p.parse_release_name(&names[n]);
            assert_eq!(
                p.score_release_soft(&meta, &sets[set_id]),
                expected,
                "scoreReleaseSoft({:?}, {set_id})",
                names[n]
            );
        }
    }
}

pending_parity! {
    fn parity_score_with_profile() {
        let p = port();
        let names = release_names();
        for c in golden("score_with_profile").cases {
            let n = c[0].as_u64().unwrap() as usize;
            let profile_id = c[1].as_i64().unwrap();
            let size = c[2].as_u64();
            let expected = ProfileScore {
                quality_tier_id: c[3].as_i64(),
                quality_tier_weight: c[4].as_i64().unwrap(),
                total_score: c[5].as_i64().unwrap(),
                matched_format_ids: serde_json::from_value(c[6].clone()).unwrap(),
            };
            assert_eq!(
                p.score_with_profile(&names[n], profile_id, size),
                expected,
                "scoreWithProfile({:?}, profile {profile_id}, size {size:?})",
                names[n]
            );
        }
    }
}

pending_parity! {
    fn parity_evaluate_gates() {
        let p = port();
        let results = torznab_results();
        let cfg = scoring_config();
        let blocked: HashSet<String> =
            serde_json::from_value(cfg["blocked_hashes"].clone()).unwrap();
        let configs: HashMap<String, GateConfig> = cfg["gate_configs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["id"].as_str().unwrap().to_string(),
                    serde_json::from_value(e["config"].clone()).unwrap(),
                )
            })
            .collect();

        for c in golden("evaluate_gates").cases {
            let r = c[0].as_u64().unwrap() as usize;
            let config_id = c[1].as_str().unwrap();
            let expected: Vec<GateReason> = serde_json::from_value(c[2].clone()).unwrap();
            assert_eq!(
                p.evaluate_gates(&results[r], configs[config_id], &blocked),
                expected,
                "evaluateGates(result {r}, {config_id})"
            );
        }
    }
}

pending_parity! {
    fn parity_gate_key() {
        let p = port();
        let results = torznab_results();
        for (i, expected) in golden("gate_key").cases.iter().enumerate() {
            assert_eq!(p.gate_key(&results[i]), expected.as_str().unwrap(), "gateKey(result {i})");
        }
    }
}

pending_parity! {
    fn parity_detect_suspicious_upscale() {
        let p = port();
        let names = release_names();
        let cfg = scoring_config();
        let sizes: Vec<f64> = cfg["upscale_sizes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();

        // The fixture lists only the combinations that returned true; everything else is false.
        // Sizes are keyed by their bit pattern: the grid lands exactly on the 2160p floors, so two
        // probes that differ only below the decimal point are different cases.
        let mut expected_true: HashSet<(usize, String, u64)> = HashSet::new();
        for c in golden("detect_suspicious_upscale").cases {
            expected_true.insert((
                c[0].as_u64().unwrap() as usize,
                c[1].as_str().unwrap().to_string(),
                c[2].as_f64().unwrap().to_bits(),
            ));
        }

        for (n, name) in names.iter().enumerate() {
            let resolution = p.parse_release_name(name).resolution;
            for (label, mt) in [("movie", MediaType::Movie), ("tv", MediaType::Tv)] {
                for &size in &sizes {
                    let want = expected_true.contains(&(n, label.to_string(), size.to_bits()));
                    assert_eq!(
                        p.detect_suspicious_upscale(resolution.as_deref(), mt, size, name),
                        want,
                        "detectSuspiciousUpscale({name:?}, {label}, {size})"
                    );
                }
            }
        }
    }
}

pending_parity! {
    fn parity_compute_scope_key() {
        let p = port();
        let inputs = scope_inputs();
        let cases: Vec<Value> =
            serde_json::from_value(inputs["scope_key_inputs"].clone()).unwrap();
        for (i, expected) in golden("compute_scope_key").cases.iter().enumerate() {
            let c = &cases[i];
            assert_eq!(
                p.compute_scope_key(
                    c["type"].as_str().unwrap(),
                    c["scope_type"].as_str(),
                    c.get("scope_seasons").filter(|v| !v.is_null()),
                    c.get("scope_episodes").filter(|v| !v.is_null()),
                ),
                expected.as_str().unwrap(),
                "computeScopeKey case {i}"
            );
        }
    }
}

pending_parity! {
    fn parity_build_search_params() {
        let p = port();
        let inputs = scope_inputs();
        let items: Vec<Value> = serde_json::from_value(inputs["items"].clone()).unwrap();
        for (i, expected) in golden("build_search_params").cases.iter().enumerate() {
            let (q, cats) = p.build_search_params(&items[i]["item"]);
            assert_eq!(q, expected["q"].as_str().unwrap(), "buildSearchParams q, item {i}");
            assert_eq!(cats, expected["cats"].as_str().unwrap(), "buildSearchParams cats, item {i}");
        }
    }
}

pending_parity! {
    fn parity_filter_by_scope() {
        let p = port();
        let inputs = scope_inputs();
        let items: Vec<Value> = serde_json::from_value(inputs["items"].clone()).unwrap();
        let pool: Vec<Value> = serde_json::from_value(inputs["scope_pool"].clone()).unwrap();
        for (i, expected) in golden("filter_by_scope").cases.iter().enumerate() {
            let expected: Option<Vec<usize>> = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(
                p.filter_by_scope(&pool, &items[i]["item"]),
                expected,
                "filterByScope item {i} ({})",
                items[i]["id"]
            );
        }
    }
}

pending_parity! {
    fn parity_auto_pick_score() {
        let p = port();
        let results = torznab_results();
        let cfg = scoring_config();

        let profiles: HashMap<i64, Vec<QualityCondition>> = cfg["rank_profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let conds: Vec<QualityCondition> =
                    serde_json::from_str(e["conditions"].as_str().unwrap()).unwrap_or_default();
                (e["id"].as_i64().unwrap(), conds)
            })
            .collect();
        let combos: HashMap<String, Value> = cfg["pref_combos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["id"].as_str().unwrap().to_string(), e.clone()))
            .collect();

        for c in golden("auto_pick_score").cases {
            let r = c[0].as_u64().unwrap() as usize;
            let profile_id = c[1].as_i64().unwrap();
            let combo = &combos[c[2].as_str().unwrap()];
            let expected = c[3].as_i64().unwrap();
            let media_type = match combo["mediaType"].as_str() {
                Some("movie") => Some(MediaType::Movie),
                Some("tv") => Some(MediaType::Tv),
                _ => None,
            };
            assert_eq!(
                p.auto_pick_score(
                    &results[r],
                    &profiles[&profile_id],
                    profile_id,
                    combo["language"].as_str().unwrap(),
                    combo["audioMode"].as_str().unwrap(),
                    media_type,
                ),
                expected,
                "autoPickScore(result {r}, profile {profile_id}, {})",
                c[2]
            );
        }
    }
}

/// The index slices `find_best_release` was captured over, in the same order the capture used.
fn find_best_slices(total: usize, captured_count: usize) -> HashMap<&'static str, Vec<usize>> {
    HashMap::from([
        ("captured-first-40", (0..40).collect::<Vec<_>>()),
        ("captured-40-120", (40..120).collect()),
        ("constructed", (captured_count..total).collect()),
        ("all", (0..total).collect()),
        ("empty", Vec::new()),
    ])
}

pending_parity! {
    fn parity_find_best_release() {
        let p = port();
        let results = torznab_results();
        let captured_count = read_json("inputs/torznab_results.json")["captured_count"]
            .as_u64()
            .unwrap() as usize;
        let slices = find_best_slices(results.len(), captured_count);

        let cfg = scoring_config();
        let mut profiles: HashMap<String, Value> = cfg["rank_profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["name"].as_str().unwrap().to_string(), e.clone()))
            .collect();
        let malformed = cfg["malformed_profile"].clone();
        profiles.insert(malformed["name"].as_str().unwrap().to_string(), malformed);

        let combos: HashMap<String, Value> = cfg["pref_combos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["id"].as_str().unwrap().to_string(), e.clone()))
            .collect();

        for c in golden("find_best_release").cases {
            let slice_id = c[0].as_str().unwrap();
            let profile = &profiles[c[1].as_str().unwrap()];
            let gate_type = match c[2].as_str() {
                Some("movie") => Some(MediaType::Movie),
                Some("tv") => Some(MediaType::Tv),
                _ => None,
            };
            let combo = &combos[c[3].as_str().unwrap()];
            let expected: Option<usize> = c[4].as_u64().map(|v| v as usize);

            let idx = &slices[slice_id];
            let pool: Vec<Value> = idx.iter().map(|&i| results[i].clone()).collect();
            let got = p
                .find_best_release(
                    &pool,
                    profile,
                    combo["language"].as_str().unwrap(),
                    gate_type,
                    combo["audioMode"].as_str().unwrap(),
                )
                // The fixture records the winner's index in the full result table, not in the slice.
                .map(|local| idx[local]);
            assert_eq!(
                got, expected,
                "findBestRelease({slice_id}, {}, gate {:?}, {})",
                c[1], c[2], c[3]
            );
        }
    }
}

pending_parity! {
    fn parity_split_tiers() {
        let p = port();
        let to_candidates = |v: &Value| -> Vec<TierCandidate> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|e| TierCandidate {
                    index: e["r"].as_u64().unwrap() as usize,
                    score: e["score"].as_i64().unwrap(),
                    gates: serde_json::from_value(e["gates"].clone()).unwrap_or_default(),
                })
                .collect()
        };
        // tier1/tier2 entries carry no gates in the fixture; compare on (index, score) only.
        let key = |c: &TierCandidate| (c.index, c.score);

        for c in golden("split_tiers").cases {
            let set_id = c[0].as_str().unwrap();
            let input = to_candidates(&c[1]);
            let (t1, t2) = p.split_tiers(&input);
            let want1: Vec<(usize, i64)> = c[2]["tier1"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| (e["r"].as_u64().unwrap() as usize, e["score"].as_i64().unwrap()))
                .collect();
            let want2: Vec<(usize, i64)> = c[2]["tier2"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| (e["r"].as_u64().unwrap() as usize, e["score"].as_i64().unwrap()))
                .collect();
            assert_eq!(t1.iter().map(key).collect::<Vec<_>>(), want1, "splitTiers tier1 ({set_id})");
            assert_eq!(t2.iter().map(key).collect::<Vec<_>>(), want2, "splitTiers tier2 ({set_id})");
        }
    }
}

pending_parity! {
    fn parity_select_covering_packs() {
        let p = port();
        let inputs = scope_inputs();
        let candidates: Vec<Value> =
            serde_json::from_value(inputs["pack_candidates"].clone()).unwrap();
        let request_sets: HashMap<String, Vec<i64>> = inputs["pack_request_sets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["id"].as_str().unwrap().to_string(),
                    serde_json::from_value(e["nums"].clone()).unwrap(),
                )
            })
            .collect();

        for c in golden("select_covering_packs").cases {
            let set_id = c[0].as_str().unwrap();
            let (chosen, covered) = p.select_covering_packs(&request_sets[set_id], &candidates);
            let want_chosen: Vec<ChosenPack> = c[1]["chosen"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| ChosenPack {
                    release_title: e["release_title"].as_str().unwrap().to_string(),
                    covers: serde_json::from_value(e["covers"].clone()).unwrap(),
                })
                .collect();
            let want_covered: Vec<i64> = serde_json::from_value(c[1]["covered"].clone()).unwrap();
            assert_eq!(chosen, want_chosen, "selectCoveringPacks chosen ({set_id})");
            assert_eq!(covered, want_covered, "selectCoveringPacks covered ({set_id})");
        }
    }
}

pending_parity! {
    /// Phase 2.2 rather than 1.3, but it rides the same switch so the whole corpus turns on at once.
    fn parity_tmdb_get_arcs() {
        let p = port();
        let scenarios: Vec<Value> =
            serde_json::from_value(read_json("inputs/tmdb_episode_groups.json")).unwrap();
        let by_id: HashMap<&str, &Value> =
            scenarios.iter().map(|s| (s["id"].as_str().unwrap(), s)).collect();

        for c in golden("tmdb_get_arcs").cases {
            let id = c[0].as_str().unwrap();
            let expected: Vec<SeriesArc> = serde_json::from_value(c[1].clone()).unwrap();
            let s = by_id[id];
            assert_eq!(
                p.resolve_arcs(&s["episode_groups"], &s["group_detail"]),
                expected,
                "getArcs scenario {id:?}"
            );
        }
    }
}
