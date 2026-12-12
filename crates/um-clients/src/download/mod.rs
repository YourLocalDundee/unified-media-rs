//! Download clients.
//!
//! The app talks to whichever torrent client is configured through one trait, so nothing above
//! this layer knows which is in use. [`umt::UmtClient`] is the qBittorrent-compatible one and the
//! default; Transmission and Deluge are also configurable on the old app and are not ported yet.

pub mod error;
pub mod types;
pub mod umt;

pub use error::{DownloadError, Result};
pub use types::{
    AddTorrentPayload, DetailedTorrent, MaindataResult, Torrent, TorrentDelta, TorrentFilter,
    TorrentState, TorrentStatus, TransferDelta, TransferInfo,
};
pub use umt::UmtClient;

use async_trait::async_trait;

/// What the automation and the UI need from a torrent client.
///
/// `async_trait` rather than native async fns because callers hold this behind a trait object.
#[async_trait]
pub trait DownloadClient: Send + Sync {
    async fn torrents(&self, filter: &TorrentFilter) -> Result<Vec<Torrent>>;
    async fn transfer_info(&self) -> Result<TransferInfo>;

    /// One incremental sync poll. Pass 0 for the first call and the returned `rid` thereafter.
    async fn poll_maindata(&self, rid: i64) -> Result<MaindataResult>;

    /// Add a torrent. A duplicate add is a no-op, not an error.
    async fn add_torrent(&self, payload: &AddTorrentPayload) -> Result<()>;

    async fn delete_torrents(&self, hashes: &[String], delete_files: bool) -> Result<()>;

    /// Move a torrent's content to another directory. The client does the move, which is why the
    /// path has to mean the same thing to it as it does to the caller.
    async fn set_location(&self, hashes: &[String], location: &str) -> Result<()>;
    async fn pause_torrents(&self, hashes: &[String]) -> Result<()>;
    async fn resume_torrents(&self, hashes: &[String]) -> Result<()>;
}

/// The unflattened listing, for callers that have to reason about *why* a torrent is where it is.
///
/// Separate from [`DownloadClient`] because it is not client-agnostic: [`DetailedTorrent::state`]
/// is the client's own vocabulary, and a client that names its states differently implements this
/// by translating into qBittorrent's rather than by inventing a third set. Extending
/// [`DownloadClient`] instead would have put those strings in front of the UI, which is the coupling
/// the normalised shape exists to prevent.
///
/// It has [`DownloadClient`] as a supertrait so the reaper can list and delete through one handle.
#[async_trait]
pub trait TorrentDetail: DownloadClient {
    /// Every torrent, with peer counts and raw states intact.
    async fn detailed_torrents(&self) -> Result<Vec<DetailedTorrent>>;

    /// Move these torrents to the end of the client's download queue, behind everything waiting.
    async fn queue_last(&self, hashes: &[String]) -> Result<()>;
}
