//! Running background jobs on a schedule, and remembering what they did.
//!
//! Shared rather than living in one service, because every service in this workspace that has
//! background work wants the same three things and there is no reason for them to differ:
//! [`Schedule`] says when a job fires, [`Scheduler`] runs the registered jobs without letting one
//! failure or one slow tick affect another, and [`JobHistory`] records each run to `job_runs` so
//! the record outlives the restart that is usually what you are investigating.
//!
//! It started inside `um-automation` and was moved here when `um-media` needed the same thing.
//! Nothing about it is automation-specific: a job is a name, a schedule, and an async body that
//! returns a count.

pub mod jobs;
pub mod schedule;

pub use jobs::{sanitize, Job, JobHistory, JobRun, Outcome, Scheduler};
pub use schedule::{Schedule, Weekday};
