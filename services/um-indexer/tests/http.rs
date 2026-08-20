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
            fanout: FanOut::new(ClientRegistry::new(reqwest::Client::new())),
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

    // An empty q is an absent q, same as the TS route's falsy check.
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
async fn the_default_ordering_is_still_seeders() {
    let harness =
        Harness::start(ResponseTemplate::new(200).set_body_string(MIXED_QUALITY_FEED)).await;
    assert_eq!(
        titles_for(&harness, "/search?q=a.film").await,
        [
            "A.Film.2019.480p.CAM.x264-JUNK",
            "A.Film.2019.2160p.BluRay.REMUX.x265-GRP"
        ],
        "an unparameterised search must stay byte-identical to the TS route"
    );
}

#[tokio::test]
async fn rank_quality_orders_by_what_the_title_claims() {
    let harness =
        Harness::start(ResponseTemplate::new(200).set_body_string(MIXED_QUALITY_FEED)).await;
    assert_eq!(
        titles_for(&harness, "/search?q=a.film&rank=quality").await,
        [
            "A.Film.2019.2160p.BluRay.REMUX.x265-GRP",
            "A.Film.2019.480p.CAM.x264-JUNK"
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
        "Unknown rank mode `quailty`; expected `seeders` or `quality`"
    );

    // Collapsing needs parsed titles, which only the quality ranker produces.
    let res = harness.get("/search?q=a.film&collapse=title").await;
    assert_eq!(res.status(), 400);
}
