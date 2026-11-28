//! Background jobs a request started: `GET /api/jobs/{id}`.
//!
//! The queue is **in-process**, as the reference's is: a map in memory, one job at a time, and
//! finished jobs dropped an hour after they end. Nothing is persisted, so a restart forgets
//! everything — which is the reference's behaviour and is fine for what this holds. A job is a
//! library scan or a subtitle sweep somebody kicked off and is watching finish; if the process
//! dies they start it again.
//!
//! Two routes create jobs: `POST /api/media/scan` and `POST /api/subtitle/download`, through
//! [`JobRegistry::enqueue`].
//!
//! ### The id is not the gate
//!
//! Job ids are unguessable, and that is still not enough: a job carries scan and download results.
//! A caller sees their own jobs, an admin sees any, and anyone else gets the **404** a missing job
//! gets — never a 403, which would confirm the id exists.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use std::sync::Arc;
use um_auth::extract::RequireUser;
use um_auth::middleware::now_ms;

use crate::routes::account::Refusal;
use crate::routes::error;
use crate::state::AppState;

/// A finished job is kept an hour, then dropped.
const JOB_TTL_MS: i64 = 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Queued,
    Running,
    Done,
    Failed,
}

impl JobStatus {
    fn is_finished(self) -> bool {
        matches!(self, JobStatus::Done | JobStatus::Failed)
    }
}

/// One job, in the shape the client polls.
#[derive(Debug, Clone, Serialize)]
pub struct JobRecord {
    pub id: String,
    pub label: String,
    /// Who started it. Reads are owner-or-admin.
    #[serde(rename = "userId")]
    pub user_id: String,
    pub status: JobStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(rename = "queuedAt")]
    pub queued_at: i64,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(rename = "finishedAt", skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

/// The in-process job table.
///
/// A `Mutex` rather than anything cleverer: the map is touched once per enqueue and once per poll,
/// and a lock held for a map lookup is not a contention story. A poisoned lock is recovered from
/// rather than propagated — a panic in some other handler must not make every job unreadable.
#[derive(Debug, Default)]
pub struct JobRegistry {
    jobs: Mutex<HashMap<String, JobRecord>>,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a job. Returns what was stored.
    ///
    /// Expired jobs are swept here rather than on a timer, so the map cannot grow without someone
    /// asking it to — the reference does the same.
    pub fn insert(&self, record: JobRecord, now: i64) -> JobRecord {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.retain(|_, job| {
            !job.status.is_finished() || job.finished_at.unwrap_or(0) >= now - JOB_TTL_MS
        });
        jobs.insert(record.id.clone(), record.clone());
        record
    }

    pub fn get(&self, id: &str) -> Option<JobRecord> {
        self.jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }
}

/// Runs queued jobs one at a time, as the reference's queue does (`MAX_CONCURRENCY = 1`): a library
/// scan and a subtitle sweep both walk the whole library, and two at once only fight over the disk.
static RUN_ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl JobRegistry {
    fn update(&self, id: &str, change: impl FnOnce(&mut JobRecord)) {
        if let Some(job) = self
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(id)
        {
            change(job);
        }
    }

    /// Queue `work` under `label` for `user_id` and return the record as it stands now (queued).
    ///
    /// The work runs on its own task; the record moves to `running`, then `done` with the result
    /// or `failed` with the error text, which is what `GET /api/jobs/{id}` reports.
    pub fn enqueue<F, Fut>(self: &Arc<Self>, label: &str, user_id: &str, work: F) -> JobRecord
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<serde_json::Value, String>> + Send + 'static,
    {
        let id = new_job_id();
        let record = self.insert(queued(id.clone(), label, user_id), now_ms());
        let registry = Arc::clone(self);
        tokio::spawn(async move {
            let _turn = RUN_ONE_AT_A_TIME.lock().await;
            registry.update(&id, |job| {
                job.status = JobStatus::Running;
                job.started_at = Some(now_ms());
            });
            let outcome = work().await;
            registry.update(&id, |job| {
                match outcome {
                    Ok(value) => {
                        job.status = JobStatus::Done;
                        job.result = Some(value);
                    }
                    Err(err) => {
                        job.status = JobStatus::Failed;
                        job.error = Some(err);
                    }
                }
                job.finished_at = Some(now_ms());
            });
        });
        record
    }
}

/// 16 hex characters, the reference's `randomBytes(8).toString('hex')`.
fn new_job_id() -> String {
    use std::fmt::Write;
    let bytes: [u8; 8] = rand::random();
    bytes.iter().fold(String::with_capacity(16), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/api/jobs/{id}", get(detail))
}

async fn detail(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Path(id): Path<String>,
) -> Response {
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let Some(job) = state.jobs.get(&id) else {
        return not_found();
    };
    // Somebody else's job and a job that does not exist are the same answer.
    if !session.is_admin() && job.user_id != session.user_id {
        return not_found();
    }
    Json(job).into_response()
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Job not found")
}

/// A job record for something starting now.
pub fn queued(
    id: impl Into<String>,
    label: impl Into<String>,
    user_id: impl Into<String>,
) -> JobRecord {
    JobRecord {
        id: id.into(),
        label: label.into(),
        user_id: user_id.into(),
        status: JobStatus::Queued,
        result: None,
        error: None,
        queued_at: now_ms(),
        started_at: None,
        finished_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(id: &str, finished_at: i64) -> JobRecord {
        JobRecord {
            status: JobStatus::Done,
            finished_at: Some(finished_at),
            ..queued(id, "media-scan", "u1")
        }
    }

    #[test]
    fn a_job_can_be_read_back() {
        let registry = JobRegistry::new();
        registry.insert(queued("abc", "media-scan", "u1"), 1_000);
        assert_eq!(registry.get("abc").expect("job").label, "media-scan");
        assert!(registry.get("nope").is_none());
    }

    #[test]
    fn a_finished_job_is_dropped_after_its_hour() {
        let registry = JobRegistry::new();
        let now = 10 * JOB_TTL_MS;
        registry.insert(finished("old", now - JOB_TTL_MS - 1), now);
        registry.insert(finished("fresh", now - 1), now);

        // The sweep runs on insert, so adding the second is what clears the first.
        registry.insert(queued("newest", "media-scan", "u1"), now);
        assert!(registry.get("old").is_none());
        assert!(registry.get("fresh").is_some());
    }

    #[test]
    fn an_unfinished_job_is_never_swept() {
        let registry = JobRegistry::new();
        let now = 10 * JOB_TTL_MS;
        // Queued long ago and still waiting: it has no `finished_at`, and a long queue is not a
        // reason to forget what someone is waiting for.
        registry.insert(queued("waiting", "media-scan", "u1"), 0);
        registry.insert(queued("other", "media-scan", "u1"), now);
        assert!(registry.get("waiting").is_some());
    }
}
