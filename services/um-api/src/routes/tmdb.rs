//! The TMDB proxies: `/api/tmdb/trending`, `/api/tmdb/collections/search`,
//! `/api/tmdb/movie/{id}`, `/api/tmdb/tv/{id}` and `/api/tmdb/tv/{id}/season/{n}`.
//!
//! All five exist for one reason: the bearer token stays on this side. A page that fetched TMDB
//! directly would have to ship the token to the browser, so it asks this server and this server
//! asks TMDB.
//!
//! What they return is a projection, not TMDB's response — see `um_clients::tmdb::detail`. Each
//! route's failure behaviour is copied from the reference and they are **not** consistent with
//! each other; the season route in particular cannot report a failure at all.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use um_clients::tmdb::TrendingCategory;

use crate::routes::params::js_parse_int;
use crate::routes::{error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/tmdb/trending", get(trending))
        .route("/api/tmdb/collections/search", get(collections_search))
        .route("/api/tmdb/movie/{tmdb_id}", get(movie))
        .route("/api/tmdb/tv/{tmdb_id}", get(tv))
        .route("/api/tmdb/tv/{tmdb_id}/season/{season_number}", get(season))
}

/// The 500 the reference produces when `TMDB_ACCESS_TOKEN` is unset.
fn unconfigured() -> Response {
    server_error("calling TMDB", "TMDB_ACCESS_TOKEN not set")
}

/// A TMDB id from the path, or `None` for the non-numeric one the reference answers 400 to.
fn tmdb_id(raw: &str) -> Option<i64> {
    let parsed = js_parse_int(raw);
    parsed.is_finite().then_some(parsed as i64)
}

#[derive(Debug, Default, Deserialize)]
pub struct TrendingQuery {
    category: Option<String>,
    page: Option<String>,
}

/// A trending, popular or top-rated feed.
async fn trending(
    State(state): State<Arc<AppState>>,
    Query(query): Query<TrendingQuery>,
) -> Response {
    // Five categories, not the seven the client supports: `trending-movies` and `trending-tv` are
    // missing from the reference's allowlist and fall back to `trending` here as they do there.
    // See `TrendingCategory::parse_route_param`.
    let category = TrendingCategory::parse_route_param(query.category.as_deref().unwrap_or(""));
    // `parseInt(…) || 1`, so both `NaN` and `0` become 1. A negative page is passed through, as
    // the reference passes it through.
    let parsed = js_parse_int(query.page.as_deref().unwrap_or("1"));
    let page = if parsed.is_finite() && parsed != 0.0 {
        parsed as i64
    } else {
        1
    };

    let Some(tmdb) = state.tmdb.as_ref() else {
        return unconfigured();
    };
    match tmdb.trending(category, page).await {
        Ok(feed) => Json(feed).into_response(),
        Err(err) => server_error("reading a TMDB trending feed", err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct CollectionsQuery {
    q: Option<String>,
}

/// Collections matching a title.
///
/// Answers `[]` for an empty query and `[]` for a TMDB failure, which means a caller cannot tell
/// "no such collection" from "TMDB is down". That is the reference's behaviour; the picker this
/// backs is an optional enrichment on a form that works without it.
async fn collections_search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<CollectionsQuery>,
) -> Response {
    let text = query.q.unwrap_or_default();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Json(Vec::<serde_json::Value>::new()).into_response();
    }
    // Unlike the others: an unconfigured token is `[]` here too, because the reference's
    // `searchCollections` catches the "not set" throw along with everything else.
    let Some(tmdb) = state.tmdb.as_ref() else {
        return Json(Vec::<serde_json::Value>::new()).into_response();
    };
    Json(tmdb.search_collections(trimmed).await).into_response()
}

async fn movie(State(state): State<Arc<AppState>>, Path(raw_id): Path<String>) -> Response {
    let Some(id) = tmdb_id(&raw_id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let Some(tmdb) = state.tmdb.as_ref() else {
        return unconfigured();
    };
    match tmdb.movie_detail(id).await {
        Ok(detail) => Json(detail).into_response(),
        Err(err) => server_error("reading TMDB movie details", err),
    }
}

async fn tv(State(state): State<Arc<AppState>>, Path(raw_id): Path<String>) -> Response {
    let Some(id) = tmdb_id(&raw_id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id");
    };
    let Some(tmdb) = state.tmdb.as_ref() else {
        return unconfigured();
    };
    match tmdb.tv_detail(id).await {
        Ok(detail) => Json(detail).into_response(),
        Err(err) => server_error("reading TMDB show details", err),
    }
}

#[derive(Debug, Serialize)]
struct Episodes<T> {
    episodes: Vec<T>,
}

/// A season's episodes.
///
/// **This route cannot report a failure.** A bad TMDB response, an unreachable TMDB, or an unset
/// token all answer `200 { "episodes": [] }`, so a caller cannot tell an empty season from an
/// outage. It is the reference's behaviour and it is reproduced rather than fixed, because the
/// season accordion treats any non-200 as a hard error and would render a broken page where it
/// currently renders an empty one. A malformed id is still a 400 — that check runs before the
/// swallow, on both sides.
async fn season(
    State(state): State<Arc<AppState>>,
    Path((raw_id, raw_season)): Path<(String, String)>,
) -> Response {
    let (Some(id), Some(season_number)) = (tmdb_id(&raw_id), tmdb_id(&raw_season)) else {
        return error(StatusCode::BAD_REQUEST, "Invalid id or season number");
    };

    let Some(tmdb) = state.tmdb.as_ref() else {
        return Json(json!({ "episodes": [] })).into_response();
    };
    match tmdb.season_detail(id, season_number).await {
        Ok(episodes) => Json(Episodes { episodes }).into_response(),
        Err(err) => {
            tracing::warn!(error = %err, "reading a TMDB season; answering an empty episode list");
            Json(json!({ "episodes": [] })).into_response()
        }
    }
}
