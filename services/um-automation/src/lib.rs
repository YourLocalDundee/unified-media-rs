//! um-automation: the grab pipeline, TV arc handling and the background jobs around them.
//!
//! Phase 2 territory. The decision chain — which release to grab for a monitored item, or why
//! none was grabbed — is in the shared `um-grab` crate, along with the queries that load its
//! inputs; it was here until `um-api`'s grab-confirmation routes needed the same pipeline. The
//! background runner the pipeline hangs off, and the schedules that say when each job fires, are
//! in the shared `um-jobs` crate — they were here until `um-media` needed the same machinery.
//! The job bodies live beside them: [`grab`] is the loop that finds a release for everything that
//! wants one, [`mod@reap`] clears out downloads that stalled, and
//! [`availability`] notices the ones that landed, and [`upgrade`] replaces a copy that is worse
//! than the profile asked for. Following a franchise so its films arrive on their own is the
//! `um-collections` crate, which moved out when `um-api` grew the manual sync an admin reaches
//! for; [`import_lists`] still lives here and does the same job for a list somebody else keeps. [`import`] gets a finished download into the library, and [`auto_delete`] gives back
//! the slot a quick request borrowed. [`client`] and [`notify`] are the seams they
//! reach the outside world through.

pub mod auto_delete;
pub mod availability;
pub mod books;
pub mod client;
pub mod config;
pub mod dedupe;
pub mod grab;
pub mod import;
pub mod import_lists;
pub mod maintenance;
pub mod notify;
pub mod reap;
pub mod scan;
pub mod upgrade;

pub use availability::check_availability;
pub use client::{TorrentLister, TorrentMover, TorrentPurger, TorrentRemover};
pub use config::Config;
pub use dedupe::pick_winner;
pub use grab::run as grab_wanted;
pub use import::Importer;
pub use import_lists::sync_all as sync_import_lists;
pub use notify::NotifySink;
pub use reap::{reap, ReapConfig, ReapTarget};
pub use scan::LibraryScanner;
pub use um_collections::sync_all as sync_collections;
pub use um_grab::context::{blocklist, gate_config, tier_table, ProfileContext};
pub use um_grab::decide::{decide, Decision, DecisionInputs, ScoredCandidate, SkipReason};
pub use um_jobs::Schedule;
pub use um_jobs::{Job, JobHistory, JobRun, Outcome, Scheduler};
pub use um_storage::{MediaKind, MediaRoots};
pub use upgrade::{is_upgrade, meets_cutoff, QualitySnapshot, UpgradePlan, UpgradeSkip};
