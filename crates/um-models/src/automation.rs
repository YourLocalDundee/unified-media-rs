//! The grab pipeline tables — Phase 2 (um-automation) works almost entirely out of these.

use serde::{Deserialize, Serialize};

/// `monitored_items` — one row per thing the automation is trying to acquire.
///
/// A TV show can hold several rows (per-season or per-episode fan-out), which is why the unique
/// index is `(tmdb_id, type, scope_key)` rather than `(tmdb_id, type)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct MonitoredItem {
    pub id: i64,
    pub tmdb_id: Option<i64>,
    pub tvdb_id: Option<i64>,
    /// CHECK: `movie` | `tv`.
    #[sqlx(rename = "type")]
    pub r#type: String,
    pub title: String,
    pub year: Option<i64>,
    pub quality_profile_id: i64,
    /// Empty string when unset, never NULL.
    pub root_path: String,
    /// 0/1.
    pub monitored: i64,
    /// CHECK: `wanted` | `grabbing` | `grabbed` | `imported` | `ignored` | `failed`.
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Starts the 48h auto-delete timer for quick requests.
    pub download_completed_at: Option<i64>,
    /// `full` | `seasons` | `episodes`. Nullable with a default, so old rows can be NULL.
    pub scope_type: Option<String>,
    /// JSON `number[]`.
    pub scope_seasons: Option<String>,
    /// JSON `number[]`.
    pub scope_episodes: Option<String>,
    /// 0/1, nullable.
    pub monitor_future: Option<i64>,
    /// `any` = no constraint, otherwise an ISO 639-1 code (hard filter).
    pub language: String,
    /// Human arc/saga name for a TMDB episode-group grab, e.g. "Impel Down".
    pub scope_label: Option<String>,
    /// Scope discriminator for the unique index; `computeScopeKey()` in the old app.
    pub scope_key: String,
    /// `any` | `dub` | `sub`. Soft preference only.
    pub audio_mode: String,
    /// NULL = the upgrade scan has never looked at this item.
    pub last_upgrade_scan_at: Option<i64>,
    /// JSON `string[]` of TMDB AKA titles, used as grabber fallback searches.
    pub alternative_titles: Option<String>,
}

/// `grab_history` — every torrent handed to the download client.
///
/// `superseded_at` is the one-grab-per-item marker: a non-NULL value means the duplicate resolver
/// killed this torrent in favour of another. Any "latest grab for this item" lookup must filter
/// `superseded_at IS NULL`, or a deleted release still wins `MAX(grabbed_at)` and strands the item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct GrabHistory {
    pub id: i64,
    /// `monitored_items.id`. No FK constraint exists on this column.
    pub item_id: i64,
    /// Indexer name at grab time, not an id.
    pub indexer: String,
    pub release_title: String,
    pub info_hash: String,
    pub grabbed_at: i64,
    /// `pending` | `imported` | `failed`.
    pub import_status: String,
    pub superseded_at: Option<i64>,
}

/// `grab_results` — the candidate set and outcome of one search attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct GrabResult {
    pub id: i64,
    pub monitored_item_id: i64,
    pub searched_at: i64,
    /// JSON array of scored candidates.
    pub candidates: String,
    /// NULL when nothing was grabbed.
    pub selected_hash: Option<String>,
    pub total_found: i64,
    /// NULL = a grab happened. Otherwise `no_results` | `scope_mismatch` | `language_mismatch` |
    /// `quality_reject` | `degenerate_scope`.
    pub skip_reason: Option<String>,
}

/// `grab_blocklist` — releases that must never be auto-grabbed again, keyed by lowercased hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct GrabBlocklistEntry {
    pub info_hash: String,
    pub title: Option<String>,
    pub reason: Option<String>,
    pub blocked_at: i64,
}

/// `pending_upgrades` — one row per in-flight or finished upgrade-until-cutoff replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct PendingUpgrade {
    pub id: i64,
    pub item_id: i64,
    pub tmdb_id: i64,
    pub media_type: String,
    pub old_info_hash: Option<String>,
    /// JSON array of file paths superseded by the upgrade.
    pub old_file_paths: String,
    /// Packed quality snapshot, kept for logging only.
    pub old_score: i64,
    pub new_info_hash: String,
    pub new_release: String,
    /// `pending` | `completed` | `failed`.
    pub status: String,
    pub created_at: i64,
    pub completed_at: Option<i64>,
}

/// `release_seen_timestamps` — first-seen time per (item, release), backing the delay gate.
/// Written with INSERT OR IGNORE, so the timestamp is immutable once set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct ReleaseSeenTimestamp {
    pub id: i64,
    pub monitored_item_id: i64,
    pub release_guid: String,
    pub first_seen_at: i64,
}
