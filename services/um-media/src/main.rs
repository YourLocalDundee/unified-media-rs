//! um-media entry point.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tracing_subscriber::EnvFilter;
use um_jobs::{Job, JobHistory, Schedule, Scheduler, Weekday};
use um_media::probe::Prober;
use um_media::routes::{router, AppState};
use um_media::session::{TranscodeConfig, TranscodeRegistry};
use um_media::subtitle_jobs::{languages_from_env, writes_enabled_from_env, SubtitleService};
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

/// The three subtitle passes, if there is anything to run them against.
///
/// The order the times are in is the point: the recheck puts stale `skipped` wants back before the
/// scan runs, and the scan creates any new wants before the download pass goes looking. Run them
/// the other way round and a reset want waits a whole day for its second look.
///
/// `None` when there is no OpenSubtitles API key, because every pass would then be a no-op that
/// logged a failure once a day.
fn subtitle_scheduler(
    pool: &um_db::SqlitePool,
    config: um_clients::opensubtitles::Config,
) -> Option<Scheduler> {
    if !subtitle_jobs_wanted(&config) {
        return None;
    }
    let languages = languages_from_env();

    let has_credentials = config.username.is_some() && config.password.is_some();
    if !has_credentials {
        tracing::warn!(
            "no OPENSUBTITLES_USERNAME/PASSWORD; downloads will draw on the anonymous bucket \
             (~100/day) rather than the account quota"
        );
    }
    let write_enabled = writes_enabled_from_env();
    if !write_enabled {
        tracing::warn!(
            "SUBTITLE_MEDIA_ROOT is not set; subtitles will be fetched but not written into the \
             library"
        );
    }

    let service = Arc::new(SubtitleService::new(
        pool.clone(),
        um_clients::opensubtitles::OpenSubtitlesClient::new(reqwest::Client::new(), config),
        reqwest::Client::new(),
        languages,
        write_enabled,
    ));

    let mut scheduler = Scheduler::with_history(JobHistory::persisted(pool.clone()));

    let recheck = Arc::clone(&service);
    scheduler.register(Job::new(
        "subtitle-recheck",
        Schedule::weekly_at(Weekday::Sunday, 2, 30),
        move || {
            let service = Arc::clone(&recheck);
            async move { Ok(service.recheck_skipped(now_ms()).await?) }
        },
    ));

    let scan = Arc::clone(&service);
    scheduler.register(Job::new(
        "subtitle-scan",
        Schedule::daily_at(3, 0),
        move || {
            let service = Arc::clone(&scan);
            async move { Ok(u64::from(service.scan(now_ms()).await?.created)) }
        },
    ));

    let download = Arc::clone(&service);
    scheduler.register(Job::new(
        "subtitle-download",
        Schedule::daily_at(3, 30),
        move || {
            let service = Arc::clone(&download);
            async move {
                Ok(u64::from(
                    service.download_pending(now_ms()).await?.downloaded,
                ))
            }
        },
    ));

    Some(scheduler)
}

/// Whether the subtitle jobs would register, which is also what decides whether the database is
/// opened for writing.
///
/// Asked before the pool is built and again when the scheduler is, so the two cannot disagree —
/// a read-only pool with the jobs registered would fail the first scan, and the failure would be
/// a permissions error rather than anything that names the real cause.
fn subtitle_jobs_wanted(config: &um_clients::opensubtitles::Config) -> bool {
    if config.api_key.is_none() {
        tracing::warn!("OPENSUBTITLES_API_KEY is not set; the subtitle jobs are not registered");
        return false;
    }
    if languages_from_env().is_empty() {
        tracing::warn!(
            "SUBTITLE_LANGUAGES names no valid language; the subtitle jobs are not registered"
        );
        return false;
    }
    true
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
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

    // Whether this deployment writes decides how the database is opened, so read-only stays
    // enforced by SQLite rather than by convention wherever it still applies.
    //
    // Serving playback is pure reading: look up which file an id names, and write segments to the
    // transcode cache, which is not the database. The subtitle jobs are the exception — they
    // create and update `subtitle_wants` and record their runs to `job_runs` — so a deployment
    // that registers them needs write access and one that does not should not have it.
    //
    // Either way the process needs write permission on the *directory*, because attaching to a WAL
    // database updates its `-shm` index. That is the same uid requirement um-indexer's container
    // documents.
    let subtitle_config = um_clients::opensubtitles::Config::from_env();
    let writes = subtitle_jobs_wanted(&subtitle_config);
    let pool = um_db::connect(&um_db::DbConfig::from_env().read_only(!writes))
        .await
        .context("connecting to the database")?;
    tracing::info!(writes, "database opened");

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

    // Registration is conditional, the same way um-automation's is: a deployment missing a key
    // runs everything it can and says once what it is not running, rather than failing every tick
    // or refusing to start.
    let scheduler = subtitle_scheduler(&pool, subtitle_config);
    let jobs = scheduler.as_ref().map(|s| s.history());
    let _tasks = scheduler.as_ref().map(|s| s.spawn_all());

    let state = Arc::new(AppState {
        pool,
        registry: TranscodeRegistry::new(cfg),
        prober: Prober::new(ffprobe),
        subtitles,
        jobs,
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
