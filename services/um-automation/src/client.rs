//! What the job bodies need from a download client.
//!
//! Two traits rather than one, split by what each job is allowed to do: the availability sweep
//! reads the listing and nothing else, and only the reaper can delete. Handing the sweep a handle
//! that can delete torrents would be granting it authority it never uses.
//!
//! Both are narrower than [`TorrentDetail`], and both are implemented for it, so production passes
//! the real UMT client and a test passes a few lines of struct.

use async_trait::async_trait;
use um_clients::download::{DetailedTorrent, Result, TorrentDetail};

/// Read the client's torrents, peer counts and raw states intact.
#[async_trait]
pub trait TorrentLister: Send + Sync {
    async fn list_torrents(&self) -> Result<Vec<DetailedTorrent>>;
}

/// Read them, and remove one.
#[async_trait]
pub trait TorrentRemover: TorrentLister {
    /// Remove one torrent, keeping whatever it wrote to disk. There is no variant that deletes
    /// files: the callers of this delete torrents that failed, and a job that could delete files
    /// would be one wrong hash away from deleting a library.
    async fn delete_torrent(&self, hash: &str) -> Result<()>;
}

#[async_trait]
impl<T: TorrentDetail + ?Sized> TorrentLister for T {
    async fn list_torrents(&self) -> Result<Vec<DetailedTorrent>> {
        self.detailed_torrents().await
    }
}

#[async_trait]
impl<T: TorrentDetail + ?Sized> TorrentRemover for T {
    async fn delete_torrent(&self, hash: &str) -> Result<()> {
        let hashes = [hash.to_string()];
        self.delete_torrents(&hashes, false).await
    }
}
