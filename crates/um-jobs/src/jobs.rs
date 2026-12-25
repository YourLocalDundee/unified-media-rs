//! The background job runner.
//!
//! Ported from the old app `initScheduler`, which registers eight cron jobs for the pipeline. What is
//! here is the machinery around them — scheduling, failure isolation, overlap handling and run
//! recording. The job bodies live with the service that owns them.
//!
//! Three things it does that the node-cron version could not:
//!
//! * **A failing job never takes another one with it.** Each runs in its own task and its own
//!   error path, which the old app approximates with a `safeCron` wrapper.
//! * **A slow tick does not stack.** node-cron fires regardless of whether the last run finished,
//!   so a grab loop that outruns its five-minute interval overlaps itself; the old app relies on a
//!   database claim to survive that. Here a tick that arrives while the previous one is still
//!   running is skipped and counted, which is visible in the metrics rather than implicit.
//! * **Every run is recorded.** Name, when it started, how long it took, and what happened, in the
//!   `job_runs` table so the record survives the restart that is usually what you are
//!   investigating. Recording is best-effort: a database that cannot be written must not stop the
//!   pipeline, so a failure there is logged and the job still runs.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::{Mutex, RwLock};
use tracing::{error, info, warn};

use crate::schedule::Schedule;

/// What one run of a job did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Ran and finished. The count is whatever the job considers its unit of work, for the log
    /// line — items imported, torrents reaped — and is 0 for a job with nothing to do.
    Ok(u64),
    /// Ran and failed. The job is not retried early; it runs again on its next tick.
    Failed,
    /// Skipped because the previous run had not finished.
    Overlapped,
}

/// A record of one run, kept for the health endpoint.
#[derive(Debug, Clone)]
pub struct JobRun {
    pub name: &'static str,
    /// Unix milliseconds.
    pub started_at: i64,
    pub duration: Duration,
    pub outcome: Outcome,
    /// Present only for a failure, and already sanitised for logging.
    pub error: Option<String>,
}

type JobFuture = Pin<Box<dyn Future<Output = anyhow::Result<u64>> + Send>>;
type JobBody = Arc<dyn Fn() -> JobFuture + Send + Sync>;

/// One registered job.
#[derive(Clone)]
pub struct Job {
    pub name: &'static str,
    pub schedule: Schedule,
    body: JobBody,
    /// Held for the duration of a run, so an overrunning tick is skipped rather than stacked.
    running: Arc<Mutex<()>>,
}

impl Job {
    pub fn new<F, Fut>(name: &'static str, schedule: Schedule, body: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<u64>> + Send + 'static,
    {
        Self {
            name,
            schedule,
            body: Arc::new(move || Box::pin(body()) as JobFuture),
            running: Arc::new(Mutex::new(())),
        }
    }
}

/// The last run of each job, and a place to record the next one.
///
/// Kept in memory for the health endpoint to read cheaply, and written through to `job_runs` when a
/// pool is attached so the history outlives the process.
#[derive(Default)]
pub struct JobHistory {
    last: RwLock<HashMap<&'static str, JobRun>>,
    pool: Option<um_db::SqlitePool>,
}

impl std::fmt::Debug for JobHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobHistory")
            .field("persisted", &self.pool.is_some())
            .finish()
    }
}

impl JobHistory {
    /// A history that also writes each run to the database.
    pub fn persisted(pool: um_db::SqlitePool) -> Self {
        Self {
            last: RwLock::default(),
            pool: Some(pool),
        }
    }

    pub async fn record(&self, run: JobRun) {
        if let Some(pool) = &self.pool {
            let (outcome, count) = match run.outcome {
                Outcome::Ok(count) => ("ok", count as i64),
                Outcome::Failed => ("failed", 0),
                Outcome::Overlapped => ("overlapped", 0),
            };
            // Best-effort: a job whose *record* fails has still run, and refusing to run jobs
            // because the bookkeeping is unavailable would be the worse failure.
            if let Err(err) = um_db::writes::job_runs::record(
                pool,
                run.name,
                run.started_at,
                run.duration.as_millis() as i64,
                outcome,
                count,
                run.error.as_deref(),
            )
            .await
            {
                warn!(job = run.name, error = %err, "could not record the job run");
            }
        }
        self.last.write().await.insert(run.name, run);
    }

    /// The most recent run of every job that has run at all, for the health endpoint.
    pub async fn snapshot(&self) -> Vec<JobRun> {
        let mut runs: Vec<JobRun> = self.last.read().await.values().cloned().collect();
        runs.sort_by_key(|run| run.name);
        runs
    }

    /// The snapshot as the JSON a `/health` endpoint returns.
    ///
    /// Shared so every service in the workspace answers in the same shape — whoever is asking why
    /// something has not happened should not have to learn a second format to find out.
    pub async fn health_json(&self) -> serde_json::Value {
        let runs: Vec<serde_json::Value> = self
            .snapshot()
            .await
            .into_iter()
            .map(|run| {
                let (outcome, count) = match run.outcome {
                    Outcome::Ok(count) => ("ok", Some(count)),
                    Outcome::Failed => ("failed", None),
                    Outcome::Overlapped => ("overlapped", None),
                };
                serde_json::json!({
                    "job": run.name,
                    "startedAt": run.started_at,
                    "durationMs": run.duration.as_millis() as u64,
                    "outcome": outcome,
                    "count": count,
                    "error": run.error,
                })
            })
            .collect();
        serde_json::json!({ "status": "ok", "jobs": runs })
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Strip CR/LF so a title or an error message from the database cannot forge extra log lines.
///
/// Lives here rather than beside any one job because every job that logs something a user or a
/// tracker chose the text of needs it.
pub fn sanitize(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

/// Run one tick of a job, recording what happened. Never panics out to the caller: a job that
/// fails is a logged failure, not a dead scheduler.
async fn run_once(job: &Job, history: &JobHistory) -> Outcome {
    let Ok(_guard) = job.running.try_lock() else {
        warn!(
            job = job.name,
            "previous run still going; skipping this tick"
        );
        history
            .record(JobRun {
                name: job.name,
                started_at: now_ms(),
                duration: Duration::ZERO,
                outcome: Outcome::Overlapped,
                error: None,
            })
            .await;
        return Outcome::Overlapped;
    };

    let started_at = now_ms();
    let started = Instant::now();
    // In a task of its own, so a panic in the body is this run failing rather than the end of the
    // job's loop. A set, because dropping it stops the body along with whoever was waiting for it.
    let mut body = tokio::task::JoinSet::new();
    let run = Arc::clone(&job.body);
    body.spawn(async move { run().await });
    let result = match body.join_next().await {
        Some(Ok(result)) => result,
        Some(Err(err)) => Err(anyhow::anyhow!("the job stopped unexpectedly: {err}")),
        None => Ok(0),
    };
    let duration = started.elapsed();

    let (outcome, error) = match result {
        Ok(count) => {
            if count > 0 {
                info!(
                    job = job.name,
                    count,
                    duration_ms = duration.as_millis() as u64,
                    "job done"
                );
            }
            (Outcome::Ok(count), None)
        }
        Err(err) => {
            let message = sanitize(&err.to_string());
            error!(job = job.name, error = %message, "job failed");
            (Outcome::Failed, Some(message))
        }
    };

    history
        .record(JobRun {
            name: job.name,
            started_at,
            duration,
            outcome,
            error,
        })
        .await;
    outcome
}

/// The registered jobs and their history.
#[derive(Default)]
pub struct Scheduler {
    jobs: Vec<Job>,
    history: Arc<JobHistory>,
}

impl Scheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// A scheduler whose runs are written through to the database as well as kept in memory.
    pub fn with_history(history: JobHistory) -> Self {
        Self {
            jobs: Vec::new(),
            history: Arc::new(history),
        }
    }

    pub fn register(&mut self, job: Job) -> &mut Self {
        self.jobs.push(job);
        self
    }

    pub fn history(&self) -> Arc<JobHistory> {
        Arc::clone(&self.history)
    }

    pub fn job_names(&self) -> Vec<&'static str> {
        self.jobs.iter().map(|job| job.name).collect()
    }

    /// Spawn every job on its schedule. Returns the spawned tasks so a caller can shut them down.
    ///
    /// Nothing runs immediately on startup: a job whose schedule says "every six hours at twenty
    /// past" should not fire because the process restarted at half past.
    pub fn spawn_all(&self) -> Vec<tokio::task::JoinHandle<()>> {
        self.jobs
            .iter()
            .cloned()
            .map(|job| {
                let history = Arc::clone(&self.history);
                info!(
                    job = job.name,
                    period_s = job.schedule.period().as_secs(),
                    "job registered"
                );
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(job.schedule.wait_from(now_secs())).await;
                        run_once(&job, &history).await;
                    }
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[tokio::test]
    async fn a_successful_run_is_recorded_with_its_count() {
        let history = JobHistory::default();
        let job = Job::new("import", Schedule::every_minutes(2), || async { Ok(3) });

        assert_eq!(run_once(&job, &history).await, Outcome::Ok(3));
        let runs = history.snapshot().await;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].name, "import");
        assert_eq!(runs[0].outcome, Outcome::Ok(3));
        assert!(runs[0].error.is_none());
    }

    #[tokio::test]
    async fn a_failing_job_is_recorded_and_does_not_escape() {
        let history = JobHistory::default();
        let job = Job::new("reaper", Schedule::every_minutes(10), || async {
            anyhow::bail!("download client unreachable\nsecond line")
        });

        assert_eq!(run_once(&job, &history).await, Outcome::Failed);
        let runs = history.snapshot().await;
        assert_eq!(runs[0].outcome, Outcome::Failed);
        // Newlines are stripped so an error cannot forge extra log lines.
        assert_eq!(
            runs[0].error.as_deref(),
            Some("download client unreachable second line")
        );
    }

    #[tokio::test]
    async fn a_job_that_panics_is_a_failed_run_and_runs_again() {
        let history = JobHistory::default();
        let runs = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&runs);
        let job = Job::new("import", Schedule::every_minutes(2), move || {
            let counter = Arc::clone(&counter);
            async move {
                assert!(counter.fetch_add(1, Ordering::SeqCst) > 0, "first run");
                Ok(1)
            }
        });

        assert_eq!(run_once(&job, &history).await, Outcome::Failed);
        assert!(history.snapshot().await[0].error.is_some());
        assert_eq!(run_once(&job, &history).await, Outcome::Ok(1));
    }

    #[tokio::test]
    async fn a_tick_arriving_while_the_last_one_runs_is_skipped_not_stacked() {
        let history = Arc::new(JobHistory::default());
        let started = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&started);
        let job = Job::new("grab", Schedule::every_minutes(5), move || {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;
                Ok(0)
            }
        });

        let first = {
            let (job, history) = (job.clone(), Arc::clone(&history));
            tokio::spawn(async move { run_once(&job, &history).await })
        };
        // Let the first run take the lock before the second tick arrives.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(run_once(&job, &history).await, Outcome::Overlapped);
        assert_eq!(first.await.expect("join"), Outcome::Ok(0));

        // The body ran once, not twice: a slow grab loop must not run concurrently with itself.
        assert_eq!(started.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_history_keeps_the_latest_run_of_each_job() {
        let history = JobHistory::default();
        let ok = Job::new("availability", Schedule::every_minutes(30), || async {
            Ok(1)
        });
        let failing = Job::new("upgrade-scan", Schedule::every_hours_at(6, 0), || async {
            anyhow::bail!("nope")
        });

        run_once(&ok, &history).await;
        run_once(&failing, &history).await;
        run_once(&ok, &history).await;

        let runs = history.snapshot().await;
        assert_eq!(runs.len(), 2, "one entry per job, not one per run");
        assert_eq!(runs[0].name, "availability");
        assert_eq!(runs[1].name, "upgrade-scan");
    }

    #[tokio::test]
    async fn the_health_json_reports_every_job_the_same_way() {
        let history = JobHistory::default();
        run_once(
            &Job::new("scan", Schedule::daily_at(3, 0), || async { Ok(7) }),
            &history,
        )
        .await;
        run_once(
            &Job::new("download", Schedule::daily_at(3, 30), || async {
                anyhow::bail!("quota")
            }),
            &history,
        )
        .await;

        let health = history.health_json().await;
        assert_eq!(health["status"], "ok");
        let jobs = health["jobs"].as_array().expect("jobs array");
        assert_eq!(jobs.len(), 2);
        // Sorted by name, so the shape is stable for anything reading it.
        assert_eq!(jobs[0]["job"], "download");
        assert_eq!(jobs[0]["outcome"], "failed");
        assert!(jobs[0]["count"].is_null());
        assert_eq!(jobs[1]["job"], "scan");
        assert_eq!(jobs[1]["outcome"], "ok");
        assert_eq!(jobs[1]["count"], 7);
    }

    #[test]
    fn registration_keeps_the_order_jobs_were_added_in() {
        let mut scheduler = Scheduler::new();
        scheduler
            .register(Job::new("grab", Schedule::every_minutes(5), || async {
                Ok(0)
            }))
            .register(Job::new("reaper", Schedule::every_minutes(10), || async {
                Ok(0)
            }));
        assert_eq!(scheduler.job_names(), ["grab", "reaper"]);
    }
}
