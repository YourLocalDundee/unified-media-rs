//! `um-seed` — build or refresh the Rust services' database from the TypeScript app's.
//!
//! ```bash
//! um-seed --source /var/lib/docker/volumes/unified-media_unified-db/_data/unified.db \
//!         --target /data/unified-rs.db
//! ```
//!
//! The source is opened read-only and never written to. The target is created if missing, migrated,
//! and then every TS-owned table is replaced from the source.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use tracing_subscriber::EnvFilter;

struct Args {
    source: PathBuf,
    target: PathBuf,
}

fn parse_args() -> Result<Args> {
    let mut source = None;
    let mut target = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--source" => source = args.next().map(PathBuf::from),
            "--target" => target = args.next().map(PathBuf::from),
            "-h" | "--help" => {
                println!("usage: um-seed --source <ts.db> --target <rust.db>");
                std::process::exit(0);
            }
            other => bail!("unexpected argument {other:?}"),
        }
    }
    match (source, target) {
        (Some(source), Some(target)) => Ok(Args { source, target }),
        _ => bail!("both --source and --target are required"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = parse_args()?;
    if args.source == args.target {
        bail!("source and target are the same database");
    }

    let target = um_db::connect(
        &um_db::DbConfig::from_path(args.target.to_string_lossy().as_ref()).create_if_missing(true),
    )
    .await
    .context("opening the target database")?;
    um_db::migrate::run(&target)
        .await
        .context("migrating the target database")?;

    let report = um_seed::seed(&target, &args.source).await?;

    for table in &report.tables {
        println!("{:<28} {:>8}", table.name, table.rows);
    }
    if !report.skipped.is_empty() {
        println!(
            "\nskipped (Rust-owned or absent from the source): {}",
            report.skipped.join(", ")
        );
    }
    println!(
        "\n{} rows across {} tables",
        report.total_rows(),
        report.tables.len()
    );
    Ok(())
}
