//! um-automation entry point: the background jobs, and a health endpoint that says what they did.
//!
//! Registration is conditional. A job whose dependencies are not configured is not registered at
//! all, and says so once at startup, rather than being registered and failing every tick — a
//! deployment with no TMDB token should still reap stalled torrents, and its run history should not
//! fill with the same error.
//!
//! The schedules are the old app cron expressions, in the same slots. The two six-hourly jobs are twenty
//! minutes apart on purpose, so the upgrade scan and the import-list sync do not contend on the same
//! tick.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use axum::extract::State;
use axum::{routing::get, Json, Router};
use tracing_subscriber::EnvFilter;
use um_automation::config::{Config, DEFAULT_ADDR};
use um_automation::notify::Configured;
use um_automation::scan::{Library, SETTLE};
use um_automation::{
    auto_delete, availability, dedupe, grab, import, import_lists, maintenance, reap, upgrade,
    Importer, Job, JobHistory, Schedule, Scheduler,
};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Probe a running instance and exit non-zero if it is not serving. The container HEALTHCHECK; the
/// runtime image carries no curl, so the binary probes itself.
async fn health_check() -> anyhow::Result<()> {
    let port = std::env::var("UM_AUTOMATION_ADDR")
        .unwrap_or_else(|_| DEFAULT_ADDR.to_string())
        .rsplit_once(':')
        .map(|(_, port)| port.to_string())
        .unwrap_or_else(|| "8082".to_string());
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

/// What each job last did, for whoever is asking why something has not been grabbed.
async fn health(State(history): State<Arc<JobHistory>>) -> Json<serde_json::Value> {
    Json(history.health_json().await)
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

    // Read-write, unlike um-indexer: this service owns the automation's writes against its own
    // database. See docs/two-databases.md.
    let pool = um_db::connect(&um_db::DbConfig::from_env())
        .await
        .context("connecting to the database")?;

    let config = Config::load().context("reading the config")?;
    let mut scheduler = Scheduler::with_history(JobHistory::persisted(pool.clone()));
    register(&mut scheduler, &pool, config);

    let history = scheduler.history();
    let handles = scheduler.spawn_all();
    tracing::info!(jobs = handles.len(), "jobs running");

    let addr = std::env::var("UM_AUTOMATION_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_string());
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!(addr = %listener.local_addr()?, "um-automation listening");

    let app = Router::new()
        .route("/health", get(health))
        .with_state(history);
    axum::serve(listener, app).await.context("serving")?;
    Ok(())
}

/// Register every job whose dependencies are configured.
fn register(scheduler: &mut Scheduler, pool: &um_db::SqlitePool, config: Config) {
    let Config {
        roots,
        downloads_complete,
        http,
        indexer,
        downloads,
        tmdb,
        ..
    } = config;

    let downloads = downloads.map(Arc::new);
    let indexer = Arc::new(indexer);
    let tmdb = tmdb.map(Arc::new);
    let roots = Arc::new(roots);
    let downloads_complete = Arc::new(downloads_complete);

    match &downloads {
        Some(client) => {
            if let Err(err) = client.selected() {
                tracing::error!(error = %err, "DOWNLOAD_CLIENT is not a known client");
            }

            // Every five minutes: find a release for everything that wants one. First in the list
            // because everything else in the pipeline is downstream of a grab.
            let (pool_, client_, indexer_) =
                (pool.clone(), Arc::clone(client), Arc::clone(&indexer));
            scheduler.register(Job::new("grab", Schedule::every_minutes(5), move || {
                let (pool, client, indexer) =
                    (pool_.clone(), Arc::clone(&client_), Arc::clone(&indexer_));
                async move { grab::run(&pool, &indexer, client.as_ref(), now_ms()).await }
            }));

            // Every two minutes: move what has finished into the library, then close out any
            // upgrade whose replacement has landed. In that order, because the second is what
            // notices the first.
            let (pool_, client_, roots_, downloads_, http_) = (
                pool.clone(),
                Arc::clone(client),
                Arc::clone(&roots),
                Arc::clone(&downloads_complete),
                http.clone(),
            );
            scheduler.register(Job::new("import", Schedule::every_minutes(2), move || {
                let (pool, client, roots, downloads, http) = (
                    pool_.clone(),
                    Arc::clone(&client_),
                    Arc::clone(&roots_),
                    Arc::clone(&downloads_),
                    http_.clone(),
                );
                async move {
                    // Before anything is placed, never after: an item holding two finished
                    // downloads has to be resolved to one, or the importer places whichever was
                    // grabbed last. A failure here is logged and the import still runs, which is
                    // the behaviour from before the guard existed.
                    //
                    // Not without a client to delete with: it would settle on a winner and leave
                    // the loser's torrent behind.
                    if let Err(err) = client.selected() {
                        tracing::warn!(error = %err, "duplicate guard skipped");
                    } else if let Err(err) =
                        dedupe::resolve(&pool, client.as_ref(), &roots, now_ms()).await
                    {
                        tracing::warn!(error = %err, "duplicate guard failed; continuing");
                    }
                    let sink = Configured::new(pool.clone(), http);
                    let scanner = Library {
                        pool: pool.clone(),
                        roots: um_library::scanner::roots_from_env(),
                        duration: Arc::new(um_library::scanner::Ffprobe::from_env()),
                        settle: SETTLE,
                    };
                    let imported = import::run(
                        &pool,
                        &Importer {
                            roots: &roots,
                            downloads_complete: &downloads,
                            client: client.as_ref(),
                            scanner: &scanner,
                            sink: &sink,
                        },
                        now_ms(),
                    )
                    .await?;
                    let completed = upgrade::complete(&pool, client.as_ref(), now_ms()).await?;
                    Ok(imported + completed)
                }
            }));

            // Every six hours on the hour: look for a better release for the movies whose profile
            // allows one. The replacement is grabbed here; the import job's completion pass swaps
            // the files once it lands.
            let (pool_, client_, indexer_) =
                (pool.clone(), Arc::clone(client), Arc::clone(&indexer));
            scheduler.register(Job::new(
                "upgrade-scan",
                Schedule::every_hours_at(6, 0),
                move || {
                    let (pool, client, indexer) =
                        (pool_.clone(), Arc::clone(&client_), Arc::clone(&indexer_));
                    async move { upgrade::scan(&pool, &indexer, client.as_ref(), now_ms()).await }
                },
            ));

            // Every ten minutes: remove downloads that stalled and put their items back in the
            // queue.
            let (pool_, client_) = (pool.clone(), Arc::clone(client));
            scheduler.register(Job::new("reaper", Schedule::every_minutes(10), move || {
                let (pool, client) = (pool_.clone(), Arc::clone(&client_));
                async move {
                    // It blocklists a release before deleting it, so it needs to know first.
                    if let Err(err) = client.selected() {
                        tracing::warn!(error = %err, "nothing reaped");
                        return Ok(0);
                    }
                    reap::reap(&pool, client.as_ref(), now_ms()).await
                }
            }));

            // Books follow a download by listing it, and only UMT is ever listed (see
            // `ConfiguredClient`). With another client every book would look as if its download had
            // vanished, and be blocklisted and grabbed again for ever.
            if client.is_umt() {
                // Every five minutes: find releases for approved books, and move finished ones into
                // the Books folder.
                let (pool_, client_, indexer_) =
                    (pool.clone(), Arc::clone(client), Arc::clone(&indexer));
                let books_root = Arc::new(um_storage::books_root());
                scheduler.register(Job::new("books", Schedule::every_minutes(5), move || {
                    let (pool, client, indexer, root) = (
                        pool_.clone(),
                        Arc::clone(&client_),
                        Arc::clone(&indexer_),
                        Arc::clone(&books_root),
                    );
                    async move {
                        um_automation::books::run(&pool, &indexer, client.as_ref(), &root, now_ms())
                            .await
                    }
                }));
            } else {
                tracing::warn!("DOWNLOAD_CLIENT is not umt; the books job is not registered");
            }

            // Every half hour: record what has finished downloading, and promote what the library
            // has picked up.
            let (pool_, client_, http_) = (pool.clone(), Arc::clone(client), http.clone());
            scheduler.register(Job::new(
                "availability",
                Schedule::every_minutes(30),
                move || {
                    let (pool, client, http) = (pool_.clone(), Arc::clone(&client_), http_.clone());
                    async move {
                        let sink = Configured::new(pool.clone(), http);
                        availability::check_availability(&pool, client.as_ref(), &sink, now_ms())
                            .await
                    }
                },
            ));
        }
        None => tracing::warn!(
            "UMT_URL is not set; the grab, import, upgrade-scan, reaper, books and availability jobs are \
             not registered"
        ),
    }

    // Every six hours at twenty past: pull each enabled list. Offset from the upgrade scan's slot
    // on the hour so the two do not contend.
    match &tmdb {
        Some(tmdb_client) => {
            let (pool_, tmdb_, http_) = (pool.clone(), Arc::clone(tmdb_client), http.clone());
            scheduler.register(Job::new(
                "import-lists",
                Schedule::every_hours_at(6, 20),
                move || {
                    let (pool, tmdb, http) = (pool_.clone(), Arc::clone(&tmdb_), http_.clone());
                    async move {
                        // Read per sync: it is set from the admin page, and a value captured at
                        // startup would need a restart to take effect.
                        let trakt = um_automation::config::trakt_client(&pool, &http).await?;
                        import_lists::sync_all(
                            &pool,
                            &import_lists::Sources {
                                http: &http,
                                tmdb: &tmdb,
                                trakt: trakt.as_ref(),
                            },
                            now_ms(),
                        )
                        .await
                    }
                },
            ));

            // Daily at 03:40: re-read each followed collection, so a sequel added upstream is
            // picked up.
            let (pool_, tmdb_) = (pool.clone(), Arc::clone(tmdb_client));
            scheduler.register(Job::new(
                "collections",
                Schedule::daily_at(3, 40),
                move || {
                    let (pool, tmdb) = (pool_.clone(), Arc::clone(&tmdb_));
                    async move { um_collections::sync_all(&pool, &tmdb, now_ms()).await }
                },
            ));
        }
        None => tracing::warn!(
            "TMDB_ACCESS_TOKEN is not set; the import-lists and collections jobs are not registered"
        ),
    }

    // Hourly: drop old sign-in attempts, audit entries, sessions and sign-ups. Needs nothing but the
    // database, so it is always registered.
    let pool_ = pool.clone();
    scheduler.register(Job::new(
        "maintenance",
        Schedule::every_hours_at(1, 0),
        move || {
            let pool = pool_.clone();
            async move { Ok(maintenance::run(&pool, now_ms()).await?) }
        },
    ));

    // Hourly: take back the slots quick requests have finished with.
    if roots.is_empty() {
        tracing::warn!("MEDIA_ROOTS is not set; the auto-delete job is not registered");
    } else {
        let (pool_, roots_) = (pool.clone(), Arc::clone(&roots));
        scheduler.register(Job::new(
            "auto-delete",
            Schedule::every_hours_at(1, 0),
            move || {
                let (pool, roots) = (pool_.clone(), Arc::clone(&roots_));
                async move { auto_delete::run(&pool, &roots, now_ms()).await }
            },
        ));
    }

    // Every fifteen minutes: add library files that have no row yet and drop the rows of files that
    // are gone. The reference watched the tree; a walk that skips every known path is cheap enough
    // to stand in for the watcher.
    let library_roots = um_library::scanner::roots_from_env();
    if library_roots.is_empty() {
        tracing::warn!("MEDIA_ROOTS is not set; the library-scan job is not registered");
    } else {
        let (pool_, roots_) = (pool.clone(), Arc::new(library_roots));
        let missing_ = Arc::new(um_library::scanner::Missing::default());
        scheduler.register(Job::new(
            "library-scan",
            Schedule::every_minutes(15),
            move || {
                let (pool, roots) = (pool_.clone(), Arc::clone(&roots_));
                let missing = Arc::clone(&missing_);
                async move {
                    let probe = um_library::scanner::Ffprobe::from_env();
                    Ok(um_library::scanner::watch_pass(&pool, &roots, &probe, &missing).await?)
                }
            },
        ));
    }

    // 04:00 daily: match new titles to TMDB and fill episode stills, as the reference's
    // enrichment scheduler does.
    if let Some(tmdb_client) = &tmdb {
        let (pool_, tmdb_) = (pool.clone(), Arc::clone(tmdb_client));
        scheduler.register(Job::new(
            "media-enrich",
            Schedule::daily_at(4, 0),
            move || {
                let (pool, tmdb) = (pool_.clone(), Arc::clone(&tmdb_));
                async move {
                    let titles = um_library::enricher::enrich_all(&pool, &tmdb).await?;
                    let episodes =
                        um_library::enricher::enrich_episode_stills(&pool, &tmdb).await?;
                    Ok(titles.enriched + episodes.enriched)
                }
            },
        ));
    }

    tracing::info!(jobs = ?scheduler.job_names(), "registered");
}
