//! Compile-time-checked reads against the baseline schema.
//!
//! Every query in here goes through `sqlx::query_as!` / `query_scalar!`, so the column list,
//! types and nullability are verified against the real schema when the crate is built. The
//! verified metadata is committed under `.sqlx/`, which means CI never needs a database.
//!
//! To add or change a query you need a database to check it against, plus a refresh of the
//! committed metadata. `cargo sqlx prepare` does both, but sqlx-cli is not in the build image, so
//! the equivalent is to point the macros at a scratch database and let them write the cache
//! themselves:
//!
//! ```text
//! sqlite3 target/dev.db < migrations/20260816000000_baseline.sql
//! DATABASE_URL=sqlite:///abs/path/target/dev.db SQLX_OFFLINE_DIR=/abs/path/.sqlx \
//!   cargo check --workspace --all-targets
//! ```
//!
//! `--all-targets` matters: the queries inside `#[cfg(test)]` code need entries too. Delete
//! `.sqlx/` first if a query was removed, since stale files are not pruned.
//!
//! Two SQLite facts show up all over these queries:
//!
//! * `INTEGER PRIMARY KEY` and `TEXT PRIMARY KEY` columns are reported as nullable, because
//!   SQLite's legacy file format allows a NULL in a non-INTEGER primary key. Hence the `!`
//!   overrides on `id` columns.
//! * A column with a DEFAULT but no NOT NULL is genuinely nullable, and is modelled that way
//!   rather than papered over with a `!`.

pub mod account;
pub mod admin;
pub mod automation_admin;
pub mod books;
pub mod collections;
pub mod grab_blocklist;
pub mod grab_history;
pub mod grab_results;
pub mod import_lists;
pub mod indexers;
pub mod library;
pub mod media;
pub mod media_requests;
pub mod monitored_items;
pub mod pending_upgrades;
pub mod push;
pub mod quality;
pub mod rate_limits;
pub mod requests_api;
pub mod settings;
pub mod subtitles;
pub mod users;
pub mod watch;
