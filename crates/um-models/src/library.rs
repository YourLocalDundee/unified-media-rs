//! The `media_*` tables: the scanned library, per-user watch state, and user requests.

use serde::{Deserialize, Serialize};

/// `media_items` — one row per scanned library entry.
///
/// Series rows are FK targets only and have `file_path = NULL`; nothing may build a `/play/{id}`
/// link for `type = 'series'`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct MediaItem {
    /// UUID.
    pub id: String,
    /// CHECK: `movie` | `episode` | `series` | `season`.
    #[sqlx(rename = "type")]
    pub r#type: String,
    pub title: String,
    pub sort_title: Option<String>,
    pub year: Option<i64>,
    pub overview: Option<String>,
    /// Duration in 100-nanosecond ticks.
    pub runtime_ticks: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub tvdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    /// `media_items.id` of the parent series, for episode and season rows.
    pub series_id: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    /// Absolute path to the media file. NULL for series/season containers.
    pub file_path: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub added_at: i64,
    pub updated_at: i64,
    pub scanned_at: Option<i64>,
    pub episode_title: Option<String>,
    /// JSON `string[]`.
    pub genres: Option<String>,
    pub popularity: Option<f64>,
    pub vote_average: Option<f64>,
    pub vote_count: Option<i64>,
    /// Flat cross-season episode index, recomputed by the scanner. Used for shows that
    /// OpenSubtitles files under season 1 with absolute numbering.
    pub absolute_episode_number: Option<i64>,
    /// Series rows only: NULL = undetermined, `season`, or `absolute`.
    pub subtitle_numbering: Option<String>,
}

/// `media_watch_state` — resume position and played flag, one row per (user, media).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct MediaWatchState {
    pub id: i64,
    pub user_id: String,
    /// `media_items.id`.
    pub media_id: String,
    /// The single source of truth for playback progress, in 100-nanosecond ticks.
    pub position_ticks: i64,
    /// 0/1.
    pub played: i64,
    pub play_count: i64,
    pub last_played: Option<i64>,
    pub updated_at: i64,
}

/// `media_requests` — a user's request, and the bridge into `monitored_items` on approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct MediaRequest {
    pub id: i64,
    pub user_id: String,
    pub tmdb_id: i64,
    /// CHECK: `movie` | `tv`.
    pub media_type: String,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub overview: Option<String>,
    /// JSON `number[]`.
    pub seasons: Option<String>,
    /// CHECK: `pending` | `approved` | `declined` | `available` | `expired`.
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// `quick` | `longterm`. Nullable with a default.
    pub request_type: Option<String>,
    /// 0/1, nullable.
    pub auto_approved: Option<i64>,
    pub auto_delete_at: Option<i64>,
    pub available_at: Option<i64>,
    /// TMDB release date as TEXT, not a timestamp.
    pub release_date: Option<String>,
    /// JSON of the release picked in the torrent picker modal.
    pub preferred_release: Option<String>,
    /// `auto-pick` | `interactive`.
    pub request_method: String,
    /// `any` = no constraint, otherwise an ISO 639-1 code.
    pub language: String,
    /// `any` | `dub` | `sub`.
    pub audio_mode: String,
    /// `full` | `seasons` | `episodes`. Nullable with a default.
    pub scope_type: Option<String>,
    /// JSON `number[]`.
    pub scope_seasons: Option<String>,
    /// JSON `number[]`.
    pub scope_episodes: Option<String>,
    /// 0/1, nullable.
    pub monitor_future: Option<i64>,
    pub scope_label: Option<String>,
    /// NULL means "use the default profile" (id 1, `Any`).
    pub quality_profile_id: Option<i64>,
}
