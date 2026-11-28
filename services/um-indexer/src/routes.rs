//! HTTP surface.
//!
//! `/search` takes the same parameters as the old app route it replaces and answers the same
//! questions, but it is not a copy of it. Authentication is absent: the old app's route gates on
//! `requireAuth`, and this service has no equivalent yet — wiring it is the first piece of the
//! um-api work, and until then this belongs on the internal network only.
//!
//! **Results come back ranked by quality**, which is the point of having a release-name parser at
//! all. Seeder order answers "what will download fastest"; it is what the old app returns, and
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
use axum::routing::{get, post};
use axum::{Json, Router};
use metrics_exporter_prometheus::PrometheusHandle;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tracing::error;
use um_clients::indexer::{QualityRanker, SearchParams, SearchResult, SeederRanker};

use crate::breaker::now_ms;
use crate::fanout::{FanOut, IndexerOutcome, Probe};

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
        .route("/compare", post(compare))
        .route("/test", post(test_indexer))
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

/// Empty strings are absent parameters. The old app route tests `!q`, so `?q=` never counted as a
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

    // The envelope says what the search actually did. The old app returned results and a count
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

/// Circuit-breaker state this process is holding. Not part of the old app contract — it exists for the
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

/// The body `POST /compare` takes.
#[derive(Debug, Deserialize)]
pub struct CompareBody {
    #[serde(rename = "indexerAId")]
    pub indexer_a_id: i64,
    #[serde(rename = "indexerBId")]
    pub indexer_b_id: i64,
    pub q: Option<String>,
    pub imdbid: Option<String>,
    pub cats: Option<String>,
}

/// `POST /compare` — run one search against two indexers and report both sides.
///
/// **Independent, with no merge and no dedupe.** The point is to decide which of two rows for the
/// same tracker — typically a native adapter against a plain Torznab entry — is worth keeping
/// enabled, and merging them would hide exactly the difference being looked for.
///
/// This lives here rather than in `um-api` because the probe has to reach the adapters directly
/// and bypass the circuit breaker and the rate limiter, and this service owns all three. See
/// [`FanOut::probe`].
async fn compare(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CompareBody>,
) -> impl IntoResponse {
    let params = SearchParams {
        q: present(body.q.clone()),
        imdbid: present(body.imdbid.clone()),
        cats: present(body.cats.clone()),
        season: None,
        ep: None,
    };
    if params.q.is_none() && params.imdbid.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "At least one of q or imdbid is required" })),
        );
    }

    let mut sides = Vec::with_capacity(2);
    for id in [body.indexer_a_id, body.indexer_b_id] {
        match um_db::queries::indexers::by_id(&state.pool, id).await {
            Ok(Some(indexer)) => sides.push(indexer),
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Indexer not found" })),
                )
            }
            Err(err) => {
                error!(error = %err, "could not load an indexer to compare");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "Could not load indexers" })),
                );
            }
        }
    }

    // Both sides at once: a comparison of response times is only fair if neither waited for the
    // other, and sequential probes would make the second look slower on a busy host.
    let (probe_a, probe_b) = tokio::join!(
        state.fanout.probe(&sides[0], &params),
        state.fanout.probe(&sides[1], &params)
    );

    let a = side_result(&sides[0], &probe_a);
    let b = side_result(&sides[1], &probe_b);

    (
        StatusCode::OK,
        Json(json!({ "a": a, "b": b, "hashOverlapCount": hash_overlap(&probe_a, &probe_b) })),
    )
}

/// One side of a comparison, in the shape the admin page renders.
fn side_result(indexer: &um_models::Indexer, probe: &Probe) -> Value {
    let base = json!({
        "indexerId": indexer.id,
        "indexerName": indexer.name,
        "searchType": indexer.search_type,
    });
    let Value::Object(mut side) = base else {
        unreachable!("json! built an object")
    };
    match probe {
        Probe::Answered {
            results,
            duration_ms,
        } => {
            side.insert("status".into(), json!("ok"));
            side.insert("responseTimeMs".into(), json!(duration_ms));
            side.insert("resultCount".into(), json!(results.len()));
            side.insert("sample".into(), json!(sample(results)));
        }
        Probe::Failed {
            message,
            duration_ms,
        } => {
            side.insert("status".into(), json!("error"));
            side.insert("responseTimeMs".into(), json!(duration_ms));
            side.insert("errorMessage".into(), json!(message));
            side.insert("resultCount".into(), json!(0));
            side.insert("sample".into(), json!([]));
        }
    }
    Value::Object(side)
}

/// The five best-seeded results, which is what a human actually compares.
fn sample(results: &[SearchResult]) -> Vec<Value> {
    let mut ordered: Vec<&SearchResult> = results.iter().collect();
    // Stable, like the reference's `Array.prototype.sort`, so equal seeders keep feed order.
    ordered.sort_by_key(|result| std::cmp::Reverse(result.seeders));
    ordered
        .into_iter()
        .take(5)
        .map(|result| {
            json!({
                "title": result.title,
                "seeders": result.seeders,
                "leechers": result.leechers,
                "size": result.size,
                "hasHash": !result.info_hash.is_empty(),
            })
        })
        .collect()
}

/// How many of B's hashes A also returned, or `null` when the question is meaningless.
///
/// A tracker that publishes no infohashes — a download-URL-only feed — would otherwise score zero
/// overlap against everything and look like it shared nothing, when the truth is that the signal
/// does not exist for it. `null` says "not measurable" where `0` would say "measured, none".
fn hash_overlap(a: &Probe, b: &Probe) -> Option<usize> {
    let hashes = |probe: &Probe| -> Vec<String> {
        match probe {
            Probe::Answered { results, .. } => results
                .iter()
                .filter(|result| !result.info_hash.is_empty())
                .map(|result| result.info_hash.clone())
                .collect(),
            Probe::Failed { .. } => Vec::new(),
        }
    };
    let left: std::collections::HashSet<String> = hashes(a).into_iter().collect();
    let right = hashes(b);
    if left.is_empty() || right.is_empty() {
        return None;
    }
    Some(right.iter().filter(|hash| left.contains(*hash)).count())
}

/// `POST /test` — the admin "test" button for one indexer row, sent whole in the body.
///
/// The row comes from the caller rather than the database because activating an indexer tests
/// credentials that are not saved yet. Like `/compare`, it records nothing: no breaker, no rate
/// limit, no health columns. The caller decides what to write.
async fn test_indexer(
    State(state): State<Arc<AppState>>,
    Json(indexer): Json<um_models::Indexer>,
) -> impl IntoResponse {
    Json(state.fanout.health(&indexer).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(title: &str, seeders: u32, hash: &str) -> SearchResult {
        SearchResult {
            title: title.to_owned(),
            seeders,
            info_hash: hash.to_owned(),
            ..SearchResult::default()
        }
    }

    fn answered(results: Vec<SearchResult>) -> Probe {
        Probe::Answered {
            results,
            duration_ms: 1,
        }
    }

    #[test]
    fn the_sample_is_the_five_best_seeded() {
        let results: Vec<SearchResult> = (0..8).map(|n| result(&format!("r{n}"), n, "")).collect();
        let sample = sample(&results);
        let titles: Vec<&str> = sample
            .iter()
            .map(|r| r["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["r7", "r6", "r5", "r4", "r3"]);
        assert_eq!(sample[0]["hasHash"], false);
    }

    #[test]
    fn overlap_counts_bs_hashes_that_a_also_returned() {
        let a = answered(vec![result("x", 1, "h1"), result("y", 1, "h2")]);
        let b = answered(vec![
            result("x", 1, "h1"),
            result("z", 1, "h3"),
            result("w", 1, ""),
        ]);
        assert_eq!(hash_overlap(&a, &b), Some(1));
        // Measured and none shared is a zero, which is a different answer from unmeasurable.
        let c = answered(vec![result("q", 1, "h9")]);
        assert_eq!(hash_overlap(&a, &c), Some(0));
    }

    /// A download-URL-only tracker has no hashes, so overlap is not a signal for it — `null`,
    /// rather than a zero that would read as "shares nothing".
    #[test]
    fn overlap_is_unmeasurable_when_either_side_has_no_hashes() {
        let hashed = answered(vec![result("x", 1, "h1")]);
        let unhashed = answered(vec![result("x", 1, "")]);
        let failed = Probe::Failed {
            message: "down".to_owned(),
            duration_ms: 1,
        };
        assert_eq!(hash_overlap(&hashed, &unhashed), None);
        assert_eq!(hash_overlap(&unhashed, &hashed), None);
        assert_eq!(hash_overlap(&hashed, &failed), None);
    }
}
