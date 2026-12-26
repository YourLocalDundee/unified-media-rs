//! What the player needs to start a title: the streams it can pick between, the qualities it can
//! offer and which one to start on, and the labels it shows. The reference built this while
//! rendering the watch page (`getNativePlaybackData`); the probe is ffmpeg's, so it lives here.
//!
//! The viewer's resume position is not known here: um-api adds it when it passes this through.

use std::path::Path;

use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};

use crate::codecs::{is_audio_direct_playable, is_image_subtitle_codec, select_audio_track};
use crate::probe::Prober;

/// The label the native-height HLS option carries.
pub fn native_label(h: i64) -> String {
    match h {
        h if h >= 2160 => "4K".into(),
        h if h >= 1080 => "1080p".into(),
        h if h >= 720 => "720p".into(),
        h if h >= 480 => "480p".into(),
        h if h > 0 => format!("{h}p"),
        _ => "Native".into(),
    }
}

/// The quality ladder: direct play, the native-height HLS rendition, and every capped rung below
/// the native height; direct play first only when the browser can decode the audio as stored.
pub fn qualities(
    id: &str,
    width: i64,
    height: i64,
    audio_rel: usize,
    audio_direct: bool,
) -> Vec<Value> {
    let direct = json!({
        "label": "Direct Play", "maxHeight": height.max(0), "maxWidth": width.max(0), "bitrate": 0,
        "isDirect": true, "streamUrl": format!("/api/media/stream/{id}"), "isHls": false,
    });
    let hls = json!({
        "label": format!("{} HLS", native_label(height)),
        "maxHeight": if height > 0 { height } else { 1080 },
        "maxWidth": if width > 0 { width } else { 1920 },
        "bitrate": 0, "isDirect": false,
        "streamUrl": format!("/api/media/hls/{id}/a{audio_rel}/master.m3u8"), "isHls": true,
    });
    let capped = [1080i64, 720, 480, 360].into_iter().filter(|h| height > 0 && *h < height).map(|h| {
        let w = ((width as f64 / height as f64) * h as f64).round() as i64;
        json!({
            "label": format!("{h}p"), "maxHeight": h, "maxWidth": w, "bitrate": 0, "isDirect": false,
            "streamUrl": format!("/api/media/hls/{id}/a{audio_rel}h{h}/master.m3u8"), "isHls": true,
        })
    });
    let mut out = if audio_direct {
        vec![direct, hls]
    } else {
        vec![hls, direct]
    };
    out.extend(capped);
    out
}

/// A series' own subtitle language, when the column exists (the reference added it by a
/// migration some databases never ran) and is set.
async fn show_subtitle_lang(pool: &SqlitePool, series_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT default_subtitle_lang FROM media_items WHERE id = ?",
    )
    .bind(series_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
    .filter(|l| !l.is_empty())
}

/// The playback description for one item, or `None` when there is no such playable item.
pub async fn describe(
    pool: &SqlitePool,
    prober: &Prober,
    id: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let Some(item) = sqlx::query(
        "SELECT type, title, file_path, series_id, season_number, episode_number, runtime_ticks FROM media_items WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let Some(file_path) = item
        .try_get::<Option<String>, _>("file_path")
        .ok()
        .flatten()
        .filter(|p| !p.is_empty())
    else {
        return Ok(None);
    };
    let kind: String = item.try_get("type").unwrap_or_default();
    let title: String = item.try_get("title").unwrap_or_default();

    let (mut width, mut height) = (0i64, 0i64);
    let mut audio: Vec<Value> = Vec::new();
    let mut subs: Vec<Value> = Vec::new();
    let mut intro = None;
    let (mut default_audio, mut default_sub, mut audio_direct) = (0i64, -1i64, true);
    let mut video_codec = None;
    // A probe that fails leaves the empty defaults, as the reference's did: the file may still
    // direct-play.
    if let Ok(p) = prober.probe(Path::new(&file_path)).await {
        width = p.width;
        video_codec = p.video_codec.clone();
        intro = crate::intros::known(pool, id, &file_path, p.file_size_bytes).await;
        height = p.height;
        audio = p
            .audio_streams
            .iter()
            .enumerate()
            .map(|(rel, s)| {
                json!({
                    "index": s.index, "relIndex": rel, "codec": s.codec, "language": s.language, "title": s.title,
                    "channels": s.channels, "isDefault": s.is_default,
                })
            })
            .collect();
        subs = p
            .subtitle_streams
            .iter()
            .map(|s| {
                json!({
                    "index": s.index, "codec": s.codec, "language": s.language, "title": s.title, "isDefault": s.is_default,
                    "forced": s.is_forced, "extractable": !is_image_subtitle_codec(Some(&s.codec)),
                })
            })
            .collect();
        let (intended, _) = select_audio_track(&p.audio_streams);
        default_audio = intended.map(|s| s.index).unwrap_or(0);
        audio_direct = is_audio_direct_playable(intended.map(|s| s.codec.as_str()));
        default_sub = p
            .subtitle_streams
            .iter()
            .find(|s| s.is_default && !s.is_forced)
            .map(|s| s.index)
            .unwrap_or(-1);
    }

    let downloaded: Vec<Value> = sqlx::query(
        "SELECT language, forced, hi FROM subtitle_wants WHERE media_path = ? AND status = 'downloaded' \
         AND subtitle_path IS NOT NULL ORDER BY language, forced, hi",
    )
    .bind(&file_path)
    .fetch_all(pool)
    .await?
    .iter()
    .enumerate()
    .map(|(index, r)| {
        let lang: String = r.try_get::<Option<String>, _>("language").ok().flatten().unwrap_or_default();
        let forced = r.try_get::<i64, _>("forced").unwrap_or(0) == 1;
        let hi = r.try_get::<i64, _>("hi").unwrap_or(0) == 1;
        let tags: Vec<&str> = [forced.then_some("Forced"), hi.then_some("HI")].into_iter().flatten().collect();
        let upper = if lang.is_empty() { "UNK".to_owned() } else { lang.to_uppercase() };
        let label = if tags.is_empty() { upper } else { format!("{upper} ({})", tags.join(", ")) };
        json!({ "language": lang, "label": label, "index": index, "forced": forced })
    })
    .collect();

    let (mut series_title, mut series_id, mut season_episode, mut show_lang) = (
        None::<String>,
        None::<String>,
        None::<String>,
        None::<String>,
    );
    if kind == "episode" {
        if let Some(sid) = item
            .try_get::<Option<String>, _>("series_id")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
        {
            series_title =
                sqlx::query_scalar::<_, String>("SELECT title FROM media_items WHERE id = ?")
                    .bind(&sid)
                    .fetch_optional(pool)
                    .await?;
            show_lang = show_subtitle_lang(pool, &sid).await;
            let season = item
                .try_get::<Option<i64>, _>("season_number")
                .ok()
                .flatten();
            let episode = item
                .try_get::<Option<i64>, _>("episode_number")
                .ok()
                .flatten();
            if let (Some(s), Some(e)) = (season, episode) {
                season_episode = Some(format!("S{s:02} E{e:02}"));
            }
            series_id = Some(sid);
        }
    }
    let app_lang = sqlx::query_scalar::<_, String>(
        "SELECT value FROM app_settings WHERE key = 'default_subtitle_lang'",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .filter(|l| !l.is_empty());
    let default_lang = show_lang.or(app_lang);

    let audio_rel = audio
        .iter()
        .find(|s| s["index"].as_i64() == Some(default_audio))
        .and_then(|s| s["relIndex"].as_u64())
        .unwrap_or(0) as usize;
    let options = qualities(id, width, height, audio_rel, audio_direct);
    let first = options[0].clone();
    Ok(Some(json!({
        "streamUrl": first["streamUrl"],
        "isHls": first["isHls"],
        "mediaSourceId": id,
        "itemId": id,
        "subtitleStreams": subs,
        "audioStreams": audio,
        "defaultAudioIndex": default_audio,
        "defaultSubtitleIndex": default_sub,
        "itemTitle": title,
        "seriesTitle": series_title,
        "seriesId": series_id,
        "defaultSubtitleLang": default_lang,
        "seasonEpisode": season_episode,
        "runTimeTicks": item.try_get::<Option<i64>, _>("runtime_ticks").ok().flatten().unwrap_or(0),
        "resumePositionTicks": 0,
        "chapters": [],
        "introStart": intro.map(|span| span.0),
        "introEnd": intro.map(|span| span.1),
        "videoCodec": video_codec,
        "nativeWidth": width,
        "nativeHeight": height,
        "hlsTranscodeUrl": format!("/api/media/hls/{id}/a{audio_rel}/master.m3u8"),
        "availableQualities": options,
        "progressApiUrl": "/api/media/progress",
        "subtitleApiBase": "/api/media/subtitles",
        "nextEpisodeApiBase": "/api/media/series",
        "downloadedSubtitles": if downloaded.is_empty() { Value::Null } else { Value::Array(downloaded) },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_matches_the_reference() {
        let q = qualities("x", 1920, 1080, 0, true);
        let labels: Vec<&str> = q.iter().map(|o| o["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["Direct Play", "1080p HLS", "720p", "480p", "360p"]);
        assert_eq!(q[2]["maxWidth"], 1280);
        assert_eq!(q[2]["streamUrl"], "/api/media/hls/x/a0h720/master.m3u8");
        let q = qualities("x", 0, 0, 1, false);
        assert_eq!(q[0]["label"], "Native HLS");
        assert_eq!(q[0]["maxHeight"], 1080);
        assert_eq!(q.len(), 2);
    }
}
