//! Concurrent fan-out across every searchable indexer.
//!
//! Port of `searchAllIndexers`. The shape is the same as the old app's version — bounded concurrency,
//! per-indexer timeout, skip anything in backoff, dedupe, sort by seeders — with the resilience
//! parts made explicit rather than emergent:
//!
//! * Concurrency is bounded by `buffer_unordered`, so a scan opens at most
//!   [`FanOut::concurrency`] sockets at a time (3 by default, matching `createLimit(3)`).
//! * Every client is wrapped in `tokio::time::timeout` at its own
//!   [`um_clients::indexer::IndexerClient::timeout`], so one hung tracker cannot stall the scan even if the client's
//!   internal timeout fails to fire.
//! * Failures feed a per-indexer circuit breaker; an open breaker skips the indexer entirely, with
//!   no socket opened and no wait incurred.
//!
//! Every outcome is recorded per indexer, so `/search` can report what actually ran and the
//! metrics can be labelled without a second pass.

use std::sync::Arc;
use std::time::Instant;

use futures::stream::{self, StreamExt};
use sqlx::SqlitePool;
use tracing::{debug, info, warn};
use um_clients::indexer::{
    dedupe_and_sort, ClientRegistry, DedupeMode, IndexerError, ReleaseRanker, SearchParams,
    SearchResult, SeederRanker,
};
use um_models::Indexer;

use crate::breaker::{now_ms, BreakerState, CircuitBreaker, RateLimiter};
use crate::metrics;

/// Matches `createLimit(3)` in the old app fan-out.
pub const DEFAULT_CONCURRENCY: usize = 3;

/// What happened to one indexer during a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexerOutcome {
    Ok { results: usize },
    Failed { kind: &'static str, message: String },
    Skipped { reason: &'static str },
}

#[derive(Debug, Clone)]
pub struct IndexerReport {
    pub id: i64,
    pub name: String,
    pub search_type: String,
    pub duration_ms: u64,
    pub outcome: IndexerOutcome,
}

/// What one [`FanOut::probe`] came back with. Not an `IndexerReport`: a report says what the
/// fan-out decided to do about an indexer, and a probe decides nothing.
#[derive(Debug, Clone)]
pub enum Probe {
    Answered {
        results: Vec<SearchResult>,
        duration_ms: u64,
    },
    Failed {
        message: String,
        duration_ms: u64,
    },
}

#[derive(Debug, Clone)]
pub struct SearchOutcome {
    pub results: Vec<SearchResult>,
    pub reports: Vec<IndexerReport>,
    pub duration_ms: u64,
}

impl SearchOutcome {
    pub fn searched(&self) -> usize {
        self.reports
            .iter()
            .filter(|r| !matches!(r.outcome, IndexerOutcome::Skipped { .. }))
            .count()
    }
}

pub struct FanOut {
    registry: ClientRegistry,
    breaker: Arc<CircuitBreaker>,
    limiter: RateLimiter,
    concurrency: usize,
    dedupe_mode: DedupeMode,
    /// Where the daily query allowance is counted and each search's outcome is recorded.
    database: Option<SqlitePool>,
    /// The ranking stage a plain [`FanOut::search`] uses. [`SeederRanker`] by default, which is
    /// TS-identical; a caller that wants quality ordering passes its own to
    /// [`FanOut::search_with_ranker`] rather than changing this.
    ranker: Arc<dyn ReleaseRanker>,
}

impl FanOut {
    pub fn new(registry: ClientRegistry) -> Self {
        Self {
            registry,
            breaker: Arc::new(CircuitBreaker::new()),
            limiter: RateLimiter::new(),
            concurrency: DEFAULT_CONCURRENCY,
            dedupe_mode: DedupeMode::default(),
            database: None,
            ranker: Arc::new(SeederRanker),
        }
    }

    pub fn with_concurrency(mut self, n: usize) -> Self {
        self.concurrency = n.max(1);
        self
    }

    /// Count daily queries in, and record each search's outcome on, the `indexers` rows of this
    /// database. Without it neither happens.
    pub fn with_database(mut self, pool: SqlitePool) -> Self {
        self.database = Some(pool);
        self
    }

    pub fn with_dedupe_mode(mut self, mode: DedupeMode) -> Self {
        self.dedupe_mode = mode;
        self
    }

    /// Replace the default ranking stage for every search this fan-out runs.
    pub fn with_ranker(mut self, ranker: Arc<dyn ReleaseRanker>) -> Self {
        self.ranker = ranker;
        self
    }

    pub fn breaker(&self) -> &Arc<CircuitBreaker> {
        &self.breaker
    }

    pub fn concurrency(&self) -> usize {
        self.concurrency
    }

    /// Fan out to every indexer given, then dedupe, sort and rank the merged results.
    ///
    /// Never fails as a whole: a broken indexer produces a report entry, not an error return. The
    /// caller gets whatever the healthy indexers returned, which is the behaviour the search UI
    /// depends on.
    pub async fn search(&self, indexers: &[Indexer], params: &SearchParams) -> SearchOutcome {
        self.search_with_ranker(indexers, params, self.ranker.as_ref())
            .await
    }

    /// [`FanOut::search`] with the ranking stage chosen per request.
    ///
    /// Ranking is the one stage a caller may reasonably want to vary — automation wants quality
    /// ordering, a comparison against the old app wants the old app ordering — and it is pure, so it does not justify
    /// a second fan-out with its own circuit-breaker and rate-limiter state.
    pub async fn search_with_ranker(
        &self,
        indexers: &[Indexer],
        params: &SearchParams,
        ranker: &dyn ReleaseRanker,
    ) -> SearchOutcome {
        let started = Instant::now();
        let now = now_ms();

        for indexer in indexers {
            self.breaker.seed(indexer);
        }

        // The futures are built in a plain loop rather than a `.map()` closure: a closure taking
        // `&Indexer` and returning a future that borrows it has to satisfy a higher-ranked bound
        // that rustc will not accept here.
        let mut pending = Vec::with_capacity(indexers.len());
        for indexer in indexers {
            pending.push(self.search_one(indexer, params, now));
        }
        let per_indexer: Vec<(IndexerReport, Vec<SearchResult>)> = stream::iter(pending)
            .buffer_unordered(self.concurrency)
            .collect()
            .await;

        let mut reports = Vec::with_capacity(per_indexer.len());
        let mut all = Vec::new();
        for (report, results) in per_indexer {
            reports.push(report);
            all.extend(results);
        }
        // Report order follows the input (ORDER BY name from um-db), not completion order.
        reports.sort_by(|a, b| a.name.cmp(&b.name));

        let merged = dedupe_and_sort(all, self.dedupe_mode);
        let results = ranker.rank(params, merged);

        let duration = started.elapsed();
        metrics::record_search(duration);
        info!(
            indexers = indexers.len(),
            searched = reports
                .iter()
                .filter(|r| !matches!(r.outcome, IndexerOutcome::Skipped { .. }))
                .count(),
            results = results.len(),
            duration_ms = duration.as_millis() as u64,
            "fan-out search complete"
        );

        SearchOutcome {
            results,
            reports,
            duration_ms: duration.as_millis() as u64,
        }
    }

    /// The admin "test" for one indexer, **recording nothing**: the client's own health check
    /// (a caps probe for Torznab, a real search for the native adapters) under its own timeout.
    /// The breaker, the rate limiter and the health columns are untouched, for the same reason
    /// [`FanOut::probe`] leaves them alone; the caller decides what to write.
    pub async fn health(&self, indexer: &Indexer) -> um_clients::indexer::IndexerHealth {
        use um_clients::indexer::{HealthStatus, IndexerHealth};
        let started = Instant::now();
        let client = match self.registry.build(indexer) {
            Ok(client) => client,
            Err(err) => {
                return IndexerHealth {
                    status: HealthStatus::Error,
                    response_time_ms: started.elapsed().as_millis() as u64,
                    result_count: None,
                    error_message: Some(err.to_string()),
                    categories: None,
                }
            }
        };
        let timeout = client.timeout();
        match tokio::time::timeout(timeout, client.health()).await {
            Ok(health) => health,
            Err(_) => IndexerHealth {
                status: HealthStatus::Error,
                response_time_ms: started.elapsed().as_millis() as u64,
                result_count: None,
                error_message: Some(format!("timed out after {}ms", timeout.as_millis())),
                categories: None,
            },
        }
    }

    /// One search against one indexer, **recording nothing**.
    ///
    /// The circuit breaker and the rate limiter are deliberately not consulted and not updated. This
    /// exists for the admin comparison, whose whole purpose is to read those signals — a probe that
    /// spent rate-limit tokens or tripped a breaker would corrupt the evidence it was gathering, and
    /// an admin comparing two rows for the same tracker would be changing what they were measuring.
    /// It is therefore also safe to run repeatedly, which a comparison invites.
    ///
    /// The timeout is still the client's own: a hung tracker must not hold the request open.
    pub async fn probe(&self, indexer: &Indexer, params: &SearchParams) -> Probe {
        let started = Instant::now();
        let client = match self.registry.build(indexer) {
            Ok(client) => client,
            Err(err) => {
                return Probe::Failed {
                    message: err.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
        };

        let timeout = client.timeout();
        match tokio::time::timeout(timeout, client.search(params)).await {
            Ok(Ok(results)) => Probe::Answered {
                results,
                duration_ms: started.elapsed().as_millis() as u64,
            },
            Ok(Err(err)) => Probe::Failed {
                message: err.to_string(),
                duration_ms: started.elapsed().as_millis() as u64,
            },
            Err(_) => Probe::Failed {
                message: format!("timed out after {}ms", timeout.as_millis()),
                duration_ms: started.elapsed().as_millis() as u64,
            },
        }
    }

    /// Take one search from the indexer's daily allowance. `false` when there is none left.
    async fn take_daily_query(&self, indexer: &Indexer, now: i64) -> bool {
        let Some(pool) = &self.database else {
            return true;
        };
        match um_db::writes::indexers::take_daily_query(pool, indexer.id, now).await {
            Ok(taken) => taken,
            Err(err) => {
                warn!(indexer = %indexer.name, error = %err, "could not count a query");
                // An indexer with a limit is one whose account can be banned for going over it, so
                // a query that cannot be counted is not made. Without a limit nothing is at stake.
                indexer.rate_limit_queries_per_day == 0
            }
        }
    }

    /// Write an outcome to the indexer's row, for the admin list and for the next start.
    async fn record(&self, indexer: &Indexer, state: BreakerState, status: &str) {
        let Some(pool) = &self.database else {
            return;
        };
        if let Err(err) = um_db::writes::indexers::record_search_health(
            pool,
            indexer.id,
            state.consecutive_failures,
            state.disabled_until,
            status,
            now_ms(),
        )
        .await
        {
            warn!(indexer = %indexer.name, error = %err, "could not record the indexer's health");
        }
    }

    async fn search_one(
        &self,
        indexer: &Indexer,
        params: &SearchParams,
        now: i64,
    ) -> (IndexerReport, Vec<SearchResult>) {
        let started = Instant::now();
        let report = |outcome: IndexerOutcome, started: Instant| IndexerReport {
            id: indexer.id,
            name: indexer.name.clone(),
            search_type: indexer.search_type.clone(),
            duration_ms: started.elapsed().as_millis() as u64,
            outcome,
        };

        // An indexer in backoff costs nothing: no client, no socket, no wait.
        let open = self.breaker.is_open(indexer.id, now);
        metrics::set_circuit_open(&indexer.name, open);
        if open {
            debug!(indexer = %indexer.name, "skipped: circuit open");
            metrics::record_skipped(&indexer.name, "circuit_open");
            return (
                report(
                    IndexerOutcome::Skipped {
                        reason: "circuit_open",
                    },
                    started,
                ),
                Vec::new(),
            );
        }

        // Throttling is not a failure, so it never feeds the breaker.
        if !self
            .limiter
            .try_consume(indexer.id, indexer.rate_limit_per_min, now)
        {
            debug!(indexer = %indexer.name, "skipped: rate limited");
            metrics::record_skipped(&indexer.name, "rate_limited");
            return (
                report(
                    IndexerOutcome::Skipped {
                        reason: "rate_limited",
                    },
                    started,
                ),
                Vec::new(),
            );
        }

        let client = match self.registry.build(indexer) {
            Ok(client) => client,
            Err(err) => {
                // A search type with no client is a configuration gap, not a tracker fault:
                // report it and leave the breaker alone.
                warn!(indexer = %indexer.name, error = %err, "no client for this indexer");
                metrics::record_skipped(&indexer.name, "unsupported");
                return (
                    report(
                        IndexerOutcome::Skipped {
                            reason: "unsupported",
                        },
                        started,
                    ),
                    Vec::new(),
                );
            }
        };

        // The daily allowance, counted last so a search that is not made does not spend one.
        // Skipping is not a failure.
        if !self.take_daily_query(indexer, now).await {
            debug!(indexer = %indexer.name, "skipped: daily query limit reached");
            metrics::record_skipped(&indexer.name, "daily_limit");
            return (
                report(
                    IndexerOutcome::Skipped {
                        reason: "daily_limit",
                    },
                    started,
                ),
                Vec::new(),
            );
        }

        let timeout = client.timeout();
        let outcome = match tokio::time::timeout(timeout, client.search(params)).await {
            Ok(Ok(results)) => Ok(results),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(IndexerError::Timeout {
                label: indexer.name.clone(),
                timeout_ms: timeout.as_millis() as u64,
            }),
        };

        let elapsed = started.elapsed();
        match outcome {
            Ok(results) => {
                let state = self.breaker.record_success(indexer.id);
                self.record(indexer, state, "ok").await;
                metrics::set_circuit_open(&indexer.name, false);
                metrics::record_success(
                    &indexer.name,
                    &indexer.search_type,
                    elapsed,
                    results.len(),
                );
                debug!(indexer = %indexer.name, results = results.len(), "search ok");
                let count = results.len();
                (
                    report(IndexerOutcome::Ok { results: count }, started),
                    results,
                )
            }
            Err(err) => {
                let (state, just_opened) = self.breaker.record_failure(indexer.id, now);
                self.record(indexer, state, "error").await;
                metrics::record_failure(&indexer.name, &indexer.search_type, elapsed, err.kind());
                metrics::set_circuit_open(&indexer.name, state.is_open_at(now));
                if just_opened {
                    metrics::record_circuit_opened(&indexer.name);
                    warn!(
                        indexer = %indexer.name,
                        failures = state.consecutive_failures,
                        disabled_until = state.disabled_until,
                        "circuit opened"
                    );
                } else {
                    warn!(indexer = %indexer.name, error = %err, "search failed");
                }
                (
                    report(
                        IndexerOutcome::Failed {
                            kind: err.kind(),
                            message: err.to_string(),
                        },
                        started,
                    ),
                    Vec::new(),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use um_clients::indexer::{blank_indexer, IndexerClient, Result as ClientResult};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    /// A Torznab feed with one item, so a mock indexer can return a known hash and seeder count.
    fn feed(hash: &str, seeders: u32) -> String {
        format!(
            r#"<rss xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item>
                <title>Some.Release.1080p</title>
                <guid>https://tracker.test/{hash}</guid>
                <link>https://tracker.test/{hash}.torrent</link>
                <size>1000</size>
                <torznab:attr name="infohash" value="{hash}"/>
                <torznab:attr name="seeders" value="{seeders}"/>
            </item></channel></rss>"#
        )
    }

    fn row(id: i64, name: &str, url: &str) -> Indexer {
        Indexer {
            id,
            name: name.to_string(),
            torznab_url: url.to_string(),
            ..blank_indexer()
        }
    }

    async fn mock_indexer(
        id: i64,
        name: &str,
        template: ResponseTemplate,
    ) -> (MockServer, Indexer) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(template)
            .mount(&server)
            .await;
        let indexer = row(id, name, &format!("{}/api", server.uri()));
        (server, indexer)
    }

    fn registry() -> ClientRegistry {
        ClientRegistry::new(reqwest::Client::new())
    }

    fn params() -> SearchParams {
        SearchParams {
            q: Some("release".to_string()),
            ..SearchParams::default()
        }
    }

    fn outcome_for<'a>(outcome: &'a SearchOutcome, name: &str) -> &'a IndexerOutcome {
        &outcome
            .reports
            .iter()
            .find(|r| r.name == name)
            .expect("report for indexer")
            .outcome
    }

    /// A client that never answers, to prove the fan-out's own timeout fires even when a client's
    /// internal one does not.
    struct HungClient(Indexer);

    #[async_trait]
    impl IndexerClient for HungClient {
        fn id(&self) -> i64 {
            self.0.id
        }
        fn name(&self) -> &str {
            &self.0.name
        }
        fn search_type(&self) -> &str {
            &self.0.search_type
        }
        fn timeout(&self) -> Duration {
            Duration::from_millis(100)
        }
        async fn search(&self, _params: &SearchParams) -> ClientResult<Vec<SearchResult>> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn one_dead_tracker_does_not_stall_or_empty_a_scan() {
        let (_ok_server, healthy) = mock_indexer(
            1,
            "Healthy",
            ResponseTemplate::new(200).set_body_string(feed(&"a".repeat(40), 10)),
        )
        .await;
        let (_bad_server, broken) = mock_indexer(2, "Broken", ResponseTemplate::new(503)).await;
        let hung = Indexer {
            search_type: "hung".to_string(),
            ..row(3, "Hung", "")
        };

        let mut registry = registry();
        registry.register("hung", |config, _http| Arc::new(HungClient(config)));
        let fanout = FanOut::new(registry);

        let started = Instant::now();
        let outcome = fanout.search(&[healthy, broken, hung], &params()).await;
        let elapsed = started.elapsed();

        assert_eq!(
            outcome.results.len(),
            1,
            "the healthy indexer still answers"
        );
        assert_eq!(outcome.searched(), 3);
        assert_eq!(
            outcome_for(&outcome, "Healthy"),
            &IndexerOutcome::Ok { results: 1 }
        );
        assert!(matches!(
            outcome_for(&outcome, "Broken"),
            IndexerOutcome::Failed { kind: "http", .. }
        ));
        assert!(matches!(
            outcome_for(&outcome, "Hung"),
            IndexerOutcome::Failed {
                kind: "timeout",
                ..
            }
        ));
        assert!(
            elapsed < Duration::from_secs(5),
            "a hung tracker stalled the scan: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn three_failures_open_the_circuit_and_later_scans_skip_the_indexer() {
        let (server, broken) = mock_indexer(1, "Broken", ResponseTemplate::new(500)).await;
        let fanout = FanOut::new(registry());
        let indexers = [broken];

        for _ in 0..3 {
            fanout.search(&indexers, &params()).await;
        }
        assert_eq!(
            server.received_requests().await.expect("requests").len(),
            3,
            "three real attempts before the breaker opens"
        );

        let outcome = fanout.search(&indexers, &params()).await;
        assert_eq!(
            outcome_for(&outcome, "Broken"),
            &IndexerOutcome::Skipped {
                reason: "circuit_open"
            }
        );
        assert_eq!(outcome.searched(), 0);
        assert_eq!(
            server.received_requests().await.expect("requests").len(),
            3,
            "an open circuit costs no request at all"
        );
        assert!(fanout.breaker().is_open(1, now_ms()));
    }

    #[tokio::test]
    async fn a_success_closes_the_circuit_again() {
        let (_server, broken) = mock_indexer(1, "Flaky", ResponseTemplate::new(500)).await;
        let fanout = FanOut::new(registry());
        fanout.search(&[broken], &params()).await;
        fanout.search(&[row(1, "Flaky", "")], &params()).await;
        assert_eq!(fanout.breaker().state(1).consecutive_failures, 2);

        let (_ok_server, healthy) = mock_indexer(
            1,
            "Flaky",
            ResponseTemplate::new(200).set_body_string(feed(&"b".repeat(40), 1)),
        )
        .await;
        fanout.search(&[healthy], &params()).await;
        assert_eq!(fanout.breaker().state(1).consecutive_failures, 0);
    }

    #[tokio::test]
    async fn concurrency_is_bounded() {
        let mut indexers = Vec::new();
        let mut servers = Vec::new();
        for id in 1..=6 {
            let (server, indexer) = mock_indexer(
                id,
                &format!("Indexer {id}"),
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(150))
                    .set_body_string(feed(&format!("{id:040}"), 5)),
            )
            .await;
            servers.push(server);
            indexers.push(indexer);
        }

        let fanout = FanOut::new(registry()).with_concurrency(2);
        let started = Instant::now();
        let outcome = fanout.search(&indexers, &params()).await;
        let elapsed = started.elapsed();

        assert_eq!(outcome.results.len(), 6);
        // Six 150 ms requests, two at a time, cannot finish faster than three rounds.
        assert!(
            elapsed >= Duration::from_millis(400),
            "concurrency was not bounded: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn results_are_deduplicated_across_indexers_and_sorted_by_seeders() {
        let hash = "c".repeat(40);
        let (_a, first) = mock_indexer(
            1,
            "A",
            ResponseTemplate::new(200).set_body_string(feed(&hash, 5)),
        )
        .await;
        let (_b, second) = mock_indexer(
            2,
            "B",
            ResponseTemplate::new(200).set_body_string(feed(&hash, 50)),
        )
        .await;
        let (_c, third) = mock_indexer(
            3,
            "C",
            ResponseTemplate::new(200).set_body_string(feed(&"d".repeat(40), 9)),
        )
        .await;

        let outcome = FanOut::new(registry())
            .search(&[first, second, third], &params())
            .await;

        assert_eq!(outcome.results.len(), 2);
        assert_eq!(outcome.results[0].info_hash, hash);
        assert_eq!(outcome.results[0].seeders, 50);
        assert_eq!(outcome.results[1].seeders, 9);
    }

    #[tokio::test]
    async fn a_rate_limited_indexer_is_skipped_without_being_penalised() {
        let (server, indexer) = mock_indexer(
            1,
            "Throttled",
            ResponseTemplate::new(200).set_body_string(feed(&"e".repeat(40), 1)),
        )
        .await;
        let indexer = Indexer {
            rate_limit_per_min: 1,
            ..indexer
        };
        let fanout = FanOut::new(registry());

        let first = fanout
            .search(std::slice::from_ref(&indexer), &params())
            .await;
        assert_eq!(
            outcome_for(&first, "Throttled"),
            &IndexerOutcome::Ok { results: 1 }
        );

        let second = fanout.search(&[indexer], &params()).await;
        assert_eq!(
            outcome_for(&second, "Throttled"),
            &IndexerOutcome::Skipped {
                reason: "rate_limited"
            }
        );
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
        assert_eq!(
            fanout.breaker().state(1).consecutive_failures,
            0,
            "throttling is not a failure"
        );
    }

    #[tokio::test]
    async fn an_unported_native_adapter_is_skipped_not_failed() {
        let indexer = Indexer {
            search_type: "yts".to_string(),
            ..row(1, "YTS", "")
        };
        let fanout = FanOut::new(registry());
        let outcome = fanout.search(&[indexer], &params()).await;

        assert_eq!(
            outcome_for(&outcome, "YTS"),
            &IndexerOutcome::Skipped {
                reason: "unsupported"
            }
        );
        assert_eq!(fanout.breaker().state(1).consecutive_failures, 0);
    }

    #[tokio::test]
    async fn a_row_already_in_backoff_is_skipped_on_the_first_sight() {
        let (server, indexer) = mock_indexer(
            1,
            "Backed off",
            ResponseTemplate::new(200).set_body_string(feed(&"f".repeat(40), 1)),
        )
        .await;
        let indexer = Indexer {
            consecutive_failures: 4,
            disabled_until: Some(now_ms() + 60_000),
            ..indexer
        };

        let outcome = FanOut::new(registry()).search(&[indexer], &params()).await;
        assert_eq!(
            outcome_for(&outcome, "Backed off"),
            &IndexerOutcome::Skipped {
                reason: "circuit_open"
            }
        );
        assert!(server
            .received_requests()
            .await
            .expect("requests")
            .is_empty());
    }
}
