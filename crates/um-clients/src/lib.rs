//! HTTP clients for the services in this workspace.
//!
//! Phase 1 lands the indexer side: the [`indexer`] module holds the `IndexerClient` trait, the
//! generic Torznab/Newznab client every Torznab-shaped tracker shares, category resolution, and
//! the FlareSolverr wrapper. [`download`] holds the UMT torrent client, and [`tmdb`] the
//! episode-group transformations ahead of its Phase 2.2 client. [`notify`] sends the outbound
//! webhooks the automation fires when something becomes available, and [`trakt`] reads the lists an
//! import list can follow. OpenSubtitles lands in Phase 3.

pub mod download;
pub mod flaresolverr;
pub mod indexer;
pub mod notify;
pub mod openlibrary;
pub mod opensubtitles;
pub mod tmdb;
pub mod trakt;
pub mod webpush;
