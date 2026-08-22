//! um-media entry point.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tracing_subscriber::EnvFilter;
use um_media::probe::Prober;
use um_media::routes::{router, AppState};
use um_media::session::{TranscodeConfig, TranscodeRegistry};
use um_media::subtitles::SubtitleExtractor;

/// Listen address. 8083 is what the scaffold used and what the compose stack maps.
const DEFAULT_ADDR: &str = "0.0.0.0:8083";

fn listen_addr() -> String {
    std::env::var("UM_MEDIA_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_string())
}

/// Probe a running instance and exit non-zero if it is not serving.
///
/// The container HEALTHCHECK, for the same reason as um-indexer's: the runtime image carries no
/// curl or wget, and the binary that is certainly present is this one. It talks to loopback rather
/// than the bind address, which may be a wildcard.
async fn health_check() -> anyhow::Result<()> {
    let port = listen_addr()
        .rsplit_once(':')
        .map(|(_, port)| port.to_string())
        .unwrap_or_else(|| "8083".to_string());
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

    // Read-only: this service looks up which file an id names and never writes a row. What it does
    // write is the segment cache, which is not the database. Read-only still needs write permission
    // on the directory holding a WAL database, because attaching updates the `-shm` index — the
    // same uid requirement um-indexer's container documents.
    let pool = um_db::connect(&um_db::DbConfig::from_env().read_only(true))
        .await
        .context("connecting to the database")?;

    let cfg = TranscodeConfig::from_env();
    let ffprobe = std::env::var("FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".to_string());

    tracing::info!(
        cache = %cfg.cache_root.display(),
        max_concurrent = cfg.max_concurrent,
        cache_max_mb = cfg.max_cache_bytes / (1024 * 1024),
        vaapi_device = %cfg.ffmpeg.vaapi_device.display(),
        "transcode configuration"
    );

    let subtitles = SubtitleExtractor::new(cfg.ffmpeg_bin.clone(), &cfg.cache_root);
    let state = Arc::new(AppState {
        pool,
        registry: TranscodeRegistry::new(cfg),
        prober: Prober::new(ffprobe),
        subtitles,
    });

    let addr = listen_addr();
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!(addr = %listener.local_addr()?, "um-media listening");

    axum::serve(listener, router(state))
        .await
        .context("serving")?;
    Ok(())
}
