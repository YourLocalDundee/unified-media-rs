//! Helpers for reproducing JavaScript regex semantics on top of the `regex` crate.
//!
//! Two differences matter for release-name parity and are handled here rather than at each call
//! site.
//!
//! **Unicode.** JS `\b`, `\d` and `[a-z]`-style classes are ASCII-only in a non-`/u` regex, while
//! the `regex` crate is Unicode-aware by default. The corpus is full of CJK, Cyrillic and accented
//! titles, so a Unicode `\b` would place boundaries differently and silently change what parses.
//! Patterns here therefore use `(?i-u:…)` (ASCII case folding, ASCII classes) wherever the pattern
//! is expressible in ASCII, `[0-9]` rather than `\d`, and `(?-u:\b)` when the rest of the pattern
//! needs Unicode mode for a non-ASCII literal.
//!
//! **Lookaround.** Several TS patterns use lookbehind/lookahead, which `regex` does not support.
//! [`captures_asserted`] reproduces them: take the preferred match at the current offset, and when
//! the assertion rejects it resume one character later — which is what a backtracking engine does
//! when an attempt fails at a given index. That is only equivalent because in every pattern here a
//! failed trailing assertion cannot be rescued by backtracking within the same start offset (each
//! forbids a following digit right after a greedy `[0-9]{n,m}`, so a shorter alternative leaves the
//! same forbidden character in place), and a failed leading assertion depends on the start offset
//! alone.

use regex::{Captures, Regex};

/// Compile a pattern that is a program constant. A failure here is a bug in this crate, not input.
pub(crate) fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static pattern must compile")
}

/// Compile a pattern that came from the database (a custom format's `title_regex` or an unknown
/// flag value), mirroring `new RegExp(value, 'i')` — including that an invalid pattern is not an
/// error but a format that never matches.
///
/// ASCII patterns get ASCII case folding, matching JS. A pattern the `regex` crate rejects under
/// `-u` (an unescaped `.` or a negated class can match invalid UTF-8) is retried in Unicode mode.
pub fn user_regex_i(pattern: &str) -> Option<Regex> {
    Regex::new(&format!("(?i-u:{pattern})"))
        .or_else(|_| Regex::new(&format!("(?i:{pattern})")))
        .ok()
}

/// The next character boundary strictly after `i`, or the end of the haystack.
fn next_boundary(hay: &str, i: usize) -> usize {
    let mut j = i + 1;
    while j < hay.len() && !hay.is_char_boundary(j) {
        j += 1;
    }
    j
}

/// The character immediately before byte offset `i`.
pub(crate) fn char_before(hay: &str, i: usize) -> Option<char> {
    hay[..i].chars().next_back()
}

/// The character starting at byte offset `i`.
pub(crate) fn char_at(hay: &str, i: usize) -> Option<char> {
    hay[i..].chars().next()
}

/// Leftmost match whose surrounding context satisfies `ok`, emulating a pattern with lookaround
/// assertions the `regex` crate cannot express. See the module docs for why resuming one character
/// past a rejected match is faithful.
pub(crate) fn captures_asserted<'h>(
    pattern: &Regex,
    hay: &'h str,
    ok: impl Fn(&Captures<'h>) -> bool,
) -> Option<Captures<'h>> {
    let mut pos = 0;
    while pos <= hay.len() {
        let caps = pattern.captures_at(hay, pos)?;
        if ok(&caps) {
            return Some(caps);
        }
        pos = next_boundary(hay, caps.get(0).expect("group 0").start());
    }
    None
}

/// Boolean form of [`captures_asserted`], for patterns the TS side only ever calls `.test()` on.
pub(crate) fn is_match_asserted(
    pattern: &Regex,
    hay: &str,
    ok: impl Fn(&Captures<'_>) -> bool,
) -> bool {
    let mut pos = 0;
    while pos <= hay.len() {
        let Some(caps) = pattern.captures_at(hay, pos) else {
            return false;
        };
        if ok(&caps) {
            return true;
        }
        pos = next_boundary(hay, caps.get(0).expect("group 0").start());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(?<![0-9])([0-9]{2,4})-([0-9]{2,4})(?![0-9])`, the shape the pack-range patterns use.
    fn range(hay: &str) -> Option<(usize, usize)> {
        let pattern = re("([0-9]{2,4})-([0-9]{2,4})");
        captures_asserted(&pattern, hay, |caps| {
            let m = caps.get(0).expect("group 0");
            !char_before(hay, m.start()).is_some_and(|c| c.is_ascii_digit())
                && !char_at(hay, m.end()).is_some_and(|c| c.is_ascii_digit())
        })
        .map(|caps| {
            let m = caps.get(0).expect("group 0");
            (m.start(), m.end())
        })
    }

    #[test]
    fn a_rejected_match_resumes_one_character_later() {
        assert_eq!(range("One Piece 422-458"), Some((10, 17)));
        // The leading assertion depends only on the start offset, so the engine walks past every
        // position inside the digit run.
        assert_eq!(range("12345-678"), None);
        // The trailing assertion cannot be rescued by a shorter second group.
        assert_eq!(range("123-456789"), None);
    }

    #[test]
    fn a_later_start_can_still_match() {
        // The first candidate fails the trailing assertion; the real range comes after it.
        assert_eq!(range("1234567 10-20"), Some((8, 13)));
    }

    #[test]
    fn a_user_pattern_that_does_not_compile_is_not_an_error() {
        assert!(user_regex_i("([unclosed").is_none());
        assert!(user_regex_i("^\\[[A-Za-z0-9 _-]+\\]")
            .expect("valid")
            .is_match("[SubsPlease] Show - 01"));
    }

    #[test]
    fn a_user_pattern_needing_unicode_mode_still_compiles() {
        // An unescaped `.` cannot be ASCII-only, because it could match invalid UTF-8; the
        // fallback keeps the JS behaviour that the dot is a wildcard.
        let pattern = user_regex_i("\\bDDP5.1\\b").expect("compiles in Unicode mode");
        assert!(pattern.is_match("Movie.2019.DDP5.1.Atmos"));
        assert!(pattern.is_match("Movie.2019.DDP5x1.Atmos"));
    }
}
