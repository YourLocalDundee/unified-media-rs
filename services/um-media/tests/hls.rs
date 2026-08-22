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

const MEDIA_ID: &str = "002aa79ac574af98c87650d03cc22047";

/// Two audio tracks, so an out-of-range request has somewhere to be sent back to.
const PROBE_JSON: &str = r#"{"streams":[
  {"index":0,"codec_type":"video","codec_name":"h264","width":1920,"height":1080},
  {"index":1,"codec_type":"audio","codec_name":"aac","channels":2,
   "tags":{"language":"eng"},"disposition":{"default":1}},
  {"index":2,"codec_type":"audio","codec_name":"ac3","channels":6,"tags":{"language":"jpn"}}
],"format":{"duration":"120.0","bit_rate":"8000000"}}"#;

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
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

        let ffprobe = script(
            tmp.path(),
            "ffprobe",
            &format!("cat <<'J'\n{PROBE_JSON}\nJ"),
        );
        // Writes the playlist and one segment, the way a real transcode would have after its first
        // few seconds, then keeps "encoding" so the session stays live.
        let ffmpeg = script(
            tmp.path(),
            "ffmpeg",
            r#"for manifest; do :; done
dir=$(dirname "$manifest")
printf '#EXTM3U\n#EXTINF:4.0,\nseg00000.ts\n' > "$manifest"
printf 'segment-bytes' > "$dir/seg00000.ts"
sleep 5"#,
        );

        let cache = tmp.path().join("cache");
        let cfg = TranscodeConfig {
            ffmpeg_bin: ffmpeg,
            cache_root: cache.clone(),
            manifest_wait: Duration::from_secs(5),
            segment_wait: Duration::from_millis(300),
            poll_interval: Duration::from_millis(25),
            ..TranscodeConfig::default()
        };

        let state = Arc::new(AppState {
            pool: db.pool().clone(),
            registry: TranscodeRegistry::new(cfg),
            prober: Prober::new(ffprobe),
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

#[tokio::test]
async fn a_segment_is_served_from_the_cache_and_may_be_cached_forever() {
    let h = Harness::start().await;
    let client = Harness::client();

    // The manifest request is what starts the transcode that writes the segment.
    client
        .get(h.url(&format!("/hls/{MEDIA_ID}/a0/master.m3u8")))
        .send()
        .await
        .unwrap();

    let res = client
        .get(h.url(&format!("/hls/{MEDIA_ID}/a0/seg00000.ts")))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "video/mp2t");
    // Segments never change once written, so a scrub backwards should not re-fetch one.
    assert!(res.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert_eq!(res.headers()["content-length"], "13");
    assert_eq!(res.text().await.unwrap(), "segment-bytes");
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
async fn an_audio_track_the_file_does_not_have_redirects_to_one_it_does() {
    let h = Harness::start().await;
    let res = Harness::client()
        .get(h.url(&format!("/hls/{MEDIA_ID}/a5/master.m3u8")))
        .send()
        .await
        .unwrap();

    // The TypeScript answered this with a playlist transcoded under a different index than the
    // segment requests would use, so the client got a manifest and then a permanent 503 on every
    // segment in it. Redirecting makes hls.js re-resolve the segment URIs under the track that
    // exists.
    assert_eq!(res.status(), 307);
    assert_eq!(
        res.headers()["location"].to_str().unwrap(),
        format!("/hls/{MEDIA_ID}/a0/master.m3u8")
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
