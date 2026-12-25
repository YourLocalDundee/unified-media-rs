//! End-to-end tests for the HTTP surface: a real listener, a real (throwaway) database, and a
//! mock tracker. No live indexer is contacted.

use std::sync::{Arc, OnceLock};

use metrics_exporter_prometheus::PrometheusHandle;
use um_clients::indexer::ClientRegistry;
use um_db::testing::TestDb;
use um_indexer::{router, AppState, FanOut};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const FEED: &str = r#"<rss xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item>
    <title>Some.Release.2024.1080p.WEB-DL</title>
    <guid>https://tracker.test/1</guid>
    <link>https://tracker.test/1.torrent</link>
    <size>2147483648</size>
    <torznab:attr name="infohash" value="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"/>
    <torznab:attr name="seeders" value="12"/>
    <torznab:attr name="leechers" value="3"/>
</item></channel></rss>"#;

/// The Prometheus recorder is global and can only be installed once per test binary.
fn metrics_handle() -> PrometheusHandle {
    static HANDLE: OnceLock<PrometheusHandle> = OnceLock::new();
    HANDLE
        .get_or_init(|| um_indexer::metrics::init().expect("install recorder"))
        .clone()
}

struct Harness {
    base: String,
    _db: TestDb,
    tracker: MockServer,
}

impl Harness {
    /// Start the service against a throwaway database holding one Torznab indexer that points at a
    /// mock tracker.
    async fn start(tracker_response: ResponseTemplate) -> Harness {
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(tracker_response)
            .mount(&tracker)
            .await;

        let db = TestDb::new().await.expect("test database");
        sqlx::query(
            "INSERT INTO indexers (name, torznab_url, api_key, enabled, search_type)
             VALUES (?, ?, '', 1, 'torznab')",
        )
        .bind("Mock Tracker")
        .bind(format!("{}/api", tracker.uri()))
        .execute(db.pool())
        .await
        .expect("seed indexer");

        let state = Arc::new(AppState {
            pool: db.pool().clone(),
            fanout: FanOut::new(ClientRegistry::new(reqwest::Client::new()))
                .with_database(db.pool().clone()),
            metrics: metrics_handle(),
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, router(state)).await.expect("serve");
        });

        Harness {
            base: format!("http://{addr}"),
            _db: db,
            tracker,
        }
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        reqwest::get(format!("{}{}", self.base, path))
            .await
            .expect("request")
    }
}

#[tokio::test]
async fn health_is_ok() {
    let harness = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;
    let res = harness.get("/health").await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.text().await.expect("body"), "ok");
}

#[tokio::test]
async fn search_requires_a_query_or_an_imdb_id() {
    let harness = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;

    let res = harness.get("/search").await;
    assert_eq!(res.status(), 400);
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(body["error"], "At least one of q or imdbid is required");

    // An empty q is an absent q, same as the old app's route's falsy check.
    let res = harness.get("/search?q=").await;
    assert_eq!(res.status(), 400);

    assert!(
        harness
            .tracker
            .received_requests()
            .await
            .expect("requests")
            .is_empty(),
        "a rejected request must not reach any tracker"
    );
}

#[tokio::test]
async fn search_returns_the_ts_envelope() {
    let harness = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;

    let res = harness.get("/search?q=some.release").await;
    assert_eq!(res.status(), 200);
    let body: serde_json::Value = res.json().await.expect("json");

    assert_eq!(body["count"], 1);
    let first = &body["results"][0];
    assert_eq!(first["title"], "Some.Release.2024.1080p.WEB-DL");
    assert_eq!(first["infoHash"], "a".repeat(40));
    assert_eq!(first["seeders"], 12);
    assert_eq!(first["leechers"], 3);
    assert_eq!(first["size"], 2_147_483_648u64);
    assert_eq!(first["indexerName"], "Mock Tracker");
    assert!(first.get("guid").is_none(), "internal fields stay internal");
}

#[tokio::test]
async fn a_failing_tracker_yields_an_empty_result_set_not_an_error() {
    let harness = Harness::start(ResponseTemplate::new(503)).await;

    let res = harness.get("/search?q=anything").await;
    assert_eq!(res.status(), 200);
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(body["count"], 0);

    let status: serde_json::Value = harness
        .get("/indexers/status")
        .await
        .json()
        .await
        .expect("json");
    assert_eq!(status["breakers"][0]["consecutiveFailures"], 1);
    assert_eq!(status["breakers"][0]["open"], false);
}

#[tokio::test]
async fn metrics_are_real_numbers_not_a_stub() {
    let harness = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;
    harness.get("/search?q=some.release").await;

    let res = harness.get("/metrics").await;
    assert_eq!(res.status(), 200);
    assert!(res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .starts_with("text/plain"));

    let body = res.text().await.expect("body");
    for expected in [
        "um_indexer_searches_total",
        "um_indexer_search_duration_seconds",
        "um_indexer_requests_total",
        "um_indexer_request_duration_seconds",
        "um_indexer_results_total",
    ] {
        assert!(body.contains(expected), "missing {expected} in:\n{body}");
    }
    assert!(
        body.contains(r#"indexer="Mock Tracker""#),
        "per-indexer labels missing in:\n{body}"
    );
    assert!(
        body.contains("um_indexer_requests_total{indexer=\"Mock Tracker\",outcome=\"success\",search_type=\"torznab\"} 1")
            || body.contains("outcome=\"success\""),
        "success outcome missing in:\n{body}"
    );
}

/// Two releases of one film where seeder order and quality order disagree, so the ranking mode is
/// visible in the response rather than inferred.
const MIXED_QUALITY_FEED: &str = r#"<rss xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel>
<item>
    <title>A.Film.2019.480p.CAM.x264-JUNK</title>
    <guid>https://tracker.test/cam</guid>
    <link>https://tracker.test/cam.torrent</link>
    <size>734003200</size>
    <torznab:attr name="infohash" value="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"/>
    <torznab:attr name="seeders" value="5000"/>
</item>
<item>
    <title>A.Film.2019.2160p.BluRay.REMUX.x265-GRP</title>
    <guid>https://tracker.test/remux</guid>
    <link>https://tracker.test/remux.torrent</link>
    <size>64424509440</size>
    <torznab:attr name="infohash" value="cccccccccccccccccccccccccccccccccccccccc"/>
    <torznab:attr name="seeders" value="3"/>
</item>
</channel></rss>"#;

async fn titles_for(harness: &Harness, path: &str) -> Vec<String> {
    let body: serde_json::Value = harness.get(path).await.json().await.expect("json");
    body["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|r| r["title"].as_str().expect("title").to_string())
        .collect()
}

#[tokio::test]
async fn a_search_is_ranked_by_quality_without_being_asked() {
    let harness =
        Harness::start(ResponseTemplate::new(200).set_body_string(MIXED_QUALITY_FEED)).await;
    // The feed lists the CAM first because it has more seeders. Seeder order answers "what will
    // download fastest", which is not the question a search is asking.
    assert_eq!(
        titles_for(&harness, "/search?q=a.film").await,
        [
            "A.Film.2019.2160p.BluRay.REMUX.x265-GRP",
            "A.Film.2019.480p.CAM.x264-JUNK"
        ]
    );
    // Asking for it explicitly is the same thing.
    assert_eq!(
        titles_for(&harness, "/search?q=a.film&rank=quality").await,
        titles_for(&harness, "/search?q=a.film").await
    );
}

#[tokio::test]
async fn the_envelope_says_what_the_search_actually_did() {
    let harness =
        Harness::start(ResponseTemplate::new(200).set_body_string(MIXED_QUALITY_FEED)).await;
    let body: serde_json::Value = harness
        .get("/search?q=a.film")
        .await
        .json()
        .await
        .expect("json");

    assert_eq!(body["count"], 2);
    assert_eq!(body["results"].as_array().expect("results").len(), 2);
    // Which ordering was applied, so a caller knows rather than inferring it from the order.
    assert_eq!(body["ranking"], "quality");
    // The old app returned results and a count and threw the rest away, so a search of 24
    // indexers where 20 were in backoff looked exactly like one where all 24 answered.
    assert_eq!(body["indexers"]["searched"], 1);
    assert_eq!(body["indexers"]["failed"], 0);
    assert!(body["durationMs"].is_number());

    let body: serde_json::Value = harness
        .get("/search?q=a.film&rank=seeders")
        .await
        .json()
        .await
        .expect("json");
    assert_eq!(body["ranking"], "seeders");
}

#[tokio::test]
async fn rank_seeders_still_gets_the_fan_outs_own_order() {
    let harness =
        Harness::start(ResponseTemplate::new(200).set_body_string(MIXED_QUALITY_FEED)).await;
    // Still there for a caller that genuinely wants download speed rather than quality.
    assert_eq!(
        titles_for(&harness, "/search?q=a.film&rank=seeders").await,
        [
            "A.Film.2019.480p.CAM.x264-JUNK",
            "A.Film.2019.2160p.BluRay.REMUX.x265-GRP"
        ]
    );
}

#[tokio::test]
async fn an_unknown_ranking_mode_is_rejected_rather_than_ignored() {
    let harness =
        Harness::start(ResponseTemplate::new(200).set_body_string(MIXED_QUALITY_FEED)).await;

    let res = harness.get("/search?q=a.film&rank=quailty").await;
    assert_eq!(res.status(), 400);
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(
        body["error"],
        "Unknown rank mode `quailty`; expected `quality` or `seeders`"
    );

    // Collapsing needs parsed titles, which only the quality ranker produces — so asking for it
    // alongside seeder order is a contradiction rather than a preference.
    let res = harness
        .get("/search?q=a.film&rank=seeders&collapse=title")
        .await;
    assert_eq!(res.status(), 400);

    // On its own it is fine now, because quality ranking is what a search does by default.
    let res = harness.get("/search?q=a.film&collapse=title").await;
    assert_eq!(res.status(), 200);
}

// ── POST /compare ──────────────────────────────────────────────────────────────────────────────

/// Add a second indexer row and return its id. The harness's own row is the first one inserted.
async fn add_indexer(harness: &Harness, name: &str, url: &str) -> i64 {
    sqlx::query(
        "INSERT INTO indexers (name, torznab_url, api_key, enabled, search_type)
         VALUES (?, ?, '', 1, 'torznab')",
    )
    .bind(name)
    .bind(url)
    .execute(harness._db.pool())
    .await
    .expect("seed indexer")
    .last_insert_rowid()
}

async fn first_indexer_id(harness: &Harness) -> i64 {
    sqlx::query_scalar("SELECT id FROM indexers WHERE name = 'Mock Tracker'")
        .fetch_one(harness._db.pool())
        .await
        .expect("harness indexer")
}

async fn compare(harness: &Harness, body: serde_json::Value) -> (u16, serde_json::Value) {
    let res = reqwest::Client::new()
        .post(format!("{}/compare", harness.base))
        .json(&body)
        .send()
        .await
        .expect("request");
    let status = res.status().as_u16();
    (status, res.json().await.expect("json"))
}

#[tokio::test]
async fn a_comparison_reports_both_sides_and_what_they_share() {
    let harness = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;
    let a = first_indexer_id(&harness).await;
    let b = add_indexer(
        &harness,
        "Same Tracker Again",
        &format!("{}/api", harness.tracker.uri()),
    )
    .await;

    let (status, body) = compare(
        &harness,
        serde_json::json!({ "indexerAId": a, "indexerBId": b, "q": "some.release" }),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(body["a"]["indexerId"], a);
    assert_eq!(body["a"]["indexerName"], "Mock Tracker");
    assert_eq!(body["b"]["indexerName"], "Same Tracker Again");
    for side in ["a", "b"] {
        assert_eq!(body[side]["status"], "ok");
        assert_eq!(body[side]["searchType"], "torznab");
        assert_eq!(body[side]["resultCount"], 1);
        assert!(body[side]["responseTimeMs"].is_number());
        assert!(
            body[side].get("errorMessage").is_none(),
            "no error key on a success"
        );
        let sample = &body[side]["sample"][0];
        assert_eq!(sample["title"], "Some.Release.2024.1080p.WEB-DL");
        assert_eq!(sample["seeders"], 12);
        assert_eq!(sample["leechers"], 3);
        assert_eq!(sample["size"], 2_147_483_648u64);
        assert_eq!(sample["hasHash"], true);
    }
    // Two rows for one tracker, no dedupe between them: the shared hash is counted, not merged.
    assert_eq!(body["hashOverlapCount"], 1);
}

/// The property the probe exists for. A comparison is how an admin reads the breaker's evidence,
/// so running one must not add to it — or repeating it would trip the breaker it was inspecting.
#[tokio::test]
async fn a_failing_comparison_leaves_the_circuit_breaker_untouched() {
    let harness = Harness::start(ResponseTemplate::new(503)).await;
    let a = first_indexer_id(&harness).await;
    let b = add_indexer(
        &harness,
        "Also Down",
        &format!("{}/api", harness.tracker.uri()),
    )
    .await;

    for _ in 0..4 {
        let (status, body) = compare(
            &harness,
            serde_json::json!({ "indexerAId": a, "indexerBId": b, "q": "anything" }),
        )
        .await;
        assert_eq!(status, 200, "a side failing is a result, not an error");
        assert_eq!(body["a"]["status"], "error");
        assert!(body["a"]["errorMessage"].is_string());
        assert_eq!(body["a"]["resultCount"], 0);
        assert_eq!(body["a"]["sample"], serde_json::json!([]));
        assert!(body["hashOverlapCount"].is_null());
    }

    assert_eq!(
        harness
            .tracker
            .received_requests()
            .await
            .expect("requests")
            .len(),
        8,
        "every probe really went out; nothing was skipped as circuit-open"
    );
    let status: serde_json::Value = harness
        .get("/indexers/status")
        .await
        .json()
        .await
        .expect("json");
    assert_eq!(
        status["breakers"],
        serde_json::json!([]),
        "eight failures recorded nowhere"
    );
}

#[tokio::test]
async fn a_comparison_needs_a_query_and_two_real_indexers() {
    let harness = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;
    let a = first_indexer_id(&harness).await;

    let (status, body) = compare(
        &harness,
        serde_json::json!({ "indexerAId": a, "indexerBId": a, "q": "" }),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "At least one of q or imdbid is required");

    let (status, body) = compare(
        &harness,
        serde_json::json!({ "indexerAId": a, "indexerBId": 9999, "q": "x" }),
    )
    .await;
    assert_eq!(status, 404);
    assert_eq!(body["error"], "Indexer not found");

    assert!(
        harness
            .tracker
            .received_requests()
            .await
            .expect("requests")
            .is_empty(),
        "a refused comparison must not reach either tracker"
    );
}

// ── What a search writes to the indexer's row ──────────────────────────────────────────────────

/// (daily_query_count, daily_grab_count, consecutive_failures, health_status)
async fn row(harness: &Harness) -> (i64, i64, i64, String) {
    sqlx::query_as(
        "SELECT daily_query_count, daily_grab_count, consecutive_failures, health_status
         FROM indexers WHERE name = 'Mock Tracker'",
    )
    .fetch_one(harness._db.pool())
    .await
    .expect("row")
}

async fn asked(harness: &Harness) -> usize {
    harness
        .tracker
        .received_requests()
        .await
        .expect("requests")
        .len()
}

/// Going over a private tracker's daily limit costs the account.
#[tokio::test]
async fn an_indexer_is_not_asked_past_its_daily_query_limit() {
    let harness = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;
    sqlx::query(
        "UPDATE indexers SET rate_limit_queries_per_day = 2, daily_query_count = 2,
                             daily_grab_count = 7, daily_stats_date = '2020-01-01'",
    )
    .execute(harness._db.pool())
    .await
    .expect("limit");

    // The stored counts are from another day, so both start again from nothing.
    for _ in 0..3 {
        let res = harness.get("/search?q=some.release").await;
        assert_eq!(res.status(), 200);
    }
    assert_eq!(asked(&harness).await, 2);
    let (queries, grabs, failures, _) = row(&harness).await;
    assert_eq!((queries, grabs, failures), (2, 0, 0));
}

#[tokio::test]
async fn a_search_records_whether_the_indexer_answered() {
    let harness = Harness::start(ResponseTemplate::new(503)).await;
    for _ in 0..3 {
        harness.get("/search?q=anything").await;
    }
    let (queries, _, failures, status) = row(&harness).await;
    assert_eq!((queries, failures, status.as_str()), (3, 3, "error"));
    let until: Option<i64> = sqlx::query_scalar("SELECT disabled_until FROM indexers")
        .fetch_one(harness._db.pool())
        .await
        .expect("row");
    assert!(until.is_some(), "a restart inherits the backoff");

    // Left alone now, and not counted for it.
    harness.get("/search?q=anything").await;
    assert_eq!(asked(&harness).await, 3);
    assert_eq!(row(&harness).await.0, 3);

    let healthy = Harness::start(ResponseTemplate::new(200).set_body_string(FEED)).await;
    healthy.get("/search?q=some.release").await;
    let (queries, _, failures, status) = row(&healthy).await;
    assert_eq!((queries, failures, status.as_str()), (1, 0, "ok"));
}
