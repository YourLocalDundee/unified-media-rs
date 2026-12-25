//! The availability sweep against a real migrated database.
//!
//! The sweep is mostly bookkeeping across four tables, and the things worth pinning down are the
//! ones that are wrong in a way nobody notices for days: which clock the auto-delete window starts
//! from, that a completion timestamp is written once rather than on every sweep, and that a title
//! arriving notifies each requester exactly once.

use std::sync::Mutex;

use async_trait::async_trait;
use um_automation::availability::{check_availability, mark_completed_downloads};
use um_automation::client::TorrentLister;
use um_automation::notify::{Collected, Discard};
use um_clients::download::{DetailedTorrent, DownloadError};
use um_db::testing::TestDb;

const NOW_MS: i64 = 1_787_400_000_000;
const HOUR_MS: i64 = 3_600_000;
const AUTO_DELETE_MS: i64 = 48 * HOUR_MS;

struct FakeClient {
    torrents: Vec<DetailedTorrent>,
    listing_fails: bool,
    calls: Mutex<u32>,
}

impl FakeClient {
    fn holding(torrents: Vec<DetailedTorrent>) -> Self {
        Self {
            torrents,
            listing_fails: false,
            calls: Mutex::new(0),
        }
    }

    fn unreachable() -> Self {
        Self {
            listing_fails: true,
            ..Self::holding(Vec::new())
        }
    }

    fn calls(&self) -> u32 {
        *self.calls.lock().expect("calls")
    }
}

#[async_trait]
impl TorrentLister for FakeClient {
    async fn list_torrents(&self) -> um_clients::download::Result<Vec<DetailedTorrent>> {
        *self.calls.lock().expect("calls") += 1;
        if self.listing_fails {
            return Err(DownloadError::Login("invalid credentials".to_string()));
        }
        Ok(self.torrents.clone())
    }
}

fn torrent(hash: &str, state: &str) -> DetailedTorrent {
    DetailedTorrent {
        hash: hash.to_string(),
        name: "Some Movie 2026 1080p".to_string(),
        state: state.to_string(),
        added_on: (NOW_MS - 6 * HOUR_MS) / 1000,
        num_seeds: 3,
        num_leechs: 1,
        progress: 1.0,
        ..DetailedTorrent::default()
    }
}

/// A grabbed monitored item with one grab_history row.
async fn seed_item(db: &TestDb, media_type: &str, tmdb_id: Option<i64>, hash: &str) -> i64 {
    let item_id: i64 = sqlx::query_scalar(
        "INSERT INTO monitored_items (type, title, tmdb_id, status, created_at, updated_at)
         VALUES (?, 'Some Movie', ?, 'grabbed', ?, ?) RETURNING id",
    )
    .bind(media_type)
    .bind(tmdb_id)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .fetch_one(db.pool())
    .await
    .expect("item");

    sqlx::query(
        "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
         VALUES (?, 'nyaa', 'Some Movie 2026 1080p', ?, ?)",
    )
    .bind(item_id)
    .bind(hash)
    .bind(NOW_MS - 8 * HOUR_MS)
    .execute(db.pool())
    .await
    .expect("grab");
    item_id
}

/// A `media_items` row, as the library scanner would have written it.
async fn seed_library(db: &TestDb, id: &str, tmdb_id: i64, library_type: &str) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at, tmdb_id)
         VALUES (?, ?, 'Some Movie', '/srv/media/some-movie.mkv', ?, ?, ?)",
    )
    .bind(id)
    .bind(library_type)
    .bind(NOW_MS)
    .bind(NOW_MS)
    .bind(tmdb_id)
    .execute(db.pool())
    .await
    .expect("library row");
}

async fn seed_request(db: &TestDb, user: &str, tmdb_id: i64, media_type: &str, kind: &str) {
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, display_name, created_at, updated_at)
         VALUES (?, ?, 'x', ?, ?, ?)",
    )
    .bind(user)
    .bind(user)
    .bind(format!("{user} display"))
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("user");

    sqlx::query(
        "INSERT INTO media_requests
             (user_id, tmdb_id, media_type, title, year, poster_path, status, request_type,
              created_at, updated_at)
         VALUES (?, ?, ?, 'Some Movie', 2026, '/poster.jpg', 'approved', ?, ?, ?)",
    )
    .bind(user)
    .bind(tmdb_id)
    .bind(media_type)
    .bind(kind)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .execute(db.pool())
    .await
    .expect("request");
}

async fn item_row(db: &TestDb, item_id: i64) -> (String, Option<i64>) {
    sqlx::query_as("SELECT status, download_completed_at FROM monitored_items WHERE id = ?")
        .bind(item_id)
        .fetch_one(db.pool())
        .await
        .expect("item row")
}

async fn request_row(db: &TestDb, user: &str) -> (String, Option<i64>, Option<i64>) {
    sqlx::query_as(
        "SELECT status, available_at, auto_delete_at FROM media_requests WHERE user_id = ?",
    )
    .bind(user)
    .fetch_one(db.pool())
    .await
    .expect("request row")
}

#[tokio::test]
async fn a_seeding_torrent_stamps_the_completion_time_once() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(550), "aabbcc").await;
    let client = FakeClient::holding(vec![torrent("AABBCC", "stalledUP")]);

    assert_eq!(
        mark_completed_downloads(db.pool(), &client, NOW_MS)
            .await
            .expect("sweep"),
        1
    );
    assert_eq!(item_row(&db, item_id).await.1, Some(NOW_MS));

    // Half an hour later the torrent is still seeding. The window must not restart, or nothing
    // would ever reach its expiry.
    assert_eq!(
        mark_completed_downloads(db.pool(), &client, NOW_MS + 30 * 60_000)
            .await
            .expect("second sweep"),
        0
    );
    assert_eq!(item_row(&db, item_id).await.1, Some(NOW_MS));
}

#[tokio::test]
async fn a_torrent_that_is_still_downloading_is_not_complete() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(550), "aabbcc").await;
    // stalledDL and stalledUP normalise to the same value; only the raw state tells them apart.
    let client = FakeClient::holding(vec![torrent("aabbcc", "stalledDL")]);

    assert_eq!(
        mark_completed_downloads(db.pool(), &client, NOW_MS)
            .await
            .expect("sweep"),
        0
    );
    assert_eq!(item_row(&db, item_id).await.1, None);
}

#[tokio::test]
async fn nothing_awaiting_completion_does_not_call_the_client_at_all() {
    let db = TestDb::new().await.expect("db");
    let client = FakeClient::holding(vec![torrent("aabbcc", "uploading")]);

    assert_eq!(
        mark_completed_downloads(db.pool(), &client, NOW_MS)
            .await
            .expect("sweep"),
        0
    );
    assert_eq!(client.calls(), 0, "no work means no request");
}

#[tokio::test]
async fn an_unreachable_client_leaves_the_sweep_to_carry_on() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(550), "aabbcc").await;
    seed_library(&db, "lib-1", 550, "movie").await;

    // The library check does not need the download client, so an import is still confirmed.
    let imported = check_availability(db.pool(), &FakeClient::unreachable(), &Discard, NOW_MS)
        .await
        .expect("sweep");

    assert_eq!(imported, 1);
    let (status, completed) = item_row(&db, item_id).await;
    assert_eq!(status, "imported");
    assert_eq!(completed, None, "never seen finishing, so never stamped");
}

#[tokio::test]
async fn an_item_in_the_library_is_imported_and_its_request_becomes_available() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(550), "aabbcc").await;
    seed_library(&db, "lib-1", 550, "movie").await;
    seed_request(&db, "alice", 550, "movie", "quick").await;
    let sink = Collected::default();
    let client = FakeClient::holding(vec![torrent("aabbcc", "uploading")]);

    assert_eq!(
        check_availability(db.pool(), &client, &sink, NOW_MS)
            .await
            .expect("sweep"),
        1
    );

    let (status, completed) = item_row(&db, item_id).await;
    assert_eq!(status, "imported");
    assert_eq!(completed, Some(NOW_MS));

    let (request_status, available_at, auto_delete_at) = request_row(&db, "alice").await;
    assert_eq!(request_status, "available");
    assert_eq!(available_at, Some(NOW_MS));
    assert_eq!(auto_delete_at, Some(NOW_MS + AUTO_DELETE_MS));

    let sent = sink.sent().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].title, "Some Movie");
    assert_eq!(sent[0].year, Some(2026));
    assert_eq!(sent[0].media_type, "movie");
    assert_eq!(sent[0].requested_by.as_deref(), Some("alice display"));
    assert_eq!(sent[0].poster_path.as_deref(), Some("/poster.jpg"));
}

#[tokio::test]
async fn the_delete_window_runs_from_the_download_not_from_the_scan() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(550), "aabbcc").await;
    // Finished six hours ago; the scanner only picked it up now.
    let finished = NOW_MS - 6 * HOUR_MS;
    sqlx::query("UPDATE monitored_items SET download_completed_at = ? WHERE id = ?")
        .bind(finished)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("stamp");
    seed_library(&db, "lib-1", 550, "movie").await;
    seed_request(&db, "alice", 550, "movie", "quick").await;

    check_availability(db.pool(), &FakeClient::unreachable(), &Discard, NOW_MS)
        .await
        .expect("sweep");

    let (_, _, auto_delete_at) = request_row(&db, "alice").await;
    assert_eq!(
        auto_delete_at,
        Some(finished + AUTO_DELETE_MS),
        "the user gets the full window, not one already six hours spent"
    );
}

#[tokio::test]
async fn a_long_term_request_keeps_its_copy() {
    let db = TestDb::new().await.expect("db");
    seed_item(&db, "movie", Some(550), "aabbcc").await;
    seed_library(&db, "lib-1", 550, "movie").await;
    seed_request(&db, "alice", 550, "movie", "longterm").await;

    check_availability(db.pool(), &FakeClient::unreachable(), &Discard, NOW_MS)
        .await
        .expect("sweep");

    let (status, _, auto_delete_at) = request_row(&db, "alice").await;
    assert_eq!(status, "available");
    assert_eq!(auto_delete_at, None, "only quick requests expire");
}

#[tokio::test]
async fn a_series_is_matched_against_the_type_the_scanner_writes() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "tv", Some(1399), "aabbcc").await;
    // monitored_items calls it 'tv'; media_items calls it 'series'. Matching on the wrong one
    // leaves every show stuck at 'grabbed' forever.
    seed_library(&db, "lib-1", 1399, "series").await;
    seed_episode(&db, "ep", "lib-1", (1, 1), NOW_MS).await;
    seed_request(&db, "alice", 1399, "tv", "quick").await;
    let sink = Collected::default();

    assert_eq!(
        check_availability(db.pool(), &FakeClient::unreachable(), &sink, NOW_MS)
            .await
            .expect("sweep"),
        1
    );
    assert_eq!(item_row(&db, item_id).await.0, "imported");
    assert_eq!(request_row(&db, "alice").await.0, "available");
    assert_eq!(sink.sent().await[0].media_type, "tv");
}

#[tokio::test]
async fn a_movie_is_not_confirmed_by_a_series_with_the_same_tmdb_id() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(1399), "aabbcc").await;
    seed_library(&db, "lib-1", 1399, "series").await;

    assert_eq!(
        check_availability(db.pool(), &FakeClient::unreachable(), &Discard, NOW_MS)
            .await
            .expect("sweep"),
        0
    );
    assert_eq!(item_row(&db, item_id).await.0, "grabbed");
}

#[tokio::test]
async fn an_item_with_no_tmdb_id_is_never_guessed_at() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", None, "aabbcc").await;
    seed_library(&db, "lib-1", 550, "movie").await;

    assert_eq!(
        check_availability(db.pool(), &FakeClient::unreachable(), &Discard, NOW_MS)
            .await
            .expect("sweep"),
        0
    );
    assert_eq!(item_row(&db, item_id).await.0, "grabbed");
}

#[tokio::test]
async fn a_title_nobody_requested_still_imports_and_notifies_no_one() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(550), "aabbcc").await;
    seed_library(&db, "lib-1", 550, "movie").await;
    let sink = Collected::default();

    assert_eq!(
        check_availability(db.pool(), &FakeClient::unreachable(), &sink, NOW_MS)
            .await
            .expect("sweep"),
        1
    );
    assert_eq!(item_row(&db, item_id).await.0, "imported");
    assert!(sink.sent().await.is_empty());
}

#[tokio::test]
async fn a_request_that_already_went_available_does_not_notify_again() {
    let db = TestDb::new().await.expect("db");
    seed_item(&db, "movie", Some(550), "aabbcc").await;
    seed_library(&db, "lib-1", 550, "movie").await;
    seed_request(&db, "alice", 550, "movie", "quick").await;
    // Another path — an importer route — got there first.
    sqlx::query("UPDATE media_requests SET status = 'available' WHERE user_id = 'alice'")
        .execute(db.pool())
        .await
        .expect("already available");
    let sink = Collected::default();

    check_availability(db.pool(), &FakeClient::unreachable(), &sink, NOW_MS)
        .await
        .expect("sweep");

    assert!(
        sink.sent().await.is_empty(),
        "whoever flips the row owns the notification; the loser tells nobody"
    );
}

#[tokio::test]
async fn every_requester_of_a_title_is_told() {
    let db = TestDb::new().await.expect("db");
    seed_item(&db, "movie", Some(550), "aabbcc").await;
    seed_library(&db, "lib-1", 550, "movie").await;
    seed_request(&db, "alice", 550, "movie", "quick").await;
    seed_request(&db, "bob", 550, "movie", "longterm").await;
    let sink = Collected::default();

    check_availability(db.pool(), &FakeClient::unreachable(), &sink, NOW_MS)
        .await
        .expect("sweep");

    let mut names: Vec<String> = sink
        .sent()
        .await
        .into_iter()
        .filter_map(|payload| payload.requested_by)
        .collect();
    names.sort();
    assert_eq!(names, ["alice display", "bob display"]);
    // Bob asked to keep his copy; Alice's expires. One title, two windows.
    assert_eq!(
        request_row(&db, "alice").await.2,
        Some(NOW_MS + AUTO_DELETE_MS)
    );
    assert_eq!(request_row(&db, "bob").await.2, None);
}

/// An upgrade puts an owned film back to `grabbed`. The copy in the library is the one being
/// replaced, so it is no evidence that the replacement arrived.
#[tokio::test]
async fn the_copy_an_upgrade_replaces_does_not_confirm_the_upgrade() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "movie", Some(42), "newhash").await;
    seed_library(&db, "lib-old", 42, "movie").await;
    sqlx::query(
        "INSERT INTO pending_upgrades
             (item_id, tmdb_id, media_type, old_info_hash, old_file_paths, old_score,
              new_info_hash, new_release, status, created_at)
         VALUES (?, 42, 'movie', 'oldhash', '[\"/srv/media/some-movie.mkv\"]', 0,
                 'newhash', 'Some.Movie.2160p', 'pending', ?)",
    )
    .bind(item_id)
    .bind(NOW_MS - HOUR_MS)
    .execute(db.pool())
    .await
    .expect("upgrade");

    check_availability(db.pool(), &FakeClient::unreachable(), &Discard, NOW_MS)
        .await
        .expect("sweep");
    assert_eq!(item_row(&db, item_id).await.0, "grabbed");
}

/// An episode as the scanner writes it: under its show, with no catalog id of its own.
async fn seed_episode(db: &TestDb, id: &str, series: &str, number: (i64, i64), added_at: i64) {
    sqlx::query(
        "INSERT INTO media_items
             (id, type, title, file_path, series_id, season_number, episode_number, added_at, updated_at)
         VALUES (?, 'episode', 'Some Show', ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(format!("/srv/media/tv/{id}.mkv"))
    .bind(series)
    .bind(number.0)
    .bind(number.1)
    .bind(added_at)
    .bind(added_at)
    .execute(db.pool())
    .await
    .expect("episode");
}

/// Someone who has season one asks for season two. Having the show is not having the season.
#[tokio::test]
async fn a_new_season_is_available_only_once_an_episode_of_it_arrives() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "tv", Some(1399), "aabbcc").await;
    sqlx::query("UPDATE monitored_items SET scope_type = 'seasons', scope_seasons = '[2]'")
        .execute(db.pool())
        .await
        .expect("scope");
    seed_library(&db, "show", 1399, "series").await;
    seed_episode(&db, "old", "show", (1, 1), NOW_MS - 100 * HOUR_MS).await;
    // Another item's season, arriving meanwhile.
    seed_episode(&db, "other", "show", (3, 1), NOW_MS).await;
    let client = FakeClient::unreachable();

    let sweep = || check_availability(db.pool(), &client, &Discard, NOW_MS);
    assert_eq!(sweep().await.expect("sweep"), 0);
    assert_eq!(item_row(&db, item_id).await.0, "grabbed");

    seed_episode(&db, "new", "show", (2, 1), NOW_MS).await;
    assert_eq!(sweep().await.expect("sweep"), 1);
    assert_eq!(item_row(&db, item_id).await.0, "imported");
}
