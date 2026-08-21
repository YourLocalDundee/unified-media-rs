//! The pure core of the grabber, ported from `app/src/lib/automation/grabber.ts`.
//!
//! Search-parameter building, scope filtering, auto-pick ranking, the two-tier candidate split and
//! pack coverage. The I/O around them — indexer fan-out, the download client, `grab_history` — is
//! the automation service's job and is deliberately not here.
//!
//! # Ranking weights
//!
//! A dead release is ungrabbable, so it has to sink below every live release whatever its quality.
//! Live releases rank by [`score_release_soft`] (profile conditions, resolution and source
//! bonuses, with [`crate::parser::REQUIRED_MISS_PENALTY`] for a missed requirement) plus custom formats, a
//! language and audio-mode preference penalty, and a seed bonus capped so seeds never out-weigh
//! quality among live releases.
//!
//! Worked ordering for a 1080p-required profile:
//!
//! ```text
//! A healthy in-range 1080p WEB-DL, 7 seeds = +10 +30 +8 +7    =  +55
//! B healthy in-range  480p WEBRip, 7 seeds = -100 +10 +6 +7   =  -77
//! C dead    in-range 1080p WEB-DL, 0 seeds = +10 +30 +8 -1000 = -952
//! ```
//!
//! so healthy-correct beats healthy-wrong beats dead-correct, and among live releases a 720p miss
//! (-73) still ranks above a 480p miss (-77) — higher quality wins when it is alive.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::fake_upscale::detect_suspicious_upscale;
use crate::gates::{evaluate_gates, GateConfig, GateReason};
use crate::js::{captures_asserted, char_at, char_before, is_match_asserted, re};
use crate::parser::{
    parse_audio_mode, parse_language, parse_release_name, score_release_soft, AudioMode,
    QualityCondition,
};
use crate::quality::{score_with_profile, ProfileFormat, TierTable};
use crate::{Candidate, MediaType};

/// 0-seed sink: dominates the entire quality range.
pub const SEED_DEAD_PENALTY: i64 = -1000;
/// Cap on the seed contribution, so seeds never out-weigh quality among live releases.
pub const SEED_CAP: i64 = 100;
/// Language mismatch when a preference is set. A soft de-prioritisation, not the hard skip this
/// once was.
pub const LANG_MISS_PENALTY: i64 = -100;
/// Audio-mode (dub/sub) mismatch when a preference is set.
pub const AUDIO_MISS_PENALTY: i64 = -100;
/// A suspicious 2160p claim. Stronger than a single language or audio miss, because it is a
/// quality-integrity concern, but well below [`SEED_DEAD_PENALTY`] so a suspicious live release
/// still beats a dead legitimate one when nothing better exists. De-prioritise, never exclude.
pub const SUSPICIOUS_UPSCALE_PENALTY: i64 = -150;

/// A `monitored_items` row, as far as search and scope filtering are concerned. The scope columns
/// are the raw JSON text the database holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeItem<'a> {
    /// `movie` or `tv`.
    pub media_type: &'a str,
    pub title: &'a str,
    pub year: Option<i32>,
    pub scope_type: Option<&'a str>,
    pub scope_seasons: Option<&'a str>,
    pub scope_episodes: Option<&'a str>,
}

impl<'a> ScopeItem<'a> {
    fn scope_type_or(&self, default: &'a str) -> &'a str {
        self.scope_type.unwrap_or(default)
    }
}

/// A column is only used when it is present and non-empty — the TS truthiness check on a nullable
/// TEXT column.
fn non_empty(column: Option<&str>) -> Option<&str> {
    column.filter(|raw| !raw.is_empty())
}

/// One `{ s, e }` entry of a `scope_episodes` column.
#[derive(Debug, Clone, Copy)]
struct EpisodeRef {
    season: i64,
    episode: i64,
}

/// Parse a scope column into episode references. `None` means the column did not parse at all,
/// which the scope filter treats differently from an empty list.
fn parse_episodes(raw: &str) -> Option<Vec<EpisodeRef>> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let Value::Array(items) = parsed else {
        // Valid JSON that is not an array leaves the list empty rather than failing.
        return Some(Vec::new());
    };
    Some(
        items
            .iter()
            .map(|item| EpisodeRef {
                season: item.get("s").and_then(Value::as_i64).unwrap_or_default(),
                episode: item.get("e").and_then(Value::as_i64).unwrap_or_default(),
            })
            .collect(),
    )
}

/// Parse a `scope_seasons` column. `None` means it did not parse.
fn parse_seasons(raw: &str) -> Option<Vec<i64>> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let Value::Array(items) = parsed else {
        return Some(Vec::new());
    };
    Some(
        items
            .iter()
            .map(|item| item.as_i64().unwrap_or_default())
            .collect(),
    )
}

/// A profile's conditions column, with a malformed value treated as "no conditions" — the TS
/// swallows the parse error rather than failing the grab.
pub fn parse_conditions(raw: &str) -> Vec<QualityCondition> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn pad2(n: i64) -> String {
    let text = n.to_string();
    if text.len() >= 2 {
        text
    } else {
        format!("0{text}")
    }
}

// ---------------------------------------------------------------------------
// buildSearchParams
// ---------------------------------------------------------------------------

/// Build Torznab search parameters for one monitored item, as `(q, cats)`.
///
/// Category 2000 is Movies and 5000 is TV — the standard Newznab/Torznab top-level IDs. Staying
/// top-level lets each indexer decide which sub-categories to include.
///
/// For TV the query is refined by scope so the indexer returns something relevant: a specific
/// episode (`Title S01E05`), a single season (`Title S01`), or, for multiple seasons and full
/// series, the title alone.
pub fn build_search_params(item: &ScopeItem<'_>) -> (String, String) {
    let cats = if item.media_type == "movie" {
        "2000"
    } else {
        "5000"
    };

    if item.media_type == "tv" {
        let scope_type = item.scope_type_or("full");

        if scope_type == "episodes" {
            if let Some(raw) = non_empty(item.scope_episodes) {
                let episodes = parse_episodes(raw).unwrap_or_default();
                if let Some(first) = episodes.first() {
                    // An episode number above 99 means TMDB is using absolute numbering (One Piece
                    // episode 422 is stored as S13E422 but released as "One Piece - 422"), so the
                    // query has to be the bare number for anime indexers to find it.
                    if first.episode > 99 {
                        return (
                            format!("{} {}", item.title, first.episode),
                            cats.to_string(),
                        );
                    }
                    return (
                        format!(
                            "{} S{}E{}",
                            item.title,
                            pad2(first.season),
                            pad2(first.episode)
                        ),
                        cats.to_string(),
                    );
                }
            }
        }

        if scope_type == "seasons" {
            if let Some(raw) = non_empty(item.scope_seasons) {
                let seasons = parse_seasons(raw).unwrap_or_default();
                if seasons.len() == 1 {
                    // "Title S01" finds both individual episodes and packs; the scope filter below
                    // prefers packs and rejects stray episodes from other seasons.
                    return (
                        format!("{} S{}", item.title, pad2(seasons[0])),
                        cats.to_string(),
                    );
                }
            }
        }
    }

    // Full series, multiple seasons, and movies: search by title alone.
    (item.title.to_string(), cats.to_string())
}

// ---------------------------------------------------------------------------
// filterByScope
// ---------------------------------------------------------------------------

static YEAR_PIN_RE: LazyLock<Regex> = LazyLock::new(|| re("(?-u:\\b(?:19|20)[0-9]{2}\\b)"));
static EPISODE_RE: LazyLock<Regex> = LazyLock::new(|| re("(?i-u:S[0-9]{2}E[0-9]{2})"));
// The three range shapes and the batch markers that mean "this is a pack, not one episode".
static RANGE_NUMERIC_RE: LazyLock<Regex> =
    LazyLock::new(|| re("[0-9]{1,4}\\s*[-–~]\\s*[0-9]{1,4}"));
static RANGE_SEASON_RE: LazyLock<Regex> =
    LazyLock::new(|| re("(?i)(?-u:\\b)S[0-9]{1,2}\\s*[-–]\\s*S?[0-9]{1,2}(?-u:\\b)"));
static RANGE_EPISODE_RE: LazyLock<Regex> =
    LazyLock::new(|| re("(?i)(?-u:\\b)E[0-9]{1,3}\\s*[-–]\\s*E?[0-9]{1,3}(?-u:\\b)"));
static BATCH_RE: LazyLock<Regex> =
    LazyLock::new(|| re("(?i-u:\\b(?:batch|complete|season\\s*pack)\\b)"));

/// Whether a title looks like a multi-episode range or batch pack.
///
/// Regression 1(b): a single-episode item must never match a range pack — the "422 matching
/// 422-458" substring bug. Pack-shaped titles are excluded outright before the exact episode is
/// matched in what remains. Covering packs are grabbed up front by the prefer-pack fan-out, so
/// per-episode items only fill the true gaps.
fn looks_like_pack(title: &str) -> bool {
    let numeric_range = is_match_asserted(&RANGE_NUMERIC_RE, title, |caps| {
        let m = caps.get(0).expect("group 0");
        !char_before(title, m.start()).is_some_and(|c| c.is_ascii_digit())
            && !char_at(title, m.end()).is_some_and(|c| c.is_ascii_digit())
    });
    numeric_range
        || RANGE_SEASON_RE.is_match(title)
        || RANGE_EPISODE_RE.is_match(title)
        || BATCH_RE.is_match(title)
}

/// Whether a title names this exact episode.
///
/// Both the `S##E##` and `NxNN` forms are accepted. When the episode number is above 99 it is a
/// TMDB absolute number, and releases use it bare — `[Group] One Piece - 422 [1080p]` — so a
/// delimited bare number counts too. The delimiters are tight on purpose: not preceded by a digit,
/// so `1422` does not match 422 while `E422` still does, and not followed by a digit, a hex
/// character or a hyphen, so a CRC tag `[422CDD99]` and a range endpoint `422-458` cannot
/// false-match a single episode.
fn matches_episode(title: &str, ep: &EpisodeRef) -> bool {
    let standard = re(&format!(
        "(?i-u:S{}E{}|{}x{})",
        pad2(ep.season),
        pad2(ep.episode),
        ep.season,
        pad2(ep.episode)
    ));
    if standard.is_match(title) {
        return true;
    }
    if ep.episode <= 99 {
        return false;
    }
    let bare = re(&ep.episode.to_string());
    is_match_asserted(&bare, title, |caps| {
        let m = caps.get(0).expect("group 0");
        !char_before(title, m.start()).is_some_and(|c| c.is_ascii_digit())
            && !char_at(title, m.end())
                .is_some_and(|c| c.is_ascii_hexdigit() || c.is_ascii_digit() || c == '-')
    })
}

/// Whether a title names one of the requested seasons, as `S##` or `Season N`.
fn matches_season(title: &str, season: i64) -> bool {
    if re(&format!("(?i-u:S{})", pad2(season))).is_match(title) {
        return true;
    }
    // `Season.?N` with any single separator, and not part of a longer number.
    let spelled = re(&format!("(?i)Season.?{season}"));
    is_match_asserted(&spelled, title, |caps| {
        let end = caps.get(0).expect("group 0").end();
        !char_at(title, end).is_some_and(|c| c.is_ascii_digit())
    })
}

/// Filter a result pool to the releases that plausibly match the requested scope, returning their
/// indices in `pool`.
///
/// `None` is the not-found sentinel and is distinct from an empty list: it means the caller must
/// not fall back to random content.
///
/// A title/year pin applies to every scope — a release whose embedded year contradicts the item's
/// known year is a different production (the 2023 live-action One Piece against the 1999 anime).
/// It runs before the scope branches because full and seasons searches are title-only, and without
/// it the live-action releases sail through and tie on score with the real thing.
pub fn filter_by_scope(pool: &[Candidate<'_>], item: &ScopeItem<'_>) -> Option<Vec<usize>> {
    let default_scope = if item.media_type == "movie" {
        "movie"
    } else {
        "full"
    };
    let scope_type = item.scope_type_or(default_scope);

    let pinned: Vec<usize> = match item.year {
        Some(year) => pool
            .iter()
            .enumerate()
            .filter(|(_, candidate)| match YEAR_PIN_RE.find(candidate.title) {
                Some(m) => m.as_str().parse::<i32>().is_ok_and(|found| found == year),
                None => true,
            })
            .map(|(index, _)| index)
            .collect(),
        None => (0..pool.len()).collect(),
    };

    if scope_type == "full" || scope_type == "movie" {
        return Some(pinned);
    }

    if scope_type == "episodes" {
        if let Some(raw) = non_empty(item.scope_episodes) {
            let episodes = parse_episodes(raw)?;
            if episodes.is_empty() {
                return None;
            }
            let filtered: Vec<usize> = pinned
                .into_iter()
                .filter(|&index| {
                    let title = pool[index].title;
                    !looks_like_pack(title) && episodes.iter().any(|ep| matches_episode(title, ep))
                })
                .collect();
            return (!filtered.is_empty()).then_some(filtered);
        }
        return Some(pinned);
    }

    if scope_type == "seasons" {
        if let Some(raw) = non_empty(item.scope_seasons) {
            let seasons = parse_seasons(raw)?;
            if seasons.is_empty() {
                return None;
            }
            let matching: Vec<usize> = pinned
                .into_iter()
                .filter(|&index| {
                    seasons
                        .iter()
                        .any(|&season| matches_season(pool[index].title, season))
                })
                .collect();
            if matching.is_empty() {
                return None;
            }
            // Prefer season packs — no S##E## in the title — and fall back to individual episodes
            // only when there are none.
            let packs: Vec<usize> = matching
                .iter()
                .copied()
                .filter(|&index| !EPISODE_RE.is_match(pool[index].title))
                .collect();
            return Some(if packs.is_empty() { matching } else { packs });
        }
        return Some(pinned);
    }

    Some(pinned)
}

// ---------------------------------------------------------------------------
// Auto-pick scoring
// ---------------------------------------------------------------------------

fn seed_score(seeders: u32) -> i64 {
    if seeders > 0 {
        i64::from(seeders).min(SEED_CAP)
    } else {
        SEED_DEAD_PENALTY
    }
}

fn language_penalty(title: &str, language: &str) -> i64 {
    if language == "any" {
        return 0;
    }
    if parse_language(title) == Some(language) {
        0
    } else {
        LANG_MISS_PENALTY
    }
}

/// A soft preference, not a hard gate: an untagged release is never penalised, since many
/// legitimate dubs ship with no tag. Only an explicit mismatch — a release tagged "Subbed" when a
/// dub was asked for — costs anything.
fn audio_mode_penalty(title: &str, audio_mode: &str) -> i64 {
    if audio_mode == "any" {
        return 0;
    }
    let Some(detected) = parse_audio_mode(title) else {
        return 0;
    };
    let detected = match detected {
        AudioMode::Dub => "dub",
        AudioMode::Sub => "sub",
    };
    if detected == audio_mode {
        0
    } else {
        AUDIO_MISS_PENALTY
    }
}

/// The custom formats and quality tiers one profile scores against — what the TS reads from the
/// database inside `scoreWithProfile`, loaded once by the caller instead.
#[derive(Debug, Clone, Copy)]
pub struct ProfileScoring<'a> {
    pub formats: &'a [ProfileFormat],
    pub tiers: &'a TierTable,
}

/// The full auto-pick rank for one release: soft quality, custom formats, seeds, and the language
/// and audio preferences. Never hard-rejects — a release that fails a required condition or a
/// preference is de-prioritised, not removed.
///
/// `media_type` only enables the fake-upscale penalty; pass `None` to leave it off rather than
/// guess at the media type.
pub fn auto_pick_score(
    result: &Candidate<'_>,
    conditions: &[QualityCondition],
    profile: ProfileScoring<'_>,
    language: &str,
    audio_mode: &str,
    media_type: Option<MediaType>,
) -> i64 {
    let meta = parse_release_name(result.title);
    let quality = score_release_soft(&meta, conditions);
    // The release size goes in so `size` custom formats can match; the other spec types ignore it.
    let format_score = score_with_profile(
        result.title,
        profile.formats,
        profile.tiers,
        Some(result.size),
    )
    .total_score;
    let upscale_penalty = match media_type {
        Some(media_type)
            if detect_suspicious_upscale(
                meta.resolution.as_deref(),
                media_type,
                result.size as f64,
                result.title,
            )
            .suspicious =>
        {
            SUSPICIOUS_UPSCALE_PENALTY
        }
        _ => 0,
    };

    quality
        + format_score
        + seed_score(result.seeders)
        + language_penalty(result.title, language)
        + audio_mode_penalty(result.title, audio_mode)
        + upscale_penalty
}

/// Hard gates to apply during auto-pick. Callers that already gate-filtered their pool omit this
/// rather than reloading the blocklist for a second pass.
#[derive(Debug, Clone, Copy)]
pub struct GateOpts<'a> {
    pub media_type: MediaType,
    pub config: GateConfig,
    pub blocked: &'a HashSet<String>,
}

/// Index of the highest-ranked release for an automatic grab, or `None` when nothing is grabbable.
///
/// Because [`SEED_DEAD_PENALTY`] dominates the quality range, every live release out-ranks every
/// dead one — so if the winner is still dead, every candidate is dead, and automation must not
/// enqueue an undownloadable torrent. Those releases stay in the interactive list and remain
/// grabbable by manual override.
///
/// Ties keep the first candidate, because the comparison is strict: iteration order is part of the
/// contract.
///
/// `media_type` is decoupled from the gates so a caller that gate-filtered upstream can still
/// enable the fake-upscale penalty; it falls back to the gates' media type.
pub fn find_best_release(
    results: &[Candidate<'_>],
    conditions: &[QualityCondition],
    profile: ProfileScoring<'_>,
    language: &str,
    gate: Option<GateOpts<'_>>,
    audio_mode: &str,
    media_type: Option<MediaType>,
) -> Option<usize> {
    let media_type = media_type.or(gate.map(|g| g.media_type));

    let mut best: Option<(usize, i64)> = None;
    for (index, result) in results.iter().enumerate() {
        // A hard-gated release is excluded from auto-pick entirely; it stays in the interactive
        // list.
        if let Some(gate) = gate {
            if !evaluate_gates(result, gate.config, gate.blocked).is_empty() {
                continue;
            }
        }
        let score = auto_pick_score(
            result, conditions, profile, language, audio_mode, media_type,
        );
        if best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((index, score));
        }
    }

    let (index, _) = best?;
    if results[index].seeders == 0 {
        return None; // the best is dead, so nothing is grabbable automatically
    }
    Some(index)
}

// ---------------------------------------------------------------------------
// splitTiers
// ---------------------------------------------------------------------------

/// A candidate that has already been scored and gated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoredCandidate<T> {
    pub item: T,
    pub score: i64,
    pub gates: Vec<GateReason>,
    pub seeders: u32,
}

/// The grab-confirmation UI's two-tier walk: tier 1 is gate-passing and live, the same pool
/// [`find_best_release`] draws from; tier 2 is everything gated or dead, revealed only after an
/// explicit opt-in. Both come back sorted by score, highest first.
///
/// Pure over an already-scored list — no search, no database — so it behaves identically whether
/// the candidates came from a cached `grab_results` row or a fresh preview search.
pub fn split_tiers<T>(
    scored: Vec<ScoredCandidate<T>>,
) -> (Vec<ScoredCandidate<T>>, Vec<ScoredCandidate<T>>) {
    let (mut tier1, mut tier2): (Vec<_>, Vec<_>) = scored
        .into_iter()
        .partition(|c| c.gates.is_empty() && c.seeders > 0);
    // A stable sort, so candidates on equal scores keep their incoming order.
    tier1.sort_by_key(|c| Reverse(c.score));
    tier2.sort_by_key(|c| Reverse(c.score));
    (tier1, tier2)
}

// ---------------------------------------------------------------------------
// selectCoveringPacks
// ---------------------------------------------------------------------------

static PACK_RANGE_RE: LazyLock<Regex> =
    LazyLock::new(|| re("([0-9]{2,4})\\s*[-–~]\\s*([0-9]{2,4})"));

/// A candidate pack: its title, health, auto-pick score, and whatever the caller wants back out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackCandidate<'a, T> {
    pub title: &'a str,
    pub seeders: u32,
    pub score: i64,
    pub release: T,
}

/// A pack that was chosen, and the requested episode numbers it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenPack<T> {
    pub release: T,
    pub covers: Vec<i64>,
}

/// Pick a minimal set of healthy packs covering as many requested episodes as possible — widest
/// coverage first, ties broken by quality score. Dead packs and non-range singles are ignored.
///
/// Returns the chosen packs and the union of the numbers they cover, sorted ascending; the caller
/// fans out per-episode singles only for the rest.
pub fn select_covering_packs<T>(
    requested_nums: &[i64],
    candidates: Vec<PackCandidate<'_, T>>,
) -> (Vec<ChosenPack<T>>, Vec<i64>) {
    let mut requested: Vec<i64> = requested_nums.iter().copied().filter(|n| *n > 0).collect();
    requested.sort_unstable();
    requested.dedup();
    if requested.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut packs: Vec<(T, Vec<i64>, i64)> = Vec::new();
    for candidate in candidates {
        if candidate.seeders == 0 {
            continue; // never auto-grab a dead pack
        }
        // Bracketed by `(?<![0-9])` / `(?![0-9])` in the TS, so a longer digit run is not read
        // as a range.
        let title = candidate.title;
        let Some(caps) = captures_asserted(&PACK_RANGE_RE, title, |caps| {
            let m = caps.get(0).expect("group 0");
            !char_before(title, m.start()).is_some_and(|c| c.is_ascii_digit())
                && !char_at(title, m.end()).is_some_and(|c| c.is_ascii_digit())
        }) else {
            continue;
        };
        let (Ok(first), Ok(second)) = (caps[1].parse::<i64>(), caps[2].parse::<i64>()) else {
            continue;
        };
        let (lo, hi) = (first.min(second), first.max(second));
        let covers: Vec<i64> = requested
            .iter()
            .copied()
            .filter(|n| *n >= lo && *n <= hi)
            .collect();
        if covers.len() >= 2 {
            // Two or more requested episodes makes it a real multi-episode pack.
            packs.push((candidate.release, covers, candidate.score));
        }
    }
    // Widest coverage first, so a pack or two is enough, then highest quality on ties. A stable
    // sort, matching the TS.
    packs.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(b.2.cmp(&a.2)));

    let mut covered: Vec<i64> = Vec::new();
    let mut chosen: Vec<ChosenPack<T>> = Vec::new();
    for (release, covers, _) in packs {
        if covers.iter().all(|n| covered.contains(n)) {
            continue; // adds no new coverage
        }
        for n in &covers {
            if !covered.contains(n) {
                covered.push(*n);
            }
        }
        chosen.push(ChosenPack { release, covers });
        if covered.len() >= requested.len() {
            break;
        }
    }
    covered.sort_unstable();
    (chosen, covered)
}
