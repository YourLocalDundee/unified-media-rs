//! The public library reads, end to end through the real router.
//!
//! Driven with `oneshot` against an in-process app, as `auth_routes.rs` is: each test gets its own
//! database and there is no port to coordinate. No TMDB client is attached — nothing in this file
//! needs one, and leaving it `None` proves the library reads do not depend on it.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use sqlx::SqlitePool;
use tower::ServiceExt;
use um_api::{router, AppState};
use um_auth::admin_network::AdminNetwork;
use um_auth::client_ip::ProxyConfig;
use um_auth::csrf::AllowedOrigins;
use um_auth::extract::AuthContext;
use um_db::testing::TestDb;

/// One library row. `genres` is the JSON text the column stores, not a list.
#[allow(clippy::too_many_arguments)]
async fn insert_item(
    pool: &SqlitePool,
    id: &str,
    media_type: &str,
    title: &str,
    sort_title: Option<&str>,
    year: Option<i64>,
    genres: Option<&str>,
    added_at: i64,
) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, sort_title, year, genres, added_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(media_type)
    .bind(title)
    .bind(sort_title)
    .bind(year)
    .bind(genres)
    .bind(added_at)
    .bind(added_at)
    .execute(pool)
    .await
    .expect("insert media item");
}

fn app(pool: SqlitePool) -> axum::Router {
    let auth = AuthContext {
        pool,
        proxy: ProxyConfig {
            trusted_proxy_count: 1,
        },
        admin_network: AdminNetwork::from_specs(["10.0.0.0/8"]),
        origins: AllowedOrigins::new(["https://app.example.dev"]),
        secure_cookies: true,
    };
    router(Arc::new(AppState::new(auth)))
}

async fn get(pool: &SqlitePool, uri: &str) -> (StatusCode, Value) {
    let response = app(pool.clone())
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
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

/// Titles in response order.
fn titles(body: &Value) -> Vec<String> {
    body.as_array()
        .expect("array body")
        .iter()
        .map(|item| item["title"].as_str().expect("title").to_string())
        .collect()
}

/// A small library: two movies, one series, one episode.
async fn seed(pool: &SqlitePool) {
    insert_item(
        pool,
        "m1",
        "movie",
        "Arrival",
        None,
        Some(2016),
        Some(r#"["Drama","Sci-Fi"]"#),
        300,
    )
    .await;
    insert_item(
        pool,
        "m2",
        "movie",
        "zodiac",
        None,
        Some(2007),
        Some(r#"["Crime","Drama"]"#),
        200,
    )
    .await;
    insert_item(
        pool,
        "s1",
        "series",
        "Better Call Saul",
        None,
        Some(2015),
        Some(r#"["Crime"]"#),
        100,
    )
    .await;
    insert_item(
        pool,
        "e1",
        "episode",
        "Arrival of the Guest",
        None,
        Some(2015),
        None,
        400,
    )
    .await;
}

#[tokio::test]
async fn recently_added_is_the_default_and_excludes_episodes() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/items").await;
    assert_eq!(status, StatusCode::OK);
    // Newest first by added_at. The episode is newest of all and must not appear: this route
    // feeds movie/series cards, and one row per episode would swamp it.
    assert_eq!(titles(&body), ["Arrival", "zodiac", "Better Call Saul"]);
}

#[tokio::test]
async fn listing_by_type_sorts_case_insensitively() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/items?type=movie").await;
    assert_eq!(status, StatusCode::OK);
    // "zodiac" sorts after "Arrival", not before every capitalised title, which is what a plain
    // ORDER BY title would do.
    assert_eq!(titles(&body), ["Arrival", "zodiac"]);
}

#[tokio::test]
async fn the_all_pseudo_type_spans_movies_and_series() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (_, body) = get(db.pool(), "/api/media/items?type=all").await;
    assert_eq!(titles(&body), ["Arrival", "Better Call Saul", "zodiac"]);
}

#[tokio::test]
async fn sort_title_wins_over_title_when_it_is_set() {
    let db = TestDb::new().await.expect("test db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "The Matrix",
        Some("Matrix"),
        Some(1999),
        None,
        1,
    )
    .await;
    insert_item(db.pool(), "m2", "movie", "Alien", None, Some(1979), None, 2).await;

    let (_, body) = get(db.pool(), "/api/media/items?type=movie").await;
    // Sorted on "Matrix" and "Alien", so Alien leads. Sorting on the raw titles would put
    // "The Matrix" second for the wrong reason and hide the bug.
    assert_eq!(titles(&body), ["Alien", "The Matrix"]);
}

#[tokio::test]
async fn a_query_searches_and_takes_precedence_over_type() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    // `type=series` is ignored entirely when `q` is present — the reference dispatches on `q`
    // first and never combines the two.
    let (_, body) = get(db.pool(), "/api/media/items?q=arrival&type=series").await;
    assert_eq!(titles(&body), ["Arrival"]);
}

#[tokio::test]
async fn search_ignores_a_whitespace_only_query() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    // Trimmed to empty, so this is the recently-added branch, not a search for spaces.
    let (_, body) = get(db.pool(), "/api/media/items?q=%20%20").await;
    assert_eq!(titles(&body), ["Arrival", "zodiac", "Better Call Saul"]);
}

#[tokio::test]
async fn search_escapes_like_wildcards() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;
    insert_item(
        db.pool(),
        "m3",
        "movie",
        "100% Wolf",
        None,
        Some(2020),
        None,
        500,
    )
    .await;

    // Unescaped, `%` would match every title in the library.
    let (_, body) = get(db.pool(), "/api/media/items?q=%25").await;
    assert_eq!(titles(&body), ["100% Wolf"]);

    // And `_` would match any single character rather than a literal underscore.
    let (_, body) = get(db.pool(), "/api/media/items?q=_").await;
    assert!(titles(&body).is_empty());
}

#[tokio::test]
async fn limit_is_clamped_and_bad_input_falls_back() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (_, body) = get(db.pool(), "/api/media/items?limit=1").await;
    assert_eq!(titles(&body).len(), 1);

    // Below the floor, so one row, not zero.
    let (_, body) = get(db.pool(), "/api/media/items?limit=0").await;
    assert_eq!(titles(&body).len(), 1);

    // `Number('')` is 0, which is finite, so this clamps to 1 rather than falling back to 50.
    let (_, body) = get(db.pool(), "/api/media/items?limit=").await;
    assert_eq!(titles(&body).len(), 1);

    // Not a number at all: the default.
    let (status, body) = get(db.pool(), "/api/media/items?limit=abc").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(titles(&body).len(), 3);

    // A fraction truncates instead of reaching SQLite and throwing, which is the departure
    // recorded in PLAN.md — the reference answers 500 here.
    let (status, body) = get(db.pool(), "/api/media/items?limit=2.7").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(titles(&body).len(), 2);
}

#[tokio::test]
async fn offset_pages_the_type_listing_only() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (_, body) = get(db.pool(), "/api/media/items?type=movie&offset=1").await;
    assert_eq!(titles(&body), ["zodiac"]);

    // The recently-added branch ignores `offset` — three rows, not two.
    let (_, body) = get(db.pool(), "/api/media/items?offset=1").await;
    assert_eq!(titles(&body).len(), 3);
}

#[tokio::test]
async fn one_item_by_id_or_404() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/items/m1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["title"], "Arrival");
    // The JSON text of the column, passed through — not a decoded array. The reference does
    // `SELECT *` and serialises the column as it stands.
    assert_eq!(body["genres"], r#"["Drama","Sci-Fi"]"#);

    let (status, body) = get(db.pool(), "/api/media/items/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Not found");
}

#[tokio::test]
async fn similar_items_share_a_genre() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    // Arrival is Drama/Sci-Fi; zodiac is Crime/Drama, so they share Drama. The series is a
    // different type and can never appear.
    let (status, body) = get(db.pool(), "/api/media/items/m1/similar").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(titles(&body), ["zodiac"]);
}

#[tokio::test]
async fn similar_items_pad_with_the_same_type_when_no_genre_matches() {
    let db = TestDb::new().await.expect("test db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        None,
        Some(2016),
        Some(r#"["Sci-Fi"]"#),
        1,
    )
    .await;
    insert_item(
        db.pool(),
        "m2",
        "movie",
        "Heat",
        None,
        Some(1995),
        Some(r#"["Crime"]"#),
        2,
    )
    .await;

    // Nothing shares Sci-Fi, so the padding pass fills the slot rather than answering empty.
    let (_, body) = get(db.pool(), "/api/media/items/m1/similar").await;
    assert_eq!(titles(&body), ["Heat"]);
}

#[tokio::test]
async fn similar_items_survive_a_malformed_genres_column() {
    let db = TestDb::new().await.expect("test db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        None,
        Some(2016),
        Some("not json"),
        1,
    )
    .await;
    insert_item(
        db.pool(),
        "m2",
        "movie",
        "Heat",
        None,
        Some(1995),
        Some(r#"["Crime"]"#),
        2,
    )
    .await;

    // The subject's genres do not parse, so it degrades to same-type-by-year instead of erroring.
    let (status, body) = get(db.pool(), "/api/media/items/m1/similar").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(titles(&body), ["Heat"]);
}

#[tokio::test]
async fn similar_items_for_an_unknown_id_is_an_empty_list_not_a_404() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/items/nope/similar").await;
    assert_eq!(status, StatusCode::OK);
    assert!(titles(&body).is_empty());
}

#[tokio::test]
async fn similar_limit_uses_parse_int_semantics() {
    let db = TestDb::new().await.expect("test db");
    for n in 0..5 {
        insert_item(
            db.pool(),
            &format!("m{n}"),
            "movie",
            &format!("Film {n}"),
            None,
            Some(2000 + n),
            Some(r#"["Drama"]"#),
            n,
        )
        .await;
    }

    // `parseInt('2x')` is 2, where `Number('2x')` — which `/api/media/items` uses for the
    // same-looking parameter — would be NaN and fall back to 10.
    let (_, body) = get(db.pool(), "/api/media/items/m0/similar?limit=2x").await;
    assert_eq!(titles(&body).len(), 2);

    // `parseInt('')` is NaN, so this is the default of 10, capped by the four other rows.
    let (_, body) = get(db.pool(), "/api/media/items/m0/similar?limit=").await;
    assert_eq!(titles(&body).len(), 4);
}

#[tokio::test]
async fn filters_lists_years_newest_first_and_never_genres() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (status, body) = get(db.pool(), "/api/media/filters").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["years"], serde_json::json!([2016, 2015, 2007]));
    // Always empty. The reference builds a genre set and then returns a hard-coded `[]`; this
    // reproduces the answer rather than the wasted query.
    assert_eq!(body["genres"], serde_json::json!([]));
}

#[tokio::test]
async fn filters_scope_to_a_type_but_treat_an_empty_one_as_absent() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    let (_, body) = get(db.pool(), "/api/media/filters?type=movie").await;
    assert_eq!(body["years"], serde_json::json!([2016, 2007]));

    // `?type=` is falsy in the reference, so it takes the unscoped branch and answers every year
    // — including the episode's 2015, which the movie scope excludes.
    let (_, body) = get(db.pool(), "/api/media/filters?type=").await;
    assert_eq!(body["years"], serde_json::json!([2016, 2015, 2007]));
}

#[tokio::test]
async fn the_library_reads_need_no_session() {
    let db = TestDb::new().await.expect("test db");
    seed(db.pool()).await;

    // Every route in this module is public. A cookie-less request gets data, not a 401 and not a
    // redirect — which is the whole point of the 2026-08-25 change these were ported against.
    for uri in [
        "/api/media/items",
        "/api/media/items/m1",
        "/api/media/items/m1/similar",
        "/api/media/filters",
    ] {
        let (status, _) = get(db.pool(), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} should be public");
    }
}

#[tokio::test]
async fn the_library_files_accented_titles_under_their_letter() {
    let db = TestDb::new().await.expect("test db");
    for (id, title) in [
        ("z", "Zodiac"),
        ("e2", "\u{c9}lite"),
        ("e1", "Elf"),
        ("a", "Amour"),
    ] {
        insert_item(db.pool(), id, "movie", title, None, None, None, 0).await;
    }
    for (sort, expected) in [
        ("title_asc", ["a", "e1", "e2", "z"]),
        ("title_desc", ["z", "e2", "e1", "a"]),
    ] {
        let response = app(db.pool().clone())
            .oneshot(
                Request::builder()
                    .uri(format!("/api/media/library?type=movie&sort={sort}"))
                    .body(Body::empty())
                    .expect("build request"),
            )
            .await
            .expect("route");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let body: Value = serde_json::from_slice(&bytes).expect("json");
        let ids: Vec<_> = body["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].as_str().expect("id").to_owned())
            .collect();
        assert_eq!(ids, expected, "{sort}");
    }
}

/// Specials are season 0, which sorts before the first episode but is not where a show starts.
#[tokio::test]
async fn watch_now_opens_the_first_episode_and_not_a_special() {
    let db = TestDb::new().await.expect("test db");
    let pool = db.pool();
    insert_item(pool, "show", "series", "Show", None, None, None, 0).await;
    for (id, season, episode) in [("special", 0, 1), ("first", 1, 1), ("second", 1, 2)] {
        insert_item(pool, id, "episode", id, None, None, None, 0).await;
        sqlx::query(
            "UPDATE media_items SET series_id = 'show', season_number = ?, episode_number = ?
             WHERE id = ?",
        )
        .bind(season)
        .bind(episode)
        .bind(id)
        .execute(pool)
        .await
        .expect("place episode");
    }
    let next = || um_db::queries::watch::series_resume_episode(pool, Some("u1"), "show");
    for expected in ["first", "second", "special"] {
        assert_eq!(next().await.expect("query").as_deref(), Some(expected));
        um_db::writes::watch::upsert_watch_state(pool, "u1", expected, 0, true, 1)
            .await
            .expect("mark played");
    }
    // Seen to the end, signed out or in, it starts over at the first episode.
    let response = app(pool.clone())
        .oneshot(
            Request::builder()
                .uri("/api/media/items/show/page")
                .body(Body::empty())
                .expect("build request"),
        )
        .await
        .expect("route");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(body["watchNowId"], "first");
}

#[tokio::test]
async fn a_finished_film_opens_at_the_start_and_one_begun_again_where_it_was_left() {
    let db = TestDb::new().await.expect("test db");
    let pool = db.pool();
    insert_item(pool, "film", "movie", "Film", None, None, None, 0).await;
    sqlx::query("UPDATE media_items SET runtime_ticks = 1000")
        .execute(pool)
        .await
        .expect("set runtime");
    for (position, played, expected) in [
        (970, false, 970), // near the end, not yet counted as seen
        (980, true, 0),
        (300, false, 300), // watching it again
        (960, false, 0),
    ] {
        um_db::writes::watch::upsert_watch_state(pool, "u1", "film", position, played, 1)
            .await
            .expect("record position");
        assert_eq!(
            um_db::queries::watch::position_ticks(pool, "u1", "film")
                .await
                .expect("query"),
            expected,
            "left at {position}"
        );
    }
}
