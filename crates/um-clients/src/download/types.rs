//! The client-agnostic download types, ported from `app/src/lib/download-client/types.ts`.
//!
//! [`TorrentState`] collapses the many client-specific state strings into the buckets the UI and
//! the automation actually branch on; each concrete client maps its own raw states into it, so
//! nothing above this layer knows which client is configured.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TorrentState {
    Downloading,
    Uploading,
    Paused,
    Stopped,
    Checking,
    Queued,
    Stalled,
    Error,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Torrent {
    pub hash: String,
    pub name: String,
    pub state: TorrentState,
    /// 0.0 to 1.0.
    pub progress: f64,
    /// Bytes per second.
    pub dlspeed: i64,
    pub upspeed: i64,
    pub size: i64,
    pub downloaded: i64,
    /// Seconds; -1 means unknown.
    pub eta: i64,
    pub category: String,
    pub save_path: String,
    /// The torrent's own file or folder, as the client reports it. Its name can differ from the
    /// torrent's name, so this, not `save_path` + `name`, says which files a torrent holds.
    #[serde(default)]
    pub content_path: String,
    /// Unix seconds.
    pub added_on: i64,
}

/// A torrent as the client itself reported it, before [`Torrent`] normalisation flattens it.
///
/// The reaper needs three things the shared shape deliberately drops: the two peer counts, and the
/// client's own state string. `metaDL` normalises to `Downloading` and `stalledDL` to `Stalled`
/// alongside `stalledUP`, so a healthy torrent and a dead one land in the same bucket — which is
/// fine for a listing and useless for deciding what to delete.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DetailedTorrent {
    pub hash: String,
    pub name: String,
    /// The client's own state string: `metaDL`, `stalledDL`, `missingFiles` and the rest.
    pub state: String,
    /// Unix seconds. 0 when the client did not report one.
    pub added_on: i64,
    pub num_seeds: i64,
    pub num_leechs: i64,
    /// Swarm seeds, which the client counts separately from the peers it is connected to.
    pub num_complete: i64,
    /// 0.0 to 1.0.
    pub progress: f64,
    /// Bytes per second.
    pub dlspeed: i64,
    /// Seconds. The client's own value, including its 8640000 unknown-ETA sentinel — callers that
    /// show this to someone normalise it, because what "unknown" should look like is theirs.
    pub eta: i64,
    pub size: i64,
    /// Where the client is storing this torrent.
    pub save_path: String,
    /// The torrent's own file or directory under [`Self::save_path`], when the client reports one.
    pub content_path: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferInfo {
    pub dl_speed: i64,
    pub up_speed: i64,
    pub dl_total: i64,
    pub up_total: i64,
    pub free_space: i64,
}

/// The fields of a [`Torrent`] an incremental sync actually carried.
///
/// Every field is optional on purpose: the server sends only what changed, and writing a `None`
/// over a field it omitted would wipe state the client still holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<TorrentState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dlspeed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upspeed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_on: Option<i64>,
}

/// Same idea as [`TorrentDelta`], for the server-wide counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dl_speed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up_speed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dl_total: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up_total: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_space: Option<i64>,
}

/// Result of one incremental sync poll.
///
/// `is_full_update` means the caller should replace its state wholesale rather than merge. `rid`
/// has to be handed back on the next call to keep receiving deltas.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaindataResult {
    pub torrents: HashMap<String, TorrentDelta>,
    pub removed: Vec<String>,
    pub server_state: TransferDelta,
    pub is_full_update: bool,
    pub rid: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddTorrentPayload {
    pub urls: Option<String>,
    pub save_path: Option<String>,
    pub category: Option<String>,
    pub tags: Option<String>,
    pub paused: Option<bool>,
}

/// Which torrents to list. `All` is the default and the only value the automation uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TorrentStatus {
    #[default]
    All,
    Downloading,
    Completed,
    Active,
    Paused,
    Stopped,
}

impl TorrentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TorrentStatus::All => "all",
            TorrentStatus::Downloading => "downloading",
            TorrentStatus::Completed => "completed",
            TorrentStatus::Active => "active",
            TorrentStatus::Paused => "paused",
            TorrentStatus::Stopped => "stopped",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TorrentFilter {
    pub status: TorrentStatus,
    pub category: Option<String>,
    pub tag: Option<String>,
}
