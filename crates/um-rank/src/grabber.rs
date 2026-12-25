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

/// A column is only used when it is present and non-empty — the old app's truthiness check on a nullable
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

/// Whether an episode is part of what an item or a request asked for. Columns that name nothing
/// ask for the whole show; one that cannot be read covers nothing.
pub fn scope_covers(
    scope_seasons: Option<&str>,
    scope_episodes: Option<&str>,
    season: Option<i64>,
    episode: Option<i64>,
) -> bool {
    if let Some(raw) = non_empty(scope_episodes) {
        match parse_episodes(raw) {
            Some(wanted) if wanted.is_empty() => {}
            wanted => {
                return wanted.is_some_and(|wanted| {
                    wanted
                        .iter()
                        .any(|e| Some(e.season) == season && Some(e.episode) == episode)
                })
            }
        }
    }
    if let Some(raw) = non_empty(scope_seasons) {
        match parse_seasons(raw) {
            Some(wanted) if wanted.is_empty() => {}
            wanted => return wanted.is_some_and(|w| season.is_some_and(|s| w.contains(&s))),
        }
    }
    true
}

/// The `(season, episode)` pairs a `scope_episodes` column names, none when it names nothing.
pub fn named_episodes(scope_episodes: Option<&str>) -> Vec<EpisodeNumber> {
    non_empty(scope_episodes)
        .and_then(parse_episodes)
        .unwrap_or_default()
        .iter()
        .map(|e| (e.season, e.episode))
        .collect()
}

/// A profile's conditions column. One malformed condition is dropped and the rest still apply; a
/// column that is not a JSON array at all means "no conditions" rather than failing the grab.
pub fn parse_conditions(raw: &str) -> Vec<QualityCondition> {
    let items: Vec<Value> = serde_json::from_str(raw).unwrap_or_default();
    items
        .into_iter()
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect()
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
    // S01E10 is not S01E100, and 1x01 is not 11x01.
    let named = is_match_asserted(&standard, title, |caps| {
        let m = caps.get(0).expect("group 0");
        !char_before(title, m.start()).is_some_and(|c| c.is_ascii_digit())
            && !char_at(title, m.end()).is_some_and(|c| c.is_ascii_digit())
    });
    if named {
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

/// The custom formats and quality tiers one profile scores against — what the old app reads from the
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
/// `S02`, `S01-S03`, `S01-03`, `Season 2`, `Seasons 1-3`, `2nd Season`.
static SEASON_RE: LazyLock<Regex> = LazyLock::new(|| {
    re("(?i)(?-u:\\b)(?:S|Seasons?[ ._]?)([0-9]{1,2})(?:[-–](?:S|Season[ ._]?)?([0-9]{1,2}))?|(?-u:\\b)([0-9]{1,2})(?:st|nd|rd|th)[ ._]Season(?-u:\\b)")
});

/// The season names in a title, as `(start, end, first season, last season)`.
fn season_names(title: &str) -> Vec<(usize, usize, i64, i64)> {
    SEASON_RE
        .captures_iter(title)
        .filter_map(|caps| {
            let whole = caps.get(0)?;
            // A longer number is not a season ("S1080").
            if char_at(title, whole.end()).is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            let number = |group: usize| caps.get(group).and_then(|m| m.as_str().parse().ok());
            let first: i64 = number(1).or(number(3))?;
            let last = number(2).unwrap_or(first);
            Some((whole.start(), whole.end(), first.min(last), first.max(last)))
        })
        .collect()
}

/// Whether a release names seasons and none of them is one of these episodes'. Numbers above 99
/// run through the whole show, so what season a release puts them in says nothing.
fn is_another_season(title: &str, episodes: &[EpisodeNumber]) -> bool {
    let named = season_names(title);
    !named.is_empty()
        && !episodes.iter().any(|&(season, episode)| {
            episode > 99
                || named
                    .iter()
                    .any(|&(_, _, first, last)| (first..=last).contains(&season))
        })
}

/// The episode numbers a pack's name says it runs from and to.
fn numeric_range(title: &str) -> Option<(i64, i64)> {
    // Bracketed by `(?<![0-9])` / `(?![0-9])` in the old app, so a longer digit run is not read
    // as a range.
    let caps = captures_asserted(&PACK_RANGE_RE, title, |caps| {
        let m = caps.get(0).expect("group 0");
        !char_before(title, m.start()).is_some_and(|c| c.is_ascii_digit())
            && !char_at(title, m.end()).is_some_and(|c| c.is_ascii_digit())
    })?;
    let (first, second) = (caps[1].parse::<i64>().ok()?, caps[2].parse::<i64>().ok()?);
    Some((first.min(second), first.max(second)))
}

/// A candidate pack: its title, health, auto-pick score, and whatever the caller wants back out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackCandidate<'a, T> {
    pub title: &'a str,
    pub seeders: u32,
    pub score: i64,
    pub release: T,
}

/// An episode as `(season, episode)`.
pub type EpisodeNumber = (i64, i64);

/// A pack that was chosen, and the requested `(season, episode)` pairs it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenPack<T> {
    pub release: T,
    pub covers: Vec<EpisodeNumber>,
}

/// Pick a minimal set of healthy packs covering as many requested episodes as possible — widest
/// coverage first, ties broken by quality score. Dead packs and non-range singles are ignored.
///
/// An episode is a `(season, episode)` pair. A range such as `01-10` says nothing about the season,
/// so it covers an episode only when the title names that season, or names none and the episode is
/// in season one. `absolute` lists the seasons whose numbers run on from the season before; for
/// those, and for any number above 99, the number alone tells the episode.
///
/// Returns the chosen packs and the union of the episodes they cover, sorted ascending; the caller
/// fans out per-episode singles only for the rest.
pub fn select_covering_packs<T>(
    requested: &[EpisodeNumber],
    absolute: &[i64],
    candidates: Vec<PackCandidate<'_, T>>,
) -> (Vec<ChosenPack<T>>, Vec<EpisodeNumber>) {
    let mut requested: Vec<EpisodeNumber> = requested
        .iter()
        .copied()
        .filter(|(_, episode)| *episode > 0)
        .collect();
    requested.sort_unstable();
    requested.dedup();
    if requested.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut packs: Vec<(T, Vec<EpisodeNumber>, i64)> = Vec::new();
    for candidate in candidates {
        if candidate.seeders == 0 {
            continue; // never auto-grab a dead pack
        }
        let title = candidate.title;
        let by_number = numeric_range(title);
        // Without the season names, so "S01-03" is not read as episodes one to three.
        let seasons = season_names(title);
        let mut rest = title.to_owned();
        for &(start, end, ..) in seasons.iter().rev() {
            rest.replace_range(start..end, " ");
        }
        let in_season = numeric_range(&rest);
        let covers: Vec<EpisodeNumber> = requested
            .iter()
            .copied()
            .filter(|&(season, episode)| {
                let range = if episode > 99 || absolute.contains(&season) {
                    by_number
                } else if seasons.is_empty() && season == 1
                    || seasons
                        .iter()
                        .any(|&(_, _, first, last)| first == season && last == season)
                {
                    in_season
                } else {
                    None
                };
                range.is_some_and(|(low, high)| (low..=high).contains(&episode))
            })
            .collect();
        if covers.len() >= 2 {
            // Two or more requested episodes makes it a real multi-episode pack.
            packs.push((candidate.release, covers, candidate.score));
        }
    }
    // Widest coverage first, so a pack or two is enough, then highest quality on ties. A stable
    // sort, matching the old app.
    packs.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(b.2.cmp(&a.2)));

    let mut covered: Vec<EpisodeNumber> = Vec::new();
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

// ---------------------------------------------------------------------------
// Pack searches: findSeasonPackCandidates / findArcPackCandidates
// ---------------------------------------------------------------------------

/// The query a season-pack search sends: the title and the zero-padded season.
///
/// One query, not a fan-out. The narrowing happens afterwards in
/// [`filter_season_packs`], because the indexers answer a season query with
/// individual episodes as well as packs.
pub fn season_pack_query(title: &str, season: i64) -> String {
    format!("{title} S{season:02}")
}

/// Keep the releases that name this season and are **not** a single episode.
///
/// Two patterns, and the asymmetry between them is the old app's:
///
/// * `S{nn}` has no boundary assertion at all, so `S01` matches inside `S010`. Faithful, and it
///   matters — a looser or tighter boundary here changes which releases a season request sees.
/// * `Season.?{n}` is followed by `(?!\d)`, which is what stops season 1 matching `Season 10`.
///   The assertion binds to that alternative only, not to the `S{nn}` branch.
///
/// The episode exclusion is the pack preference: a release naming `S01E04` is one episode, and a
/// season request wants the pack. Mirrors the same preference inside [`filter_by_scope`].
pub fn filter_season_packs(titles: &[&str], season: i64) -> Vec<usize> {
    // Built per call: the season number is part of the pattern, so there is nothing to cache
    // across calls with different seasons.
    // `(?i:)` rather than `(?i-u:)`, which every other pattern in this file uses: the `.` in
    // `Season.?N` can match invalid UTF-8 with Unicode mode off, and the `regex` crate rejects
    // such a pattern outright rather than compiling it. Safe here because the pattern is ASCII
    // literals throughout, so Unicode and ASCII case folding agree on all of it — the
    // divergence `js.rs` warns about needs a non-ASCII literal or an ASCII-class escape, and
    // this pattern has neither.
    let season_re = re(&format!("(?i:(S{season:02})|(Season.?{season}))"));
    let episode_re = episode_marker();

    titles
        .iter()
        .enumerate()
        .filter(|(_, title)| {
            let names_season = captures_asserted(&season_re, title, |caps| {
                // Only the `Season.?N` branch carries the "not followed by a digit" assertion.
                match caps.get(2) {
                    Some(found) => !char_at(title, found.end()).is_some_and(|c| c.is_ascii_digit()),
                    None => true,
                }
            })
            .is_some();
            names_season && !episode_re.is_match(title)
        })
        .map(|(index, _)| index)
        .collect()
}

/// `/S\d{2}E\d{2}/i` — a release naming one episode rather than a pack.
fn episode_marker() -> Regex {
    re("(?i-u:S[0-9]{2}E[0-9]{2})")
}

/// The two queries an arc-pack search sends, in order: the episode range, then the start episode.
///
/// Anime arcs are released as absolute-numbered range packs (`One Piece 422-456`), so the range is
/// asked for first; the start-episode query is what finds a pack whose title names the arc
/// differently. The caller unions the results and de-duplicates — see
/// [`arc_pack_dedupe_key`].
///
/// Empty when no positive episode number was requested, which is the old app's early return.
pub fn arc_pack_queries(title: &str, episodes: &[i64]) -> Vec<String> {
    let mut nums: Vec<i64> = episodes.iter().copied().filter(|n| *n > 0).collect();
    nums.sort_unstable();
    let (Some(&start), Some(&end)) = (nums.first(), nums.last()) else {
        return Vec::new();
    };
    vec![format!("{title} {start}-{end}"), format!("{title} {start}")]
}

/// How two indexer results are told apart when the arc's two queries are unioned.
///
/// The info hash when there is one, the title otherwise — the same identity `gate_key` uses, and
/// the same fallback, because a magnet-less indexer result has no hash to key on.
pub fn arc_pack_dedupe_key<'a>(info_hash: &'a str, title: &'a str) -> &'a str {
    if info_hash.is_empty() {
        title
    } else {
        info_hash
    }
}

/// Narrow an arc search to the releases worth scoring.
///
/// **Preferred:** a release whose title names a numeric range overlapping the arc — a real pack.
/// **Fallback, only when nothing does:** any release whose title contains one of the arc's episode
/// numbers as a bare number.
///
/// The fallback's `(?![0-9a-fA-F])` is doing real work: release names carry a CRC32 tail in
/// brackets (`[A1B2C3D4]`), and without it episode 422 would match the `422` inside a hex hash and
/// pull in an unrelated release.
///
/// The range pattern here is `[-–]`, **not** `PACK_RANGE_RE`'s `[-–~]`. The two are different
/// patterns in the old app and are kept different: this one decides what an arc search looked at, and
/// that one decides which packs cover which episodes.
///
/// Either way, a release that names only other seasons is not the arc's.
pub fn filter_arc_packs(titles: &[&str], episodes: &[EpisodeNumber]) -> Vec<usize> {
    let mut nums: Vec<i64> = episodes.iter().map(|e| e.1).filter(|n| *n > 0).collect();
    nums.sort_unstable();
    nums.dedup();
    let (Some(&start), Some(&end)) = (nums.first(), nums.last()) else {
        return Vec::new();
    };

    let overlapping: Vec<usize> = titles
        .iter()
        .enumerate()
        .filter(|(_, title)| !is_another_season(title, episodes))
        .filter(|(_, title)| names_overlapping_range(title, start, end))
        .map(|(index, _)| index)
        .collect();
    if !overlapping.is_empty() {
        return overlapping;
    }

    titles
        .iter()
        .enumerate()
        .filter(|(_, title)| !is_another_season(title, episodes))
        .filter(|(_, title)| nums.iter().any(|&n| names_bare_number(title, n)))
        .map(|(index, _)| index)
        .collect()
}

/// Does this title name a numeric range that overlaps `start..=end`?
fn names_overlapping_range(title: &str, start: i64, end: i64) -> bool {
    static ARC_RANGE_RE: LazyLock<Regex> =
        LazyLock::new(|| re("([0-9]{2,4})\\s*[-–]\\s*([0-9]{2,4})"));

    captures_asserted(&ARC_RANGE_RE, title, |caps| {
        // `(?<![0-9])` … `(?![0-9])`: a longer digit run is not a range.
        let whole = caps.get(0).expect("group 0");
        if char_before(title, whole.start()).is_some_and(|c| c.is_ascii_digit())
            || char_at(title, whole.end()).is_some_and(|c| c.is_ascii_digit())
        {
            return false;
        }
        let (Ok(low), Ok(high)) = (caps[1].parse::<i64>(), caps[2].parse::<i64>()) else {
            return false;
        };
        low <= end && high >= start
    })
    .is_some()
}

/// Does this title contain `number` as a bare number, not part of a longer run or a hex tail?
fn names_bare_number(title: &str, number: i64) -> bool {
    let pattern = re(&format!("{number}"));
    captures_asserted(&pattern, title, |caps| {
        let whole = caps.get(0).expect("group 0");
        !char_before(title, whole.start()).is_some_and(|c| c.is_ascii_digit())
            // `(?![0-9a-fA-F])`: wider than the leading assertion on purpose, so a CRC32 tail
            // cannot be read as an episode number.
            && !char_at(title, whole.end()).is_some_and(|c| c.is_ascii_hexdigit())
    })
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Pack searches ──────────────────────────────────────────────────────────────────────────

    #[test]
    fn a_scope_covers_only_the_episodes_it_names() {
        let covers = |seasons, episodes| scope_covers(seasons, episodes, Some(2), Some(5));
        assert!(covers(None, None) && covers(Some("[]"), Some("")));
        assert!(covers(Some("[1,2]"), None) && !covers(Some("[1]"), None));
        assert!(covers(None, Some(r#"[{"s":2,"e":5}]"#)));
        assert!(!covers(Some("[2]"), Some(r#"[{"s":2,"e":6}]"#)));
        assert!(!covers(Some("not json"), None) && !covers(None, Some("not json")));
    }

    #[test]
    fn a_pack_of_one_season_does_not_cover_another() {
        let wanted: Vec<(i64, i64)> = (1..=10).map(|e| (2, e)).collect();
        let covered = |title: &str, wanted: &[(i64, i64)], absolute: &[i64]| {
            let pack = PackCandidate {
                title,
                seeders: 5,
                score: 1,
                release: (),
            };
            select_covering_packs(wanted, absolute, vec![pack]).1.len()
        };
        for other in [
            "Show S01E01-10 1080p",
            "Show S01 01-10 1080p",
            "Show Season 1 (01-10)",
            "[Group] Show - 01-10 [1080p]",
            "Show S01-03 1080p",
            "Show S01-S03 1080p",
        ] {
            assert_eq!(covered(other, &wanted, &[]), 0, "{other}");
        }
        for same in [
            "Show S02E01-10 1080p",
            "Show Season 2 (01-10)",
            "Show 2nd Season 01-10",
        ] {
            assert_eq!(covered(same, &wanted, &[]), 10, "{same}");
        }
        let first: Vec<(i64, i64)> = (1..=10).map(|e| (1, e)).collect();
        assert_eq!(covered("[Group] Show - 01-10", &first, &[]), 10);
        // Numbers that run through the whole show need no season.
        assert_eq!(covered("Show 62-77", &[(2, 62), (2, 63)], &[2]), 2);
        assert_eq!(covered("Show 422-456", &[(13, 422), (13, 423)], &[]), 2);
        // The same number in two seasons is two episodes.
        let both = [(1, 1), (1, 2), (2, 1), (2, 2)];
        assert_eq!(covered("Show S01E01-02", &both, &[]), 2);
    }

    #[test]
    fn an_arc_search_drops_releases_of_another_season() {
        let titles = ["Show S01 05-08", "Show S02 05-08", "Show 05-08"];
        assert_eq!(filter_arc_packs(&titles, &[(2, 5), (2, 8)]), [1, 2]);
    }

    #[test]
    fn an_episode_is_not_matched_inside_a_longer_number() {
        let matches =
            |title: &str, season, episode| matches_episode(title, &EpisodeRef { season, episode });
        assert!(matches("Show S01E10 1080p", 1, 10) && matches("Show 1x01", 1, 1));
        assert!(!matches("Show S01E100 1080p", 1, 10));
        assert!(!matches("Show 11x01 1080p", 1, 1));
    }

    #[test]
    fn one_malformed_condition_does_not_discard_the_others() {
        let parsed = parse_conditions(
            r#"[{"type":"resolution","value":"1080p","required":true},
                {"type":"source"}, 7,
                {"type":"codec","value":"x265"}]"#,
        );
        let kept: Vec<_> = parsed
            .iter()
            .map(|c| (c.kind.as_str(), c.required))
            .collect();
        assert_eq!(kept, [("resolution", true), ("codec", false)]);
        assert!(parse_conditions("not json").is_empty());
    }

    #[test]
    fn a_season_query_pads_the_season() {
        assert_eq!(season_pack_query("The Bear", 2), "The Bear S02");
        assert_eq!(season_pack_query("The Bear", 12), "The Bear S12");
    }

    #[test]
    fn a_season_filter_keeps_packs_and_drops_single_episodes() {
        let titles = [
            "The Bear S02 1080p WEB-DL",
            "The Bear Season 2 COMPLETE",
            "The Bear S02E04 1080p",
            "The Bear S03 1080p",
            "Some Other Show S02",
        ];
        let kept = filter_season_packs(&titles, 2);
        // The pack and the spelled-out season; not the single episode, not another season.
        assert_eq!(kept, vec![0, 1, 4]);
    }

    #[test]
    fn a_spelled_out_season_does_not_match_a_longer_number() {
        // `Season.?1` is followed by `(?!\d)` in the old app, which is what keeps season 1 out of
        // "Season 10".
        let titles = ["Show Season 10 COMPLETE"];
        assert!(filter_season_packs(&titles, 1).is_empty());
        assert_eq!(filter_season_packs(&titles, 10), vec![0]);
    }

    #[test]
    fn the_padded_season_branch_has_no_boundary_assertion() {
        // Faithful to the old app: `S01` carries no lookahead, so it matches inside a longer run.
        // Asserted rather than fixed — changing it would change which releases a request sees.
        let titles = ["Show S010 weird"];
        assert_eq!(filter_season_packs(&titles, 1), vec![0]);
    }

    #[test]
    fn an_arc_search_asks_for_the_range_then_the_start() {
        assert_eq!(
            arc_pack_queries("One Piece", &[430, 422, 456]),
            vec!["One Piece 422-456".to_string(), "One Piece 422".to_string()]
        );
        // No positive episode number is no search at all.
        assert!(arc_pack_queries("One Piece", &[]).is_empty());
        assert!(arc_pack_queries("One Piece", &[0, -3]).is_empty());
    }

    #[test]
    fn arc_results_are_told_apart_by_hash_then_title() {
        assert_eq!(arc_pack_dedupe_key("abc123", "A Title"), "abc123");
        assert_eq!(arc_pack_dedupe_key("", "A Title"), "A Title");
    }

    #[test]
    fn an_arc_filter_prefers_a_range_that_overlaps() {
        let titles = [
            "One Piece 420-460 [1080p]",
            "One Piece 500-540 [1080p]",
            "One Piece 422 [1080p]",
        ];
        // Only the overlapping range; the non-overlapping one and the single are left out while
        // any range matches.
        assert_eq!(filter_arc_packs(&titles, &[(13, 422), (13, 456)]), vec![0]);
    }

    #[test]
    fn an_arc_filter_falls_back_to_bare_episode_numbers() {
        let titles = ["One Piece 422 [1080p]", "One Piece 999 [1080p]"];
        assert_eq!(filter_arc_packs(&titles, &[(13, 422), (13, 423)]), vec![0]);
    }

    #[test]
    fn the_bare_number_fallback_ignores_a_crc_tail() {
        // The reason for `(?![0-9a-fA-F])`: 422 appears inside this CRC32 tail and must not count.
        let titles = ["One Piece 999 [422A1B2C]"];
        assert!(filter_arc_packs(&titles, &[(13, 422)]).is_empty());
    }

    #[test]
    fn a_longer_digit_run_is_not_a_range() {
        // Bracketed by `(?<![0-9])`/`(?![0-9])` in the old app.
        let titles = ["Show 1422-4567 something"];
        assert!(filter_arc_packs(&titles, &[(13, 422), (13, 456)]).is_empty());
    }

    #[test]
    fn an_arc_range_does_not_accept_a_tilde() {
        // `PACK_RANGE_RE` allows `~` and this pattern does not. They are different patterns in the
        // TS and are kept different.
        let titles = ["One Piece 420~460 [1080p]"];
        assert!(filter_arc_packs(&titles, &[(13, 999)]).is_empty());
        // Falls through to the bare-number pass, which finds nothing either.
        assert!(filter_arc_packs(&titles, &[(13, 422)]).is_empty());
    }
}
