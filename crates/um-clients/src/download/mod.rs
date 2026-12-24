//! Download clients.
//!
//! The app talks to whichever torrent client is configured through one trait, so nothing above
//! this layer knows which is in use. [`UmtClient`] is the qBittorrent-compatible one and the default;
//! [`TransmissionClient`] and [`DelugeClient`] are the others. [`ConfiguredClient`] picks between
//! them from the environment and is what the services hold.

pub mod configured;
pub mod deluge;
pub mod error;
pub mod transmission;
pub mod types;
pub mod umt;

pub use configured::ConfiguredClient;
pub use deluge::DelugeClient;
pub use error::{DownloadError, Result};
pub use transmission::TransmissionClient;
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
/// is qBittorrent's own vocabulary. Only [`UmtClient`] produces it; [`ConfiguredClient`] answers
/// this from UMT whichever client is selected, as the reference does. Extending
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

/// Whether a torrent belongs in a listing filtered by `status`, for the clients that cannot filter
/// on the server.
fn matches_status(torrent: &Torrent, status: TorrentStatus) -> bool {
    match status {
        TorrentStatus::All => true,
        TorrentStatus::Downloading => torrent.state == TorrentState::Downloading,
        TorrentStatus::Completed => torrent.progress >= 1.0,
        TorrentStatus::Active => torrent.dlspeed > 0 || torrent.upspeed > 0,
        TorrentStatus::Paused | TorrentStatus::Stopped => {
            matches!(torrent.state, TorrentState::Paused | TorrentState::Stopped)
        }
    }
}

/// A sync result holding everything, for the clients with no incremental sync. The caller replaces
/// its state on a full update, so nothing has to be listed as removed.
fn full_snapshot(torrents: Vec<Torrent>, transfer: TransferInfo) -> MaindataResult {
    MaindataResult {
        torrents: torrents
            .into_iter()
            .map(|torrent| {
                let delta = TorrentDelta {
                    hash: Some(torrent.hash.clone()),
                    name: Some(torrent.name),
                    state: Some(torrent.state),
                    progress: Some(torrent.progress),
                    dlspeed: Some(torrent.dlspeed),
                    upspeed: Some(torrent.upspeed),
                    size: Some(torrent.size),
                    downloaded: Some(torrent.downloaded),
                    eta: Some(torrent.eta),
                    category: Some(torrent.category),
                    save_path: Some(torrent.save_path),
                    added_on: Some(torrent.added_on),
                };
                (torrent.hash, delta)
            })
            .collect(),
        removed: Vec::new(),
        server_state: TransferDelta {
            dl_speed: Some(transfer.dl_speed),
            up_speed: Some(transfer.up_speed),
            dl_total: Some(transfer.dl_total),
            up_total: Some(transfer.up_total),
            free_space: Some(transfer.free_space),
        },
        is_full_update: true,
        rid: 0,
    }
}

/// Transmission and Deluge both know torrents by lowercase hash.
fn lowercased(hashes: &[String]) -> Vec<String> {
    hashes.iter().map(|hash| hash.to_lowercase()).collect()
}
