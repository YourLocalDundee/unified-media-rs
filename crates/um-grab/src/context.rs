//! Loading everything [`mod@crate::decide`] needs out of the database.
//!
//! The decision chain takes its inputs rather than querying for them, so this is where the queries
//! live: one place, run once per item, instead of a query per candidate buried in the chain.

use std::collections::HashSet;

use um_db::queries;
use um_db::SqlitePool;
use um_rank::{GateConfig, MediaType, ProfileFormat, TierTable};

/// Gate defaults, matching the old app. A size cap of 0 disables that cap.
const DEFAULT_MIN_SEEDERS: i64 = 1;
const DEFAULT_MAX_SIZE_MOVIE_GB: i64 = 100;
const DEFAULT_MAX_SIZE_TV_GB: i64 = 200;
const GB: i64 = 1024 * 1024 * 1024;

/// The profile a decision scores against, loaded and owned.
pub struct ProfileContext {
    pub id: i64,
    /// The `conditions` column verbatim; the decision parses it and treats malformed JSON as none.
    pub conditions: String,
    pub delay_minutes: i64,
    pub language: String,
    pub audio_mode: String,
    pub formats: Vec<ProfileFormat>,
}

impl ProfileContext {
    /// Load a profile and its custom formats.
    ///
    /// A profile id that no longer exists falls back to one that matches anything, because a
    /// deleted profile must not leave an item permanently unable to be grabbed.
    pub async fn load(pool: &SqlitePool, profile_id: i64) -> um_db::Result<Self> {
        let Some(profile) = queries::quality::profile_by_id(pool, profile_id).await? else {
            return Ok(Self {
                id: 0,
                conditions: "[]".to_string(),
                delay_minutes: 0,
                language: "any".to_string(),
                audio_mode: "any".to_string(),
                formats: Vec::new(),
            });
        };

        let formats = queries::quality::profile_formats(pool, profile.id)
            .await?
            .into_iter()
            .map(|row| ProfileFormat {
                format_id: row.format_id,
                name: row.name,
                specs: row.specs,
                score: row.score,
            })
            .collect();

        Ok(Self {
            id: profile.id,
            conditions: profile.conditions,
            delay_minutes: profile.delay_minutes,
            language: profile.language,
            audio_mode: profile.audio_mode,
            formats,
        })
    }
}

/// The quality ladder, indexed by name for the scorer.
pub async fn tier_table(pool: &SqlitePool) -> um_db::Result<TierTable> {
    let rows = queries::quality::tiers(pool).await?;
    Ok(TierTable::from_rows(
        rows.into_iter()
            .map(|tier| (tier.name, tier.id, tier.weight)),
    ))
}

/// Blocklisted info hashes, lowercased, for an O(1) per-candidate check.
pub async fn blocklist(pool: &SqlitePool) -> um_db::Result<HashSet<String>> {
    Ok(queries::grab_blocklist::all(pool)
        .await?
        .into_iter()
        .map(|entry| entry.info_hash.to_lowercase())
        .collect())
}

/// Resolve the hard-gate thresholds for a media type.
///
/// Read on every search rather than cached: these are runtime settings, meant to be changed without
/// a redeploy.
pub async fn gate_config(pool: &SqlitePool, media_type: MediaType) -> um_db::Result<GateConfig> {
    let min_seeders = queries::settings::int(pool, "gate_min_seeders", DEFAULT_MIN_SEEDERS).await?;
    let (key, default) = match media_type {
        MediaType::Movie => ("gate_max_size_movie_gb", DEFAULT_MAX_SIZE_MOVIE_GB),
        MediaType::Tv => ("gate_max_size_tv_gb", DEFAULT_MAX_SIZE_TV_GB),
    };
    let max_gb = queries::settings::int(pool, key, default).await?;
    Ok(GateConfig {
        min_seeders: min_seeders.max(0) as u32,
        max_size_bytes: if max_gb > 0 { (max_gb * GB) as u64 } else { 0 },
    })
}
