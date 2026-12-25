//! The duplicate guard against a real database and a fake download client.
//!
//! The ranking is unit-tested beside the code. What is left is the part that decides *which*
//! candidates are ranked at all, and the two rules that keep it from destroying something: never a
//! torrent whose data is already the library file, and never an item that is mid-upgrade.

use std::sync::Mutex;

use async_trait::async_trait;
use um_automation::client::{TorrentLister, TorrentPurger};
use um_automation::dedupe::resolve;
use um_clients::download::{DetailedTorrent, DownloadError};
use um_db::testing::TestDb;
use um_storage::MediaRoots;

const NOW_MS: i64 = 1_787_400_000_000;
const HOUR_MS: i64 = 3_600_000;

#[derive(Default)]
struct FakeClient {
    torrents: Vec<DetailedTorrent>,
    purged: Mutex<Vec<String>>,
    /// Removed from the client with the files left on disk.
    removed_only: Mutex<Vec<String>>,
    listing_fails: bool,
    delete_fails: bool,
}

impl FakeClient {
    fn holding(torrents: Vec<DetailedTorrent>) -> Self {
        Self {
            torrents,
            ..Self::default()
        }
    }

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

/// A finished download sitting in the download tree.
fn finished(hash: &str, save_path: &str) -> DetailedTorrent {
    DetailedTorrent {
        hash: hash.to_string(),
        name: "Arrival".to_string(),
        state: "uploading".to_string(),
        added_on: (NOW_MS - 6 * HOUR_MS) / 1000,
        dlspeed: 0,
        eta: 0,
        num_seeds: 5,
        num_leechs: 1,
        num_complete: 20,
        progress: 1.0,
        size: 8_000_000_000,
        save_path: save_path.to_string(),
        content_path: format!("{save_path}/arrival.mkv"),
    }
}

fn roots() -> MediaRoots {
    MediaRoots::parse("/media/movies:/media/tv")
}

async fn seed_item(db: &TestDb, status: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO monitored_items
             (type, title, year, tmdb_id, status, scope_type, scope_key, created_at, updated_at)
         VALUES ('movie', 'Arrival', 2016, 329865, ?, 'movie', 'movie', ?, ?) RETURNING id",
    )
    .bind(status)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .fetch_one(db.pool())
    .await
    .expect("item")
}

async fn seed_grab(db: &TestDb, item_id: i64, hash: &str, title: &str, grabbed_at: i64) {
    sqlx::query(
        "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
         VALUES (?, 'nyaa', ?, ?, ?)",
    )
    .bind(item_id)
    .bind(title)
    .bind(hash)
    .bind(grabbed_at)
    .execute(db.pool())
    .await
    .expect("grab");
}

/// The hashes still live for an item, in grab order.
async fn live_hashes(db: &TestDb, item_id: i64) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT info_hash FROM grab_history
         WHERE item_id = ? AND superseded_at IS NULL ORDER BY grabbed_at",
    )
    .bind(item_id)
    .fetch_all(db.pool())
    .await
    .expect("live hashes")
}

#[tokio::test]
async fn two_finished_downloads_are_resolved_to_one() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        1
    );

    // One live grab left, and the loser's data is gone rather than left seeding a file nobody
    // will place.
    let live = live_hashes(&db, item_id).await;
    assert_eq!(live.len(), 1);
    assert_eq!(client.purged().len(), 1);
    assert_eq!(
        client.purged()[0],
        if live[0] == "aa1111" {
            "bb2222"
        } else {
            "aa1111"
        }
    );
}

#[tokio::test]
async fn a_torrent_already_in_the_library_is_never_a_candidate() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    // One has already been moved into the library by the importer: its data *is* the library file.
    let client = FakeClient::holding(vec![
        finished("aa1111", "/media/movies/Arrival (2016)"),
        finished("bb2222", "/downloads/complete"),
    ]);
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0,
        "one candidate left after the safety rule means nothing to resolve"
    );
    assert!(
        client.purged().is_empty(),
        "deleting that torrent with data would delete the library copy"
    );
    assert_eq!(live_hashes(&db, item_id).await.len(), 2);
}

#[tokio::test]
async fn an_item_mid_upgrade_is_left_alone() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;
    sqlx::query(
        "INSERT INTO pending_upgrades
             (item_id, tmdb_id, media_type, old_info_hash, old_file_paths, old_score,
              new_info_hash, new_release, status, created_at)
         VALUES (?, 329865, 'movie', 'aa1111', '[]', 0, 'bb2222', 'Arrival 2160p', 'pending', ?)",
    )
    .bind(item_id)
    .bind(NOW_MS - HOUR_MS)
    .execute(db.pool())
    .await
    .expect("pending upgrade");

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0
    );
    // Two releases in flight is exactly what an upgrade is; the completion pass owns the old one.
    assert!(client.purged().is_empty());
    assert_eq!(live_hashes(&db, item_id).await.len(), 2);
}

#[tokio::test]
async fn a_download_that_has_not_finished_is_not_yet_a_duplicate() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    let downloading = DetailedTorrent {
        state: "downloading".to_string(),
        progress: 0.6,
        ..finished("bb2222", "/downloads/complete")
    };
    let client = FakeClient::holding(vec![finished("aa1111", "/downloads/complete"), downloading]);

    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0,
        "nothing to choose between until both have finished"
    );
    assert!(client.purged().is_empty());
}

#[tokio::test]
async fn a_departed_torrent_is_neither_kept_nor_deleted() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    // Only one of the two is still with the client.
    let client = FakeClient::holding(vec![finished("aa1111", "/downloads/complete")]);
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0
    );
    assert!(client.purged().is_empty());
}

#[tokio::test]
async fn a_delete_that_fails_still_leaves_one_unambiguous_winner() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    let client = FakeClient {
        delete_fails: true,
        ..FakeClient::holding(vec![
            finished("aa1111", "/downloads/complete"),
            finished("bb2222", "/downloads/complete"),
        ])
    };
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        1
    );
    // An orphaned torrent is a cleanup chore; an importer that cannot tell which release to place
    // is the bug this exists to close.
    assert_eq!(live_hashes(&db, item_id).await.len(), 1);
}

#[tokio::test]
async fn an_item_with_one_release_is_not_touched() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - HOUR_MS,
    )
    .await;

    let client = FakeClient::holding(vec![finished("aa1111", "/downloads/complete")]);
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0
    );
    assert_eq!(live_hashes(&db, item_id).await, ["aa1111"]);
}

#[tokio::test]
async fn an_imported_item_is_none_of_this_guards_business() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "imported").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0
    );
    assert!(client.purged().is_empty());
}

#[tokio::test]
async fn a_users_pick_survives_the_resolution() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;
    // The incident this guard was written for: the user picked the 1080p release and the
    // auto-picker grabbed a 4K one off the same item.
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, created_at, updated_at)
         VALUES ('alice', 'alice', 'x', ?, ?)",
    )
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("user");
    sqlx::query(
        "INSERT INTO media_requests
             (user_id, tmdb_id, media_type, title, status, preferred_release, created_at, updated_at)
         VALUES ('alice', 329865, 'movie', 'Arrival', 'approved', ?, ?, ?)",
    )
    .bind(r#"{"infoHash":"aa1111","releaseTitle":"Arrival.2016.1080p.WEB-DL.x264"}"#)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .execute(db.pool())
    .await
    .expect("request");

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    resolve(db.pool(), &client, &roots(), NOW_MS)
        .await
        .expect("resolve");

    assert_eq!(live_hashes(&db, item_id).await, ["aa1111"]);
    assert_eq!(client.purged(), ["bb2222"]);
}

#[tokio::test]
async fn a_malformed_pick_column_ranks_without_a_pick() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, created_at, updated_at)
         VALUES ('alice', 'alice', 'x', ?, ?)",
    )
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("user");
    sqlx::query(
        "INSERT INTO media_requests
             (user_id, tmdb_id, media_type, title, status, preferred_release, created_at, updated_at)
         VALUES ('alice', 329865, 'movie', 'Arrival', 'approved', 'not json', ?, ?)",
    )
    .bind(NOW_MS)
    .bind(NOW_MS)
    .execute(db.pool())
    .await
    .expect("request");

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    // Still resolves, on the other ranking keys.
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        1
    );
    assert_eq!(live_hashes(&db, item_id).await.len(), 1);
}

#[tokio::test]
async fn an_unreachable_client_resolves_nothing() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    let client = FakeClient {
        listing_fails: true,
        ..FakeClient::default()
    };
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0
    );
    assert_eq!(live_hashes(&db, item_id).await.len(), 2);
}

#[tokio::test]
async fn without_media_roots_nothing_is_resolved_at_all() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "aa1111",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    // With no roots there is no way to tell a download from a library copy, and the whole safety
    // rule rests on that comparison. The importer cannot place anything either.
    assert_eq!(
        resolve(db.pool(), &client, &MediaRoots::default(), NOW_MS)
            .await
            .expect("resolve"),
        0
    );
    assert!(client.purged().is_empty());
}

#[tokio::test]
async fn a_hashless_grab_row_is_not_a_competitor() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    seed_grab(
        &db,
        item_id,
        "",
        "Arrival.2016.1080p.WEB-DL.x264",
        NOW_MS - 2 * HOUR_MS,
    )
    .await;
    seed_grab(
        &db,
        item_id,
        "bb2222",
        "Arrival.2016.2160p.BluRay.x265",
        NOW_MS - HOUR_MS,
    )
    .await;

    let client = FakeClient::holding(vec![finished("bb2222", "/downloads/complete")]);
    assert_eq!(
        resolve(db.pool(), &client, &roots(), NOW_MS)
            .await
            .expect("resolve"),
        0,
        "a row naming no torrent can neither be kept nor deleted"
    );
    assert!(client.purged().is_empty());
}

#[tokio::test]
async fn a_duplicate_another_item_is_waiting_for_keeps_its_files() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    let other: i64 = sqlx::query_scalar(
        "INSERT INTO monitored_items (type, title, status, scope_key, created_at, updated_at)
         VALUES ('movie', 'Other', 'grabbed', 'other', 0, 0) RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("other item");
    let title = "Arrival.2016.1080p.WEB-DL.x264";
    seed_grab(&db, item_id, "aa1111", title, NOW_MS - 2 * HOUR_MS).await;
    seed_grab(&db, item_id, "bb2222", title, NOW_MS - HOUR_MS).await;
    for hash in ["aa1111", "bb2222"] {
        seed_grab(&db, other, hash, title, NOW_MS).await;
    }
    sqlx::query(
        "UPDATE grab_history SET superseded_at = 1 WHERE item_id = ? AND info_hash = 'aa1111'",
    )
    .bind(other)
    .execute(db.pool())
    .await
    .expect("supersede");

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    resolve(db.pool(), &client, &roots(), NOW_MS)
        .await
        .expect("resolve");
    assert_eq!(
        live_hashes(&db, item_id).await,
        ["aa1111"],
        "the earlier of two equals"
    );
    assert!(
        client.purged().is_empty(),
        "the other item still needs bb2222"
    );
}

#[tokio::test]
async fn two_seasons_of_a_show_are_not_duplicates() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed").await;
    sqlx::query("UPDATE monitored_items SET type = 'tv'")
        .execute(db.pool())
        .await
        .expect("tv");
    seed_grab(&db, item_id, "aa1111", "Show.S01.1080p.WEB-DL", NOW_MS - 2).await;
    seed_grab(&db, item_id, "bb2222", "Show.S02.1080p.WEB-DL", NOW_MS - 1).await;

    let client = FakeClient::holding(vec![
        finished("aa1111", "/downloads/complete"),
        finished("bb2222", "/downloads/complete"),
    ]);
    resolve(db.pool(), &client, &roots(), NOW_MS)
        .await
        .expect("resolve");
    assert!(client.purged().is_empty());
    assert_eq!(live_hashes(&db, item_id).await.len(), 2);
}
