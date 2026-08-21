//! The upgrade completion pass, against a real database and real files.
//!
//! Everything here is about one rule: an old file is deleted only after a new one is confirmed
//! present. The tests are mostly the ways that can go wrong — the replacement never imports, it
//! imports under the same name, the library never gained a path — and each one asserts that the
//! copy the user already had is still on disk afterwards.

use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use um_automation::client::{TorrentLister, TorrentPurger};
use um_automation::upgrade::complete;
use um_clients::download::{DetailedTorrent, DownloadError};
use um_db::testing::TestDb;

const NOW_MS: i64 = 1_787_400_000_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Default)]
struct FakeClient {
    purged: Mutex<Vec<String>>,
    delete_fails: bool,
}

impl FakeClient {
    fn purged(&self) -> Vec<String> {
        self.purged.lock().expect("purged").clone()
    }
}

#[async_trait]
impl TorrentLister for FakeClient {
    async fn list_torrents(&self) -> um_clients::download::Result<Vec<DetailedTorrent>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl TorrentPurger for FakeClient {
    async fn delete_torrent_and_files(&self, hash: &str) -> um_clients::download::Result<()> {
        if self.delete_fails {
            return Err(DownloadError::Http {
                method: "POST",
                path: "/api/v2/torrents/delete".to_string(),
                status: 500,
            });
        }
        self.purged.lock().expect("purged").push(hash.to_string());
        Ok(())
    }
}

/// A file on disk standing in for a library file.
fn write_file(dir: &tempfile::TempDir, name: &str) -> String {
    let path = dir.path().join(name);
    std::fs::write(&path, b"video").expect("write");
    path.to_string_lossy().into_owned()
}

async fn seed_item(db: &TestDb, status: &str, tmdb_id: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO monitored_items (type, title, tmdb_id, status, created_at, updated_at)
         VALUES ('movie', 'Arrival', ?, ?, ?, ?) RETURNING id",
    )
    .bind(tmdb_id)
    .bind(status)
    .bind(NOW_MS - 30 * DAY_MS)
    .bind(NOW_MS)
    .fetch_one(db.pool())
    .await
    .expect("item")
}

async fn seed_library(db: &TestDb, id: &str, tmdb_id: i64, file_path: &str) {
    sqlx::query(
        "INSERT INTO media_items (id, type, title, file_path, tmdb_id, added_at, updated_at)
         VALUES (?, 'movie', 'Arrival', ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(file_path)
    .bind(tmdb_id)
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("library row");
}

async fn seed_pending(
    db: &TestDb,
    item_id: i64,
    tmdb_id: i64,
    old_hash: Option<&str>,
    old_paths: &[&str],
    created_at: i64,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO pending_upgrades
             (item_id, tmdb_id, media_type, old_info_hash, old_file_paths, old_score,
              new_info_hash, new_release, status, created_at)
         VALUES (?, ?, 'movie', ?, ?, 1200, 'newhash', 'Arrival.2016.2160p.BluRay', 'pending', ?)
         RETURNING id",
    )
    .bind(item_id)
    .bind(tmdb_id)
    .bind(old_hash)
    .bind(serde_json::to_string(old_paths).expect("json"))
    .bind(created_at)
    .fetch_one(db.pool())
    .await
    .expect("pending upgrade")
}

async fn upgrade_status(db: &TestDb, id: i64) -> (String, Option<i64>) {
    sqlx::query_as("SELECT status, completed_at FROM pending_upgrades WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("upgrade row")
}

async fn library_ids(db: &TestDb) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM media_items ORDER BY id")
        .fetch_all(db.pool())
        .await
        .expect("library ids")
}

#[tokio::test]
async fn the_old_file_goes_once_the_new_one_is_there() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let new = write_file(&dir, "arrival-2160p.mkv");

    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    let upgrade_id = seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], NOW_MS).await;

    let client = FakeClient::default();
    assert_eq!(
        complete(db.pool(), &client, NOW_MS)
            .await
            .expect("complete"),
        1
    );

    assert!(!PathBuf::from(&old).exists(), "the superseded file is gone");
    assert!(PathBuf::from(&new).exists(), "the replacement is untouched");
    assert_eq!(client.purged(), ["oldhash"]);
    assert_eq!(library_ids(&db).await, ["lib-new"]);
    assert_eq!(
        upgrade_status(&db, upgrade_id).await,
        ("completed".to_string(), Some(NOW_MS))
    );
}

#[tokio::test]
async fn an_upgrade_that_has_not_imported_yet_touches_nothing() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");

    // Still 'grabbed': the replacement is downloading.
    let item_id = seed_item(&db, "grabbed", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    let upgrade_id = seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], NOW_MS).await;

    let client = FakeClient::default();
    assert_eq!(
        complete(db.pool(), &client, NOW_MS)
            .await
            .expect("complete"),
        0
    );

    assert!(PathBuf::from(&old).exists());
    assert!(client.purged().is_empty());
    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "pending");
}

#[tokio::test]
async fn an_upgrade_stuck_past_the_ttl_is_given_up_on_and_the_old_copy_kept() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");

    let item_id = seed_item(&db, "grabbed", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    // Opened eight days ago and never imported.
    let upgrade_id = seed_pending(
        &db,
        item_id,
        329865,
        Some("oldhash"),
        &[&old],
        NOW_MS - 8 * DAY_MS,
    )
    .await;

    let client = FakeClient::default();
    assert_eq!(
        complete(db.pool(), &client, NOW_MS)
            .await
            .expect("complete"),
        0,
        "given up on is not completed"
    );

    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "failed");
    assert!(
        PathBuf::from(&old).exists(),
        "a failed upgrade never costs the user the copy they had"
    );
    assert!(client.purged().is_empty());
    assert_eq!(library_ids(&db).await, ["lib-old"]);
}

#[tokio::test]
async fn an_import_that_reused_the_filename_still_drops_the_old_torrent() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let path = write_file(&dir, "arrival.mkv");

    // The replacement overwrote in place, so the library holds the same single path it always did.
    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-only", 329865, &path).await;
    let upgrade_id = seed_pending(&db, item_id, 329865, Some("oldhash"), &[&path], NOW_MS).await;

    let client = FakeClient::default();
    assert_eq!(
        complete(db.pool(), &client, NOW_MS)
            .await
            .expect("complete"),
        1
    );

    assert!(
        PathBuf::from(&path).exists(),
        "the only file is the new one; deleting it would delete the upgrade"
    );
    assert_eq!(library_ids(&db).await, ["lib-only"]);
    // The old torrent is still seeding a file that has been overwritten under it, so it goes.
    assert_eq!(client.purged(), ["oldhash"]);
    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "completed");
}

#[tokio::test]
async fn a_client_that_will_not_delete_the_old_torrent_does_not_block_the_upgrade() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let new = write_file(&dir, "arrival-2160p.mkv");

    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    let upgrade_id = seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], NOW_MS).await;

    let client = FakeClient {
        delete_fails: true,
        ..FakeClient::default()
    };
    assert_eq!(
        complete(db.pool(), &client, NOW_MS)
            .await
            .expect("complete"),
        1
    );

    // A torrent left seeding is a tidier problem than a half-finished upgrade.
    assert!(!PathBuf::from(&old).exists());
    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "completed");
}

#[tokio::test]
async fn a_file_already_gone_from_disk_still_clears_its_library_row() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let new = write_file(&dir, "arrival-2160p.mkv");
    std::fs::remove_file(&old).expect("remove");

    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], NOW_MS).await;

    assert_eq!(
        complete(db.pool(), &FakeClient::default(), NOW_MS)
            .await
            .expect("complete"),
        1
    );
    assert_eq!(library_ids(&db).await, ["lib-new"]);
}

#[tokio::test]
async fn watch_state_goes_with_the_row_it_belonged_to() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let new = write_file(&dir, "arrival-2160p.mkv");

    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    sqlx::query(
        "INSERT INTO media_watch_state (user_id, media_id, position_ticks, updated_at)
         VALUES ('alice', 'lib-old', 500, ?)",
    )
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("watch state");
    seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], NOW_MS).await;

    complete(db.pool(), &FakeClient::default(), NOW_MS)
        .await
        .expect("complete");

    let orphans: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_watch_state")
        .fetch_one(db.pool())
        .await
        .expect("count");
    assert_eq!(orphans, 0, "nothing may be left keyed to a deleted row");
}

#[tokio::test]
async fn an_upgrade_with_no_old_torrent_recorded_still_completes() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let new = write_file(&dir, "arrival-2160p.mkv");

    // An item imported before hashes were recorded, or a manual add.
    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    seed_pending(&db, item_id, 329865, None, &[&old], NOW_MS).await;

    let client = FakeClient::default();
    assert_eq!(
        complete(db.pool(), &client, NOW_MS)
            .await
            .expect("complete"),
        1
    );
    assert!(
        client.purged().is_empty(),
        "nothing to delete, nothing tried"
    );
    assert!(!PathBuf::from(&old).exists());
}

#[tokio::test]
async fn a_malformed_old_paths_column_deletes_nothing() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let new = write_file(&dir, "arrival-2160p.mkv");

    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    let upgrade_id = seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], NOW_MS).await;
    sqlx::query("UPDATE pending_upgrades SET old_file_paths = 'not json' WHERE id = ?")
        .bind(upgrade_id)
        .execute(db.pool())
        .await
        .expect("corrupt");

    complete(db.pool(), &FakeClient::default(), NOW_MS)
        .await
        .expect("complete");

    // No recorded paths means nothing is known to be superseded, so nothing is guessed at.
    assert!(PathBuf::from(&old).exists());
    assert_eq!(library_ids(&db).await, ["lib-new", "lib-old"]);
    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "completed");
}

#[tokio::test]
async fn an_item_deleted_out_from_under_a_pending_upgrade_is_left_until_it_times_out() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");

    // No monitored_items row at all — the item was deleted while its upgrade downloaded.
    let upgrade_id = seed_pending(&db, 4242, 329865, Some("oldhash"), &[&old], NOW_MS).await;
    assert_eq!(
        complete(db.pool(), &FakeClient::default(), NOW_MS)
            .await
            .expect("complete"),
        0
    );
    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "pending");
    assert!(PathBuf::from(&old).exists());
}
