//! Import-list sync against a real database, a mock Trakt and a mock feed.
//!
//! The two source types converge on the same ledger, so most of what is worth testing is what
//! happens on the second sync, on a source that has stopped answering, and on a title TMDB cannot
//! resolve.

use um_automation::import_lists::{sync_all, sync_counted, sync_one, Sources, Synced};
use um_clients::tmdb::TmdbClient;
use um_clients::trakt::TraktClient;
use um_db::queries::import_lists::ImportList;
use um_db::testing::TestDb;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW_MS: i64 = 1_787_400_000_000;

async fn seed_list(db: &TestDb, list_type: &str, url: &str, media_type: &str) -> ImportList {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO import_lists
             (name, list_type, url, enabled, quality_profile_id, media_type, added_count, created_at)
         VALUES ('A List', ?, ?, 1, 3, ?, 0, ?) RETURNING id",
    )
    .bind(list_type)
    .bind(url)
    .bind(media_type)
    .bind(NOW_MS)
    .fetch_one(db.pool())
    .await
    .expect("list");

    ImportList {
        id,
        name: "A List".to_string(),
        list_type: list_type.to_string(),
        url: url.to_string(),
        enabled: 1,
        quality_profile_id: 3,
        media_type: media_type.to_string(),
        last_sync_at: None,
        last_error: None,
        added_count: 0,
        created_at: NOW_MS,
    }
}

/// TMDB detail endpoints for the ids these tests use.
async fn tmdb_details(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/movie/329865"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"id":329865,"title":"Arrival","release_date":"2016-11-11"}"#),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/1399"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"id":1399,"name":"Some Show","first_air_date":"2011-04-17"}"#),
        )
        .mount(server)
        .await;
}

async fn monitored(db: &TestDb) -> Vec<(String, String, Option<i64>, i64)> {
    sqlx::query_as(
        "SELECT type, title, year, quality_profile_id FROM monitored_items ORDER BY tmdb_id",
    )
    .fetch_all(db.pool())
    .await
    .expect("items")
}

async fn list_row(db: &TestDb, id: i64) -> (Option<i64>, Option<String>, i64) {
    sqlx::query_as("SELECT last_sync_at, last_error, added_count FROM import_lists WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("list row")
}

#[tokio::test]
async fn a_trakt_list_adds_its_films_and_shows() {
    let db = TestDb::new().await.expect("db");
    let server = MockServer::start().await;
    tmdb_details(&server).await;
    Mock::given(method("GET"))
        .and(path("/users/joe/lists/watch/items"))
        .and(header("trakt-api-key", "client-id"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"[{"movie":{"ids":{"tmdb":329865}}},{"show":{"ids":{"tmdb":1399}}}]"#,
        ))
        .mount(&server)
        .await;

    let list = seed_list(
        &db,
        "trakt",
        &format!("{}/users/joe/lists/watch/items", server.uri()),
        "movie",
    )
    .await;
    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone()).with_base_url(server.uri());
    let trakt = TraktClient::new("client-id", http.clone());
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: Some(&trakt),
    };

    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        2
    );

    let items = monitored(&db).await;
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0],
        ("tv".to_string(), "Some Show".to_string(), Some(2011), 3)
    );
    assert_eq!(
        items[1],
        ("movie".to_string(), "Arrival".to_string(), Some(2016), 3)
    );
    assert_eq!(list_row(&db, list.id).await, (Some(NOW_MS), None, 2));
}

#[tokio::test]
async fn a_second_sync_of_the_same_list_adds_nothing() {
    let db = TestDb::new().await.expect("db");
    let server = MockServer::start().await;
    tmdb_details(&server).await;
    Mock::given(method("GET"))
        .and(path("/list"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"[{"movie":{"ids":{"tmdb":329865}}}]"#),
        )
        .mount(&server)
        .await;

    let list = seed_list(&db, "trakt", &format!("{}/list", server.uri()), "movie").await;
    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone()).with_base_url(server.uri());
    let trakt = TraktClient::new("client-id", http.clone());
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: Some(&trakt),
    };

    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        1
    );
    // Nothing new, and the page still says how many titles were looked at.
    assert_eq!(
        sync_counted(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        Synced { added: 0, seen: 1 }
    );

    // Deleted by hand, and still not re-added: the ledger outlives the item.
    sqlx::query("DELETE FROM monitored_items")
        .execute(db.pool())
        .await
        .expect("delete");
    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        0
    );
}

#[tokio::test]
async fn an_rss_feed_resolves_its_titles_through_tmdb_search() {
    let db = TestDb::new().await.expect("db");
    let server = MockServer::start().await;
    tmdb_details(&server).await;
    Mock::given(method("GET"))
        .and(path("/feed.xml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
                 <item><title>Arrival (2016)</title></item>
                 <item><title>Nothing.Anyone.Has.2019</title></item>
               </channel></rss>"#,
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            // The search mock answers the first title and nothing for the second.
            r#"{"results":[{"id":329865,"title":"Arrival","release_date":"2016-11-11"}]}"#,
        ))
        .mount(&server)
        .await;

    let list = seed_list(&db, "rss", &format!("{}/feed.xml", server.uri()), "movie").await;
    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone()).with_base_url(server.uri());
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: None,
    };

    // Both titles resolve to the same film here; the ledger keeps the second from adding it twice.
    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        1
    );
    assert_eq!(
        monitored(&db).await[0],
        ("movie".to_string(), "Arrival".to_string(), Some(2016), 3)
    );
}

#[tokio::test]
async fn an_rss_list_configured_for_tv_searches_shows() {
    let db = TestDb::new().await.expect("db");
    let server = MockServer::start().await;
    tmdb_details(&server).await;
    Mock::given(method("GET"))
        .and(path("/feed.xml"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<rss><item><title>Some Show (2011)</title></item></rss>"#),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/tv"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"results":[{"id":1399,"name":"Some Show","first_air_date":"2011-04-17"}]}"#,
        ))
        .mount(&server)
        .await;

    let list = seed_list(&db, "rss", &format!("{}/feed.xml", server.uri()), "tv").await;
    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone()).with_base_url(server.uri());
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: None,
    };

    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        1
    );
    // A feed says nothing about what its titles are; the list's media type is the only hint.
    assert_eq!(
        monitored(&db).await[0],
        ("tv".to_string(), "Some Show".to_string(), Some(2011), 3)
    );
}

#[tokio::test]
async fn a_feed_that_stops_answering_is_recorded_on_the_row() {
    let db = TestDb::new().await.expect("db");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/feed.xml"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let list = seed_list(&db, "rss", &format!("{}/feed.xml", server.uri()), "movie").await;
    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone()).with_base_url(server.uri());
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: None,
    };

    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        0
    );
    let (synced_at, error, added) = list_row(&db, list.id).await;
    assert_eq!(synced_at, Some(NOW_MS));
    assert!(error.expect("an error").contains("503"));
    assert_eq!(added, 0);
}

#[tokio::test]
async fn a_trakt_list_with_no_client_id_configured_says_so() {
    let db = TestDb::new().await.expect("db");
    let list = seed_list(&db, "trakt", "https://api.trakt.tv/list", "movie").await;
    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone());
    // No Trakt client at all: an RSS-only deployment.
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: None,
    };

    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        0
    );
    assert!(list_row(&db, list.id)
        .await
        .1
        .expect("an error")
        .contains("client id"));
}

#[tokio::test]
async fn a_title_tmdb_cannot_resolve_is_left_for_the_next_sync() {
    let db = TestDb::new().await.expect("db");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/list"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"[{"movie":{"ids":{"tmdb":329865}}}]"#),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/movie/329865"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let list = seed_list(&db, "trakt", &format!("{}/list", server.uri()), "movie").await;
    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone()).with_base_url(server.uri());
    let trakt = TraktClient::new("client-id", http.clone());
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: Some(&trakt),
    };

    assert_eq!(
        sync_one(db.pool(), &sources, &list, NOW_MS)
            .await
            .expect("sync"),
        0
    );
    assert!(monitored(&db).await.is_empty());
    // Not ledgered either — there is no title to monitor it under, so it is worth trying again.
    let ledgered: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_list_items")
        .fetch_one(db.pool())
        .await
        .expect("count");
    assert_eq!(ledgered, 0);
}

#[tokio::test]
async fn a_disabled_list_is_not_synced() {
    let db = TestDb::new().await.expect("db");
    let list = seed_list(&db, "rss", "https://example.invalid/feed.xml", "movie").await;
    sqlx::query("UPDATE import_lists SET enabled = 0 WHERE id = ?")
        .bind(list.id)
        .execute(db.pool())
        .await
        .expect("disable");

    let http = reqwest::Client::new();
    let tmdb = TmdbClient::new("token", http.clone());
    let sources = Sources {
        http: &http,
        tmdb: &tmdb,
        trakt: None,
    };

    assert_eq!(
        sync_all(db.pool(), &sources, NOW_MS).await.expect("sync"),
        0
    );
    assert_eq!(list_row(&db, list.id).await.0, None, "never visited");
}

/// The admin page sets the id while the service runs, so it is read for each sync.
#[tokio::test]
async fn a_trakt_id_saved_after_startup_is_used() {
    let db = TestDb::new().await.expect("db");
    let http = reqwest::Client::new();
    let read = || um_automation::config::trakt_client(db.pool(), &http);
    assert!(read().await.expect("read").is_none());
    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('trakt_client_id', ' id ')")
        .execute(db.pool())
        .await
        .expect("setting");
    assert!(read().await.expect("read").is_some());
}
