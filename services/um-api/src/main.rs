//! um-api entry point.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tracing_subscriber::EnvFilter;
use um_api::{router, AppState};
use um_auth::extract::AuthContext;

/// Listen address. 8084 is what the scaffold used and what the compose stack maps.
const DEFAULT_ADDR: &str = "0.0.0.0:8084";

fn listen_addr() -> String {
    std::env::var("UM_API_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_string())
}

/// Probe a running instance and exit non-zero if it is not serving.
///
/// The container HEALTHCHECK, for the same reason as the other services': the runtime image
/// carries no curl or wget, and the binary that is certainly present is this one.
async fn health_check() -> anyhow::Result<()> {
    let port = listen_addr()
        .rsplit_once(':')
        .map(|(_, port)| port.to_string())
        .unwrap_or_else(|| "8084".to_string());
    let response = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/health"))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .context("probing /health")?;
    if response.status().is_success() {
        Ok(())
    } else {
        anyhow::bail!("/health returned {}", response.status())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().any(|arg| arg == "--health-check") {
        return health_check().await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Read-write: resolving a session records activity and rotates ids, and signing in writes
    // sessions, login attempts and the audit trail.
    let pool = um_db::connect(&um_db::DbConfig::from_env())
        .await
        .context("connecting to the database")?;

    // `um-api --migrate`: bring an existing database up to this build's schema and stop. Run once
    // when taking over from the old app (docs/CUTOVER.md); a normal start only checks.
    if std::env::args().any(|arg| arg == "--migrate") {
        um_db::migrate::run(&pool)
            .await
            .context("applying migrations")?;
        println!("migrations applied");
        return Ok(());
    }
    // `um-api set-password <username>`: the owner's way back in when a password is lost. The new
    // password is read from stdin (one line), so it never appears in the process list or shell
    // history. It skips the password rules on purpose and clears the forced-change flag.
    // deploy/set-password.sh is the wrapper to run on the host.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("set-password") {
        let username = args
            .get(2)
            .context("usage: um-api set-password <username>")?;
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("reading the new password")?;
        let password = line.trim_end_matches(['\r', '\n']);
        anyhow::ensure!(!password.is_empty(), "the new password is empty");
        let hash = um_auth::password::hash_password(password).context("hashing the password")?;
        let now = um_auth::middleware::now_ms();
        let updated = um_db::writes::admin::set_password_by_username(&pool, username, &hash, now)
            .await
            .context("saving the password")?;
        anyhow::ensure!(updated == 1, "no account named {username}");
        println!("password set for {username}");
        return Ok(());
    }

    um_db::migrate::assert_up_to_date(&pool)
        .await
        .context("checking migrations")?;
    um_api::seed::from_env(&pool, um_auth::middleware::now_ms()).await?;

    let auth = AuthContext::from_env(pool.clone());
    if !auth.secure_cookies {
        tracing::warn!(
            "UM_INSECURE_COOKIES is set; the session cookie will not be marked Secure. \
             Development only."
        );
    }
    tracing::info!(
        trusted_proxies = auth.proxy.trusted_proxy_count,
        "auth configured"
    );

    // Optional: the library reads work without a token, and the TMDB routes answer the way the
    // reference does when it is unset rather than the whole service refusing to start.
    let tmdb = match um_clients::tmdb::TmdbClient::from_env(reqwest::Client::new()) {
        Ok(client) => Some(client),
        Err(err) => {
            tracing::warn!(error = %err, "TMDB is not configured; /api/tmdb/* and /api/search will fail");
            None
        }
    };

    // Optional on the same terms as TMDB. Without it a request delete still clears every row it
    // owns and logs what it could not reach in the download client.
    let downloads: Option<Arc<dyn um_clients::download::TorrentDetail>> =
        match um_clients::download::ConfiguredClient::from_env(reqwest::Client::new()) {
            Some(client) => {
                if let Err(err) = client.selected() {
                    tracing::error!(error = %err, "DOWNLOAD_CLIENT is not a known client");
                }
                Some(Arc::new(client))
            }
            None => {
                tracing::warn!(
                    "UMT_URL is not set; deleting a request will not remove its torrents"
                );
                None
            }
        };

    // Optional on the same terms. Only the grab routes need it, and they say so plainly rather
    // than failing as if the request were at fault.
    let indexer = match std::env::var("UM_INDEXER_URL") {
        Ok(url) if !url.trim().is_empty() => Some(um_clients::indexer::IndexerService::new(
            url,
            reqwest::Client::new(),
        )),
        _ => {
            tracing::warn!("UM_INDEXER_URL is not set; /api/grab/* will report it unavailable");
            None
        }
    };

    // The subtitle pipeline for the admin page's manual passes. Always attached: the scan needs
    // no credentials, and a download run without them fails per want the way the reference does.
    let opensubtitles = um_clients::opensubtitles::Config::from_env();
    // Subtitle downloads run one at a time, so an answer that never came would hold up every
    // later one until a restart.
    let subtitle_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .context("building the subtitle client")?;
    let subtitles = Arc::new(um_media::subtitle_jobs::SubtitleService::new(
        pool.clone(),
        um_clients::opensubtitles::OpenSubtitlesClient::new(
            subtitle_http.clone(),
            opensubtitles.clone(),
        ),
        subtitle_http,
        um_media::subtitle_jobs::languages_from_env(),
        um_media::subtitle_jobs::writes_enabled_from_env(),
    ));

    let state = Arc::new(
        AppState::new(auth)
            .with_tmdb(tmdb)
            .with_downloads(downloads)
            .with_indexer(indexer)
            .with_subtitles(Some(subtitles), Some(opensubtitles))
            .with_vapid(um_clients::webpush::Vapid::from_env())
            .with_geo(um_auth::geo::GeoLookup::from_env())
            .with_rate_limiter(
                um_auth::rate_limit::RateLimiter::load(pool, um_auth::middleware::now_ms()).await,
            )
            .with_mail(
                um_api::mail::Mailer::from_env(),
                std::env::var("NEXT_PUBLIC_APP_URL")
                    .ok()
                    .filter(|url| !url.trim().is_empty()),
            )
            .with_media_url(
                std::env::var("UM_MEDIA_URL")
                    .ok()
                    .filter(|url| !url.trim().is_empty()),
            ),
    );
    let listener = tokio::net::TcpListener::bind(listen_addr()).await?;
    tracing::info!("um-api listening on {}", listener.local_addr()?);
    axum::serve(listener, router(state)).await?;
    Ok(())
}
