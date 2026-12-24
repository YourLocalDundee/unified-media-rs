//! The Deluge download client, ported from `app/src/lib/download-client/deluge.ts`.
//!
//! This talks to deluge-web, not the daemon: one JSON-RPC endpoint speaking
//! `{ method, params, id }`. Getting a usable session takes two steps:
//!
//! 1. `auth.login` with the password (there is no username) sets a `_session_id` cookie.
//! 2. `web.connected` says whether the web UI is attached to a daemon. When it is not, the first
//!    host `web.get_hosts` lists is connected to; without that every `core.*` call fails.
//!
//! Both are checked before every call, and a call that still fails for a session reason is retried
//! once from a fresh login.
//!
//! There is no incremental sync, so [`DownloadClient::poll_maindata`] answers a full snapshot every
//! time.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::error::{DownloadError, Result};
use super::types::*;
use super::{full_snapshot, lowercased, matches_status, DownloadClient};

const CLIENT: &str = "Deluge";

/// Asked for on every listing: only what [`Torrent`] needs.
const UI_FIELDS: [&str; 11] = [
    "name",
    "state",
    "progress",
    "download_payload_rate",
    "upload_payload_rate",
    "total_size",
    "total_done",
    "eta",
    "save_path",
    "time_added",
    "label",
];

/// What an error has to mention for the session to be worth rebuilding. Matched against the whole
/// message, method name included, as the reference matches it.
const SESSION_ERRORS: [&str; 5] = ["not connected", "session", "login", "403", "401"];

// Numbers are read as `f64`: Deluge sends `time_added` with a fraction, and JavaScript does not
// tell the two apart.

#[derive(Debug, Default, Deserialize)]
struct RawTorrent {
    name: Option<String>,
    state: Option<String>,
    /// 0 to 100, unlike the other clients.
    progress: Option<f64>,
    download_payload_rate: Option<f64>,
    upload_payload_rate: Option<f64>,
    total_size: Option<f64>,
    total_done: Option<f64>,
    eta: Option<f64>,
    save_path: Option<String>,
    time_added: Option<f64>,
    /// Only present when the Label plugin is on.
    label: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawUi {
    torrents: Option<BTreeMap<String, RawTorrent>>,
    stats: Option<RawStats>,
}

#[derive(Debug, Default, Deserialize)]
struct RawStats {
    download_rate: Option<f64>,
    upload_rate: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct RawTotals {
    total_download: Option<f64>,
    total_upload: Option<f64>,
}

fn map_state(state: Option<&str>) -> TorrentState {
    match state {
        Some("Downloading") => TorrentState::Downloading,
        Some("Seeding") => TorrentState::Uploading,
        Some("Paused") => TorrentState::Paused,
        Some("Checking" | "Allocating" | "Moving") => TorrentState::Checking,
        Some("Queued") => TorrentState::Queued,
        Some("Error") => TorrentState::Error,
        _ => TorrentState::Unknown,
    }
}

fn normalise(hash: &str, raw: RawTorrent) -> Torrent {
    Torrent {
        hash: hash.to_lowercase(),
        name: raw.name.unwrap_or_default(),
        state: map_state(raw.state.as_deref()),
        progress: raw.progress.unwrap_or(0.0) / 100.0,
        dlspeed: raw.download_payload_rate.unwrap_or(0.0) as i64,
        upspeed: raw.upload_payload_rate.unwrap_or(0.0) as i64,
        size: raw.total_size.unwrap_or(0.0) as i64,
        downloaded: raw.total_done.unwrap_or(0.0) as i64,
        // 0 means unknown or finished here, so it is not a time left.
        eta: raw.eta.filter(|eta| *eta > 0.0).unwrap_or(-1.0) as i64,
        category: raw.label.unwrap_or_default(),
        save_path: raw.save_path.unwrap_or_default(),
        // Not reported; callers fall back to the save path and the name.
        content_path: String::new(),
        added_on: raw.time_added.unwrap_or(0.0) as i64,
    }
}

/// The `_session_id=VALUE` pair out of a `Set-Cookie` header, ready to be sent back.
fn session_cookie(set_cookie: &str) -> Option<String> {
    let start = set_cookie.find("_session_id=")?;
    let pair = set_cookie[start..].split(';').next()?;
    (pair.len() > "_session_id=".len()).then(|| pair.to_string())
}

pub struct DelugeClient {
    http: reqwest::Client,
    url: String,
    password: String,
    cookie: Mutex<Option<String>>,
}

impl DelugeClient {
    pub fn new(
        base_url: impl Into<String>,
        password: Option<String>,
        http: reqwest::Client,
    ) -> Self {
        let base_url = base_url.into();
        Self {
            http,
            url: format!("{}/json", base_url.strip_suffix('/').unwrap_or(&base_url)),
            password: password.unwrap_or_default(),
            cookie: Mutex::new(None),
        }
    }

    fn cookie(&self) -> Option<String> {
        self.cookie.lock().expect("cookie lock").clone()
    }

    fn set_cookie(&self, cookie: Option<String>) {
        *self.cookie.lock().expect("cookie lock") = cookie;
    }

    /// One JSON-RPC call, exactly as asked. It does not log in; [`Self::rpc`] does.
    async fn call(&self, method: &'static str, params: &Value) -> Result<Value> {
        let failed = |message: String| DownloadError::Rpc {
            client: CLIENT,
            method,
            message,
        };
        let mut request = self
            .http
            .post(&self.url)
            .json(&json!({ "method": method, "params": params, "id": 1 }));
        if let Some(cookie) = self.cookie() {
            request = request.header(COOKIE, cookie);
        }
        let response = request.send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(failed(status.as_u16().to_string()));
        }

        // Any response may rotate the session, not only the login's.
        let rotated = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(session_cookie);
        if rotated.is_some() {
            self.set_cookie(rotated);
        }

        let mut reply: Value = serde_json::from_str(&response.text().await?)
            .map_err(|err| DownloadError::Decode(err.to_string()))?;
        match reply.get("error") {
            None | Some(Value::Null) => {
                Ok(reply.get_mut("result").map(Value::take).unwrap_or_default())
            }
            // Deluge reports a failure as a 200 with this set.
            Some(error) => Err(failed(
                error["message"].as_str().unwrap_or("rpc error").to_string(),
            )),
        }
    }

    async fn call_bool(&self, method: &'static str, params: Value) -> Result<bool> {
        Ok(self.call(method, &params).await?.as_bool().unwrap_or(false))
    }

    /// Log in and attach to a daemon, doing only what is not already so.
    async fn ensure_session(&self) -> Result<()> {
        let signed_in = self.cookie().is_some()
            && self
                .call_bool("auth.check_session", json!([]))
                .await
                .unwrap_or(false);
        if !signed_in && !self.call_bool("auth.login", json!([self.password])).await? {
            return Err(DownloadError::Login("Deluge: invalid password".to_string()));
        }

        if !self.call_bool("web.connected", json!([])).await? {
            let hosts = self.call("web.get_hosts", &json!([])).await?;
            let Some(host) = hosts.get(0) else {
                return Err(DownloadError::Rpc {
                    client: CLIENT,
                    method: "web.get_hosts",
                    message: "no daemon hosts available".to_string(),
                });
            };
            // Each host is [id, address, port, status]; connecting takes the id.
            self.call("web.connect", &json!([host.get(0)])).await?;
        }
        Ok(())
    }

    /// One call on a working session, starting over once if the session dropped under it.
    async fn rpc<T: serde::de::DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<T> {
        self.ensure_session().await?;
        let result = match self.call(method, &params).await {
            Err(err) if err.rpc_mentions(&SESSION_ERRORS) => {
                self.set_cookie(None);
                self.ensure_session().await?;
                self.call(method, &params).await?
            }
            other => other?,
        };
        serde_json::from_value(result).map_err(|err| DownloadError::Decode(err.to_string()))
    }
}

#[async_trait]
impl DownloadClient for DelugeClient {
    /// Only the status is filtered on, and it is filtered here, as the reference does.
    async fn torrents(&self, filter: &TorrentFilter) -> Result<Vec<Torrent>> {
        let ui: RawUi = self.rpc("web.update_ui", json!([UI_FIELDS, {}])).await?;
        Ok(ui
            .torrents
            .unwrap_or_default()
            .into_iter()
            .map(|(hash, raw)| normalise(&hash, raw))
            .filter(|torrent| matches_status(torrent, filter.status))
            .collect())
    }

    /// The speeds have to be readable. Free space and the totals are 0 when they are not.
    async fn transfer_info(&self) -> Result<TransferInfo> {
        let ui: RawUi = self.rpc("web.update_ui", json!([[], {}])).await?;
        let stats = ui.stats.unwrap_or_default();
        let free: Option<f64> = self
            .rpc("core.get_free_space", json!([]))
            .await
            .unwrap_or_default();
        let totals: RawTotals = self
            .rpc(
                "core.get_session_status",
                json!([["total_download", "total_upload"]]),
            )
            .await
            .unwrap_or_default();
        Ok(TransferInfo {
            dl_speed: stats.download_rate.unwrap_or(0.0) as i64,
            up_speed: stats.upload_rate.unwrap_or(0.0) as i64,
            dl_total: totals.total_download.unwrap_or(0.0) as i64,
            up_total: totals.total_upload.unwrap_or(0.0) as i64,
            free_space: free.unwrap_or(0.0) as i64,
        })
    }

    async fn poll_maindata(&self, _rid: i64) -> Result<MaindataResult> {
        let torrents = self.torrents(&TorrentFilter::default()).await?;
        Ok(full_snapshot(torrents, self.transfer_info().await?))
    }

    /// `category` and `tags` are not sent: labels belong to a plugin that may not be there.
    async fn add_torrent(&self, payload: &AddTorrentPayload) -> Result<()> {
        let Some(uri) = payload.urls.as_deref().filter(|uri| !uri.is_empty()) else {
            return Ok(());
        };
        let mut options = Map::new();
        if let Some(save_path) = &payload.save_path {
            options.insert("download_location".to_string(), json!(save_path));
        }
        if let Some(paused) = payload.paused {
            options.insert("add_paused".to_string(), json!(paused));
        }
        let method = if uri.starts_with("magnet:") {
            "core.add_torrent_magnet"
        } else {
            "core.add_torrent_url"
        };
        match self.rpc::<Value>(method, json!([uri, options])).await {
            // "Torrent already in session": the same no-op the UMT client makes of a 409.
            Err(err) if err.rpc_mentions(&["already"]) => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// Deluge removes one torrent at a time. A failure is logged and the rest still go, so this
    /// never returns an error.
    async fn delete_torrents(&self, hashes: &[String], delete_files: bool) -> Result<()> {
        for hash in hashes {
            if let Err(err) = self
                .rpc::<Value>(
                    "core.remove_torrent",
                    json!([hash.to_lowercase(), delete_files]),
                )
                .await
            {
                tracing::warn!(hash = %hash, error = %err, "Deluge could not remove a torrent");
            }
        }
        Ok(())
    }

    /// The reference moves content only through UMT; see [`super::ConfiguredClient`].
    async fn set_location(&self, _hashes: &[String], _location: &str) -> Result<()> {
        Err(DownloadError::Unsupported {
            client: CLIENT,
            operation: "moving a torrent",
        })
    }

    async fn pause_torrents(&self, hashes: &[String]) -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        self.rpc::<Value>("core.pause_torrent", json!([lowercased(hashes)]))
            .await?;
        Ok(())
    }

    async fn resume_torrents(&self, hashes: &[String]) -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        self.rpc::<Value>("core.resume_torrent", json!([lowercased(hashes)]))
            .await?;
        Ok(())
    }
}
