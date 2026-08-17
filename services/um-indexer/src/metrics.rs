//! Prometheus metrics for um-indexer.
//!
//! "tracing + /metrics from day one" is a ground rule of the conversion, and this service is the
//! first one to have real numbers to export. Everything here lands in the existing Grafana stack,
//! so names follow the Prometheus conventions the current dashboards use: `_total` on counters,
//! base units (seconds, bytes) on everything else.
//!
//! Label cardinality is deliberately bounded. `indexer` is the indexer name (26 rows in the live
//! DB), `search_type` is one of a fixed set, and error labels come from
//! [`um_clients::indexer::IndexerError::kind`], never from a formatted message.

use std::time::Duration;

use metrics::{counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram};
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};

pub const SEARCHES_TOTAL: &str = "um_indexer_searches_total";
pub const SEARCH_DURATION: &str = "um_indexer_search_duration_seconds";
pub const REQUESTS_TOTAL: &str = "um_indexer_requests_total";
pub const REQUEST_DURATION: &str = "um_indexer_request_duration_seconds";
pub const RESULTS_TOTAL: &str = "um_indexer_results_total";
pub const ERRORS_TOTAL: &str = "um_indexer_errors_total";
pub const SKIPPED_TOTAL: &str = "um_indexer_skipped_total";
pub const CIRCUIT_OPENED_TOTAL: &str = "um_indexer_circuit_opened_total";
pub const CIRCUIT_OPEN: &str = "um_indexer_circuit_open";

/// Seconds. Wide upper end on purpose: the FlareSolverr-backed search types are allowed 40 s.
const DURATION_BUCKETS: &[f64] = &[
    0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 30.0, 45.0,
];

/// Install the Prometheus recorder and return the handle `/metrics` renders from.
///
/// Fails only if a recorder is already installed, which in practice means it was called twice.
pub fn init() -> Result<PrometheusHandle, metrics_exporter_prometheus::BuildError> {
    let handle = PrometheusBuilder::new()
        .set_buckets_for_metric(
            Matcher::Full(REQUEST_DURATION.to_string()),
            DURATION_BUCKETS,
        )?
        .set_buckets_for_metric(Matcher::Full(SEARCH_DURATION.to_string()), DURATION_BUCKETS)?
        .install_recorder()?;

    describe_counter!(SEARCHES_TOTAL, "Fan-out searches started");
    describe_histogram!(SEARCH_DURATION, "Wall time of a whole fan-out search");
    describe_counter!(REQUESTS_TOTAL, "Search requests per indexer, by outcome");
    describe_histogram!(REQUEST_DURATION, "Per-indexer search latency");
    describe_counter!(RESULTS_TOTAL, "Releases returned per indexer, before dedup");
    describe_counter!(ERRORS_TOTAL, "Per-indexer failures, by error kind");
    describe_counter!(
        SKIPPED_TOTAL,
        "Indexers skipped without a request, by reason"
    );
    describe_counter!(
        CIRCUIT_OPENED_TOTAL,
        "Times an indexer's circuit breaker moved from closed to open"
    );
    describe_gauge!(CIRCUIT_OPEN, "1 while an indexer is in backoff, else 0");

    Ok(handle)
}

pub fn record_search(duration: Duration) {
    counter!(SEARCHES_TOTAL).increment(1);
    histogram!(SEARCH_DURATION).record(duration.as_secs_f64());
}

pub fn record_success(indexer: &str, search_type: &str, duration: Duration, results: usize) {
    counter!(REQUESTS_TOTAL,
        "indexer" => indexer.to_string(),
        "search_type" => search_type.to_string(),
        "outcome" => "success")
    .increment(1);
    histogram!(REQUEST_DURATION, "indexer" => indexer.to_string()).record(duration.as_secs_f64());
    counter!(RESULTS_TOTAL, "indexer" => indexer.to_string()).increment(results as u64);
}

pub fn record_failure(indexer: &str, search_type: &str, duration: Duration, kind: &'static str) {
    counter!(REQUESTS_TOTAL,
        "indexer" => indexer.to_string(),
        "search_type" => search_type.to_string(),
        "outcome" => "error")
    .increment(1);
    histogram!(REQUEST_DURATION, "indexer" => indexer.to_string()).record(duration.as_secs_f64());
    counter!(ERRORS_TOTAL, "indexer" => indexer.to_string(), "kind" => kind).increment(1);
}

pub fn record_skipped(indexer: &str, reason: &'static str) {
    counter!(SKIPPED_TOTAL, "indexer" => indexer.to_string(), "reason" => reason).increment(1);
}

pub fn record_circuit_opened(indexer: &str) {
    counter!(CIRCUIT_OPENED_TOTAL, "indexer" => indexer.to_string()).increment(1);
}

pub fn set_circuit_open(indexer: &str, open: bool) {
    gauge!(CIRCUIT_OPEN, "indexer" => indexer.to_string()).set(if open { 1.0 } else { 0.0 });
}
