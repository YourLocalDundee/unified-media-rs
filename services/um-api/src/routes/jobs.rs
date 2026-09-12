//! Background jobs a request started: `GET /api/jobs/{id}`.
//!
//! The queue is **in-process**, as the reference's is: a map in memory, one job at a time, and
//! finished jobs dropped an hour after they end. Nothing is persisted, so a restart forgets
//! everything — which is the reference's behaviour and is fine for what this holds. A job is a
//! library scan or a subtitle sweep somebody kicked off and is watching finish; if the process
//! dies they start it again.
//!
//! **Nothing enqueues yet.** The two routes that create jobs — `POST /api/media/scan` and
//! `POST /api/subtitle/download` — belong to another group and are not ported. Until they are,
//! this route correctly answers 404 for every id, which is what an empty queue means. The registry
//! is here rather than waiting for them because the route is in this group's contract and a queue
//! it can read is what makes it real.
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
