//! The subtitle pipeline: deciding what is wanted, finding it, and writing it beside the media.
//!
//! Phase 3.4's pipeline half. Ported from `app/src/lib/subtitle/{monitor,numbering,scanner,downloader}.ts`.
//!
//! The shape is the one the rest of the conversion uses — the decisions are pure functions and the
//! I/O is a thin wrapper round them. Three of those decisions are worth reading before changing
//! anything here:
//!
//! * [`normalize_lang`] is a security guard, not a tidy-up. The language tag becomes a path
//!   segment in the filename written next to the media, so anything that is not a bare ISO 639 tag
//!   is refused rather than sanitised. That is the audit's A-2.
//! * [`plan_episode_search`] decides which episode-numbering scheme to try. Long-running anime get
//!   arc-shaped "seasons" from the scanner that OpenSubtitles does not file them under, so a
//!   correct-looking search returns nothing at all for those shows.
//! * [`classify_download`] is what separates `skipped` from `failed`, and the difference is
//!   permanent: the scanner's `INSERT OR IGNORE` never recreates a row, so a want marked `failed`
//!   for a reason that was really "nothing to find" is stuck that way for good.

use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Language tags
// ---------------------------------------------------------------------------

/// Normalise a language tag, or refuse it.
///
/// ISO 639 tags are two or three lowercase letters and nothing else. This is the guard that keeps
/// a crafted `language` value from escaping the media directory when it is used to build a
/// filename — audit A-2 — so it rejects rather than sanitises. A tag that has to be cleaned up to
/// be safe is a tag nobody meant to write.
pub fn normalize_lang(raw: &str) -> Option<String> {
    let v = raw.trim().to_ascii_lowercase();
    let ok = (2..=3).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_lowercase());
    ok.then_some(v)
}

/// The languages to want subtitles in, from `SUBTITLE_LANGUAGES`.
///
/// Invalid tags are dropped rather than failing the scan: one typo in a comma-separated list
/// should not stop the other languages being fetched.
pub fn target_languages(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("en")
        .split(',')
        .filter_map(normalize_lang)
        .collect()
}

// ---------------------------------------------------------------------------
// Where a downloaded subtitle goes
// ---------------------------------------------------------------------------

/// Why a downloaded subtitle was not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectedWrite {
    /// The want has no media file to sit beside.
    NoMediaPath,
    /// The language is not a tag that may become part of a filename.
    UnsafeLanguage,
    /// The body does not look like SubRip.
    NotSubrip,
}

/// Whether a downloaded body is SubRip.
///
/// A valid SubRip file opens with a numeric counter. The check exists because the download link
/// can return an HTML error page with a 200, and writing that beside the media gives the player a
/// track that renders garbage — audit A15-M4.
pub fn looks_like_subrip(content: &str) -> bool {
    content
        .trim_start()
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
}

/// Where a subtitle for this media file and language belongs: `<media file without extension>.<lang>.srt`.
///
/// Every rejection here is a refusal to write rather than a fallback to somewhere safe, because
/// there is no safe somewhere-else — a subtitle that is not beside its media is a subtitle nothing
/// will find.
pub fn subtitle_output_path(
    media_path: Option<&str>,
    language: &str,
    content: &str,
) -> Result<PathBuf, RejectedWrite> {
    let Some(media_path) = media_path.filter(|p| !p.is_empty()) else {
        return Err(RejectedWrite::NoMediaPath);
    };
    if !looks_like_subrip(content) {
        return Err(RejectedWrite::NotSubrip);
    }
    let Some(lang) = normalize_lang(language) else {
        return Err(RejectedWrite::UnsafeLanguage);
    };

    let media = Path::new(media_path);
    let stem = media
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut out = media.to_path_buf();
    out.set_file_name(format!("{stem}.{lang}.srt"));
    Ok(out)
}

// ---------------------------------------------------------------------------
// Episode numbering
// ---------------------------------------------------------------------------

/// Which numbering scheme OpenSubtitles files a series under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberingMode {
    /// Season and episode as the library has them.
    Season,
    /// One season, with episode numbers running across the whole show.
    Absolute,
}

impl NumberingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Season => "season",
            Self::Absolute => "absolute",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "season" => Some(Self::Season),
            "absolute" => Some(Self::Absolute),
            _ => None,
        }
    }
}

/// What an episode search knows about which episode it is looking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EpisodeNumbering {
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub absolute_episode_number: Option<i64>,
}

/// What to search for, and whether the answer teaches us anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpisodePlan {
    /// Search on identity alone — nothing parsed to narrow it with.
    IdentityOnly,
    /// One search with these numbers, and no conclusion to draw from the result.
    Fixed { season: i64, episode: i64 },
    /// Try the season numbering; if it finds nothing, try the absolute numbering. Whichever works
    /// is what this series is filed under, and worth remembering.
    Probe {
        season: (i64, i64),
        absolute: (i64, i64),
    },
}

/// Decide how to search for an episode's subtitles.
///
/// Long-running anime are the reason this is not just "send the season and episode". The scanner
/// assigns seasons from story-arc boundaries, and OpenSubtitles files several such shows — Naruto
/// Shippuden, Hunter x Hunter (2011), Dragon Ball Kai were the confirmed ones — under a single
/// season with episode numbers running across the whole series. A search with the arc-based
/// numbers returns nothing for those, even with the right series id.
///
/// A cached mode short-circuits the probe, so only one episode per series ever pays for two
/// searches.
///
/// **Season 1 cannot tell the two schemes apart**, because absolute numbering equals season
/// numbering there by construction. Probing on such an episode would cache a "season" answer that
/// proves nothing and then be trusted for the whole series, so those search normally instead.
pub fn plan_episode_search(
    numbering: EpisodeNumbering,
    cached: Option<NumberingMode>,
) -> EpisodePlan {
    let (Some(season), Some(episode)) = (numbering.season_number, numbering.episode_number) else {
        return EpisodePlan::IdentityOnly;
    };

    let Some(absolute) = numbering.absolute_episode_number else {
        return EpisodePlan::Fixed { season, episode };
    };

    match cached {
        Some(NumberingMode::Season) => EpisodePlan::Fixed { season, episode },
        // Absolute numbering is expressed as season 1 with the running episode number, which is
        // how OpenSubtitles files it.
        Some(NumberingMode::Absolute) => EpisodePlan::Fixed {
            season: 1,
            episode: absolute,
        },
        None => {
            let distinguishing = season != 1 || episode != absolute;
            if distinguishing {
                EpisodePlan::Probe {
                    season: (season, episode),
                    absolute: (1, absolute),
                }
            } else {
                EpisodePlan::Fixed { season, episode }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// What happened to a want
// ---------------------------------------------------------------------------

/// The status a want ends a run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantOutcome {
    /// Found, fetched and written.
    Downloaded,
    /// Nothing to fetch. Retried on a later run.
    Skipped,
    /// Something went wrong that was not "nothing found".
    Failed,
}

impl WantOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Downloaded => "downloaded",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunSummary {
    pub downloaded: u32,
    pub skipped: u32,
    pub failed: u32,
    /// Set when the run stopped because the day's allowance ran out. The remaining wants stay
    /// `wanted` for tomorrow rather than being marked anything.
    pub quota_exhausted: bool,
}

impl RunSummary {
    pub fn record(&mut self, outcome: WantOutcome) {
        match outcome {
            WantOutcome::Downloaded => self.downloaded += 1,
            WantOutcome::Skipped => self.skipped += 1,
            WantOutcome::Failed => self.failed += 1,
        }
    }
}

/// Why a search or fetch ended the way it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStep {
    /// The file the want points at is not on disk any more.
    MediaGone,
    /// The search came back with nothing usable.
    NoCandidates,
    /// The API would not give a link.
    NoLink,
    /// The link itself would not serve the file.
    FetchFailed,
    /// Fetched, and written or deliberately not written.
    Fetched,
}

/// Turn what happened into the status a want is left in.
///
/// **`skipped` and `failed` are not interchangeable.** The scanner recreates missing wants with
/// `INSERT OR IGNORE`, so it never revives a row that already exists in any state — a want marked
/// `failed` is never retried and never recreated. So only a genuine error is `failed`; anything
/// that means "there was nothing to get, this time" is `skipped`, which the next run picks up.
pub fn classify_download(step: DownloadStep) -> WantOutcome {
    match step {
        // Both of these are "nothing to fetch right now", and both can come good: a moved file is
        // rescanned, and a subtitle nobody has uploaded yet may be uploaded tomorrow.
        DownloadStep::MediaGone | DownloadStep::NoCandidates => WantOutcome::Skipped,
        DownloadStep::NoLink | DownloadStep::FetchFailed => WantOutcome::Failed,
        DownloadStep::Fetched => WantOutcome::Downloaded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Language tags (audit A-2)
    // -----------------------------------------------------------------------

    #[test]
    fn a_language_tag_is_two_or_three_lowercase_letters() {
        for ok in ["en", "eng", "JA", " fr ", "Ger"] {
            assert!(normalize_lang(ok).is_some(), "{ok:?} should be accepted");
        }
        assert_eq!(normalize_lang("ENG").as_deref(), Some("eng"));
        assert_eq!(normalize_lang("  ja  ").as_deref(), Some("ja"));
    }

    #[test]
    fn anything_that_could_become_a_path_is_refused_rather_than_cleaned() {
        // The tag becomes part of a filename written beside the media, so a value that has to be
        // sanitised to be safe is one nobody meant to write.
        for bad in [
            "../..",
            "en/../../etc",
            "e",
            "engl",
            "",
            "  ",
            "e n",
            "en-GB",
            "e1",
            "../",
            "..",
            "en\0",
            "ｅｎ",
        ] {
            assert!(normalize_lang(bad).is_none(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn one_bad_tag_in_the_list_does_not_cost_the_others() {
        assert_eq!(target_languages(Some("en,ja,es")), vec!["en", "ja", "es"]);
        assert_eq!(target_languages(Some("en, ja ,")), vec!["en", "ja"]);
        assert_eq!(target_languages(Some("en,en-GB,ja")), vec!["en", "ja"]);
        assert_eq!(target_languages(None), vec!["en"]);
        assert!(target_languages(Some("")).is_empty());
    }

    // -----------------------------------------------------------------------
    // Where the file goes
    // -----------------------------------------------------------------------

    const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\nA line.\n";

    #[test]
    fn a_subtitle_lands_beside_its_media_file() {
        assert_eq!(
            subtitle_output_path(Some("/srv/media/movies/Film (2020)/Film.mkv"), "en", SRT)
                .unwrap(),
            Path::new("/srv/media/movies/Film (2020)/Film.en.srt")
        );
        // Only the final extension is replaced, so a dotted release name keeps its shape.
        assert_eq!(
            subtitle_output_path(Some("/m/Show.S01E02.1080p.WEB-DL.mkv"), "ja", SRT).unwrap(),
            Path::new("/m/Show.S01E02.1080p.WEB-DL.ja.srt")
        );
    }

    #[test]
    fn a_crafted_language_cannot_walk_out_of_the_media_directory() {
        // The guard is normalize_lang; this is the assertion that it is actually consulted on the
        // path that writes a file.
        assert_eq!(
            subtitle_output_path(Some("/srv/media/Film.mkv"), "../../../etc/cron.d/x", SRT),
            Err(RejectedWrite::UnsafeLanguage)
        );
        assert_eq!(
            subtitle_output_path(Some("/srv/media/Film.mkv"), "", SRT),
            Err(RejectedWrite::UnsafeLanguage)
        );
    }

    #[test]
    fn a_body_that_is_not_subrip_is_never_written() {
        // The download link can answer 200 with an HTML error page, and writing that beside the
        // media gives the player a track that renders garbage.
        for body in [
            "<!DOCTYPE html><html><body>Error</body></html>",
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n",
            "",
            "   ",
            "Not found",
        ] {
            assert_eq!(
                subtitle_output_path(Some("/m/Film.mkv"), "en", body),
                Err(RejectedWrite::NotSubrip),
                "{body:?} should be refused"
            );
        }
        assert!(looks_like_subrip("\n\n1\n00:00:01,000 --> 00:00:02,000\n"));
    }

    #[test]
    fn a_want_with_no_media_file_has_nowhere_to_put_anything() {
        assert_eq!(
            subtitle_output_path(None, "en", SRT),
            Err(RejectedWrite::NoMediaPath)
        );
        assert_eq!(
            subtitle_output_path(Some(""), "en", SRT),
            Err(RejectedWrite::NoMediaPath)
        );
    }

    // -----------------------------------------------------------------------
    // Episode numbering
    // -----------------------------------------------------------------------

    fn numbering(
        season: Option<i64>,
        episode: Option<i64>,
        absolute: Option<i64>,
    ) -> EpisodeNumbering {
        EpisodeNumbering {
            season_number: season,
            episode_number: episode,
            absolute_episode_number: absolute,
        }
    }

    #[test]
    fn with_nothing_parsed_the_search_is_on_identity_alone() {
        assert_eq!(
            plan_episode_search(numbering(None, None, None), None),
            EpisodePlan::IdentityOnly
        );
        assert_eq!(
            plan_episode_search(numbering(Some(2), None, Some(30)), None),
            EpisodePlan::IdentityOnly
        );
    }

    #[test]
    fn a_cached_mode_costs_one_search_rather_than_two() {
        let n = numbering(Some(3), Some(4), Some(80));
        assert_eq!(
            plan_episode_search(n, Some(NumberingMode::Season)),
            EpisodePlan::Fixed {
                season: 3,
                episode: 4
            }
        );
        // Absolute numbering is expressed as season 1 with the running number, which is how
        // OpenSubtitles files it.
        assert_eq!(
            plan_episode_search(n, Some(NumberingMode::Absolute)),
            EpisodePlan::Fixed {
                season: 1,
                episode: 80
            }
        );
    }

    #[test]
    fn an_undetermined_series_probes_both_schemes() {
        assert_eq!(
            plan_episode_search(numbering(Some(3), Some(4), Some(80)), None),
            EpisodePlan::Probe {
                season: (3, 4),
                absolute: (1, 80)
            }
        );
    }

    #[test]
    fn season_one_cannot_tell_the_schemes_apart_so_it_does_not_pretend_to() {
        // In season 1 the absolute number equals the episode number by construction. Probing here
        // would cache a "season" answer that proves nothing and then be trusted for the whole
        // series — including the later seasons where it is wrong.
        assert_eq!(
            plan_episode_search(numbering(Some(1), Some(5), Some(5)), None),
            EpisodePlan::Fixed {
                season: 1,
                episode: 5
            }
        );
        // A season-1 episode whose absolute number has drifted from its episode number does
        // distinguish them, so it is worth probing.
        assert_eq!(
            plan_episode_search(numbering(Some(1), Some(5), Some(12)), None),
            EpisodePlan::Probe {
                season: (1, 5),
                absolute: (1, 12)
            }
        );
    }

    #[test]
    fn without_an_absolute_number_there_is_nothing_to_probe_against() {
        assert_eq!(
            plan_episode_search(numbering(Some(3), Some(4), None), None),
            EpisodePlan::Fixed {
                season: 3,
                episode: 4
            }
        );
        // Even with a cached absolute mode: there is no absolute number to search with.
        assert_eq!(
            plan_episode_search(
                numbering(Some(3), Some(4), None),
                Some(NumberingMode::Absolute)
            ),
            EpisodePlan::Fixed {
                season: 3,
                episode: 4
            }
        );
    }

    #[test]
    fn numbering_modes_round_trip_through_the_column() {
        for mode in [NumberingMode::Season, NumberingMode::Absolute] {
            assert_eq!(NumberingMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(NumberingMode::parse("Absolute"), None);
        assert_eq!(NumberingMode::parse(""), None);
    }

    // -----------------------------------------------------------------------
    // Outcomes
    // -----------------------------------------------------------------------

    #[test]
    fn nothing_found_is_skipped_and_only_a_real_error_is_failed() {
        // This distinction is permanent. The scanner's INSERT OR IGNORE never revives an existing
        // row, so a want marked failed is never retried and never recreated — calling "nothing
        // uploaded yet" a failure would lose that subtitle for good.
        assert_eq!(
            classify_download(DownloadStep::MediaGone),
            WantOutcome::Skipped
        );
        assert_eq!(
            classify_download(DownloadStep::NoCandidates),
            WantOutcome::Skipped
        );
        assert_eq!(classify_download(DownloadStep::NoLink), WantOutcome::Failed);
        assert_eq!(
            classify_download(DownloadStep::FetchFailed),
            WantOutcome::Failed
        );
        assert_eq!(
            classify_download(DownloadStep::Fetched),
            WantOutcome::Downloaded
        );
    }

    #[test]
    fn a_run_counts_what_it_did() {
        let mut summary = RunSummary::default();
        summary.record(WantOutcome::Downloaded);
        summary.record(WantOutcome::Downloaded);
        summary.record(WantOutcome::Skipped);
        summary.record(WantOutcome::Failed);
        assert_eq!(
            summary,
            RunSummary {
                downloaded: 2,
                skipped: 1,
                failed: 1,
                quota_exhausted: false
            }
        );
    }

    #[test]
    fn statuses_match_the_columns_check_constraint() {
        // subtitle_wants.status has a CHECK on exactly these, so a renamed variant would fail on
        // write rather than at compile time.
        for (outcome, text) in [
            (WantOutcome::Downloaded, "downloaded"),
            (WantOutcome::Skipped, "skipped"),
            (WantOutcome::Failed, "failed"),
        ] {
            assert_eq!(outcome.as_str(), text);
        }
    }
}
