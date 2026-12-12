//! The UMT download client — a qBittorrent-compatible HTTP API.
//!
//! Auth is cookie-based; there are no API keys. A session ID is obtained by POSTing credentials and
//! then sent as a `Cookie` header on every request. On a 403 the session is cleared and login is
//! retried exactly once, because a 403 here almost always means the SID expired rather than that
//! the credentials are wrong.
//!
//! Two version differences are handled rather than assumed away: v5 names the session cookie
//! `QBT_SID_<port>` where v4 used `SID`, and v5 renamed the pause/resume endpoints and the paused
//! flag. Both spellings are accepted or sent.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::error::{DownloadError, Result};
use super::types::*;
use super::{DownloadClient, TorrentDetail};

/// How long a session is reused before re-authenticating. The server's own timeout is longer; this
/// is deliberately short of it so a request is never sent with a SID that expires mid-flight.
const SESSION_TTL: Duration = Duration::from_secs(25 * 60);

// ── raw wire shapes ───────────────────────────────────────────────────────────
//
// Deliberately loose: only the fields the app reads are declared, so a server that adds or drops
// anything else keeps working.

#[derive(Debug, Default, Deserialize)]
struct RawTorrent {
    hash: Option<String>,
    name: Option<String>,
    state: Option<String>,
    progress: Option<f64>,
    dlspeed: Option<i64>,
    upspeed: Option<i64>,
    size: Option<i64>,
    downloaded: Option<i64>,
    eta: Option<i64>,
    category: Option<String>,
    save_path: Option<String>,
    added_on: Option<i64>,
    num_seeds: Option<i64>,
    num_leechs: Option<i64>,
    num_complete: Option<i64>,
    content_path: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawServerState {
    dl_info_speed: Option<i64>,
    /// qBittorrent uses the `up_` prefix, not `ul_`. Both are read, `up_` preferred, so neither a
    /// legacy nor a future spelling can silently zero the upload figures.
    up_info_speed: Option<i64>,
    ul_info_speed: Option<i64>,
    dl_info_data: Option<i64>,
    up_info_data: Option<i64>,
    ul_info_data: Option<i64>,
    free_space_on_disk: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct RawMainData {
    #[serde(default)]
    rid: i64,
    #[serde(default)]
    full_update: bool,
    torrents: Option<HashMap<String, RawTorrent>>,
    torrents_removed: Option<Vec<String>>,
    server_state: Option<RawServerState>,
}

// ── normalisation ─────────────────────────────────────────────────────────────

/// Map a raw state string onto the shared enum. An unrecognised state is [`TorrentState::Unknown`]
/// rather than an error: a new client version inventing a state must not break a listing.
fn map_state(raw: &str) -> TorrentState {
    match raw {
        "downloading" | "forcedDL" | "metaDL" | "forcedMetaDL" => TorrentState::Downloading,
        "uploading" | "forcedUP" => TorrentState::Uploading,
        "pausedDL" | "pausedUP" => TorrentState::Paused,
        "stoppedDL" | "stoppedUP" => TorrentState::Stopped,
        "checkingDL" | "checkingUP" | "checkingResumeData" => TorrentState::Checking,
        "queuedDL" | "queuedUP" => TorrentState::Queued,
        "stalledDL" | "stalledUP" => TorrentState::Stalled,
        "error" | "missingFiles" => TorrentState::Error,
        _ => TorrentState::Unknown,
    }
}

fn normalise_torrent(raw: RawTorrent) -> Torrent {
    Torrent {
        hash: raw.hash.unwrap_or_default(),
        name: raw.name.unwrap_or_default(),
        state: map_state(raw.state.as_deref().unwrap_or_default()),
        progress: raw.progress.unwrap_or(0.0),
        dlspeed: raw.dlspeed.unwrap_or(0),
        upspeed: raw.upspeed.unwrap_or(0),
        size: raw.size.unwrap_or(0),
        downloaded: raw.downloaded.unwrap_or(0),
        eta: raw.eta.unwrap_or(-1),
        category: raw.category.unwrap_or_default(),
        save_path: raw.save_path.unwrap_or_default(),
        content_path: raw.content_path.unwrap_or_default(),
        added_on: raw.added_on.unwrap_or(0),
    }
}

/// Keep a raw listing raw. The only work here is filling in what the server left out, because the
/// point of this shape is that nothing is collapsed.
fn detailed_torrent(raw: RawTorrent) -> DetailedTorrent {
    DetailedTorrent {
        hash: raw.hash.unwrap_or_default(),
        name: raw.name.unwrap_or_default(),
        state: raw.state.unwrap_or_default(),
        added_on: raw.added_on.unwrap_or(0),
        num_seeds: raw.num_seeds.unwrap_or(0),
        num_leechs: raw.num_leechs.unwrap_or(0),
        num_complete: raw.num_complete.unwrap_or(0),
        progress: raw.progress.unwrap_or(0.0),
        dlspeed: raw.dlspeed.unwrap_or(0),
        eta: raw.eta.unwrap_or(0),
        size: raw.size.unwrap_or(0),
        save_path: raw.save_path.unwrap_or_default(),
        content_path: raw.content_path.unwrap_or_default(),
    }
}

/// Carry across only the fields the delta actually contained. A field the server omitted stays
/// `None` so the caller merges rather than overwrites.
fn normalise_delta(raw: RawTorrent) -> TorrentDelta {
    TorrentDelta {
        state: raw.state.as_deref().map(map_state),
        hash: raw.hash,
        name: raw.name,
        progress: raw.progress,
        dlspeed: raw.dlspeed,
        upspeed: raw.upspeed,
        size: raw.size,
        downloaded: raw.downloaded,
        eta: raw.eta,
        category: raw.category,
        save_path: raw.save_path,
        added_on: raw.added_on,
    }
}

fn normalise_server_state(raw: Option<RawServerState>) -> TransferDelta {
    let Some(raw) = raw else {
        return TransferDelta::default();
    };
    TransferDelta {
        dl_speed: raw.dl_info_speed,
        up_speed: raw.up_info_speed.or(raw.ul_info_speed),
        dl_total: raw.dl_info_data,
        up_total: raw.up_info_data.or(raw.ul_info_data),
        free_space: raw.free_space_on_disk,
    }
}

/// Pull the session cookie out of a `Set-Cookie` header.
///
/// The whole `NAME=VALUE` pair is kept, not just the value, because it is passed straight back as
/// the `Cookie` header and the name differs between versions.
fn session_cookie(set_cookie: &str) -> Option<String> {
    set_cookie.split(';').find_map(|part| {
        let candidate = part.trim();
        let (name, value) = candidate.split_once('=')?;
        let versioned = name.starts_with("QBT_SID_")
            && name["QBT_SID_".len()..].chars().all(|c| c.is_ascii_digit())
            && name.len() > "QBT_SID_".len();
        if (versioned || name == "SID") && !value.is_empty() {
            Some(candidate.to_string())
        } else {
            None
        }
    })
}

struct Session {
    cookie: String,
    obtained: Instant,
}

pub struct UmtClient {
    http: reqwest::Client,
    base_url: String,
    username: String,
    password: String,
    session: Mutex<Option<Session>>,
}

impl UmtClient {
    pub fn new(
        base_url: impl Into<String>,
        username: Option<String>,
        password: Option<String>,
        http: reqwest::Client,
    ) -> Self {
        Self {
            http,
            // Trailing slash removed so every path can start with one without doubling it.
            base_url: base_url.into().trim_end_matches('/').to_string(),
            username: username.unwrap_or_else(|| "admin".to_string()),
            password: password.unwrap_or_default(),
            session: Mutex::new(None),
        }
    }

    async fn login(&self) -> Result<String> {
        let response = self
            .http
            .post(format!("{}/api/v2/auth/login", self.base_url))
            .form(&[
                ("username", self.username.as_str()),
                ("password", self.password.as_str()),
            ])
            .send()
            .await?;

        let status = response.status();
        let set_cookie = response
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect::<Vec<_>>()
            .join("; ");

        if !status.is_success() {
            return Err(DownloadError::Login(format!("HTTP {}", status.as_u16())));
        }

        // Wrong credentials come back as a 200 with the body "Fails.", not as a 4xx.
        let body = response.text().await?;
        if body.trim() == "Fails." {
            return Err(DownloadError::Login("invalid credentials".to_string()));
        }

        session_cookie(&set_cookie)
            .ok_or_else(|| DownloadError::Login("no session cookie in the response".to_string()))
    }

    /// The cached session, logging in if there is none or it has aged out.
    async fn session(&self) -> Result<String> {
        let mut guard = self.session.lock().await;
        if let Some(session) = guard.as_ref() {
            if session.obtained.elapsed() < SESSION_TTL {
                return Ok(session.cookie.clone());
            }
        }
        let cookie = self.login().await?;
        *guard = Some(Session {
            cookie: cookie.clone(),
            obtained: Instant::now(),
        });
        Ok(cookie)
    }

    async fn clear_session(&self) {
        *self.session.lock().await = None;
    }

    async fn send(
        &self,
        method: &'static str,
        path: &str,
        form: Option<&[(String, String)]>,
        cookie: &str,
    ) -> Result<reqwest::Response> {
        let url = format!("{}{path}", self.base_url);
        let request = if method == "POST" {
            let request = self.http.post(url).header(reqwest::header::COOKIE, cookie);
            match form {
                Some(fields) => request.form(fields),
                None => request,
            }
        } else {
            self.http.get(url).header(reqwest::header::COOKIE, cookie)
        };
        Ok(request.send().await?)
    }

    /// One API call, re-authenticating once on a 403.
    async fn api(
        &self,
        method: &'static str,
        path: &str,
        form: Option<Vec<(String, String)>>,
    ) -> Result<String> {
        let cookie = self.session().await?;
        let response = self.send(method, path, form.as_deref(), &cookie).await?;

        if response.status() != reqwest::StatusCode::FORBIDDEN {
            let status = response.status();
            if !status.is_success() {
                return Err(DownloadError::Http {
                    method,
                    path: path.to_string(),
                    status: status.as_u16(),
                });
            }
            return Ok(response.text().await?);
        }

        // A 403 means the session expired. Get a new one and try once more.
        self.clear_session().await;
        let cookie = self.session().await?;
        let retry = self.send(method, path, form.as_deref(), &cookie).await?;
        let status = retry.status();
        if !status.is_success() {
            // A7-11: a freshly issued session was rejected too. Drop it, so the next call
            // authenticates cleanly instead of reusing a known-bad session and re-logging in on
            // every single request — a login storm against the client.
            self.clear_session().await;
            return Err(DownloadError::Http {
                method,
                path: path.to_string(),
                status: status.as_u16(),
            });
        }
        Ok(retry.text().await?)
    }

    fn decode<T: serde::de::DeserializeOwned>(body: &str) -> Result<T> {
        serde_json::from_str(body).map_err(|e| DownloadError::Decode(e.to_string()))
    }
}

#[async_trait]
impl DownloadClient for UmtClient {
    async fn torrents(&self, filter: &TorrentFilter) -> Result<Vec<Torrent>> {
        let body = self
            .api(
                "GET",
                &format!("/api/v2/torrents/info?filter={}", filter.status.as_str()),
                None,
            )
            .await?;
        let raw: Vec<RawTorrent> = Self::decode(&body)?;
        Ok(raw.into_iter().map(normalise_torrent).collect())
    }

    async fn transfer_info(&self) -> Result<TransferInfo> {
        let body = self.api("GET", "/api/v2/transfer/info", None).await?;
        let raw: RawServerState = Self::decode(&body)?;
        Ok(TransferInfo {
            dl_speed: raw.dl_info_speed.unwrap_or(0),
            up_speed: raw.up_info_speed.or(raw.ul_info_speed).unwrap_or(0),
            dl_total: raw.dl_info_data.unwrap_or(0),
            up_total: raw.up_info_data.or(raw.ul_info_data).unwrap_or(0),
            free_space: raw.free_space_on_disk.unwrap_or(0),
        })
    }

    async fn poll_maindata(&self, rid: i64) -> Result<MaindataResult> {
        let body = self
            .api("GET", &format!("/api/v2/sync/maindata?rid={rid}"), None)
            .await?;
        let raw: RawMainData = Self::decode(&body)?;
        Ok(MaindataResult {
            torrents: raw
                .torrents
                .unwrap_or_default()
                .into_iter()
                .map(|(hash, delta)| (hash, normalise_delta(delta)))
                .collect(),
            removed: raw.torrents_removed.unwrap_or_default(),
            server_state: normalise_server_state(raw.server_state),
            is_full_update: raw.full_update,
            rid: raw.rid,
        })
    }

    async fn add_torrent(&self, payload: &AddTorrentPayload) -> Result<()> {
        let mut form: Vec<(String, String)> = Vec::new();
        let mut push = |key: &str, value: &Option<String>| {
            if let Some(value) = value {
                form.push((key.to_string(), value.clone()));
            }
        };
        push("urls", &payload.urls);
        push("savepath", &payload.save_path);
        push("category", &payload.category);
        push("tags", &payload.tags);
        if let Some(paused) = payload.paused {
            // v5 renamed the flag to `stopped`; both are sent so either version honours it.
            form.push(("stopped".to_string(), paused.to_string()));
            form.push(("paused".to_string(), paused.to_string()));
        }

        match self.api("POST", "/api/v2/torrents/add", Some(form)).await {
            Ok(_) => Ok(()),
            // 409 means the torrent is already in the client. That happens whenever several
            // per-episode items resolve to the same range pack: the first add wins and the rest
            // conflict. The content is downloading either way, so it is a no-op grab rather than a
            // failure to retry forever.
            Err(DownloadError::Http { status: 409, .. }) => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn delete_torrents(&self, hashes: &[String], delete_files: bool) -> Result<()> {
        self.api(
            "POST",
            "/api/v2/torrents/delete",
            Some(vec![
                ("hashes".to_string(), hashes.join("|")),
                ("deleteFiles".to_string(), delete_files.to_string()),
            ]),
        )
        .await?;
        Ok(())
    }

    async fn set_location(&self, hashes: &[String], location: &str) -> Result<()> {
        self.api(
            "POST",
            "/api/v2/torrents/setLocation",
            Some(vec![
                ("hashes".to_string(), hashes.join("|")),
                ("location".to_string(), location.to_string()),
            ]),
        )
        .await?;
        Ok(())
    }

    async fn pause_torrents(&self, hashes: &[String]) -> Result<()> {
        // v5 calls the pause endpoint `stop`.
        self.api(
            "POST",
            "/api/v2/torrents/stop",
            Some(vec![("hashes".to_string(), hashes.join("|"))]),
        )
        .await?;
        Ok(())
    }

    async fn resume_torrents(&self, hashes: &[String]) -> Result<()> {
        // v5 calls the resume endpoint `start`.
        self.api(
            "POST",
            "/api/v2/torrents/start",
            Some(vec![("hashes".to_string(), hashes.join("|"))]),
        )
        .await?;
        Ok(())
    }
}

#[async_trait]
impl TorrentDetail for UmtClient {
    async fn queue_last(&self, hashes: &[String]) -> Result<()> {
        self.api(
            "POST",
            "/api/v2/torrents/bottomPrio",
            Some(vec![("hashes".to_string(), hashes.join("|"))]),
        )
        .await?;
        Ok(())
    }

    async fn detailed_torrents(&self) -> Result<Vec<DetailedTorrent>> {
        // No `filter=` on purpose: the reaper needs the whole list, including the states a
        // filtered listing would drop.
        let body = self.api("GET", "/api/v2/torrents/info", None).await?;
        let raw: Vec<RawTorrent> = Self::decode(&body)?;
        Ok(raw.into_iter().map(detailed_torrent).collect())
    }
}
