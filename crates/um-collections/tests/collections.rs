//! Collection sync against a real database and a mock TMDB.
//!
//! What matters here is the ledger. Everything else — reading a franchise, adding its films — is
//! one query and one insert; the behaviour worth pinning down is what happens on the second sync,
//! on a sync that finds a new sequel, and on a sync of a film somebody deleted on purpose.

use um_clients::tmdb::TmdbClient;
use um_collections::{sync_all, sync_one};
use um_db::queries::collections::MonitoredCollection;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW_MS: i64 = 1_787_400_000_000;

/// A TMDB collection response with the given films.
fn collection_body(parts: &[(i64, &str, &str)]) -> String {
    let films: Vec<String> = parts
        .iter()
        .map(|(id, title, date)| {
            format!(r#"{{"id":{id},"title":"{title}","release_date":"{date}"}}"#)
        })
        .collect();
    format!(
        r#"{{"id":10,"name":"Test Collection","parts":[{}]}}"#,
        films.join(",")
    )
}

async fn tmdb_serving(server: &MockServer, body: String) -> TmdbClient {
    Mock::given(method("GET"))
        .and(path("/collection/10"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
    TmdbClient::new("token", reqwest::Client::new()).with_base_url(server.uri())
}

async fn seed_collection(db: &TestDb) -> MonitoredCollection {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO monitored_collections
             (tmdb_collection_id, name, quality_profile_id, enabled, added_count, created_at)
         VALUES (10, 'Test Collection', 3, 1, 0, ?) RETURNING id",
    )
    .bind(NOW_MS)
    .fetch_one(db.pool())
    .await
    .expect("collection");

    MonitoredCollection {
        id,
        tmdb_collection_id: 10,
        name: "Test Collection".to_string(),
        quality_profile_id: 3,
        enabled: 1,
        last_sync_at: None,
        last_error: None,
        added_count: 0,
        created_at: NOW_MS,
    }
}

async fn monitored_titles(db: &TestDb) -> Vec<(String, Option<i64>, i64)> {
    sqlx::query_as("SELECT title, year, quality_profile_id FROM monitored_items ORDER BY tmdb_id")
        .fetch_all(db.pool())
        .await
        .expect("items")
}

async fn collection_row(db: &TestDb, id: i64) -> (Option<i64>, Option<String>, i64) {
    sqlx::query_as(
        "SELECT last_sync_at, last_error, added_count FROM monitored_collections WHERE id = ?",
    )
    .bind(id)
    .fetch_one(db.pool())
    .await
    .expect("collection row")
}

#[tokio::test]
async fn every_film_in_a_collection_is_monitored() {
    let db = TestDb::new().await.expect("db");
    let collection = seed_collection(&db).await;
    let server = MockServer::start().await;
    let tmdb = tmdb_serving(
        &server,
        collection_body(&[
            (1, "First Film", "1977-05-25"),
            (2, "Second Film", "1980-05-21"),
        ]),
    )
    .await;

    assert_eq!(
        sync_one(db.pool(), &tmdb, &collection, NOW_MS)
            .await
            .expect("sync")
            .added,
        2
    );

    let items = monitored_titles(&db).await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], ("First Film".to_string(), Some(1977), 3));
    assert_eq!(items[1], ("Second Film".to_string(), Some(1980), 3));

    let (synced_at, error, added_count) = collection_row(&db, collection.id).await;
    assert_eq!(synced_at, Some(NOW_MS));
    assert_eq!(error, None);
    assert_eq!(added_count, 2);
}

#[tokio::test]
async fn a_second_sync_adds_nothing_and_a_new_sequel_is_picked_up() {
    let db = TestDb::new().await.expect("db");
    let collection = seed_collection(&db).await;

    let first = MockServer::start().await;
    let tmdb = tmdb_serving(&first, collection_body(&[(1, "First Film", "1977-05-25")])).await;
    assert_eq!(
        sync_one(db.pool(), &tmdb, &collection, NOW_MS)
            .await
            .expect("sync")
            .added,
        1
    );
    // Same films, next day: the ledger already knows them.
    assert_eq!(
        sync_one(db.pool(), &tmdb, &collection, NOW_MS)
            .await
            .expect("sync")
            .added,
        0
    );

    // A sequel appears in the collection later.
    let second = MockServer::start().await;
    let tmdb = tmdb_serving(
        &second,
        collection_body(&[
            (1, "First Film", "1977-05-25"),
            (2, "Second Film", "1980-05-21"),
        ]),
    )
    .await;
    assert_eq!(
        sync_one(db.pool(), &tmdb, &collection, NOW_MS)
            .await
            .expect("sync")
            .added,
        1
    );
    assert_eq!(monitored_titles(&db).await.len(), 2);
}

#[tokio::test]
async fn a_film_deleted_on_purpose_is_not_added_back() {
    let db = TestDb::new().await.expect("db");
    let collection = seed_collection(&db).await;
    let server = MockServer::start().await;
    let tmdb = tmdb_serving(&server, collection_body(&[(1, "First Film", "1977-05-25")])).await;

    sync_one(db.pool(), &tmdb, &collection, NOW_MS)
        .await
        .expect("sync");
    sqlx::query("DELETE FROM monitored_items")
        .execute(db.pool())
        .await
        .expect("user deleted it");

    assert_eq!(
        sync_one(db.pool(), &tmdb, &collection, NOW_MS)
            .await
            .expect("sync")
            .added,
        0,
        "the ledger outlives the item; re-adding it would undo a deliberate deletion"
    );
    assert!(monitored_titles(&db).await.is_empty());
}

#[tokio::test]
async fn a_film_already_monitored_from_a_request_is_not_duplicated() {
    let db = TestDb::new().await.expect("db");
    let collection = seed_collection(&db).await;
    // Someone requested this film before the collection was added.
    sqlx::query(
        "INSERT INTO monitored_items
             (type, title, tmdb_id, status, scope_type, scope_key, created_at, updated_at)
         VALUES ('movie', 'First Film', 1, 'imported', 'movie', 'movie', ?, ?)",
    )
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("existing item");

    let server = MockServer::start().await;
    let tmdb = tmdb_serving(&server, collection_body(&[(1, "First Film", "1977-05-25")])).await;
    sync_one(db.pool(), &tmdb, &collection, NOW_MS)
        .await
        .expect("sync");

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM monitored_items WHERE tmdb_id = 1")
        .fetch_one(db.pool())
        .await
        .expect("count");
    assert_eq!(count, 1, "the unique index resolves it to the existing row");
    // Still imported: a collection sync must not drag a finished item back to 'wanted'.
    let status: String = sqlx::query_scalar("SELECT status FROM monitored_items WHERE tmdb_id = 1")
        .fetch_one(db.pool())
        .await
        .expect("status");
    assert_eq!(status, "imported");
}

#[tokio::test]
async fn a_tmdb_failure_is_recorded_on_the_row_rather_than_raised() {
    let db = TestDb::new().await.expect("db");
    let collection = seed_collection(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/collection/10"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let tmdb = TmdbClient::new("token", reqwest::Client::new()).with_base_url(server.uri());

    assert_eq!(
        sync_one(db.pool(), &tmdb, &collection, NOW_MS)
            .await
            .expect("sync")
            .added,
        0
    );

    let (synced_at, error, added_count) = collection_row(&db, collection.id).await;
    assert_eq!(synced_at, Some(NOW_MS));
    assert!(
        error.expect("an error").contains("404"),
        "the admin page is where anyone looks when a franchise goes quiet"
    );
    assert_eq!(added_count, 0);
}

#[tokio::test]
async fn a_disabled_collection_is_not_synced() {
    let db = TestDb::new().await.expect("db");
    let collection = seed_collection(&db).await;
    sqlx::query("UPDATE monitored_collections SET enabled = 0 WHERE id = ?")
        .bind(collection.id)
        .execute(db.pool())
        .await
        .expect("disable");

    let server = MockServer::start().await;
    let tmdb = tmdb_serving(&server, collection_body(&[(1, "First Film", "1977-05-25")])).await;

    assert_eq!(sync_all(db.pool(), &tmdb, NOW_MS).await.expect("sync"), 0);
    assert!(monitored_titles(&db).await.is_empty());
}

#[tokio::test]
async fn a_film_with_no_release_date_is_still_monitored() {
    let db = TestDb::new().await.expect("db");
    let collection = seed_collection(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/collection/10"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"id":10,"name":"Test Collection","parts":[{"id":3,"title":"Announced Film"}]}"#,
        ))
        .mount(&server)
        .await;
    let tmdb = TmdbClient::new("token", reqwest::Client::new()).with_base_url(server.uri());

    assert_eq!(
        sync_one(db.pool(), &tmdb, &collection, NOW_MS)
            .await
            .expect("sync")
            .added,
        1
    );
    // An unannounced sequel has no year, and monitoring it is the point of following the franchise.
    assert_eq!(
        monitored_titles(&db).await[0],
        ("Announced Film".to_string(), None, 3)
    );
}
