//! `um-contract` — run the contract suite against a base URL, or against two and diff them.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};

use um_contract::interp::SystemEnv;
use um_contract::manifest::{AuthLevel, Manifest, Tier};
use um_contract::report::{self, Summary};
use um_contract::runner::{self, Selection};
use um_contract::target::{AuthMode, Target};

#[derive(Parser)]
#[command(
    name = "um-contract",
    about = "Black-box contract suite for unified-media",
    long_about = "Runs a declarative case manifest against a base URL. The same suite validates \
                  the TypeScript app today and each Rust service at cutover; `compare` runs it \
                  against two base URLs and diffs the responses (Phase 1.5 shadow mode).\n\n\
                  Credentials come from the environment only: UMC_USER_USERNAME/PASSWORD and \
                  UMC_ADMIN_USERNAME/PASSWORD."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the suite against one base URL.
    Run(RunArgs),
    /// Run the suite against two base URLs and diff the responses.
    Compare(CompareArgs),
    /// Parse and check the manifest without touching the network.
    Validate(ManifestArgs),
    /// List the cases a selection would run.
    List(ListArgs),
}

#[derive(Args)]
struct ManifestArgs {
    /// Manifest file (.toml or .json).
    #[arg(short, long, env = "UMC_MANIFEST")]
    manifest: PathBuf,
}

#[derive(Args, Clone)]
struct SelectArgs {
    /// Tiers to run. `read` is the default and is safe against a live app; `mutate` changes server
    /// state and is refused against a protected host.
    #[arg(long, value_delimiter = ',', default_value = "read")]
    tiers: Vec<TierArg>,
    /// Only cases whose id contains this substring.
    #[arg(long)]
    filter: Option<String>,
    /// Only cases carrying any of these tags.
    #[arg(long, value_delimiter = ',')]
    tag: Vec<String>,
    /// Drop cases carrying any of these tags.
    #[arg(long, value_delimiter = ',')]
    exclude_tag: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum TierArg {
    Read,
    Mutate,
}

impl From<TierArg> for Tier {
    fn from(value: TierArg) -> Tier {
        match value {
            TierArg::Read => Tier::Read,
            TierArg::Mutate => Tier::Mutate,
        }
    }
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    manifest: ManifestArgs,
    /// Base URL under test, e.g. http://localhost:3001
    #[arg(short, long, env = "UMC_BASE_URL")]
    base_url: String,
    #[command(flatten)]
    select: SelectArgs,
    /// Origin header sent on state-mutating requests. Defaults to the base URL's origin; override
    /// when the app's allowlist (NEXT_PUBLIC_APP_URL / ADDITIONAL_ALLOWED_ORIGINS) holds a
    /// different name.
    #[arg(long, env = "UMC_ORIGIN")]
    origin: Option<String>,
    /// Rewrite case paths for this target: `--rewrite /api/torznab=` sends /api/torznab/search to
    /// /search. Repeatable; longest matching prefix wins.
    #[arg(long, value_name = "FROM=TO")]
    rewrite: Vec<String>,
    /// The target has no auth of its own — do not log in, send no cookie.
    #[arg(long)]
    no_auth: bool,
    /// Treat a missing credential as a failure instead of skipping the case.
    #[arg(long)]
    require_auth: bool,
    /// Accept invalid TLS certificates (self-signed test stacks only).
    #[arg(long)]
    insecure: bool,
    /// Also print passing cases in full.
    #[arg(long)]
    verbose: bool,
    /// Write a machine-readable report here.
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Args)]
struct CompareArgs {
    #[command(flatten)]
    manifest: ManifestArgs,
    /// Reference implementation, normally the TS app.
    #[arg(short, long, env = "UMC_BASE_URL")]
    base_url: String,
    /// Candidate implementation, normally the Rust service.
    #[arg(short, long, env = "UMC_COMPARE_URL")]
    compare_url: String,
    #[command(flatten)]
    select: SelectArgs,
    #[arg(long, env = "UMC_ORIGIN")]
    origin: Option<String>,
    #[arg(long, env = "UMC_COMPARE_ORIGIN")]
    compare_origin: Option<String>,
    /// Path rewrites for the reference target.
    #[arg(long, value_name = "FROM=TO")]
    rewrite: Vec<String>,
    /// Path rewrites for the candidate target — how the same route is spelled after the move.
    #[arg(long, value_name = "FROM=TO")]
    compare_rewrite: Vec<String>,
    /// The reference target has no auth of its own.
    #[arg(long)]
    no_auth: bool,
    /// The candidate target has no auth of its own (true for a bare Rust service today).
    #[arg(long)]
    compare_no_auth: bool,
    #[arg(long)]
    require_auth: bool,
    #[arg(long)]
    insecure: bool,
    #[arg(long)]
    verbose: bool,
    #[arg(long)]
    json: Option<PathBuf>,
    /// Label for the reference target in output.
    #[arg(long, default_value = "ts")]
    base_name: String,
    /// Label for the candidate target in output.
    #[arg(long, default_value = "rust")]
    compare_name: String,
}

#[derive(Args)]
struct ListArgs {
    #[command(flatten)]
    manifest: ManifestArgs,
    #[command(flatten)]
    select: SelectArgs,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("um-contract: {err:#}");
            // 2 is "the run could not happen", distinct from 1 = "cases failed".
            ExitCode::from(2)
        }
    }
}

async fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Command::Validate(args) => {
            let manifest = Manifest::load(&args.manifest)?;
            println!(
                "{}: {} cases OK ({} read, {} mutate)",
                args.manifest.display(),
                manifest.cases.len(),
                manifest
                    .cases
                    .iter()
                    .filter(|c| c.tier == Tier::Read)
                    .count(),
                manifest
                    .cases
                    .iter()
                    .filter(|c| c.tier == Tier::Mutate)
                    .count(),
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::List(args) => {
            let manifest = Manifest::load(&args.manifest.manifest)?;
            let selection = selection_from(&args.select);
            for case in manifest.cases.iter().filter(|c| selection.matches(c)) {
                println!(
                    "{:<34} {:<6} {:<40} {:<9} {}",
                    case.id,
                    case.method.to_uppercase(),
                    case.path,
                    case.auth.as_str(),
                    case.tier.as_str()
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Run(args) => run_single(args).await,
        Command::Compare(args) => run_compare(args).await,
    }
}

fn selection_from(args: &SelectArgs) -> Selection {
    Selection {
        tiers: args.tiers.iter().map(|t| Tier::from(*t)).collect(),
        id_filter: args.filter.clone(),
        tags: args.tag.clone(),
        exclude_tags: args.exclude_tag.clone(),
    }
}

fn parse_rewrites(raw: &[String]) -> Result<Vec<(String, String)>> {
    raw.iter()
        .map(|entry| match entry.split_once('=') {
            Some((from, to)) if from.starts_with('/') => Ok((from.to_string(), to.to_string())),
            _ => bail!("bad --rewrite `{entry}`: expected /from=/to with an absolute /from"),
        })
        .collect()
}

fn build_target(
    name: &str,
    base_url: &str,
    origin: Option<String>,
    rewrites: &[String],
    no_auth: bool,
    insecure: bool,
    creds_prefix: Option<&str>,
) -> Result<Target> {
    let mut target = Target::new(name, base_url, origin, insecure)?;
    target.path_rewrites = parse_rewrites(rewrites)?;
    if no_auth {
        target.auth_mode = AuthMode::None;
    } else {
        target.user_creds = um_contract::auth::credentials_from_env(creds_prefix, AuthLevel::User);
        target.admin_creds =
            um_contract::auth::credentials_from_env(creds_prefix, AuthLevel::Admin);
    }
    Ok(target)
}

async fn run_single(args: RunArgs) -> Result<ExitCode> {
    let manifest = Manifest::load(&args.manifest.manifest)?;
    let selection = selection_from(&args.select);
    let mut target = build_target(
        "target",
        &args.base_url,
        args.origin,
        &args.rewrite,
        args.no_auth,
        args.insecure,
        None,
    )?;

    if selection.includes_mutating() {
        runner::guard_mutating(target.host(), &runner::mutating_allowed_hosts_from_env())?;
        eprintln!(
            "um-contract: the mutating tier is enabled — {} will be written to.",
            target.base_url
        );
    }

    let unavailable =
        runner::establish_sessions(&mut target, &manifest, &selection, args.require_auth).await?;
    let outcomes = runner::run(&target, &manifest, &selection, &SystemEnv, &unavailable).await;

    report::write_human(&mut std::io::stdout(), &outcomes, args.verbose)
        .context("writing report")?;
    if let Some(path) = &args.json {
        report::write_json(path, "run", vec![args.base_url.clone()], &outcomes)?;
    }
    Ok(ExitCode::from(Summary::of(&outcomes).exit_code() as u8))
}

async fn run_compare(args: CompareArgs) -> Result<ExitCode> {
    let manifest = Manifest::load(&args.manifest.manifest)?;
    let selection = selection_from(&args.select);

    let mut left = build_target(
        &args.base_name,
        &args.base_url,
        args.origin,
        &args.rewrite,
        args.no_auth,
        args.insecure,
        None,
    )?;
    let mut right = build_target(
        &args.compare_name,
        &args.compare_url,
        args.compare_origin,
        &args.compare_rewrite,
        args.compare_no_auth,
        args.insecure,
        Some("COMPARE"),
    )?;

    if selection.includes_mutating() {
        let allowed = runner::mutating_allowed_hosts_from_env();
        runner::guard_mutating(left.host(), &allowed)?;
        runner::guard_mutating(right.host(), &allowed)?;
    }

    let unavailable_left =
        runner::establish_sessions(&mut left, &manifest, &selection, args.require_auth).await?;
    let unavailable_right =
        runner::establish_sessions(&mut right, &manifest, &selection, args.require_auth).await?;

    let outcomes = runner::run_compare(
        &left,
        &right,
        &manifest,
        &selection,
        &SystemEnv,
        &unavailable_left,
        &unavailable_right,
    )
    .await;

    report::write_human(&mut std::io::stdout(), &outcomes, args.verbose)
        .context("writing report")?;
    if let Some(path) = &args.json {
        report::write_json(
            path,
            "compare",
            vec![args.base_url.clone(), args.compare_url.clone()],
            &outcomes,
        )?;
    }
    Ok(ExitCode::from(Summary::of(&outcomes).exit_code() as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn rewrites_parse() {
        let parsed = parse_rewrites(&["/api/torznab=".to_string()]).unwrap();
        assert_eq!(parsed, vec![("/api/torznab".to_string(), String::new())]);
        assert!(parse_rewrites(&["nope".to_string()]).is_err());
        assert!(parse_rewrites(&["api=/x".to_string()]).is_err());
    }
}
