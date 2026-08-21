//! Indexer clients.
//!
//! Port of `app/src/lib/indexer/` from the TS app. Release-name parsing and ranking landed in
//! Phase 1.3 and live in `um-rank`; [`rank`] is the stage that plugs them into a search, and
//! [`seam`] documents the boundary they plug in at.
//!
//! Shape of the module:
//!
//! * [`client::IndexerClient`] — one trait, one instance per configured `indexers` row.
//! * [`torznab::TorznabClient`] — the single generic implementation every Torznab/Newznab-shaped
//!   tracker shares, driven entirely by its row.
//! * [`registry::ClientRegistry`] — picks a client for a row; custom clients register per
//!   `search_type`.
//! * [`categories`] — the Newznab standard category tree and additive per-indexer widening.
//! * [`adapters`] — the native (non-Torznab) sources, each split into a pure URL builder and a
//!   pure parser so the captured corpus can replay them.
//! * [`dedupe`] — identity-based dedup across indexers.
//! * [`rank`] — quality ordering and title-similarity dedup, the stage that reads release names.
//! * [`infohash`] — hash normalisation and recovery, which dedup depends on.
//! * [`error::IndexerError`] — the crate's error type.

pub mod adapters;
pub mod categories;
pub mod client;
pub mod dedupe;
pub mod error;
pub mod infohash;
pub mod rank;
pub mod registry;
pub mod seam;
pub mod service;
pub mod torznab;
pub mod types;

pub use client::IndexerClient;
pub use dedupe::{dedupe_and_sort, DedupeMode};
pub use error::{IndexerError, Result};
pub use rank::QualityRanker;
pub use registry::{timeout_for_search_type, ClientRegistry};
pub use seam::{ReleaseRanker, SeederRanker};
pub use service::{IndexerService, Ranking, ServiceError};
pub use torznab::TorznabClient;
pub use types::{
    blank_indexer, HealthStatus, IndexerCategory, IndexerHealth, SearchParams, SearchResult,
    SubCategory,
};
