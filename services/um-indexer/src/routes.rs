//! HTTP surface.
//!
//! `/search` reproduces the TS route `app/src/app/api/torznab/search/route.ts` exactly, down to
//! the `{ results, count }` envelope and the 400 message, because the cutover happens behind the
//! existing contract. Authentication is deliberately absent: the TS route gates on `requireAuth`,
//! and this service sits on the internal network behind the same gate at the proxy layer — wiring
//! Authentik forward-auth headers is Phase 4's job.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use metrics_exporter_prometheus::PrometheusHandle;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqlitePool;
use tracing::error;
use um_clients::indexer::SearchParams;

use crate::breaker::now_ms;
use crate::fanout::FanOut;

pub struct AppState {
    pub pool: SqlitePool,
    pub fanout: FanOut,
    pub metrics: PrometheusHandle,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics_endpoint))
        .route("/search", get(search))
        .route("/indexers/status", get(indexer_status))
        .with_state(state)
}

async fn health() -> &'static str {
    "ok"
}

async fn metrics_endpoint(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        state.metrics.render(),
    )
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub imdbid: Option<String>,
    pub cats: Option<String>,
    pub season: Option<String>,
    pub ep: Option<String>,
}

/// Empty strings are absent parameters. The TS route tests `!q`, so `?q=` never counted as a
/// query there either.
fn present(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

async fn search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> impl IntoResponse {
    let params = SearchParams {
        q: present(query.q),
        imdbid: present(query.imdbid),
        cats: present(query.cats),
        season: present(query.season),
        ep: present(query.ep),
    };

    if params.q.is_none() && params.imdbid.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "At least one of q or imdbid is required" })),
        );
    }

    let indexers = match um_db::queries::indexers::searchable(&state.pool, now_ms()).await {
        Ok(rows) => rows,
        Err(err) => {
            error!(error = %err, "could not load indexers");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Could not load indexers" })),
            );
        }
    };

    let outcome = state.fanout.search(&indexers, &params).await;

    (
        StatusCode::OK,
        Json(json!({
            "results": outcome.results,
            "count": outcome.results.len(),
        })),
    )
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BreakerStatus {
    id: i64,
    consecutive_failures: i64,
    disabled_until: Option<i64>,
    open: bool,
}

/// Circuit-breaker state this process is holding. Not part of the TS contract — it exists for the
/// deep-health endpoint in Phase 4 and for eyeballing a scan that came back thin.
async fn indexer_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let now = now_ms();
    let breakers: Vec<BreakerStatus> = state
        .fanout
        .breaker()
        .snapshot()
        .into_iter()
        .map(|(id, s)| BreakerStatus {
            id,
            consecutive_failures: s.consecutive_failures,
            disabled_until: s.disabled_until,
            open: s.is_open_at(now),
        })
        .collect();
    Json(json!({ "breakers": breakers }))
}
