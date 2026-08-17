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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let metrics_handle = metrics::init().context("installing the Prometheus recorder")?;

    // The TS app owns the schema for the whole conversion, so this service only ever reads. No
    // migration is run and no assertion is made about migration state here.
    let pool = um_db::connect_from_env()
        .await
        .context("connecting to the database")?;

    let http = reqwest::Client::builder()
        .user_agent(concat!("um-indexer/", env!("CARGO_PKG_VERSION")))
        .pool_idle_timeout(Duration::from_secs(30))
        .build()
        .context("building the HTTP client")?;

    // Custom clients for the native adapters register here as they are ported; every other row
    // uses the generic Torznab client.
    let registry = ClientRegistry::new(http);

    let concurrency = std::env::var("UM_INDEXER_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_CONCURRENCY);

    let state = Arc::new(AppState {
        pool,
        fanout: FanOut::new(registry).with_concurrency(concurrency),
        metrics: metrics_handle,
    });

    let addr = std::env::var("UM_INDEXER_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_string());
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
