//! Subtitles: converting them to what a `<track>` element will render, and pulling the embedded
//! ones out of the media file.
//!
//! Phase 3.4's extraction half. Ported from `app/src/lib/subtitle/vtt.ts` and
//! `extractSubtitleToVtt` in `app/src/lib/media-server/transcode.ts`.
//!
//! There are two kinds and they come from different places. **Embedded** subtitles are streams
//! inside the MKV; a plain `<video>` element does not render them on direct play, so each one is
//! extracted here and attached as its own track. **External** ones are files the OpenSubtitles
//! downloader wrote beside the media, saved as SRT, and converted on the way out.
//!
//! Image-based codecs are neither: PGS, VOBSUB and DVB subtitles are pictures, and turning them
//! into text would mean OCR or burning them into the video. [`crate::codecs::is_image_subtitle_codec`]
//! is what keeps them from reaching the extractor.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{Mutex, Semaphore};

use crate::segments::MediaId;

/// How many extractions may run at once.
///
/// Extraction is short but it is still an ffmpeg process, and a player attaching six tracks asks
/// for all of them at once on a cold cache. Two keeps that from competing with the transcode that
/// is probably running at the same time.
const MAX_CONCURRENT_EXTRACTIONS: usize = 2;

// ---------------------------------------------------------------------------
// SRT to WebVTT
// ---------------------------------------------------------------------------

/// Convert SubRip to WebVTT.
///
/// The two formats differ in exactly two ways for the content this sees: WebVTT needs a `WEBVTT`
/// header line, and it separates milliseconds with a `.` where SubRip uses a `,`. Cue text is
/// passed through untouched, which is right for plain SubRip and is why SSA/ASS override tags
/// survive as literal text rather than being interpreted — the same thing the old app does.
///
/// Line endings are normalised first, because a file written on Windows otherwise keeps its `\r`
/// inside the cue and some players render it.
pub fn srt_to_vtt(srt: &str) -> String {
    let normalised = srt.trim().replace("\r\n", "\n").replace('\r', "\n");
    let body = rewrite_timestamps(&normalised);
    format!("WEBVTT\n\n{body}\n")
}

/// Replace the millisecond comma in `HH:MM:SS,mmm` with a dot.
///
/// Written out rather than done with a regex because the pattern is fixed-width, so the scan costs
/// the same either way and this needs no dependency. It works on bytes and copies through `str`
/// slices, which is safe for any input: a multi-byte character's bytes are all `>= 0x80`, so none
/// of them can be the ASCII comma or digits matched here, and every slice boundary lands where a
/// match was found.
///
/// Digits are ASCII on purpose. The JavaScript this came from used `\d` with no unicode flag, so
/// it only ever matched `[0-9]`, and a timestamp is ASCII regardless.
fn rewrite_timestamps(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied_to = 0;

    for i in 8..bytes.len().saturating_sub(3) {
        if bytes[i] == b','
            && is_hms(&bytes[i - 8..i])
            && bytes[i + 1..i + 4].iter().all(u8::is_ascii_digit)
        {
            out.push_str(&text[copied_to..i]);
            out.push('.');
            copied_to = i + 1;
        }
    }
    out.push_str(&text[copied_to..]);
    out
}

/// Whether these eight bytes are `HH:MM:SS`.
fn is_hms(window: &[u8]) -> bool {
    window.len() == 8
        && window[0].is_ascii_digit()
        && window[1].is_ascii_digit()
        && window[2] == b':'
        && window[3].is_ascii_digit()
        && window[4].is_ascii_digit()
        && window[5] == b':'
        && window[6].is_ascii_digit()
        && window[7].is_ascii_digit()
}

/// The text of a subtitle file, whatever encoding it is in.
///
/// Many are Latin-1 or carry a byte-order mark. A byte that is not UTF-8 becomes a replacement
/// character, as in the reference, so one accented letter does not cost the whole track, and the
/// mark is dropped because it would hide a `WEBVTT` header behind it.
pub fn decode(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

/// Whether the file is already WebVTT and needs no conversion.
pub fn is_already_vtt(raw: &str) -> bool {
    raw.trim_start().starts_with("WEBVTT")
}

/// Serve a subtitle file's contents as WebVTT, converting only if it is not already.
pub fn as_vtt(raw: &str) -> String {
    if is_already_vtt(raw) {
        raw.to_string()
    } else {
        srt_to_vtt(raw)
    }
}

// ---------------------------------------------------------------------------
// Extracting an embedded stream
// ---------------------------------------------------------------------------

/// Why an embedded subtitle could not be extracted.
#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("could not create the subtitle cache at {path}: {source}")]
    Cache {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("could not run ffmpeg: {source}")]
    Spawn { source: std::io::Error },
    #[error("ffmpeg could not extract stream {index} (code {code}): {stderr}")]
    Failed {
        index: i64,
        code: i32,
        stderr: String,
    },
    #[error("could not read the extracted subtitle at {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Pulls text subtitle streams out of media files and keeps the results.
#[derive(Debug)]
pub struct SubtitleExtractor {
    ffmpeg_bin: PathBuf,
    /// The `.subs` directory under the transcode cache.
    ///
    /// A dot-directory on purpose: [`crate::session::evict_lru`] skips those, and extracted
    /// WebVTT is tiny and cheap to regenerate — evicting it would churn the cache to reclaim
    /// kilobytes while a segment directory next to it holds gigabytes.
    cache_root: PathBuf,
    slots: Semaphore,
    /// One lock per track, so two callers asking for the same one do not both run ffmpeg.
    ///
    /// The concurrency cap alone does not do this. Re-checking the cache inside a slot only helps
    /// against a caller that *waited* for the slot; two callers holding the two slots at once both
    /// miss and both extract. The old app has the same shape and the same hole.
    inflight: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
}

impl SubtitleExtractor {
    pub fn new(ffmpeg_bin: impl Into<PathBuf>, transcode_cache: &Path) -> Self {
        Self {
            ffmpeg_bin: ffmpeg_bin.into(),
            cache_root: transcode_cache.join(".subs"),
            slots: Semaphore::new(MAX_CONCURRENT_EXTRACTIONS),
            inflight: Mutex::new(HashMap::new()),
        }
    }

    /// Where a given stream's WebVTT lives.
    ///
    /// The media id is a [`MediaId`] and the index is a number, so this cannot be pointed
    /// anywhere but at one file inside the cache — the same property [`crate::segments`] relies on.
    pub fn cached_path(&self, media_id: &MediaId, absolute_index: i64) -> PathBuf {
        self.cache_root
            .join(media_id.as_str())
            .join(format!("{absolute_index}.vtt"))
    }

    /// Extract one embedded text subtitle stream and return its WebVTT.
    ///
    /// `absolute_index` is the ffprobe stream index, not the position among subtitles, because
    /// that is what `-map 0:<n>` takes and it is what the player was given. The caller is
    /// responsible for having rejected image-based codecs first — ffmpeg would fail on them, but
    /// with an error about the encoder rather than about the thing that is actually wrong.
    pub async fn extract(
        &self,
        media_id: &MediaId,
        file_path: &Path,
        absolute_index: i64,
    ) -> Result<String, ExtractError> {
        let out = self.cached_path(media_id, absolute_index);
        if let Ok(cached) = tokio::fs::read_to_string(&out).await {
            return Ok(cached);
        }

        // Held for the whole extraction, so everyone else asking for this track waits and then
        // finds it in the cache. Taken before the concurrency permit: this one is about not doing
        // the work twice, that one is about how much work runs at once.
        let track_lock = self.track_lock(&out).await;
        let result = {
            let _held = track_lock.lock().await;

            if let Ok(cached) = tokio::fs::read_to_string(&out).await {
                Ok(cached)
            } else {
                self.run_ffmpeg(file_path, absolute_index, &out).await
            }
        };

        self.release_track_lock(&out, track_lock).await;
        result
    }

    /// The lock for one track, creating it if this is the first caller.
    async fn track_lock(&self, out: &Path) -> Arc<Mutex<()>> {
        let mut inflight = self.inflight.lock().await;
        Arc::clone(
            inflight
                .entry(out.to_path_buf())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Drop the lock entry once nobody else is waiting on it.
    ///
    /// Two references means the map's and this caller's, so there is no other waiter and the entry
    /// would otherwise sit there for the life of the process — one per subtitle track anyone ever
    /// played.
    async fn release_track_lock(&self, out: &Path, lock: Arc<Mutex<()>>) {
        let mut inflight = self.inflight.lock().await;
        if Arc::strong_count(&lock) <= 2 {
            inflight.remove(out);
        }
    }

    /// The extraction itself, once this caller is the one that gets to do it.
    async fn run_ffmpeg(
        &self,
        file_path: &Path,
        absolute_index: i64,
        out: &Path,
    ) -> Result<String, ExtractError> {
        let _permit = self
            .slots
            .acquire()
            .await
            .expect("the semaphore is never closed");

        let dir = out.parent().expect("cached_path always has a parent");
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|source| ExtractError::Cache {
                path: dir.to_path_buf(),
                source,
            })?;

        // Written beside the cache file and moved into place only once complete: anyone reading
        // the cache while ffmpeg is still writing would otherwise get half a track (often just the
        // WEBVTT header, which a player takes as a track with no lines).
        let part = out.with_extension("vtt.part");
        let output = tokio::process::Command::new(&self.ffmpeg_bin)
            .arg("-y")
            .arg("-i")
            .arg(file_path)
            .args(["-map", &format!("0:{absolute_index}")])
            .args(["-c:s", "webvtt", "-f", "webvtt"])
            .arg(&part)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|source| ExtractError::Spawn { source })?;

        if !output.status.success() {
            // ffmpeg leaves a truncated file behind on failure, and a truncated file is a cache
            // hit next time round. Remove it rather than serving half a track forever.
            let _ = tokio::fs::remove_file(&part).await;
            return Err(ExtractError::Failed {
                index: absolute_index,
                code: output.status.code().unwrap_or(-1),
                stderr: tail(&String::from_utf8_lossy(&output.stderr), 600),
            });
        }

        if let Err(source) = tokio::fs::rename(&part, out).await {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(ExtractError::Read {
                path: out.to_path_buf(),
                source,
            });
        }
        match tokio::fs::read_to_string(out).await {
            Ok(vtt) => Ok(vtt),
            Err(source) => {
                // Exit zero with nothing written happens on a stream that holds no cues.
                let _ = tokio::fs::remove_file(out).await;
                Err(ExtractError::Read {
                    path: out.to_path_buf(),
                    source,
                })
            }
        }
    }
}

/// The last `n` characters, on a character boundary.
fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars()
        .skip(count.saturating_sub(n))
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRT: &str = "1\n00:00:01,000 --> 00:00:04,500\nHello there.\n\n2\n00:01:02,250 --> 00:01:05,000\nGeneral Kenobi.\n";

    #[test]
    fn a_subrip_file_becomes_a_playable_webvtt_one() {
        let vtt = srt_to_vtt(SRT);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:04.500"));
        assert!(vtt.contains("00:01:02.250 --> 00:01:05.000"));
        // Cue text is untouched.
        assert!(vtt.contains("General Kenobi."));
        assert!(!vtt.contains(','), "a millisecond comma survived: {vtt}");
    }

    #[test]
    fn only_the_millisecond_comma_is_touched() {
        let srt = "1\n00:00:01,000 --> 00:00:04,000\nWell, hello, there.\nUp to 1,000 of them.\n";
        let vtt = srt_to_vtt(srt);
        // A comma in dialogue is not a timestamp, and neither is a thousands separator: the
        // pattern only matches one that sits between HH:MM:SS and three digits.
        assert!(vtt.contains("Well, hello, there."));
        assert!(vtt.contains("Up to 1,000 of them."));
        assert!(vtt.contains("00:00:01.000 --> 00:00:04.000"));
    }

    #[test]
    fn windows_line_endings_do_not_survive_into_the_cue() {
        let vtt = srt_to_vtt("1\r\n00:00:01,000 --> 00:00:02,000\r\nA line.\r\n");
        assert!(!vtt.contains('\r'), "a carriage return survived: {vtt:?}");
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.000"));
    }

    #[test]
    fn a_file_that_is_not_ascii_converts_without_being_mangled() {
        // Most of what gets downloaded is not ASCII, and a byte-wise rewrite would corrupt it.
        let srt = "1\n00:00:01,000 --> 00:00:02,000\nコンニチハ — «Привки», ¿qué tal?\n";
        let vtt = srt_to_vtt(srt);
        assert!(vtt.contains("コンニチハ — «Привки», ¿qué tal?"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.000"));
    }

    #[test]
    fn a_file_that_is_already_webvtt_is_passed_through() {
        let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nAlready fine.\n";
        assert!(is_already_vtt(vtt));
        assert_eq!(as_vtt(vtt), vtt);
        // Leading whitespace is not a reason to convert a file that is already right.
        assert!(is_already_vtt("\n\n  WEBVTT\n"));
    }

    #[test]
    fn something_that_is_not_webvtt_is_converted() {
        assert!(!is_already_vtt(SRT));
        assert!(as_vtt(SRT).starts_with("WEBVTT"));
    }

    #[test]
    fn an_empty_file_still_produces_a_valid_header() {
        // A player given a track with no header shows an error; given an empty one it shows
        // nothing, which is the better of the two.
        assert_eq!(srt_to_vtt(""), "WEBVTT\n\n\n");
    }

    #[test]
    fn a_timestamp_at_the_very_end_is_not_read_past() {
        // The scan looks three bytes ahead, so a truncated file is where an index would run off.
        for truncated in ["00:00:01,", "00:00:01,0", "00:00:01,00", "00:00:01,000"] {
            let _ = srt_to_vtt(truncated);
        }
        assert_eq!(srt_to_vtt("00:00:01,000"), "WEBVTT\n\n00:00:01.000\n");
        assert_eq!(srt_to_vtt("00:00:01,00"), "WEBVTT\n\n00:00:01,00\n");
    }

    // -----------------------------------------------------------------------
    // Extraction
    // -----------------------------------------------------------------------

    /// A stand-in for ffmpeg. The output path is its last argument, which is where the real one
    /// writes too.
    ///
    /// The retry is for ETXTBSY: another test thread forking while this file was open for writing
    /// leaves that child holding the descriptor through our exec. A fixture race, not something
    /// the code under test has to handle — the real ffmpeg is installed and never written here.
    fn fake_ffmpeg(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("ffmpeg");
        std::fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$1\" = --warmup ] && exit 0\nfor out; do :; done\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        wait_until_executable(&path);
        path
    }

    /// Block until the freshly written script can be exec'd. See [`fake_ffmpeg`].
    fn wait_until_executable(path: &Path) {
        for _ in 0..200 {
            match std::process::Command::new(path).arg("--warmup").status() {
                Ok(_) => return,
                // ETXTBSY
                Err(err) if err.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(err) => panic!("fixture script {}: {err}", path.display()),
            }
        }
        panic!("fixture script {} never became executable", path.display());
    }

    fn media_id() -> MediaId {
        MediaId::parse("002aa79ac574af98c87650d03cc22047").unwrap()
    }

    #[tokio::test]
    async fn an_extracted_track_comes_back_as_webvtt() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(
            tmp.path(),
            r#"printf 'WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHi.\n' > "$out""#,
        );
        let ex = SubtitleExtractor::new(bin, tmp.path());

        let vtt = ex
            .extract(&media_id(), Path::new("/m/f.mkv"), 3)
            .await
            .unwrap();
        assert!(vtt.starts_with("WEBVTT"));
        assert!(ex.cached_path(&media_id(), 3).exists());
    }

    #[tokio::test]
    async fn the_same_track_is_only_extracted_once() {
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path().join("runs");
        let bin = fake_ffmpeg(
            tmp.path(),
            &format!(
                "echo x >> {}\nprintf 'WEBVTT\\n' > \"$out\"",
                runs.display()
            ),
        );
        let ex = std::sync::Arc::new(SubtitleExtractor::new(bin, tmp.path()));

        // A player attaching several tracks asks for them all at once on a cold cache, so the
        // second caller has to find the first one's work rather than redo it.
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let ex = std::sync::Arc::clone(&ex);
            set.spawn(async move { ex.extract(&media_id(), Path::new("/m/f.mkv"), 3).await });
        }
        while let Some(res) = set.join_next().await {
            res.unwrap().expect("every caller gets the track");
        }

        let count = std::fs::read_to_string(&runs)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(count, 1, "ffmpeg ran {count} times for one track");
    }

    #[tokio::test]
    async fn different_tracks_of_the_same_file_do_not_collide() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), r#"printf 'WEBVTT\n%s\n' "$out" > "$out""#);
        let ex = SubtitleExtractor::new(bin, tmp.path());

        let three = ex
            .extract(&media_id(), Path::new("/m/f.mkv"), 3)
            .await
            .unwrap();
        let four = ex
            .extract(&media_id(), Path::new("/m/f.mkv"), 4)
            .await
            .unwrap();
        assert_ne!(three, four);
        assert_ne!(
            ex.cached_path(&media_id(), 3),
            ex.cached_path(&media_id(), 4)
        );
    }

    #[tokio::test]
    async fn a_failed_extraction_leaves_nothing_behind_to_serve_next_time() {
        let tmp = tempfile::tempdir().unwrap();
        // ffmpeg writes a truncated file and then fails, which is what it does on a stream it
        // cannot decode. A truncated file left in place is a cache hit forever after.
        let bin = fake_ffmpeg(
            tmp.path(),
            r#"printf 'WEBV' > "$out"
echo 'Decoder not found' >&2
exit 1"#,
        );
        let ex = SubtitleExtractor::new(bin, tmp.path());

        let err = ex
            .extract(&media_id(), Path::new("/m/f.mkv"), 3)
            .await
            .unwrap_err();
        match err {
            ExtractError::Failed {
                index,
                code,
                ref stderr,
            } => {
                assert_eq!((index, code), (3, 1));
                assert!(stderr.contains("Decoder not found"), "{stderr}");
            }
            other => panic!("got {other:?}"),
        }
        assert!(
            !ex.cached_path(&media_id(), 3).exists(),
            "a partial file was left cached"
        );
    }

    #[tokio::test]
    async fn a_stream_with_no_cues_is_an_error_rather_than_an_empty_track() {
        let tmp = tempfile::tempdir().unwrap();
        // Exit zero having written nothing, which is what happens on a stream that holds no cues.
        let bin = fake_ffmpeg(tmp.path(), "exit 0");
        let ex = SubtitleExtractor::new(bin, tmp.path());

        let err = ex
            .extract(&media_id(), Path::new("/m/f.mkv"), 3)
            .await
            .unwrap_err();
        assert!(matches!(err, ExtractError::Read { .. }), "got {err:?}");
    }

    #[test]
    fn the_subtitle_cache_is_a_dot_directory_so_eviction_skips_it() {
        let ex = SubtitleExtractor::new("ffmpeg", Path::new("/tmp/transcode"));
        let path = ex.cached_path(&media_id(), 7);
        assert_eq!(
            path,
            Path::new("/tmp/transcode/.subs/002aa79ac574af98c87650d03cc22047/7.vtt")
        );
        // Extracted WebVTT is kilobytes next to gigabytes of segments, and regenerating it costs
        // one short ffmpeg run, so evicting it would be churn for nothing.
        assert!(path.components().any(|c| c.as_os_str() == ".subs"));
    }
}
