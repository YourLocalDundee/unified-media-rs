//! um-indexer — the indexer aggregation service (Phase 1).
//!
//! The service owns the resilience layer: bounded-concurrency fan-out, per-indexer timeouts, and a
//! circuit breaker per indexer. The clients it fans out to live in `um-clients`, and the
//! `indexers` rows it reads come from `um-db`.
//!
//! Release-name parsing and ranking (Phase 1.3) are not here and not in `um-clients`; see
//! `um_clients::indexer::seam` for the trait they plug into.

pub mod breaker;
pub mod fanout;
pub mod metrics;
pub mod routes;

pub use fanout::{FanOut, IndexerOutcome, IndexerReport, SearchOutcome};
pub use routes::{router, AppState};
