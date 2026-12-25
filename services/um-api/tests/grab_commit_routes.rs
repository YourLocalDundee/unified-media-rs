//! The grab routes with an indexer service and a download client behind them, both of them local
//! fakes: what a confirmed, overridden or repeated grab writes down.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;
use um_clients::download::UmtClient;
use um_clients::indexer::IndexerService;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

struct Harness {
    db: TestDb,
    app: axum::Router,
    _indexer: MockServer,
    _client: MockServer,
}

/// The app, an indexer that answers every search with `results`, and a client that answers an add
/// with `add_status`.
async fn harness(results: Value, add_status: u16) -> Harness {
    let db = TestDb::new().await.expect("db");
    insert_user_as(&db, "admin1", "root", 0, "not-a-hash", "admin").await;
    insert_session(&db, "s-admin", "admin1").await;

    let indexer = MockServer::start().await;
    let count = results.as_array().map_or(0, Vec::len);
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "results": results, "count": count })),
        )
        .mount(&indexer)
        .await;
    let client = MockServer::start().await;
    Mock::given(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=x; path=/")
                .set_body_string("Ok."),
        )
        .mount(&client)
        .await;
    Mock::given(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(add_status).set_body_string("Ok."))
        .mount(&client)
        .await;

    let http = reqwest::Client::new();
    let auth = AuthContext {
        pool: db.pool().clone(),
        proxy: ProxyConfig {
            trusted_proxy_count: 1,
        },
        admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
        origins: AllowedOrigins::new([ORIGIN]),
        secure_cookies: true,
    };
    let state = AppState::new(auth)
        .with_indexer(Some(IndexerService::new(indexer.uri(), http.clone())))
        .with_downloads(Some(Arc::new(UmtClient::new(
            client.uri(),
            Some("user".to_owned()),
            Some("pass".to_owned()),
            http,
        ))));
    Harness {
        app: router(Arc::new(state)),
        db,
        _indexer: indexer,
        _client: client,
    }
}

fn admin(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", "unified-session=s-admin")
        .header("x-forwarded-for", ADMIN_IP)
        .header("origin", ORIGIN)
        .header("content-type", "application/json");
    builder
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .expect("build")
}

async fn insert_item(pool: &SqlitePool, media_type: &str, scope: (&str, &str, Option<&str>)) {
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      monitored, status, scope_type, scope_key, scope_seasons,
                                      language, audio_mode, created_at, updated_at)
         VALUES (4, ?, 'A Show', 501, 1, '', 1, 'wanted', ?, ?, ?, 'any', 'any', 0, 0)",
    )
    .bind(media_type)
    .bind(scope.0)
    .bind(scope.1)
    .bind(scope.2)
    .execute(pool)
    .await
    .expect("item");
}

async fn insert_request(pool: &SqlitePool, media_type: &str) {
    sqlx::query(
        "INSERT INTO media_requests
            (id, user_id, tmdb_id, media_type, title, status, request_type, request_method,
             language, audio_mode, created_at, updated_at)
         VALUES (1, 'admin1', 501, ?, 'A Show', 'approved', 'longterm', 'auto-pick',
                 'any', 'any', 0, 0)",
    )
    .bind(media_type)
    .execute(pool)
    .await
    .expect("request");
}

async fn grabbed_hash(pool: &SqlitePool) -> String {
    sqlx::query_scalar("SELECT info_hash FROM grab_history ORDER BY id DESC LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("history")
}

fn found(title: &str, hash: &str, size: u64) -> Value {
    json!({
        "title": title, "infoHash": hash, "magnetUrl": format!("magnet:?xt=urn:btih:{hash}"),
        "downloadUrl": "", "size": size, "seeders": 40, "leechers": 2, "indexerName": "nyaa",
        "publishDate": "", "categories": ["5000"],
    })
}

/// The importer and the reaper find a torrent by its hash, so one recorded without it is lost.
#[tokio::test]
async fn an_override_with_only_a_magnet_records_the_magnets_hash() {
    let harness = harness(json!([]), 200).await;
    let (status, body) = send(
        &harness.app,
        admin(
            "POST",
            "/api/grab/season",
            Some(json!({
                "tmdbId": 55, "title": "A Show", "seasonNumber": 2,
                "override": { "magnetUrl": format!("magnet:?xt=urn:btih:{HASH}&dn=x") },
            })),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(grabbed_hash(&harness.db).await, HASH);
}

#[tokio::test]
async fn a_request_override_records_the_magnets_hash_too() {
    let harness = harness(json!([]), 200).await;
    insert_request(&harness.db, "movie").await;
    insert_item(&harness.db, "movie", ("movie", "movie", None)).await;
    let (status, body) = send(
        &harness.app,
        admin(
            "POST",
            "/api/requests/1/grab",
            Some(json!({ "magnetUrl": format!("magnet:?xt=urn:btih:{HASH}&dn=x") })),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(grabbed_hash(&harness.db).await, HASH);
}

#[tokio::test]
async fn a_re_search_the_client_refuses_answers_error() {
    let harness = harness(
        json!([found("A.Show.1999.1080p.BluRay", HASH, 8_000_000_000)]),
        500,
    )
    .await;
    insert_request(&harness.db, "movie").await;
    insert_item(&harness.db, "movie", ("movie", "movie", None)).await;
    let (status, body) = send(
        &harness.app,
        admin("POST", "/api/requests/1/grab", Some(json!({}))),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "error");
}

/// A blocked pack stays in the list with its reason, and is not the one marked as the pick.
#[tokio::test]
async fn a_blocked_season_pack_is_shown_as_blocked_and_not_picked() {
    let other = "f".repeat(40);
    let harness = harness(
        json!([
            found("A.Show.S02.2160p.WEB-DL", HASH, 60_000_000_000),
            found("A.Show.S02.1080p.WEB-DL", &other, 20_000_000_000),
        ]),
        200,
    )
    .await;
    insert_item(&harness.db, "tv", ("seasons", "s:2", Some("[2]"))).await;
    sqlx::query(
        "INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at) VALUES (?, 'x', 'x', 0)",
    )
    .bind(HASH)
    .execute(harness.db.pool())
    .await
    .expect("blocklist");

    let (status, body) = send(
        &harness.app,
        admin("GET", "/api/grab/candidates?itemId=4&refresh=true", None),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["tier1"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(body["tier1"][0]["result"]["infoHash"], json!(other));
    assert_eq!(body["tier1"][0]["selected"], true);
    assert_eq!(body["tier2"][0]["result"]["infoHash"], json!(HASH));
    assert_eq!(body["tier2"][0]["selected"], false);
}

/// The page reads `upscaleWarning`, from a fresh search and from a recorded one.
#[tokio::test]
async fn a_fake_4k_warning_reaches_the_page_and_a_confirmed_grab_has_no_skip_reason() {
    // Too small to be a real 2160p film.
    let release = found("A.Show.1999.2160p.WEB-DL", HASH, 900_000_000);
    let harness = harness(json!([release.clone()]), 200).await;
    insert_item(&harness.db, "movie", ("movie", "movie", None)).await;

    let (_, fresh) = send(
        &harness.app,
        admin("GET", "/api/grab/candidates?itemId=4&refresh=true", None),
    )
    .await;
    let warning = |body: &Value| {
        ["tier1", "tier2"]
            .iter()
            .find_map(|tier| body[tier][0]["upscaleWarning"].as_str().map(str::to_owned))
    };
    assert!(warning(&fresh).is_some(), "{fresh}");

    // Blocked, so on its own the search would say why nothing was taken.
    sqlx::query(
        "INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at) VALUES (?, 'x', 'x', 0)",
    )
    .bind(HASH)
    .execute(harness.db.pool())
    .await
    .expect("blocklist");
    let (status, body) = send(
        &harness.app,
        admin(
            "POST",
            "/api/grab/confirm",
            Some(json!({ "itemId": 4, "release": release, "override": true })),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (_, recorded) = send(
        &harness.app,
        admin("GET", "/api/grab/candidates?itemId=4", None),
    )
    .await;
    assert!(warning(&recorded).is_some(), "{recorded}");
    assert!(recorded["skipReason"].is_null(), "{recorded}");
}

/// The links the download client was given.
async fn added(harness: &Harness) -> String {
    let asked = harness._client.received_requests().await.expect("requests");
    asked
        .iter()
        .filter(|request| request.url.path() == "/api/v2/torrents/add")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect()
}

/// An indexer's link holds its API key. The browser gets a reference, and picking the release with
/// it still hands the download client the link.
#[tokio::test]
async fn an_indexers_key_never_reaches_the_browser() {
    let mut release = found("A.Show.1999.1080p.BluRay", HASH, 8_000_000_000);
    release["magnetUrl"] = json!("");
    release["downloadUrl"] = json!("https://indexer.test/dl?apikey=sekrit");
    let harness = harness(json!([release]), 200).await;
    insert_item(&harness.db, "movie", ("movie", "movie", None)).await;
    insert_request(&harness.db, "movie").await;
    let get = |uri: &'static str| {
        let app = harness.app.clone();
        async move {
            let (status, body) = send(&app, admin("GET", uri, None)).await;
            assert_eq!(status, 200, "{uri}: {body}");
            assert!(!body.to_string().contains("sekrit"), "{uri}: {body}");
            body
        }
    };

    for uri in [
        "/api/torrent-search?q=x&type=movie",
        "/api/torznab/search?q=x",
    ] {
        let link = get(uri).await["results"][0]["downloadUrl"].clone();
        assert!(link.as_str().unwrap().starts_with("release:"), "{link}");
    }
    let picked =
        get("/api/grab/candidates?itemId=4&refresh=true").await["tier1"][0]["result"].clone();

    // Picked in the confirmation, by an admin's override, and for a season.
    let (status, body) = send(
        &harness.app,
        admin(
            "POST",
            "/api/grab/confirm",
            Some(json!({ "itemId": 4, "release": picked })),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    for (uri, body) in [
        (
            "/api/requests/1/grab",
            json!({ "magnetUrl": picked["downloadUrl"] }),
        ),
        (
            "/api/grab/season",
            json!({ "tmdbId": 55, "title": "A Show", "seasonNumber": 2, "override": picked }),
        ),
    ] {
        let (status, answer) = send(&harness.app, admin("POST", uri, Some(body))).await;
        assert_eq!(status, 200, "{uri}: {answer}");
    }
    assert_eq!(added(&harness).await.matches("sekrit").count(), 3);

    // What was recorded holds the link and is shown without it.
    let recorded: String =
        sqlx::query_scalar("SELECT candidates FROM grab_results WHERE monitored_item_id = 4")
            .fetch_one(harness.db.pool())
            .await
            .expect("recorded");
    assert!(recorded.contains("sekrit"));
    get("/api/requests/1/grab-results").await;
    get("/api/grab/candidates?itemId=4").await;

    let (status, body) = send(
        &harness.app,
        admin(
            "POST",
            "/api/requests/1/grab",
            Some(json!({ "magnetUrl": "release:0123" })),
        ),
    )
    .await;
    assert_eq!(status, 410, "{body}");
}

/// A pick made with a request is stored for the approval, link and all, and listed without it.
#[tokio::test]
async fn a_picked_release_is_stored_with_its_link_and_listed_without() {
    let mut release = found("Film.2020.1080p", HASH, 8_000_000_000);
    release["magnetUrl"] = json!("");
    release["downloadUrl"] = json!("https://indexer.test/dl?apikey=sekrit");
    let harness = harness(json!([release]), 200).await;
    let (_, search) = send(
        &harness.app,
        admin("GET", "/api/torrent-search?q=x&type=movie", None),
    )
    .await;
    let (status, created) = send(
        &harness.app,
        admin(
            "POST",
            "/api/requests",
            Some(json!({
                "tmdbId": 9, "mediaType": "movie", "title": "Film", "year": 2020,
                "pickedTorrent": search["results"][0],
            })),
        ),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let stored: String = sqlx::query_scalar("SELECT preferred_release FROM media_requests")
        .fetch_one(harness.db.pool())
        .await
        .expect("stored");
    assert!(stored.contains("sekrit"), "{stored}");

    let (_, list) = send(&harness.app, admin("GET", "/api/requests", None)).await;
    assert!(list.to_string().contains("release:"), "{list}");
    for body in [created, list] {
        assert!(!body.to_string().contains("sekrit"), "{body}");
    }
}

/// A pack the client refuses covers nothing: its episodes are queued like any other gap.
#[tokio::test]
async fn the_episodes_of_a_pack_that_failed_are_queued() {
    let refused = "f".repeat(40);
    let harness = harness(
        json!([
            found("[Group] A Show - 422-424 [1080p]", HASH, 3_000_000_000),
            found("[Group] A Show - 425-427 [1080p]", &refused, 3_000_000_000),
        ]),
        200,
    )
    .await;
    Mock::given(path("/api/v2/torrents/add"))
        .and(wiremock::matchers::body_string_contains(&refused))
        .respond_with(ResponseTemplate::new(500))
        .with_priority(1)
        .mount(&harness._client)
        .await;
    let episodes: Vec<Value> = (422..=428).map(|e| json!({ "s": 13, "e": e })).collect();

    let (status, body) = send(
        &harness.app,
        admin(
            "POST",
            "/api/grab/season",
            Some(json!({
                "tmdbId": 55, "title": "A Show", "mode": "episodes",
                "arc": { "name": "Impel Down", "episodes": episodes },
            })),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["packsGrabbed"], 1, "{body}");
    assert_eq!(body["coveredByPacks"], 3, "{body}");
    assert_eq!(body["queued"], 4, "{body}");
    let waiting: Vec<String> = sqlx::query_scalar(
        "SELECT scope_episodes FROM monitored_items WHERE status = 'wanted' ORDER BY id",
    )
    .fetch_all(harness.db.pool())
    .await
    .expect("items");
    let waiting: Vec<i64> = waiting
        .iter()
        .map(|raw| {
            serde_json::from_str::<Value>(raw).expect("json")[0]["e"]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert_eq!(waiting, [425, 426, 427, 428]);
}
