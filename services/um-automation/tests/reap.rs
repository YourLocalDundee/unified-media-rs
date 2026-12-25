//! The reaper against a real migrated database.
//!
//! [`um_automation::reap::plan`] already decides *what* to remove, and its unit tests cover the
//! conservatism. What is left to check is the part that touches state: that a reaped release is
//! blocklisted before the torrent goes, that the item behind it comes back as `wanted` until it has
//! burned through its attempts, and that the failure paths leave something a later tick can retry.

use std::sync::Mutex;

use async_trait::async_trait;
use um_automation::client::{TorrentLister, TorrentRemover};
use um_automation::reap::{reap, ReapConfig};
use um_clients::download::{DetailedTorrent, DownloadError};
use um_db::testing::TestDb;

/// 2026-08-21T12:00:00Z in milliseconds, and long enough after the epoch that "five hours ago" is a
/// real timestamp.
const NOW_MS: i64 = 1_787_400_000_000;
const HOUR_MS: i64 = 3_600_000;

/// A download client that answers from a fixed listing and remembers what it was asked to delete.
struct FakeClient {
    torrents: Vec<DetailedTorrent>,
    deleted: Mutex<Vec<String>>,
    listing_fails: bool,
    delete_fails: bool,
}

impl FakeClient {
    fn holding(torrents: Vec<DetailedTorrent>) -> Self {
        Self {
            torrents,
            deleted: Mutex::new(Vec::new()),
            listing_fails: false,
            delete_fails: false,
        }
    }

    fn unreachable() -> Self {
        Self {
            listing_fails: true,
            ..Self::holding(Vec::new())
        }
    }

    fn deleted(&self) -> Vec<String> {
        self.deleted.lock().expect("deleted").clone()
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
impl TorrentRemover for FakeClient {
    async fn delete_torrent(&self, hash: &str) -> um_clients::download::Result<()> {
        if self.delete_fails {
            return Err(DownloadError::Http {
                method: "POST",
                path: "/api/v2/torrents/delete".to_string(),
                status: 500,
            });
        }
        self.deleted.lock().expect("deleted").push(hash.to_string());
        Ok(())
    }
}

fn stalled(hash: &str, hours_ago: i64) -> DetailedTorrent {
    DetailedTorrent {
        hash: hash.to_string(),
        name: format!("Some Movie 2026 1080p [{hash}]"),
        state: "stalledDL".to_string(),
        added_on: (NOW_MS - hours_ago * HOUR_MS) / 1000,
        num_seeds: 0,
        num_leechs: 0,
        progress: 0.0,
        ..DetailedTorrent::default()
    }
}

/// A monitored item at `status`, with one grab_history row per hash in `grabs`.
async fn seed_item(db: &TestDb, status: &str, grabs: &[&str]) -> i64 {
    // RETURNING rather than last_insert_rowid(): the pool hands out whichever connection is free,
    // and a second statement can land on a different one, where the rowid is 0.
    let item_id: i64 = sqlx::query_scalar(
        "INSERT INTO monitored_items (type, title, status, created_at, updated_at)
         VALUES ('movie', 'Some Movie', ?, ?, ?) RETURNING id",
    )
    .bind(status)
    .bind(NOW_MS - 24 * HOUR_MS)
    .bind(NOW_MS - 24 * HOUR_MS)
    .fetch_one(db.pool())
    .await
    .expect("item");

    for (n, hash) in grabs.iter().enumerate() {
        sqlx::query(
            "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
             VALUES (?, 'nyaa', 'Some Movie 2026 1080p', ?, ?)",
        )
        .bind(item_id)
        .bind(*hash)
        .bind(NOW_MS - 5 * HOUR_MS + n as i64)
        .execute(db.pool())
        .await
        .expect("grab");
    }
    item_id
}

async fn status_of(db: &TestDb, item_id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM monitored_items WHERE id = ?")
        .bind(item_id)
        .fetch_one(db.pool())
        .await
        .expect("status")
}

async fn blocklist_reason(db: &TestDb, hash: &str) -> Option<String> {
    sqlx::query_scalar("SELECT reason FROM grab_blocklist WHERE info_hash = ?")
        .bind(hash)
        .fetch_optional(db.pool())
        .await
        .expect("blocklist")
}

#[tokio::test]
async fn a_stalled_grab_is_blocklisted_deleted_and_sent_back_for_re_search() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", &["aabbcc"]).await;
    let client = FakeClient::holding(vec![stalled("AABBCC", 5)]);

    let reaped = reap(db.pool(), &client, NOW_MS).await.expect("reap");

    assert_eq!(reaped, 1);
    assert_eq!(
        client.deleted(),
        ["AABBCC"],
        "deleted by the client's own hash"
    );
    assert_eq!(
        blocklist_reason(&db, "aabbcc").await.as_deref(),
        Some("reaped: stalled download, no progress"),
        "blocklisted lowercased, so the gate chain finds it"
    );
    assert_eq!(status_of(&db, item_id).await, "wanted");
}

#[tokio::test]
async fn an_item_that_has_burned_through_its_attempts_is_parked_for_a_human() {
    let db = TestDb::new().await.expect("db");
    // Three releases tried, the default ceiling. The third stalling is the end of the road.
    let item_id = seed_item(&db, "grabbed", &["dead01", "dead02", "aabbcc"]).await;
    let client = FakeClient::holding(vec![stalled("aabbcc", 5)]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 1);
    assert_eq!(
        status_of(&db, item_id).await,
        "failed",
        "parked, so the search-grab-stall loop stops instead of running forever"
    );
}

#[tokio::test]
async fn one_more_attempt_than_the_ceiling_allows_still_re_searches() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", &["dead01", "aabbcc"]).await;
    let client = FakeClient::holding(vec![stalled("aabbcc", 5)]);

    reap(db.pool(), &client, NOW_MS).await.expect("reap");
    assert_eq!(status_of(&db, item_id).await, "wanted");
}

#[tokio::test]
async fn an_imported_item_is_out_of_reach_even_if_its_torrent_looks_stalled() {
    let db = TestDb::new().await.expect("db");
    // Imported and now seeding badly. The importer is done with it; the reaper must not be.
    let item_id = seed_item(&db, "imported", &["aabbcc"]).await;
    let client = FakeClient::holding(vec![stalled("aabbcc", 30)]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 0);
    assert!(client.deleted().is_empty());
    assert_eq!(status_of(&db, item_id).await, "imported");
    assert!(blocklist_reason(&db, "aabbcc").await.is_none());
}

#[tokio::test]
async fn a_superseded_grab_does_not_speak_for_its_item() {
    let db = TestDb::new().await.expect("db");
    // The duplicate resolver already replaced this release and deleted its torrent. A client still
    // listing the old hash must not drag the item that moved on back to 'wanted'.
    let item_id = seed_item(&db, "grabbed", &["aabbcc"]).await;
    sqlx::query("UPDATE grab_history SET superseded_at = ? WHERE info_hash = 'aabbcc'")
        .bind(NOW_MS - HOUR_MS)
        .execute(db.pool())
        .await
        .expect("supersede");
    let client = FakeClient::holding(vec![stalled("aabbcc", 30)]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 0);
    assert_eq!(status_of(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn an_unreachable_client_reaps_nothing_and_is_not_a_failure() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", &["aabbcc"]).await;

    // The job runs every ten minutes; a client that is restarting must not fill the run history
    // with failures, and must not touch the items whose torrents it cannot see.
    assert_eq!(
        reap(db.pool(), &FakeClient::unreachable(), NOW_MS)
            .await
            .expect("reap"),
        0
    );
    assert_eq!(status_of(&db, item_id).await, "grabbed");
}

#[tokio::test]
async fn a_delete_that_fails_leaves_the_blocklist_entry_and_retries_next_tick() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", &["aabbcc"]).await;
    let client = FakeClient {
        delete_fails: true,
        ..FakeClient::holding(vec![stalled("aabbcc", 5)])
    };

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 0);
    // The item is untouched, so the whole pass happens again next tick — but the release is already
    // gated out, so the item cannot be re-grabbed onto the same dead hash in the meantime.
    assert_eq!(status_of(&db, item_id).await, "grabbed");
    assert!(blocklist_reason(&db, "aabbcc").await.is_some());
}

#[tokio::test]
async fn one_torrent_the_client_will_not_release_does_not_strand_the_rest() {
    let db = TestDb::new().await.expect("db");
    let stuck = seed_item(&db, "grabbed", &["aabbcc"]).await;
    let other = seed_item(&db, "grabbed", &["ddeeff"]).await;

    // Deleting fails for every hash here, which is the harsher version of the real case: the loop
    // still has to reach the second torrent rather than abandoning the pass on the first error.
    let client = FakeClient {
        delete_fails: true,
        ..FakeClient::holding(vec![stalled("aabbcc", 5), stalled("ddeeff", 5)])
    };
    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 0);

    assert!(blocklist_reason(&db, "aabbcc").await.is_some());
    assert!(
        blocklist_reason(&db, "ddeeff").await.is_some(),
        "the second target was still processed after the first one failed"
    );
    assert_eq!(status_of(&db, stuck).await, "grabbed");
    assert_eq!(status_of(&db, other).await, "grabbed");
}

#[tokio::test]
async fn a_second_stall_of_the_same_release_refreshes_the_block_rather_than_failing() {
    let db = TestDb::new().await.expect("db");
    seed_item(&db, "grabbed", &["aabbcc"]).await;
    sqlx::query(
        "INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at)
         VALUES ('aabbcc', 'Some Movie', 'manual', 1)",
    )
    .execute(db.pool())
    .await
    .expect("existing block");

    let client = FakeClient::holding(vec![stalled("aabbcc", 5)]);
    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 1);
    assert_eq!(
        blocklist_reason(&db, "aabbcc").await.as_deref(),
        Some("reaped: stalled download, no progress")
    );
}

#[tokio::test]
async fn the_thresholds_come_from_settings_and_a_nonsense_value_falls_back() {
    let db = TestDb::new().await.expect("db");
    for (key, value) in [
        ("reaper_stall_minutes", "10"),
        ("reaper_metadata_minutes", "0"),
        ("reaper_max_grab_attempts", "not a number"),
    ] {
        sqlx::query("INSERT INTO app_settings (key, value) VALUES (?, ?)")
            .bind(key)
            .bind(value)
            .execute(db.pool())
            .await
            .expect("setting");
    }

    let config = ReapConfig::load(db.pool()).await.expect("config");
    assert_eq!(config.stall_minutes, 10);
    // Zero minutes would mean "reap everything the instant it stalls", and zero attempts would fail
    // every item on its first grab. Neither is a threshold anyone means to set.
    assert_eq!(config.metadata_minutes, 60);
    assert_eq!(config.max_grab_attempts, 3);
}

#[tokio::test]
async fn the_shortened_threshold_is_the_one_that_gets_used() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", &["aabbcc"]).await;
    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('reaper_stall_minutes', '10')")
        .execute(db.pool())
        .await
        .expect("setting");

    // Two hours old: young against the 120-minute default, long dead against the configured ten.
    let client = FakeClient::holding(vec![stalled("aabbcc", 2)]);
    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 1);
    assert_eq!(status_of(&db, item_id).await, "wanted");
}

#[tokio::test]
async fn an_orphaned_metadata_stall_goes_without_any_item_behind_it() {
    let db = TestDb::new().await.expect("db");
    let orphan = DetailedTorrent {
        hash: "0f0f0f".to_string(),
        name: "Nobody Grabbed This".to_string(),
        state: "metaDL".to_string(),
        added_on: (NOW_MS - 3 * HOUR_MS) / 1000,
        ..DetailedTorrent::default()
    };
    let client = FakeClient::holding(vec![orphan]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 1);
    assert_eq!(client.deleted(), ["0f0f0f"]);
    assert_eq!(
        blocklist_reason(&db, "0f0f0f").await.as_deref(),
        Some("reaped: stalled metadata, 0 peers")
    );
}

#[tokio::test]
async fn nothing_to_do_is_zero_reaped_and_no_writes() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", &["aabbcc"]).await;
    let healthy = DetailedTorrent {
        hash: "aabbcc".to_string(),
        name: "Some Movie 2026 1080p".to_string(),
        state: "downloading".to_string(),
        added_on: (NOW_MS - 30 * HOUR_MS) / 1000,
        num_seeds: 4,
        num_leechs: 2,
        progress: 0.31,
        ..DetailedTorrent::default()
    };

    let client = FakeClient::holding(vec![healthy]);
    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 0);
    assert!(client.deleted().is_empty());
    assert_eq!(status_of(&db, item_id).await, "grabbed");

    let blocked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM grab_blocklist")
        .fetch_one(db.pool())
        .await
        .expect("count");
    assert_eq!(blocked, 0);
}

#[tokio::test]
async fn every_grabbed_item_is_considered_not_just_the_first() {
    let db = TestDb::new().await.expect("db");
    let first = seed_item(&db, "grabbed", &["aa1111"]).await;
    let second = seed_item(&db, "grabbed", &["bb2222"]).await;
    let third = seed_item(&db, "grabbed", &["cc3333"]).await;

    let client = FakeClient::holding(vec![
        stalled("aa1111", 5),
        // The middle one is fine and must survive the pass either side of it.
        DetailedTorrent {
            state: "downloading".to_string(),
            num_seeds: 9,
            ..stalled("bb2222", 5)
        },
        stalled("cc3333", 5),
    ]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 2);
    assert_eq!(client.deleted(), ["aa1111", "cc3333"]);
    assert_eq!(status_of(&db, first).await, "wanted");
    assert_eq!(status_of(&db, second).await, "grabbed");
    assert_eq!(status_of(&db, third).await, "wanted");
}

#[tokio::test]
async fn a_stalled_upgrade_leaves_the_item_with_the_copy_it_has() {
    let db = TestDb::new().await.expect("db");
    let item_id = seed_item(&db, "grabbed", &["oldhash", "newhash"]).await;
    for sql in [
        "INSERT INTO media_items (id, type, title, file_path, tmdb_id, added_at, updated_at)
         VALUES ('lib-old', 'movie', 'Some Movie', '/srv/media/old.mkv', 42, 0, 0)",
        "INSERT INTO pending_upgrades
             (item_id, tmdb_id, media_type, old_info_hash, old_file_paths, old_score,
              new_info_hash, new_release, status, created_at)
         SELECT id, 42, 'movie', 'oldhash', '[\"/srv/media/old.mkv\"]', 0, 'newhash', 'x', 'pending', 0
         FROM monitored_items",
    ] {
        sqlx::query(sql).execute(db.pool()).await.expect("seed");
    }
    let client = FakeClient::holding(vec![stalled("newhash", 5)]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 1);
    assert_eq!(status_of(&db, item_id).await, "imported");
    let upgrade: String = sqlx::query_scalar("SELECT status FROM pending_upgrades")
        .fetch_one(db.pool())
        .await
        .expect("upgrade");
    assert_eq!(
        upgrade, "failed",
        "nothing may finish it with another release"
    );
    let live: Vec<String> =
        sqlx::query_scalar("SELECT info_hash FROM grab_history WHERE superseded_at IS NULL")
            .fetch_all(db.pool())
            .await
            .expect("live");
    assert_eq!(live, ["oldhash"]);
}

#[tokio::test]
async fn a_finished_download_that_lost_its_files_is_not_deleted() {
    let db = TestDb::new().await.expect("db");
    seed_item(&db, "grabbed", &["aabbcc"]).await;
    let client = FakeClient::holding(vec![DetailedTorrent {
        state: "missingFiles".to_string(),
        progress: 1.0,
        ..stalled("aabbcc", 30)
    }]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 0);
    assert!(client.deleted().is_empty());
}

#[tokio::test]
async fn every_item_waiting_on_a_stalled_pack_is_searched_for_again() {
    let db = TestDb::new().await.expect("db");
    let first = seed_item(&db, "grabbed", &["aabbcc"]).await;
    let second = seed_item(&db, "grabbed", &["aabbcc"]).await;
    let client = FakeClient::holding(vec![stalled("aabbcc", 5)]);

    assert_eq!(reap(db.pool(), &client, NOW_MS).await.expect("reap"), 1);
    assert_eq!(status_of(&db, first).await, "wanted");
    assert_eq!(status_of(&db, second).await, "wanted");
}
