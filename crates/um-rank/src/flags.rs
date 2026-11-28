//! Named release flags and their detection patterns, ported from
//! `app/src/lib/automation/flags.ts`.
//!
//! A custom format's `flag` spec names one of these keys; an unknown key falls back to a
//! word-boundary match of the value itself, so a new tag works before it is added here.
//!
//! [`FLAG_KEYS`] is the evaluation and display order, and matches the old app object's insertion
//! order — `matching_flags` returns hits in it, and the admin UI's dropdown is derived from it
//! rather than hand-listed.

use std::sync::LazyLock;

use regex::Regex;

use crate::js::re;

/// Every known flag key, in the order `FLAG_PATTERNS` declares them.
pub const FLAG_KEYS: [&str; 18] = [
    "proper",
    "repack",
    "internal",
    "real",
    "extended",
    "uncut",
    "remux",
    "hybrid",
    "hdr10plus",
    "hdr",
    "dv",
    "atmos",
    "imax",
    "directors_cut",
    "theatrical",
    "remastered",
    "unrated",
    "hc",
];

// `\s` inside the edition separators is ASCII here, as it is in a non-`/u` JS regex; the corpus
// carries no exotic space characters for the two to disagree over.
static FLAG_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    let patterns = [
        "\\bproper\\b",
        "\\brepack\\b",
        "\\binternal\\b",
        "\\breal\\b",
        "\\bextended\\b",
        "\\buncut\\b",
        "\\bremux\\b",
        "\\bhybrid\\b",
        "\\bhdr10\\+|\\bhdr10plus\\b",
        "\\bhdr\\b",
        "\\b(?:dv|dovi|dolby[\\s.]?vision)\\b",
        "\\batmos\\b",
        "\\bimax\\b",
        // Edition flags — dotted scene titles separate words with [._\s-], so the patterns have
        // to match across all of them.
        "\\bdirectors?'?[._\\s-]?cut\\b",
        "\\btheatrical(?:[._\\s-]?(?:cut|edition|version))?\\b",
        "\\bre-?master(?:ed)?\\b",
        "\\bunrated(?:[._\\s-]?(?:cut|edition))?\\b",
        // Hardcoded (burned-in) subtitles — de-prioritise or reject these.
        "\\b(?:HC|HCSUB|KORSUB|RUSUB|HardSub|HardCoded)\\b",
    ];
    FLAG_KEYS
        .iter()
        .zip(patterns)
        .map(|(key, pattern)| (*key, re(&format!("(?i-u:{pattern})"))))
        .collect()
});

/// The pattern for a known flag key, or `None` when the key is not one of [`FLAG_KEYS`].
pub fn flag_pattern(key: &str) -> Option<&'static Regex> {
    FLAG_PATTERNS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, pattern)| pattern)
}

/// Every flag whose pattern matches `name`, in [`FLAG_KEYS`] order.
pub fn matching_flags(name: &str) -> Vec<&'static str> {
    FLAG_PATTERNS
        .iter()
        .filter(|(_, pattern)| pattern.is_match(name))
        .map(|(key, _)| *key)
        .collect()
}

/// Every `proper`/`repack` marker, with the number a numbered re-release carries.
static REVISION_MARKERS: LazyLock<Regex> =
    LazyLock::new(|| re("(?i-u:\\b(?:proper|repack)([0-9]*)\\b)"));
/// A `v2`/`v3` version tag, which anime releases use where scene releases say REPACK.
static VERSION_TAG: LazyLock<Regex> = LazyLock::new(|| re("(?i-u:\\bv([0-9])\\b)"));

/// How many times a release has been re-issued: 0 for an original, 1 for a single PROPER or REPACK,
/// higher for numbered ones.
///
/// Markers accumulate, so `PROPER.REPACK` is 2 — a release that was fixed and then fixed again.
/// A numbered marker counts as its number, and a `v2` tag as one revision, which is what the
/// scene's two vocabularies mean by the same thing.
///
/// This is what lets a re-encode replace a copy that already meets its quality cutoff: it is not a
/// better *quality*, it is the same quality done right.
pub fn revision_level(title: &str) -> i64 {
    let mut level = 0;
    for capture in REVISION_MARKERS.captures_iter(title) {
        let numbered = capture
            .get(1)
            .and_then(|digits| digits.as_str().parse::<i64>().ok())
            .filter(|n| *n > 1);
        level += numbered.unwrap_or(1);
    }
    if let Some(capture) = VERSION_TAG.captures(title) {
        // v2 is the first revision, v3 the second. A bare v1 is the original and adds nothing.
        let version = capture[1].parse::<i64>().unwrap_or(1) - 1;
        level = level.max(version);
    }
    level
}

#[cfg(test)]
mod revision_tests {
    use super::revision_level;

    #[test]
    fn an_original_release_has_no_revisions() {
        assert_eq!(revision_level("Arrival.2016.1080p.BluRay.x264"), 0);
        // "properly" is not PROPER, and a v1 is the original.
        assert_eq!(revision_level("Properly.Bad.2016.v1.1080p"), 0);
    }

    #[test]
    fn a_proper_or_a_repack_is_one_revision() {
        assert_eq!(revision_level("Arrival.2016.PROPER.1080p.BluRay"), 1);
        assert_eq!(revision_level("Arrival.2016.repack.1080p"), 1);
    }

    #[test]
    fn a_numbered_re_release_counts_as_its_number() {
        assert_eq!(revision_level("Arrival.2016.PROPER2.1080p"), 2);
        assert_eq!(revision_level("Arrival.2016.REPACK3.1080p"), 3);
    }

    #[test]
    fn markers_accumulate_because_a_fix_can_itself_be_fixed() {
        assert_eq!(revision_level("Arrival.2016.PROPER.REPACK.1080p"), 2);
    }

    #[test]
    fn a_version_tag_is_the_anime_spelling_of_the_same_thing() {
        assert_eq!(
            revision_level("[Group] Show - 01v2 [1080p]"),
            0,
            "not a bare word"
        );
        assert_eq!(revision_level("[Group] Show - 01 v2 [1080p]"), 1);
        assert_eq!(revision_level("[Group] Show - 01 v3 [1080p]"), 2);
    }

    #[test]
    fn a_version_tag_does_not_add_to_a_higher_marker_count() {
        // The two vocabularies describe the same re-release; the higher wins rather than summing.
        assert_eq!(revision_level("Show.PROPER2.v2.1080p"), 2);
    }
}
