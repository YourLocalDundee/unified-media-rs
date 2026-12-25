//! OpenSubtitles v3 REST client.
//!
//! Phase 3.4. Ported from `app/src/lib/subtitle/opensubtitles.ts`.
//!
//! **The auth model is the part worth reading before changing anything.** Every request carries a
//! static `Api-Key` header. Downloads additionally carry a bearer token from `POST /login`, and
//! that is not a nicety: without it the account draws on an anonymous bucket of roughly 100
//! downloads a day, and with it on the user's real quota, which is 1000 for VIP. So a client that
//! "works" without credentials quietly runs at a tenth of the ceiling and then starts failing in
//! the evening. The token is a JWT good for about 24 hours and the login response may redirect
//! later requests to a different host, which is why the cached auth state carries a base URL rather
//! than this using a constant everywhere.
//!
//! **Only downloading spends quota.** Searching is free, and `GET /infos/user` reports the live
//! allowance without costing anything, which makes it the honest place to read quota from rather
//! than tracking it locally.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::warn;

const DEFAULT_HOST: &str = "api.opensubtitles.com";
const USER_AGENT: &str = "unified-frontend/1.0";

/// The documented VIP daily ceiling. The live figure comes from `/infos/user`; this only sets
/// where the low-quota warning fires, so the two cannot drift apart.
const VIP_DAILY_DOWNLOAD_CEILING: u32 = 1000;

/// Warn once the remaining allowance drops below 2% of the ceiling.
const LOW_QUOTA_WARN_THRESHOLD: u32 = VIP_DAILY_DOWNLOAD_CEILING / 50;

/// Re-login this far before the ~24h JWT expiry, so a token cannot die mid-request.
const TOKEN_TTL: Duration = Duration::from_secs(23 * 60 * 60);

/// How many candidates a search returns.
///
/// The player's picker lists these and the auto-picker scores them; beyond the top ten by download
/// count there is nothing a human or the scorer would choose.
const MAX_RESULTS: usize = 10;

pub type Result<T> = std::result::Result<T, OpenSubtitlesError>;

#[derive(Debug, Error)]
pub enum OpenSubtitlesError {
    #[error("OpenSubtitles {status}: {path}{}", if .body.is_empty() { String::new() } else { format!(" — {}", .body) })]
    Http {
        status: u16,
        path: String,
        body: String,
    },

    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("could not decode the response: {0}")]
    Decode(String),

    #[error("OPENSUBTITLES_API_KEY is not set")]
    MissingApiKey,
}

impl OpenSubtitlesError {
    /// The day's downloads are used up: `/download` answers 406 until the allowance resets.
    pub fn is_quota_spent(&self) -> bool {
        matches!(self, Self::Http { status: 406, path, .. } if path == "/download")
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// One file inside a subtitle entry. `file_id` is what `POST /download` takes.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct SubtitleFile {
    pub file_id: Option<i64>,
    #[serde(default)]
    pub file_name: Option<String>,
}

/// What the search returns about a subtitle.
///
/// Almost everything is optional because the v3 search response omits fields freely. `format` in
/// particular is undefined on essentially every result — see [`OpenSubtitlesClient::search`].
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
pub struct SubtitleAttributes {
    #[serde(default)]
    pub subtitle_id: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub download_count: f64,
    #[serde(default)]
    pub hearing_impaired: bool,
    #[serde(default)]
    pub from_trusted: bool,
    #[serde(default)]
    pub foreign_parts_only: bool,
    #[serde(default)]
    pub ai_translated: bool,
    #[serde(default)]
    pub machine_translated: bool,
    #[serde(default)]
    pub release: Option<String>,
    #[serde(default)]
    pub upload_date: Option<String>,
    /// `srt`, `ass` and so on, when the API says.
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub uploader: Option<Uploader>,
    #[serde(default)]
    pub files: Vec<SubtitleFile>,
}

/// Who put a subtitle up.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
pub struct Uploader {
    #[serde(default)]
    pub name: Option<String>,
}

/// One search result.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
pub struct Subtitle {
    #[serde(default)]
    pub id: String,
    pub attributes: SubtitleAttributes,
}

impl Subtitle {
    /// The id `POST /download` takes, when this entry has a file at all.
    pub fn file_id(&self) -> Option<i64> {
        self.attributes.files.first().and_then(|f| f.file_id)
    }
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    data: Vec<Subtitle>,
}

/// The answer to `POST /download`: a link, and what it cost.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct DownloadLink {
    pub link: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub requests: u32,
    /// Downloads left today. The allowance resets at midnight UTC.
    #[serde(default)]
    pub remaining: i64,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub reset_time: Option<String>,
    #[serde(default)]
    pub reset_time_utc: Option<String>,
}

/// The live quota for the logged-in account.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
pub struct UserInfo {
    #[serde(default)]
    pub allowed_downloads: u32,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub user_id: i64,
    #[serde(default)]
    pub vip: bool,
    #[serde(default)]
    pub downloads_count: u32,
    #[serde(default)]
    pub remaining_downloads: i64,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UserInfoResponse {
    data: UserInfo,
}

#[derive(Debug, Deserialize)]
struct LoginResponse {
    token: String,
    /// VIP accounts may be routed to a dedicated host.
    #[serde(default)]
    base_url: Option<String>,
}

// ---------------------------------------------------------------------------
// Search parameters
// ---------------------------------------------------------------------------

/// What kind of thing subtitles are wanted for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Movie,
    Episode,
}

impl MediaType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Episode => "episode",
        }
    }
}

/// Whether hearing-impaired subtitles are wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HearingImpaired {
    Include,
    Exclude,
    Only,
}

impl HearingImpaired {
    fn as_str(self) -> &'static str {
        match self {
            Self::Include => "include",
            Self::Exclude => "exclude",
            Self::Only => "only",
        }
    }
}

/// A subtitle search.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchParams {
    /// The IMDB id, with or without its `tt` prefix — it is normalised on the way out.
    pub imdb_id: Option<String>,
    /// For an episode, the **series** IMDB id. Combined with season and episode this finds far
    /// more than a per-episode id does, because per-episode ids are usually absent.
    pub parent_imdb_id: Option<String>,
    /// A film's TMDB id, or an episode's **own**. A show's goes in `parent_tmdb_id`.
    pub tmdb_id: Option<i64>,
    /// For an episode, the **series** TMDB id.
    pub parent_tmdb_id: Option<i64>,
    /// Title, as the fallback when no id is known.
    pub query: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    /// Comma-separated, e.g. `en,es`.
    pub languages: String,
    pub media_type: MediaType,
    pub hearing_impaired: Option<HearingImpaired>,
}

impl SearchParams {
    /// A movie search by IMDB id.
    pub fn movie(imdb_id: impl Into<String>, languages: impl Into<String>) -> Self {
        Self {
            imdb_id: Some(imdb_id.into()),
            parent_imdb_id: None,
            tmdb_id: None,
            parent_tmdb_id: None,
            query: None,
            season_number: None,
            episode_number: None,
            languages: languages.into(),
            media_type: MediaType::Movie,
            hearing_impaired: None,
        }
    }

    /// An episode search by the series IMDB id plus its numbering.
    pub fn episode(
        series_imdb_id: impl Into<String>,
        season: i64,
        episode: i64,
        languages: impl Into<String>,
    ) -> Self {
        Self {
            imdb_id: None,
            parent_imdb_id: Some(series_imdb_id.into()),
            tmdb_id: None,
            parent_tmdb_id: None,
            query: None,
            season_number: Some(season),
            episode_number: Some(episode),
            languages: languages.into(),
            media_type: MediaType::Episode,
            hearing_impaired: None,
        }
    }

    fn to_query(&self) -> Vec<(String, String)> {
        let mut q: Vec<(String, String)> = Vec::new();
        let mut push = |k: &str, v: String| q.push((k.to_string(), v));

        if let Some(id) = &self.imdb_id {
            push("imdb_id", strip_imdb(id));
        }
        if let Some(id) = &self.parent_imdb_id {
            push("parent_imdb_id", strip_imdb(id));
        }
        if let Some(n) = self.season_number {
            push("season_number", n.to_string());
        }
        if let Some(n) = self.episode_number {
            push("episode_number", n.to_string());
        }
        if let Some(id) = self.tmdb_id {
            push("tmdb_id", id.to_string());
        }
        if let Some(id) = self.parent_tmdb_id {
            push("parent_tmdb_id", id.to_string());
        }
        if let Some(query) = &self.query {
            push("query", query.clone());
        }
        push("languages", self.languages.clone());
        push("type", self.media_type.as_str().to_string());
        if let Some(hi) = self.hearing_impaired {
            push("hearing_impaired", hi.as_str().to_string());
        }
        push("order_by", "download_count".into());
        push("order_direction", "desc".into());
        q
    }
}

/// Reduce an IMDB id to the bare number OpenSubtitles wants.
///
/// The API rejects the `tt` prefix and leading zeros. An id that is nothing but a prefix and zeros
/// becomes `"0"` rather than an empty parameter, which is what the old app's `|| '0'` did — an
/// empty `imdb_id` is a different search, not a narrower one.
pub fn strip_imdb(id: &str) -> String {
    let without_prefix = id.strip_prefix("tt").unwrap_or(id);
    let trimmed = without_prefix.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// Where the credentials come from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub api_key: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    /// Overridable so tests can point at a mock. Production leaves it unset.
    pub host: Option<String>,
}

impl Config {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Self {
            api_key: var("OPENSUBTITLES_API_KEY"),
            username: var("OPENSUBTITLES_USERNAME"),
            password: var("OPENSUBTITLES_PASSWORD"),
            host: var("OPENSUBTITLES_HOST"),
        }
    }

    fn credentials(&self) -> Option<(&str, &str)> {
        match (&self.username, &self.password) {
            (Some(u), Some(p)) => Some((u.as_str(), p.as_str())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct AuthState {
    token: String,
    /// The full base including `/api/v1`, which the login response may redirect.
    api_base: String,
    fetched_at: Instant,
}

/// A client for the OpenSubtitles v3 API.
#[derive(Debug)]
pub struct OpenSubtitlesClient {
    http: reqwest::Client,
    config: Config,
    /// Held across the login round-trip, so concurrent callers wait for one login rather than
    /// each starting their own. The same shape as the old app's in-flight promise.
    auth: Mutex<Option<AuthState>>,
}

impl OpenSubtitlesClient {
    pub fn new(http: reqwest::Client, config: Config) -> Self {
        Self {
            http,
            config,
            auth: Mutex::new(None),
        }
    }

    /// Whether credentials are configured. Without them everything still works, on a tenth of the
    /// quota.
    pub fn has_credentials(&self) -> bool {
        self.config.credentials().is_some()
    }

    fn host(&self) -> &str {
        self.config.host.as_deref().unwrap_or(DEFAULT_HOST)
    }

    fn default_base(&self) -> String {
        api_base_from_host(self.host())
    }

    fn api_key(&self) -> Result<&str> {
        self.config
            .api_key
            .as_deref()
            .ok_or(OpenSubtitlesError::MissingApiKey)
    }

    fn request(
        &self,
        method: reqwest::Method,
        url: &str,
        token: Option<&str>,
    ) -> Result<reqwest::RequestBuilder> {
        let mut req = self
            .http
            .request(method, url)
            .header("Api-Key", self.api_key()?)
            .header("Content-Type", "application/json")
            .header("User-Agent", USER_AGENT);
        if let Some(token) = token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        Ok(req)
    }

    /// A valid auth state, logging in or reusing the cached token.
    ///
    /// `None` means no credentials are configured, and callers then fall back to the anonymous
    /// bucket rather than failing.
    async fn ensure_auth(&self, force_refresh: bool) -> Result<Option<AuthState>> {
        let Some((username, password)) = self.config.credentials() else {
            return Ok(None);
        };

        let mut guard = self.auth.lock().await;
        if !force_refresh {
            if let Some(state) = guard.as_ref() {
                if state.fetched_at.elapsed() < TOKEN_TTL {
                    return Ok(Some(state.clone()));
                }
            }
        }

        let url = format!("{}/login", self.default_base());
        let response = self
            .request(reqwest::Method::POST, &url, None)?
            .json(&serde_json::json!({ "username": username, "password": password }))
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            *guard = None;
            return Err(OpenSubtitlesError::Http {
                status: status.as_u16(),
                path: "/login".into(),
                body: response.text().await.unwrap_or_default(),
            });
        }

        let login: LoginResponse = response
            .json()
            .await
            .map_err(|err| OpenSubtitlesError::Decode(err.to_string()))?;

        let state = AuthState {
            token: login.token,
            api_base: match login.base_url.as_deref() {
                Some(host) if !host.is_empty() => api_base_from_host(host),
                _ => self.default_base(),
            },
            fetched_at: Instant::now(),
        };
        *guard = Some(state.clone());
        Ok(Some(state))
    }

    /// Search for subtitles. Free — this spends no quota.
    ///
    /// Results are capped at ten and anything with no downloadable file is dropped.
    ///
    /// **Nothing filters on `attributes.format`.** The v3 search response leaves it undefined for
    /// essentially every result, so filtering on it returned zero candidates every time and made
    /// the whole feature look dead. The format is normalised at download time by asking for
    /// `sub_format: srt`, and the written file is checked, so keeping every result here is safe.
    pub async fn search(&self, params: &SearchParams) -> Result<Vec<Subtitle>> {
        let url = format!("{}/subtitles", self.default_base());
        let response = self
            .request(reqwest::Method::GET, &url, None)?
            .query(&params.to_query())
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            return Err(OpenSubtitlesError::Http {
                status: status.as_u16(),
                path: "/subtitles".into(),
                body: response.text().await.unwrap_or_default(),
            });
        }

        let body: SearchResponse = response
            .json()
            .await
            .map_err(|err| OpenSubtitlesError::Decode(err.to_string()))?;

        Ok(body
            .data
            .into_iter()
            .filter(|s| s.file_id().is_some())
            .take(MAX_RESULTS)
            .collect())
    }

    /// Ask for a download link. **This spends quota.**
    ///
    /// `sub_format: srt` normalises every source format, so the downloader only ever has SubRip to
    /// deal with and the conversion downstream stays one code path.
    ///
    /// A 401 on an authenticated request means the cached token expired, so it logs in again and
    /// retries once. Retrying more than once would mean the credentials are wrong, and hammering
    /// `/login` with wrong credentials is how an account gets rate-limited.
    pub async fn download_link(&self, file_id: i64) -> Result<DownloadLink> {
        let auth = self.ensure_auth(false).await?;
        if auth.is_none() {
            warn!(
                "no OpenSubtitles credentials configured; downloading from the anonymous bucket \
                 (~100/day) instead of the account quota (VIP 1000/day)"
            );
        }

        let mut response = self.send_download(auth.as_ref(), file_id).await?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && auth.is_some() {
            if let Some(fresh) = self.ensure_auth(true).await? {
                response = self.send_download(Some(&fresh), file_id).await?;
            }
        }

        let status = response.status();
        if !status.is_success() {
            return Err(OpenSubtitlesError::Http {
                status: status.as_u16(),
                path: "/download".into(),
                body: response.text().await.unwrap_or_default(),
            });
        }

        let link: DownloadLink = response
            .json()
            .await
            .map_err(|err| OpenSubtitlesError::Decode(err.to_string()))?;

        if link.remaining <= 0 {
            warn!("OpenSubtitles daily download limit reached");
        } else if link.remaining < i64::from(LOW_QUOTA_WARN_THRESHOLD) {
            warn!(
                remaining = link.remaining,
                ceiling = VIP_DAILY_DOWNLOAD_CEILING,
                "OpenSubtitles daily quota is nearly spent"
            );
        }
        Ok(link)
    }

    async fn send_download(
        &self,
        auth: Option<&AuthState>,
        file_id: i64,
    ) -> Result<reqwest::Response> {
        let base = auth
            .map(|a| a.api_base.clone())
            .unwrap_or_else(|| self.default_base());
        Ok(self
            .request(
                reqwest::Method::POST,
                &format!("{base}/download"),
                auth.map(|a| a.token.as_str()),
            )?
            .json(&serde_json::json!({ "file_id": file_id, "sub_format": "srt" }))
            .send()
            .await?)
    }

    /// The live quota for the logged-in account. Costs nothing.
    ///
    /// `None` when there is nothing to ask about — no API key, or no credentials to log in with.
    /// That is the honest place to read quota from: tracking it locally drifts the moment anything
    /// else on the account downloads.
    pub async fn user_info(&self) -> Result<Option<UserInfo>> {
        if self.config.api_key.is_none() {
            return Ok(None);
        }
        let Some(auth) = self.ensure_auth(false).await? else {
            return Ok(None);
        };

        let mut response = self.send_user_info(&auth).await?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            let Some(fresh) = self.ensure_auth(true).await? else {
                return Ok(None);
            };
            response = self.send_user_info(&fresh).await?;
        }

        let status = response.status();
        if !status.is_success() {
            return Err(OpenSubtitlesError::Http {
                status: status.as_u16(),
                path: "/infos/user".into(),
                body: response.text().await.unwrap_or_default(),
            });
        }

        let body: UserInfoResponse = response
            .json()
            .await
            .map_err(|err| OpenSubtitlesError::Decode(err.to_string()))?;
        Ok(Some(body.data))
    }

    async fn send_user_info(&self, auth: &AuthState) -> Result<reqwest::Response> {
        Ok(self
            .request(
                reqwest::Method::GET,
                &format!("{}/infos/user", auth.api_base),
                Some(&auth.token),
            )?
            .send()
            .await?)
    }
}

/// Normalise a host, with or without a scheme or trailing slashes, into an API base.
fn api_base_from_host(host: &str) -> String {
    let clean = host
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let clean = if clean.is_empty() {
        DEFAULT_HOST
    } else {
        clean
    };
    // http for a mock on loopback, https for anything real. Tests would otherwise need TLS.
    let scheme = if clean.starts_with("127.0.0.1") || clean.starts_with("localhost") {
        "http"
    } else {
        "https"
    };
    format!("{scheme}://{clean}/api/v1")
}

/// Pick the subtitle to download.
///
/// A trusted uploader dominates (+100), matching the hearing-impaired preference is secondary
/// (+10), and download count is a 0–9 tiebreaker. The scale is what stops a prolific but poor
/// uploader beating a trusted one with fewer downloads: download count can never outweigh trust,
/// only break a tie between equals.
pub fn pick_best(results: &[Subtitle], want_hi: bool) -> Option<&Subtitle> {
    let score = |sub: &Subtitle| {
        let attrs = &sub.attributes;
        let mut score = 0.0_f64;
        if attrs.from_trusted {
            score += 100.0;
        }
        if attrs.hearing_impaired == want_hi {
            score += 10.0;
        }
        score += (attrs.download_count / 1_000_000.0).min(9.0);
        score
    };

    results
        .iter()
        .enumerate()
        // max_by_key on the last of equals would flip ties; comparing this way keeps the first,
        // which is the API's own download-count order.
        .max_by(|(ai, a), (bi, b)| {
            score(a)
                .partial_cmp(&score(b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(bi.cmp(ai))
        })
        .map(|(_, sub)| sub)
}
