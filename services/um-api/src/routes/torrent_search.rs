//! Manual torrent search for signed-in users: `/api/torrent-search` (scored, gated, flagged, for the
//! pick-a-release dialog) and `/api/torznab/search` (the raw fan-out).
//!
//! Both ask um-indexer, which owns the adapters and the breaker. Both come back most-seeded first,
//! as the reference's do: the user is choosing by eye here, so nothing is hard-rejected, only
//! annotated. Neither sends a download link, only a reference to it ([`crate::links`]).

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::RequireUser;
use um_clients::indexer::{SearchParams, SearchResult};
use um_rank::{Candidate, MediaType};

use crate::routes::{error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/torrent-search", get(torrent_search))
        .route("/api/torznab/search", get(torznab_search))
}

#[derive(Debug, Default, Deserialize)]
pub struct TorrentSearchQuery {
    q: Option<String>,
    r#type: Option<String>,
}

fn by_seeders(results: &mut [SearchResult]) {
    results.sort_by_key(|result| std::cmp::Reverse(result.seeders));
}

/// `GET /api/torrent-search?q=&type=movie|tv` — every indexer's answer, each release scored,
/// gated and checked for a fake 4K. An empty query is an empty list, not an error.
async fn torrent_search(
    State(state): State<Arc<AppState>>,
    RequireUser(_session): RequireUser,
    Query(query): Query<TorrentSearchQuery>,
) -> Response {
    let q = query.q.as_deref().unwrap_or("").trim().to_owned();
    if q.is_empty() {
        return Json(json!({ "results": [] })).into_response();
    }
    let Some(indexer) = state.indexer.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The indexer service is not configured",
        );
    };
    let is_movie = query.r#type.as_deref() == Some("movie");
    let cats = match query.r#type.as_deref() {
        Some("movie") => Some("2000".to_owned()),
        Some("tv") => Some("5000".to_owned()),
        _ => None,
    };
    let params = SearchParams {
        q: Some(q),
        cats,
        ..SearchParams::default()
    };
    let mut results = match indexer.search(&params).await {
        Ok(results) => results,
        Err(err) => return server_error("searching the indexers", err),
    };
    by_seeders(&mut results);

    let media_type = if is_movie {
        MediaType::Movie
    } else {
        MediaType::Tv
    };
    let gates = match um_grab::gate_config(&state.pool, media_type).await {
        Ok(gates) => gates,
        Err(err) => return server_error("reading the gate settings", err),
    };
    let blocked = match um_grab::blocklist(&state.pool).await {
        Ok(blocked) => blocked,
        Err(err) => return server_error("reading the blocklist", err),
    };

    let scored: Vec<Value> = results
        .iter()
        .map(|result| {
            let meta = um_rank::parse_release_name(&result.title);
            let score = um_rank::parser::score_release(&meta, &[]).unwrap_or(0);
            let candidate = Candidate {
                title: &result.title,
                info_hash: &result.info_hash,
                size: result.size,
                seeders: result.seeders,
            };
            let upscale = um_rank::detect_suspicious_upscale(
                meta.resolution.as_deref(),
                media_type,
                result.size as f64,
                &result.title,
            );
            let mut row = serde_json::to_value(result).unwrap_or(Value::Null);
            if let Value::Object(map) = &mut row {
                map.insert("score".into(), json!(score));
                map.insert(
                    "gates".into(),
                    json!(um_rank::evaluate_gates(&candidate, gates, &blocked)),
                );
                map.insert("audioMode".into(), json!(meta.audio_mode));
                map.insert("upscaleWarning".into(), json!(upscale.reason));
            }
            row
        })
        .collect();
    Json(state.links.sealed(json!({ "results": scored }))).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct TorznabQuery {
    q: Option<String>,
    imdbid: Option<String>,
    cats: Option<String>,
    season: Option<String>,
    ep: Option<String>,
}

/// `GET /api/torznab/search` — the fan-out as it comes, with a count. Needs `q` or `imdbid`.
async fn torznab_search(
    State(state): State<Arc<AppState>>,
    RequireUser(_session): RequireUser,
    Query(query): Query<TorznabQuery>,
) -> Response {
    // `sp.get(...) ?? undefined` then `!q`: an empty parameter is as absent as a missing one.
    let present = |value: Option<String>| value.filter(|value| !value.is_empty());
    let (q, imdbid) = (present(query.q), present(query.imdbid));
    if q.is_none() && imdbid.is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "At least one of q or imdbid is required",
        );
    }
    let Some(indexer) = state.indexer.as_ref() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The indexer service is not configured",
        );
    };
    let params = SearchParams {
        q,
        imdbid,
        cats: query.cats,
        season: query.season,
        ep: query.ep,
    };
    match indexer.search(&params).await {
        Ok(mut results) => {
            by_seeders(&mut results);
            let count = results.len();
            let body = json!({ "results": results, "count": count });
            Json(state.links.sealed(body)).into_response()
        }
        Err(err) => server_error("searching the indexers", err),
    }
}
