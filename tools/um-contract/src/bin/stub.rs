//! Mock target for the contract suite. See `um_contract::stub`.

use std::net::SocketAddr;

use clap::Parser;
use um_contract::stub::{serve, StubConfig};

#[derive(Parser)]
#[command(
    name = "um-contract-stub",
    about = "TS-shaped mock of the unified-media contract slice, for self-testing the runner"
)]
struct Cli {
    /// Address to bind. Port 0 picks a free one and prints it.
    #[arg(long, default_value = "127.0.0.1:0")]
    addr: SocketAddr,
    /// Serve deliberately drifted responses, so compare mode has something to find.
    #[arg(long)]
    drift: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let mut config = StubConfig::from_env();
    config.drift = cli.drift;
    serve(cli.addr, config).await
}
