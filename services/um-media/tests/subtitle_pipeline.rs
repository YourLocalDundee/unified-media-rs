//! The subtitle scan and download passes, against a mock OpenSubtitles and a throwaway database.

use std::time::Duration;

use um_clients::opensubtitles::{Config, OpenSubtitlesClient};
use um_db::testing::TestDb;
use um_media::subtitle_jobs::SubtitleService;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW: i64 = 1_787_400_000_000;
const MOVIE: &str = "002aa79ac574af98c87650d03cc22047";
const SERIES: &str = "ffffffffffffffffffffffffffffffff";
const EPISODE: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

const SRT: &str = "1\n00:00:01,000 --> 00:00:04,500\nA downloaded line.\n";

fn search_hit(file_id: i64) -> String {
    format!(
        r#"{{"data":[{{"id":"s1","attributes":{{"from_trusted":true,"download_count":10,
           "files":[{{"file_id":{file_id},"file_name":"s1.srt"}}]}}}}]}}"#
    )
}

const NO_HITS: &str = r#"{"data":[]}"#;

/// Insert a library row. The parameter list is wide because `media_items` is.
#[allow(clippy::too_many_arguments)]
async fn insert_item(
    pool: &sqlx::SqlitePool,
    id: &str,
    media_type: &str,
    title: &str,
    file_path: Option<&str>,
    series_id: Option<&str>,
    season: Option<i64>,
    episode: Option<i64>,
    tmdb_id: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, series_id, season_number, \
         episode_number, tmdb_id, added_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(id)
    .bind(media_type)
    .bind(title)
    .bind(file_path)
    .bind(series_id)
    .bind(season)
    .bind(episode)
    .bind(tmdb_id)
    .bind(NOW)
    .bind(NOW)
    .execute(pool)
    .await
    .unwrap();
}

fn service(
    pool: &sqlx::SqlitePool,
    server: &MockServer,
    languages: &[&str],
    write_enabled: bool,
) -> SubtitleService {
    let client = OpenSubtitlesClient::new(
        reqwest::Client::new(),
        Config {
            api_key: Some("test-key".into()),
            host: Some(server.uri().replace("http://", "")),
            ..Config::default()
        },
    );
    SubtitleService::new(
        pool.clone(),
        client,
        reqwest::Client::new(),
        languages.iter().map(|s| s.to_string()).collect(),
        write_enabled,
    )
    .with_pause(Duration::from_millis(1))
}

async fn want_rows(pool: &sqlx::SqlitePool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT language, status, subtitle_path FROM subtitle_wants ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

// ---------------------------------------------------------------------------
// Scan
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_scan_wants_every_configured_language_for_every_playable_file() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        Some("/m/film.mkv"),
        None,
        None,
        None,
        Some(1),
    )
    .await;
    // A series stub carries no file, so there is nothing to want subtitles for.
    insert_item(
        db.pool(),
        SERIES,
        "series",
        "A Series",
        None,
        None,
        None,
        None,
        Some(2),
    )
    .await;

    let summary = service(db.pool(), &server, &["en", "ja"], true)
        .scan(NOW)
        .await
        .unwrap();
    assert_eq!(summary.created, 2);

    let rows = want_rows(db.pool()).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|(_, status, _)| status == "wanted"));
}

#[tokio::test]
async fn scanning_twice_creates_nothing_the_second_time() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        Some("/m/film.mkv"),
        None,
        None,
        None,
        None,
    )
    .await;

    let svc = service(db.pool(), &server, &["en"], true);
    assert_eq!(svc.scan(NOW).await.unwrap().created, 1);
    // INSERT OR IGNORE against the unique index, so a nightly pass is safe to run as often as
    // anyone likes.
    assert_eq!(svc.scan(NOW).await.unwrap().created, 0);
    assert_eq!(want_rows(db.pool()).await.len(), 1);
}

#[tokio::test]
async fn a_want_is_named_so_that_it_can_be_told_from_the_others() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    let file = Some("/m/x.mkv");
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        file,
        None,
        None,
        None,
        None,
    )
    .await;
    insert_item(
        db.pool(),
        "undated",
        "movie",
        "Undated",
        file,
        None,
        None,
        None,
        None,
    )
    .await;
    insert_item(
        db.pool(),
        SERIES,
        "series",
        "A Show",
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    insert_item(
        db.pool(),
        EPISODE,
        "episode",
        "Pilot",
        file,
        Some(SERIES),
        Some(1),
        Some(2),
        None,
    )
    .await;
    insert_item(
        db.pool(),
        "stray",
        "episode",
        "Stray",
        file,
        None,
        None,
        None,
        None,
    )
    .await;
    sqlx::query("UPDATE media_items SET year = 1999, imdb_id = 'tt0133093' WHERE id = ?")
        .bind(MOVIE)
        .execute(db.pool())
        .await
        .unwrap();

    let summary = service(db.pool(), &server, &["en"], true)
        .scan(NOW)
        .await
        .unwrap();
    assert_eq!((summary.scanned, summary.created), (4, 4));

    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT title, imdb_id FROM subtitle_wants ORDER BY title")
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            ("A Film (1999)".to_owned(), Some("0133093".to_owned())),
            ("A Show S01E02 - Pilot".to_owned(), None),
            ("Undated (?)".to_owned(), None),
            ("Unknown Series S00E00 - Stray".to_owned(), None),
        ]
    );
}

#[tokio::test]
async fn a_subtitle_picked_by_hand_is_not_looked_for_again() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        Some("/m/film.mkv"),
        None,
        None,
        None,
        None,
    )
    .await;
    // The viewer chose a hearing-impaired one, so its row is not the plain one a scan makes.
    sqlx::query(
        "INSERT INTO subtitle_wants (media_item_id, title, language, forced, hi, status, \
         created_at, updated_at) VALUES (?, 'A Film', 'en', 0, 1, 'downloaded', 0, 0)",
    )
    .bind(MOVIE)
    .execute(db.pool())
    .await
    .unwrap();

    let svc = service(db.pool(), &server, &["en"], true);
    assert_eq!(svc.scan(NOW).await.unwrap().created, 0);

    // One that failed is no subtitle, so the plain one is still wanted.
    sqlx::query("UPDATE subtitle_wants SET status = 'failed'")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(svc.scan(NOW).await.unwrap().created, 1);
}

#[tokio::test]
async fn a_scan_prunes_wants_whose_media_row_has_gone() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        Some("/m/film.mkv"),
        None,
        None,
        None,
        None,
    )
    .await;

    let svc = service(db.pool(), &server, &["en"], true);
    svc.scan(NOW).await.unwrap();

    // A rename gives the file a fresh row on the next scan, orphaning the old want. Left alone it
    // is searched for forever and can never be written anywhere.
    sqlx::query("DELETE FROM media_items WHERE id = ?")
        .bind(MOVIE)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(svc.scan(NOW).await.unwrap().pruned, 1);
    assert!(want_rows(db.pool()).await.is_empty());
}

#[tokio::test]
async fn a_scan_numbers_a_series_episodes_across_its_seasons() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    insert_item(
        db.pool(),
        SERIES,
        "series",
        "A Series",
        None,
        None,
        None,
        None,
        Some(2),
    )
    .await;
    for (i, (season, episode)) in [(1, 1), (1, 2), (2, 1)].iter().enumerate() {
        insert_item(
            db.pool(),
            &format!("ep{i:029}"),
            "episode",
            "An Episode",
            Some(&format!("/m/ep{i}.mkv")),
            Some(SERIES),
            Some(*season),
            Some(*episode),
            None,
        )
        .await;
    }

    service(db.pool(), &server, &["en"], true)
        .scan(NOW)
        .await
        .unwrap();

    // Ordering by (season, episode) and numbering 1..N reproduces the absolute numbering
    // OpenSubtitles files some shows under, with no external data source.
    let numbers: Vec<i64> = sqlx::query_scalar(
        "SELECT absolute_episode_number FROM media_items WHERE type='episode' \
         ORDER BY season_number, episode_number",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(numbers, vec![1, 2, 3]);
}

// ---------------------------------------------------------------------------
// Download
// ---------------------------------------------------------------------------

/// A library with one movie, one want, and the file actually on disk.
async fn ready_to_download(dir: &std::path::Path, db: &TestDb, server: &MockServer) -> String {
    let media = dir.join("film.mkv");
    std::fs::write(&media, b"pretend film").unwrap();
    let media = media.to_string_lossy().to_string();
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        Some(&media),
        None,
        None,
        None,
        Some(603),
    )
    .await;
    service(db.pool(), server, &["en"], true)
        .scan(NOW)
        .await
        .unwrap();
    media
}

#[tokio::test]
async fn a_found_subtitle_is_written_beside_its_media_file() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    let media = ready_to_download(tmp.path(), &db, &server).await;

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(search_hit(77), "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!(r#"{{"link":"{}/file.srt","remaining":900}}"#, server.uri()),
            "application/json",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/file.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(SRT))
        .mount(&server)
        .await;

    let summary = service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();
    assert_eq!(summary.downloaded, 1);

    let expected = std::path::Path::new(&media)
        .with_extension("")
        .to_string_lossy()
        .to_string()
        + ".en.srt";
    assert_eq!(std::fs::read_to_string(&expected).unwrap(), SRT);

    let rows = want_rows(db.pool()).await;
    assert_eq!(rows[0].1, "downloaded");
    assert_eq!(rows[0].2.as_deref(), Some(expected.as_str()));
}

#[tokio::test]
async fn finding_nothing_leaves_the_want_retryable() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    ready_to_download(tmp.path(), &db, &server).await;

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(NO_HITS, "application/json"))
        .mount(&server)
        .await;

    let summary = service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();
    assert_eq!(summary.skipped, 1);
    // Not "failed": the scanner never recreates an existing row, so calling "nothing uploaded
    // yet" a failure would retire this subtitle for good.
    assert_eq!(want_rows(db.pool()).await[0].1, "skipped");
}

#[tokio::test]
async fn a_want_whose_media_file_has_gone_spends_no_quota() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        Some("/m/vanished.mkv"),
        None,
        None,
        None,
        Some(1),
    )
    .await;
    service(db.pool(), &server, &["en"], true)
        .scan(NOW)
        .await
        .unwrap();

    // No search or download mounted: reaching either is the test failing. Without the pre-flight
    // check the title-query fallback can still "find" something and spend a real download on
    // content that can never be written anywhere.
    let summary = service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();
    assert_eq!(summary.skipped, 1);
    assert_eq!(want_rows(db.pool()).await[0].1, "skipped");
}

/// Without a login the allowance is not known beforehand; the refusal is the first sign of it.
#[tokio::test]
async fn a_refusal_for_the_days_allowance_leaves_the_want_for_tomorrow() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    ready_to_download(tmp.path(), &db, &server).await;

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(search_hit(77), "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(406))
        .mount(&server)
        .await;

    let summary = service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();
    assert!(summary.quota_exhausted);
    assert_eq!(summary.failed, 0);
    assert_eq!(want_rows(db.pool()).await[0].1, "wanted");
}

#[tokio::test]
async fn a_link_that_will_not_serve_the_file_is_a_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    ready_to_download(tmp.path(), &db, &server).await;

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(search_hit(77), "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!(r#"{{"link":"{}/file.srt","remaining":900}}"#, server.uri()),
            "application/json",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/file.srt"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let summary = service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();
    assert_eq!(summary.failed, 1);
}

#[tokio::test]
async fn a_body_that_is_not_subrip_is_not_written_beside_the_media() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    let media = ready_to_download(tmp.path(), &db, &server).await;

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(search_hit(77), "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!(r#"{{"link":"{}/file.srt","remaining":900}}"#, server.uri()),
            "application/json",
        ))
        .mount(&server)
        .await;
    // The link can answer 200 with an error page, and writing that gives the player a track that
    // renders garbage.
    Mock::given(method("GET"))
        .and(path("/file.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>Not found</html>"))
        .mount(&server)
        .await;

    service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();

    let expected = std::path::Path::new(&media)
        .with_extension("")
        .to_string_lossy()
        .to_string()
        + ".en.srt";
    assert!(
        !std::path::Path::new(&expected).exists(),
        "an error page was written as a subtitle"
    );
    // The quota was spent and the row records what was fetched, so this is not a failure to
    // retry — trying again tomorrow would spend it a second time on the same unwritable body.
    assert_eq!(want_rows(db.pool()).await[0].1, "downloaded");
}

#[tokio::test]
async fn the_run_stops_when_the_days_allowance_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    for i in 0..3 {
        let media = tmp.path().join(format!("film{i}.mkv"));
        std::fs::write(&media, b"x").unwrap();
        insert_item(
            db.pool(),
            &format!("f{i:031}"),
            "movie",
            "A Film",
            Some(&media.to_string_lossy()),
            None,
            None,
            None,
            Some(1),
        )
        .await;
    }
    service(db.pool(), &server, &["en"], true)
        .scan(NOW)
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(search_hit(77), "application/json"))
        .mount(&server)
        .await;
    // The first download reports nothing left, so the run stops rather than marking the rest
    // failed — a failed row is never retried or recreated.
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!(r#"{{"link":"{}/file.srt","remaining":0}}"#, server.uri()),
            "application/json",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/file.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(SRT))
        .mount(&server)
        .await;

    let summary = service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();
    assert!(summary.quota_exhausted);
    assert_eq!(summary.downloaded, 1);

    let statuses: Vec<String> = want_rows(db.pool())
        .await
        .into_iter()
        .map(|(_, s, _)| s)
        .collect();
    assert_eq!(
        statuses.iter().filter(|s| *s == "wanted").count(),
        2,
        "{statuses:?}"
    );
}

#[tokio::test]
async fn an_episode_probes_both_numbering_schemes_and_remembers_which_worked() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;

    insert_item(
        db.pool(),
        SERIES,
        "series",
        "A Long Anime",
        None,
        None,
        None,
        None,
        Some(31910),
    )
    .await;
    // Season 3 episode 4, which is absolute episode 80 — the shape that distinguishes the two
    // schemes. Some shows are filed under one season with running numbers, and an arc-based
    // season search finds nothing at all for them.
    let media = tmp.path().join("ep.mkv");
    std::fs::write(&media, b"x").unwrap();
    insert_item(
        db.pool(),
        EPISODE,
        "episode",
        "An Episode",
        Some(&media.to_string_lossy()),
        Some(SERIES),
        Some(3),
        Some(4),
        None,
    )
    .await;
    sqlx::query("UPDATE media_items SET absolute_episode_number = 80 WHERE id = ?")
        .bind(EPISODE)
        .execute(db.pool())
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO subtitle_wants (media_item_id, media_item_type, title, media_path, language, \
         forced, hi, status, created_at, updated_at) \
         VALUES (?, 'Episode', 'An Episode', ?, 'en', 0, 0, 'wanted', ?, ?)",
    )
    .bind(EPISODE)
    .bind(media.to_string_lossy().to_string())
    .bind(NOW)
    .bind(NOW)
    .execute(db.pool())
    .await
    .unwrap();

    // The arc-based season finds nothing...
    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .and(query_param("season_number", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(NO_HITS, "application/json"))
        .mount(&server)
        .await;
    // ...and the absolute numbering, sent as season 1 episode 80, does.
    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .and(query_param("season_number", "1"))
        .and(query_param("episode_number", "80"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(search_hit(77), "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!(r#"{{"link":"{}/file.srt","remaining":900}}"#, server.uri()),
            "application/json",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/file.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(SRT))
        .mount(&server)
        .await;

    let summary = service(db.pool(), &server, &["en"], true)
        .download_pending(NOW)
        .await
        .unwrap();
    assert_eq!(summary.downloaded, 1);

    // Cached, so only this one episode of the series ever pays for two searches.
    let mode: Option<String> =
        sqlx::query_scalar("SELECT subtitle_numbering FROM media_items WHERE id = ?")
            .bind(SERIES)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(mode.as_deref(), Some("absolute"));
}

#[tokio::test]
async fn with_writing_switched_off_the_subtitle_is_fetched_but_not_placed() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    let media = ready_to_download(tmp.path(), &db, &server).await;

    Mock::given(method("GET"))
        .and(path("/api/v1/subtitles"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(search_hit(77), "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/download"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!(r#"{{"link":"{}/file.srt","remaining":900}}"#, server.uri()),
            "application/json",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/file.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(SRT))
        .mount(&server)
        .await;

    // A deployment with SUBTITLE_MEDIA_ROOT unset has decided not to write into the library yet.
    service(db.pool(), &server, &["en"], false)
        .download_pending(NOW)
        .await
        .unwrap();

    let expected = std::path::Path::new(&media)
        .with_extension("")
        .to_string_lossy()
        .to_string()
        + ".en.srt";
    assert!(!std::path::Path::new(&expected).exists());
    assert_eq!(
        want_rows(db.pool()).await[0].2,
        None,
        "no path should be recorded"
    );
}

#[tokio::test]
async fn a_recheck_gives_skipped_wants_another_look_and_leaves_the_rest_alone() {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    insert_item(
        db.pool(),
        MOVIE,
        "movie",
        "A Film",
        Some("/m/film.mkv"),
        None,
        None,
        None,
        None,
    )
    .await;
    service(db.pool(), &server, &["en", "ja", "es"], true)
        .scan(NOW)
        .await
        .unwrap();

    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM subtitle_wants ORDER BY id")
        .fetch_all(db.pool())
        .await
        .unwrap();
    for (id, status) in ids.iter().zip(["skipped", "failed", "downloaded"]) {
        sqlx::query("UPDATE subtitle_wants SET status = ? WHERE id = ?")
            .bind(status)
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
    }

    let reset = service(db.pool(), &server, &["en"], true)
        .recheck_skipped(NOW)
        .await
        .unwrap();
    assert_eq!(reset, 1);

    // failed is a real error worth noticing rather than retrying forever, and downloaded is done.
    let statuses: Vec<String> = want_rows(db.pool())
        .await
        .into_iter()
        .map(|(_, s, _)| s)
        .collect();
    assert_eq!(statuses, vec!["wanted", "failed", "downloaded"]);
}

/// The query of every search made for one episode whose series and own IMDb ids are these.
async fn episode_search_queries(series_imdb: Option<&str>, own_imdb: Option<&str>) -> Vec<String> {
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(search_hit(5)))
        .mount(&server)
        .await;
    insert_item(
        db.pool(),
        SERIES,
        "series",
        "A Series",
        None,
        None,
        None,
        None,
        Some(1399),
    )
    .await;
    insert_item(
        db.pool(),
        EPISODE,
        "episode",
        "Pilot",
        Some("/m/s01e02.mkv"),
        Some(SERIES),
        Some(1),
        Some(2),
        None,
    )
    .await;
    for (id, imdb) in [(SERIES, series_imdb), (EPISODE, own_imdb)] {
        sqlx::query("UPDATE media_items SET imdb_id = ? WHERE id = ?")
            .bind(imdb)
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
    }
    let service = service(db.pool(), &server, &["en"], false);
    service.scan(NOW).await.unwrap();
    let want = um_db::queries::subtitles::wanted(db.pool())
        .await
        .unwrap()
        .remove(0);
    service.search_for(&want).await.unwrap();
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| r.url.query().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn an_episodes_own_imdb_id_is_not_sent_as_its_shows() {
    let has = |query: &str, pair: &str| query.split('&').any(|p| p == pair);

    let queries = episode_search_queries(None, Some("tt1480055")).await;
    assert!(has(&queries[0], "imdb_id=1480055"), "{queries:?}");
    assert!(!queries[0].contains("parent_imdb_id"), "{queries:?}");
    assert!(has(&queries[0], "season_number=1"), "{queries:?}");

    // The show's id finds more, so it goes first.
    let queries = episode_search_queries(Some("tt0944947"), Some("tt1480055")).await;
    assert!(
        has(&queries[0], "parent_imdb_id=0944947") || has(&queries[0], "parent_imdb_id=944947"),
        "{queries:?}"
    );
    assert!(!queries[0].contains("1480055"), "{queries:?}");

    // With neither, the show's TMDB id, named as the show's.
    let queries = episode_search_queries(None, None).await;
    assert!(has(&queries[0], "parent_tmdb_id=1399"), "{queries:?}");
    assert!(!has(&queries[0], "tmdb_id=1399"), "{queries:?}");
}

/// Trying by hand for another subtitle, and not getting it, does not lose the one there is.
#[tokio::test]
async fn a_failed_second_try_keeps_the_subtitle_already_there() {
    let tmp = tempfile::tempdir().unwrap();
    let db = TestDb::new().await.unwrap();
    let server = MockServer::start().await;
    ready_to_download(tmp.path(), &db, &server).await;
    let want = um_db::queries::subtitles::wanted(db.pool())
        .await
        .unwrap()
        .remove(0);

    um_db::queries::subtitles::mark_failed(db.pool(), want.id, NOW)
        .await
        .unwrap();
    assert_eq!(want_rows(db.pool()).await[0].1, "failed");

    um_db::queries::subtitles::set_status(db.pool(), want.id, "downloaded", Some(77), None, NOW)
        .await
        .unwrap();
    um_db::queries::subtitles::mark_failed(db.pool(), want.id, NOW)
        .await
        .unwrap();
    assert_eq!(want_rows(db.pool()).await[0].1, "downloaded");
}
