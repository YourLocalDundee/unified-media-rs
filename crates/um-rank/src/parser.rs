//! Release-name parser and the two quality scorers, ported from
//! `app/src/lib/automation/parser.ts`.
//!
//! [`parse_release_name`] extracts structured metadata (resolution, codec, source, S/E, year,
//! title) from a scene/P2P filename by anchoring on known quality tags. [`score_release`] applies
//! a quality profile's conditions and returns a score or `None` for a hard rejection;
//! [`score_release_soft`] is the variant auto-pick uses, which penalises instead of rejecting.
//!
//! Quirks preserved deliberately, because callers depend on the exact values:
//!
//! * the year is the **last** match in the name while the title is cut at the **first**, so
//!   `Movie.Title.2019.2020.2021.1080p` parses as year 2021 with title `Movie Title`;
//! * the release group is whatever follows the final hyphen, so a name ending in a source tag
//!   yields junk (`…2019.WEB-DL` parses with group `DL`);
//! * `KORSUB` does not parse as Korean — [`parse_language`] matches `KOR` as a whole word;
//! * input is truncated to 512 characters before parsing, an A21-04 regex-cost bound.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::js::re;

/// Structured metadata for one release name. Mirrors `ReleaseMeta` in `automation/types.ts`,
/// including the serialised field names, so a comparison is like for like.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseMeta {
    pub resolution: Option<String>,
    pub codec: Option<String>,
    pub source: Option<String>,
    pub group: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub year: Option<i32>,
    pub parsed_title: Option<String>,
    pub language: Option<String>,
    pub audio_mode: Option<AudioMode>,
}

/// Which audio track a release advertises. `None` at the call sites means untagged, which is
/// never treated as either — many legitimate dubs ship with no tag at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioMode {
    Dub,
    Sub,
}

/// One condition from a quality profile's `conditions` column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityCondition {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub negate: bool,
}

// ── language patterns ─────────────────────────────────────────────────────────
//
// Each entry maps a pattern to an ISO 639-1 code, tested against the whole name. First match wins,
// so order matters for ambiguous abbreviations (NL before NOR so neither shadows the other). MULTI
// is absent on purpose: it signals multiple audio tracks, not a language.

static LANGUAGE_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let ascii = |alt: &str| re(&format!("(?i-u:\\b(?:{alt})\\b)"));
    vec![
        (ascii("English|ENG"), "en"),
        (ascii("French|VF|VOSTFR|TRUEFRENCH"), "fr"),
        (ascii("German|Deutsch"), "de"),
        // The only pattern with a non-ASCII literal, so it needs Unicode mode for the folding of
        // `ñ` while keeping the word boundaries ASCII.
        (re("(?i)(?-u:\\b)(?:Spanish|Español|ESP)(?-u:\\b)"), "es"),
        (ascii("Italian|Italiano"), "it"),
        (ascii("Portuguese|Portugues"), "pt"),
        (ascii("Dutch|NL"), "nl"),
        (ascii("Japanese|JPN"), "ja"),
        (ascii("Chinese|CHI"), "zh"),
        (ascii("Korean|KOR"), "ko"),
        (ascii("Russian|RUS"), "ru"),
        (ascii("Danish|DAN"), "da"),
        (ascii("Finnish|FIN"), "fi"),
        (ascii("Norwegian|NOR"), "no"),
        (ascii("Swedish|SWE"), "sv"),
        (ascii("Polish|POL"), "pl"),
        (ascii("Hungarian|HUN"), "hu"),
        (ascii("Czech|CZE"), "cs"),
        (ascii("Turkish|TUR"), "tr"),
        (ascii("Arabic|ARB"), "ar"),
        (ascii("Hindi|HIN"), "hi"),
        (ascii("Hebrew|HEB"), "he"),
    ]
});

/// ISO 639-1 code detected from explicit tags, or `None` when the name carries none.
/// `None` means unknown, not English.
pub fn parse_language(name: &str) -> Option<&'static str> {
    LANGUAGE_PATTERNS
        .iter()
        .find(|(pattern, _)| pattern.is_match(name))
        .map(|(_, code)| *code)
}

// ── dub/sub detection ─────────────────────────────────────────────────────────
//
// Deliberately independent of the language table: a release tagged "English Subbed" matches
// /English/ and would be indistinguishable from an English *dub* if this reused it. Checked
// dub-first, so a Dual Audio pack that also carries a sub track still reports dub.

static DUB_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re("(?i-u:\\bDub(?:bed)?\\b)"),
        re("(?i-u:\\bDual[ ._-]?Audio\\b)"),
        re("(?i-u:\\bMulti[ ._-]?Audio\\b)"),
        // Case-sensitive in the old app — only bare uppercase MULTI counts as a dub tag.
        re("(?-u:\\bMULTI\\b)"),
    ]
});

static SUB_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re("(?i-u:\\bSub(?:bed|s)?\\b)"),
        re("(?i-u:\\bESub\\b)"),
        re("(?i-u:\\bVOSTFR\\b)"),
        re("(?i-u:\\bSoftsubs?\\b)"),
    ]
});

/// `Dub`/`Sub` when an explicit audio-track tag is present, `None` when untagged.
pub fn parse_audio_mode(name: &str) -> Option<AudioMode> {
    if DUB_PATTERNS.iter().any(|p| p.is_match(name)) {
        return Some(AudioMode::Dub);
    }
    if SUB_PATTERNS.iter().any(|p| p.is_match(name)) {
        return Some(AudioMode::Sub);
    }
    None
}

// ── regex constants ───────────────────────────────────────────────────────────

// Word boundaries stop partial matches like "480p" inside "1480p".
static RE_RESOLUTION: LazyLock<Regex> =
    LazyLock::new(|| re("(?i-u:\\b(2160p|1080p|720p|480p|576p)\\b)"));
static RE_CODEC: LazyLock<Regex> =
    LazyLock::new(|| re("(?i-u:\\b(x265|x264|H\\.265|H\\.264|HEVC|AVC|xvid|divx)\\b)"));
static RE_SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    re("(?i-u:\\b(BluRay|Blu-Ray|BDRip|BDRemux|REMUX|WEB-DL|WEBRip|WEBRIP|WEBDL|HDTV|DVDRip|CAM|TS|HDCAM)\\b)")
});
// Scene groups follow the last hyphen and are 2–10 alphanumerics.
static RE_GROUP: LazyLock<Regex> = LazyLock::new(|| re("(?i-u:-([A-Z0-9]{2,10})$)"));
// SxxExx dominates; NxNN ("3x04") is a common alternative on older content.
static RE_SE: LazyLock<Regex> = LazyLock::new(|| re("(?i-u:S([0-9]{1,2})E([0-9]{1,2}))"));
static RE_SE_ALT: LazyLock<Regex> = LazyLock::new(|| re("(?i-u:([0-9]{1,2})x([0-9]{2}))"));
static RE_YEAR: LazyLock<Regex> = LazyLock::new(|| re("(?-u:\\b(19[0-9]{2}|20[012][0-9])\\b)"));
static RE_SEPARATORS: LazyLock<Regex> = LazyLock::new(|| re("[._]+"));

/// A21-04: bound regex cost on crafted indexer releases by parsing at most 512 characters.
///
/// The old app slices UTF-16 code units. This cuts at the same count, on a character boundary, so the
/// two agree on every input that is not truncated mid-astral-character (a lone surrogate, which
/// Rust cannot represent anyway).
fn cap_length(name: &str) -> &str {
    let mut units = 0usize;
    for (offset, ch) in name.char_indices() {
        if units >= 512 {
            return &name[..offset];
        }
        units += ch.len_utf16();
    }
    name
}

// ── normalisation ─────────────────────────────────────────────────────────────

/// Collapse the scene aliases for H.265/H.264 onto the two canonical values the scorer compares
/// against. Anything else keeps its own case unless it already starts with `x`.
fn normalise_codec(raw: &str) -> String {
    let lower = raw.to_lowercase();
    match lower.as_str() {
        "h.265" | "hevc" => "x265".to_string(),
        "h.264" | "avc" => "x264".to_string(),
        _ if lower.starts_with('x') => lower,
        _ => raw.to_string(),
    }
}

/// Map the several scene tokens for one source onto a canonical name. BDRip/BDRemux count as
/// BluRay; a bare REMUX gets the distinct "BluRay REMUX" value the bonus table rewards.
fn normalise_source(raw: &str) -> String {
    let lower = raw.to_lowercase();
    match lower.as_str() {
        "blu-ray" | "bdrip" | "bdremux" | "bluray" => "BluRay",
        "remux" => "BluRay REMUX",
        "webdl" | "web-dl" => "WEB-DL",
        "webrip" => "WEBRip",
        "hdtv" => "HDTV",
        "dvdrip" => "DVDRip",
        "cam" => "CAM",
        "ts" => "TS",
        "hdcam" => "HDCAM",
        _ => return raw.to_string(),
    }
    .to_string()
}

// ── title extraction ──────────────────────────────────────────────────────────

/// The human-readable title, cut at the earliest quality anchor. Scene names use dots and
/// underscores as word separators, so those become spaces.
///
/// `None` when the name carries no anchor at all — it is then too ambiguous to slice.
pub fn extract_title(raw_name: &str) -> Option<String> {
    let name = cap_length(raw_name);

    // The string offset of every known "end of title" marker. The title is cut at the EARLIEST
    // year, while `parse_release_name` takes the LAST for the year value.
    let mut positions: Vec<usize> = Vec::new();
    if let Some(m) = RE_RESOLUTION.find(name) {
        positions.push(m.start());
    }
    if let Some(m) = RE_CODEC.find(name) {
        positions.push(m.start());
    }
    if let Some(m) = RE_SE.find(name) {
        positions.push(m.start());
    }
    positions.extend(RE_YEAR.find_iter(name).map(|m| m.start()));

    let cut_at = *positions.iter().min()?;
    let title = RE_SEPARATORS.replace_all(&name[..cut_at], " ");
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_string())
}

// ── main parser ───────────────────────────────────────────────────────────────

/// Parse one release name into [`ReleaseMeta`].
pub fn parse_release_name(raw_name: &str) -> ReleaseMeta {
    let name = cap_length(raw_name);

    let resolution = RE_RESOLUTION.captures(name).map(|c| c[1].to_lowercase());
    let codec = RE_CODEC.captures(name).map(|c| normalise_codec(&c[1]));
    let source = RE_SOURCE.captures(name).map(|c| normalise_source(&c[1]));
    let group = RE_GROUP.captures(name).map(|c| c[1].to_string());

    // SxxExx first, NxNN as fallback.
    let (season, episode) = match RE_SE.captures(name).or_else(|| RE_SE_ALT.captures(name)) {
        Some(c) => (c[1].parse().ok(), c[2].parse().ok()),
        None => (None, None),
    };

    // Prefer the LAST year, so an encode year later in the name wins over the content's.
    let year = RE_YEAR
        .find_iter(name)
        .last()
        .and_then(|m| m.as_str().parse().ok());

    ReleaseMeta {
        resolution,
        codec,
        source,
        group,
        season,
        episode,
        year,
        parsed_title: extract_title(name),
        language: parse_language(name).map(str::to_string),
        audio_mode: parse_audio_mode(name),
    }
}

// ── scorer ────────────────────────────────────────────────────────────────────

// Resolution and source bonuses stack on the per-condition match bonus (+10 each). The values are
// spaced so resolution drives the ranking and source breaks ties inside a resolution tier.
fn resolution_bonus(resolution: &str) -> i64 {
    match resolution {
        "2160p" => 40,
        "1080p" => 30,
        "720p" => 20,
        "480p" => 10,
        // 576p and anything else parsed but unlisted: the same 5 an unknown resolution scores.
        _ => 5,
    }
}

fn source_bonus(source: &str) -> i64 {
    match source {
        "BluRay REMUX" => 15, // lossless remux — highest quality per bit
        "BluRay" => 10,
        "WEB-DL" => 8,
        "WEBRip" => 6,
        "HDTV" => 4,
        // CAM/TS and friends are omitted on purpose: no bonus.
        _ => 0,
    }
}

fn condition_matches(meta: &ReleaseMeta, cond: &QualityCondition) -> bool {
    let field = match cond.kind.as_str() {
        "resolution" => meta.resolution.as_deref(),
        "codec" => meta.codec.as_deref(),
        "source" => meta.source.as_deref(),
        _ => return cond.negate,
    };
    let hit = field.unwrap_or("").to_lowercase() == cond.value.to_lowercase();
    if cond.negate {
        !hit
    } else {
        hit
    }
}

/// Quality bonuses that do not depend on the profile: resolution (5 when unknown, so an untagged
/// release is not pushed below a source-only one) and source (0 when unknown).
fn base_bonus(meta: &ReleaseMeta) -> i64 {
    let resolution = meta.resolution.as_deref().map_or(5, resolution_bonus);
    let source = meta.source.as_deref().map_or(0, source_bonus);
    resolution + source
}

/// Hard scorer. `None` is a rejection — a failed required condition — and must be treated as
/// "skip", never as a low score, or a rejected release can win over a zero-scored one.
///
/// Legacy: auto-pick uses [`score_release_soft`], which de-prioritises instead of removing.
pub fn score_release(meta: &ReleaseMeta, conditions: &[QualityCondition]) -> Option<i64> {
    let mut score = 0;
    for cond in conditions {
        let matched = condition_matches(meta, cond);
        if cond.required && !matched {
            return None; // hard reject
        }
        if matched {
            score += 10;
        }
    }
    Some(score + base_bonus(meta))
}

/// Penalty for a failed *required* condition under the soft model. Large enough that a clean match
/// out-ranks a miss, small enough relative to [`crate::grabber::SEED_DEAD_PENALTY`] that a healthy
/// out-of-spec release still beats a dead in-spec one.
pub const REQUIRED_MISS_PENALTY: i64 = -100;

/// Soft scorer for auto-pick ranking: never rejects. Returns the quality component only — the
/// caller layers on seeds and language/audio preference, which the parsed meta cannot express.
pub fn score_release_soft(meta: &ReleaseMeta, conditions: &[QualityCondition]) -> i64 {
    let mut score = 0;
    for cond in conditions {
        if condition_matches(meta, cond) {
            score += 10;
        } else if cond.required {
            score += REQUIRED_MISS_PENALTY;
        }
    }
    score + base_bonus(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quirks the golden corpus pins, kept here too so a reader of this file sees that they
    /// are deliberate before deciding one of them is a bug.
    #[test]
    fn year_is_the_last_match_but_the_title_is_cut_at_the_first() {
        let meta = parse_release_name("Movie.Title.2019.2020.2021.1080p");
        assert_eq!(meta.year, Some(2021));
        assert_eq!(meta.parsed_title.as_deref(), Some("Movie Title"));
    }

    #[test]
    fn the_group_regex_anchors_on_the_last_hyphen_and_picks_up_junk() {
        let meta = parse_release_name("1480p.Not.A.Resolution.2019.WEB-DL");
        assert_eq!(meta.group.as_deref(), Some("DL"));
        // "1480p" must not read as a resolution: the word boundary stops the partial match.
        assert_eq!(meta.resolution, None);
    }

    #[test]
    fn korsub_is_not_korean() {
        assert_eq!(parse_language("Movie.2019.1080p.KORSUB.WEBRip"), None);
        assert_eq!(parse_language("Movie.2019.1080p.KOR.WEBRip"), Some("ko"));
    }

    #[test]
    fn dub_is_checked_before_sub() {
        assert_eq!(
            parse_audio_mode("[Group] Show - 01 [Dual-Audio][Eng Sub]"),
            Some(AudioMode::Dub)
        );
    }

    #[test]
    fn multi_is_a_dub_tag_only_in_upper_case() {
        assert_eq!(
            parse_audio_mode("Movie.2019.MULTI.1080p"),
            Some(AudioMode::Dub)
        );
        assert_eq!(parse_audio_mode("Movie.2019.Multi.1080p"), None);
    }

    #[test]
    fn word_boundaries_are_ascii_as_they_are_in_javascript() {
        // Ð is a word character to Unicode but not to a non-/u JS regex, so a boundary sits
        // between it and the tag that follows.
        assert_eq!(
            parse_release_name("Ð TS 2019").source.as_deref(),
            Some("TS")
        );
    }

    #[test]
    fn a_hard_rejection_is_not_a_low_score() {
        let meta = parse_release_name("Movie.2019.720p.WEB-DL");
        let required_1080p = [QualityCondition {
            kind: "resolution".to_string(),
            value: "1080p".to_string(),
            required: true,
            negate: false,
        }];
        assert_eq!(score_release(&meta, &required_1080p), None);
        assert_eq!(score_release_soft(&meta, &required_1080p), -72);
    }

    #[test]
    fn an_unlisted_resolution_scores_the_same_as_an_unknown_one() {
        let meta = parse_release_name("Movie.2019.576p.HDTV");
        assert_eq!(meta.resolution.as_deref(), Some("576p"));
        // 5 for the resolution, 4 for HDTV.
        assert_eq!(score_release(&meta, &[]), Some(9));
    }
}
