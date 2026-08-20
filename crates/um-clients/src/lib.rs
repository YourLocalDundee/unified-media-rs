//! HTTP clients for the services in this workspace.
//!
//! Phase 1 lands the indexer side: the [`indexer`] module holds the `IndexerClient` trait, the
//! generic Torznab/Newznab client every Torznab-shaped tracker shares, category resolution, and
//! the FlareSolverr wrapper. The [`tmdb`] module holds the episode-group transformations ahead of
//! its Phase 2.2 client. UMT and OpenSubtitles land in Phase 2/3.

pub mod flaresolverr;
pub mod indexer;
pub mod tmdb;
