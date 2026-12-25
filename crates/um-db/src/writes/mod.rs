//! The writes the automation service makes.
//!
//! Everything in [`crate::queries`] is a read. These are the writes Phase 2 makes against the
//! side's own database, and each one is written so that losing a race is an ordinary answer rather
//! than an error.

pub mod account;
pub mod admin;
pub mod auth;
pub mod collections;
pub mod grab_blocklist;
pub mod grab_history;
pub mod grab_results;
pub mod import_lists;
pub mod indexers;
pub mod job_runs;
pub mod media;
pub mod media_requests;
pub mod monitored_items;
pub mod pending_upgrades;
pub mod quality;
pub mod rate_limits;
pub mod release_seen;
pub mod requests_api;
pub mod sessions;
pub mod settings;
pub mod watch;
