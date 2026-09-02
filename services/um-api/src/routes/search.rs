//! `GET /api/search` — TMDB search as JSON.
//!
//! Not the `/search` page, which calls the same TMDB wrapper server-side and renders HTML. This
//! route exists for client components that want results without a navigation, and it is the only
//! thing in this module.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use um_clients::tmdb::{SearchKind, SearchPage};

use crate::routes::params::{clamp_or, js_number};
use crate::routes::server_error;
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/api/search", get(search))
}

#[derive(Debug, Default, Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
    r#type: Option<String>,
    page: Option<String>,
}

async fn search(State(state): State<Arc<AppState>>, Query(query): Query<SearchQuery>) -> Response {
    let text = query.q.unwrap_or_default();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        // 200 with an empty page, not 400. A search box that has been cleared is not an error, and
        // the UI binds the same shape either way.
        return Json(SearchPage {
            results: Vec::new(),
            total_results: 0,
            total_pages: 0,
            page: 1,
        })
        .into_response();
    }

    // The reference computes `Math.max(1, Number(page))` with no finite check, so `?page=abc`
    // becomes `NaN`, is stringified into the TMDB query as `page=NaN`, and comes back a 500.
    // Falling back to page 1 instead is a departure, recorded in PLAN.md.
    let page = clamp_or(
        js_number(query.page.as_deref().unwrap_or("1")),
        1,
        i64::MAX,
        1,
    );
    let kind = SearchKind::parse(query.r#type.as_deref().unwrap_or("all"));

    let Some(tmdb) = state.tmdb.as_ref() else {
        return server_error("searching TMDB", "TMDB_ACCESS_TOKEN not set");
    };

    match tmdb.search(trimmed, kind, page).await {
        Ok(page) => Json(page).into_response(),
        Err(err) => server_error("searching TMDB", err),
    }
}
