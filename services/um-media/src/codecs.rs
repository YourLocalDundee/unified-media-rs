//! Codec classification: what a browser can decode, and which track it will actually play.
//!
//! Ported from `app/src/lib/media-server/codecs.ts`. Pure — nothing here probes a file or reads
//! configuration. The caller passes what ffprobe already reported.
//!
//! **Two "browser-safe audio" sets exist and must not be conflated.** [`DIRECT_PLAY_SAFE_AUDIO`]
//! below is what a browser can decode from the *original* container in a `<video>` element, and it
//! decides whether direct play is offered as the default. The narrower set in
//! [`crate::transcode`] is what is valid inside HLS MPEG-TS segments, and it decides the tier.
//! Direct play is the broader of the two because it is not constrained to TS muxing.
//!
//! AC3, EAC3, DTS, TrueHD and DTS-HD are in neither. Chrome and Firefox cannot decode them and
//! respond by playing the video with silent audio rather than firing an error event, so nothing
//! downstream can notice and recover. Detecting them up front is the only place it can be caught.

/// Audio codecs a browser can decode from the source container during direct play.
pub const DIRECT_PLAY_SAFE_AUDIO: [&str; 5] = ["aac", "mp3", "opus", "flac", "vorbis"];

/// One stream as ffprobe reported it. Mirrors the old app `ProbeStream`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbeStream {
    /// Absolute stream index within the file.
    pub index: i64,
    pub codec: String,
    pub language: String,
    pub title: String,
    /// Only meaningful for audio; zero for video and subtitle streams.
    pub channels: i64,
    pub is_default: bool,
    pub is_forced: bool,
}

/// Whether a browser can decode this audio codec straight from the source container.
///
/// `None` means no audio stream, or a probe that did not report one. That is direct-playable:
/// there is no audio to fail, and video-only direct play is the right answer.
pub fn is_audio_direct_playable(codec: Option<&str>) -> bool {
    match codec {
        None => true,
        Some(c) => DIRECT_PLAY_SAFE_AUDIO.contains(&c.to_ascii_lowercase().as_str()),
    }
}

/// The track the browser will play: the default-flagged one if there is one, otherwise the first.
///
/// The returned index is the position among audio streams only, which is what ffmpeg's
/// `-map 0:a:<n>` takes. Commentary and secondary-language tracks are never picked unless the
/// container marks them default — and the point of choosing here rather than assuming stream zero
/// is that the compatibility check and the transcoder then agree on which track they are talking
/// about.
pub fn select_audio_track(audio_streams: &[ProbeStream]) -> (Option<&ProbeStream>, usize) {
    if audio_streams.is_empty() {
        return (None, 0);
    }
    let rel = audio_streams.iter().position(|s| s.is_default).unwrap_or(0);
    (Some(&audio_streams[rel]), rel)
}

// ---------------------------------------------------------------------------
// Subtitle codec classification
// ---------------------------------------------------------------------------

/// Bitmap subtitle codecs. These are pictures, not text, so there is no conversion to WebVTT.
/// Showing them means burning them into the video, which the extract-to-WebVTT path does not do.
const IMAGE_SUBTITLE_CODECS: [&str; 9] = [
    "hdmv_pgs_subtitle",
    "pgssub",
    "pgs",
    "dvd_subtitle",
    "dvdsub",
    "dvb_subtitle",
    "dvbsub",
    "dvb_teletext",
    "xsub",
];

/// Whether the subtitle codec is bitmap-based, and so cannot be extracted to WebVTT.
pub fn is_image_subtitle_codec(codec: Option<&str>) -> bool {
    match codec {
        None => false,
        Some(c) => IMAGE_SUBTITLE_CODECS.contains(&c.to_ascii_lowercase().as_str()),
    }
}

// ---------------------------------------------------------------------------
// Language matching
// ---------------------------------------------------------------------------

/// ffprobe reports three-letter codes (`eng`, `jpn`, `fre`) while the stored preference is
/// two-letter, so both are normalised before comparison. Both the bibliographic and the
/// terminological variant are listed for the languages where they differ (`fre`/`fra`,
/// `ger`/`deu`, `chi`/`zho`, `dut`/`nld`).
const ISO_639_TO_1: [(&str, &str); 31] = [
    ("eng", "en"),
    ("en", "en"),
    ("jpn", "ja"),
    ("jpn_jp", "ja"),
    ("ja", "ja"),
    ("fre", "fr"),
    ("fra", "fr"),
    ("fr", "fr"),
    ("spa", "es"),
    ("es", "es"),
    ("ger", "de"),
    ("deu", "de"),
    ("de", "de"),
    ("chi", "zh"),
    ("zho", "zh"),
    ("zh", "zh"),
    ("por", "pt"),
    ("pt", "pt"),
    ("ita", "it"),
    ("it", "it"),
    ("rus", "ru"),
    ("ru", "ru"),
    ("kor", "ko"),
    ("ko", "ko"),
    ("ara", "ar"),
    ("ar", "ar"),
    ("hin", "hi"),
    ("hi", "hi"),
    ("dut", "nl"),
    ("nld", "nl"),
    ("nl", "nl"),
];

/// Normalise a language tag to its ISO 639-1 form where it is known.
///
/// An unknown tag falls back to its first two characters, which is what the old app does and is
/// right often enough to be worth keeping: an unlisted three-letter code usually shares its first
/// two with the two-letter one. Taking characters rather than bytes so a tag that is not ASCII
/// cannot split a character in half.
pub fn normalize_lang(lang: Option<&str>) -> String {
    let Some(lang) = lang else {
        return String::new();
    };
    let k = lang.trim().to_ascii_lowercase();
    if k.is_empty() {
        return String::new();
    }
    for (from, to) in ISO_639_TO_1.iter() {
        if *from == k {
            return (*to).to_string();
        }
    }
    k.chars().take(2).collect()
}

/// Whether a track's language tag is the preferred language.
///
/// An unset preference matches nothing rather than everything: with no preference expressed there
/// is no track to prefer, and the caller's fallback is the right answer.
pub fn language_matches(stream_lang: Option<&str>, pref: Option<&str>) -> bool {
    match pref {
        None => false,
        Some("") => false,
        Some(p) => normalize_lang(Some(stream_lang.unwrap_or(""))) == normalize_lang(Some(p)),
    }
}

// ---------------------------------------------------------------------------
// Preference-driven track selection
// ---------------------------------------------------------------------------

/// An audio track as the player's default-selection logic sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioTrackInfo {
    pub language: String,
    pub rel_index: usize,
}

/// A subtitle track as the player's default-selection logic sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubTrackInfo {
    pub language: String,
    pub title: String,
    pub forced: bool,
    pub extractable: bool,
}

/// The audio track to default to: the one matching the preferred language, else `fallback_rel`
/// (the server's default-or-first track from [`select_audio_track`]).
pub fn select_preferred_audio_rel(
    audio_streams: &[AudioTrackInfo],
    pref_lang: &str,
    fallback_rel: usize,
) -> usize {
    if pref_lang.is_empty() {
        return fallback_rel;
    }
    audio_streams
        .iter()
        .find(|a| language_matches(Some(&a.language), Some(pref_lang)))
        .map(|a| a.rel_index)
        .unwrap_or(fallback_rel)
}

/// Whether a subtitle title marks a partial track — signs and songs, or a forced-narrative track.
fn is_partial_title(title: &str) -> bool {
    let t = title.to_ascii_lowercase();
    t.contains("sign") || t.contains("song") || t.contains("forced")
}

/// The position in the subtitle list to default to for the preferred language, preferring a full
/// track over a signs-and-songs or forced one.
///
/// `None` when no preference is set or nothing extractable matches, which leaves subtitles off.
/// Returning "off" rather than a near-miss is deliberate: a wrong subtitle track is more
/// disruptive than none, and the user can still pick one.
pub fn select_preferred_subtitle_index(
    sub_streams: &[SubTrackInfo],
    pref_lang: &str,
) -> Option<usize> {
    if pref_lang.is_empty() {
        return None;
    }
    let matches: Vec<usize> = sub_streams
        .iter()
        .enumerate()
        .filter(|(_, s)| s.extractable && language_matches(Some(&s.language), Some(pref_lang)))
        .map(|(i, _)| i)
        .collect();
    let first = *matches.first()?;
    Some(
        matches
            .iter()
            .copied()
            .find(|&i| !sub_streams[i].forced && !is_partial_title(&sub_streams[i].title))
            .unwrap_or(first),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(codec: &str, lang: &str, is_default: bool) -> ProbeStream {
        ProbeStream {
            index: 1,
            codec: codec.into(),
            language: lang.into(),
            channels: 2,
            is_default,
            ..Default::default()
        }
    }

    #[test]
    fn direct_play_audio_table() {
        let cases: &[(Option<&str>, bool)] = &[
            (Some("aac"), true),
            (Some("mp3"), true),
            (Some("opus"), true),
            (Some("flac"), true),
            (Some("vorbis"), true),
            (Some("AAC"), true),
            (Some("Opus"), true),
            // The four a browser fails silently on: it plays the video with no sound and fires no
            // error, so this check is the only place it can be caught.
            (Some("ac3"), false),
            (Some("eac3"), false),
            (Some("dts"), false),
            (Some("truehd"), false),
            (Some("dts-hd"), false),
            // No audio stream at all is direct-playable: there is nothing to fail.
            (None, true),
        ];
        for (codec, want) in cases {
            assert_eq!(is_audio_direct_playable(*codec), *want, "codec={codec:?}");
        }
    }

    #[test]
    fn the_intended_track_is_the_default_one_not_the_first() {
        let streams = vec![
            audio("ac3", "eng", false),
            audio("aac", "jpn", true),
            audio("aac", "eng", false),
        ];
        let (stream, rel) = select_audio_track(&streams);
        assert_eq!(rel, 1);
        assert_eq!(stream.unwrap().language, "jpn");
        // A default commentary or secondary-language track is the one the browser plays, so it is
        // the one whose codec decides the tier.
        assert!(is_audio_direct_playable(Some(&streams[rel].codec)));
    }

    #[test]
    fn without_a_default_flag_the_first_track_wins() {
        let streams = vec![audio("ac3", "eng", false), audio("aac", "eng", false)];
        let (stream, rel) = select_audio_track(&streams);
        assert_eq!(rel, 0);
        assert_eq!(stream.unwrap().codec, "ac3");
    }

    #[test]
    fn no_audio_streams_is_track_zero_and_nothing_selected() {
        let (stream, rel) = select_audio_track(&[]);
        assert!(stream.is_none());
        assert_eq!(rel, 0);
    }

    #[test]
    fn image_subtitle_table() {
        let cases: &[(Option<&str>, bool)] = &[
            (Some("hdmv_pgs_subtitle"), true),
            (Some("pgssub"), true),
            (Some("pgs"), true),
            (Some("dvd_subtitle"), true),
            (Some("dvdsub"), true),
            (Some("dvb_subtitle"), true),
            (Some("dvbsub"), true),
            (Some("dvb_teletext"), true),
            (Some("xsub"), true),
            (Some("HDMV_PGS_SUBTITLE"), true),
            // Text codecs, which do convert to WebVTT.
            (Some("subrip"), false),
            (Some("ass"), false),
            (Some("ssa"), false),
            (Some("mov_text"), false),
            (Some("webvtt"), false),
            (None, false),
        ];
        for (codec, want) in cases {
            assert_eq!(is_image_subtitle_codec(*codec), *want, "codec={codec:?}");
        }
    }

    #[test]
    fn language_normalisation_table() {
        let cases: &[(Option<&str>, &str)] = &[
            (Some("eng"), "en"),
            (Some("en"), "en"),
            (Some("ENG"), "en"),
            (Some("  eng  "), "en"),
            (Some("jpn"), "ja"),
            (Some("ja"), "ja"),
            // Both the bibliographic and terminological variants, which differ for these four.
            (Some("fre"), "fr"),
            (Some("fra"), "fr"),
            (Some("ger"), "de"),
            (Some("deu"), "de"),
            (Some("chi"), "zh"),
            (Some("zho"), "zh"),
            (Some("dut"), "nl"),
            (Some("nld"), "nl"),
            // An unlisted tag falls back to its first two characters, which is right often enough
            // to beat giving up: swe/sv is wrong, but pol/po, dan/da and nor/no are not.
            (Some("dan"), "da"),
            (Some("und"), "un"),
            (Some(""), ""),
            (Some("   "), ""),
            (None, ""),
        ];
        for (input, want) in cases {
            assert_eq!(normalize_lang(*input), *want, "input={input:?}");
        }
    }

    #[test]
    fn language_matching_compares_normalised_forms() {
        assert!(language_matches(Some("eng"), Some("en")));
        assert!(language_matches(Some("en"), Some("eng")));
        assert!(language_matches(Some("JPN"), Some("ja")));
        assert!(language_matches(Some("fra"), Some("fre")));
        assert!(!language_matches(Some("eng"), Some("ja")));
        // No preference matches nothing rather than everything: with none expressed there is no
        // track to prefer, and the caller's fallback is the right answer.
        assert!(!language_matches(Some("eng"), None));
        assert!(!language_matches(Some("eng"), Some("")));
        assert!(!language_matches(None, Some("en")));
    }

    fn a(lang: &str, rel: usize) -> AudioTrackInfo {
        AudioTrackInfo {
            language: lang.into(),
            rel_index: rel,
        }
    }

    #[test]
    fn preferred_audio_falls_back_to_the_servers_choice() {
        let streams = vec![a("eng", 0), a("jpn", 1), a("spa", 2)];
        assert_eq!(select_preferred_audio_rel(&streams, "ja", 0), 1);
        assert_eq!(select_preferred_audio_rel(&streams, "en", 1), 0);
        // Preference set but absent from the file, and preference not set at all: both keep the
        // fallback the server already worked out.
        assert_eq!(select_preferred_audio_rel(&streams, "de", 2), 2);
        assert_eq!(select_preferred_audio_rel(&streams, "", 1), 1);
        assert_eq!(select_preferred_audio_rel(&[], "en", 0), 0);
    }

    fn s(lang: &str, title: &str, forced: bool, extractable: bool) -> SubTrackInfo {
        SubTrackInfo {
            language: lang.into(),
            title: title.into(),
            forced,
            extractable,
        }
    }

    #[test]
    fn preferred_subtitle_prefers_a_full_track_over_signs_and_songs() {
        let subs = vec![
            s("eng", "Signs & Songs", false, true),
            s("eng", "Full Subtitles", false, true),
            s("jpn", "", false, true),
        ];
        assert_eq!(select_preferred_subtitle_index(&subs, "en"), Some(1));
    }

    #[test]
    fn a_forced_track_is_a_last_resort_not_a_first_choice() {
        let forced_first = vec![s("eng", "", true, true), s("eng", "", false, true)];
        assert_eq!(
            select_preferred_subtitle_index(&forced_first, "en"),
            Some(1)
        );

        // Forced is still better than nothing when it is all there is.
        let forced_only = vec![s("eng", "", true, true)];
        assert_eq!(select_preferred_subtitle_index(&forced_only, "en"), Some(0));
    }

    #[test]
    fn subtitles_stay_off_rather_than_landing_on_a_near_miss() {
        let subs = vec![s("jpn", "", false, true), s("spa", "", false, true)];
        // No preference, no match, and a match that cannot be extracted: all three leave
        // subtitles off. A wrong track is more disruptive than none, and the user can still pick.
        assert_eq!(select_preferred_subtitle_index(&subs, ""), None);
        assert_eq!(select_preferred_subtitle_index(&subs, "en"), None);
        let bitmap_only = vec![s("eng", "", false, false)];
        assert_eq!(select_preferred_subtitle_index(&bitmap_only, "en"), None);
        assert_eq!(select_preferred_subtitle_index(&[], "en"), None);
    }

    #[test]
    fn a_title_naming_signs_or_songs_is_partial_whatever_its_case() {
        let subs = vec![
            s("eng", "SIGNS", false, true),
            s("eng", "Songs Only", false, true),
            s("eng", "Forced Narrative", false, true),
            s("eng", "Dialogue", false, true),
        ];
        assert_eq!(select_preferred_subtitle_index(&subs, "en"), Some(3));
    }

    #[test]
    fn the_two_audio_sets_are_not_the_same_set() {
        // Opus, FLAC and Vorbis are the three that separate them: fine straight out of the source
        // container, not valid inside an HLS TS segment. Conflating the sets would either force
        // HLS on files that direct-play fine, or remux something a browser cannot decode.
        for codec in ["opus", "flac", "vorbis"] {
            assert!(
                is_audio_direct_playable(Some(codec)),
                "{codec} direct-plays"
            );
            assert_eq!(
                crate::transcode::choose_tier(
                    Some("h264"),
                    Some(codec),
                    crate::transcode::HwAccelMode::Auto
                ),
                crate::transcode::TranscodeTier::AudioTranscode,
                "{codec} is not safe in an HLS TS segment"
            );
        }
    }
}
