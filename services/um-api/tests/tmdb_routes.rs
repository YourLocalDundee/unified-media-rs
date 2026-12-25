//! `/api/search` and the `/api/tmdb/*` proxies, against a mock TMDB.
//!
//! The point of most of these is the *failure* behaviour, which differs per route and is copied
//! rather than made consistent: `/api/tmdb/collections/search` and the season route swallow
//! errors, the rest report them.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;
use um_clients::tmdb::TmdbClient;
use um_db::testing::TestDb;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// An app whose TMDB client points at `base`, or has no client at all when `base` is `None`.
fn app(pool: um_db::SqlitePool, base: Option<&str>) -> axum::Router {
    let auth = AuthContext {
        pool,
        proxy: ProxyConfig {
            trusted_proxy_count: 1,
        },
        admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
        origins: AllowedOrigins::new(["https://app.example.dev"]),
        secure_cookies: true,
    };
    let tmdb = base.map(|base| {
        TmdbClient::new("test-token", reqwest::Client::new()).with_base_url(base.to_string())
    });
    router(Arc::new(AppState::new(auth).with_tmdb(tmdb)))
}

async fn get(app: axum::Router, uri: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("build request"),
        )
        .await
        .expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A TMDB list page carrying the rows given.
fn list_page(results: Value) -> Value {
    json!({ "results": results, "total_results": 2, "total_pages": 1, "page": 1 })
}

#[tokio::test]
async fn trending_maps_a_mixed_feed_and_drops_people() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/trending/all/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_page(json!([
            { "id": 1, "media_type": "movie", "title": "Dune", "release_date": "2021-09-15",
              "overview": "Sand.", "vote_average": 7.8, "vote_count": 100, "popularity": 42.0 },
            { "id": 2, "media_type": "tv", "name": "Severance", "first_air_date": "2022-02-18",
              "overview": "Work.", "vote_average": 8.4, "vote_count": 50, "popularity": 12.0 },
            { "id": 3, "media_type": "person", "name": "A Person" }
        ]))))
        .mount(&tmdb)
        .await;

    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/trending",
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let results = body["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "the person row has nothing to render");
    // A movie takes its title from `title` and its year from `release_date`…
    assert_eq!(results[0]["title"], "Dune");
    assert_eq!(results[0]["year"], 2021);
    assert_eq!(results[0]["mediaType"], "movie");
    // …a show from `name` and `first_air_date`, which are different fields entirely.
    assert_eq!(results[1]["title"], "Severance");
    assert_eq!(results[1]["year"], 2022);
    assert_eq!(results[1]["mediaType"], "tv");
}

#[tokio::test]
async fn trending_categories_outside_the_allowlist_fall_back_to_trending() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    // Only the mixed feed is mocked. If the route reached `/trending/movie/week` — which the
    // client supports and the route's allowlist does not — this would fail to match and 500.
    Mock::given(method("GET"))
        .and(path("/trending/all/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_page(json!([]))))
        .mount(&tmdb)
        .await;

    for category in ["trending-movies", "trending-tv", "nonsense", ""] {
        let (status, _) = get(
            app(db.pool().clone(), Some(&tmdb.uri())),
            &format!("/api/tmdb/trending?category={category}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "category={category}");
    }
}

#[tokio::test]
async fn a_single_type_feed_is_all_tv_regardless_of_media_type() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    // `/tv/popular` rows carry no `media_type` at all, so the category has to decide.
    Mock::given(method("GET"))
        .and(path("/tv/popular"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_page(json!([
            { "id": 9, "name": "Severance", "first_air_date": "2022-02-18", "overview": "Work." }
        ]))))
        .mount(&tmdb)
        .await;

    let (_, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/trending?category=popular-tv",
    )
    .await;
    assert_eq!(body["results"][0]["mediaType"], "tv");
    assert_eq!(body["results"][0]["title"], "Severance");
}

#[tokio::test]
async fn trending_page_zero_becomes_page_one() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/trending/all/week"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_page(json!([]))))
        .mount(&tmdb)
        .await;

    // `parseInt('0') || 1` is 1, and so is `parseInt('abc') || 1`.
    for page in ["0", "abc", ""] {
        let (status, _) = get(
            app(db.pool().clone(), Some(&tmdb.uri())),
            &format!("/api/tmdb/trending?page={page}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "page={page}");
    }
}

#[tokio::test]
async fn search_interleaves_movies_and_shows_at_the_requested_page() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    // Both searches must be asked for page 3. Fetching page 1 of the second type regardless was
    // the old app bug A2-001, and it is invisible unless the mock asserts the page.
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .and(query_param("page", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{ "id": 1, "title": "Dune", "release_date": "2021-09-15", "overview": "" }],
            "total_results": 40, "total_pages": 4, "page": 3
        })))
        .mount(&tmdb)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/tv"))
        .and(query_param("page", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{ "id": 2, "name": "Dune: The Series", "first_air_date": "2024-01-01", "overview": "" }],
            "total_results": 5, "total_pages": 1, "page": 3
        })))
        .mount(&tmdb)
        .await;

    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/search?q=dune&page=3",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["mediaType"], "movie");
    assert_eq!(body["results"][1]["mediaType"], "tv");
    assert_eq!(body["totalResults"], 45, "both types' totals are summed");
    assert_eq!(body["totalPages"], 4, "whichever type paginates furthest");
    // The requested page, not either response's — they disagree once one type runs out.
    assert_eq!(body["page"], 3);
}

#[tokio::test]
async fn an_empty_query_is_an_empty_page_not_an_error() {
    let db = TestDb::new().await.expect("test db");
    // No mock server at all: an empty query must not reach TMDB.
    let (status, body) = get(
        app(db.pool().clone(), Some("http://127.0.0.1:1")),
        "/api/search?q=%20",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "results": [], "totalResults": 0, "totalPages": 0, "page": 1 })
    );
}

#[tokio::test]
async fn a_non_numeric_page_falls_back_to_one() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    for endpoint in ["/search/movie", "/search/tv"] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(list_page(json!([]))))
            .mount(&tmdb)
            .await;
    }

    // The departure: the reference computes `Math.max(1, NaN)`, sends `page=NaN` to TMDB and
    // answers 500.
    let (status, _) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/search?q=dune&page=abc",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn collection_search_swallows_every_failure() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/collection"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&tmdb)
        .await;

    // A caller cannot tell "no such collection" from "TMDB is down" — the reference's choice.
    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/collections/search?q=alien",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));

    // An empty query never reaches TMDB and answers the same shape.
    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/collections/search?q=",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn movie_detail_is_a_projection_not_tmdbs_response() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/movie/603"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "title": "The Matrix",
            "tagline": "Free your mind.",
            "release_date": "1999-03-30",
            "runtime": 136,
            "budget": 63000000,
            "genres": [{ "id": 28, "name": "Action" }],
            "external_ids": { "imdb_id": "tt0133093" },
            "credits": {
                "cast": [{ "id": 6384, "name": "Keanu Reeves", "character": "Neo",
                           "profile_path": "/k.jpg" }],
                "crew": [{ "id": 9339, "name": "Lana Wachowski", "job": "Director",
                           "department": "Directing" }]
            },
            "adult": false,
            "video": false
        })))
        .mount(&tmdb)
        .await;

    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/movie/603",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Renamed to camelCase…
    assert_eq!(body["releaseDate"], "1999-03-30");
    assert_eq!(body["externalIds"]["imdb_id"], "tt0133093");
    assert_eq!(body["credits"]["cast"][0]["profilePath"], "/k.jpg");
    assert_eq!(body["credits"]["crew"][0]["job"], "Director");
    // …genres passed through as TMDB's objects…
    assert_eq!(body["genres"][0]["name"], "Action");
    // …absent fields defaulted rather than omitted…
    assert_eq!(body["revenue"], 0);
    assert_eq!(body["productionCompanies"], json!([]));
    assert_eq!(body["belongsToCollection"], Value::Null);
    // …and TMDB's own extras dropped.
    assert!(body.get("adult").is_none());
}

#[tokio::test]
async fn tv_detail_keeps_tvdb_id_a_number() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/1399"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "Game of Thrones",
            "number_of_seasons": 8,
            "external_ids": { "tvdb_id": 121361, "imdb_id": "tt0944947" },
            "seasons": [{ "id": 3627, "season_number": 0, "episode_count": 300,
                          "air_date": "2010-12-05", "name": "Specials" }]
        })))
        .mount(&tmdb)
        .await;

    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/tv/1399",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // A number, not a string — the contract said string and the running reference disagreed.
    assert_eq!(body["externalIds"]["tvdb_id"], 121361);
    assert_eq!(body["seasons"][0]["seasonNumber"], 0);
    assert_eq!(body["seasons"][0]["episodeCount"], 300);
    assert_eq!(body["episodeRunTime"], json!([]));
}

#[tokio::test]
async fn a_non_numeric_tmdb_id_is_a_400() {
    let db = TestDb::new().await.expect("test db");
    let app_with_no_tmdb = || app(db.pool().clone(), None);

    // The id is checked before anything reaches TMDB, so this holds with no client configured.
    let (status, body) = get(app_with_no_tmdb(), "/api/tmdb/movie/abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid id");

    let (status, body) = get(app_with_no_tmdb(), "/api/tmdb/tv/abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid id");

    let (status, body) = get(app_with_no_tmdb(), "/api/tmdb/tv/1399/season/abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid id or season number");
}

#[tokio::test]
async fn season_episodes_drop_episode_zero() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/1399/season/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "episodes": [
                { "id": 63056, "episode_number": 0, "name": "Specials" },
                { "id": 63057, "episode_number": 1, "name": "Winter Is Coming",
                  "air_date": "2011-04-17", "still_path": "/s.jpg", "overview": "Ned.",
                  "runtime": 62, "vote_average": 8.1 }
            ]
        })))
        .mount(&tmdb)
        .await;

    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/tv/1399/season/1",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let episodes = body["episodes"].as_array().expect("episodes");
    assert_eq!(episodes.len(), 1);
    assert_eq!(episodes[0]["episodeNumber"], 1);
    // The fields without which every accordion row renders blank.
    assert_eq!(episodes[0]["id"], 63057);
    assert_eq!(episodes[0]["stillPath"], "/s.jpg");
    assert_eq!(episodes[0]["voteAverage"], 8.1);
}

#[tokio::test]
async fn the_season_route_cannot_report_a_failure() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/1399/season/2"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&tmdb)
        .await;

    // 200 with an empty list, for a TMDB outage…
    let (status, body) = get(
        app(db.pool().clone(), Some(&tmdb.uri())),
        "/api/tmdb/tv/1399/season/2",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "episodes": [] }));

    // …and the same for an unconfigured token. A caller cannot tell either from a season that
    // genuinely has no episodes. Reproduced deliberately: the accordion treats any non-200 as a
    // hard error and would render a broken page instead of an empty one.
    let (status, body) = get(app(db.pool().clone(), None), "/api/tmdb/tv/1399/season/2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "episodes": [] }));
}

#[tokio::test]
async fn an_unconfigured_token_fails_only_the_routes_that_report_failures() {
    let db = TestDb::new().await.expect("test db");

    let (status, _) = get(app(db.pool().clone(), None), "/api/search?q=dune").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    let (status, _) = get(app(db.pool().clone(), None), "/api/tmdb/trending").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    // But the swallowing routes stay 200, as they do in the reference where the "not set" throw
    // is caught alongside every other error.
    let (status, body) = get(
        app(db.pool().clone(), None),
        "/api/tmdb/collections/search?q=alien",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn the_tmdb_routes_need_no_session() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list_page(json!([]))))
        .mount(&tmdb)
        .await;

    for uri in [
        "/api/search?q=dune",
        "/api/tmdb/trending",
        "/api/tmdb/collections/search?q=alien",
    ] {
        let (status, _) = get(app(db.pool().clone(), Some(&tmdb.uri())), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} should be public");
    }
}

/// An app whose TMDB client gives up quickly.
fn impatient_app(pool: um_db::SqlitePool, base: &str) -> axum::Router {
    common::app_with_state(pool, |state| {
        state.with_tmdb(Some(
            TmdbClient::new("test-token", reqwest::Client::new())
                .with_base_url(base)
                .with_timeout(Duration::from_millis(200)),
        ))
    })
}

const BROWSES: [&str; 5] = [
    "/api/tmdb/browse",
    "/api/tmdb/browse?q=matrix",
    "/api/tmdb/browse?type=movie",
    "/api/tmdb/browse?type=tv",
    "/api/tmdb/browse?sort=rating",
];

#[tokio::test]
async fn browse_says_so_when_tmdb_fails() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&tmdb)
        .await;
    for uri in BROWSES {
        let (status, body) = get(app(db.pool().clone(), Some(&tmdb.uri())), uri).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{uri}: {body}");
        assert!(body["error"].is_string(), "{uri}: {body}");
    }
}

#[tokio::test]
async fn browse_with_nothing_found_is_still_an_empty_list() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({ "results": [], "total_results": 0, "total_pages": 1, "page": 1 }),
        ))
        .mount(&tmdb)
        .await;
    for uri in BROWSES {
        let (status, body) = get(app(db.pool().clone(), Some(&tmdb.uri())), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body["results"], json!([]), "{uri}");
        assert_eq!(body["totalResults"], 0, "{uri}");
    }
}

#[tokio::test]
async fn a_title_page_tells_a_missing_title_from_a_failing_tmdb() {
    let db = TestDb::new().await.expect("test db");
    for (theirs, ours) in [
        (404, StatusCode::NOT_FOUND),
        (401, StatusCode::BAD_GATEWAY),
        (500, StatusCode::BAD_GATEWAY),
    ] {
        let tmdb = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(theirs))
            .mount(&tmdb)
            .await;
        for uri in ["/api/tmdb/movie/603/page", "/api/tmdb/tv/1399/page"] {
            let (status, _) = get(app(db.pool().clone(), Some(&tmdb.uri())), uri).await;
            assert_eq!(status, ours, "{uri} when TMDB says {theirs}");
        }
    }
}

#[tokio::test]
async fn a_tmdb_that_does_not_answer_is_given_up_on() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(list_page(json!([])))
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&tmdb)
        .await;
    for uri in ["/api/tmdb/browse", "/api/tmdb/movie/603/page"] {
        let (status, _) = get(impatient_app(db.pool().clone(), &tmdb.uri()), uri).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{uri}");
    }
}

#[tokio::test]
async fn a_filtered_browse_shows_the_half_tmdb_answered() {
    let db = TestDb::new().await.expect("test db");
    let page = json!({ "results": [{ "id": 7, "title": "Seven", "name": "Seven" }],
        "total_results": 41, "total_pages": 3, "page": 1 });
    for (answers, fails) in [
        ("/discover/movie", "/discover/tv"),
        ("/discover/tv", "/discover/movie"),
    ] {
        let tmdb = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(answers))
            .respond_with(ResponseTemplate::new(200).set_body_json(&page))
            .mount(&tmdb)
            .await;
        Mock::given(method("GET"))
            .and(path(fails))
            .respond_with(ResponseTemplate::new(500))
            .mount(&tmdb)
            .await;
        let (status, body) = get(
            app(db.pool().clone(), Some(&tmdb.uri())),
            "/api/tmdb/browse?sort=rating",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{fails} failing: {body}");
        assert_eq!(body["results"][0]["tmdbId"], 7, "{fails} failing: {body}");
        assert_eq!(body["totalPages"], 3, "{fails} failing");
        assert_eq!(body["totalResults"], 41, "{fails} failing");
    }
}

#[tokio::test]
async fn genres_are_listed_or_tmdb_is_said_to_have_failed() {
    let db = TestDb::new().await.expect("test db");
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/genre/movie/list"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "genres": [{ "id": 28, "name": "Action" }] })),
        )
        .mount(&tmdb)
        .await;
    Mock::given(method("GET"))
        .and(path("/genre/tv/list"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&tmdb)
        .await;

    let app = |base| app(db.pool().clone(), base);
    let uri = tmdb.uri();
    let (status, body) = get(app(Some(&uri)), "/api/tmdb/genres/movie").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([{ "id": 28, "name": "Action" }]));
    let (status, body) = get(app(Some(&uri)), "/api/tmdb/genres/tv").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    // With no token there is nothing to fail: the page just has no genre buttons.
    let (status, body) = get(app(None), "/api/tmdb/genres/tv").await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
}
