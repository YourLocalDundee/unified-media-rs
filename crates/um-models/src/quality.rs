//! The quality system: profiles, custom formats, and the release-quality ladder.

use serde::{Deserialize, Serialize};

/// `quality_profiles` — hard conditions plus the scoring knobs the decision engine reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct QualityProfile {
    pub id: i64,
    pub name: String,
    /// JSON array of conditions, e.g. `[{"type":"resolution","value":"1080p","required":true}]`.
    pub conditions: String,
    /// 0/1. Defaults off; the `monitor_upgrade_defaults_v1` one-shot flipped every existing row to 0.
    pub upgrade_allowed: i64,
    /// `quality_tiers.id` at which upgrading stops. NULL = no cutoff.
    pub cutoff_quality_id: Option<i64>,
    pub min_format_score: i64,
    pub cutoff_format_score: i64,
    /// `any` = no constraint, otherwise an ISO 639-1 code.
    pub language: String,
    /// NULL = admin-shared profile visible to everyone; non-NULL = private to that user.
    pub user_id: Option<String>,
    /// A release first seen fewer than this many minutes ago is skipped. 0 = grab immediately.
    pub delay_minutes: i64,
    /// `any` | `dub` | `sub`. Soft preference only.
    pub audio_mode: String,
}

/// `quality_profile_formats` — join row scoring one custom format inside one profile.
/// Composite primary key `(profile_id, format_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct QualityProfileFormat {
    pub profile_id: i64,
    pub format_id: i64,
    pub score: i64,
}

/// `quality_tiers` — the seeded release-quality ladder (19 rows, ids 1..19).
/// `id` is a plain INTEGER PRIMARY KEY with no AUTOINCREMENT: the ids are meaningful and seeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct QualityTier {
    pub id: i64,
    /// Canonical name, e.g. `Bluray-1080p-Remux`.
    pub name: String,
    /// Display label. Seeded identical to `name`.
    pub label: String,
    /// Ladder position; higher wins. Not unique (WEBRip-480p and WEBDL-480p both weigh 3).
    pub weight: i64,
}

/// `custom_formats` — named spec sets that score a release title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct CustomFormat {
    pub id: i64,
    pub name: String,
    /// JSON array of specs.
    pub specs: String,
}
