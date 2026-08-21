//! um-automation: the grab pipeline, TV arc handling and the background jobs around them.
//!
//! Phase 2 territory. [`decide`] is the decision chain — which release to grab for a monitored
//! item, or why none was grabbed — built on the parse/rank port in `um-rank`. [`context`] is where
//! its inputs are loaded from the database, so the chain itself stays a pure function. [`jobs`] is
//! the background runner the pipeline hangs off, and [`schedule`] says when each job fires.
//! [`reap`] is the first of the job bodies: the one that clears out downloads that stalled.

pub mod context;
pub mod decide;
pub mod jobs;
pub mod reap;
pub mod schedule;

pub use context::{blocklist, gate_config, tier_table, ProfileContext};
pub use decide::{decide, Decision, DecisionInputs, ScoredCandidate, SkipReason};
pub use jobs::{Job, JobHistory, JobRun, Outcome, Scheduler};
pub use reap::{reap, ReapClient, ReapConfig, ReapTarget};
pub use schedule::Schedule;
