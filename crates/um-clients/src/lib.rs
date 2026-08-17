//! HTTP clients for the services in this workspace.
//!
//! Phase 1 lands the indexer side: the [`indexer`] module holds the `IndexerClient` trait, the
//! generic Torznab/Newznab client every Torznab-shaped tracker shares, category resolution, and
//! the FlareSolverr wrapper. UMT, TMDB and OpenSubtitles clients land in Phase 2/3.

pub mod flaresolverr;
pub mod indexer;
