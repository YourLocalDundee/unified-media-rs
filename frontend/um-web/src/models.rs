//! What the pages read from um-api, typed loosely: every field defaults, so a field um-api adds
//! or leaves out never breaks a page.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaItem {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub year: Option<i64>,
    pub overview: Option<String>,
    pub runtime_ticks: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub series_id: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub file_path: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub added_at: i64,
    pub episode_title: Option<String>,
    pub genres: Option<String>,
    pub vote_average: Option<f64>,
    pub absolute_episode_number: Option<i64>,
    /// `/api/media/resume` only.
    #[serde(rename = "positionTicks")]
    pub position_ticks: Option<i64>,
    /// `/api/media/resume` only: an episode's show.
    pub series: Option<SeriesBrief>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeriesBrief {
    pub title: String,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
}

impl MediaItem {
    /// The genre list, from the JSON text column.
    pub fn genre_list(&self) -> Vec<String> {
        self.genres
            .as_deref()
            .and_then(|g| serde_json::from_str(g).ok())
            .unwrap_or_default()
    }

    /// `S01E05`, when both numbers are known.
    pub fn episode_code(&self) -> Option<String> {
        Some(format!(
            "S{:02}E{:02}",
            self.season_number?, self.episode_number?
        ))
    }
}

/// A request, as `/api/requests` lists it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub id: i64,
    pub user_id: String,
    pub username: Option<String>,
    pub tmdb_id: i64,
    pub media_type: String,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub overview: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub request_type: Option<String>,
    pub preferred_release: Option<String>,
    pub request_method: Option<String>,
    pub language: Option<String>,
    pub audio_mode: Option<String>,
    pub scope_type: Option<String>,
    pub scope_seasons: Option<String>,
    pub scope_episodes: Option<String>,
    pub scope_label: Option<String>,
    pub quality_profile_id: Option<i64>,
}

/// A torrent, as UMT's qBittorrent-shaped `/torrents/info` returns it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Torrent {
    pub hash: String,
    pub name: String,
    pub size: f64,
    pub total_size: f64,
    pub progress: f64,
    pub dlspeed: f64,
    pub upspeed: f64,
    pub num_seeds: i64,
    pub num_leechs: i64,
    pub eta: i64,
    pub state: String,
    pub category: String,
    pub tags: String,
    pub ratio: f64,
    pub added_on: i64,
    pub completion_on: i64,
    pub save_path: String,
    pub downloaded: f64,
    pub uploaded: f64,
    pub priority: i64,
}

/// The reference's `getTorrentStateLabel`.
pub fn torrent_state_label(state: &str) -> String {
    match state {
        "error" => "Error",
        "missingFiles" => "Missing Files",
        "uploading" => "Seeding",
        "pausedUP" | "pausedDL" => "Paused",
        "queuedUP" | "queuedDL" => "Queued",
        "stalledUP" | "stalledDL" => "Stalled",
        "checkingUP" | "checkingDL" => "Checking",
        "forcedUP" => "Forced Upload",
        "allocating" => "Allocating",
        "downloading" => "Downloading",
        "metaDL" | "forcedMetaDL" => "Fetching Metadata",
        "forcedDL" => "Forced DL",
        "checkingResumeData" => "Resuming",
        "moving" => "Moving",
        "unknown" => "Unknown",
        "stoppedDL" | "stoppedUP" => "Stopped",
        other => return other.to_owned(),
    }
    .to_owned()
}

/// The reference's `getTorrentStateColor`, as the text class its pages map it to.
pub fn torrent_state_class(state: &str) -> &'static str {
    match state {
        "downloading" | "forcedDL" | "metaDL" | "forcedMetaDL" => {
            "text-blue-400 [[data-theme=light]_&]:text-blue-700"
        }
        "uploading" | "forcedUP" | "stalledUP" => {
            "text-green-400 [[data-theme=light]_&]:text-green-700"
        }
        "error" | "missingFiles" => "text-red-400 [[data-theme=light]_&]:text-red-700",
        "checkingDL" | "checkingUP" | "checkingResumeData" | "allocating" | "moving"
        | "stalledDL" => "text-yellow-400 [[data-theme=light]_&]:text-yellow-800",
        _ => "text-muted-foreground",
    }
}

/// The status badge every request list uses: variant and label.
pub fn request_status(status: &str) -> (&'static str, String) {
    match status {
        "pending" => ("warning", "Pending".into()),
        "approved" => ("success", "Approved".into()),
        "available" => ("success", "Available".into()),
        "declined" => ("error", "Declined".into()),
        "downloading" => ("info", "Downloading".into()),
        "failed" => ("error", "Failed".into()),
        other => ("default", other.to_owned()),
    }
}
