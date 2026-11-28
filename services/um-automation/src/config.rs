//! What the service reads from its environment and from the database at startup.
//!
//! Two sources, deliberately different in kind. The *environment* holds what a deployment decides —
//! where the database is, which download client to talk to, where the library is mounted. The
//! *settings table* holds what an operator changes from the admin page without a redeploy, which is
//! why the thresholds and the notification channels are read there, and read fresh each time rather
//! than captured here.
//!
//! Anything missing that a job needs makes that job unregisterable rather than fatal: a deployment
//! with no TMDB token should still reap stalled torrents.

use std::time::Duration;

use um_clients::download::UmtClient;
use um_clients::indexer::IndexerService;
use um_clients::notify::{Notifier, NotifyChannels};
use um_clients::tmdb::TmdbClient;
use um_clients::trakt::TraktClient;
use um_db::{queries, SqlitePool};

use um_storage::MediaRoots;

/// The listen address the compose stack maps.
pub const DEFAULT_ADDR: &str = "0.0.0.0:8082";

/// Where the download client leaves finished content, as this container sees it.
const DEFAULT_DOWNLOADS_COMPLETE: &str = "/srv/media/downloads/complete";

/// The um-indexer service inside the compose network.
const DEFAULT_INDEXER_URL: &str = "http://um-indexer:8081";

fn env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Everything the jobs are built from.
pub struct Config {
    pub addr: String,
    pub roots: MediaRoots,
    pub downloads_complete: std::path::PathBuf,
    pub http: reqwest::Client,
    /// Where searches go. Always present: an unset `UM_INDEXER_URL` means the compose default,
    /// not "no searching" — a grab loop with nowhere to search is a deployment mistake worth
    /// seeing in the logs as failed searches rather than as a silently missing job.
    pub indexer: IndexerService,
    /// `None` when no download client is configured, which leaves every job that needs one
    /// unregistered.
    pub umt: Option<UmtClient>,
    /// `None` without a TMDB token.
    pub tmdb: Option<TmdbClient>,
    /// `None` until a Trakt client id is in the settings table.
    pub trakt: Option<TraktClient>,
}

impl Config {
    /// Read the environment, and the settings that decide whether a client can be built at all.
    pub async fn load(pool: &SqlitePool) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("um-automation/", env!("CARGO_PKG_VERSION")))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()?;

        let umt = env("UMT_URL")
            .map(|url| UmtClient::new(url, env("UMT_USERNAME"), env("UMT_PASSWORD"), http.clone()));
        let tmdb = env("TMDB_ACCESS_TOKEN").map(|token| TmdbClient::new(token, http.clone()));
        // From the settings table, not the environment: it is set from the admin page.
        let trakt = queries::settings::get(pool, "trakt_client_id")
            .await?
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .map(|id| TraktClient::new(id, http.clone()));

        let indexer = IndexerService::new(
            env("UM_INDEXER_URL").unwrap_or_else(|| DEFAULT_INDEXER_URL.to_string()),
            http.clone(),
        );

        Ok(Self {
            addr: env("UM_AUTOMATION_ADDR").unwrap_or_else(|| DEFAULT_ADDR.to_string()),
            roots: MediaRoots::from_env(),
            downloads_complete: env("DOWNLOADS_COMPLETE")
                .unwrap_or_else(|| DEFAULT_DOWNLOADS_COMPLETE.to_string())
                .into(),
            http,
            indexer,
            umt,
            tmdb,
            trakt,
        })
    }
}

/// Build a notifier from the current channel settings.
///
/// Read per send rather than held, so changing a webhook on the admin page takes effect on the next
/// notification instead of on the next restart.
pub async fn notifier(pool: &SqlitePool, http: reqwest::Client) -> um_db::Result<Notifier> {
    Ok(Notifier::new(
        NotifyChannels {
            discord_webhook: queries::settings::get(pool, "notify_discord_webhook")
                .await?
                .unwrap_or_default(),
            ntfy_url: queries::settings::get(pool, "notify_ntfy_url")
                .await?
                .unwrap_or_default(),
        },
        http,
    ))
}

/// Whether the master notification toggle is on. Defaults to on, as the old app does.
pub async fn notifications_enabled(pool: &SqlitePool) -> um_db::Result<bool> {
    Ok(queries::settings::get(pool, "notify_on_available")
        .await?
        .unwrap_or_else(|| "1".to_string())
        != "0")
}
