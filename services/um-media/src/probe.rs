//! Reading a file's streams, and not reading them again straight away.
//!
//! Ported from `app/src/lib/media-server/probe.ts`. Split the way the rest of the phase is: the
//! JSON ffprobe prints is turned into a [`ProbeResult`] by a pure function, so every shape it can
//! produce is testable without ffprobe, and [`Prober`] is the thin part that runs the binary and
//! remembers the answer.
//!
//! The cache is not an optimisation that can be dropped. ffprobe was being re-run for every HLS
//! manifest request, every embedded-subtitle fetch and every load of the playback data, which on a
//! large MKV is hundreds of milliseconds each and happens several times over in one session. File
//! metadata cannot change for a given path and mtime, so that is the key, and a re-encode bumps
//! the mtime and gets a fresh answer on its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use tokio::sync::Mutex;

use crate::codecs::ProbeStream;

/// How long a probe is trusted.
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
/// How many files are remembered at once.
const CACHE_MAX: usize = 256;

/// Everything the playback layer needs to know about a file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProbeResult {
    pub duration_seconds: f64,
    pub width: i64,
    pub height: i64,
    /// `None` when there is no video stream, which is what makes the tier choice conservative.
    pub video_codec: Option<String>,
    /// The first audio stream's codec. The track that will actually be played is chosen by
    /// [`crate::codecs::select_audio_track`], which is not always this one.
    pub audio_codec: Option<String>,
    pub audio_channels: i64,
    pub bitrate: i64,
    pub file_size_bytes: u64,
    pub audio_streams: Vec<ProbeStream>,
    pub subtitle_streams: Vec<ProbeStream>,
}

// ---------------------------------------------------------------------------
// Parsing what ffprobe prints
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RawProbe {
    #[serde(default)]
    streams: Vec<RawStream>,
    #[serde(default)]
    format: RawFormat,
}

#[derive(Debug, Deserialize, Default)]
struct RawFormat {
    duration: Option<String>,
    bit_rate: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawStream {
    #[serde(default)]
    index: i64,
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    channels: Option<i64>,
    #[serde(default)]
    tags: HashMap<String, String>,
    #[serde(default)]
    disposition: HashMap<String, i64>,
}

impl RawStream {
    fn is(&self, kind: &str) -> bool {
        self.codec_type.as_deref() == Some(kind)
    }

    fn to_stream(&self) -> ProbeStream {
        let language = self
            .tags
            .get("language")
            .cloned()
            .unwrap_or_else(|| "und".into());
        ProbeStream {
            index: self.index,
            codec: self.codec_name.clone().unwrap_or_else(|| "unknown".into()),
            // A track with no title falls back to its language and then to its index, so the
            // player always has something to put in the menu rather than a blank row.
            title: self.tags.get("title").cloned().unwrap_or_else(|| {
                self.tags
                    .get("language")
                    .cloned()
                    .unwrap_or_else(|| format!("Track {}", self.index))
            }),
            language,
            channels: self.channels.unwrap_or(0),
            is_default: self.disposition.get("default").copied().unwrap_or(0) == 1,
            is_forced: self.disposition.get("forced").copied().unwrap_or(0) == 1,
        }
    }
}

/// Turn ffprobe's JSON into a [`ProbeResult`].
///
/// `file_size_bytes` comes from the caller because ffprobe's `format.size` disagrees with the
/// filesystem for some containers, and the caller has already stat'd the file to build the cache
/// key anyway.
///
/// Missing and malformed numbers become zero rather than an error. A file that ffprobe can open
/// but cannot fully describe should still play: the tier choice only needs the codec names, and a
/// duration of zero shows as an unknown runtime rather than as a failure to load.
pub fn parse_probe_json(
    json: &str,
    file_size_bytes: u64,
) -> Result<ProbeResult, serde_json::Error> {
    let raw: RawProbe = serde_json::from_str(json)?;

    let video = raw.streams.iter().find(|s| s.is("video"));
    let first_audio = raw.streams.iter().find(|s| s.is("audio"));

    Ok(ProbeResult {
        duration_seconds: raw
            .format
            .duration
            .as_deref()
            .and_then(|d| d.parse().ok())
            .unwrap_or(0.0),
        width: video.and_then(|v| v.width).unwrap_or(0),
        height: video.and_then(|v| v.height).unwrap_or(0),
        video_codec: video.and_then(|v| v.codec_name.clone()),
        audio_codec: first_audio.and_then(|a| a.codec_name.clone()),
        // Two is the safe assumption when the container does not say: it is what the transcoder
        // downmixes to anyway.
        audio_channels: first_audio.and_then(|a| a.channels).unwrap_or(2),
        bitrate: raw
            .format
            .bit_rate
            .as_deref()
            .and_then(|b| b.parse().ok())
            .unwrap_or(0),
        file_size_bytes,
        audio_streams: raw
            .streams
            .iter()
            .filter(|s| s.is("audio"))
            .map(RawStream::to_stream)
            .collect(),
        subtitle_streams: raw
            .streams
            .iter()
            .filter(|s| s.is("subtitle"))
            .map(RawStream::to_stream)
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// Running ffprobe
// ---------------------------------------------------------------------------

/// Why a file could not be probed.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("could not stat {path}: {source}")]
    Stat {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("could not run ffprobe on {path}: {source}")]
    Spawn {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("ffprobe failed on {path} (code {code}): {stderr}")]
    Failed {
        path: PathBuf,
        code: i32,
        stderr: String,
    },
    #[error("could not read ffprobe's output for {path}: {source}")]
    Malformed {
        path: PathBuf,
        source: serde_json::Error,
    },
}

#[derive(Debug, Clone)]
struct CacheEntry {
    result: ProbeResult,
    expires: Instant,
}

/// Runs ffprobe, and remembers what it said.
#[derive(Debug)]
pub struct Prober {
    bin: PathBuf,
    /// Insertion-ordered by construction: entries are only ever pushed on the end, so the front is
    /// the oldest and eviction does not need a timestamp.
    cache: Mutex<(HashMap<String, CacheEntry>, Vec<String>)>,
}

impl Prober {
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        Self {
            bin: bin.into(),
            cache: Mutex::new((HashMap::new(), Vec::new())),
        }
    }

    /// Probe a file, using the cached answer when there is a fresh one.
    pub async fn probe(&self, path: &Path) -> Result<ProbeResult, ProbeError> {
        // Stat first: the cache key has to reflect the current version of the file, and the size
        // is used in the result, so this is not an extra syscall.
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|source| ProbeError::Stat {
                path: path.to_path_buf(),
                source,
            })?;
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let key = format!("{}:{:?}", path.display(), mtime);

        if let Some(hit) = self.get(&key).await {
            return Ok(hit);
        }

        let output = tokio::process::Command::new(&self.bin)
            .args([
                "-v",
                "quiet",
                "-print_format",
                "json",
                "-show_streams",
                "-show_format",
            ])
            .arg(path)
            .output()
            .await
            .map_err(|source| ProbeError::Spawn {
                path: path.to_path_buf(),
                source,
            })?;

        if !output.status.success() {
            return Err(ProbeError::Failed {
                path: path.to_path_buf(),
                code: output.status.code().unwrap_or(-1),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        let result = parse_probe_json(&String::from_utf8_lossy(&output.stdout), meta.len())
            .map_err(|source| ProbeError::Malformed {
                path: path.to_path_buf(),
                source,
            })?;

        self.insert(key, result.clone()).await;
        Ok(result)
    }

    async fn get(&self, key: &str) -> Option<ProbeResult> {
        let mut guard = self.cache.lock().await;
        let (map, order) = &mut *guard;
        match map.get(key) {
            Some(entry) if entry.expires > Instant::now() => Some(entry.result.clone()),
            Some(_) => {
                map.remove(key);
                order.retain(|k| k != key);
                None
            }
            None => None,
        }
    }

    async fn insert(&self, key: String, result: ProbeResult) {
        let mut guard = self.cache.lock().await;
        let (map, order) = &mut *guard;
        if map.len() >= CACHE_MAX {
            if let Some(oldest) = order.first().cloned() {
                map.remove(&oldest);
                order.remove(0);
            }
        }
        if map
            .insert(
                key.clone(),
                CacheEntry {
                    result,
                    expires: Instant::now() + CACHE_TTL,
                },
            )
            .is_none()
        {
            order.push(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for ffprobe, waited on until it can be exec'd.
    ///
    /// The wait is for ETXTBSY: another test thread forking while this file was open for writing
    /// leaves that child holding the descriptor through our exec. A fixture race, not something
    /// the code under test has to handle — the real ffprobe is installed and never written here.
    fn fake_ffprobe(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$1\" = --warmup ] && exit 0\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..200 {
            match std::process::Command::new(&path).arg("--warmup").status() {
                Ok(_) => return path,
                // ETXTBSY
                Err(err) if err.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(err) => panic!("fixture script {name}: {err}"),
            }
        }
        panic!("fixture script {name} never became executable");
    }

    /// A remux with an English AAC default and a Japanese AC3 track, plus two subtitle tracks —
    /// the shape most of the library is.
    const TYPICAL: &str = r#"{
      "streams": [
        {"index":0,"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
         "disposition":{"default":1,"forced":0}},
        {"index":1,"codec_type":"audio","codec_name":"aac","channels":2,
         "tags":{"language":"eng","title":"English Stereo"},"disposition":{"default":1,"forced":0}},
        {"index":2,"codec_type":"audio","codec_name":"ac3","channels":6,
         "tags":{"language":"jpn"},"disposition":{"default":0,"forced":0}},
        {"index":3,"codec_type":"subtitle","codec_name":"subrip",
         "tags":{"language":"eng","title":"Full"},"disposition":{"default":1,"forced":0}},
        {"index":4,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle",
         "tags":{"language":"eng","title":"Signs"},"disposition":{"default":0,"forced":1}}
      ],
      "format": {"duration":"7245.6","bit_rate":"8000000","size":"7247232000"}
    }"#;

    #[test]
    fn a_typical_file_reads_the_way_the_player_needs_it() {
        let p = parse_probe_json(TYPICAL, 7_247_232_000).unwrap();

        assert_eq!(p.video_codec.as_deref(), Some("h264"));
        assert_eq!((p.width, p.height), (1920, 1080));
        assert_eq!(p.duration_seconds, 7245.6);
        assert_eq!(p.bitrate, 8_000_000);
        assert_eq!(p.file_size_bytes, 7_247_232_000);

        // audio_codec is the FIRST audio stream, which is not always the one that gets played.
        assert_eq!(p.audio_codec.as_deref(), Some("aac"));
        assert_eq!(p.audio_channels, 2);

        assert_eq!(p.audio_streams.len(), 2);
        assert_eq!(p.audio_streams[1].codec, "ac3");
        assert_eq!(p.audio_streams[1].channels, 6);
        assert!(p.audio_streams[0].is_default);

        assert_eq!(p.subtitle_streams.len(), 2);
        assert!(p.subtitle_streams[1].is_forced);
        // Absolute stream index, not the position in the subtitle list — the extractor maps on it.
        assert_eq!(p.subtitle_streams[0].index, 3);
    }

    #[test]
    fn the_probe_feeds_the_tier_choice_and_the_track_choice() {
        use crate::codecs::{is_audio_direct_playable, select_audio_track};
        use crate::transcode::{choose_tier, HwAccelMode, TranscodeTier};

        let p = parse_probe_json(TYPICAL, 0).unwrap();
        let (intended, rel) = select_audio_track(&p.audio_streams);
        assert_eq!(rel, 0);
        assert!(is_audio_direct_playable(Some(&intended.unwrap().codec)));
        assert_eq!(
            choose_tier(
                p.video_codec.as_deref(),
                p.audio_codec.as_deref(),
                HwAccelMode::Auto
            ),
            TranscodeTier::Remux
        );
    }

    #[test]
    fn a_track_with_no_title_still_gets_a_label() {
        let json = r#"{"streams":[
          {"index":1,"codec_type":"audio","codec_name":"aac","tags":{"language":"fre"}},
          {"index":2,"codec_type":"audio","codec_name":"aac"}
        ],"format":{}}"#;
        let p = parse_probe_json(json, 0).unwrap();
        // Language first, then the index. A blank row in the track menu is worse than either.
        assert_eq!(p.audio_streams[0].title, "fre");
        assert_eq!(p.audio_streams[1].title, "Track 2");
        // An untagged track is 'und' rather than empty, so language matching has something to
        // compare that is not accidentally equal to an unset preference.
        assert_eq!(p.audio_streams[1].language, "und");
    }

    #[test]
    fn a_file_ffprobe_can_only_half_describe_still_plays() {
        // No format block, no dispositions, no dimensions: everything falls back to a zero that
        // shows as an unknown runtime rather than a failure to load.
        let json = r#"{"streams":[{"index":0,"codec_type":"video","codec_name":"hevc"}]}"#;
        let p = parse_probe_json(json, 42).unwrap();
        assert_eq!(p.video_codec.as_deref(), Some("hevc"));
        assert_eq!(p.duration_seconds, 0.0);
        assert_eq!(p.bitrate, 0);
        assert_eq!((p.width, p.height), (0, 0));
        assert_eq!(p.file_size_bytes, 42);
        assert_eq!(p.audio_channels, 2);
        assert!(p.audio_codec.is_none());
    }

    #[test]
    fn numbers_ffprobe_prints_as_nonsense_do_not_fail_the_probe() {
        // 'N/A' is what ffprobe writes for a duration it cannot determine, which happens on a
        // stream that is still being written.
        let json = r#"{"streams":[],"format":{"duration":"N/A","bit_rate":"N/A"}}"#;
        let p = parse_probe_json(json, 0).unwrap();
        assert_eq!(p.duration_seconds, 0.0);
        assert_eq!(p.bitrate, 0);
    }

    #[test]
    fn an_audio_only_file_reports_no_video_codec() {
        let json = r#"{"streams":[
          {"index":0,"codec_type":"audio","codec_name":"flac","channels":2}
        ],"format":{"duration":"180.0"}}"#;
        let p = parse_probe_json(json, 0).unwrap();
        assert!(p.video_codec.is_none());
        // No video codec means the conservative tier, which is correct: there is nothing to copy.
        assert_eq!(
            crate::transcode::choose_tier(
                p.video_codec.as_deref(),
                p.audio_codec.as_deref(),
                crate::transcode::HwAccelMode::Auto
            ),
            crate::transcode::TranscodeTier::FullVaapi
        );
    }

    #[test]
    fn streams_of_kinds_nobody_asked_about_are_ignored() {
        // Attachments (embedded fonts) and cover art turn up in anime rips constantly, and
        // counting them as tracks would put fonts in the audio menu.
        let json = r#"{"streams":[
          {"index":0,"codec_type":"video","codec_name":"h264"},
          {"index":1,"codec_type":"audio","codec_name":"aac"},
          {"index":2,"codec_type":"attachment","codec_name":"ttf"},
          {"index":3,"codec_type":"data","codec_name":"bin_data"}
        ],"format":{}}"#;
        let p = parse_probe_json(json, 0).unwrap();
        assert_eq!(p.audio_streams.len(), 1);
        assert!(p.subtitle_streams.is_empty());
    }

    #[test]
    fn output_that_is_not_json_is_an_error_rather_than_an_empty_file() {
        assert!(parse_probe_json("not json at all", 0).is_err());
    }

    #[tokio::test]
    async fn a_file_that_is_not_there_fails_at_the_stat_without_running_ffprobe() {
        let prober = Prober::new("/definitely/not/ffprobe");
        let err = prober
            .probe(Path::new("/no/such/file.mkv"))
            .await
            .unwrap_err();
        assert!(matches!(err, ProbeError::Stat { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn ffprobe_output_is_cached_against_the_path_and_mtime() {
        let tmp = tempfile::tempdir().unwrap();

        // A stand-in that records each run, so a second probe hitting the binary is visible.
        let runs = tmp.path().join("runs");
        let bin = fake_ffprobe(
            tmp.path(),
            "ffprobe",
            &format!(
                "echo x >> {}\ncat <<'J'\n{{\"streams\":[{{\"index\":0,\"codec_type\":\"video\",\"codec_name\":\"h264\"}}],\"format\":{{}}}}\nJ",
                runs.display()
            ),
        );

        let media = tmp.path().join("film.mkv");
        std::fs::write(&media, b"not really a film").unwrap();

        let prober = Prober::new(&bin);
        for _ in 0..3 {
            let p = prober.probe(&media).await.expect("probe");
            assert_eq!(p.video_codec.as_deref(), Some("h264"));
            assert_eq!(p.file_size_bytes, 17);
        }

        let count = std::fs::read_to_string(&runs)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(count, 1, "ffprobe ran {count} times for one unchanged file");
    }

    #[tokio::test]
    async fn a_failing_ffprobe_is_an_error_and_is_not_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffprobe(
            tmp.path(),
            "ffprobe",
            "echo 'Invalid data found' >&2\nexit 1",
        );

        let media = tmp.path().join("broken.mkv");
        std::fs::write(&media, b"x").unwrap();

        let prober = Prober::new(&bin);
        let err = prober.probe(&media).await.unwrap_err();
        match err {
            ProbeError::Failed {
                code, ref stderr, ..
            } => {
                assert_eq!(code, 1);
                // ffprobe's own message is what says whether the file or the setup is wrong.
                assert!(stderr.contains("Invalid data"), "{stderr}");
            }
            other => panic!("got {other:?}"),
        }
    }
}
