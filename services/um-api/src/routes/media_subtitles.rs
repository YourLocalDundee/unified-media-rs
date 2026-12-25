//! The player's manual subtitle picker: `GET /api/media/subtitles/search` lists what OpenSubtitles
//! has for one library item, and `POST /api/media/subtitles/grab` downloads one of them beside the
//! file and records it as that item's want, so the player lists it at once.
//!
//! Signed in. The search is the download pass's own (`SubtitleService::search_for`), so a manual
//! search finds what the nightly pass would, numbering probe included.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireUser};
use um_auth::middleware::now_ms;
use um_db::queries::subtitles::SubtitleWant;

use crate::routes::account::{json_body, mutating_session, rate_limited};
use crate::routes::{error, server_error};
use crate::state::AppState;

/// Manual grabs a user may make in an hour: each spends the shared OpenSubtitles quota.
const GRABS_PER_HOUR: u32 = 20;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/media/subtitles/search", get(search))
        .route("/api/media/subtitles/grab", post(grab))
}

fn api_key_set(state: &AppState) -> bool {
    state
        .opensubtitles
        .as_ref()
        .is_some_and(|config| config.api_key.is_some())
}

fn strip_tt(id: &str) -> String {
    id.strip_prefix("tt")
        .or_else(|| id.strip_prefix("TT"))
        .unwrap_or(id)
        .to_owned()
}

#[derive(Debug, Default, Deserialize)]
pub struct SearchQuery {
    #[serde(rename = "mediaId")]
    media_id: Option<String>,
    language: Option<String>,
    hi: Option<String>,
}

/// `GET /api/media/subtitles/search?mediaId=&language=&hi=1` — candidates for one item.
async fn search(
    State(state): State<Arc<AppState>>,
    RequireUser(_session): RequireUser,
    Query(query): Query<SearchQuery>,
) -> Response {
    let Some(media_id) = query.media_id.filter(|id| !id.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "mediaId is required");
    };
    let language = query
        .language
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "en".to_owned());
    let hi = query.hi.as_deref() == Some("1");
    if !api_key_set(&state) {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Subtitle search is not configured (OPENSUBTITLES_API_KEY unset).",
        );
    }
    let Some(service) = state.subtitles.clone() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The subtitle service is not configured.",
        );
    };
    let item = match um_db::queries::media::item_by_id(&state.pool, &media_id).await {
        Ok(Some(item)) => item,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Media item not found"),
        Err(err) => return server_error("reading a library item", err),
    };
    // An episode searches by its series' IMDB id when there is one, else its own.
    // The service looks the series up itself; here it only decides `hasImdb`.
    let own_imdb = item.imdb_id.as_deref().map(strip_tt);
    let mut has_imdb = own_imdb.is_some();
    let is_episode = item.r#type == "episode";
    if is_episode {
        if let Some(series_id) = item.series_id.as_deref() {
            if let Ok(Some(series)) =
                um_db::queries::media::item_by_id(&state.pool, series_id).await
            {
                has_imdb |= series.imdb_id.is_some();
            }
        }
    }
    let want = SubtitleWant {
        id: 0,
        media_item_id: item.id.clone(),
        media_item_type: if is_episode { "Episode" } else { "Movie" }.to_owned(),
        title: item.title.clone(),
        imdb_id: own_imdb,
        media_path: item.file_path.clone(),
        language,
        forced: false,
        hi,
    };
    let results = match service.search_for(&want).await {
        Ok(results) => results,
        Err(err) => {
            tracing::warn!(error = %err, "subtitle search failed");
            return error(StatusCode::BAD_GATEWAY, "Subtitle search failed.");
        }
    };
    let candidates: Vec<Value> = results
        .iter()
        .filter_map(|sub| {
            let file = sub.attributes.files.first()?;
            let attrs = &sub.attributes;
            Some(json!({
                "fileId": file.file_id,
                "language": attrs.language,
                "release": attrs.release.clone().filter(|r| !r.is_empty())
                    .or_else(|| file.file_name.clone().filter(|f| !f.is_empty()))
                    .unwrap_or_else(|| "Unknown release".to_owned()),
                "fileName": file.file_name.clone().unwrap_or_default(),
                "hi": attrs.hearing_impaired,
                "fromTrusted": attrs.from_trusted,
                "downloadCount": attrs.download_count,
                "format": attrs.format.as_deref().unwrap_or("srt"),
                "uploader": attrs.uploader.as_ref().and_then(|u| u.name.as_deref()).unwrap_or(""),
            }))
        })
        .collect();
    Json(json!({ "candidates": candidates, "hasImdb": has_imdb })).into_response()
}

/// `POST /api/media/subtitles/grab` — download one candidate beside the item's file.
///
/// Body `{ mediaId, fileId, language, hi?, forced? }`. Answers `{ wantId, label, language,
/// forced, remaining }`, `remaining` being what is left of today's OpenSubtitles allowance.
async fn grab(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };
    let decision = state.rate_limiter.check(
        &format!("subtitle-grab:{}", session.user_id),
        GRABS_PER_HOUR,
        60 * 60 * 1000,
        now_ms(),
    );
    if !decision.allowed {
        return rate_limited(decision, "Too many subtitle downloads — try again later.");
    }
    if !api_key_set(&state) {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Subtitle download is not configured (OPENSUBTITLES_API_KEY unset).",
        );
    }
    if !um_media::subtitle_jobs::writes_enabled_from_env() {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Subtitle disk writes are not enabled (SUBTITLE_MEDIA_ROOT unset).",
        );
    }
    let Some(service) = state.subtitles.clone() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The subtitle service is not configured.",
        );
    };
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request body");
    };
    let media_id = body
        .get("mediaId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let file_id = body
        .get("fileId")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite());
    let hi = body.get("hi").and_then(Value::as_bool).unwrap_or(false);
    let forced = body.get("forced").and_then(Value::as_bool).unwrap_or(false);
    let (false, Some(file_id)) = (media_id.is_empty(), file_id) else {
        return error(StatusCode::BAD_REQUEST, "mediaId and fileId are required");
    };
    let file_id = file_id as i64;
    let Some(language) = body
        .get("language")
        .and_then(Value::as_str)
        .and_then(um_media::wants::normalize_lang)
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "A valid ISO 639 language code is required",
        );
    };
    let item = match um_db::queries::media::item_by_id(&state.pool, &media_id).await {
        Ok(item) => item,
        Err(err) => return server_error("reading a library item", err),
    };
    let Some((item, media_path)) = item.and_then(|item| item.file_path.clone().map(|p| (item, p)))
    else {
        return error(StatusCode::NOT_FOUND, "Media item not found");
    };

    let imdb = item.imdb_id.as_deref().map(strip_tt);
    let kind = if item.r#type == "movie" {
        "Movie"
    } else {
        "Episode"
    };
    let now = now_ms();
    let want_id = async {
        um_db::queries::subtitles::upsert_want(
            &state.pool,
            &item.id,
            kind,
            &item.title,
            imdb.as_deref(),
            Some(&media_path),
            &language,
            forced,
            hi,
            now,
        )
        .await?;
        um_db::queries::subtitles::want_id_for(&state.pool, &item.id, &language, forced, hi).await
    }
    .await;
    let want_id = match want_id {
        Ok(Some(id)) => id,
        Ok(None) => return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"),
        Err(err) => return server_error("recording a subtitle want", err),
    };
    let fail = |status: StatusCode, message: &'static str| {
        let pool = state.pool.clone();
        async move {
            if let Err(err) = um_db::queries::subtitles::set_status(
                &pool,
                want_id,
                "failed",
                None,
                None,
                now_ms(),
            )
            .await
            {
                tracing::warn!(error = %err, "could not mark a subtitle want failed");
            }
            error(status, message)
        }
    };

    let link = match service.client().download_link(file_id).await {
        Ok(link) if !link.link.is_empty() => link,
        Ok(_) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                "OpenSubtitles returned no download link.",
            )
            .await
        }
        Err(err) => {
            let quota = err.to_string().contains("406");
            return if quota {
                fail(
                    StatusCode::TOO_MANY_REQUESTS,
                    "OpenSubtitles daily download limit reached.",
                )
                .await
            } else {
                fail(StatusCode::BAD_GATEWAY, "Failed to get download link.").await
            };
        }
    };
    let content = match reqwest::get(&link.link).await {
        Ok(response) if response.status().is_success() => match response.text().await {
            Ok(text) => text,
            Err(_) => {
                return fail(StatusCode::BAD_GATEWAY, "Failed to download subtitle file.").await
            }
        },
        Ok(_) => return fail(StatusCode::BAD_GATEWAY, "Download failed.").await,
        Err(_) => return fail(StatusCode::BAD_GATEWAY, "Failed to download subtitle file.").await,
    };
    if !um_media::wants::looks_like_subrip(&content) {
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Downloaded file was not a valid subtitle.",
        )
        .await;
    }

    // `<media without extension>.<lang>[.hi][.forced].srt`, written to a temp name and renamed so a
    // player never reads half a file.
    let stem = std::path::Path::new(&media_path).with_extension("");
    let suffix = format!(
        "{language}{}{}",
        if hi { ".hi" } else { "" },
        if forced { ".forced" } else { "" }
    );
    let out = format!("{}.{suffix}.srt", stem.display());
    let tmp = format!("{out}.{}.tmp", std::process::id());
    let written = async {
        tokio::fs::write(&tmp, &content).await?;
        tokio::fs::rename(&tmp, &out).await
    }
    .await;
    if let Err(err) = written {
        tracing::warn!(error = %err, "could not write a grabbed subtitle");
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Downloaded file was not a valid subtitle.",
        )
        .await;
    }
    if let Err(err) = um_db::queries::subtitles::set_status(
        &state.pool,
        want_id,
        "downloaded",
        Some(file_id),
        Some(&out),
        now_ms(),
    )
    .await
    {
        return server_error("recording a grabbed subtitle", err);
    }

    let tags: Vec<&str> = [forced.then_some("Forced"), hi.then_some("HI")]
        .into_iter()
        .flatten()
        .collect();
    let upper = language.to_uppercase();
    let label = if tags.is_empty() {
        upper
    } else {
        format!("{upper} ({})", tags.join(", "))
    };
    Json(json!({
        "wantId": want_id,
        "label": label,
        "language": language,
        "forced": forced,
        "remaining": link.remaining,
    }))
    .into_response()
}
