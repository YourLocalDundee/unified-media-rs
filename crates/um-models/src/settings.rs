//! `app_settings` — the admin-tunable key/value store, read live by the cron jobs.

use serde::{Deserialize, Serialize};

/// One setting. Values are always TEXT, including numbers and 0/1 flags
/// (`auto_approve`, `reaper_metadata_minutes`, the `monitor_upgrade_defaults_v1` migration marker).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct AppSetting {
    pub key: String,
    pub value: String,
}
