//! Which of the four transcode tiers a file needs, and the ffmpeg command line each one implies.
//!
//! Ported from `app/src/lib/media-server/transcode.ts`. Both halves here are pure: [`choose_tier`]
//! takes the two codec names ffprobe reported, and [`build_args`] turns a tier into an argument
//! vector. Nothing spawns a process, touches the cache directory or reads the environment — the
//! process management this feeds is Phase 3.2, and keeping the decision separate from it is what
//! lets every codec combination be a table row rather than a fixture on disk.
//!
//! The conversion plan calls this "the three-tier decision logic". There are four: `full_software`
//! was added after the plan was written, as the escape hatch for when the render node is missing
//! or VAAPI is producing artefacts.
//!
//! ```text
//! Tier A  remux            h264 video + aac/mp3 audio   copy both streams into TS/HLS
//! Tier B  audio transcode  h264 video + other audio     copy video, re-encode audio to AAC
//! Tier C  full VAAPI       non-h264 video               h264_vaapi + AAC
//! Tier D  full software    non-h264 video, hwaccel off  libx264 + AAC
//! ```
//!
//! Tier C needs `/dev/dri/renderD128` in the container and the process in the `render` group. It
//! fails loudly when the device is absent rather than falling back to the CPU on its own, because
//! a silent fallback turns a misconfigured render node into an N100 pegged at 100% with no
//! indication why. Tier D is that fallback made deliberate, chosen per playback.

use std::path::{Path, PathBuf};

/// Video codecs valid in HLS MPEG-TS across every major browser.
///
/// H.264 alone. HEVC is Safari-only, and VP9 and AV1 are not valid in a TS container at all.
const BROWSER_SAFE_VIDEO: [&str; 2] = ["h264", "avc"];

/// Audio codecs valid in HLS MPEG-TS segments.
///
/// Narrower than [`crate::codecs::DIRECT_PLAY_SAFE_AUDIO`], and deliberately: Opus is fine for
/// direct play in Chrome and Firefox but is not part of Apple's HLS, and AC3, EAC3, DTS, TrueHD
/// and DTS-HD are not browser-safe in TS at all.
const BROWSER_SAFE_AUDIO: [&str; 2] = ["aac", "mp3"];

/// What has to happen to a file before a browser can play it over HLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscodeTier {
    /// Tier A: both streams already work; copy them into TS segments.
    Remux,
    /// Tier B: video already works; re-encode only the audio.
    AudioTranscode,
    /// Tier C: re-encode the video on the render node.
    FullVaapi,
    /// Tier D: re-encode the video on the CPU.
    FullSoftware,
    /// The picture as stored, for a player that said it can show it: only the sound is re-encoded,
    /// and not even that when it is already AAC. In fMP4 segments, which can carry HEVC and AV1.
    KeepVideo { copy_audio: bool, hevc: bool },
}

impl TranscodeTier {
    /// The wire name, matching the old app `TranscodeTier` union so a mid-migration client
    /// reading either side sees the same string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Remux => "remux",
            Self::AudioTranscode => "audio_transcode",
            Self::FullVaapi => "full_vaapi",
            Self::FullSoftware => "full_software",
            Self::KeepVideo { .. } => "keep_video",
        }
    }

    /// Whether this tier re-encodes the video stream, which is the expensive part.
    pub fn reencodes_video(self) -> bool {
        matches!(self, Self::FullVaapi | Self::FullSoftware)
    }
}

/// The playback preference "Hardware Acceleration".
///
/// It only changes tiers that re-encode video. Remux and audio-transcode copy the video stream and
/// never reach an encoder either way, so this cannot rescue a file whose problem is its audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HwAccelMode {
    /// Use the render node when a full re-encode is needed.
    #[default]
    Auto,
    /// Force libx264 instead.
    Software,
}

impl HwAccelMode {
    /// Parse the stored preference. Anything unrecognised is `Auto`, which is the default the
    /// preference has when it has never been set.
    pub fn from_str_or_auto(raw: &str) -> Self {
        match raw.trim() {
            "software" => Self::Software,
            _ => Self::Auto,
        }
    }
}

/// Pick the tier for a file from the codecs ffprobe reported.
///
/// `None` for either codec means the probe reported none, and is treated as unsafe rather than
/// absent: a video stream that could not be identified is not one to assume is h264. That is the
/// conservative direction — the cost of being wrong is a re-encode that was not needed, against
/// silent playback failure the other way.
pub fn choose_tier(
    video_codec: Option<&str>,
    audio_codec: Option<&str>,
    hw_accel: HwAccelMode,
) -> TranscodeTier {
    let video_ok = video_codec
        .map(|c| BROWSER_SAFE_VIDEO.contains(&c.to_ascii_lowercase().as_str()))
        .unwrap_or(false);
    let audio_ok = audio_codec
        .map(|c| BROWSER_SAFE_AUDIO.contains(&c.to_ascii_lowercase().as_str()))
        .unwrap_or(false);

    match (video_ok, audio_ok) {
        (true, true) => TranscodeTier::Remux,
        (true, false) => TranscodeTier::AudioTranscode,
        (false, _) if hw_accel == HwAccelMode::Software => TranscodeTier::FullSoftware,
        (false, _) => TranscodeTier::FullVaapi,
    }
}

/// The tier for a transcode with a height ceiling.
///
/// Always one that re-encodes: the copy tiers pass the video through untouched, so they cannot
/// make it smaller.
pub fn capped_tier(hw_accel: HwAccelMode) -> TranscodeTier {
    match hw_accel {
        HwAccelMode::Software => TranscodeTier::FullSoftware,
        HwAccelMode::Auto => TranscodeTier::FullVaapi,
    }
}

/// The tier for a player that shows the picture as stored (the `v` variant).
pub fn keep_video_tier(video_codec: Option<&str>, audio_codec: Option<&str>) -> TranscodeTier {
    let is = |codec: Option<&str>, names: &[&str]| {
        codec.is_some_and(|c| names.iter().any(|n| c.eq_ignore_ascii_case(n)))
    };
    TranscodeTier::KeepVideo {
        copy_audio: is(audio_codec, &["aac"]),
        hevc: is(video_codec, &["hevc", "h265"]),
    }
}

/// Target, peak and buffer bitrates for a height ceiling, sized for a phone's connection.
fn bitrate_for_height(height: u32) -> (&'static str, &'static str, &'static str) {
    match height {
        0..=360 => ("800k", "1000k", "2000k"),
        361..=480 => ("1400k", "1700k", "3400k"),
        481..=720 => ("2800k", "3400k", "6800k"),
        _ => ("5000k", "6000k", "12000k"),
    }
}

/// Scale down to `height` lines, keeping the shape. h264 needs an even width; `-2` alone does not
/// give one here (1080p to 480 came out 853 wide, and libx264 refuses that), so it is forced.
fn scale_filter(height: u32) -> String {
    format!("scale=-2:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2")
}

/// The parts of the ffmpeg command line that come from configuration rather than from the file.
///
/// Passed in rather than read from the environment here so the argument builder stays pure and the
/// whole command line is checkable in a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegConfig {
    /// The VAAPI render node, opened only by [`TranscodeTier::FullVaapi`].
    pub vaapi_device: PathBuf,
    /// Seconds per HLS segment.
    pub hls_time: u32,
}

impl Default for FfmpegConfig {
    fn default() -> Self {
        Self {
            vaapi_device: PathBuf::from("/dev/dri/renderD128"),
            hls_time: 4,
        }
    }
}

/// What to transcode, and from where.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscodeRequest<'a> {
    pub input_path: &'a Path,
    pub cache_dir: &'a Path,
    pub tier: TranscodeTier,
    /// The HLS segment number to start numbering from, so a restart continues the manifest.
    pub start_num: u32,
    /// The audio stream to map, as a position among audio streams — `-map 0:a:<n>`.
    pub audio_idx: usize,
    /// The tallest the output may be. Only the tiers that re-encode video can honour it.
    pub max_height: Option<u32>,
    /// Where to seek to before encoding, for a restart from a non-zero position.
    pub seek_sec: Option<f64>,
}

/// Build the ffmpeg argument vector for one transcode.
///
/// Two orderings here are load-order requirements of ffmpeg itself rather than style:
/// `-vaapi_device` has to precede `-i` so the render node is opened while the decoder context is
/// being built, and `-ss` before `-i` is the fast keyframe-aligned input seek rather than the slow
/// output seek that decodes everything up to the target and throws it away.
pub fn build_args(req: &TranscodeRequest<'_>, cfg: &FfmpegConfig) -> Vec<String> {
    let fmp4 = matches!(req.tier, TranscodeTier::KeepVideo { .. });
    let seg_file = req
        .cache_dir
        .join(if fmp4 { "seg%05d.m4s" } else { "seg%05d.ts" });
    let manifest = req.cache_dir.join("master.m3u8");

    let mut args: Vec<String> = vec!["-y".into()];

    if req.tier == TranscodeTier::FullVaapi {
        args.push("-vaapi_device".into());
        args.push(cfg.vaapi_device.display().to_string());
    }

    if let Some(seek) = req.seek_sec {
        if seek > 0.0 {
            args.push("-ss".into());
            args.push(format_seek(seek));
        }
    }

    args.push("-i".into());
    args.push(req.input_path.display().to_string());

    // Exactly one video and one audio stream. The audio stream is the intended track chosen by
    // `codecs::select_audio_track`, so the AAC that comes out is the track whose compatibility was
    // checked — never a commentary or secondary-language one.
    args.extend(["-map".into(), "0:v:0".into()]);
    args.extend(["-map".into(), format!("0:a:{}", req.audio_idx)]);

    match req.tier {
        TranscodeTier::FullVaapi => {
            // Upload decoded frames to the render node, then encode. `format=nv12` fixes the input
            // pixel format before the upload, which hwupload will not do for you.
            // Scaling happens before it, in software, for drivers without scale_vaapi.
            let upload = "format=nv12,hwupload";
            let filter = match req.max_height {
                Some(h) => format!("{},{upload}", scale_filter(h)),
                None => upload.to_owned(),
            };
            args.extend(["-vf".into(), filter]);
            args.extend(["-c:v".into(), "h264_vaapi".into()]);
            if let Some(h) = req.max_height {
                let (rate, peak, buffer) = bitrate_for_height(h);
                args.extend(["-b:v".into(), rate.into()]);
                args.extend(["-maxrate".into(), peak.into()]);
                args.extend(["-bufsize".into(), buffer.into()]);
            }
        }
        TranscodeTier::FullSoftware => {
            // The same re-encode on the CPU. `veryfast` keeps an N100 near realtime at 1080p, and
            // the HLS muxer emits segments as they are produced, so falling behind shows up as
            // buffering rather than as a failure.
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "veryfast".into(),
                "-crf".into(),
                "23".into(),
                "-profile:v".into(),
                "high".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if let Some(h) = req.max_height {
                // `-crf` alone ignores the ceiling; these two are what bound the peak.
                let (_, peak, buffer) = bitrate_for_height(h);
                args.extend(["-vf".into(), scale_filter(h)]);
                args.extend(["-maxrate".into(), peak.into()]);
                args.extend(["-bufsize".into(), buffer.into()]);
            }
        }
        TranscodeTier::Remux | TranscodeTier::AudioTranscode => {
            args.extend(["-c:v".into(), "copy".into()]);
        }
        TranscodeTier::KeepVideo { hevc, .. } => {
            args.extend(["-c:v".into(), "copy".into()]);
            if hevc {
                // The tag browsers and TVs expect; ffmpeg's default, hev1, is refused by some.
                args.extend(["-tag:v".into(), "hvc1".into()]);
            }
        }
    }

    if matches!(
        req.tier,
        TranscodeTier::Remux
            | TranscodeTier::KeepVideo {
                copy_audio: true,
                ..
            }
    ) {
        args.extend(["-c:a".into(), "copy".into()]);
    } else {
        // `-ac 2` downmixes surround to stereo for maximum browser compatibility. Passing
        // multi-channel AAC through is a later change, gated on the player confirming support.
        args.extend([
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "192k".into(),
            "-ac".into(),
            "2".into(),
        ]);
    }

    if fmp4 {
        args.extend([
            "-hls_segment_type".into(),
            "fmp4".into(),
            "-hls_fmp4_init_filename".into(),
            "init.mp4".into(),
        ]);
    }
    args.extend([
        "-hls_time".into(),
        cfg.hls_time.to_string(),
        "-hls_list_size".into(),
        "0".into(),
        // Declare the playlist EVENT: it grows as the transcode appends segments and never drops
        // one. Without it the manifest has neither EXT-X-PLAYLIST-TYPE nor EXT-X-ENDLIST, which
        // RFC 8216 calls a live playlist, so hls.js starts at the live edge: minutes into the
        // episode once the transcode is well ahead. The old app's fix for "it jumped to a random
        // part of the episode"; the port had dropped it.
        "-hls_playlist_type".into(),
        "event".into(),
        "-start_number".into(),
        req.start_num.to_string(),
        "-hls_segment_filename".into(),
        seg_file.display().to_string(),
        "-f".into(),
        "hls".into(),
        manifest.display().to_string(),
    ]);

    args
}

/// Render a seek position the way `String(n)` does in the old app, so a whole number of seconds
/// is `12` rather than `12.0` and the two sides produce byte-identical command lines.
fn format_seek(seconds: f64) -> String {
    if seconds.fract() == 0.0 && seconds.abs() < 1e15 {
        format!("{}", seconds as i64)
    } else {
        format!("{seconds}")
    }
}

/// The directory one variant's segments go in: `a0`, `a0h720` with a height ceiling, or `a0v` with
/// the picture as stored.
///
/// Each audio track and each ceiling is a different encode, so none may share a directory.
pub fn variant_dir(audio_idx: usize, max_height: Option<u32>, keep_video: bool) -> String {
    match max_height {
        _ if keep_video => format!("a{audio_idx}v"),
        Some(h) => format!("a{audio_idx}h{h}"),
        None => format!("a{audio_idx}"),
    }
}

/// The cache directory for one variant of one file.
pub fn cache_dir(
    root: &Path,
    media_id: &str,
    audio_idx: usize,
    max_height: Option<u32>,
    keep_video: bool,
) -> PathBuf {
    root.join(media_id)
        .join(variant_dir(audio_idx, max_height, keep_video))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every codec combination the old app currently handles, as a table.
    ///
    /// The video column is what decides between copying and re-encoding, so it carries the codecs
    /// that actually turn up in a library — h264 under both of its ffprobe spellings, plus the
    /// ones that force a re-encode. The audio column carries the two that are safe in TS and the
    /// five that are not, including the four that a browser fails silently on.
    #[test]
    fn tier_table() {
        use HwAccelMode::{Auto, Software};
        use TranscodeTier::*;

        let cases: &[(Option<&str>, Option<&str>, HwAccelMode, TranscodeTier)] = &[
            // Both streams already work: copy them.
            (Some("h264"), Some("aac"), Auto, Remux),
            (Some("h264"), Some("mp3"), Auto, Remux),
            (Some("avc"), Some("aac"), Auto, Remux),
            // Codec names are compared case-insensitively; ffprobe is not consistent about case
            // across builds and a mismatch here would silently re-encode a file that did not need
            // it.
            (Some("H264"), Some("AAC"), Auto, Remux),
            (Some("AVC"), Some("Mp3"), Auto, Remux),
            // The hardware preference cannot change a tier that never reaches an encoder.
            (Some("h264"), Some("aac"), Software, Remux),
            // Video works, audio does not: keep the video, re-encode the audio.
            (Some("h264"), Some("ac3"), Auto, AudioTranscode),
            (Some("h264"), Some("eac3"), Auto, AudioTranscode),
            (Some("h264"), Some("dts"), Auto, AudioTranscode),
            (Some("h264"), Some("truehd"), Auto, AudioTranscode),
            // Safe for direct play out of the source container, but not inside HLS TS. This is
            // the pair the two audio sets exist to keep apart.
            (Some("h264"), Some("opus"), Auto, AudioTranscode),
            (Some("h264"), Some("flac"), Auto, AudioTranscode),
            (Some("h264"), Some("vorbis"), Auto, AudioTranscode),
            (Some("h264"), Some("aac"), Auto, Remux),
            (Some("h264"), Some("ac3"), Software, AudioTranscode),
            // Video does not work: re-encode it, wherever the preference says.
            (Some("hevc"), Some("aac"), Auto, FullVaapi),
            (Some("h265"), Some("aac"), Auto, FullVaapi),
            (Some("vp9"), Some("opus"), Auto, FullVaapi),
            (Some("av1"), Some("aac"), Auto, FullVaapi),
            (Some("mpeg4"), Some("mp3"), Auto, FullVaapi),
            (Some("mpeg2video"), Some("ac3"), Auto, FullVaapi),
            (Some("vc1"), Some("dts"), Auto, FullVaapi),
            (Some("hevc"), Some("aac"), Software, FullSoftware),
            (Some("av1"), Some("ac3"), Software, FullSoftware),
            // A probe that reported nothing is treated as unsafe, not as absent. Being wrong here
            // costs a re-encode nobody needed; being wrong the other way is silent failure.
            (None, Some("aac"), Auto, FullVaapi),
            (None, None, Auto, FullVaapi),
            (None, None, Software, FullSoftware),
            (Some("h264"), None, Auto, AudioTranscode),
        ];

        for (video, audio, hw, want) in cases {
            let got = choose_tier(*video, *audio, *hw);
            assert_eq!(
                got, *want,
                "video={video:?} audio={audio:?} hw={hw:?}: expected {want:?}, got {got:?}"
            );
        }
    }

    #[test]
    fn hw_accel_only_moves_the_video_re_encoding_tiers() {
        for (video, audio) in [("h264", "aac"), ("h264", "ac3")] {
            assert_eq!(
                choose_tier(Some(video), Some(audio), HwAccelMode::Auto),
                choose_tier(Some(video), Some(audio), HwAccelMode::Software),
                "{video}/{audio} copies the video stream, so the preference must not matter"
            );
        }
        assert_ne!(
            choose_tier(Some("hevc"), Some("aac"), HwAccelMode::Auto),
            choose_tier(Some("hevc"), Some("aac"), HwAccelMode::Software),
        );
    }

    #[test]
    fn only_the_full_tiers_re_encode_video() {
        assert!(!TranscodeTier::Remux.reencodes_video());
        assert!(!TranscodeTier::AudioTranscode.reencodes_video());
        assert!(TranscodeTier::FullVaapi.reencodes_video());
        assert!(TranscodeTier::FullSoftware.reencodes_video());
    }

    #[test]
    fn tier_names_match_the_typescript_union() {
        assert_eq!(TranscodeTier::Remux.as_str(), "remux");
        assert_eq!(TranscodeTier::AudioTranscode.as_str(), "audio_transcode");
        assert_eq!(TranscodeTier::FullVaapi.as_str(), "full_vaapi");
        assert_eq!(TranscodeTier::FullSoftware.as_str(), "full_software");
    }

    #[test]
    fn hw_accel_preference_defaults_to_auto_on_anything_unrecognised() {
        assert_eq!(
            HwAccelMode::from_str_or_auto("software"),
            HwAccelMode::Software
        );
        assert_eq!(
            HwAccelMode::from_str_or_auto(" software "),
            HwAccelMode::Software
        );
        assert_eq!(HwAccelMode::from_str_or_auto("auto"), HwAccelMode::Auto);
        assert_eq!(HwAccelMode::from_str_or_auto(""), HwAccelMode::Auto);
        assert_eq!(HwAccelMode::from_str_or_auto("Software"), HwAccelMode::Auto);
        assert_eq!(HwAccelMode::from_str_or_auto("gpu"), HwAccelMode::Auto);
    }

    fn req(tier: TranscodeTier) -> TranscodeRequest<'static> {
        TranscodeRequest {
            input_path: Path::new("/srv/media/movies/Film (2020)/Film.mkv"),
            cache_dir: Path::new("/tmp/transcode/abc/a0"),
            tier,
            start_num: 0,
            audio_idx: 0,
            max_height: None,
            seek_sec: None,
        }
    }

    /// Walk the argument vector and return what follows the first occurrence of `flag`.
    fn value_after(args: &[String], flag: &str) -> Option<String> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1).cloned())
    }

    #[test]
    fn remux_copies_both_streams() {
        let args = build_args(&req(TranscodeTier::Remux), &FfmpegConfig::default());
        assert_eq!(value_after(&args, "-c:v").as_deref(), Some("copy"));
        assert_eq!(value_after(&args, "-c:a").as_deref(), Some("copy"));
        assert!(!args.iter().any(|a| a == "-vaapi_device"));
    }

    #[test]
    fn audio_transcode_keeps_the_video_and_downmixes_to_stereo_aac() {
        let args = build_args(
            &req(TranscodeTier::AudioTranscode),
            &FfmpegConfig::default(),
        );
        assert_eq!(value_after(&args, "-c:v").as_deref(), Some("copy"));
        assert_eq!(value_after(&args, "-c:a").as_deref(), Some("aac"));
        assert_eq!(value_after(&args, "-b:a").as_deref(), Some("192k"));
        assert_eq!(value_after(&args, "-ac").as_deref(), Some("2"));
    }

    #[test]
    fn vaapi_opens_the_render_node_before_the_input() {
        let cfg = FfmpegConfig {
            vaapi_device: PathBuf::from("/dev/dri/renderD129"),
            ..FfmpegConfig::default()
        };
        let args = build_args(&req(TranscodeTier::FullVaapi), &cfg);

        let device = args
            .iter()
            .position(|a| a == "-vaapi_device")
            .expect("-vaapi_device");
        let input = args.iter().position(|a| a == "-i").expect("-i");
        // ffmpeg opens the render node while building the decoder context, so this is an ordering
        // requirement rather than a preference: after -i, the device is never opened.
        assert!(
            device < input,
            "-vaapi_device must precede -i, got {args:?}"
        );

        assert_eq!(
            value_after(&args, "-vaapi_device").as_deref(),
            Some("/dev/dri/renderD129")
        );
        assert_eq!(
            value_after(&args, "-vf").as_deref(),
            Some("format=nv12,hwupload")
        );
        assert_eq!(value_after(&args, "-c:v").as_deref(), Some("h264_vaapi"));
        assert_eq!(value_after(&args, "-c:a").as_deref(), Some("aac"));
    }

    #[test]
    fn software_re_encode_never_opens_the_render_node() {
        let args = build_args(&req(TranscodeTier::FullSoftware), &FfmpegConfig::default());
        assert!(!args.iter().any(|a| a == "-vaapi_device"));
        assert!(!args.iter().any(|a| a == "-vf"));
        assert_eq!(value_after(&args, "-c:v").as_deref(), Some("libx264"));
        assert_eq!(value_after(&args, "-preset").as_deref(), Some("veryfast"));
        assert_eq!(value_after(&args, "-crf").as_deref(), Some("23"));
        assert_eq!(value_after(&args, "-profile:v").as_deref(), Some("high"));
        assert_eq!(value_after(&args, "-pix_fmt").as_deref(), Some("yuv420p"));
    }

    #[test]
    fn the_mapped_audio_track_is_the_one_asked_for() {
        let mut r = req(TranscodeTier::Remux);
        r.audio_idx = 3;
        let args = build_args(&r, &FfmpegConfig::default());
        assert!(args.windows(2).any(|w| w[0] == "-map" && w[1] == "0:v:0"));
        assert!(args.windows(2).any(|w| w[0] == "-map" && w[1] == "0:a:3"));
    }

    #[test]
    fn seeking_is_an_input_seek_and_only_when_there_is_somewhere_to_seek_to() {
        let cfg = FfmpegConfig::default();

        let mut r = req(TranscodeTier::Remux);
        r.seek_sec = Some(90.0);
        let args = build_args(&r, &cfg);
        let ss = args.iter().position(|a| a == "-ss").expect("-ss");
        let input = args.iter().position(|a| a == "-i").expect("-i");
        // Before -i is the fast keyframe-aligned seek; after -i decodes everything up to the
        // target and discards it, which on a 4K remux is the difference between instant and a
        // minute of CPU.
        assert!(ss < input, "-ss must precede -i, got {args:?}");
        assert_eq!(value_after(&args, "-ss").as_deref(), Some("90"));

        for none_of_these in [None, Some(0.0), Some(-5.0)] {
            let mut r = req(TranscodeTier::Remux);
            r.seek_sec = none_of_these;
            let args = build_args(&r, &cfg);
            assert!(
                !args.iter().any(|a| a == "-ss"),
                "seek {none_of_these:?} should add no -ss"
            );
        }

        let mut r = req(TranscodeTier::Remux);
        r.seek_sec = Some(12.5);
        assert_eq!(
            value_after(&build_args(&r, &cfg), "-ss").as_deref(),
            Some("12.5"),
            "a fractional position keeps its fraction"
        );
    }

    #[test]
    fn vaapi_device_comes_before_the_seek_as_well() {
        let mut r = req(TranscodeTier::FullVaapi);
        r.seek_sec = Some(30.0);
        let args = build_args(&r, &FfmpegConfig::default());
        let device = args.iter().position(|a| a == "-vaapi_device").unwrap();
        let ss = args.iter().position(|a| a == "-ss").unwrap();
        assert!(device < ss, "got {args:?}");
    }

    #[test]
    fn the_hls_muxer_writes_the_manifest_and_segments_into_the_cache_directory() {
        let cfg = FfmpegConfig {
            hls_time: 6,
            ..FfmpegConfig::default()
        };
        let mut r = req(TranscodeTier::Remux);
        r.start_num = 42;
        let args = build_args(&r, &cfg);

        assert_eq!(value_after(&args, "-hls_time").as_deref(), Some("6"));
        // An unbounded playlist: every segment produced stays listed, which is what lets a client
        // seek backwards into a transcode that is still running.
        assert_eq!(value_after(&args, "-hls_list_size").as_deref(), Some("0"));
        // EVENT, not live: a player starts at the beginning, not at whatever the transcode reached.
        assert_eq!(
            value_after(&args, "-hls_playlist_type").as_deref(),
            Some("event")
        );
        assert_eq!(value_after(&args, "-start_number").as_deref(), Some("42"));
        assert_eq!(
            value_after(&args, "-hls_segment_filename").as_deref(),
            Some("/tmp/transcode/abc/a0/seg%05d.ts")
        );
        assert_eq!(value_after(&args, "-f").as_deref(), Some("hls"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("/tmp/transcode/abc/a0/master.m3u8")
        );
    }

    #[test]
    fn every_tier_maps_one_video_one_audio_and_ends_at_the_manifest() {
        for tier in [
            TranscodeTier::Remux,
            TranscodeTier::AudioTranscode,
            TranscodeTier::FullVaapi,
            TranscodeTier::FullSoftware,
        ] {
            let args = build_args(&req(tier), &FfmpegConfig::default());
            assert_eq!(args.first().map(String::as_str), Some("-y"), "{tier:?}");
            assert_eq!(args.iter().filter(|a| *a == "-map").count(), 2, "{tier:?}");
            assert_eq!(args.iter().filter(|a| *a == "-c:v").count(), 1, "{tier:?}");
            assert_eq!(args.iter().filter(|a| *a == "-c:a").count(), 1, "{tier:?}");
            assert!(args.last().unwrap().ends_with("master.m3u8"), "{tier:?}");
        }
    }

    #[test]
    fn each_variant_gets_its_own_cache_directory() {
        let root = Path::new("/tmp/transcode");
        let dir = |audio, height| cache_dir(root, "abc123", audio, height, false);
        assert_eq!(dir(0, None), Path::new("/tmp/transcode/abc123/a0"));
        assert_eq!(dir(2, None), Path::new("/tmp/transcode/abc123/a2"));
        assert_eq!(dir(0, Some(720)), Path::new("/tmp/transcode/abc123/a0h720"));
    }

    #[test]
    fn a_height_ceiling_scales_and_bounds_the_bitrate() {
        let mut r = req(capped_tier(HwAccelMode::Auto));
        r.max_height = Some(720);
        let args = build_args(&r, &FfmpegConfig::default());
        assert_eq!(
            value_after(&args, "-vf").as_deref(),
            Some("scale=-2:720:force_original_aspect_ratio=decrease:force_divisible_by=2,format=nv12,hwupload")
        );
        assert_eq!(value_after(&args, "-b:v").as_deref(), Some("2800k"));
        assert_eq!(value_after(&args, "-maxrate").as_deref(), Some("3400k"));
        assert_eq!(value_after(&args, "-bufsize").as_deref(), Some("6800k"));

        let mut r = req(capped_tier(HwAccelMode::Software));
        r.max_height = Some(360);
        let args = build_args(&r, &FfmpegConfig::default());
        assert_eq!(value_after(&args, "-c:v").as_deref(), Some("libx264"));
        assert_eq!(
            value_after(&args, "-vf").as_deref(),
            Some("scale=-2:360:force_original_aspect_ratio=decrease:force_divisible_by=2")
        );
        assert_eq!(value_after(&args, "-maxrate").as_deref(), Some("1000k"));
        assert_eq!(value_after(&args, "-b:v"), None);
    }

    #[test]
    fn keeping_the_picture_only_touches_the_sound() {
        let args = |video, audio| {
            build_args(
                &TranscodeRequest {
                    input_path: Path::new("/m/a.mkv"),
                    cache_dir: Path::new("/c"),
                    tier: keep_video_tier(Some(video), Some(audio)),
                    start_num: 0,
                    audio_idx: 1,
                    max_height: None,
                    seek_sec: None,
                },
                &FfmpegConfig::default(),
            )
            .join(" ")
        };
        let dts = args("hevc", "dts");
        assert!(
            dts.contains("-map 0:a:1 -c:v copy -tag:v hvc1 -c:a aac"),
            "{dts}"
        );
        assert!(dts.contains("-hls_segment_type fmp4") && dts.contains("/c/seg%05d.m4s"));
        let aac = args("av1", "aac");
        assert!(
            aac.contains("-c:v copy -c:a copy") && !aac.contains("hvc1"),
            "{aac}"
        );
        assert_eq!(variant_dir(1, None, true), "a1v");
    }
}
