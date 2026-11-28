//! Quality-profile scoring, ported from `app/src/lib/automation/quality.ts`.
//!
//! [`score_with_profile`] parses a release title, works out which quality tier it falls into,
//! evaluates the profile's custom formats against it, and returns the tier plus the summed format
//! score.
//!
//! The old app version reads `quality_tiers` and `quality_profile_formats` itself. Here both arrive as
//! arguments: the caller loads them once per search instead of once per candidate, and this module
//! stays a pure function of its inputs.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::flags::flag_pattern;
use crate::js::user_regex_i;
use crate::parser::{parse_release_name, ReleaseMeta};

/// One condition inside a custom format. A format matches when every one of its specs does.
///
/// `kind` is the spec type: `title_regex` (an arbitrary regex against the raw title), `resolution`
/// (exact), `source` (substring of the parsed source), `codec` (exact), `language` (the parsed ISO
/// 639-1 code), `release_group` (exact), `size` (a GB range, `"2-8"` / `"2-"` / `"-25"`), or
/// `flag` (one of [`crate::flags::FLAG_KEYS`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFormatSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub negate: bool,
}

/// A custom format assigned to a profile: the `quality_profile_formats` row joined to its
/// `custom_formats` definition. `specs` is the raw JSON column — a format whose specs do not parse
/// is skipped entirely, never counted as a match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFormat {
    pub format_id: i64,
    pub name: String,
    pub specs: String,
    pub score: i64,
}

/// A custom format that matched, in the order the profile's formats were evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedFormat {
    pub format_id: i64,
    pub name: String,
    pub score: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreResult {
    pub quality_tier_id: Option<i64>,
    pub quality_tier_weight: i64,
    pub total_score: i64,
    pub matched_formats: Vec<MatchedFormat>,
}

/// The `quality_tiers` table, indexed by name for the one lookup [`resolve_tier_name`] needs.
#[derive(Debug, Clone, Default)]
pub struct TierTable(HashMap<String, (i64, i64)>);

impl TierTable {
    /// Build from `(name, id, weight)` rows.
    pub fn from_rows(rows: impl IntoIterator<Item = (String, i64, i64)>) -> Self {
        TierTable(
            rows.into_iter()
                .map(|(name, id, weight)| (name, (id, weight)))
                .collect(),
        )
    }

    /// `(id, weight)` for a tier name, or `None` when the table has no such row.
    pub fn get(&self, name: &str) -> Option<(i64, i64)> {
        self.0.get(name).copied()
    }
}

/// Which tier name a `(resolution, source)` pair falls into, or `None` when the release carries
/// neither a recognised resolution nor a recognised standard-definition source.
///
/// More specific pairs are checked first, then resolution alone. The fallbacks are deliberate
/// guesses: an unknown source at 2160p is assumed Bluray, at 1080p WEBDL, at 720p HDTV.
pub fn resolve_tier_name(meta: &ReleaseMeta) -> Option<&'static str> {
    let resolution = meta.resolution.as_deref().unwrap_or("").to_lowercase();
    let source = meta.source.as_deref().unwrap_or("").to_lowercase();

    let is_remux = source.contains("remux");
    let is_bluray =
        source.contains("bluray") || source.contains("blu-ray") || source.contains("bdrip");
    let is_webdl = source.contains("web-dl") || source.contains("webdl");
    let is_webrip = source.contains("webrip");

    let tier = match resolution.as_str() {
        "2160p" => {
            if is_remux {
                "Bluray-2160p-Remux"
            } else if is_bluray {
                "Bluray-2160p"
            } else if is_webdl {
                "WEBDL-2160p"
            } else if is_webrip {
                "WEBRip-2160p"
            } else {
                "Bluray-2160p"
            }
        }
        "1080p" => {
            if is_remux {
                "Bluray-1080p-Remux"
            } else if is_bluray {
                "Bluray-1080p"
            } else if is_webdl {
                "WEBDL-1080p"
            } else if is_webrip {
                "WEBRip-1080p"
            } else {
                "WEBDL-1080p"
            }
        }
        "720p" => {
            if is_bluray {
                "Bluray-720p"
            } else if is_webdl {
                "WEBDL-720p"
            } else if is_webrip {
                "WEBRip-720p"
            } else {
                "HDTV-720p"
            }
        }
        "480p" | "576p" => {
            if is_bluray {
                "Bluray-480p"
            } else if is_webdl {
                "WEBDL-480p"
            } else if is_webrip {
                "WEBRip-480p"
            } else {
                "DVD"
            }
        }
        _ if source.contains("dvd") || source.contains("dvdrip") => "DVD",
        _ if source.contains("sdtv") || source.contains("pdtv") || source.contains("dsr") => "SDTV",
        _ => return None,
    };
    Some(tier)
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Match a size against a `min-max` range in GB. Either endpoint may be empty, leaving that side
/// open. A release with no size never matches — a size format cannot be judged without one.
fn size_matches(value: &str, size_bytes: Option<u64>) -> bool {
    let Some(size) = size_bytes.filter(|s| *s > 0) else {
        return false;
    };
    let value = value.trim();
    let Some((lo_raw, hi_raw)) = value.split_once('-') else {
        return false;
    };
    let (lo_raw, hi_raw) = (lo_raw.trim_end(), hi_raw.trim_start());
    // The old app pattern is /^(\d*\.?\d*)\s*-\s*(\d*\.?\d*)$/ — digits with at most one dot, and a
    // single hyphen. Reject anything else rather than guessing.
    let numeric =
        |s: &str| s.chars().all(|c| c.is_ascii_digit() || c == '.') && s.matches('.').count() <= 1;
    if !numeric(lo_raw) || !numeric(hi_raw) {
        return false;
    }
    // An endpoint of "." parses to NaN in the old app, and every comparison against NaN is false, so
    // the format simply does not match — the same answer a parse failure gives here.
    let lo = if lo_raw.is_empty() {
        0.0
    } else {
        match lo_raw.parse::<f64>() {
            Ok(n) => n * GB,
            Err(_) => return false,
        }
    };
    let hi = if hi_raw.is_empty() {
        f64::INFINITY
    } else {
        match hi_raw.parse::<f64>() {
            Ok(n) => n * GB,
            Err(_) => return false,
        }
    };
    let size = size as f64;
    size >= lo && size <= hi
}

fn spec_matches(
    spec: &CustomFormatSpec,
    meta: &ReleaseMeta,
    raw_title: &str,
    size_bytes: Option<u64>,
) -> bool {
    let exact =
        |field: Option<&str>| field.unwrap_or("").to_lowercase() == spec.value.to_lowercase();

    let matched = match spec.kind.as_str() {
        // An invalid regex is not an error: it simply never matches. Note that the failure is
        // folded in *before* `negate`, so a negated invalid regex matches everything.
        "title_regex" => user_regex_i(&spec.value).is_some_and(|re| re.is_match(raw_title)),
        "resolution" => exact(meta.resolution.as_deref()),
        "source" => meta
            .source
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
            .contains(&spec.value.to_lowercase()),
        "codec" => exact(meta.codec.as_deref()),
        "language" => exact(meta.language.as_deref()),
        "release_group" => exact(meta.group.as_deref()),
        "size" => size_matches(&spec.value, size_bytes),
        "flag" => {
            let key = spec.value.to_lowercase();
            match flag_pattern(&key) {
                Some(pattern) => pattern.is_match(raw_title),
                // An unknown key falls back to a word-boundary match of the value itself, so a new
                // tag works before it is added to FLAG_PATTERNS. The value is interpolated into
                // the pattern unescaped, exactly as the old app does it — `DDP5.1` therefore matches
                // `DDP5x1` too.
                None => user_regex_i(&format!("\\b{}\\b", spec.value))
                    .is_some_and(|re| re.is_match(raw_title)),
            }
        }
        _ => false,
    };

    if spec.negate {
        !matched
    } else {
        matched
    }
}

/// Score one release against a profile.
///
/// `formats` are the profile's custom formats in the order the caller loaded them, which is the
/// order `matched_formats` comes back in. `size_bytes` is only read by `size` specs; pass it when
/// the caller has it (the grabber does, from the indexer result) so those formats can match.
pub fn score_with_profile(
    release_title: &str,
    formats: &[ProfileFormat],
    tiers: &TierTable,
    size_bytes: Option<u64>,
) -> ScoreResult {
    let meta = parse_release_name(release_title);
    let tier = resolve_tier_name(&meta).and_then(|name| tiers.get(name));

    let mut total_score = 0;
    let mut matched_formats = Vec::new();

    for format in formats {
        // A format whose specs column does not parse is skipped, not treated as a match.
        let Ok(specs) = serde_json::from_str::<Vec<CustomFormatSpec>>(&format.specs) else {
            continue;
        };
        // Every spec must match — AND across the format.
        if specs
            .iter()
            .all(|spec| spec_matches(spec, &meta, release_title, size_bytes))
        {
            total_score += format.score;
            matched_formats.push(MatchedFormat {
                format_id: format.format_id,
                name: format.name.clone(),
                score: format.score,
            });
        }
    }

    ScoreResult {
        quality_tier_id: tier.map(|(id, _)| id),
        quality_tier_weight: tier.map_or(0, |(_, weight)| weight),
        total_score,
        matched_formats,
    }
}
