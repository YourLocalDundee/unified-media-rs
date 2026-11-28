//! Row structs for the unified-media SQLite schema.
//!
//! Every struct here mirrors a table in `migrations/20260816000000_baseline.sql`, which is the
//! live production schema. Field names, order, types and nullability follow the columns exactly,
//! so a struct can round-trip a row without a translation layer.
//!
//! Two conventions worth knowing before adding to this crate:
//!
//! * **Timestamps are `i64` unix milliseconds.** The old app stores `Date.now()` in plain INTEGER
//!   columns. No chrono/time conversion happens at this layer; a service that wants a real date
//!   type converts at its own boundary.
//! * **Booleans are `i64` 0/1, not `bool`.** The columns are INTEGER and the existing JSON API
//!   emits `0`/`1`. Serializing `true`/`false` from these structs would silently change the API
//!   contract the conversion is supposed to preserve.
//!
//! A few `TEXT PRIMARY KEY` columns (`users.id`, `media_items.id`, `sessions.id`,
//! `app_settings.key`, `grab_blocklist.info_hash`) report `notnull = 0` in SQLite because a
//! non-INTEGER primary key does not imply NOT NULL in the legacy file format. They are modelled
//! as non-optional `String`, since nothing in the app writes a NULL id.

pub mod auth;
pub mod automation;
pub mod indexer;
pub mod library;
pub mod quality;
pub mod settings;

pub use auth::{Session, SessionWithUser, User};
pub use automation::{
    GrabBlocklistEntry, GrabHistory, GrabResult, MonitoredItem, PendingUpgrade,
    ReleaseSeenTimestamp,
};
pub use indexer::Indexer;
pub use library::{MediaItem, MediaRequest, MediaWatchState};
pub use quality::{CustomFormat, QualityProfile, QualityProfileFormat, QualityTier};
pub use settings::AppSetting;
