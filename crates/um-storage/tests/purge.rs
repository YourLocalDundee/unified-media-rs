//! `purge_media_item` — the one operation in this port with no undo.
//!
//! Most of this file is about what a purge must **not** take. Deleting a file is not a mistake
//! anyone can walk back, so the scoping is asserted from both sides: the title's own files go, and
//! a different row that merely shares its TMDB id keeps everything.
//!
//! The other half is partial failure. A download client that cannot be reached, a file already
//! gone, a directory outside the library — none of them may abort the purge, and each has to leave
//! the database consistent with what is actually on disk.

use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use sqlx::SqlitePool;
use um_clients::download::{
    AddTorrentPayload, DownloadClient, DownloadError, MaindataResult, Result, Torrent,
    TorrentFilter, TransferInfo,
};
use um_db::testing::TestDb;
use um_storage::{purge_media_item, MediaRoots};

/// A client that records what it was told to delete, and can be made to fail.
struct StubClient {
    deleted: Mutex<Vec<String>>,
    /// What it lists: hash and content path.
    listed: Vec<(&'static str, String)>,
    fails: bool,
    listing_fails: bool,
}

impl StubClient {
    fn new() -> Self {
        Self {
            deleted: Mutex::new(Vec::new()),
            listed: Vec::new(),
            fails: false,
            listing_fails: false,
        }
    }

    fn failing() -> Self {
        Self {
            deleted: Mutex::new(Vec::new()),
            listed: Vec::new(),
            fails: true,
            listing_fails: false,
        }
    }

    fn deleted(&self) -> Vec<String> {
        self.deleted.lock().expect("lock").clone()
    }
}

#[async_trait]
impl DownloadClient for StubClient {
    async fn torrents(&self, _filter: &TorrentFilter) -> Result<Vec<Torrent>> {
        if self.listing_fails {
            return Err(DownloadError::Login("client unreachable".to_owned()));
        }
        Ok(self
            .listed
            .iter()
            .map(|(hash, content)| Torrent {
                hash: hash.to_string(),
                name: String::new(),
                state: um_clients::download::TorrentState::Uploading,
                progress: 1.0,
                dlspeed: 0,
                upspeed: 0,
                size: 0,
                downloaded: 0,
                eta: -1,
                category: String::new(),
                save_path: String::new(),
                content_path: content.clone(),
                added_on: 0,
            })
            .collect())
    }

    async fn transfer_info(&self) -> Result<TransferInfo> {
        unimplemented!("not reached by a purge")
    }

    async fn poll_maindata(&self, _rid: i64) -> Result<MaindataResult> {
        unimplemented!("not reached by a purge")
    }

    async fn add_torrent(&self, _payload: &AddTorrentPayload) -> Result<()> {
        unimplemented!("not reached by a purge")
    }

    async fn delete_torrents(&self, hashes: &[String], delete_files: bool) -> Result<()> {
        assert!(
            delete_files,
            "a purge deletes the data as well as the entry"
        );
        if self.fails {
            return Err(DownloadError::Login("client unreachable".to_owned()));
        }
        self.deleted.lock().expect("lock").extend_from_slice(hashes);
        Ok(())
    }

    async fn set_location(&self, _hashes: &[String], _location: &str) -> Result<()> {
        unimplemented!("not reached by a purge")
    }

    async fn pause_torrents(&self, _hashes: &[String]) -> Result<()> {
        unimplemented!("not reached by a purge")
    }

    async fn resume_torrents(&self, _hashes: &[String]) -> Result<()> {
        unimplemented!("not reached by a purge")
    }
}

async fn insert_item(
    pool: &SqlitePool,
    id: &str,
    kind: &str,
    title: &str,
    tmdb_id: Option<i64>,
    file_path: Option<&str>,
    series_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, tmdb_id, file_path, series_id, added_at,
                                  updated_at)
         VALUES (?, ?, ?, ?, ?, ?, 0, 0)",
    )
    .bind(id)
    .bind(kind)
    .bind(title)
    .bind(tmdb_id)
    .bind(file_path)
    .bind(series_id)
    .execute(pool)
    .await
    .expect("insert media item");
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

fn write_file(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create dirs");
    }
    std::fs::write(path, b"video").expect("write file");
}

#[tokio::test]
async fn an_unknown_id_purges_nothing() {
    let db = TestDb::new().await.expect("db");
    let roots = MediaRoots::parse("/media/movies");

    let summary = purge_media_item(db.pool(), &roots, None, "nope")
        .await
        .expect("purge");

    assert!(summary.is_none());
}

#[tokio::test]
async fn a_movie_loses_its_file_its_row_and_its_watch_state() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("movies");
    let film = root.join("Arrival (2016)/Arrival.mkv");
    write_file(&film);

    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        Some(329865),
        Some(film.to_str().expect("path")),
        None,
    )
    .await;
    sqlx::query(
        "INSERT INTO media_watch_state (user_id, media_id, position_ticks, updated_at)
         VALUES ('u1', 'm1', 42, 0)",
    )
    .execute(db.pool())
    .await
    .expect("watch state");

    let roots = MediaRoots::parse(root.to_str().expect("root"));
    let summary = purge_media_item(db.pool(), &roots, None, "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(summary.title, "Arrival");
    assert_eq!(summary.files_deleted, 1);
    assert_eq!(summary.rows_deleted, 1);
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);
    assert!(!film.exists());
    assert!(
        !film.parent().expect("parent").exists(),
        "the emptied film directory is tidied away"
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_items").await,
        0
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_watch_state").await,
        0
    );
}

/// The audit finding, from the side that matters: another row sharing a TMDB id keeps its file.
#[tokio::test]
async fn a_purge_never_reaches_a_file_belonging_to_another_row() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("movies");
    let target = root.join("Arrival (2016)/Arrival.mkv");
    let bystander = root.join("Arrival (2016) [4K]/Arrival.mkv");
    write_file(&target);
    write_file(&bystander);

    let db = TestDb::new().await.expect("db");
    // Same TMDB id, same type, different row — a re-import, or a second edition.
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        Some(329865),
        Some(target.to_str().unwrap()),
        None,
    )
    .await;
    insert_item(
        db.pool(),
        "m2",
        "movie",
        "Arrival 4K",
        Some(329865),
        Some(bystander.to_str().unwrap()),
        None,
    )
    .await;

    let roots = MediaRoots::parse(root.to_str().expect("root"));
    let summary = purge_media_item(db.pool(), &roots, None, "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(summary.files_deleted, 1);
    assert!(!target.exists());
    assert!(
        bystander.exists(),
        "a broad tmdb_id match would have taken this, which is the finding the scoping exists for"
    );
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM media_items WHERE id = 'm2'"
        )
        .await,
        1,
        "and its row stays too"
    );
}

#[tokio::test]
async fn a_series_takes_its_episodes_with_it() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("tv");
    let first = root.join("A Show/Season 1/S01E01.mkv");
    let second = root.join("A Show/Season 1/S01E02.mkv");
    write_file(&first);
    write_file(&second);

    let db = TestDb::new().await.expect("db");
    insert_item(db.pool(), "s1", "series", "A Show", Some(1399), None, None).await;
    insert_item(
        db.pool(),
        "e1",
        "episode",
        "One",
        Some(1399),
        Some(first.to_str().unwrap()),
        Some("s1"),
    )
    .await;
    insert_item(
        db.pool(),
        "e2",
        "episode",
        "Two",
        Some(1399),
        Some(second.to_str().unwrap()),
        Some("s1"),
    )
    .await;

    let roots = MediaRoots::parse(root.to_str().expect("root"));
    let summary = purge_media_item(db.pool(), &roots, None, "s1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(summary.files_deleted, 2);
    assert_eq!(summary.rows_deleted, 3, "the series row and both episodes");
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_items").await,
        0
    );
    assert!(
        !root.join("A Show/Season 1").exists(),
        "the season directory goes"
    );
    assert!(
        !root.join("A Show").exists(),
        "and the show directory above it"
    );
}

#[tokio::test]
async fn subtitles_beside_the_file_go_with_it() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("movies");
    let film = root.join("Arrival (2016)/Arrival.mkv");
    write_file(&film);
    let directory = film.parent().expect("parent");
    for sidecar in ["Arrival.srt", "Arrival.en.vtt", "Arrival.ass"] {
        std::fs::write(directory.join(sidecar), b"subs").expect("write subs");
    }
    // Not a subtitle, but with the film gone there is nothing for it to belong to.
    std::fs::write(directory.join("poster.jpg"), b"jpeg").expect("write poster");

    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        None,
        Some(film.to_str().unwrap()),
        None,
    )
    .await;

    let roots = MediaRoots::parse(root.to_str().expect("root"));
    purge_media_item(db.pool(), &roots, None, "m1")
        .await
        .expect("purge");

    assert!(!directory.join("Arrival.srt").exists());
    assert!(!directory.join("Arrival.en.vtt").exists());
    assert!(!directory.join("Arrival.ass").exists());
    assert!(
        !directory.exists(),
        "a folder left with only artwork in it goes too"
    );
}

/// A file somebody already deleted by hand is the normal case, not a failure.
#[tokio::test]
async fn a_missing_file_is_not_an_error() {
    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Gone",
        None,
        Some("/media/movies/gone/Gone.mkv"),
        None,
    )
    .await;
    let roots = MediaRoots::parse("/media/movies");

    let summary = purge_media_item(db.pool(), &roots, None, "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(summary.files_deleted, 0);
    assert_eq!(summary.rows_deleted, 1, "the row goes either way");
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);
}

/// The guard that makes sharing this code worth it.
#[tokio::test]
async fn a_directory_outside_the_library_is_never_removed() {
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let stray = elsewhere.path().join("not-the-library/Film.mkv");
    write_file(&stray);

    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Stray",
        None,
        Some(stray.to_str().unwrap()),
        None,
    )
    .await;
    // The configured library is somewhere else entirely.
    let roots = MediaRoots::parse("/media/movies");

    let summary = purge_media_item(db.pool(), &roots, None, "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(
        summary.files_deleted, 1,
        "the file the row named is still removed"
    );
    assert!(
        stray.parent().expect("parent").exists(),
        "but its directory is outside every media root, so rmdir is not aimed at it"
    );
}

#[tokio::test]
async fn the_titles_torrents_go_with_it() {
    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        Some(329865),
        None,
        None,
    )
    .await;
    seed_grab_history(db.pool(), 329865, "movie", &["hash-a", "hash-b", "hash-a"]).await;

    let client = StubClient::new();
    let roots = MediaRoots::parse("/media/movies");
    let summary = purge_media_item(db.pool(), &roots, Some(&client), "m1")
        .await
        .expect("purge")
        .expect("summary");

    let mut deleted = client.deleted();
    deleted.sort();
    assert_eq!(deleted, vec!["hash-a", "hash-b"], "each hash once");
    assert_eq!(summary.torrents_deleted, 2);
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_items").await,
        0,
        "the automation rows for the title go too"
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM grab_history").await,
        0
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM grab_results").await,
        0
    );
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_requests").await,
        0
    );
}

/// An unreachable client must not leave the rows behind.
#[tokio::test]
async fn a_download_client_that_fails_is_reported_and_the_purge_finishes() {
    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        Some(329865),
        None,
        None,
    )
    .await;
    seed_grab_history(db.pool(), 329865, "movie", &["hash-a"]).await;

    let client = StubClient::failing();
    let roots = MediaRoots::parse("/media/movies");
    let summary = purge_media_item(db.pool(), &roots, Some(&client), "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(summary.torrents_deleted, 0);
    assert_eq!(summary.errors.len(), 1);
    assert!(
        summary.errors[0].starts_with("torrent:"),
        "{:?}",
        summary.errors
    );
    assert_eq!(summary.rows_deleted, 1, "the rest of the purge still ran");
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM media_items").await,
        0
    );
}

/// Without the list nothing says what else a torrent holds, so none is deleted.
#[tokio::test]
async fn torrents_are_left_alone_when_the_client_cannot_list_them() {
    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        Some(329865),
        None,
        None,
    )
    .await;
    seed_grab_history(db.pool(), 329865, "movie", &["hash-a"]).await;

    let client = StubClient {
        listing_fails: true,
        ..StubClient::new()
    };
    let roots = MediaRoots::parse("/media/movies");
    let summary = purge_media_item(db.pool(), &roots, Some(&client), "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert!(client.deleted().is_empty());
    assert!(summary.errors[0].starts_with("torrent list:"));
    assert_eq!(summary.rows_deleted, 1);
}

/// No client configured at all: say so, rather than pretending there was nothing to delete.
#[tokio::test]
async fn no_download_client_is_noted_when_there_were_torrents_to_remove() {
    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        Some(329865),
        None,
        None,
    )
    .await;
    seed_grab_history(db.pool(), 329865, "movie", &["hash-a"]).await;

    let roots = MediaRoots::parse("/media/movies");
    let summary = purge_media_item(db.pool(), &roots, None, "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(summary.torrents_deleted, 0);
    assert_eq!(summary.errors.len(), 1);
    assert!(
        summary.errors[0].contains("no download client"),
        "{:?}",
        summary.errors
    );
    assert_eq!(summary.rows_deleted, 1);
}

/// A title with no TMDB id has no automation rows to find, and must not try.
#[tokio::test]
async fn a_title_with_no_tmdb_id_touches_no_automation_rows() {
    let db = TestDb::new().await.expect("db");
    insert_item(db.pool(), "m1", "movie", "Home Video", None, None, None).await;
    seed_grab_history(db.pool(), 329865, "movie", &["hash-a"]).await;

    let client = StubClient::new();
    let roots = MediaRoots::parse("/media/movies");
    let summary = purge_media_item(db.pool(), &roots, Some(&client), "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert_eq!(summary.rows_deleted, 1);
    assert!(client.deleted().is_empty());
    assert_eq!(
        count(db.pool(), "SELECT COUNT(*) FROM monitored_items").await,
        2,
        "another title's monitored items are not this purge's business"
    );
}

async fn seed_grab_history(pool: &SqlitePool, tmdb_id: i64, kind: &str, hashes: &[&str]) {
    // Two monitored items for one title, which is ordinary for a series followed at more than one
    // scope. The same release can then appear under both, and the purge must still ask the client
    // to delete that hash once.
    for (id, scope) in [(1, "movie"), (2, "season:1")] {
        sqlx::query(
            "INSERT INTO monitored_items (id, tmdb_id, type, title, quality_profile_id, scope_key,
                                          created_at, updated_at)
             VALUES (?, ?, ?, 'Arrival', 1, ?, 0, 0)",
        )
        .bind(id)
        .bind(tmdb_id)
        .bind(kind)
        .bind(scope)
        .execute(pool)
        .await
        .expect("monitored item");
    }

    for (index, hash) in hashes.iter().enumerate() {
        // `UNIQUE(item_id, info_hash)` means a repeat of the same hash belongs to the other item.
        let item_id = if hashes[..index].contains(hash) { 2 } else { 1 };
        sqlx::query(
            "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
             VALUES (?, 'Some Indexer', ?, ?, ?)",
        )
        .bind(item_id)
        .bind(format!("Release {index}"))
        .bind(hash)
        .bind(index as i64)
        .execute(pool)
        .await
        .expect("grab history");
    }

    sqlx::query(
        "INSERT INTO grab_results (monitored_item_id, searched_at, candidates, total_found)
         VALUES (1, 0, '[]', 0)",
    )
    .execute(pool)
    .await
    .expect("grab result");

    sqlx::query(
        "INSERT INTO media_requests (user_id, tmdb_id, media_type, title, created_at, updated_at)
         VALUES ('u1', ?, ?, 'Arrival', 0, 0)",
    )
    .bind(tmdb_id)
    .bind(if kind == "movie" { "movie" } else { "tv" })
    .execute(pool)
    .await
    .expect("media request");
}

/// "Delete from server" means every name the file has: the same data linked into the
/// finished-downloads folder and the Jellyfin mirror goes with the library's copy, with the
/// files that only described it, and the release folder that is left holding nothing.
#[tokio::test]
async fn a_purge_removes_the_files_other_names_too() {
    let disk = tempfile::tempdir().expect("tempdir");
    let root = disk.path().join("tv");
    let downloads = disk.path().join("downloads/complete");
    let mirror = disk.path().join("jellyfin-tv");
    let episode = root.join("Show/Season 01/show.s01e01.mkv");
    let in_downloads = downloads.join("Show.S01E01.1080p-GRP/show.s01e01.mkv");
    let in_mirror = mirror.join("Show/Season 01/Show S01E01.mkv");
    let other_episode = mirror.join("Show/Season 01/Show S01E02.mkv");
    let bystander = downloads.join("Other.Film.2020/other.mkv");
    for path in [
        &episode,
        &in_downloads,
        &in_mirror,
        &other_episode,
        &bystander,
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    }
    std::fs::write(&episode, b"episode one").expect("write");
    std::fs::hard_link(&episode, &in_downloads).expect("link");
    std::fs::hard_link(&episode, &in_mirror).expect("link");
    std::fs::write(&other_episode, b"episode two").expect("write");
    std::fs::write(&bystander, b"another film").expect("write");
    let leftovers = [
        downloads.join("Show.S01E01.1080p-GRP/release.nfo"),
        downloads.join("Show.S01E01.1080p-GRP/Sample/readme.txt"),
        mirror.join("Show/Season 01/Show S01E01.nfo"),
        mirror.join("Show/Season 01/Show S01E01-thumb.jpg"),
        mirror.join("Show/Season 01/Show S01E01.en.srt"),
    ];
    for path in &leftovers {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, b"x").expect("write");
    }
    let kept_beside = mirror.join("Show/Season 01/Show S01E02.nfo");
    std::fs::write(&kept_beside, b"x").expect("write");

    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "e1",
        "movie",
        "Show",
        Some(1),
        Some(episode.to_str().expect("path")),
        None,
    )
    .await;

    let roots = MediaRoots::parse(root.to_str().expect("root"));
    let link_roots = vec![downloads.clone(), mirror.clone()];
    let summary =
        um_storage::purge_media_item_with_links(db.pool(), &roots, &link_roots, None, "e1")
            .await
            .expect("purge")
            .expect("summary");

    assert!(summary.errors.is_empty(), "{:?}", summary.errors);
    assert_eq!(
        summary.files_deleted, 3,
        "the library copy and both other names"
    );
    assert!(!episode.exists() && !in_downloads.exists() && !in_mirror.exists());
    for path in &leftovers {
        assert!(!path.exists(), "{} should be gone", path.display());
    }
    assert!(
        !downloads.join("Show.S01E01.1080p-GRP").exists(),
        "the emptied release folder goes"
    );
    // What is not this title stays exactly where it was.
    assert!(other_episode.exists() && kept_beside.exists());
    assert!(bystander.exists());
    assert!(
        downloads.exists() && mirror.exists(),
        "a link root itself is never removed"
    );
}

/// A deleted title leaves no folder behind: the info files, artwork and release text that came
/// with it go too, and a show folder goes once its last season has. Other titles are untouched.
#[tokio::test]
async fn a_purge_leaves_no_folder_holding_only_leftovers() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("movies");
    let film_dir = root.join("Project Hail Mary (2026)");
    let film = film_dir.join("Project Hail Mary (2026) WEBDL-1080p.mkv");
    let neighbour = root.join("Arrival (2016)/Arrival.mkv");
    for path in [&film, &neighbour] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, b"film").expect("write");
    }
    for name in [
        "Project Hail Mary (2026) WEBDL-1080p.nfo",
        "poster.jpg",
        "Torrent Downloaded From UIndex.org.txt",
    ] {
        std::fs::write(film_dir.join(name), b"x").expect("write");
    }
    std::fs::create_dir_all(film_dir.join("Sample")).expect("mkdir");
    std::fs::write(film_dir.join("Sample/readme.txt"), b"x").expect("write");

    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Project Hail Mary",
        Some(1),
        Some(film.to_str().expect("path")),
        None,
    )
    .await;

    let roots = MediaRoots::parse(root.to_str().expect("root"));
    let summary = purge_media_item(db.pool(), &roots, None, "m1")
        .await
        .expect("purge")
        .expect("summary");

    assert!(summary.errors.is_empty(), "{:?}", summary.errors);
    assert_eq!(summary.files_deleted, 1);
    assert!(!film_dir.exists(), "the folder goes with its leftovers");
    assert!(neighbour.exists(), "another title's folder stays");
    assert!(root.exists(), "the media root itself is never removed");
}

/// Deleting one episode takes its own info and subtitle files, not its neighbours'.
#[tokio::test]
async fn deleting_one_episode_keeps_the_other_episodes_files() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("tv");
    let season = root.join("Show/Season 01");
    std::fs::create_dir_all(&season).expect("mkdir");
    for name in [
        "Show - S01E01.mkv",
        "Show - S01E01.en.srt",
        "Show - S01E01.nfo",
        "Show - S01E02.mkv",
        "Show - S01E02.en.srt",
    ] {
        std::fs::write(season.join(name), b"x").expect("write");
    }
    let episode = season.join("Show - S01E01.mkv");

    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "e1",
        "movie",
        "Show",
        Some(2),
        Some(episode.to_str().expect("path")),
        None,
    )
    .await;

    let roots = MediaRoots::parse(root.to_str().expect("root"));
    purge_media_item(db.pool(), &roots, None, "e1")
        .await
        .expect("purge")
        .expect("summary");

    assert!(!episode.exists());
    assert!(
        !season.join("Show - S01E01.en.srt").exists() && !season.join("Show - S01E01.nfo").exists()
    );
    assert!(
        season.join("Show - S01E02.mkv").exists() && season.join("Show - S01E02.en.srt").exists()
    );
}

/// One episode of a season pack: the pack's torrent holds the rest of the season.
#[tokio::test]
async fn deleting_one_episode_leaves_the_season_packs_torrent() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("tv");
    let pack = root.join("Show/Show.S01.1080p");
    let (first, second) = (pack.join("Show.S01E01.mkv"), pack.join("Show.S01E02.mkv"));
    write_file(&first);
    write_file(&second);
    let single = root.join("Show/Show.S02E01.mkv");
    write_file(&single);

    let db = TestDb::new().await.expect("db");
    insert_item(db.pool(), "s", "series", "Show", Some(5), None, None).await;
    for (id, path) in [("e1", &first), ("e2", &second), ("e3", &single)] {
        insert_item(
            db.pool(),
            id,
            "episode",
            "Show",
            None,
            path.to_str(),
            Some("s"),
        )
        .await;
    }
    let client = StubClient {
        listed: vec![
            ("pack", pack.to_string_lossy().into_owned()),
            ("single", single.to_string_lossy().into_owned()),
        ],
        ..StubClient::new()
    };
    let roots = MediaRoots::parse(root.to_str().expect("root"));

    for id in ["e1", "e3"] {
        purge_media_item(db.pool(), &roots, Some(&client), id)
            .await
            .expect("purge")
            .expect("summary");
    }
    assert_eq!(
        client.deleted(),
        ["single"],
        "the pack still holds episode two"
    );
    assert!(!first.exists() && second.exists());

    // The last episode takes the pack with it.
    purge_media_item(db.pool(), &roots, Some(&client), "e2")
        .await
        .expect("purge")
        .expect("summary");
    assert_eq!(client.deleted(), ["single", "pack"]);
}

#[tokio::test]
async fn a_film_whose_name_starts_with_this_ones_keeps_its_files() {
    let library = tempfile::tempdir().expect("tempdir");
    for name in [
        "Alien.mkv",
        "Alien.en.srt",
        "Alien-trailer.mp4",
        "Alien.Resurrection.mkv",
        "Alien.Resurrection.en.srt",
    ] {
        write_file(&library.path().join(name));
    }

    um_storage::remove_described(&library.path().join("Alien.mkv"));

    let mut left: Vec<String> = std::fs::read_dir(library.path())
        .expect("read")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "Alien.Resurrection.en.srt",
            "Alien.Resurrection.mkv",
            "Alien.mkv"
        ]
    );
}

/// A folder is removed whole once it holds no video, so everything the library plays has to count.
#[tokio::test]
async fn a_folder_that_still_holds_a_disc_image_or_a_linked_video_is_kept() {
    let library = tempfile::tempdir().expect("tempdir");
    let root = library.path().join("movies");
    let roots = MediaRoots::parse(root.to_str().expect("root"));
    let elsewhere = library.path().join("elsewhere.mkv");
    write_file(&elsewhere);
    for name in ["disc.iso", "stream.m2ts"] {
        let folder = root.join(name);
        write_file(&folder.join(name));
        um_storage::prune_videoless(&roots, &folder);
        assert!(folder.join(name).exists(), "{name}");
    }
    let linked = root.join("linked");
    std::fs::create_dir_all(&linked).expect("mkdir");
    std::os::unix::fs::symlink(&elsewhere, linked.join("film.mkv")).expect("symlink");
    um_storage::prune_videoless(&roots, &linked);
    assert!(linked.exists());
}

/// A pack of two films: deleting the one that arrived must not take the download the other is
/// still waiting for, nor its place in the queue.
#[tokio::test]
async fn a_pack_another_title_is_waiting_for_is_left_alone() {
    let db = TestDb::new().await.expect("db");
    insert_item(
        db.pool(),
        "m1",
        "movie",
        "Arrival",
        Some(329865),
        Some("/downloads/Pack/Arrival.mkv"),
        None,
    )
    .await;
    seed_grab_history(db.pool(), 329865, "movie", &["pack", "own"]).await;
    sqlx::query(
        "INSERT INTO monitored_items (id, tmdb_id, type, title, quality_profile_id, scope_key,
                                      status, created_at, updated_at)
         VALUES (3, 5, 'movie', 'Another', 1, 'movie', 'grabbed', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("item");
    sqlx::query(
        "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
         VALUES (3, 'x', 'Pack', 'PACK', 0)",
    )
    .execute(db.pool())
    .await
    .expect("grab");

    let client = StubClient {
        listed: vec![("pack", "/downloads/Pack".to_owned())],
        ..StubClient::new()
    };
    purge_media_item(
        db.pool(),
        &MediaRoots::parse("/media/movies"),
        Some(&client),
        "m1",
    )
    .await
    .expect("purge")
    .expect("summary");
    assert_eq!(client.deleted(), ["own"]);
    assert_eq!(
        count(
            db.pool(),
            "SELECT COUNT(*) FROM monitored_items WHERE id = 3"
        )
        .await,
        1
    );
}
