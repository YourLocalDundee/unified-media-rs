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
use um_automation::upgrade::{complete, replacement_outstanding};
use um_clients::download::{DetailedTorrent, DownloadError};
use um_db::testing::TestDb;

const NOW_MS: i64 = 1_787_400_000_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Default)]
struct FakeClient {
    purged: Mutex<Vec<String>>,
    /// Removed from the client with the files left on disk.
    removed_only: Mutex<Vec<String>>,
    delete_fails: bool,
    torrents: Vec<DetailedTorrent>,
    listing_fails: bool,
}

impl FakeClient {
    fn purged(&self) -> Vec<String> {
        self.purged.lock().expect("purged").clone()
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

    async fn delete_torrent_only(&self, hash: &str) -> um_clients::download::Result<()> {
        self.removed_only
            .lock()
            .expect("removed_only")
            .push(hash.to_string());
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
    // The old torrent is still seeding a file that has been overwritten under it, so it goes, but
    // its data is now the replacement's.
    assert_eq!(*client.removed_only.lock().expect("removed"), ["oldhash"]);
    assert!(client.purged().is_empty());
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
async fn watch_state_moves_to_the_replacement() {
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

    let states: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT user_id, media_id, position_ticks FROM media_watch_state")
            .fetch_all(db.pool())
            .await
            .expect("states");
    assert_eq!(
        states,
        [("alice".to_string(), "lib-new".to_string(), 500)],
        "carried to the replacement, and nothing left keyed to a deleted row"
    );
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

    let client = FakeClient::default();
    complete(db.pool(), &client, NOW_MS)
        .await
        .expect("complete");

    // No recorded paths means nothing is known to be superseded, so nothing is guessed at.
    assert!(client.purged().is_empty());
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

// ── the scan half ────────────────────────────────────────────────────────────

use um_automation::upgrade::scan;
use um_clients::download::{
    AddTorrentPayload, DownloadClient, MaindataResult, Torrent, TorrentFilter, TransferInfo,
};
use um_clients::indexer::IndexerService;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A download client that records what it was asked to add.
#[derive(Default)]
struct AddingClient {
    added: Mutex<Vec<String>>,
}

impl AddingClient {
    fn added(&self) -> Vec<String> {
        self.added.lock().expect("added").clone()
    }
}

#[async_trait]
impl DownloadClient for AddingClient {
    async fn torrents(&self, _f: &TorrentFilter) -> um_clients::download::Result<Vec<Torrent>> {
        Ok(Vec::new())
    }
    async fn transfer_info(&self) -> um_clients::download::Result<TransferInfo> {
        Ok(TransferInfo::default())
    }
    async fn poll_maindata(&self, _rid: i64) -> um_clients::download::Result<MaindataResult> {
        Ok(MaindataResult::default())
    }
    async fn add_torrent(&self, payload: &AddTorrentPayload) -> um_clients::download::Result<()> {
        self.added
            .lock()
            .expect("added")
            .push(payload.urls.clone().unwrap_or_default());
        Ok(())
    }
    async fn delete_torrents(&self, _h: &[String], _f: bool) -> um_clients::download::Result<()> {
        Ok(())
    }
    async fn set_location(&self, _h: &[String], _l: &str) -> um_clients::download::Result<()> {
        Ok(())
    }
    async fn pause_torrents(&self, _h: &[String]) -> um_clients::download::Result<()> {
        Ok(())
    }
    async fn resume_torrents(&self, _h: &[String]) -> um_clients::download::Result<()> {
        Ok(())
    }
}

fn search_result(title: &str, hash: &str) -> String {
    format!(
        r#"{{"title":"{title}","infoHash":"{hash}","magnetUrl":"magnet:?xt=urn:btih:{hash}",
             "downloadUrl":"","size":20000000000,"seeders":50,"leechers":2,
             "indexerName":"nyaa","publishDate":"","categories":["2000"]}}"#
    )
}

async fn indexer_serving(server: &MockServer, results: &[String]) -> IndexerService {
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "Arrival"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            r#"{{"results":[{}],"count":{}}}"#,
            results.join(","),
            results.len()
        )))
        .mount(server)
        .await;
    IndexerService::new(server.uri(), reqwest::Client::new())
}

/// The ladder rows the scan compares against, as the seed migration writes them.
async fn seed_tiers(db: &TestDb) {
    for (id, name, weight) in [
        (13, "WEBDL-1080p", 12),
        (14, "Bluray-1080p", 13),
        (18, "Bluray-2160p", 17),
    ] {
        sqlx::query(
            "INSERT OR REPLACE INTO quality_tiers (id, name, label, weight) VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(name)
        .bind(weight)
        .execute(db.pool())
        .await
        .expect("tier");
    }
}

/// A profile that upgrades until the given cutoff tier.
async fn seed_profile(db: &TestDb, upgrade_allowed: i64, cutoff_tier: Option<i64>) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO quality_profiles (name, conditions, upgrade_allowed, cutoff_quality_id)
         VALUES ('Upgrader', '[]', ?, ?) RETURNING id",
    )
    .bind(upgrade_allowed)
    .bind(cutoff_tier)
    .fetch_one(db.pool())
    .await
    .expect("profile")
}

/// An imported movie with a recorded grab, ready to be scanned.
async fn seed_imported(db: &TestDb, profile_id: i64, release: &str, grabbed_at: i64) -> i64 {
    let item_id: i64 = sqlx::query_scalar(
        "INSERT INTO monitored_items
             (type, title, year, tmdb_id, quality_profile_id, status, scope_type, scope_key,
              created_at, updated_at)
         VALUES ('movie', 'Arrival', 2016, 329865, ?, 'imported', 'movie', 'movie', ?, ?)
         RETURNING id",
    )
    .bind(profile_id)
    .bind(NOW_MS - 30 * DAY_MS)
    .bind(NOW_MS - 30 * DAY_MS)
    .fetch_one(db.pool())
    .await
    .expect("item");

    sqlx::query(
        "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
         VALUES (?, 'nyaa', ?, 'old111', ?)",
    )
    .bind(item_id)
    .bind(release)
    .bind(grabbed_at)
    .execute(db.pool())
    .await
    .expect("grab");
    item_id
}

/// An item's status.
async fn item_status(db: &TestDb, id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM monitored_items WHERE id = ?")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("status")
}

async fn pending_rows(db: &TestDb) -> Vec<(i64, String, String, String)> {
    sqlx::query_as(
        "SELECT item_id, old_info_hash, old_file_paths, new_release FROM pending_upgrades
         ORDER BY id",
    )
    .fetch_all(db.pool())
    .await
    .expect("pending")
}

#[tokio::test]
async fn a_below_cutoff_movie_is_upgraded_and_the_replacement_recorded() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(18)).await;
    let item_id = seed_imported(
        &db,
        profile_id,
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 60 * DAY_MS,
    )
    .await;
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    seed_library(&db, "lib-old", 329865, &old).await;

    let server = MockServer::start().await;
    let indexer = indexer_serving(
        &server,
        &[search_result("Arrival.2016.2160p.BluRay.x265", "new222")],
    )
    .await;
    let client = AddingClient::default();

    assert_eq!(
        scan(db.pool(), &indexer, &client, NOW_MS)
            .await
            .expect("scan"),
        1
    );

    assert_eq!(client.added(), ["magnet:?xt=urn:btih:new222"]);
    // Grabbed, so the importer picks the replacement up.
    assert_eq!(item_status(&db, item_id).await, "grabbed");

    let pending = pending_rows(&db).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, item_id);
    assert_eq!(pending[0].1, "old111");
    assert_eq!(pending[0].3, "Arrival.2016.2160p.BluRay.x265");
    // The paths on disk now, captured before the grab — the only record of what is being replaced.
    assert!(pending[0].2.contains("arrival-1080p.mkv"));
    // Nothing has been deleted: that is the completion pass's job, after the new file lands.
    assert!(PathBuf::from(&old).exists());
}

#[tokio::test]
async fn a_movie_at_its_cutoff_is_not_searched_for_at_all() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(14)).await;
    seed_imported(
        &db,
        profile_id,
        "Arrival.2016.1080p.BluRay.x264",
        NOW_MS - 60 * DAY_MS,
    )
    .await;

    // No mocks: reaching the indexer would 404 and show up as an error rather than a skip.
    let server = MockServer::start().await;
    let indexer = IndexerService::new(server.uri(), reqwest::Client::new());
    let client = AddingClient::default();

    assert_eq!(
        scan(db.pool(), &indexer, &client, NOW_MS)
            .await
            .expect("scan"),
        0
    );
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
}

#[tokio::test]
async fn a_profile_that_does_not_upgrade_is_skipped_but_still_rotated() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 0, Some(18)).await;
    let item_id = seed_imported(
        &db,
        profile_id,
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 60 * DAY_MS,
    )
    .await;

    let server = MockServer::start().await;
    let indexer = IndexerService::new(server.uri(), reqwest::Client::new());
    assert_eq!(
        scan(db.pool(), &indexer, &AddingClient::default(), NOW_MS)
            .await
            .expect("scan"),
        0
    );

    // The cursor still moved, so the next scan looks at whatever is behind this rather than at
    // this again.
    let scanned: Option<i64> =
        sqlx::query_scalar("SELECT last_upgrade_scan_at FROM monitored_items WHERE id = ?")
            .bind(item_id)
            .fetch_one(db.pool())
            .await
            .expect("cursor");
    assert_eq!(scanned, Some(NOW_MS));
}

#[tokio::test]
async fn an_item_with_an_upgrade_already_downloading_is_left_alone() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(18)).await;
    let item_id = seed_imported(
        &db,
        profile_id,
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 60 * DAY_MS,
    )
    .await;
    seed_pending(&db, item_id, 329865, Some("old111"), &[], NOW_MS - DAY_MS).await;

    let server = MockServer::start().await;
    let indexer = IndexerService::new(server.uri(), reqwest::Client::new());
    let client = AddingClient::default();
    assert_eq!(
        scan(db.pool(), &indexer, &client, NOW_MS)
            .await
            .expect("scan"),
        0
    );
    assert!(client.added().is_empty());
    // Two upgrades in flight would leave two torrents and one usable record.
    assert_eq!(pending_rows(&db).await.len(), 1);
}

#[tokio::test]
async fn nothing_better_than_what_is_on_disk_grabs_nothing() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(18)).await;
    let item_id = seed_imported(
        &db,
        profile_id,
        "Arrival.2016.1080p.BluRay.x264",
        NOW_MS - 60 * DAY_MS,
    )
    .await;

    let server = MockServer::start().await;
    // A worse release and an equal one: neither is worth a download.
    let indexer = indexer_serving(
        &server,
        &[
            search_result("Arrival.2016.1080p.WEB-DL.x264", "worse1"),
            search_result("Arrival.2016.1080p.BluRay.x264-OTHER", "equal1"),
        ],
    )
    .await;
    let client = AddingClient::default();

    assert_eq!(
        scan(db.pool(), &indexer, &client, NOW_MS)
            .await
            .expect("scan"),
        0
    );
    assert!(client.added().is_empty());
    assert_eq!(item_status(&db, item_id).await, "imported");
}

#[tokio::test]
async fn a_blocklisted_upgrade_is_not_taken() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(18)).await;
    seed_imported(
        &db,
        profile_id,
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 60 * DAY_MS,
    )
    .await;
    sqlx::query(
        "INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at)
         VALUES ('new222', 'Arrival', 'reaped: stalled download, no progress', ?)",
    )
    .bind(NOW_MS - DAY_MS)
    .execute(db.pool())
    .await
    .expect("blocklist");

    let server = MockServer::start().await;
    let indexer = indexer_serving(
        &server,
        &[search_result("Arrival.2016.2160p.BluRay.x265", "new222")],
    )
    .await;
    let client = AddingClient::default();

    assert_eq!(
        scan(db.pool(), &indexer, &client, NOW_MS)
            .await
            .expect("scan"),
        0,
        "the reaper already found this release does not download"
    );
    assert!(client.added().is_empty());
}

#[tokio::test]
async fn an_imported_movie_with_no_grab_recorded_has_nothing_to_compare_against() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(18)).await;
    // Imported by hand, or from before grabs were recorded.
    sqlx::query(
        "INSERT INTO monitored_items
             (type, title, year, tmdb_id, quality_profile_id, status, scope_type, scope_key,
              created_at, updated_at)
         VALUES ('movie', 'Arrival', 2016, 329865, ?, 'imported', 'movie', 'movie', ?, ?)",
    )
    .bind(profile_id)
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("item");

    let server = MockServer::start().await;
    let indexer = IndexerService::new(server.uri(), reqwest::Client::new());
    assert_eq!(
        scan(db.pool(), &indexer, &AddingClient::default(), NOW_MS)
            .await
            .expect("scan"),
        0
    );
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
}

#[tokio::test]
async fn a_show_is_never_upgraded() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(18)).await;
    // A season pack overlaps what is on disk in ways paths cannot resolve, so TV is out of scope.
    sqlx::query(
        "INSERT INTO monitored_items
             (type, title, year, tmdb_id, quality_profile_id, status, scope_type, scope_key,
              created_at, updated_at)
         VALUES ('tv', 'Some Show', 2011, 1399, ?, 'imported', 'full', 'full', ?, ?)",
    )
    .bind(profile_id)
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("item");

    let server = MockServer::start().await;
    let indexer = IndexerService::new(server.uri(), reqwest::Client::new());
    assert_eq!(
        scan(db.pool(), &indexer, &AddingClient::default(), NOW_MS)
            .await
            .expect("scan"),
        0
    );
    assert!(server
        .received_requests()
        .await
        .expect("requests")
        .is_empty());
}

#[tokio::test]
async fn a_proper_replaces_an_at_cutoff_copy_that_is_still_inside_its_window() {
    let db = TestDb::new().await.expect("db");
    seed_tiers(&db).await;
    let profile_id = seed_profile(&db, 1, Some(14)).await;
    // At cutoff, but grabbed a day ago — a re-encode is still worth taking.
    let item_id = seed_imported(
        &db,
        profile_id,
        "Arrival.2016.1080p.BluRay.x264",
        NOW_MS - DAY_MS,
    )
    .await;
    seed_library(&db, "lib-old", 329865, "/srv/media/arrival.mkv").await;

    let server = MockServer::start().await;
    let indexer = indexer_serving(
        &server,
        &[search_result(
            "Arrival.2016.PROPER.1080p.BluRay.x264",
            "prop33",
        )],
    )
    .await;
    let client = AddingClient::default();

    assert_eq!(
        scan(db.pool(), &indexer, &client, NOW_MS)
            .await
            .expect("scan"),
        1
    );
    assert_eq!(client.added(), ["magnet:?xt=urn:btih:prop33"]);
    assert_eq!(item_status(&db, item_id).await, "grabbed");
}

/// The replacement is on disk but the library has not matched it to this title yet, so the only
/// path it knows is the old one. Nothing has been confirmed, so nothing may go.
#[tokio::test]
async fn an_upgrade_waits_while_the_library_still_shows_only_the_old_copy() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let path = write_file(&dir, "arrival-1080p.mkv");
    // Opened after the old file was written: the file on disk is the old one.
    let opened = wall_clock_ms() + DAY_MS;

    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &path).await;
    let upgrade_id = seed_pending(&db, item_id, 329865, Some("oldhash"), &[&path], opened).await;

    let client = FakeClient::default();
    let completed = complete(db.pool(), &client, opened + 60_000)
        .await
        .expect("complete");
    assert_eq!(completed, 0);
    assert!(
        client.purged().is_empty(),
        "the old torrent holds the only copy"
    );
    assert!(client.removed_only.lock().expect("removed").is_empty());
    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "pending");
    assert!(replacement_outstanding(db.pool(), item_id)
        .await
        .expect("outstanding"));

    // A week on it is given up, with the old copy kept.
    let completed = complete(db.pool(), &client, opened + 8 * DAY_MS)
        .await
        .expect("complete");
    assert_eq!(completed, 0);
    assert!(client.purged().is_empty());
    assert!(PathBuf::from(&path).exists());
    assert_eq!(library_ids(&db).await, ["lib-old"]);
    assert_eq!(upgrade_status(&db, upgrade_id).await.0, "failed");
}

#[tokio::test]
async fn a_replacement_the_library_knows_is_no_longer_outstanding() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", 329865).await;
    seed_library(&db, "lib-old", 329865, "/media/movies/old.mkv").await;
    seed_pending(
        &db,
        item_id,
        329865,
        None,
        &["/media/movies/old.mkv"],
        NOW_MS,
    )
    .await;
    assert!(replacement_outstanding(db.pool(), item_id)
        .await
        .expect("outstanding"));

    seed_library(&db, "lib-new", 329865, "/media/movies/new.mkv").await;
    assert!(!replacement_outstanding(db.pool(), item_id)
        .await
        .expect("outstanding"));
}

fn wall_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// The old copy came in a pack that also holds another film in the library.
#[tokio::test]
async fn a_pack_holding_other_films_is_not_deleted_for_one_upgrade() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let other = write_file(&dir, "dune-1080p.mkv");
    let elsewhere = tempfile::tempdir().expect("dir");
    let new = write_file(&elsewhere, "arrival-2160p.mkv");
    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    seed_library(&db, "lib-dune", 438631, &other).await;
    let upgrade = seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], NOW_MS).await;
    let mut client = FakeClient {
        listing_fails: true,
        ..FakeClient::default()
    };

    // Without a listing there is no telling what the torrent holds, so it waits.
    complete(db.pool(), &client, NOW_MS)
        .await
        .expect("complete");
    assert!(client.purged().is_empty() && PathBuf::from(&old).exists());
    assert_eq!(upgrade_status(&db, upgrade).await.0, "pending");

    client.listing_fails = false;
    client.torrents = vec![DetailedTorrent {
        hash: "OLDHASH".to_string(),
        content_path: dir.path().to_string_lossy().into_owned(),
        ..DetailedTorrent::default()
    }];
    complete(db.pool(), &client, NOW_MS)
        .await
        .expect("complete");
    assert!(client.purged().is_empty(), "the pack still holds Dune");
    assert!(!PathBuf::from(&old).exists() && PathBuf::from(&other).exists());
    assert_eq!(upgrade_status(&db, upgrade).await.0, "completed");
}

#[tokio::test]
async fn a_replacement_that_is_not_on_disk_costs_nothing() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    let old = write_file(&dir, "arrival-1080p.mkv");
    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, "/no/such/arrival-2160p.mkv").await;
    let created = i64::MAX / 4;
    seed_pending(&db, item_id, 329865, Some("oldhash"), &[&old], created).await;

    let client = FakeClient::default();
    complete(db.pool(), &client, created)
        .await
        .expect("complete");
    assert!(PathBuf::from(&old).exists() && client.purged().is_empty());
}

/// Deleted since it was imported, held twice, or offered only the torrent it already has: none of
/// these is a film to upgrade.
#[tokio::test]
async fn only_a_film_held_once_is_upgraded_and_never_to_its_own_torrent() {
    for (copies, hash) in [(0, "new222"), (2, "new222"), (1, "OLD111")] {
        let db = TestDb::new().await.expect("db");
        seed_tiers(&db).await;
        let profile_id = seed_profile(&db, 1, Some(18)).await;
        let release = "Arrival.2016.1080p.WEB-DL.x264";
        seed_imported(&db, profile_id, release, NOW_MS - 60 * DAY_MS).await;
        for n in 0..copies {
            let path = format!("/srv/media/arrival-{n}.mkv");
            seed_library(&db, &format!("lib-{n}"), 329865, &path).await;
        }
        let server = MockServer::start().await;
        let results = [search_result("Arrival.2016.2160p.BluRay.x265", hash)];
        let indexer = indexer_serving(&server, &results).await;
        let client = AddingClient::default();

        scan(db.pool(), &indexer, &client, NOW_MS)
            .await
            .expect("scan");
        assert!(client.added().is_empty(), "{copies} copies, {hash}");
    }
}

#[tokio::test]
async fn an_old_copy_that_cannot_be_deleted_stays_in_the_library() {
    let db = TestDb::new().await.expect("db");
    let dir = tempfile::tempdir().expect("dir");
    // A folder is something `remove_file` refuses.
    let old = dir.path().join("arrival-1080p.mkv");
    std::fs::create_dir(&old).expect("mkdir");
    let old = old.to_string_lossy().into_owned();
    let new = write_file(&dir, "arrival-2160p.mkv");
    let item_id = seed_item(&db, "imported", 329865).await;
    seed_library(&db, "lib-old", 329865, &old).await;
    seed_library(&db, "lib-new", 329865, &new).await;
    seed_pending(&db, item_id, 329865, None, &[&old], NOW_MS).await;

    complete(db.pool(), &FakeClient::default(), NOW_MS)
        .await
        .expect("complete");
    assert_eq!(library_ids(&db).await, ["lib-new", "lib-old"]);
}
