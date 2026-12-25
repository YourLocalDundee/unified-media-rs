//! Auto-delete against a real database and real files.
//!
//! This is the one job that deletes a user's media, so the tests are mostly about what it must
//! *not* take: library the user already had, content another request still wants, anything outside
//! a configured media root, and any request that was not a quick one.

use std::path::{Path, PathBuf};

use um_automation::auto_delete::run;
use um_db::testing::TestDb;
use um_storage::MediaRoots;

const NOW_MS: i64 = 1_787_400_000_000;
const HOUR_MS: i64 = 3_600_000;

struct Library {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Library {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().join("movies");
        std::fs::create_dir_all(&root).expect("root");
        Self { _dir: dir, root }
    }

    fn roots(&self) -> MediaRoots {
        MediaRoots::parse(&self.root.to_string_lossy())
    }

    /// A file inside a per-title directory, as the library lays them out.
    fn file(&self, title_dir: &str, name: &str) -> String {
        let dir = self.root.join(title_dir);
        std::fs::create_dir_all(&dir).expect("title dir");
        let path = dir.join(name);
        std::fs::write(&path, b"video").expect("write");
        path.to_string_lossy().into_owned()
    }
}

/// A quick request that is due for deletion.
async fn seed_request(
    db: &TestDb,
    user: &str,
    tmdb_id: i64,
    media_type: &str,
    status: &str,
    auto_approved: i64,
    auto_delete_at: Option<i64>,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO media_requests
             (user_id, tmdb_id, media_type, title, status, request_type, auto_approved,
              auto_delete_at, created_at, updated_at)
         VALUES (?, ?, ?, 'Arrival', ?, 'quick', ?, ?, ?, ?) RETURNING id",
    )
    .bind(user)
    .bind(tmdb_id)
    .bind(media_type)
    .bind(status)
    .bind(auto_approved)
    .bind(auto_delete_at)
    .bind(NOW_MS - 72 * HOUR_MS)
    .bind(NOW_MS)
    .fetch_one(db.pool())
    .await
    .expect("request")
}

async fn seed_library_row(
    db: &TestDb,
    id: &str,
    tmdb_id: i64,
    library_type: &str,
    file_path: Option<&str>,
    added_at: i64,
) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, tmdb_id, added_at, updated_at)
         VALUES (?, ?, 'Arrival', ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(library_type)
    .bind(file_path)
    .bind(tmdb_id)
    .bind(added_at)
    .bind(added_at)
    .execute(db.pool())
    .await
    .expect("library row");
}

async fn request_status(db: &TestDb, id: i64) -> (String, Option<i64>) {
    sqlx::query_as("SELECT status, auto_delete_at FROM media_requests WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("request row")
}

async fn library_ids(db: &TestDb) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM media_items ORDER BY id")
        .fetch_all(db.pool())
        .await
        .expect("ids")
}

#[tokio::test]
async fn an_expired_quick_request_loses_its_file_and_its_slot() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let file = library.file("Arrival (2016)", "arrival.mkv");
    let request = seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        Some(&file),
        NOW_MS - 48 * HOUR_MS,
    )
    .await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        1
    );

    assert!(!Path::new(&file).exists());
    assert!(library_ids(&db).await.is_empty());
    // auto_delete_at is cleared too, so resetting the status by hand cannot re-trigger this.
    assert_eq!(
        request_status(&db, request).await,
        ("expired".to_string(), None)
    );
    assert!(
        !library.root.join("Arrival (2016)").exists(),
        "the emptied title directory is swept"
    );
    assert!(
        library.root.exists(),
        "the media root itself is never removed"
    );
}

#[tokio::test]
async fn subtitles_beside_the_file_go_with_it() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let file = library.file("Arrival (2016)", "arrival.mkv");
    let subtitle = library.file("Arrival (2016)", "arrival.en.srt");
    let poster = library.file("Arrival (2016)", "poster.jpg");
    seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        Some(&file),
        NOW_MS - 48 * HOUR_MS,
    )
    .await;

    run(db.pool(), &library.roots(), NOW_MS).await.expect("run");

    assert!(
        !Path::new(&subtitle).exists(),
        "subtitles are not tracked as rows"
    );
    assert!(
        !Path::new(&poster).exists() && !Path::new(&file).parent().expect("parent").exists(),
        "the folder goes whole once its film has: nothing is left holding only artwork"
    );
}

#[tokio::test]
async fn library_the_user_already_had_is_never_touched() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let owned = library.file("Arrival (2016)", "arrival-owned.mkv");
    // Added a week before the request was made: this is the user's own copy.
    let request = seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(
        &db,
        "lib-owned",
        329865,
        "movie",
        Some(&owned),
        NOW_MS - 7 * 24 * HOUR_MS,
    )
    .await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        1
    );

    assert!(Path::new(&owned).exists());
    assert_eq!(library_ids(&db).await, ["lib-owned"]);
    assert_eq!(request_status(&db, request).await.0, "expired");
}

#[tokio::test]
async fn a_title_another_request_still_wants_keeps_its_files() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let file = library.file("Arrival (2016)", "arrival.mkv");
    let expiring = seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    // Bob asked for the same film and is still waiting on approval.
    let bob = seed_request(&db, "bob", 329865, "movie", "pending", 0, None).await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        Some(&file),
        NOW_MS - 48 * HOUR_MS,
    )
    .await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        1
    );

    assert!(Path::new(&file).exists(), "Bob is still waiting on this");
    assert_eq!(library_ids(&db).await, ["lib-1"]);
    assert_eq!(request_status(&db, expiring).await.0, "expired");
    assert_eq!(request_status(&db, bob).await.0, "pending");
}

#[tokio::test]
async fn a_request_that_expired_long_ago_does_not_keep_a_title_alive() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let file = library.file("Arrival (2016)", "arrival.mkv");
    seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    // Bob's own request already expired — a terminal state, so it is not "still wanted".
    seed_request(&db, "bob", 329865, "movie", "expired", 1, None).await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        Some(&file),
        NOW_MS - 48 * HOUR_MS,
    )
    .await;

    run(db.pool(), &library.roots(), NOW_MS).await.expect("run");
    assert!(!Path::new(&file).exists());
}

#[tokio::test]
async fn a_long_term_request_is_never_auto_deleted() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let file = library.file("Arrival (2016)", "arrival.mkv");
    // auto_approved = 0: a long-term request that somehow acquired a deletion time.
    let request = seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        0,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        Some(&file),
        NOW_MS - 48 * HOUR_MS,
    )
    .await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        0
    );
    assert!(Path::new(&file).exists());
    assert_eq!(request_status(&db, request).await.0, "available");
}

#[tokio::test]
async fn a_window_that_has_not_closed_yet_is_left_alone() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let file = library.file("Arrival (2016)", "arrival.mkv");
    seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS + HOUR_MS),
    )
    .await;
    seed_library_row(&db, "lib-1", 329865, "movie", Some(&file), NOW_MS - HOUR_MS).await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        0
    );
    assert!(Path::new(&file).exists());
}

#[tokio::test]
async fn a_tv_request_takes_its_episodes_and_the_series_stub() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let episode = library.file("Show/Season 1", "s01e01.mkv");
    seed_request(&db, "alice", 1399, "tv", "available", 1, Some(NOW_MS - 1)).await;
    seed_library_row(
        &db,
        "lib-ep",
        1399,
        "episode",
        Some(&episode),
        NOW_MS - HOUR_MS,
    )
    .await;
    // The series row carries no file, and still has to go or the library shows an empty show.
    seed_library_row(&db, "lib-series", 1399, "series", None, NOW_MS - HOUR_MS).await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        1
    );

    assert!(!Path::new(&episode).exists());
    assert!(library_ids(&db).await.is_empty());
    // Season directory emptied, and the show directory above it went with it.
    assert!(!library.root.join("Show").exists());
    assert!(library.root.exists());
}

#[tokio::test]
async fn a_directory_with_something_else_in_it_is_kept() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let episode = library.file("Show/Season 1", "s01e01.mkv");
    let other = library.file("Show/Season 1", "s01e02.mkv");
    seed_request(&db, "alice", 1399, "tv", "available", 1, Some(NOW_MS - 1)).await;
    seed_library_row(
        &db,
        "lib-ep",
        1399,
        "episode",
        Some(&episode),
        NOW_MS - HOUR_MS,
    )
    .await;

    run(db.pool(), &library.roots(), NOW_MS).await.expect("run");

    assert!(!Path::new(&episode).exists());
    assert!(Path::new(&other).exists());
    assert!(library.root.join("Show/Season 1").exists());
}

#[tokio::test]
async fn a_file_outside_every_media_root_leaves_its_directory_standing() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let outside = tempfile::tempdir().expect("outside");
    let stray_dir = outside.path().join("elsewhere");
    std::fs::create_dir_all(&stray_dir).expect("dir");
    let stray = stray_dir.join("arrival.mkv");
    std::fs::write(&stray, b"video").expect("write");

    seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        Some(&stray.to_string_lossy()),
        NOW_MS - HOUR_MS,
    )
    .await;

    run(db.pool(), &library.roots(), NOW_MS).await.expect("run");

    // The tracked file is still deleted — it is this request's — but the sweep does not follow it
    // out of the library and start removing directories it knows nothing about.
    assert!(!stray.exists());
    assert!(stray_dir.exists());
}

#[tokio::test]
async fn a_row_whose_file_is_already_gone_is_still_cleared() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let file = library.file("Arrival (2016)", "arrival.mkv");
    std::fs::remove_file(&file).expect("remove");
    let request = seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(&db, "lib-1", 329865, "movie", Some(&file), NOW_MS - HOUR_MS).await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        1
    );
    assert!(library_ids(&db).await.is_empty());
    assert_eq!(request_status(&db, request).await.0, "expired");
}

#[tokio::test]
async fn each_expiring_request_is_handled_even_when_they_share_nothing() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let first = library.file("Arrival (2016)", "arrival.mkv");
    let second = library.file("Dune (2021)", "dune.mkv");
    seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 2),
    )
    .await;
    seed_request(
        &db,
        "bob",
        438631,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        Some(&first),
        NOW_MS - HOUR_MS,
    )
    .await;
    seed_library_row(
        &db,
        "lib-2",
        438631,
        "movie",
        Some(&second),
        NOW_MS - HOUR_MS,
    )
    .await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        2
    );
    assert!(!Path::new(&first).exists());
    assert!(!Path::new(&second).exists());
    assert!(library_ids(&db).await.is_empty());
}

async fn seed_episode(db: &TestDb, id: &str, season: i64, file: &str, added_at: i64) {
    sqlx::query(
        "INSERT INTO media_items
             (id, type, title, file_path, series_id, season_number, episode_number, added_at, updated_at)
         VALUES (?, 'episode', 'Show', ?, 'show', ?, 1, ?, ?)",
    )
    .bind(id)
    .bind(file)
    .bind(season)
    .bind(added_at)
    .bind(added_at)
    .execute(db.pool())
    .await
    .expect("episode");
}

/// Episodes as the scanner writes them, with no catalog id of their own.
#[tokio::test]
async fn an_expired_season_goes_and_the_rest_of_the_show_stays() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    let request = seed_request(&db, "alice", 1399, "tv", "available", 1, Some(NOW_MS - 1)).await;
    sqlx::query("UPDATE media_requests SET scope_type = 'seasons', scope_seasons = '[2]'")
        .execute(db.pool())
        .await
        .expect("scope");
    seed_library_row(&db, "show", 1399, "series", None, NOW_MS - HOUR_MS).await;
    let recent = NOW_MS - HOUR_MS;
    let owned = library.file("Show/Season 1", "s01e01.mkv");
    let asked = library.file("Show/Season 2", "s02e01.mkv");
    let not_asked = library.file("Show/Season 3", "s03e01.mkv");
    seed_episode(&db, "ep1", 1, &owned, NOW_MS - 200 * HOUR_MS).await;
    seed_episode(&db, "ep2", 2, &asked, recent).await;
    seed_episode(&db, "ep3", 3, &not_asked, recent).await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        1
    );
    assert!(!Path::new(&asked).exists());
    assert!(Path::new(&owned).exists() && Path::new(&not_asked).exists());
    assert_eq!(library_ids(&db).await, ["ep1", "ep3", "show"]);
    assert_eq!(request_status(&db, request).await.0, "expired");
}

#[tokio::test]
async fn a_file_that_cannot_be_deleted_stays_in_the_library_and_is_tried_again() {
    let db = TestDb::new().await.expect("db");
    let library = Library::new();
    // A folder where the file should be is something unlink refuses whoever asks.
    let stuck = library.root.join("Arrival (2016)/arrival.mkv");
    std::fs::create_dir_all(&stuck).expect("mkdir");
    let request = seed_request(
        &db,
        "alice",
        329865,
        "movie",
        "available",
        1,
        Some(NOW_MS - 1),
    )
    .await;
    seed_library_row(
        &db,
        "lib-1",
        329865,
        "movie",
        stuck.to_str(),
        NOW_MS - HOUR_MS,
    )
    .await;

    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        0
    );
    assert_eq!(library_ids(&db).await, ["lib-1"]);
    assert_eq!(request_status(&db, request).await.0, "available");

    std::fs::remove_dir(&stuck).expect("rmdir");
    assert_eq!(
        run(db.pool(), &library.roots(), NOW_MS).await.expect("run"),
        1
    );
    assert_eq!(request_status(&db, request).await.0, "expired");
}
