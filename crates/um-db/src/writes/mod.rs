//! The writes the automation service makes.
//!
//! Everything in [`crate::queries`] is a read: the TS app owns every write until a phase cuts over.
//! These are the exceptions Phase 2 needs, and each one is written so that losing a race is an
//! ordinary answer rather than an error.

pub mod collections;
pub mod grab_blocklist;
pub mod grab_history;
pub mod import_lists;
pub mod job_runs;
pub mod media;
pub mod media_requests;
pub mod monitored_items;
pub mod pending_upgrades;
