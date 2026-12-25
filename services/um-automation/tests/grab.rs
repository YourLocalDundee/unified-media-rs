//! The grab loop against a real database, a mock um-indexer and a fake download client.
//!
//! The decision the loop is built on is tested in `decide`; what is left here is the loop itself —
//! the claim that stops two callers grabbing the same item, the alternative-title fallback, what
//! gets written when nothing is taken, and the order of the writes when something is.

use std::sync::Mutex;

use async_trait::async_trait;
use um_automation::grab::run;
use um_clients::download::{
    AddTorrentPayload, DownloadClient, DownloadError, MaindataResult, Torrent, TorrentFilter,
    TransferInfo,
};
use um_clients::indexer::IndexerService;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW_MS: i64 = 1_787_400_000_000;
const HOUR_MS: i64 = 3_600_000;

#[derive(Default)]
struct FakeClient {
    added: Mutex<Vec<AddTorrentPayload>>,
    add_fails: bool,
}

impl FakeClient {
    fn added(&self) -> Vec<AddTorrentPayload> {
        self.added.lock().expect("added").clone()
    }
}

#[async_trait]
impl DownloadClient for FakeClient {
    async fn torrents(
        &self,
        _filter: &TorrentFilter,
    ) -> um_clients::download::Result<Vec<Torrent>> {
        Ok(Vec::new())
    }
    async fn transfer_info(&self) -> um_clients::download::Result<TransferInfo> {
        Ok(TransferInfo::default())
    }
    async fn poll_maindata(&self, _rid: i64) -> um_clients::download::Result<MaindataResult> {
        Ok(MaindataResult::default())
    }
    async fn add_torrent(&self, payload: &AddTorrentPayload) -> um_clients::download::Result<()> {
        if self.add_fails {
            return Err(DownloadError::Http {
                method: "POST",
                path: "/api/v2/torrents/add".to_string(),
                status: 500,
            });
        }
        self.added.lock().expect("added").push(payload.clone());
        Ok(())
    }
    async fn delete_torrents(
        &self,
        _hashes: &[String],
        _delete_files: bool,
    ) -> um_clients::download::Result<()> {
        Ok(())
    }
    async fn set_location(
        &self,
        _hashes: &[String],
        _location: &str,
    ) -> um_clients::download::Result<()> {
        Ok(())
    }
    async fn pause_torrents(&self, _hashes: &[String]) -> um_clients::download::Result<()> {
        Ok(())
    }
    async fn resume_torrents(&self, _hashes: &[String]) -> um_clients::download::Result<()> {
        Ok(())
    }
}

/// One indexer result, in the wire shape um-indexer serves.
fn result_json(title: &str, hash: &str, seeders: u32, indexer: &str) -> String {
    format!(
        r#"{{"title":"{title}","infoHash":"{hash}","magnetUrl":"magnet:?xt=urn:btih:{hash}",
             "downloadUrl":"https://tracker/{hash}.torrent","size":8000000000,"seeders":{seeders},
             "leechers":2,"indexerName":"{indexer}","publishDate":"","categories":["2000"]}}"#
    )
}

fn envelope(results: &[String]) -> String {
    format!(
        r#"{{"results":[{}],"count":{}}}"#,
        results.join(","),
        results.len()
    )
}

/// A mock um-indexer that answers `q=<query>` with the given results.
async fn indexer_answering(server: &MockServer, query: &str, results: &[String]) {
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", query))
        .respond_with(ResponseTemplate::new(200).set_body_string(envelope(results)))
        .mount(server)
        .await;
}

fn service(server: &MockServer) -> IndexerService {
    IndexerService::new(server.uri(), reqwest::Client::new())
}

/// A wanted item. The year matters: the scope filter pins results to it, so a release from
/// another year is not this film.
async fn seed_titled(db: &TestDb, media_type: &str, title: &str, year: i64, tmdb_id: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO monitored_items
             (type, title, year, tmdb_id, status, monitored, scope_type, scope_key,
              created_at, updated_at)
         VALUES (?, ?, ?, ?, 'wanted', 1, 'movie', 'movie', ?, ?) RETURNING id",
    )
    .bind(media_type)
    .bind(title)
    .bind(year)
    .bind(tmdb_id)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .fetch_one(db.pool())
    .await
    .expect("item")
}

/// The common case: Arrival (2016).
async fn seed_item(db: &TestDb, media_type: &str, title: &str) -> i64 {
    seed_titled(db, media_type, title, 2016, 329865).await
}

async fn seed_indexer(db: &TestDb, name: &str, grabs_per_day: i64, used: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO indexers
             (name, torznab_url, rate_limit_grabs_per_day, daily_grab_count, daily_stats_date)
         VALUES (?, 'http://tracker/api', ?, ?, '2026-08-22') RETURNING id",
    )
    .bind(name)
    .bind(grabs_per_day)
    .bind(used)
    .fetch_one(db.pool())
    .await
    .expect("indexer")
}

async fn item_status(db: &TestDb, id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM monitored_items WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("status")
}

async fn grab_result(db: &TestDb, item_id: i64) -> (Option<String>, i64, String) {
    sqlx::query_as(
        "SELECT skip_reason, total_found, candidates FROM grab_results
         WHERE monitored_item_id = ? ORDER BY id DESC LIMIT 1",
    )
    .bind(item_id)
    .fetch_one(db.pool())
    .await
    .expect("grab result")
}

async fn history(db: &TestDb, item_id: i64) -> Vec<(String, String, String)> {
    sqlx::query_as("SELECT indexer, release_title, info_hash FROM grab_history WHERE item_id = ?")
        .bind(item_id)
        .fetch_all(db.pool())
        .await
        .expect("history")
}

#[tokio::test]
async fn a_wanted_item_gets_its_best_release_and_everything_recorded() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    seed_indexer(&db, "nyaa", 0, 0).await;
    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[
            result_json("Arrival.2016.720p.WEB-DL.x264", "aa1111", 20, "nyaa"),
            result_json("Arrival.2016.1080p.BluRay.x264", "bb2222", 80, "nyaa"),
        ],
    )
    .await;

    let client = FakeClient::default();
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS)
            .await
            .expect("grab"),
        1
    );

    // The healthiest release went to the client, as a magnet.
    let added = client.added();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].urls.as_deref(), Some("magnet:?xt=urn:btih:bb2222"));
    assert_eq!(added[0].category.as_deref(), Some("movie"));

    assert_eq!(item_status(&db, item_id).await, "grabbed");
    assert_eq!(
        history(&db, item_id).await,
        [(
            "nyaa".to_string(),
            "Arrival.2016.1080p.BluRay.x264".to_string(),
            "bb2222".to_string()
        )]
    );

    // Both candidates are recorded, not only the winner, so the picker can show what was passed
    // over.
    let (skip_reason, total_found, candidates) = grab_result(&db, item_id).await;
    assert_eq!(skip_reason, None);
    assert_eq!(total_found, 2);
    assert!(candidates.contains("Arrival.2016.720p.WEB-DL.x264"));
    assert!(candidates.contains("\"selected\":true"));
}

#[tokio::test]
async fn the_indexers_daily_grab_count_goes_up_by_one() {
    let db = TestDb::new().await.expect("db");
    seed_item(&db, "movie", "Arrival").await;
    let indexer_id = seed_indexer(&db, "nyaa", 10, 4).await;
    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;

    run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
        .await
        .expect("grab");

    let used: i64 = sqlx::query_scalar("SELECT daily_grab_count FROM indexers WHERE id = ?")
        .bind(indexer_id)
        .fetch_one(db.pool())
        .await
        .expect("count");
    assert_eq!(used, 5);
}

#[tokio::test]
async fn an_indexer_at_its_daily_cap_is_kept_out_of_the_pick() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    seed_indexer(&db, "capped", 5, 5).await;
    seed_indexer(&db, "fine", 0, 0).await;
    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[
            // The best release, from an indexer that has used up its allowance.
            result_json("Arrival.2016.1080p.BluRay.x264", "aa1111", 500, "capped"),
            result_json("Arrival.2016.1080p.WEB-DL.x264", "bb2222", 10, "fine"),
        ],
    )
    .await;

    let client = FakeClient::default();
    run(db.pool(), &service(&server), &client, NOW_MS)
        .await
        .expect("grab");

    assert_eq!(
        client.added()[0].urls.as_deref(),
        Some("magnet:?xt=urn:btih:bb2222")
    );
    // The capped release still appears in the record, so the picker can offer it by hand.
    assert!(grab_result(&db, item_id).await.2.contains("aa1111"));
}

#[tokio::test]
async fn a_stale_daily_counter_is_rolled_over_before_the_cap_is_read() {
    let db = TestDb::new().await.expect("db");
    seed_item(&db, "movie", "Arrival").await;
    let indexer_id = seed_indexer(&db, "nyaa", 5, 5).await;
    // Yesterday's date with yesterday's count: today the allowance is untouched.
    sqlx::query("UPDATE indexers SET daily_stats_date = '2026-08-20' WHERE id = ?")
        .bind(indexer_id)
        .execute(db.pool())
        .await
        .expect("stale date");

    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;
    let client = FakeClient::default();
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS)
            .await
            .expect("grab"),
        1,
        "yesterday's count must not hold today's grab"
    );

    let (date, used): (String, i64) =
        sqlx::query_as("SELECT daily_stats_date, daily_grab_count FROM indexers WHERE id = ?")
            .bind(indexer_id)
            .fetch_one(db.pool())
            .await
            .expect("row");
    assert_eq!(date, "2026-08-22");
    assert_eq!(used, 1, "reset to zero, then this grab counted");
}

#[tokio::test]
async fn a_search_that_finds_nothing_leaves_the_item_wanted_and_says_why() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    let server = MockServer::start().await;
    indexer_answering(&server, "Arrival", &[]).await;

    assert_eq!(
        run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
            .await
            .expect("grab"),
        0
    );
    // Back to wanted, not stuck at grabbing, so the next tick tries again.
    assert_eq!(item_status(&db, item_id).await, "wanted");
    assert_eq!(
        grab_result(&db, item_id).await.0.as_deref(),
        Some("no_results")
    );
}

#[tokio::test]
async fn a_dead_release_is_recorded_as_no_seeders_rather_than_grabbed() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            0,
            "nyaa",
        )],
    )
    .await;

    let client = FakeClient::default();
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS)
            .await
            .expect("grab"),
        0
    );
    assert!(client.added().is_empty());
    assert_eq!(item_status(&db, item_id).await, "wanted");
    assert_eq!(
        grab_result(&db, item_id).await.0.as_deref(),
        Some("no_seeders")
    );
}

#[tokio::test]
async fn a_blocklisted_release_is_not_grabbed_again() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    sqlx::query(
        "INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at)
         VALUES ('bb2222', 'Arrival', 'reaped: stalled download, no progress', ?)",
    )
    .bind(NOW_MS - HOUR_MS)
    .execute(db.pool())
    .await
    .expect("blocklist");

    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;

    let client = FakeClient::default();
    run(db.pool(), &service(&server), &client, NOW_MS)
        .await
        .expect("grab");

    assert!(client.added().is_empty(), "the reaper blocked this hash");
    assert_eq!(grab_result(&db, item_id).await.0.as_deref(), Some("gated"));
}

#[tokio::test]
async fn an_alternative_title_is_tried_when_the_primary_one_finds_nothing() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_titled(&db, "movie", "Sen to Chihiro", 2001, 129).await;
    sqlx::query("UPDATE monitored_items SET alternative_titles = ? WHERE id = ?")
        .bind(r#"["Spirited Away"]"#)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("alt titles");

    let server = MockServer::start().await;
    indexer_answering(&server, "Sen to Chihiro", &[]).await;
    indexer_answering(
        &server,
        "Spirited Away",
        &[result_json(
            "Spirited.Away.2001.1080p.BluRay",
            "cc3333",
            90,
            "nyaa",
        )],
    )
    .await;

    let client = FakeClient::default();
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS)
            .await
            .expect("grab"),
        1
    );
    assert_eq!(
        client.added()[0].urls.as_deref(),
        Some("magnet:?xt=urn:btih:cc3333")
    );
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_malformed_alternative_titles_column_is_not_an_error() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    sqlx::query("UPDATE monitored_items SET alternative_titles = 'not json' WHERE id = ?")
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("alt titles");
    let server = MockServer::start().await;
    indexer_answering(&server, "Arrival", &[]).await;

    assert_eq!(
        run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
            .await
            .expect("grab"),
        0
    );
    assert_eq!(item_status(&db, item_id).await, "wanted");
}

#[tokio::test]
async fn a_delay_profile_holds_a_release_back_until_it_has_been_seen_long_enough() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    let profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO quality_profiles (name, conditions, delay_minutes) VALUES ('Delayed', '[]', 30)
         RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("profile");
    sqlx::query("UPDATE monitored_items SET quality_profile_id = ? WHERE id = ?")
        .bind(profile_id)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("assign profile");

    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;

    // First sight: nothing is grabbed, and the release's clock starts.
    let client = FakeClient::default();
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS)
            .await
            .expect("grab"),
        0
    );
    assert!(client.added().is_empty());

    // Half an hour later the same release is old enough.
    let client = FakeClient::default();
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS + 31 * 60_000)
            .await
            .expect("grab"),
        1
    );
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_release_that_keeps_appearing_does_not_keep_resetting_its_own_clock() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    let profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO quality_profiles (name, conditions, delay_minutes) VALUES ('Delayed', '[]', 30)
         RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("profile");
    sqlx::query("UPDATE monitored_items SET quality_profile_id = ? WHERE id = ?")
        .bind(profile_id)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("assign profile");

    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;

    // Three ticks inside the delay window, then one past it. If each sighting moved the timestamp,
    // a delayed profile would never grab anything.
    for offset in [0, 10 * 60_000, 20 * 60_000] {
        run(
            db.pool(),
            &service(&server),
            &FakeClient::default(),
            NOW_MS + offset,
        )
        .await
        .expect("grab");
    }
    assert_eq!(
        run(
            db.pool(),
            &service(&server),
            &FakeClient::default(),
            NOW_MS + 31 * 60_000
        )
        .await
        .expect("grab"),
        1
    );
}

#[tokio::test]
async fn an_item_already_being_grabbed_is_not_grabbed_again() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    // Another caller claimed it moments ago.
    sqlx::query("UPDATE monitored_items SET status = 'grabbing', updated_at = ? WHERE id = ?")
        .bind(NOW_MS - 1000)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("claim");

    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;

    let client = FakeClient::default();
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS)
            .await
            .expect("grab"),
        0
    );
    assert!(client.added().is_empty());
    assert_eq!(item_status(&db, item_id).await, "grabbing");
}

#[tokio::test]
async fn a_claim_left_by_a_dead_process_is_released_and_retried() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    // Claimed twenty minutes ago and never resolved: whoever held it is gone.
    sqlx::query("UPDATE monitored_items SET status = 'grabbing', updated_at = ? WHERE id = ?")
        .bind(NOW_MS - 20 * 60_000)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("stale claim");

    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;

    assert_eq!(
        run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
            .await
            .expect("grab"),
        1
    );
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_client_that_refuses_the_torrent_leaves_the_item_wanted() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    let server = MockServer::start().await;
    indexer_answering(
        &server,
        "Arrival",
        &[result_json(
            "Arrival.2016.1080p.BluRay",
            "bb2222",
            80,
            "nyaa",
        )],
    )
    .await;

    let client = FakeClient {
        add_fails: true,
        ..FakeClient::default()
    };
    assert_eq!(
        run(db.pool(), &service(&server), &client, NOW_MS)
            .await
            .expect("grab"),
        0
    );
    // No history row, because nothing is downloading — and back to wanted for the next tick.
    assert!(history(&db, item_id).await.is_empty());
    assert_eq!(item_status(&db, item_id).await, "wanted");
}

#[tokio::test]
async fn an_unreachable_indexer_service_leaves_every_item_where_it_was() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    // Nothing mounted: every request 404s.
    let server = MockServer::start().await;

    assert_eq!(
        run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
            .await
            .expect("grab"),
        0
    );
    assert_eq!(item_status(&db, item_id).await, "wanted");
}

#[tokio::test]
async fn a_degenerate_scope_never_reaches_the_indexers() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_titled(&db, "tv", "Some Show", 2011, 1399).await;
    // An episodes scope with no episodes in it: a title-only query would return the whole series.
    sqlx::query(
        "UPDATE monitored_items SET scope_type = 'episodes', scope_episodes = '[]', scope_key = 'e:'
         WHERE id = ?",
    )
    .bind(item_id)
    .execute(db.pool())
    .await
    .expect("scope");

    // No mocks at all: reaching the service would be a 404 and a different skip reason.
    let server = MockServer::start().await;
    assert_eq!(
        run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
            .await
            .expect("grab"),
        0
    );
    assert_eq!(
        grab_result(&db, item_id).await.0.as_deref(),
        Some("degenerate_scope")
    );
    assert_eq!(item_status(&db, item_id).await, "wanted");
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
}

#[tokio::test]
async fn an_unmonitored_item_is_not_searched_for() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    sqlx::query("UPDATE monitored_items SET monitored = 0 WHERE id = ?")
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("unmonitor");

    let server = MockServer::start().await;
    assert_eq!(
        run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
            .await
            .expect("grab"),
        0
    );
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
}

#[tokio::test]
async fn one_item_failing_does_not_stop_the_ones_behind_it() {
    let db = TestDb::new().await.expect("db");
    let first = seed_item(&db, "movie", "Arrival").await;
    let second = seed_titled(&db, "movie", "Dune", 2021, 438631).await;
    let server = MockServer::start().await;
    // The first item's search 500s; the second's answers.
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "Arrival"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    indexer_answering(
        &server,
        "Dune",
        &[result_json("Dune.2021.1080p.BluRay", "dd4444", 80, "nyaa")],
    )
    .await;

    assert_eq!(
        run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
            .await
            .expect("grab"),
        1
    );
    assert_eq!(item_status(&db, first).await, "wanted");
    assert_eq!(item_status(&db, second).await, "grabbed");
}

#[tokio::test]
async fn a_hashless_release_has_its_hash_recovered_from_the_magnet() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", "Arrival").await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"results":[{"title":"Arrival.2016.1080p.BluRay","infoHash":"",
                 "magnetUrl":"magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=x",
                 "downloadUrl":"","size":8000000000,"seeders":80,"leechers":2,
                 "indexerName":"nyaa","publishDate":"","categories":["2000"]}],"count":1}"#,
        ))
        .mount(&server)
        .await;

    run(db.pool(), &service(&server), &FakeClient::default(), NOW_MS)
        .await
        .expect("grab");

    // A hashless history row would leave the importer and the reaper unable to find the torrent.
    assert_eq!(
        history(&db, item_id).await[0].2,
        "0123456789abcdef0123456789abcdef01234567"
    );
}

/// The job never uses the season-pack search: with nobody looking at the pick, a pack takes the
/// general path, whose filters hold back what the daily cap or the delay profile would.
#[tokio::test]
async fn a_season_item_is_searched_with_the_daily_cap_applied() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_titled(&db, "tv", "The Bear", 2022, 136315).await;
    sqlx::query(
        "UPDATE monitored_items SET scope_type = 'seasons', scope_key = 's:2', scope_seasons = '[2]'
         WHERE id = ?",
    )
    .bind(item_id)
    .execute(db.pool())
    .await
    .expect("scope");
    seed_indexer(&db, "nyaa", 5, 5).await;

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(envelope(&[result_json(
                "The.Bear.S02.1080p.WEB-DL",
                "dd4444",
                60,
                "nyaa",
            )])),
        )
        .mount(&server)
        .await;

    let client = FakeClient::default();
    run(db.pool(), &service(&server), &client, NOW_MS)
        .await
        .expect("grab");
    assert!(
        client.added().is_empty(),
        "the indexer's grabs for today are used up"
    );
    assert_eq!(item_status(&db, item_id).await, "wanted");
}

#[tokio::test]
async fn an_alternative_whose_results_are_other_titles_does_not_end_the_search() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_titled(&db, "movie", "Sen to Chihiro", 2001, 129).await;
    sqlx::query("UPDATE monitored_items SET alternative_titles = ? WHERE id = ?")
        .bind(r#"["Le Voyage", "Spirited Away"]"#)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("alt titles");

    let server = MockServer::start().await;
    indexer_answering(&server, "Sen to Chihiro", &[]).await;
    indexer_answering(
        &server,
        "Le Voyage",
        &[result_json(
            "Another.Film.2001.1080p.BluRay",
            "ee5555",
            90,
            "nyaa",
        )],
    )
    .await;
    indexer_answering(
        &server,
        "Spirited Away",
        &[result_json(
            "Spirited.Away.2001.1080p.BluRay",
            "cc3333",
            90,
            "nyaa",
        )],
    )
    .await;

    let client = FakeClient::default();
    run(db.pool(), &service(&server), &client, NOW_MS)
        .await
        .expect("grab");
    let added = client.added();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].urls.as_deref(), Some("magnet:?xt=urn:btih:cc3333"));
}

/// Two hundred items a tick, so a longer backlog only empties if each tick starts where the last
/// one stopped.
#[tokio::test]
async fn the_items_tried_longest_ago_go_first() {
    let db = TestDb::new().await.expect("db");
    let first = seed_titled(&db, "movie", "Arrival", 2016, 1).await;
    let second = seed_titled(&db, "movie", "Dune", 2021, 2).await;
    sqlx::query("UPDATE monitored_items SET updated_at = ? WHERE id = ?")
        .bind(NOW_MS)
        .bind(first)
        .execute(db.pool())
        .await
        .expect("touch");

    let next = um_db::queries::monitored_items::wanted(db.pool(), 1)
        .await
        .expect("wanted");
    assert_eq!(next[0].id, second);
}
