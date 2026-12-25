//! The one place the books job deletes a download: a stalled one, once a live release replaces it.

use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use um_clients::download::{
    AddTorrentPayload, DetailedTorrent, DownloadClient, DownloadError, MaindataResult, Result,
    Torrent, TorrentDetail, TorrentFilter, TransferInfo,
};
use um_clients::indexer::IndexerService;
use um_db::queries::books::{self, NewBook};
use um_db::testing::TestDb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW_MS: i64 = 1_787_400_000_000;
const HOUR_MS: i64 = 60 * 60 * 1000;

struct FakeClient {
    state: &'static str,
    progress: f64,
    add_fails: bool,
    deleted: Mutex<Vec<String>>,
}

#[async_trait]
impl DownloadClient for FakeClient {
    async fn torrents(&self, _f: &TorrentFilter) -> Result<Vec<Torrent>> {
        Ok(Vec::new())
    }
    async fn transfer_info(&self) -> Result<TransferInfo> {
        Ok(TransferInfo::default())
    }
    async fn poll_maindata(&self, _rid: i64) -> Result<MaindataResult> {
        Ok(MaindataResult::default())
    }
    async fn add_torrent(&self, _payload: &AddTorrentPayload) -> Result<()> {
        if self.add_fails {
            return Err(DownloadError::Login("client unreachable".to_owned()));
        }
        Ok(())
    }
    async fn delete_torrents(&self, hashes: &[String], _files: bool) -> Result<()> {
        self.deleted.lock().expect("lock").extend_from_slice(hashes);
        Ok(())
    }
    async fn set_location(&self, _h: &[String], _l: &str) -> Result<()> {
        Ok(())
    }
    async fn pause_torrents(&self, _h: &[String]) -> Result<()> {
        Ok(())
    }
    async fn resume_torrents(&self, _h: &[String]) -> Result<()> {
        Ok(())
    }
}

#[async_trait]
impl TorrentDetail for FakeClient {
    async fn detailed_torrents(&self) -> Result<Vec<DetailedTorrent>> {
        Ok(vec![DetailedTorrent {
            hash: "old111".to_string(),
            name: "The Hobbit".to_string(),
            state: self.state.to_string(),
            added_on: 0,
            dlspeed: 0,
            eta: 0,
            num_seeds: 0,
            num_leechs: 0,
            num_complete: 0,
            progress: self.progress,
            size: 1_000_000,
            save_path: "/downloads".to_string(),
            content_path: "/downloads/The Hobbit".to_string(),
        }])
    }
    async fn queue_last(&self, _hashes: &[String]) -> Result<()> {
        Ok(())
    }
}

/// Run the job over one book grabbed two hours ago, returning what was deleted.
async fn deleted(
    state: &'static str,
    progress: f64,
    replacement: bool,
    add_fails: bool,
) -> Vec<String> {
    let db = TestDb::new().await.expect("db");
    let book = NewBook {
        user_id: "u1",
        work_key: "OL1W",
        title: "The Hobbit",
        author: Some("J. R. R. Tolkien"),
        year: Some(1937),
        cover_id: None,
        format: "ebook",
        status: "approved",
    };
    let grabbed_at = NOW_MS - 2 * HOUR_MS;
    let id = books::create(db.pool(), &book, grabbed_at)
        .await
        .expect("create")
        .expect("new");
    books::grabbed(db.pool(), id, "The Hobbit", "old111", "x", grabbed_at)
        .await
        .expect("grabbed");

    let server = MockServer::start().await;
    let results = if replacement {
        r#"{"results":[{"title":"J R R Tolkien - The Hobbit epub","infoHash":"new222",
            "magnetUrl":"magnet:?xt=urn:btih:new222","downloadUrl":"","size":2000000,"seeders":9,
            "leechers":0,"indexerName":"x","publishDate":"","categories":["7000"]}],"count":1}"#
    } else {
        r#"{"results":[],"count":0}"#
    };
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(results))
        .mount(&server)
        .await;
    let indexer = IndexerService::new(server.uri(), reqwest::Client::new());
    let client = FakeClient {
        state,
        progress,
        add_fails,
        deleted: Mutex::default(),
    };
    um_automation::books::run(db.pool(), &indexer, &client, Path::new("/books"), NOW_MS)
        .await
        .expect("run");
    client.deleted.into_inner().expect("lock")
}

#[tokio::test]
async fn a_stalled_book_download_is_deleted_only_once_its_replacement_is_added() {
    assert_eq!(deleted("stalledDL", 0.2, true, false).await, ["old111"]);

    assert!(deleted("stalledDL", 0.2, false, false).await.is_empty());
    assert!(deleted("stalledDL", 0.2, true, true).await.is_empty());
    assert!(deleted("downloading", 0.2, true, false).await.is_empty());
    // Finished, whatever is wrong with it now.
    assert!(deleted("missingFiles", 1.0, true, false).await.is_empty());
}
