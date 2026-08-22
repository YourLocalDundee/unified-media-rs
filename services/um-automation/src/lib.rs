//! um-automation: the grab pipeline, TV arc handling and the background jobs around them.
//!
//! Phase 2 territory. [`mod@decide`] is the decision chain — which release to grab for a monitored
//! item, or why none was grabbed — built on the parse/rank port in `um-rank`. [`context`] is where
//! its inputs are loaded from the database, so the chain itself stays a pure function. The
//! background runner the pipeline hangs off, and the schedules that say when each job fires, are
//! in the shared `um-jobs` crate — they were here until `um-media` needed the same machinery.
//! The job bodies live beside them: [`grab`] is the loop that finds a release for everything that
//! wants one, [`mod@reap`] clears out downloads that stalled, and
//! [`availability`] notices the ones that landed, and [`upgrade`] replaces a copy that is worse
//! than the profile asked for, and [`collections`] follows a franchise so its films arrive on
//! their own, as does [`import_lists`] for a list somebody else keeps. [`import`] gets a finished download into the library, and [`auto_delete`] gives back
//! the slot a quick request borrowed. [`client`] and [`notify`] are the seams they
//! reach the outside world through.

pub mod auto_delete;
pub mod availability;
pub mod client;
pub mod collections;
pub mod config;
pub mod context;
pub mod decide;
pub mod dedupe;
pub mod grab;
pub mod import;
pub mod import_lists;
pub mod notify;
pub mod paths;
pub mod reap;
pub mod scan;
pub mod upgrade;

pub use availability::check_availability;
pub use client::{TorrentLister, TorrentMover, TorrentPurger, TorrentRemover};
pub use collections::sync_all as sync_collections;
pub use config::Config;
pub use context::{blocklist, gate_config, tier_table, ProfileContext};
pub use decide::{decide, Decision, DecisionInputs, ScoredCandidate, SkipReason};
pub use dedupe::pick_winner;
pub use grab::run as grab_wanted;
pub use import::Importer;
pub use import_lists::sync_all as sync_import_lists;
pub use notify::NotifySink;
pub use paths::{MediaKind, MediaRoots};
pub use reap::{reap, ReapConfig, ReapTarget};
pub use scan::LibraryScanner;
pub use um_jobs::Schedule;
pub use um_jobs::{Job, JobHistory, JobRun, Outcome, Scheduler};
pub use upgrade::{is_upgrade, meets_cutoff, QualitySnapshot, UpgradePlan, UpgradeSkip};
