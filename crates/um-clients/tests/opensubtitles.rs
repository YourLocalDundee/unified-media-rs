//! The OpenSubtitles client against a mock API. Nothing here talks to the real service.

use um_clients::opensubtitles::{
    pick_best, strip_imdb, Config, HearingImpaired, OpenSubtitlesClient, OpenSubtitlesError,
    SearchParams, Subtitle, SubtitleAttributes, SubtitleFile,
};
use wiremock::matchers::{body_json_string, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer, with_credentials: bool) -> OpenSubtitlesClient {
    let host = server.uri().replace("http://", "");
    OpenSubtitlesClient::new(
        reqwest::Client::new(),
        Config {
            api_key: Some("test-key".into()),
            username: with_credentials.then(|| "user".to_string()),
            password: with_credentials.then(|| "pass".to_string()),
            host: Some(host),
        },
    )
}

fn search_body(entries: &[(&str, i64)]) -> String {
    let data: Vec<String> = entries
        .iter()
        .map(|(id, file_id)| {
            format!(
                r#"{{"id":"{id}","attributes":{{"subtitle_id":"{id}","language":"en",
                    "download_count":1000,"hearing_impaired":false,"from_trusted":false,
                    "files":[{{"file_id":{file_id},"file_name":"{id}.srt"}}]}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"data":[{}],"total_count":{}}}"#,
        data.join(","),
        data.len()
    )
}

async fn mount_login(server: &MockServer, base_url: Option<&str>) {
    let body = match base_url {
        Some(url) => format!(r#"{{"token":"jwt-token","status":200,"base_url":"{url}"}}"#),
        None => r#"{"token":"jwt-token","status":200}"#.to_string(),
    };
    Mock::given(method("POST"))
        .and(path("/api/v1/login"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
        .mount(server)
        .await;
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_search_sends_the_api_key_and_returns_the_candidates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .and(header("Api-Key", "test-key"))
        .and(query_param("imdb_id", "111161"))
        .and(query_param("languages", "en"))
        .and(query_param("type", "movie"))
        // Highest download count first is the order the picker's tiebreak assumes.
        .and(query_param("order_by", "download_count"))
        .and(query_param("order_direction", "desc"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(search_body(&[("a", 1), ("b", 2)]), "application/json"),
        )
        .mount(&server)
        .await;

    let found = client(&server, false)
        .search(&SearchParams::movie("tt0111161", "en"))
        .await
        .expect("search");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].file_id(), Some(1));
}

#[tokio::test]
async fn an_episode_search_uses_the_series_id_and_its_numbering() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        // A per-episode IMDB id is usually absent, so the series id plus season and episode is
        // what actually finds anything.
        .and(query_param("parent_imdb_id", "944947"))
        .and(query_param("season_number", "2"))
        .and(query_param("episode_number", "9"))
        .and(query_param("type", "episode"))
        .and(query_param("hearing_impaired", "only"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(search_body(&[("a", 1)]), "application/json"),
        )
        .mount(&server)
        .await;

    let mut params = SearchParams::episode("tt0944947", 2, 9, "en");
    params.hearing_impaired = Some(HearingImpaired::Only);
    assert_eq!(
        client(&server, false).search(&params).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn results_with_no_downloadable_file_are_dropped_and_the_rest_are_capped() {
    let server = MockServer::start().await;
    let mut entries: Vec<String> = (0..15)
        .map(|i| format!(r#"{{"id":"s{i}","attributes":{{"files":[{{"file_id":{i}}}]}}}}"#))
        .collect();
    // No files at all is what a listing with nothing to fetch looks like.
    entries.push(r#"{"id":"empty","attributes":{"files":[]}}"#.to_string());
    let body = format!(r#"{{"data":[{}]}}"#, entries.join(","));

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
        .mount(&server)
        .await;

    let found = client(&server, false)
        .search(&SearchParams::movie("tt1", "en"))
        .await
        .unwrap();
    // Ten is all the picker or a human would ever look at.
    assert_eq!(found.len(), 10);
    assert!(found.iter().all(|s| s.file_id().is_some()));
}

#[tokio::test]
async fn a_search_result_missing_almost_every_field_still_parses() {
    let server = MockServer::start().await;
    // The v3 response omits fields freely. `format` in particular is undefined on essentially
    // every result, and filtering on it is what made this feature look dead in the TypeScript.
    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"data":[{"id":"x","attributes":{"files":[{"file_id":7}]}}]}"#,
            "application/json",
        ))
        .mount(&server)
        .await;

    let found = client(&server, false)
        .search(&SearchParams::movie("tt1", "en"))
        .await
        .unwrap();
    assert_eq!(found[0].file_id(), Some(7));
    assert!(!found[0].attributes.from_trusted);
}

#[tokio::test]
async fn a_failed_search_says_what_the_api_said() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(429).set_body_string("Too many requests"))
        .mount(&server)
        .await;

    let err = client(&server, false)
        .search(&SearchParams::movie("tt1", "en"))
        .await
        .unwrap_err();
    match err {
        OpenSubtitlesError::Http {
            status, ref body, ..
        } => {
            assert_eq!(status, 429);
            assert!(body.contains("Too many requests"), "{body}");
        }
        other => panic!("got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Download and auth
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_download_logs_in_first_and_asks_for_srt() {
    let server = MockServer::start().await;
    mount_login(&server, None).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        // The bearer token is the difference between the account's quota and an anonymous
        // bucket a tenth its size.
        .and(header("Authorization", "Bearer jwt-token"))
        // Normalising the format here is what keeps the conversion downstream to one code path.
        .and(body_json_string(r#"{"file_id":42,"sub_format":"srt"}"#))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"link":"https://dl.example/x.srt","file_name":"x.srt","remaining":900,"requests":100}"#,
            "application/json",
        ))
        .mount(&server)
        .await;

    let link = client(&server, true)
        .download_link(42)
        .await
        .expect("download");
    assert_eq!(link.link, "https://dl.example/x.srt");
    assert_eq!(link.remaining, 900);
}

#[tokio::test]
async fn without_credentials_a_download_goes_out_unauthenticated() {
    let server = MockServer::start().await;
    // No /login mount at all: reaching it would be the failure.
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .and(header("Api-Key", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"link":"https://dl.example/x.srt","remaining":50}"#,
            "application/json",
        ))
        .mount(&server)
        .await;

    // It still works — on the anonymous bucket, which is the thing the warning exists to say.
    let link = client(&server, false)
        .download_link(42)
        .await
        .expect("download");
    assert_eq!(link.remaining, 50);
}

#[tokio::test]
async fn one_login_serves_several_downloads() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(r#"{"token":"jwt-token","status":200}"#, "application/json"),
        )
        // The token is good for about a day, so re-logging in per download would spend
        // round-trips and invite a rate limit for nothing.
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"link":"https://dl.example/x.srt","remaining":900}"#,
            "application/json",
        ))
        .mount(&server)
        .await;

    let client = client(&server, true);
    for file_id in 1..=3 {
        client.download_link(file_id).await.expect("download");
    }
    // The expect(1) above is checked when the server drops.
}

#[tokio::test]
async fn an_expired_token_is_refreshed_once_and_the_download_retried() {
    let server = MockServer::start().await;
    mount_login(&server, None).await;

    // The first download 401s — a cached token that outlived its ~24h — and the retry after a
    // fresh login succeeds.
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(401).set_body_string("token expired"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"link":"https://dl.example/x.srt","remaining":10}"#,
            "application/json",
        ))
        .mount(&server)
        .await;

    let link = client(&server, true)
        .download_link(42)
        .await
        .expect("download after refresh");
    assert_eq!(link.link, "https://dl.example/x.srt");
}

#[tokio::test]
async fn a_401_that_survives_the_refresh_is_reported_rather_than_retried_forever() {
    let server = MockServer::start().await;
    mount_login(&server, None).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(401).set_body_string("bad credentials"))
        .mount(&server)
        .await;

    // Wrong credentials do not get better by asking again, and hammering /login with them is how
    // an account gets rate-limited.
    let err = client(&server, true).download_link(42).await.unwrap_err();
    assert!(
        matches!(err, OpenSubtitlesError::Http { status: 401, .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn a_failed_login_is_reported_with_what_the_api_said() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/login"))
        .respond_with(ResponseTemplate::new(403).set_body_string("Invalid username/password"))
        .mount(&server)
        .await;

    let err = client(&server, true).download_link(1).await.unwrap_err();
    match err {
        OpenSubtitlesError::Http {
            status,
            ref body,
            ref path,
        } => {
            assert_eq!(status, 403);
            assert_eq!(path, "/login");
            assert!(body.contains("Invalid username"), "{body}");
        }
        other => panic!("got {other:?}"),
    }
}

#[tokio::test]
async fn user_info_reports_the_live_quota() {
    let server = MockServer::start().await;
    mount_login(&server, None).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/infos/user"))
        .and(header("Authorization", "Bearer jwt-token"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"data":{"allowed_downloads":1000,"downloads_count":40,"remaining_downloads":960,
                "vip":true,"user_id":7,"level":"VIP"}}"#,
            "application/json",
        ))
        .mount(&server)
        .await;

    let info = client(&server, true)
        .user_info()
        .await
        .unwrap()
        .expect("info");
    assert_eq!(info.remaining_downloads, 960);
    assert!(info.vip);
}

#[tokio::test]
async fn user_info_is_nothing_to_report_without_credentials() {
    let server = MockServer::start().await;
    // Nothing to log in with, so there is no account to ask about — and no request is made.
    assert!(client(&server, false).user_info().await.unwrap().is_none());
}

#[tokio::test]
async fn without_an_api_key_nothing_is_even_attempted() {
    let server = MockServer::start().await;
    let client = OpenSubtitlesClient::new(
        reqwest::Client::new(),
        Config {
            host: Some(server.uri().replace("http://", "")),
            ..Config::default()
        },
    );
    assert!(!client.has_credentials());
    let err = client
        .search(&SearchParams::movie("tt1", "en"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, OpenSubtitlesError::MissingApiKey),
        "got {err:?}"
    );
}

#[tokio::test]
async fn the_login_response_can_redirect_later_requests_to_another_host() {
    let server = MockServer::start().await;
    let vip = MockServer::start().await;
    // VIP accounts get routed to a dedicated host, which is why the base URL is carried on the
    // auth state rather than being a constant.
    mount_login(&server, Some(&vip.uri().replace("http://", ""))).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"link":"https://vip.example/x.srt","remaining":999}"#,
            "application/json",
        ))
        .mount(&vip)
        .await;

    let link = client(&server, true)
        .download_link(1)
        .await
        .expect("download");
    assert_eq!(link.link, "https://vip.example/x.srt");
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[test]
fn imdb_ids_are_reduced_to_the_bare_number() {
    // The API rejects the prefix and leading zeros.
    assert_eq!(strip_imdb("tt0111161"), "111161");
    assert_eq!(strip_imdb("0111161"), "111161");
    assert_eq!(strip_imdb("111161"), "111161");
    assert_eq!(strip_imdb("tt111161"), "111161");
    // An id that is nothing but a prefix and zeros becomes "0" rather than an empty parameter —
    // an absent imdb_id is a different search, not a narrower one.
    assert_eq!(strip_imdb("tt0000000"), "0");
    assert_eq!(strip_imdb(""), "0");
}

fn sub(id: &str, trusted: bool, hi: bool, downloads: f64) -> Subtitle {
    Subtitle {
        id: id.into(),
        attributes: SubtitleAttributes {
            from_trusted: trusted,
            hearing_impaired: hi,
            download_count: downloads,
            files: vec![SubtitleFile {
                file_id: Some(1),
                file_name: None,
            }],
            ..SubtitleAttributes::default()
        },
    }
}

#[test]
fn a_trusted_uploader_beats_a_more_downloaded_one() {
    // Download count is a 0–9 tiebreaker, so it can never outweigh the +100 for trust. That is
    // the whole point of the scale: a prolific poor uploader must not win.
    let results = vec![
        sub("popular", false, false, 9_000_000.0),
        sub("trusted", true, false, 1.0),
    ];
    assert_eq!(pick_best(&results, false).unwrap().id, "trusted");
}

#[test]
fn matching_the_hearing_impaired_preference_is_worth_more_than_downloads() {
    let results = vec![
        sub("plain", false, false, 9_000_000.0),
        sub("hi", false, true, 1.0),
    ];
    assert_eq!(pick_best(&results, true).unwrap().id, "hi");
    assert_eq!(pick_best(&results, false).unwrap().id, "plain");
}

#[test]
fn download_count_breaks_a_tie_between_equals() {
    let results = vec![
        sub("few", true, false, 1_000_000.0),
        sub("many", true, false, 5_000_000.0),
    ];
    assert_eq!(pick_best(&results, false).unwrap().id, "many");
}

#[test]
fn an_exact_tie_keeps_the_order_the_api_returned() {
    // The search asks for download_count descending, so the API's own order is the tiebreak
    // and it should not be scrambled.
    let results = vec![
        sub("first", true, false, 1.0),
        sub("second", true, false, 1.0),
    ];
    assert_eq!(pick_best(&results, false).unwrap().id, "first");
}

#[test]
fn nothing_to_pick_from_is_nothing_picked() {
    assert!(pick_best(&[], false).is_none());
}
