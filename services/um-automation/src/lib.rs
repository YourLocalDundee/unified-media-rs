//! um-automation: the grab pipeline, TV arc handling and the background jobs around them.
//!
//! Phase 2 territory. [`decide`] is the decision chain — which release to grab for a monitored
//! item, or why none was grabbed — built on the parse/rank port in `um-rank`. [`context`] is where
//! its inputs are loaded from the database, so the chain itself stays a pure function.

pub mod context;
pub mod decide;

pub use context::{blocklist, gate_config, tier_table, ProfileContext};
pub use decide::{decide, Decision, DecisionInputs, ScoredCandidate, SkipReason};
