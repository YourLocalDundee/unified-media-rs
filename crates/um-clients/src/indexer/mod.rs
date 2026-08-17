//! Indexer clients.
//!
//! Port of `app/src/lib/indexer/` from the TS app, minus release-name parsing and ranking, which
//! are Phase 1.3 and gated on golden fixtures captured from the TS implementation. [`seam`]
//! documents exactly where that work plugs in.
//!
//! Shape of the module:
//!
//! * [`client::IndexerClient`] — one trait, one instance per configured `indexers` row.
//! * [`torznab::TorznabClient`] — the single generic implementation every Torznab/Newznab-shaped
//!   tracker shares, driven entirely by its row.
//! * [`registry::ClientRegistry`] — picks a client for a row; custom clients register per
//!   `search_type`.
//! * [`categories`] — the Newznab standard category tree and additive per-indexer widening.
//! * [`dedupe`] — identity-based dedup across indexers.
//! * [`infohash`] — hash normalisation and recovery, which dedup depends on.
//! * [`error::IndexerError`] — the crate's error type.

pub mod categories;
pub mod client;
pub mod dedupe;
pub mod error;
pub mod infohash;
pub mod registry;
pub mod seam;
pub mod torznab;
pub mod types;

pub use client::IndexerClient;
pub use dedupe::{dedupe_and_sort, DedupeMode};
pub use error::{IndexerError, Result};
pub use registry::{timeout_for_search_type, ClientRegistry};
pub use seam::{ReleaseRanker, SeederRanker};
pub use torznab::TorznabClient;
pub use types::{
    blank_indexer, HealthStatus, IndexerCategory, IndexerHealth, SearchParams, SearchResult,
    SubCategory,
};
