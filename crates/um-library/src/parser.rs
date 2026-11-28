//! Reading a library file's name: title, season, episode, episode title and year.
//!
//! A port of the reference's `filename-parser.ts`, pattern for pattern and in the same order,
//! because order is what decides between shapes that overlap (`019-1x19` must be read as season 1
//! episode 19 before the bare-number anime shape can claim the 19). The regexes are JavaScript's:
//! `\b` is written `(?-u:\b)` where the reference relied on JS's ASCII word boundary.

use std::sync::LazyLock;

use regex::Regex;

/// What a file name says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFilename {
    pub title: String,
    pub episode_title: Option<String>,
    pub year: Option<i64>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    /// True when the name matched an episode shape rather than falling through to the movie one.
    pub is_episode: bool,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("filename pattern")
}

/// A release tag and everything after it. It may open the string, and may sit inside a `(` or `[`
/// ("The Avatar State (1080p x265 EDGE2020)"), or be any `[..]` group.
static QUALITY_TAGS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|\s+)[(\[]?(?:Blu[-. ]?ray|BDRip|WEB[-. ]?(?:DL|Rip)?|HDTV|DVDRip|HDRip|x26[45]|HEVC|AVC|AAC|AC3|DTS|FLAC|MP3|H[. ]?26[45]|\d{3,4}p|2160p|4K|UHD|PROPER|EXTENDED|REMASTERED|THEATRICAL|DIRECTORS|UNRATED)(?-u:\b).*|\s*\[.*",
    )
});
static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| re(r"[._]"));
static LEADING_DASHES: LazyLock<Regex> = LazyLock::new(|| re(r"^[-\s·–—]+"));
static TV: LazyLock<Regex> = LazyLock::new(|| re(r"^(.+?)[.\s_-]+[Ss](\d{1,2})[Ee](\d{1,3})"));
static YEAR_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)(19\d{2}|20[012]\d)(?-u:\b)"));
static YEAR_LOOSE: LazyLock<Regex> = LazyLock::new(|| re(r"\(?(19\d{2}|20[012]\d)\)?"));
static TRAILING_YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"\s*\(?\d{4}\)?\s*$"));
static EPISODE_WORD: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(.+?)\s+Episode\s+(\d{2,4})(?:\s+(.+))?$"));
static NXN: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(.+?)\s+-\s+(?:\d{2,4}-)?(\d{1,2})x(\d{1,3})(?:\s+-\s+(.+))?$"));
static ANIME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:\[.+?\]\s*)?(.+?)\s+-\s+(\d{2,4})\s+-\s+(.+)$"));
static ANIME_SIMPLE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:\[[^\]]*\]\s*)*(.+?)\s+-\s+(\d{2,4})(?:-\d{2,4})?(?:v\d)?(?:\s*(?:\[[^\]]*\]|\([^)]*\)))*$",
    )
});
static MOVIE_JUNK: LazyLock<Regex> = LazyLock::new(|| re(r"[^a-zA-Z0-9\s'-]"));

/// Dots and underscores become spaces before the tags are cut: the other way round, a
/// dot-separated release never had a space in front of its first tag and nothing was cut.
fn clean_episode_title(raw: &str) -> Option<String> {
    let spaced = SEPARATORS.replace_all(raw, " ");
    let cut = QUALITY_TAGS.replace(&spaced, "");
    let cleaned = LEADING_DASHES.replace(&cut, "").trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn spaced_title(raw: &str) -> String {
    SEPARATORS.replace_all(raw, " ").trim().to_owned()
}

fn without_trailing_year(title: &str) -> String {
    TRAILING_YEAR.replace(title, "").trim().to_owned()
}

fn number(text: &str) -> Option<i64> {
    text.parse().ok()
}

/// Read one file name (with or without its extension).
pub fn parse_filename(filename: &str) -> ParsedFilename {
    // Bounded, so a crafted name cannot make the patterns backtrack for long.
    let safe: String = filename.chars().take(512).collect();
    let base = match safe.rfind('.') {
        Some(dot) if !safe[dot + 1..].contains(['/', '\\']) => &safe[..dot],
        _ => safe.as_str(),
    };

    // S01E02. Three-digit episodes, as some long-running shows pad to them.
    if let Some(m) = TV.captures(base) {
        let raw_title = spaced_title(&m[1]);
        let year = YEAR_WORD.captures(&raw_title).and_then(|y| number(&y[1]));
        let after = &base[m.get(0).expect("whole match").end()..];
        return ParsedFilename {
            title: without_trailing_year(&raw_title),
            episode_title: clean_episode_title(after),
            year,
            season: number(&m[2]),
            episode: number(&m[3]),
            is_episode: true,
        };
    }

    // "Show Episode NNN Title"
    if let Some(m) = EPISODE_WORD.captures(base) {
        let raw_title = spaced_title(&m[1]);
        let year = YEAR_LOOSE.captures(&raw_title).and_then(|y| number(&y[1]));
        return ParsedFilename {
            title: without_trailing_year(&raw_title),
            episode_title: m.get(3).and_then(|t| clean_episode_title(t.as_str())),
            year,
            season: Some(1),
            episode: number(&m[2]),
            is_episode: true,
        };
    }

    // "Show - 1x02 - Title", optionally after a redundant absolute number: "Show - 002-1x02".
    if let Some(m) = NXN.captures(base) {
        let raw_title = spaced_title(&m[1]);
        let year = YEAR_WORD.captures(&raw_title).and_then(|y| number(&y[1]));
        return ParsedFilename {
            title: without_trailing_year(&raw_title),
            episode_title: m.get(4).and_then(|t| clean_episode_title(t.as_str())),
            year,
            season: number(&m[2]),
            episode: number(&m[3]),
            is_episode: true,
        };
    }

    // "[Group] Show - 416 - Episode Title"
    if let Some(m) = ANIME.captures(base) {
        let raw_title = spaced_title(&m[1]);
        let year = YEAR_LOOSE.captures(&raw_title).and_then(|y| number(&y[1]));
        return ParsedFilename {
            title: without_trailing_year(&raw_title),
            episode_title: clean_episode_title(&m[3]),
            year,
            season: Some(1),
            episode: number(&m[2]),
            is_episode: true,
        };
    }

    // "[Group] Show - NNN [tags]": tags only as whole [..]/(..) groups, so a real title after the
    // number falls to the movie branch. A double episode and a vN suffix keep the first number.
    if let Some(m) = ANIME_SIMPLE.captures(base) {
        let raw_title = spaced_title(&m[1]);
        let year = YEAR_LOOSE.captures(&raw_title).and_then(|y| number(&y[1]));
        return ParsedFilename {
            title: without_trailing_year(&raw_title),
            episode_title: None,
            year,
            season: Some(1),
            episode: number(&m[2]),
            is_episode: true,
        };
    }

    // A movie: Title.Year.Quality or Title (Year).
    let year_match = YEAR_WORD.captures(base);
    let year = year_match.as_ref().and_then(|y| number(&y[1]));
    let before_year = match &year_match {
        Some(y) => &base[..base.find(&y[1]).unwrap_or(base.len())],
        None => base,
    };
    let title = MOVIE_JUNK
        .replace_all(&SEPARATORS.replace_all(before_year, " "), "")
        .trim()
        .to_owned();
    ParsedFilename {
        title: if title.is_empty() {
            base.to_owned()
        } else {
            title
        },
        episode_title: None,
        year,
        season: None,
        episode: None,
        is_episode: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(name: &str) -> ParsedFilename {
        parse_filename(name)
    }

    #[test]
    fn bare_absolute_numbers_with_release_tags() {
        let p = ep("[Fullmetal] Inuyasha - 53 [1080p][HEVC 10bits].mkv");
        assert_eq!(
            (p.title.as_str(), p.season, p.episode, p.is_episode),
            ("Inuyasha", Some(1), Some(53), true)
        );
        let p = ep("[GHOST][1080p] Inuyasha - 001 [BD HEVC 10bit Dual Audio AC3][5C86C2BB].mkv");
        assert_eq!((p.title.as_str(), p.episode), ("Inuyasha", Some(1)));
        assert_eq!(
            ep("[GHOST][1080p] Inuyasha - 166-167 [BD HEVC][720C96ED].mkv").episode,
            Some(166)
        );
        let p = ep("[Group] Show - 05v2 (1080p).mkv");
        assert_eq!((p.title.as_str(), p.episode), ("Show", Some(5)));
        let p = ep("[SubsPlease] Show - 05.mkv");
        assert_eq!(
            (p.title.as_str(), p.season, p.episode),
            ("Show", Some(1), Some(5))
        );
        assert!(!ep("Some Film - 300 Directors Cut [1080p].mkv").is_episode);
    }

    #[test]
    fn release_tags_after_the_episode_title_are_cut() {
        let p =
            ep("The.Legend.of.Korra.S03E09.The.Stakeout.1080p.BluRay.DDP.5.1.H.265.-EDGE2020.mkv");
        assert_eq!(
            (p.season, p.episode, p.episode_title.as_deref()),
            (Some(3), Some(9), Some("The Stakeout"))
        );
        let p = ep("House.of.the.Dragon.S01E04.1080p.BluRay.x265-RARBG[eztv.re].mp4");
        assert_eq!(
            (p.season, p.episode, p.episode_title),
            (Some(1), Some(4), None)
        );
        let p = ep("Avatar - The Last Airbender (2005) S02E01 - Chapter One The Avatar State (1080p x265 EDGE2020).mkv");
        assert_eq!(
            p.episode_title.as_deref(),
            Some("Chapter One The Avatar State")
        );
        assert_eq!(p.year, Some(2005));
        let p = ep("Dragon Ball Kai - S01E45 - It's a 20-Fold Kaioken! Bluray-1080p.mkv");
        assert_eq!(p.episode_title.as_deref(), Some("It's a 20-Fold Kaioken!"));
    }

    #[test]
    fn the_shapes_that_already_worked() {
        let p = ep("Inuyasha - S01E01.mkv");
        assert_eq!(
            (p.title.as_str(), p.season, p.episode),
            ("Inuyasha", Some(1), Some(1))
        );
        let p = ep("Naruto Shippuden - S07E144 - The Wanderer.mkv");
        assert_eq!(
            (
                p.title.as_str(),
                p.season,
                p.episode,
                p.episode_title.as_deref()
            ),
            ("Naruto Shippuden", Some(7), Some(144), Some("The Wanderer"))
        );
        let p = ep("Pokemon - 019-1x19 - The Ghost of Maiden's Peak [ColdFusion][9AAD05D9].mp4");
        assert_eq!(
            (p.title.as_str(), p.season, p.episode),
            ("Pokemon", Some(1), Some(19))
        );
        let p = ep("[Group] Show - 416 - The Title.mkv");
        assert_eq!(
            (
                p.title.as_str(),
                p.season,
                p.episode,
                p.episode_title.as_deref()
            ),
            ("Show", Some(1), Some(416), Some("The Title"))
        );
        let p = ep("Naruto Shippuden Episode 033 The New Target.mkv");
        assert_eq!(
            (p.title.as_str(), p.episode),
            ("Naruto Shippuden", Some(33))
        );
        let p = ep("The.Matrix.1999.1080p.BluRay.x264.mkv");
        assert_eq!(
            (p.title.as_str(), p.year, p.is_episode),
            ("The Matrix", Some(1999), false)
        );
    }
}
