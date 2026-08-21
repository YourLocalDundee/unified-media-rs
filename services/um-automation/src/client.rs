//! What the job bodies need from a download client.
//!
//! Three traits rather than one, split by what each job is allowed to do: the availability sweep
//! reads the listing and nothing else, the reaper can delete a torrent but never its data, and only
//! the upgrade completion — which has already confirmed the replacement file exists — can delete
//! both. Handing the sweep a handle that could empty a library would be granting it authority it
//! never uses.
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
    /// Remove one torrent, keeping whatever it wrote to disk. The reaper's torrents failed, so
    /// there is nothing worth keeping — but nothing worth destroying either, and a torrent-only
    /// delete cannot be the thing that empties a library.
    async fn delete_torrent(&self, hash: &str) -> Result<()>;
}

/// Read them, and remove one along with its data.
///
/// Only the upgrade completion holds this, and only after it has confirmed the replacement file is
/// on disk. Deleting the data is the point there: the old copy is being replaced, and leaving it
/// behind fills the disk with superseded releases.
#[async_trait]
pub trait TorrentPurger: TorrentLister {
    async fn delete_torrent_and_files(&self, hash: &str) -> Result<()>;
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

#[async_trait]
impl<T: TorrentDetail + ?Sized> TorrentPurger for T {
    async fn delete_torrent_and_files(&self, hash: &str) -> Result<()> {
        let hashes = [hash.to_string()];
        self.delete_torrents(&hashes, true).await
    }
}
