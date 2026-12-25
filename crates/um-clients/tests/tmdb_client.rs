//! Behaviour tests for the TMDB client, against a mock server.
//!
//! The arc *transformations* are covered by the captured corpus in `golden_parse_rank.rs`. What is
//! left to prove here is the client around them: which endpoint is called, what a failure turns
//! into, and that the arc cache does not memoise a transient error.

use std::time::Duration;

use um_clients::tmdb::{MediaKind, SearchKind, TmdbClient, TmdbError};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn client(server: &MockServer) -> TmdbClient {
    TmdbClient::new("test-token", reqwest::Client::new()).with_base_url(server.uri())
}

#[tokio::test]
async fn it_sends_a_bearer_token_and_takes_the_first_search_hit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .and(query_param("query", "the matrix"))
        .and(query_param("year", "1999"))
        .and(header("authorization", "Bearer test-token"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"results":[{"id":603,"title":"The Matrix"},{"id":604,"title":"The Matrix Reloaded"}]}"#,
        ))
        .mount(&server)
        .await;

    let movie = client(&server)
        .search_movie("the matrix", Some(1999))
        .await
        .expect("a match");
    assert_eq!(movie.id, 603);
    assert_eq!(movie.title, "The Matrix");
}

#[tokio::test]
async fn a_tv_search_keys_the_year_differently() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/tv"))
        .and(query_param("first_air_date_year", "1999"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"results":[{"id":37854}]}"#))
        .mount(&server)
        .await;

    let show = client(&server).search_tv("one piece", Some(1999)).await;
    assert_eq!(show.expect("a match").id, 37854);
}

#[tokio::test]
async fn a_failed_search_is_no_match_rather_than_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    // The enricher treats "no match" and "TMDB was down" the same way: leave the item alone and
    // try again later.
    assert!(client(&server)
        .search_movie("anything", None)
        .await
        .is_none());
}

#[tokio::test]
async fn a_detail_lookup_propagates_its_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/movie/603"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    // Asking for a known id is different: the caller needs to know the call failed.
    let err = client(&server).movie(603).await.expect_err("404");
    assert!(
        matches!(err, TmdbError::Http { status: 404, .. }),
        "got {err:?}"
    );
    assert_eq!(err.to_string(), "TMDB 404: /movie/603?language=en-US");
}

#[tokio::test]
async fn a_tv_lookup_appends_external_ids() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/37854"))
        .and(query_param("append_to_response", "external_ids"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"id":37854,"name":"One Piece","external_ids":{"imdb_id":"tt0388629","tvdb_id":81797}}"#,
        ))
        .mount(&server)
        .await;

    let show = client(&server).tv(37854).await.expect("details");
    let ids = show.external_ids.expect("external ids");
    assert_eq!(ids.imdb_id.as_deref(), Some("tt0388629"));
    assert_eq!(ids.tvdb_id, Some(81797));
}

#[tokio::test]
async fn season_episodes_drop_specials_and_malformed_entries() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/37854/season/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"episodes":[{"episode_number":0,"name":"Special"},
                            {"episode_number":1,"name":"I'm Luffy","still_path":"/a.jpg"},
                            {"episode_number":2}]}"#,
        ))
        .mount(&server)
        .await;

    let episodes = client(&server)
        .season_episodes(37854, 1)
        .await
        .expect("season");
    assert_eq!(episodes.len(), 2, "episode 0 is a special");
    assert_eq!(episodes[0].name.as_deref(), Some("I'm Luffy"));
    assert_eq!(episodes[1].name, None);

    let numbers = client(&server)
        .season_episode_numbers(37854, 1)
        .await
        .expect("numbers");
    assert_eq!(numbers, [1, 2]);
}

const GROUPS: &str = r#"{"results":[{"id":"grp-arcs","name":"Arcs (Official)","type":5}]}"#;
const GROUP_DETAIL: &str = r#"{"groups":[
    {"id":"arc-a","name":"Romance Dawn","order":0,
     "episodes":[{"season_number":1,"episode_number":1,"name":"I'm Luffy"}]}]}"#;

#[tokio::test]
async fn arcs_resolve_through_two_calls_and_are_cached() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/37854/episode_groups"))
        .respond_with(ResponseTemplate::new(200).set_body_string(GROUPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/episode_group/grp-arcs"))
        .respond_with(ResponseTemplate::new(200).set_body_string(GROUP_DETAIL))
        .mount(&server)
        .await;

    let client = client(&server);
    for _ in 0..3 {
        let arcs = client.arcs(37854).await;
        assert_eq!(arcs.len(), 1);
        assert_eq!(arcs[0].name, "Romance Dawn");
        assert_eq!(arcs[0].episode_count, 1);
    }

    let calls = server.received_requests().await.expect("requests").len();
    assert_eq!(calls, 2, "arc structure is static, so it is fetched once");
}

/// A show still airing gains arcs, and the server runs for months.
#[tokio::test]
async fn new_arcs_show_up_after_a_day() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/37854/episode_groups"))
        .respond_with(ResponseTemplate::new(200).set_body_string(GROUPS))
        .mount(&server)
        .await;
    let detail = GROUP_DETAIL.replace("Romance Dawn", "Egghead");
    for body in [GROUP_DETAIL, detail.as_str()] {
        Mock::given(method("GET"))
            .and(path("/tv/episode_group/grp-arcs"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }

    let client = client(&server);
    assert_eq!(client.arcs(37854).await[0].name, "Romance Dawn");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(25 * 60 * 60)).await;
    tokio::time::resume();
    assert_eq!(client.arcs(37854).await[0].name, "Egghead");
}

#[tokio::test]
async fn a_series_with_no_arc_grouping_has_none() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/1/episode_groups"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"results":[{"id":"g","name":"Seasons","type":1}]}"#),
        )
        .mount(&server)
        .await;

    assert!(client(&server).arcs(1).await.is_empty());
}

#[tokio::test]
async fn a_transient_arc_failure_is_not_cached() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/37854/episode_groups"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/37854/episode_groups"))
        .respond_with(ResponseTemplate::new(200).set_body_string(GROUPS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/episode_group/grp-arcs"))
        .respond_with(ResponseTemplate::new(200).set_body_string(GROUP_DETAIL))
        .mount(&server)
        .await;

    let client = client(&server);
    assert!(client.arcs(37854).await.is_empty(), "first call fails");
    // Caching that failure would leave the series permanently arc-less for the process lifetime.
    assert_eq!(client.arcs(37854).await.len(), 1, "second call retries");
}

#[tokio::test]
async fn alternative_titles_are_deduplicated_capped_and_keyed_per_media_type() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/movie/603/alternative_titles"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"titles":[{"title":"Matrix"},{"title":"Matrix"},{"title":""},{"title":"駭客任務"}]}"#,
        ))
        .mount(&server)
        .await;
    // TV puts the same list under a different key.
    Mock::given(method("GET"))
        .and(path("/tv/37854/alternative_titles"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"{"results":[{"title":"Wan Pisu"}]}"#),
        )
        .mount(&server)
        .await;

    let client = client(&server);
    assert_eq!(
        client.alternative_titles(603, MediaKind::Movie).await,
        ["Matrix", "駭客任務"]
    );
    assert_eq!(
        client.alternative_titles(37854, MediaKind::Tv).await,
        ["Wan Pisu"]
    );
}

#[tokio::test]
async fn alternative_titles_are_empty_on_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/movie/1/alternative_titles"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    assert!(client(&server)
        .alternative_titles(1, MediaKind::Movie)
        .await
        .is_empty());
    let _: &Request = server
        .received_requests()
        .await
        .expect("requests")
        .first()
        .expect("one");
}

#[tokio::test]
async fn a_null_in_one_result_does_not_lose_the_page() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"page":1,"total_pages":1,"total_results":2,"results":[
                {"id":1,"title":"Undescribed","overview":null,"release_date":null},
                {"id":2,"title":"Described","overview":"Words.","release_date":"1999-03-31"}]}"#,
        ))
        .mount(&server)
        .await;
    let client = client(&server);

    let page = client
        .search("x", SearchKind::Movie, 1)
        .await
        .expect("a page");
    assert_eq!(page.results.len(), 2);
    assert_eq!(page.results[0].overview, "");

    let movie = client.search_movie("x", None).await.expect("a match");
    assert_eq!((movie.id, movie.overview.as_str()), (1, ""));
}

/// How many requests the mock server has had.
async fn asked(server: &MockServer) -> usize {
    server.received_requests().await.expect("recorded").len()
}

#[tokio::test]
async fn a_second_look_at_a_title_does_not_ask_tmdb_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/movie/603"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"{"id":603,"title":"The Matrix"}"#),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/movie/604"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":604}"#))
        .mount(&server)
        .await;

    let tmdb = client(&server);
    let first = tmdb.movie(603).await.expect("first");
    assert_eq!(tmdb.movie(603).await.expect("second"), first);
    assert_eq!(asked(&server).await, 1);
    // Another title is another answer.
    assert_eq!(tmdb.movie(604).await.expect("other").id, 604);
    assert_eq!(asked(&server).await, 2);

    let tmdb = client(&server).without_cache();
    tmdb.movie(603).await.expect("first");
    tmdb.movie(603).await.expect("second");
    assert_eq!(asked(&server).await, 4);
}

#[tokio::test]
async fn a_failure_is_not_remembered() {
    let server = MockServer::start().await;
    // An error status, then an answer that cannot be read, then a good one.
    for reply in [
        ResponseTemplate::new(500),
        ResponseTemplate::new(200).set_body_string("<html>"),
    ] {
        Mock::given(method("GET"))
            .and(path("/movie/603"))
            .respond_with(reply)
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/movie/603"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":603}"#))
        .mount(&server)
        .await;

    let tmdb = client(&server);
    assert!(matches!(
        tmdb.movie(603).await,
        Err(TmdbError::Http { status: 500, .. })
    ));
    assert!(matches!(tmdb.movie(603).await, Err(TmdbError::Decode(_))));
    assert_eq!(tmdb.movie(603).await.expect("recovered").id, 603);
}
