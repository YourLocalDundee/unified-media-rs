//! Which download client the environment asks for: the port of the reference's
//! `download-client/{config,registry}.ts`.
//!
//! `DOWNLOAD_CLIENT` is `umt` (the default), `transmission` or `deluge`. Each reads its own `*_URL`,
//! `*_USERNAME` and `*_PASSWORD`, falling back to the `UMT_*` ones. As with the reference's `??`,
//! only an unset variable falls back: `TRANSMISSION_USERNAME=` means "no username".

use async_trait::async_trait;

use super::error::{DownloadError, Result};
use super::types::*;
use super::{DelugeClient, DownloadClient, TorrentDetail, TransmissionClient, UmtClient};

/// Where the reference looks for UMT when `UMT_URL` is unset.
const DEFAULT_UMT_URL: &str = "http://qbittorrent:8080";
const DEFAULT_TRANSMISSION_URL: &str = "http://transmission:9091";
const DEFAULT_DELUGE_URL: &str = "http://deluge:8112";

enum Selected {
    Umt,
    Other(Box<dyn DownloadClient>),
    /// A `DOWNLOAD_CLIENT` nobody has heard of. Kept rather than refused at startup, so that it
    /// fails where it is used and says why, as in the reference.
    Unknown(String),
}

/// The download client the environment selects.
///
/// Adding, deleting, pausing and listing for the UI go to the selected client. The detailed listing
/// and the calls that move or reorder torrents **always go to UMT at `UMT_URL`**, whichever client
/// is selected. That is the reference's behaviour: its importer, reaper, duplicate guard,
/// availability sweep and request progress call qBittorrent's API directly instead of going through
/// its client registry. So with Transmission or Deluge and no UMT, releases are grabbed and
/// deleted, but those jobs find nothing to work on.
pub struct ConfiguredClient {
    selected: Selected,
    umt: UmtClient,
}

impl ConfiguredClient {
    /// Read the process environment. `None` when nothing is configured: no `UMT_URL`, and no other
    /// client selected.
    pub fn from_env(http: reqwest::Client) -> Option<Self> {
        Self::from_vars(|key| std::env::var(key).ok(), http)
    }

    /// [`Self::from_env`] over any source of variables.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>, http: reqwest::Client) -> Option<Self> {
        let either = |key: &str, fallback: &str| var(key).or_else(|| var(fallback));
        let kind = var("DOWNLOAD_CLIENT").unwrap_or_else(|| "umt".to_string());
        let umt_url = var("UMT_URL");

        let selected = match kind.as_str() {
            "umt" => {
                // Unlike the reference, which would try the default address: a service with no
                // `UMT_URL` leaves out what needs a download client. See docs/running.md.
                if umt_url.as_deref().is_none_or(|url| url.trim().is_empty()) {
                    return None;
                }
                Selected::Umt
            }
            "transmission" => Selected::Other(Box::new(TransmissionClient::new(
                either("TRANSMISSION_URL", "UMT_URL")
                    .unwrap_or_else(|| DEFAULT_TRANSMISSION_URL.to_string()),
                either("TRANSMISSION_USERNAME", "UMT_USERNAME"),
                either("TRANSMISSION_PASSWORD", "UMT_PASSWORD"),
                http.clone(),
            ))),
            "deluge" => Selected::Other(Box::new(DelugeClient::new(
                either("DELUGE_URL", "UMT_URL").unwrap_or_else(|| DEFAULT_DELUGE_URL.to_string()),
                either("DELUGE_PASSWORD", "UMT_PASSWORD"),
                http.clone(),
            ))),
            _ => Selected::Unknown(kind),
        };
        Some(Self {
            selected,
            umt: UmtClient::new(
                umt_url
                    .as_deref()
                    .map_or(DEFAULT_UMT_URL, str::trim)
                    .to_string(),
                var("UMT_USERNAME"),
                var("UMT_PASSWORD"),
                http,
            ),
        })
    }

    /// Whether UMT is the selected client, so that what is added is also what is listed.
    pub fn is_umt(&self) -> bool {
        matches!(self.selected, Selected::Umt)
    }

    /// The selected client, or the error for a `DOWNLOAD_CLIENT` that names none. For a caller that
    /// has to know before it starts, because it writes something before it deletes a torrent.
    pub fn selected(&self) -> Result<&dyn DownloadClient> {
        match &self.selected {
            Selected::Umt => Ok(&self.umt),
            Selected::Other(client) => Ok(client.as_ref()),
            Selected::Unknown(kind) => Err(DownloadError::UnknownClient(kind.clone())),
        }
    }
}

#[async_trait]
impl DownloadClient for ConfiguredClient {
    async fn torrents(&self, filter: &TorrentFilter) -> Result<Vec<Torrent>> {
        self.selected()?.torrents(filter).await
    }

    async fn transfer_info(&self) -> Result<TransferInfo> {
        self.selected()?.transfer_info().await
    }

    async fn poll_maindata(&self, rid: i64) -> Result<MaindataResult> {
        self.selected()?.poll_maindata(rid).await
    }

    async fn add_torrent(&self, payload: &AddTorrentPayload) -> Result<()> {
        self.selected()?.add_torrent(payload).await
    }

    async fn delete_torrents(&self, hashes: &[String], delete_files: bool) -> Result<()> {
        self.selected()?.delete_torrents(hashes, delete_files).await
    }

    async fn set_location(&self, hashes: &[String], location: &str) -> Result<()> {
        self.umt.set_location(hashes, location).await
    }

    async fn pause_torrents(&self, hashes: &[String]) -> Result<()> {
        self.selected()?.pause_torrents(hashes).await
    }

    async fn resume_torrents(&self, hashes: &[String]) -> Result<()> {
        self.selected()?.resume_torrents(hashes).await
    }
}

#[async_trait]
impl TorrentDetail for ConfiguredClient {
    async fn detailed_torrents(&self) -> Result<Vec<DetailedTorrent>> {
        self.umt.detailed_torrents().await
    }

    async fn queue_last(&self, hashes: &[String]) -> Result<()> {
        self.umt.queue_last(hashes).await
    }
}
