use axum::{routing::get, Router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let app = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/metrics", get(|| async { "" }));

    let listener = tokio::net::TcpListener::bind("0.0.0.0:8082").await?;
    tracing::info!("um-automation listening on {}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
