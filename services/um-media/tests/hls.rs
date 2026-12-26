//! The HLS surface end to end: a real listener, a real throwaway database, and shell scripts
//! standing in for ffmpeg and ffprobe so none of this needs either binary present.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;
use um_db::testing::TestDb;
use um_media::probe::Prober;
use um_media::routes::{router, AppState};
use um_media::session::{TranscodeConfig, TranscodeRegistry};
use um_media::subtitles::SubtitleExtractor;

const MEDIA_ID: &str = "002aa79ac574af98c87650d03cc22047";

/// Two audio tracks, so an out-of-range request has somewhere to be sent back to, plus one text
/// subtitle and one image-based one.
const PROBE_JSON: &str = r#"{"streams":[
  {"index":0,"codec_type":"video","codec_name":"h264","width":1920,"height":1080},
  {"index":1,"codec_type":"audio","codec_name":"aac","channels":2,
   "tags":{"language":"eng"},"disposition":{"default":1}},
  {"index":2,"codec_type":"audio","codec_name":"ac3","channels":6,"tags":{"language":"jpn"}},
  {"index":3,"codec_type":"subtitle","codec_name":"subrip","tags":{"language":"eng"}},
  {"index":4,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle","tags":{"language":"eng"}}
],"format":{"duration":"120.0","bit_rate":"8000000"}}"#;

/// What the OpenSubtitles downloader writes: SubRip, with the comma millisecond separator a
/// `<track>` element will not accept.
const DOWNLOADED_SRT: &str = "1\n00:00:01,000 --> 00:00:04,500\nA downloaded line.\n";

/// Write an executable shell script and wait until it can actually be exec'd.
///
/// The wait is for ETXTBSY. Another test thread forking while this file was still open for writing
/// leaves that child holding the descriptor until its own exec completes, and our exec meanwhile
/// sees a writer. Purely a fixture race — the real ffmpeg and ffprobe are installed binaries that
/// nothing here writes — so it is waited out rather than worked around in the code under test.
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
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

struct Harness {
    base: String,
    cache: PathBuf,
    _db: TestDb,
    _tmp: TempDir,
}

impl Harness {
    async fn start() -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let db = TestDb::new().await.unwrap();

        let media = tmp.path().join("film.mkv");
        std::fs::write(&media, b"pretend this is a film").unwrap();

        sqlx::query(
            "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at) \
             VALUES (?, 'movie', ?, ?, ?, ?)",
        )
        .bind(MEDIA_ID)
        .bind("A Film")
        .bind(media.to_string_lossy().to_string())
        .bind(1_787_400_000_000i64)
        .bind(1_787_400_000_000i64)
        .execute(db.pool())
        .await
        .unwrap();

        // A stub with no file to play, which the library really does hold for series and seasons.
        sqlx::query(
            "INSERT INTO media_items (id, type, title, added_at, updated_at) \
             VALUES (?, 'series', ?, ?, ?)",
        )
        .bind("ffffffffffffffffffffffffffffffff")
        .bind("A Series")
        .bind(1_787_400_000_000i64)
        .bind(1_787_400_000_000i64)
        .execute(db.pool())
        .await
        .unwrap();

        // Two downloaded subtitles, ordered by (language, forced, hi) the way the player numbers
        // them, plus one whose file is gone — which is what a media move leaves behind.
        let srt = tmp.path().join("film.en.srt");
        std::fs::write(&srt, DOWNLOADED_SRT).unwrap();
        for (language, forced, path) in [
            ("en", 0, srt.to_string_lossy().to_string()),
            (
                "en",
                1,
                tmp.path().join("gone.srt").to_string_lossy().to_string(),
            ),
        ] {
            sqlx::query(
                "INSERT INTO subtitle_wants \
                 (media_item_id, title, media_path, language, forced, hi, status, subtitle_path, \
                  created_at, updated_at) \
                 VALUES (?, 'A Film', ?, ?, ?, 0, 'downloaded', ?, ?, ?)",
            )
            .bind(MEDIA_ID)
            .bind(media.to_string_lossy().to_string())
            .bind(language)
            .bind(forced)
            .bind(path)
            .bind(1_787_400_000_000i64)
            .bind(1_787_400_000_000i64)
            .execute(db.pool())
            .await
            .unwrap();
        }

        let ffprobe = script(
            tmp.path(),
            "ffprobe",
            &format!("cat <<'J'\n{PROBE_JSON}\nJ"),
        );
        // Writes the playlist and one segment, the way a real transcode would have after its first
        // few seconds, then keeps "encoding" so the session stays live.
        // One stand-in for both jobs ffmpeg does here, told apart by what it is asked to write:
        // a subtitle extraction ends in .vtt (.vtt.part while written), a transcode in .m3u8.
        let ffmpeg = script(
            tmp.path(),
            "ffmpeg",
            r#"for out; do :; done
case "$out" in
  *.vtt|*.vtt.part)
    printf '[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,An embedded line.\n' > "$out"
    ;;
  *)
    dir=$(dirname "$out")
    printf '#EXTM3U\n#EXTINF:4.0,\nseg00000.ts\n' > "$out"
    printf 'segment-bytes' > "$dir/seg00000.ts"
    sleep 5
    ;;
esac"#,
        );

        let cache = tmp.path().join("cache");
        let cfg = TranscodeConfig {
            ffmpeg_bin: ffmpeg,
            cache_root: cache.clone(),
            manifest_wait: Duration::from_secs(5),
            segment_wait: Duration::from_millis(300),
            poll_interval: Duration::from_millis(25),
            // The stand-in writes one segment and no more.
            head_start_segments: 0,
            ..TranscodeConfig::default()
        };

        let subtitles = SubtitleExtractor::new(cfg.ffmpeg_bin.clone(), &cfg.cache_root);
        let state = Arc::new(AppState {
            pool: db.pool().clone(),
            registry: TranscodeRegistry::new(cfg),
            prober: Prober::new(ffprobe),
            subtitles,
            jobs: None,
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router(state)).await.unwrap();
        });

        Harness {
            base: format!("http://{addr}"),
            cache,
            _db: db,
            _tmp: tmp,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    /// A client that reports redirects rather than following them.
    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }
}

#[tokio::test]
async fn a_manifest_request_starts_a_transcode_and_returns_the_playlist() {
    let h = Harness::start().await;
    let res = Harness::client()
        .get(h.url(&format!("/hls/{MEDIA_ID}/a0/master.m3u8")))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "application/x-mpegURL");
    // The playlist grows for the whole transcode, so a cached copy would pin the player to
    // however far the encode had reached when it was fetched.
    assert_eq!(res.headers()["cache-control"], "no-cache, no-store");
    assert!(res.text().await.unwrap().starts_with("#EXTM3U"));

    assert!(h
        .cache
        .join(MEDIA_ID)
        .join("a0")
        .join("master.m3u8")
        .exists());
}

#[tokio::test]
async fn a_url_with_no_audio_track_is_track_zero() {
    let h = Harness::start().await;
    let res = Harness::client()
        .get(h.url(&format!("/hls/{MEDIA_ID}/master.m3u8")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(h.cache.join(MEDIA_ID).join("a0").exists());
}

/// A finished segment never changes, so a scrub backwards should not fetch it again. While the
/// transcode runs it has to be asked for each time: that is how somebody watching is told from
/// somebody who left.
#[tokio::test]
async fn a_segment_may_be_cached_forever_once_the_transcode_is_over() {
    let h = Harness::start().await;
    let client = Harness::client();
    let segment = h.url(&format!("/hls/{MEDIA_ID}/a0/seg00000.ts"));

    let dir = h.cache.join(MEDIA_ID).join("a0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("seg00000.ts"), "segment-bytes").unwrap();
    let res = client.get(&segment).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "video/mp2t");
    assert!(res.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert_eq!(res.headers()["content-length"], "13");
    assert_eq!(res.text().await.unwrap(), "segment-bytes");

    // The manifest request is what starts a transcode.
    client
        .get(h.url(&format!("/hls/{MEDIA_ID}/a0/master.m3u8")))
        .send()
        .await
        .unwrap();
    let res = client.get(&segment).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["cache-control"], "no-store");
}

#[tokio::test]
async fn a_segment_the_transcode_has_not_reached_is_a_come_back_not_an_error() {
    let h = Harness::start().await;
    let client = Harness::client();
    client
        .get(h.url(&format!("/hls/{MEDIA_ID}/a0/master.m3u8")))
        .send()
        .await
        .unwrap();

    // Far past where the encode has got to, which is what a seek forwards produces.
    let res = client
        .get(h.url(&format!("/hls/{MEDIA_ID}/a0/seg09999.ts")))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 503);
    assert_eq!(res.headers()["x-transcode-status"], "segment-not-ready");
    assert_eq!(res.headers()["retry-after"], "5");
}

#[tokio::test]
async fn a_smaller_size_is_its_own_transcode() {
    let h = Harness::start().await;
    let client = Harness::client();
    for file in ["master.m3u8", "seg00000.ts"] {
        let res = client
            .get(h.url(&format!("/hls/{MEDIA_ID}/a0h720/{file}")))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{file}");
    }
    assert!(h.cache.join(MEDIA_ID).join("a0h720").exists());
    assert!(!h.cache.join(MEDIA_ID).join("a0").exists());
}

#[tokio::test]
async fn an_audio_track_the_file_does_not_have_redirects_to_one_it_does() {
    let h = Harness::start().await;
    let ask = async |uri: String| Harness::client().get(h.url(&uri)).send().await.unwrap();
    let res = ask(format!("/hls/{MEDIA_ID}/a5/master.m3u8")).await;

    // The old app answered this with a playlist transcoded under a different index than the
    // segment requests would use, so the client got a manifest and then a permanent 503 on every
    // segment in it. Redirecting makes hls.js re-resolve the segment URIs under the track that
    // exists.
    assert_eq!(res.status(), 307);
    assert_eq!(
        res.headers()["location"],
        "../a0/master.m3u8",
        "relative: the browser asked for it under um-api's path, not this one"
    );

    // What was asked for besides the track is still asked for after the redirect.
    let res = ask(format!("/hls/{MEDIA_ID}/a5h720/master.m3u8?hw=software")).await;
    assert_eq!(
        res.headers()["location"],
        "../a0h720/master.m3u8?hw=software"
    );
}

#[tokio::test]
async fn nothing_shaped_like_a_traversal_reaches_the_filesystem() {
    let h = Harness::start().await;
    let client = Harness::client();

    for path in [
        format!("/hls/{MEDIA_ID}/a0/..%2f..%2f..%2fetc%2fpasswd"),
        format!("/hls/{MEDIA_ID}/a0/%2e%2e%2f%2e%2e%2fetc%2fpasswd"),
        format!("/hls/{MEDIA_ID}/a0/seg00000.ts%00.png"),
        format!("/hls/{MEDIA_ID}/a0/master.m3u8.bak"),
        format!("/hls/{MEDIA_ID}/a0/seg1.ts"),
        format!("/hls/{MEDIA_ID}/a999999999/seg00000.ts"),
        format!("/hls/{MEDIA_ID}/a0/sub/seg00000.ts"),
        "/hls/..%2f..%2fetc/master.m3u8".to_string(),
        "/hls/has.dot/master.m3u8".to_string(),
    ] {
        let res = client.get(h.url(&path)).send().await.unwrap();
        assert_eq!(res.status(), 404, "{path} did not 404");
    }
}

#[tokio::test]
async fn an_id_that_is_not_in_the_library_is_a_miss() {
    let h = Harness::start().await;
    let res = Harness::client()
        .get(h.url("/hls/00000000000000000000000000000000/a0/master.m3u8"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn a_library_row_with_nothing_to_play_is_a_miss() {
    let h = Harness::start().await;
    // A series stub is a real row that carries no file.
    let res = Harness::client()
        .get(h.url("/hls/ffffffffffffffffffffffffffffffff/a0/master.m3u8"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn health_answers_without_touching_anything() {
    let h = Harness::start().await;
    let res = Harness::client()
        .get(h.url("/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
}

// ---------------------------------------------------------------------------
// Subtitles
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_embedded_text_subtitle_is_extracted_and_served_as_webvtt() {
    let h = Harness::start().await;
    // Stream 3 is the subrip track, addressed by its absolute ffprobe index.
    let res = Harness::client()
        .get(h.url(&format!("/subtitles/embedded/{MEDIA_ID}/3")))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/vtt; charset=utf-8");
    assert_eq!(res.headers()["cache-control"], "public, max-age=3600");
    assert_eq!(
        res.text().await.unwrap(),
        "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nAn embedded line.\n"
    );
}

#[tokio::test]
async fn an_image_based_subtitle_is_refused_rather_than_attempted() {
    let h = Harness::start().await;
    // Stream 4 is PGS: pictures, not text. There is no conversion, only burn-in, so this is a
    // permanent answer about the format rather than a failure to try.
    let res = Harness::client()
        .get(h.url(&format!("/subtitles/embedded/{MEDIA_ID}/4")))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 415);
    assert!(res.text().await.unwrap().contains("hdmv_pgs_subtitle"));
}

#[tokio::test]
async fn a_stream_index_that_is_not_a_subtitle_is_a_miss() {
    let h = Harness::start().await;
    let client = Harness::client();
    for index in ["0", "1", "99"] {
        let res = client
            .get(h.url(&format!("/subtitles/embedded/{MEDIA_ID}/{index}")))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404, "stream {index} did not 404");
    }
}

#[tokio::test]
async fn a_downloaded_subrip_file_is_converted_on_the_way_out() {
    let h = Harness::start().await;
    let res = Harness::client()
        .get(h.url(&format!("/subtitles/{MEDIA_ID}/0")))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/vtt; charset=utf-8");
    let body = res.text().await.unwrap();
    // The downloader saves SRT and a <track> needs WebVTT, so the header is added and the
    // millisecond comma becomes a dot.
    assert!(body.starts_with("WEBVTT"));
    assert!(body.contains("00:00:01.000 --> 00:00:04.500"));
    assert!(body.contains("A downloaded line."));
}

#[tokio::test]
async fn a_downloaded_file_that_is_not_utf_8_is_still_served() {
    let h = Harness::start().await;
    std::fs::write(
        h._tmp.path().join("film.en.srt"),
        b"1\n00:00:01,000 --> 00:00:04,500\nCaf\xe9\n",
    )
    .unwrap();
    let res = Harness::client()
        .get(h.url(&format!("/subtitles/{MEDIA_ID}/0")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("Caf\u{fffd}"));
}

#[tokio::test]
async fn a_subtitle_row_whose_file_has_gone_is_a_miss() {
    let h = Harness::start().await;
    // Index 1 is the forced track, whose row says downloaded but whose file is not there.
    let res = Harness::client()
        .get(h.url(&format!("/subtitles/{MEDIA_ID}/1")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn a_position_past_the_end_of_the_subtitle_list_is_a_miss() {
    let h = Harness::start().await;
    let client = Harness::client();
    for index in ["2", "99"] {
        let res = client
            .get(h.url(&format!("/subtitles/{MEDIA_ID}/{index}")))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404, "position {index} did not 404");
    }
}

#[tokio::test]
async fn a_subtitle_url_cannot_name_anything_outside_the_cache_either() {
    let h = Harness::start().await;
    let client = Harness::client();
    for path in [
        "/subtitles/embedded/..%2f..%2fetc/3",
        "/subtitles/has.dot/0",
        "/subtitles/embedded/002aa79ac574af98c87650d03cc22047/-1",
    ] {
        let res = client.get(h.url(path)).send().await.unwrap();
        assert_eq!(res.status(), 404, "{path} did not 404");
    }
}

#[tokio::test]
async fn a_transcode_that_cannot_start_says_why_as_json() {
    let h = Harness::start().await;
    script(h._tmp.path(), "ffmpeg", "exit 1");
    let res = Harness::client()
        .get(h.url(&format!("/hls/{MEDIA_ID}/a0/master.m3u8")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 503);
    assert_eq!(res.headers()["retry-after"], "5");
    assert_eq!(res.headers()["content-type"], "application/json");
    let body: serde_json::Value = serde_json::from_str(&res.text().await.unwrap()).unwrap();
    assert_eq!(body["error"], "Transcode failed");
    assert!(
        body["detail"].as_str().is_some_and(|d| !d.is_empty()),
        "{body}"
    );
}
