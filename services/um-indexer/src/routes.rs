//! HTTP surface.
//!
//! `/search` takes the same parameters as the TypeScript route it replaces and answers the same
//! questions, but it is not a copy of it. Authentication is absent: the TS route gates on
//! `requireAuth`, and this service has no equivalent yet — wiring it is the first piece of the
//! um-api work, and until then this belongs on the internal network only.
//!
//! **Results come back ranked by quality**, which is the point of having a release-name parser at
//! all. Seeder order answers "what will download fastest"; it is what the TypeScript returns, and
//! it is why a heavily-seeded 480p CAM used to beat a lightly-seeded 2160p remux. `rank=seeders`
//! is still there for a caller that genuinely wants download speed.
//!
//! `collapse=title` stays opt-in, for its own reason rather than for compatibility: it *drops*
//! results, and it decides two rows are the same release by comparing parsed names rather than
//! proving it from an infohash.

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
use um_clients::indexer::{QualityRanker, SearchParams, SeederRanker};

use crate::breaker::now_ms;
use crate::fanout::{FanOut, IndexerOutcome};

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
    /// `quality` (the default) or `seeders`.
    pub rank: Option<String>,
    /// `title` collapses results that parse to the same release. Needs quality ranking, since it
    /// is the ranking stage that parses the names.
    pub collapse: Option<String>,
}

/// How a caller asked for results to be ordered. Anything unrecognised is a 400 rather than a
/// silent fallback: a typo in `rank` would otherwise return a different ordering than was asked
/// for and look like the ranker regressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ranking {
    Seeders,
    Quality { collapse_similar: bool },
}

impl Ranking {
    /// What to report back, so a caller knows which ordering it got without inferring it.
    fn name(self) -> &'static str {
        match self {
            Self::Seeders => "seeders",
            Self::Quality { .. } => "quality",
        }
    }
}

fn ranking_from(query: &SearchQuery) -> Result<Ranking, String> {
    let collapse = match query.collapse.as_deref() {
        None | Some("") | Some("none") => false,
        Some("title") => true,
        Some(other) => return Err(format!("Unknown collapse mode `{other}`; expected `title`")),
    };
    match query.rank.as_deref() {
        None | Some("") | Some("quality") => Ok(Ranking::Quality {
            collapse_similar: collapse,
        }),
        Some("seeders") => {
            if collapse {
                // Seeder order never parses a title, so there is nothing to compare two rows on.
                return Err(
                    "collapse=title needs quality ranking: collapsing compares parsed release names"
                        .to_string(),
                );
            }
            Ok(Ranking::Seeders)
        }
        Some(other) => Err(format!(
            "Unknown rank mode `{other}`; expected `quality` or `seeders`"
        )),
    }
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
        q: present(query.q.clone()),
        imdbid: present(query.imdbid.clone()),
        cats: present(query.cats.clone()),
        season: present(query.season.clone()),
        ep: present(query.ep.clone()),
    };

    if params.q.is_none() && params.imdbid.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "At least one of q or imdbid is required" })),
        );
    }

    let ranking = match ranking_from(&query) {
        Ok(ranking) => ranking,
        Err(message) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": message })));
        }
    };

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

    let outcome = match ranking {
        Ranking::Seeders => {
            state
                .fanout
                .search_with_ranker(&indexers, &params, &SeederRanker)
                .await
        }
        Ranking::Quality { collapse_similar } => {
            let ranker = QualityRanker::new().collapsing_similar_titles(collapse_similar);
            state
                .fanout
                .search_with_ranker(&indexers, &params, &ranker)
                .await
        }
    };

    // The envelope says what the search actually did. The TypeScript returned results and a count
    // and threw the rest away, so a caller could not tell a search of 24 indexers from one where
    // 20 were in backoff and four answered — both look like "some results".
    let searched = outcome.searched();
    let failed = outcome
        .reports
        .iter()
        .filter(|report| matches!(report.outcome, IndexerOutcome::Failed { .. }))
        .count();

    (
        StatusCode::OK,
        Json(json!({
            "results": outcome.results,
            "count": outcome.results.len(),
            "ranking": ranking.name(),
            "indexers": { "searched": searched, "failed": failed },
            "durationMs": outcome.duration_ms,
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
