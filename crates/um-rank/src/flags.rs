//! Named release flags and their detection patterns, ported from
//! `app/src/lib/automation/flags.ts`.
//!
//! A custom format's `flag` spec names one of these keys; an unknown key falls back to a
//! word-boundary match of the value itself, so a new tag works before it is added here.
//!
//! [`FLAG_KEYS`] is the evaluation and display order, and matches the TS object's insertion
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
