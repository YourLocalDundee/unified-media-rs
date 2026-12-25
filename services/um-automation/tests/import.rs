//! The importer against a real database, real files and a fake download client.
//!
//! Three routes in — the client moves it, the library already has it, or it is found among the
//! finished downloads — plus the cases where none of them apply and the item has to be left exactly
//! as it was for the next tick.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use um_automation::client::{TorrentLister, TorrentMover};
use um_automation::import::{run, Importer};
use um_automation::notify::Collected;
use um_automation::scan::Recorded;
use um_clients::download::{DetailedTorrent, DownloadError};
use um_db::testing::TestDb;
use um_storage::MediaRoots;

const NOW_MS: i64 = 1_787_400_000_000;
const HOUR_MS: i64 = 3_600_000;

#[derive(Default)]
struct FakeClient {
    torrents: Vec<DetailedTorrent>,
    moved: Mutex<Vec<(String, String)>>,
    listing_fails: bool,
    move_fails: bool,
}

impl FakeClient {
    fn holding(torrents: Vec<DetailedTorrent>) -> Self {
        Self {
            torrents,
            ..Self::default()
        }
    }

    fn moved(&self) -> Vec<(String, String)> {
        self.moved.lock().expect("moved").clone()
    }
}

#[async_trait]
impl TorrentLister for FakeClient {
    async fn list_torrents(&self) -> um_clients::download::Result<Vec<DetailedTorrent>> {
        if self.listing_fails {
            return Err(DownloadError::Login("invalid credentials".to_string()));
        }
        Ok(self.torrents.clone())
    }
}

#[async_trait]
impl TorrentMover for FakeClient {
    async fn move_torrent(&self, hash: &str, location: &str) -> um_clients::download::Result<()> {
        if self.move_fails {
            return Err(DownloadError::Http {
                method: "POST",
                path: "/api/v2/torrents/setLocation".to_string(),
                status: 409,
            });
        }
        self.moved
            .lock()
            .expect("moved")
            .push((hash.to_string(), location.to_string()));
        Ok(())
    }
}

fn finished(hash: &str) -> DetailedTorrent {
    DetailedTorrent {
        hash: hash.to_string(),
        name: "Arrival.2016.1080p.BluRay.x264-GROUP".to_string(),
        state: "uploading".to_string(),
        added_on: (NOW_MS - 6 * HOUR_MS) / 1000,
        num_seeds: 5,
        num_leechs: 1,
        progress: 1.0,
        ..DetailedTorrent::default()
    }
}

/// A library tree with a movies root and a tv root, plus a finished-downloads directory.
struct Tree {
    _dir: tempfile::TempDir,
    movies: PathBuf,
    tv: PathBuf,
    downloads: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let movies = dir.path().join("library/movies");
        let tv = dir.path().join("library/tv");
        let downloads = dir.path().join("downloads/complete");
        for path in [&movies, &tv, &downloads] {
            std::fs::create_dir_all(path).expect("mkdir");
        }
        Self {
            _dir: dir,
            movies,
            tv,
            downloads,
        }
    }

    fn roots(&self) -> MediaRoots {
        MediaRoots::parse(&format!(
            "{}:{}",
            self.movies.to_string_lossy(),
            self.tv.to_string_lossy()
        ))
    }

    /// A finished download: a directory holding one video file, as a multi-file torrent leaves it.
    fn download_dir(&self, name: &str, file: &str) -> PathBuf {
        let dir = self.downloads.join(name);
        std::fs::create_dir_all(&dir).expect("download dir");
        std::fs::write(dir.join(file), b"video").expect("write");
        dir
    }

    /// A finished single-file download.
    fn download_file(&self, name: &str) -> PathBuf {
        let path = self.downloads.join(name);
        std::fs::write(&path, b"video").expect("write");
        path
    }
}

async fn seed_item(
    db: &TestDb,
    media_type: &str,
    title: &str,
    year: Option<i64>,
    tmdb_id: Option<i64>,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO monitored_items (type, title, year, tmdb_id, status, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'grabbed', ?, ?) RETURNING id",
    )
    .bind(media_type)
    .bind(title)
    .bind(year)
    .bind(tmdb_id)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .fetch_one(db.pool())
    .await
    .expect("item")
}

async fn seed_grab(db: &TestDb, item_id: i64, hash: &str, release_title: &str) {
    sqlx::query(
        "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
         VALUES (?, 'nyaa', ?, ?, ?)",
    )
    .bind(item_id)
    .bind(release_title)
    .bind(hash)
    .bind(NOW_MS - 8 * HOUR_MS)
    .execute(db.pool())
    .await
    .expect("grab");
}

async fn seed_library(db: &TestDb, id: &str, tmdb_id: i64, library_type: &str) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, tmdb_id, added_at, updated_at)
         VALUES (?, ?, 'Arrival', '/some/path.mkv', ?, ?, ?)",
    )
    .bind(id)
    .bind(library_type)
    .bind(tmdb_id)
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("library row");
}

async fn seed_request(db: &TestDb, user: &str, tmdb_id: i64, media_type: &str) {
    sqlx::query("INSERT INTO users (id, username, password_hash, created_at, updated_at) VALUES (?, ?, 'x', ?, ?)")
        .bind(user)
        .bind(user)
        .bind(NOW_MS)
        .bind(NOW_MS)
        .execute(db.pool())
        .await
        .expect("user");
    sqlx::query(
        "INSERT INTO media_requests
             (user_id, tmdb_id, media_type, title, status, request_type, created_at, updated_at)
         VALUES (?, ?, ?, 'Arrival', 'approved', 'quick', ?, ?)",
    )
    .bind(user)
    .bind(tmdb_id)
    .bind(media_type)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .execute(db.pool())
    .await
    .expect("request");
}

async fn item_status(db: &TestDb, id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM monitored_items WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("status")
}

async fn request_status(db: &TestDb, user: &str) -> (String, Option<i64>) {
    sqlx::query_as("SELECT status, auto_delete_at FROM media_requests WHERE user_id = ?")
        .bind(user)
        .fetch_one(db.pool())
        .await
        .expect("request")
}

fn importer<'a>(
    tree: &'a Tree,
    roots: &'a MediaRoots,
    client: &'a FakeClient,
    scanner: &'a Recorded,
    sink: &'a Collected,
) -> Importer<'a> {
    Importer {
        roots,
        downloads_complete: &tree.downloads,
        client,
        scanner,
        sink,
    }
}

#[tokio::test]
async fn a_finished_torrent_is_moved_by_the_client_and_the_library_told_to_look() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;
    seed_request(&db, "alice", 329865, "movie").await;

    let (roots, client) = (tree.roots(), FakeClient::holding(vec![finished("AABBCC")]));
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        1
    );

    let target = tree.movies.join("Arrival (2016)");
    // Moved by the hash the grab recorded rather than the client's spelling of it; the client
    // matches hashes case-insensitively.
    assert_eq!(
        client.moved(),
        [("aabbcc".to_string(), target.to_string_lossy().into_owned())]
    );
    assert_eq!(scanner.scanned().await, [target.to_string_lossy()]);
    assert_eq!(item_status(&db, item_id).await, "imported");

    let (status, auto_delete_at) = request_status(&db, "alice").await;
    assert_eq!(status, "available");
    // A quick request's 48 hours start here (no completion time was recorded, so from now). Left
    // unset, as the reference did, the request never expired.
    assert_eq!(auto_delete_at, Some(NOW_MS + 48 * HOUR_MS));
    assert_eq!(sink.sent().await.len(), 1);
}

#[tokio::test]
async fn a_torrent_that_is_still_downloading_is_left_where_it_is() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;

    let downloading = DetailedTorrent {
        state: "downloading".to_string(),
        progress: 0.4,
        ..finished("aabbcc")
    };
    let (roots, client) = (tree.roots(), FakeClient::holding(vec![downloading]));
    let (scanner, sink) = (Recorded::default(), Collected::default());

    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        0
    );
    assert!(client.moved().is_empty());
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_departed_torrent_whose_title_is_already_in_the_library_is_just_marked() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;
    seed_library(&db, "lib-1", 329865, "movie").await;
    seed_request(&db, "alice", 329865, "movie").await;

    // The client no longer has this torrent.
    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        1
    );

    assert!(
        client.moved().is_empty(),
        "nothing to move; it is already there"
    );
    assert_eq!(item_status(&db, item_id).await, "imported");
    assert_eq!(request_status(&db, "alice").await.0, "available");
}

#[tokio::test]
async fn a_show_counts_as_in_the_library_once_an_episode_is() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "tv", "Some Show", Some(2011), Some(1399)).await;
    seed_grab(&db, item_id, "aabbcc", "Some.Show.S01.1080p.WEB-DL").await;
    // The scanner writes episodes; the series stub alone is not the content arriving.
    seed_library(&db, "lib-ep", 1399, "episode").await;

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        1
    );
    assert_eq!(item_status(&db, item_id).await, "imported");
}

#[tokio::test]
async fn a_departed_torrent_is_found_among_the_finished_downloads_and_moved_in() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
    // A tracker-prefixed directory name, as several of them arrive.
    let source = tree.download_dir(
        "www.UIndex.org    -    Arrival.2016.1080p.BluRay.x264-GROUP",
        "arrival.mkv",
    );
    tree.download_dir("Some.Other.Film.2019.1080p.WEB-DL", "other.mkv");

    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(&db, item_id, "aabbcc", release).await;

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        1
    );

    let target = tree.movies.join("Arrival (2016)");
    assert!(target.join("arrival.mkv").exists());
    // Moved, not linked: the library holds the only copy and nothing stays in downloads.
    assert!(!source.exists());
    assert_eq!(scanner.scanned().await, [target.to_string_lossy()]);
    assert_eq!(item_status(&db, item_id).await, "imported");
}

#[tokio::test]
async fn a_single_file_download_is_placed_under_its_own_directory() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
    tree.download_file("Arrival.2016.1080p.BluRay.x264-GROUP.mkv");

    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(&db, item_id, "aabbcc", release).await;

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    run(
        db.pool(),
        &importer(&tree, &roots, &client, &scanner, &sink),
        NOW_MS,
    )
    .await
    .expect("import");

    assert!(tree
        .movies
        .join("Arrival (2016)/Arrival.2016.1080p.BluRay.x264-GROUP.mkv")
        .exists());
}

#[tokio::test]
async fn only_the_video_files_come_out_of_a_multi_file_download() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
    let source = tree.download_dir(release, "arrival.mkv");
    std::fs::write(source.join("readme.nfo"), b"scene notes").expect("nfo");
    std::fs::write(source.join("sample.txt"), b"tracker ad").expect("txt");

    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(&db, item_id, "aabbcc", release).await;

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    run(
        db.pool(),
        &importer(&tree, &roots, &client, &scanner, &sink),
        NOW_MS,
    )
    .await
    .expect("import");

    let target = tree.movies.join("Arrival (2016)");
    assert!(target.join("arrival.mkv").exists());
    assert!(!target.join("readme.nfo").exists());
    assert!(!target.join("sample.txt").exists());
}

#[tokio::test]
async fn a_download_nothing_matches_leaves_the_item_for_the_next_tick() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    tree.download_dir("Completely.Unrelated.2019.1080p", "other.mkv");

    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        0
    );
    assert_eq!(item_status(&db, item_id).await, "grabbed");
    assert!(!tree.movies.join("Arrival (2016)").exists());
}

#[tokio::test]
async fn a_grab_with_no_info_hash_still_reaches_the_fallback_routes() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
    tree.download_dir(release, "arrival.mkv");

    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    // A magnet add that never surfaced a hash: there is nothing to look up in the client.
    seed_grab(&db, item_id, "", release).await;

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        1
    );
    assert!(tree.movies.join("Arrival (2016)/arrival.mkv").exists());
}

#[tokio::test]
async fn a_superseded_grab_is_not_the_release_to_look_for() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "deadbeef",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;
    sqlx::query("UPDATE grab_history SET superseded_at = ? WHERE item_id = ?")
        .bind(NOW_MS - HOUR_MS)
        .bind(item_id)
        .execute(db.pool())
        .await
        .expect("supersede");

    // The client still lists the superseded torrent. Following it would import a release the
    // duplicate resolver already deleted.
    let (roots, client) = (
        tree.roots(),
        FakeClient::holding(vec![finished("deadbeef")]),
    );
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        0
    );
    assert!(client.moved().is_empty());
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_media_type_with_no_configured_root_is_refused_rather_than_guessed_at() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "tv", "Some Show", Some(2011), Some(1399)).await;
    seed_grab(&db, item_id, "aabbcc", "Some.Show.S01.1080p.WEB-DL").await;

    // Only a movies root: there is nowhere the scanner would look for this show.
    let roots = MediaRoots::parse(&tree.movies.to_string_lossy());
    let client = FakeClient::holding(vec![finished("aabbcc")]);
    let (scanner, sink) = (Recorded::default(), Collected::default());

    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        0
    );
    assert!(client.moved().is_empty());
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_move_the_client_refuses_leaves_the_item_grabbed() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;

    let roots = tree.roots();
    let client = FakeClient {
        move_fails: true,
        ..FakeClient::holding(vec![finished("aabbcc")])
    };
    let (scanner, sink) = (Recorded::default(), Collected::default());

    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        0
    );
    assert_eq!(item_status(&db, item_id).await, "grabbed");
    assert!(scanner.scanned().await.is_empty());
}

#[tokio::test]
async fn an_unreachable_client_imports_nothing_and_is_not_a_failure() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;

    let roots = tree.roots();
    let client = FakeClient {
        listing_fails: true,
        ..FakeClient::default()
    };
    let (scanner, sink) = (Recorded::default(), Collected::default());

    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        0
    );
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_title_nobody_requested_imports_without_notifying_anyone() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;

    let (roots, client) = (tree.roots(), FakeClient::holding(vec![finished("aabbcc")]));
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        1
    );
    assert_eq!(item_status(&db, item_id).await, "imported");
    assert!(sink.sent().await.is_empty());
}

#[tokio::test]
async fn an_item_with_no_tmdb_id_is_still_placed() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    // No TMDB id, so the availability sweep can never confirm this one — the importer is the only
    // route it has.
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), None).await;
    seed_grab(
        &db,
        item_id,
        "aabbcc",
        "Arrival.2016.1080p.BluRay.x264-GROUP",
    )
    .await;

    let (roots, client) = (tree.roots(), FakeClient::holding(vec![finished("aabbcc")]));
    let (scanner, sink) = (Recorded::default(), Collected::default());
    assert_eq!(
        run(
            db.pool(),
            &importer(&tree, &roots, &client, &scanner, &sink),
            NOW_MS
        )
        .await
        .expect("import"),
        1
    );
    assert_eq!(
        client.moved()[0].1,
        Path::new(&tree.movies)
            .join("Arrival (2016)")
            .to_string_lossy()
    );
    assert_eq!(item_status(&db, item_id).await, "imported");
}

#[tokio::test]
async fn a_departed_upgrade_is_placed_rather_than_taken_for_the_copy_it_replaces() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let release = "Arrival.2016.2160p.BluRay.x265-GROUP";
    tree.download_dir(release, "arrival-2160p.mkv");
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(&db, item_id, "newhash", release).await;
    seed_library(&db, "lib-old", 329865, "movie").await;
    sqlx::query(
        "INSERT INTO pending_upgrades
             (item_id, tmdb_id, media_type, old_info_hash, old_file_paths, old_score,
              new_info_hash, new_release, status, created_at)
         SELECT ?, 329865, 'movie', 'oldhash', json_array(file_path), 0, 'newhash', 'x', 'pending', ?
         FROM media_items WHERE id = 'lib-old'",
    )
    .bind(item_id)
    .bind(NOW_MS - HOUR_MS)
    .execute(db.pool())
    .await
    .expect("upgrade");

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    run(
        db.pool(),
        &importer(&tree, &roots, &client, &scanner, &sink),
        NOW_MS,
    )
    .await
    .expect("import");
    assert!(tree
        .movies
        .join("Arrival (2016)/arrival-2160p.mkv")
        .exists());
}

/// A file where the title's directory should go makes the placement fail.
#[tokio::test]
async fn an_item_that_cannot_be_placed_does_not_stop_the_ones_behind_it() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    tree.download_dir("Arrival.2016.1080p.BluRay.x264-GROUP", "arrival.mkv");
    tree.download_dir("Dune.2021.1080p.BluRay.x264-GROUP", "dune.mkv");
    std::fs::write(tree.movies.join("Arrival (2016)"), b"in the way").expect("write");

    let stuck = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(&db, stuck, "aa", "Arrival.2016.1080p.BluRay.x264-GROUP").await;
    let behind = seed_item(&db, "movie", "Dune", Some(2021), Some(438631)).await;
    seed_grab(&db, behind, "bb", "Dune.2021.1080p.BluRay.x264-GROUP").await;

    let (roots, client) = (tree.roots(), FakeClient::default());
    let (scanner, sink) = (Recorded::default(), Collected::default());
    let imported = run(
        db.pool(),
        &importer(&tree, &roots, &client, &scanner, &sink),
        NOW_MS,
    )
    .await
    .expect("one item's trouble is not the tick's");
    assert_eq!(imported, 1);
    assert_eq!(item_status(&db, stuck).await, "grabbed");
    assert_eq!(item_status(&db, behind).await, "imported");
}

struct OneHour;

#[async_trait]
impl um_library::scanner::Duration for OneHour {
    async fn seconds(&self, _path: &std::path::Path) -> Option<f64> {
        Some(3600.0)
    }
}

#[tokio::test]
async fn what_was_placed_is_in_the_library_straight_away() {
    let db = TestDb::new().await.expect("db");
    let tree = Tree::new();
    let release = "Arrival.2016.1080p.BluRay.x264-GROUP";
    tree.download_dir(release, "Arrival.2016.1080p.mkv");
    let item_id = seed_item(&db, "movie", "Arrival", Some(2016), Some(329865)).await;
    seed_grab(&db, item_id, "aabbcc", release).await;

    let (roots, client, sink) = (tree.roots(), FakeClient::default(), Collected::default());
    let scanner = um_automation::scan::Library {
        pool: db.pool().clone(),
        roots: vec![tree.movies.clone(), tree.tv.clone()],
        duration: std::sync::Arc::new(OneHour),
        settle: std::time::Duration::ZERO,
    };
    run(
        db.pool(),
        &Importer {
            roots: &roots,
            downloads_complete: &tree.downloads,
            client: &client,
            scanner: &scanner,
            sink: &sink,
        },
        NOW_MS,
    )
    .await
    .expect("import");

    let paths: Vec<String> = sqlx::query_scalar("SELECT file_path FROM media_items")
        .fetch_all(db.pool())
        .await
        .expect("rows");
    assert_eq!(
        paths,
        [tree
            .movies
            .join("Arrival (2016)/Arrival.2016.1080p.mkv")
            .to_string_lossy()]
    );
}
