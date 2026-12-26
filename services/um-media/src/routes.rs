//! The HLS endpoints: hand out the playlist, and hand out segments as the transcode writes them.
//!
//! Phase 3.3. The route layer does auth-adjacent lookup, decides what to transcode, and serves
//! files. It builds no paths itself — [`crate::segments`] does that from parsed types, which is
//! where the traversal class is closed.
//!
//! One behaviour here is deliberately not the old app's. A request for an audio track the file
//! does not have used to fall back to the intended track for the *manifest* while segments kept
//! being looked up under the track that was asked for, so the client got a playlist and then a
//! permanent 503 on every segment in it. The fallback now redirects to the canonical `aN` URL
//! instead, so the client re-resolves its segment URIs — hls.js takes them relative to the
//! manifest it actually fetched — and gets a stream rather than a playlist it cannot use.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::SqlitePool;

use crate::codecs::{is_image_subtitle_codec, select_audio_track};
use crate::probe::Prober;
use crate::segments::{resolve, AudioTrack, HlsRequest, HlsResource, MediaId};
use crate::session::TranscodeRegistry;
use crate::subtitles::{as_vtt, decode, SubtitleExtractor};
use crate::transcode::variant_dir;
use crate::transcode::HwAccelMode;

/// What the handlers share.
#[derive(Debug)]
pub struct AppState {
    pub pool: SqlitePool,
    pub registry: TranscodeRegistry,
    pub prober: Prober,
    pub subtitles: SubtitleExtractor,
    /// What the subtitle jobs last did. Absent when none are registered, which is what a
    /// deployment with no OpenSubtitles key looks like.
    pub jobs: Option<std::sync::Arc<um_jobs::JobHistory>>,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/playback/{media_id}", get(playback))
        // One wildcard rather than a route per shape: the shapes are decided by
        // `HlsRequest::parse`, which is the only thing allowed to have an opinion about them.
        .route("/hls/{media_id}/{*rest}", get(hls))
        // Embedded lives under its own prefix rather than sharing one with external and
        // switching on a query parameter: the two take different kinds of index — an absolute
        // ffprobe stream index against a position in a list — and one route taking either
        // would be a number whose meaning depends on how it was reached.
        .route(
            "/subtitles/embedded/{media_id}/{stream_index}",
            get(embedded_subtitle),
        )
        .route("/subtitles/{media_id}/{index}", get(external_subtitle))
        .with_state(state)
}

/// `GET /playback/{media_id}` — what the player needs to start this title
/// ([`crate::playback::describe`]); 404 when there is no playable item by that id.
async fn playback(
    State(state): State<Arc<AppState>>,
    AxumPath(media_id): AxumPath<String>,
) -> Response {
    let Ok(id) = MediaId::parse(&media_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match crate::playback::describe(&state.pool, &state.prober, id.as_str()).await {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "describing playback");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Whether the service is serving, and what the subtitle jobs last did.
///
/// Same shape as um-automation's, from the same renderer, so whoever is asking why something has
/// not happened does not have to learn a second format.
async fn health(State(state): State<Arc<AppState>>) -> Response {
    match &state.jobs {
        Some(history) => Json(history.health_json().await).into_response(),
        None => Json(serde_json::json!({ "status": "ok", "jobs": [] })).into_response(),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct HlsQuery {
    /// The playback preference. Only reaches the manifest request — hls.js resolves segment URIs
    /// relative to the manifest path, so the query is not carried onto them. That is fine: the
    /// tier is decided once, when the transcode starts, and segments come from the cache it wrote.
    hw: Option<String>,
}

async fn hls(
    State(state): State<Arc<AppState>>,
    AxumPath((media_id, rest)): AxumPath<(String, String)>,
    Query(query): Query<HlsQuery>,
) -> Response {
    let parts: Vec<&str> = rest.split('/').collect();
    let Ok(req) = HlsRequest::parse(&media_id, &parts) else {
        // A path that does not parse names nothing, so it is a miss rather than a bad request.
        // Saying which component was wrong would only describe the URL space to someone probing
        // it; the reason is logged, not returned.
        tracing::debug!(media_id = %media_id, "unparseable HLS path");
        return StatusCode::NOT_FOUND.into_response();
    };

    let item = match um_db::queries::media::item_by_id(&state.pool, req.media_id.as_str()).await {
        Ok(Some(item)) => item,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(err) => {
            tracing::error!(error = %err, "library lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Some(file_path) = item.file_path.filter(|p| !p.is_empty()) else {
        // A series or season stub is a real row with nothing to play.
        return StatusCode::NOT_FOUND.into_response();
    };

    match req.resource {
        HlsResource::Manifest => {
            serve_manifest(&state, &req, std::path::Path::new(&file_path), &query).await
        }
        HlsResource::Init => serve_segment(&state, &req, None).await,
        HlsResource::Segment(ref name) => serve_segment(&state, &req, Some(name.number())).await,
    }
}

/// Start or reuse the transcode for this track, then hand back its playlist.
async fn serve_manifest(
    state: &AppState,
    req: &HlsRequest,
    file_path: &std::path::Path,
    query: &HlsQuery,
) -> Response {
    let hw = HwAccelMode::from_str_or_auto(query.hw.as_deref().unwrap_or_default());

    // A probe that fails is not fatal. Both codecs stay unknown, which picks the tier that
    // re-encodes: a file that cannot be described is not one to assume is already h264.
    let probe = match state.prober.probe(file_path).await {
        Ok(p) => Some(p),
        Err(err) => {
            tracing::error!(media_id = %req.media_id.as_str(), error = %err, "probe failed");
            None
        }
    };

    let wanted = req.audio_track.index();
    let (video_codec, audio_codec) = match &probe {
        None => (None, None),
        Some(p) => {
            if wanted >= p.audio_streams.len() && !p.audio_streams.is_empty() {
                // The track does not exist. Send the client to the one that does rather than
                // transcoding under a different index than its segment requests will use.
                let (_, intended) = select_audio_track(&p.audio_streams);
                let Ok(track) = AudioTrack::new(intended) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                // Relative, because the browser reaches this through um-api under another path. The
                // hardware preference is only ever on the manifest request, so it goes along.
                let hw = match hw {
                    HwAccelMode::Software => "?hw=software",
                    HwAccelMode::Auto => "",
                };
                return Redirect::temporary(&format!(
                    "../{}/master.m3u8{hw}",
                    variant_dir(track.index(), req.max_height, req.keep_video)
                ))
                .into_response();
            }
            (
                p.video_codec.clone(),
                p.audio_streams.get(wanted).map(|s| s.codec.clone()),
            )
        }
    };

    let key = req.session_key();
    let manifest = match state
        .registry
        .ensure_hls(
            &key,
            file_path,
            video_codec.as_deref(),
            audio_codec.as_deref(),
            hw,
        )
        .await
    {
        Ok(path) => path,
        Err(err) => {
            tracing::error!(media_id = %req.media_id.as_str(), error = %err, "could not start the transcode");
            // 503 rather than 500: the encode may well work on the next try, and hls.js retries.
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "5")],
                Json(json!({ "error": "Transcode failed", "detail": err.to_string() })),
            )
                .into_response();
        }
    };

    match tokio::fs::read(&manifest).await {
        Ok(body) => (headers_for(&req.resource, None), body).into_response(),
        Err(err) => {
            // The manifest existed a moment ago; eviction is the likely explanation.
            tracing::error!(path = %manifest.display(), error = %err, "could not read the manifest");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// Serve one segment, waiting for it if the transcode has not reached it yet.
async fn serve_segment(state: &AppState, req: &HlsRequest, number: Option<usize>) -> Response {
    let key = req.session_key();
    if let Some(number) = number {
        state.registry.segment_asked(&key, number);
    }
    let path = resolve(&state.registry.config().cache_root, req);

    if !state.registry.wait_for_segment(&path).await {
        // Almost always the client seeking past where the linear transcode has reached, which is a
        // "come back" rather than an error. hls.js surfaces a player error once its retries run
        // out, and seeking backwards into transcoded territory recovers.
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [
                ("x-transcode-status", "segment-not-ready"),
                ("retry-after", "5"),
            ],
        )
            .into_response();
    }

    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "segment vanished after it was found");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let len = file.metadata().await.ok().map(|m| m.len());

    // Streamed rather than buffered: a segment is a few megabytes and there is no reason for it to
    // pass through the heap on the way out.
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(file));
    let mut headers = headers_for(&req.resource, len);
    if state.registry.is_active(&key).await {
        // Played again from the browser's own cache it would not be asked for, and the transcode
        // would look as if nobody were watching.
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    (headers, body).into_response()
}

/// A `<track>` body, cached for an hour.
///
/// Not `immutable` like a segment: the file behind an external subtitle can be replaced by the
/// downloader picking a better match, and an embedded track's cache is thrown away with the
/// transcode cache around it.
fn vtt_response(body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/vtt; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

/// Look up a playable library row, or say which miss it was.
async fn playable_file(state: &AppState, media_id: &MediaId) -> Result<String, StatusCode> {
    match um_db::queries::media::item_by_id(&state.pool, media_id.as_str()).await {
        Ok(Some(item)) => item
            .file_path
            .filter(|p| !p.is_empty())
            .ok_or(StatusCode::NOT_FOUND),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(err) => {
            tracing::error!(error = %err, "library lookup failed");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// Extract one embedded subtitle stream and serve it as WebVTT.
///
/// `stream_index` is the absolute ffprobe stream index, which is what the player was handed and
/// what `-map 0:<n>` takes.
async fn embedded_subtitle(
    State(state): State<Arc<AppState>>,
    AxumPath((media_id, stream_index)): AxumPath<(String, i64)>,
) -> Response {
    let Ok(media_id) = MediaId::parse(&media_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if stream_index < 0 {
        return StatusCode::NOT_FOUND.into_response();
    }
    let file_path = match playable_file(&state, &media_id).await {
        Ok(p) => p,
        Err(status) => return status.into_response(),
    };
    let file_path = std::path::PathBuf::from(file_path);

    // Confirm the stream is there and is text before extracting. A probe that fails is not fatal:
    // extraction is the thing that actually has to work, and its error says more than a guess here
    // would.
    if let Ok(probe) = state.prober.probe(&file_path).await {
        match probe
            .subtitle_streams
            .iter()
            .find(|s| s.index == stream_index)
        {
            None => return StatusCode::NOT_FOUND.into_response(),
            Some(sub) if is_image_subtitle_codec(Some(&sub.codec)) => {
                // PGS, VOBSUB and DVB are pictures. There is no conversion, only burn-in, so this
                // is a permanent answer about the format rather than a failure to try.
                return (
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    format!(
                        "{} is an image-based subtitle and cannot be converted to WebVTT",
                        sub.codec
                    ),
                )
                    .into_response();
            }
            Some(_) => {}
        }
    }

    match state
        .subtitles
        .extract(&media_id, &file_path, stream_index)
        .await
    {
        Ok(vtt) => vtt_response(vtt),
        Err(err) => {
            tracing::error!(media_id = %media_id.as_str(), stream_index, error = %err, "subtitle extraction failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Serve a downloaded external subtitle file, converting SRT to WebVTT on the way out.
///
/// `index` is the position in the ordered list of downloaded subtitles for this file, which is how
/// the player addresses them.
async fn external_subtitle(
    State(state): State<Arc<AppState>>,
    AxumPath((media_id, index)): AxumPath<(String, i64)>,
) -> Response {
    let Ok(media_id) = MediaId::parse(&media_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let file_path = match playable_file(&state, &media_id).await {
        Ok(p) => p,
        Err(status) => return status.into_response(),
    };

    let subtitles =
        match um_db::queries::subtitles::downloaded_for_path(&state.pool, &file_path).await {
            Ok(rows) => rows,
            Err(err) => {
                tracing::error!(error = %err, "subtitle lookup failed");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        };

    let Some(subtitle) = usize::try_from(index).ok().and_then(|i| subtitles.get(i)) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    match tokio::fs::read(&subtitle.subtitle_path).await {
        // The downloader saves SRT and a `<track>` needs WebVTT, so anything without the header is
        // converted here rather than at download time — the file on disk stays the one the
        // downloader fetched.
        Ok(raw) => vtt_response(as_vtt(&decode(&raw))),
        Err(err) => {
            // The row says downloaded but the file is gone, which is what a media move leaves
            // behind.
            tracing::warn!(path = %subtitle.subtitle_path, error = %err, "subtitle file is missing");
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

/// The content type and caching rules for a resource, which [`HlsResource`] owns.
fn headers_for(resource: &HlsResource, content_length: Option<u64>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(resource.content_type()),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(resource.cache_control()),
    );
    if let Some(len) = content_length {
        if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
            headers.insert(header::CONTENT_LENGTH, value);
        }
    }
    headers
}
