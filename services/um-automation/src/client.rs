//! What the job bodies need from a download client.
//!
//! One trait per thing a job is allowed to do, rather than one trait for the client: the
//! availability sweep reads the listing and nothing else, the importer can move a torrent, the
//! reaper can delete one but never its data, and only the upgrade completion — which has already
//! confirmed the replacement file exists — can delete both. Handing the sweep a handle that could
//! empty a library would be granting it authority it never uses.
//!
//! Both are narrower than [`TorrentDetail`], and both are implemented for it, so production passes
//! the configured client and a test passes a few lines of struct.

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
    /// Remove one failed torrent and whatever partial data it wrote. The reaper only targets
    /// torrents that never finished (stuck on metadata, or stalled or errored while an item was
    /// still waiting on them), so nothing here is in the library; the reference kept the
    /// partial files, which then sat in the downloads folder for good.
    async fn delete_torrent(&self, hash: &str) -> Result<()>;
}

/// Read them, and move one into the library.
///
/// The importer's primary path: the client already has the files, so it does the move itself and
/// nothing is copied. That only works because both sides address the library at the same path —
/// see [`um_storage`].
#[async_trait]
pub trait TorrentMover: TorrentLister {
    async fn move_torrent(&self, hash: &str, location: &str) -> Result<()>;
}

/// Read them, and remove one along with its data.
///
/// Only the upgrade completion holds this, and only after it has confirmed the replacement file is
/// on disk. Deleting the data is the point there: the old copy is being replaced, and leaving it
/// behind fills the disk with superseded releases.
#[async_trait]
pub trait TorrentPurger: TorrentLister {
    async fn delete_torrent_and_files(&self, hash: &str) -> Result<()>;
    /// Remove one and leave its data: for a torrent whose file has been overwritten by its
    /// replacement, where the data under its name is now the replacement's.
    async fn delete_torrent_only(&self, hash: &str) -> Result<()>;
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
        self.delete_torrents(&hashes, true).await
    }
}

#[async_trait]
impl<T: TorrentDetail + ?Sized> TorrentPurger for T {
    async fn delete_torrent_and_files(&self, hash: &str) -> Result<()> {
        let hashes = [hash.to_string()];
        self.delete_torrents(&hashes, true).await
    }
    async fn delete_torrent_only(&self, hash: &str) -> Result<()> {
        let hashes = [hash.to_string()];
        self.delete_torrents(&hashes, false).await
    }
}

#[async_trait]
impl<T: TorrentDetail + ?Sized> TorrentMover for T {
    async fn move_torrent(&self, hash: &str, location: &str) -> Result<()> {
        let hashes = [hash.to_string()];
        self.set_location(&hashes, location).await
    }
}
