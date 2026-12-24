//! The Transmission download client, ported from `app/src/lib/download-client/transmission.ts`.
//!
//! Transmission's RPC is one POST endpoint speaking JSON `{ method, arguments }`. Its CSRF
//! protection is the `X-Transmission-Session-Id` header: a request with a missing or stale id gets
//! a 409 carrying the current one, which is adopted and the request sent once more. HTTP Basic auth
//! is sent only when a username is configured.
//!
//! There is no incremental sync, so [`DownloadClient::poll_maindata`] answers a full snapshot every
//! time.

use std::sync::Mutex;

use async_trait::async_trait;
use reqwest::header::HeaderValue;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::error::{DownloadError, Result};
use super::types::*;
use super::{full_snapshot, lowercased, matches_status, DownloadClient};

const CLIENT: &str = "Transmission";
const SESSION_HEADER: &str = "X-Transmission-Session-Id";

/// Asked for on every listing: only what [`Torrent`] needs.
const TORRENT_FIELDS: [&str; 11] = [
    "hashString",
    "name",
    "status",
    "percentDone",
    "rateDownload",
    "rateUpload",
    "totalSize",
    "downloadedEver",
    "eta",
    "downloadDir",
    "addedDate",
];

// Numbers are read as `f64`, as the reference reads them, so a server that writes one with a
// decimal point does not fail the whole listing.

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTorrent {
    hash_string: Option<String>,
    name: Option<String>,
    status: Option<i64>,
    percent_done: Option<f64>,
    rate_download: Option<f64>,
    rate_upload: Option<f64>,
    total_size: Option<f64>,
    downloaded_ever: Option<f64>,
    eta: Option<f64>,
    download_dir: Option<String>,
    added_date: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct RawListing {
    torrents: Option<Vec<RawTorrent>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStats {
    download_speed: Option<f64>,
    upload_speed: Option<f64>,
    #[serde(rename = "cumulative-stats")]
    cumulative: Option<RawCumulative>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCumulative {
    downloaded_bytes: Option<f64>,
    uploaded_bytes: Option<f64>,
}

/// libtransmission's status numbers. All three "waiting" states are [`TorrentState::Queued`].
fn map_state(status: Option<i64>) -> TorrentState {
    match status {
        Some(0) => TorrentState::Paused,
        Some(2) => TorrentState::Checking,
        // Waiting to verify, to download, and to seed.
        Some(1 | 3 | 5) => TorrentState::Queued,
        Some(4) => TorrentState::Downloading,
        Some(6) => TorrentState::Uploading,
        _ => TorrentState::Unknown,
    }
}

fn normalise(raw: RawTorrent) -> Torrent {
    Torrent {
        hash: raw.hash_string.unwrap_or_default().to_lowercase(),
        name: raw.name.unwrap_or_default(),
        state: map_state(raw.status),
        progress: raw.percent_done.unwrap_or(0.0),
        dlspeed: raw.rate_download.unwrap_or(0.0) as i64,
        upspeed: raw.rate_upload.unwrap_or(0.0) as i64,
        size: raw.total_size.unwrap_or(0.0) as i64,
        downloaded: raw.downloaded_ever.unwrap_or(0.0) as i64,
        // -1 and -2 are both ways of saying unknown.
        eta: raw.eta.filter(|eta| *eta >= 0.0).unwrap_or(-1.0) as i64,
        // Labels are multi-valued, so they are not mapped onto the single category.
        category: String::new(),
        save_path: raw.download_dir.unwrap_or_default(),
        // Not reported; callers fall back to the save path and the name.
        content_path: String::new(),
        added_on: raw.added_date.unwrap_or(0.0) as i64,
    }
}

pub struct TransmissionClient {
    http: reqwest::Client,
    url: String,
    /// Username and password, only when there is a username.
    auth: Option<(String, String)>,
    session_id: Mutex<HeaderValue>,
}

impl TransmissionClient {
    pub fn new(
        base_url: impl Into<String>,
        username: Option<String>,
        password: Option<String>,
        http: reqwest::Client,
    ) -> Self {
        let base_url = base_url.into();
        Self {
            http,
            url: format!(
                "{}/transmission/rpc",
                base_url.strip_suffix('/').unwrap_or(&base_url)
            ),
            auth: username
                .filter(|username| !username.is_empty())
                .map(|username| (username, password.unwrap_or_default())),
            session_id: Mutex::new(HeaderValue::from_static("")),
        }
    }

    async fn send(&self, body: &Value) -> Result<reqwest::Response> {
        let session_id = self.session_id.lock().expect("session id lock").clone();
        let mut request = self
            .http
            .post(&self.url)
            .header(SESSION_HEADER, session_id)
            .json(body);
        if let Some((username, password)) = &self.auth {
            request = request.basic_auth(username, Some(password));
        }
        Ok(request.send().await?)
    }

    /// One RPC call, returning its `arguments`.
    async fn rpc<T: serde::de::DeserializeOwned>(
        &self,
        method: &'static str,
        arguments: Value,
    ) -> Result<T> {
        let failed = |message: String| DownloadError::Rpc {
            client: CLIENT,
            method,
            message,
        };
        let body = json!({ "method": method, "arguments": arguments });

        let mut response = self.send(&body).await?;
        if response.status() == StatusCode::CONFLICT {
            // The session id is missing or was rotated. Adopt the one the server sent, once.
            *self.session_id.lock().expect("session id lock") = response
                .headers()
                .get(SESSION_HEADER)
                .cloned()
                .unwrap_or_else(|| HeaderValue::from_static(""));
            response = self.send(&body).await?;
        }
        let status = response.status();
        if !status.is_success() {
            return Err(failed(status.as_u16().to_string()));
        }

        let mut reply: Value = serde_json::from_str(&response.text().await?)
            .map_err(|err| DownloadError::Decode(err.to_string()))?;
        match reply.get("result").and_then(Value::as_str) {
            Some("success") => {}
            other => return Err(failed(other.unwrap_or("undefined").to_string())),
        }
        let arguments = match reply.get_mut("arguments").map(Value::take) {
            None | Some(Value::Null) => json!({}),
            Some(arguments) => arguments,
        };
        serde_json::from_value(arguments).map_err(|err| DownloadError::Decode(err.to_string()))
    }

    /// A call about specific torrents. Nothing is sent for an empty list, which matters: to
    /// Transmission, a request that names no torrents means all of them.
    async fn act(
        &self,
        method: &'static str,
        hashes: &[String],
        mut arguments: Value,
    ) -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        arguments["ids"] = json!(lowercased(hashes));
        self.rpc::<Value>(method, arguments).await?;
        Ok(())
    }

    /// Free space where downloads go, or 0 when it cannot be read: the speeds matter more.
    async fn free_space(&self) -> i64 {
        self.rpc::<Value>(
            "session-get",
            json!({ "fields": ["download-dir-free-space"] }),
        )
        .await
        .ok()
        .and_then(|session| session["download-dir-free-space"].as_f64())
        .unwrap_or(0.0) as i64
    }
}

#[async_trait]
impl DownloadClient for TransmissionClient {
    /// Only the status is filtered on, and it is filtered here: `torrent-get` cannot.
    async fn torrents(&self, filter: &TorrentFilter) -> Result<Vec<Torrent>> {
        let listing: RawListing = self
            .rpc("torrent-get", json!({ "fields": TORRENT_FIELDS }))
            .await?;
        Ok(listing
            .torrents
            .unwrap_or_default()
            .into_iter()
            .map(normalise)
            .filter(|torrent| matches_status(torrent, filter.status))
            .collect())
    }

    async fn transfer_info(&self) -> Result<TransferInfo> {
        let stats: RawStats = self.rpc("session-stats", json!({})).await?;
        let totals = stats.cumulative.unwrap_or_default();
        Ok(TransferInfo {
            dl_speed: stats.download_speed.unwrap_or(0.0) as i64,
            up_speed: stats.upload_speed.unwrap_or(0.0) as i64,
            dl_total: totals.downloaded_bytes.unwrap_or(0.0) as i64,
            up_total: totals.uploaded_bytes.unwrap_or(0.0) as i64,
            free_space: self.free_space().await,
        })
    }

    async fn poll_maindata(&self, _rid: i64) -> Result<MaindataResult> {
        let torrents = self.torrents(&TorrentFilter::default()).await?;
        Ok(full_snapshot(torrents, self.transfer_info().await?))
    }

    /// `category` and `tags` are not sent; Transmission has no single category to put them in.
    async fn add_torrent(&self, payload: &AddTorrentPayload) -> Result<()> {
        let mut arguments = Map::new();
        if let Some(urls) = &payload.urls {
            // A magnet or the URL of a .torrent file; Transmission takes either here.
            arguments.insert("filename".to_string(), json!(urls));
        }
        if let Some(save_path) = &payload.save_path {
            arguments.insert("download-dir".to_string(), json!(save_path));
        }
        if let Some(paused) = payload.paused {
            arguments.insert("paused".to_string(), json!(paused));
        }
        match self.rpc::<Value>("torrent-add", arguments.into()).await {
            // Older versions answer "duplicate torrent". It is already downloading, so this is the
            // same no-op the UMT client makes of a 409.
            Err(err) if err.rpc_mentions(&["duplicate"]) => Ok(()),
            other => other.map(|_| ()),
        }
    }

    async fn delete_torrents(&self, hashes: &[String], delete_files: bool) -> Result<()> {
        self.act(
            "torrent-remove",
            hashes,
            json!({ "delete-local-data": delete_files }),
        )
        .await
    }

    /// The reference moves content only through UMT; see [`super::ConfiguredClient`].
    async fn set_location(&self, _hashes: &[String], _location: &str) -> Result<()> {
        Err(DownloadError::Unsupported {
            client: CLIENT,
            operation: "moving a torrent",
        })
    }

    async fn pause_torrents(&self, hashes: &[String]) -> Result<()> {
        self.act("torrent-stop", hashes, json!({})).await
    }

    async fn resume_torrents(&self, hashes: &[String]) -> Result<()> {
        self.act("torrent-start", hashes, json!({})).await
    }
}
