//! um-indexer entry point.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tracing_subscriber::EnvFilter;
use um_clients::indexer::ClientRegistry;
use um_indexer::fanout::{FanOut, DEFAULT_CONCURRENCY};
use um_indexer::{metrics, router, AppState};

/// Listen address. The compose stack maps this port; 8081 is what the scaffold used.
const DEFAULT_ADDR: &str = "0.0.0.0:8081";

fn listen_addr() -> String {
    std::env::var("UM_INDEXER_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_string())
}

/// Probe a running instance and exit non-zero if it is not serving.
///
/// This is the container HEALTHCHECK. The runtime image carries no curl or wget on purpose, and
/// the one binary guaranteed to be present is this one, so it probes itself. It talks to loopback
/// rather than the bind address, which may be a wildcard.
async fn health_check() -> anyhow::Result<()> {
    let port = listen_addr()
        .rsplit_once(':')
        .map(|(_, port)| port.to_string())
        .unwrap_or_else(|| "8081".to_string());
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
    // Handled before anything else is set up: a health probe must not open the database, install a
    // metrics recorder, or emit a log line on every interval.
    if std::env::args().any(|arg| arg == "--health-check") {
        return health_check().await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let metrics_handle = metrics::init().context("installing the Prometheus recorder")?;

    // The only writes are to `indexers`: the daily query count and how each search went. No
    // migration is run and no assertion is made about migration state.
    let pool = um_db::connect(&um_db::DbConfig::from_env())
        .await
        .context("connecting to the database")?;

    let http = reqwest::Client::builder()
        .user_agent(concat!("um-indexer/", env!("CARGO_PKG_VERSION")))
        .pool_idle_timeout(Duration::from_secs(30))
        .build()
        .context("building the HTTP client")?;

    // Every native adapter registers here; any other row uses the generic Torznab client.
    let mut registry = ClientRegistry::new(http);
    um_clients::indexer::adapters::register_all(&mut registry);

    let concurrency = std::env::var("UM_INDEXER_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_CONCURRENCY);

    let state = Arc::new(AppState {
        fanout: FanOut::new(registry)
            .with_concurrency(concurrency)
            .with_database(pool.clone()),
        pool,
        metrics: metrics_handle,
    });

    let addr = listen_addr();
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!(
        addr = %listener.local_addr()?,
        concurrency,
        "um-indexer listening"
    );

    axum::serve(listener, router(state))
        .await
        .context("serving")?;
    Ok(())
}
