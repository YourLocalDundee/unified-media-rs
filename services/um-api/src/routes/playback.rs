//! Playback and liveness: `/api/health`, direct play (`/api/media/stream/{id}`), the HLS and
//! subtitle file routes, and a downloaded subtitle by its want id.
//!
//! Direct play and the want file are served here, because both are a file on disk the library row
//! already names. HLS and the two subtitle-track routes belong to um-media, which owns the ffmpeg
//! sessions and the extraction cache; they are passed through to it (`UM_MEDIA_URL`) so the
//! browser keeps one origin and the reference's paths.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use um_auth::extract::{MaybeSession, RequireUser};

use crate::routes::params::js_parse_int;
use crate::routes::{error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/media/stream/{id}", get(stream))
        .route("/api/media/items/{id}/playback", get(playback_info))
        .route("/api/media/hls/{id}/{*slug}", get(hls))
        .route(
            "/api/media/subtitles/embedded/{id}/{stream_index}",
            get(embedded_subtitle),
        )
        .route(
            "/api/media/subtitles/{id}/{stream_index}",
            get(external_subtitle),
        )
        .route("/api/media/subtitles/want/{want_id}", get(want_subtitle))
}

/// `GET /api/health` — `200` when the database answers and the first media root is readable,
/// `503 degraded` otherwise. A deployment with no media root configured is judged on the database
/// alone.
async fn health(State(state): State<Arc<AppState>>) -> Response {
    let db = um_db::queries::settings::ping(&state.pool).await;
    let root = std::env::var("MEDIA_ROOTS")
        .ok()
        .and_then(|roots| roots.split(':').find(|r| !r.is_empty()).map(str::to_owned));
    let media = match &root {
        Some(root) => tokio::fs::read_dir(root).await.is_ok(),
        None => false,
    };
    let ok = db && (media || root.is_none());
    let timestamp = chrono_like_now();
    (
        if ok {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(json!({
            "status": if ok { "ok" } else { "degraded" },
            "db": db,
            "media": media,
            "timestamp": timestamp,
        })),
    )
        .into_response()
}

/// Now as an ISO 8601 UTC string with milliseconds, `Date.prototype.toISOString`'s shape.
fn chrono_like_now() -> String {
    let ms = um_auth::middleware::now_ms();
    let (secs, millis) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn mime_type(path: &str) -> &'static str {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "mkv" => "video/x-matroska",
        "mp4" | "m4v" => "video/mp4",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "ts" | "m2ts" => "video/mp2t",
        "wmv" => "video/x-ms-wmv",
        _ => "video/mp4",
    }
}

/// A byte range against a file of `size` bytes: `Ok(None)` for no range header, `Err(())` for one
/// that cannot be satisfied. Single ranges only, as in the reference.
fn parse_range(header: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(header) = header else {
        return Ok(None);
    };
    let spec = header.trim().strip_prefix("bytes=").ok_or(())?;
    let (start, end) = spec.split_once('-').ok_or(())?;
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if !digits(start) || !digits(end) || (start.is_empty() && end.is_empty()) {
        return Err(());
    }
    let (start, end) = if start.is_empty() {
        let suffix: u64 = end.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        (size.saturating_sub(suffix), size.saturating_sub(1))
    } else {
        let start: u64 = start.parse().map_err(|_| ())?;
        let end: u64 = if end.is_empty() {
            size.saturating_sub(1)
        } else {
            end.parse().map_err(|_| ())?
        };
        (start, end.min(size.saturating_sub(1)))
    };
    if size == 0 || start >= size || end < start {
        return Err(());
    }
    Ok(Some((start, end)))
}

/// `GET /api/media/stream/{id}` — the file itself, with byte ranges, for direct play. Public, as
/// streaming is.
async fn stream(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let item = match um_db::queries::media::item_by_id(&state.pool, &id).await {
        Ok(item) => item,
        Err(err) => return server_error("reading a library item", err),
    };
    let Some(path) = item.and_then(|item| item.file_path) else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let Ok(meta) = tokio::fs::metadata(&path).await else {
        return error(StatusCode::NOT_FOUND, "File not found on disk");
    };
    let size = meta.len();
    let range_header = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let range = match parse_range(range_header, size) {
        Ok(range) => range,
        Err(()) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [
                    (header::CONTENT_RANGE, format!("bytes */{size}")),
                    (header::ACCEPT_RANGES, "bytes".to_owned()),
                ],
            )
                .into_response()
        }
    };
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return error(StatusCode::NOT_FOUND, "File not found on disk");
    };
    let mime = mime_type(&path);
    match range {
        Some((start, end)) => {
            if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
                return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
            }
            let length = end - start + 1;
            let body = Body::from_stream(tokio_util::io::ReaderStream::new(file.take(length)));
            (
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::CONTENT_TYPE, mime.to_owned()),
                    (header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}")),
                    (header::ACCEPT_RANGES, "bytes".to_owned()),
                    (header::CONTENT_LENGTH, length.to_string()),
                    (header::CACHE_CONTROL, "no-cache".to_owned()),
                ],
                body,
            )
                .into_response()
        }
        None => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime.to_owned()),
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (header::CONTENT_LENGTH, size.to_string()),
                (header::CACHE_CONTROL, "no-cache".to_owned()),
            ],
            Body::from_stream(tokio_util::io::ReaderStream::new(file)),
        )
            .into_response(),
    }
}

/// Pass a GET through to um-media at `path`, keeping its status and the headers a player cares
/// about. The body is buffered: a playlist or a segment is a few megabytes at most.
///
/// A redirect is passed on rather than followed. um-media sends one for an audio track the file
/// does not have, and the player has to see it: it asks for segments next to the address the
/// playlist came from.
async fn to_media(state: &AppState, path: &str) -> Response {
    let Some(base) = state.media_url.as_deref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The media service is not configured",
        );
    };
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(err) => return server_error("building the media service client", err),
    };
    let response = match client.get(format!("{base}{path}")).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::warn!(error = %err, "the media service did not answer");
            return error(StatusCode::BAD_GATEWAY, "The media service did not answer");
        }
    };
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::CACHE_CONTROL,
        header::LOCATION,
        // "That segment is not encoded yet, ask again."
        header::RETRY_AFTER,
        HeaderName::from_static("x-transcode-status"),
    ] {
        if let Some(value) = response
            .headers()
            .get(name.as_str())
            .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok())
        {
            out.insert(name, value);
        }
    }
    match response.bytes().await {
        Ok(bytes) => (status, out, bytes).into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "the media service's answer was cut off");
            error(StatusCode::BAD_GATEWAY, "The media service did not answer")
        }
    }
}

/// Percent-encode one path segment, so an id or a slug cannot step out of its place.
fn segment(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[derive(Debug, Default, Deserialize)]
struct HlsQuery {
    hw: Option<String>,
}

/// `GET /api/media/hls/{id}/{...slug}` — playlists and segments, from um-media.
async fn hls(
    State(state): State<Arc<AppState>>,
    Path((id, slug)): Path<(String, String)>,
    Query(query): Query<HlsQuery>,
) -> Response {
    let rest: Vec<String> = slug.split('/').map(segment).collect();
    // The "Software only" playback preference.
    let hw = if query.hw.as_deref() == Some("software") {
        "?hw=software"
    } else {
        ""
    };
    let path = format!("/hls/{}/{}{hw}", segment(&id), rest.join("/"));
    to_media(&state, &path).await
}

/// `GET /api/media/subtitles/embedded/{id}/{streamIndex}` — an embedded track as WebVTT.
async fn embedded_subtitle(
    State(state): State<Arc<AppState>>,
    Path((id, index)): Path<(String, String)>,
) -> Response {
    to_media(
        &state,
        &format!("/subtitles/embedded/{}/{}", segment(&id), segment(&index)),
    )
    .await
}

/// `GET /api/media/subtitles/{id}/{streamIndex}` — a downloaded track, by its place in the list.
async fn external_subtitle(
    State(state): State<Arc<AppState>>,
    Path((id, index)): Path<(String, String)>,
) -> Response {
    to_media(
        &state,
        &format!("/subtitles/{}/{}", segment(&id), segment(&index)),
    )
    .await
}

fn text(status: StatusCode, body: &'static str) -> Response {
    (status, body).into_response()
}

/// `GET /api/media/subtitles/want/{wantId}` — a downloaded subtitle as WebVTT, signed in.
async fn want_subtitle(
    State(state): State<Arc<AppState>>,
    RequireUser(_session): RequireUser,
    Path(want_id): Path<String>,
) -> Response {
    let id = js_parse_int(&want_id);
    if !id.is_finite() {
        return text(StatusCode::BAD_REQUEST, "Invalid subtitle id");
    }
    let row = match um_db::queries::subtitles::want_by_id(&state.pool, id as i64).await {
        Ok(row) => row,
        Err(err) => return server_error("reading a subtitle want", err),
    };
    let Some(path) = row
        .filter(|row| row.status == "downloaded")
        .and_then(|row| row.subtitle_path)
    else {
        return text(StatusCode::NOT_FOUND, "Subtitle not found");
    };
    let Ok(raw) = tokio::fs::read(&path).await else {
        return text(StatusCode::NOT_FOUND, "Subtitle file not found on disk");
    };
    let content = um_media::subtitles::as_vtt(&um_media::subtitles::decode(&raw));
    (
        [
            (header::CONTENT_TYPE, "text/vtt; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        content,
    )
        .into_response()
}

/// `GET /api/media/items/{id}/playback` — what the player needs to start this title, from
/// um-media's prober, with the caller's resume position added and a fresh play-session id. The
/// reference built this while rendering `/watch/{id}`; not in its route list.
async fn playback_info(
    State(state): State<Arc<AppState>>,
    MaybeSession(session): MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let Some(base) = state.media_url.as_deref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The media service is not configured",
        );
    };
    let response = match reqwest::Client::new()
        .get(format!("{base}/playback/{}", segment(&id)))
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(error = %err, "the media service did not answer");
            return error(StatusCode::BAD_GATEWAY, "The media service did not answer");
        }
    };
    if response.status().as_u16() == 404 {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    let Ok(mut data) = response.json::<serde_json::Value>().await else {
        return error(StatusCode::BAD_GATEWAY, "The media service did not answer");
    };
    if let Some(session) = session {
        let ticks = um_db::queries::watch::position_ticks(&state.pool, &session.user_id, &id)
            .await
            .unwrap_or(0);
        data["resumePositionTicks"] = json!(ticks);
    }
    data["playSessionId"] = json!(uuid_like());
    Json(data).into_response()
}

/// A random version-4-shaped id, as the reference's `crypto.randomUUID()` gave the player.
fn uuid_like() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn ranges_read_as_the_reference_reads_them() {
        assert_eq!(parse_range(None, 100), Ok(None));
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Ok(Some((0, 9))));
        assert_eq!(parse_range(Some("bytes=90-"), 100), Ok(Some((90, 99))));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Ok(Some((90, 99))));
        assert_eq!(
            parse_range(Some("bytes=50-500"), 100),
            Ok(Some((50, 99))),
            "end clamps"
        );
        assert_eq!(parse_range(Some("bytes=100-"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=-"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=-0"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=5-1"), 100), Err(()));
        assert_eq!(
            parse_range(Some("bytes=0-1,5-6"), 100),
            Err(()),
            "one range only"
        );
        assert_eq!(parse_range(Some("items=0-1"), 100), Err(()));
    }
}
