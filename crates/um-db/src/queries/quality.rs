use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use um_models::{QualityProfile, QualityProfileFormat, QualityTier};

use crate::error::Result;

/// One quality profile by id. Profile 1 (`Any`) is the seeded default every NULL
/// `quality_profile_id` falls back to.
pub async fn profile_by_id(pool: &SqlitePool, id: i64) -> Result<Option<QualityProfile>> {
    let row = sqlx::query_as!(
        QualityProfile,
        r#"
        SELECT
            id                  AS "id!: i64",
            name,
            conditions,
            upgrade_allowed,
            cutoff_quality_id,
            min_format_score,
            cutoff_format_score,
            language,
            user_id,
            delay_minutes,
            audio_mode
        FROM quality_profiles
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Profiles visible to a user: the shared ones plus that user's own.
pub async fn profiles_for_user(pool: &SqlitePool, user_id: &str) -> Result<Vec<QualityProfile>> {
    let rows = sqlx::query_as!(
        QualityProfile,
        r#"
        SELECT
            id                  AS "id!: i64",
            name,
            conditions,
            upgrade_allowed,
            cutoff_quality_id,
            min_format_score,
            cutoff_format_score,
            language,
            user_id,
            delay_minutes,
            audio_mode
        FROM quality_profiles
        WHERE user_id IS NULL OR user_id = ?
        ORDER BY id
        "#,
        user_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One custom format attached to a profile, with the definition it scores against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct ProfileFormatRow {
    pub format_id: i64,
    pub name: String,
    /// Raw JSON from `custom_formats.specs`.
    pub specs: String,
    pub score: i64,
}

/// Custom-format scores attached to a profile.
pub async fn format_scores(
    pool: &SqlitePool,
    profile_id: i64,
) -> Result<Vec<QualityProfileFormat>> {
    let rows = sqlx::query_as!(
        QualityProfileFormat,
        r#"
        SELECT profile_id, format_id, score
        FROM quality_profile_formats
        WHERE profile_id = ?
        ORDER BY format_id
        "#,
        profile_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A profile's custom formats, joined to their definitions.
///
/// The specs column is handed back as raw JSON rather than parsed, because the scorer in `um-rank`
/// owns that shape and a format whose specs do not parse has to be skipped rather than fail the
/// whole load.
///
/// Deliberately unordered, matching the TS query it replaces: the order rows come back in is the
/// order matched formats are reported in, and imposing one here would change that output.
pub async fn profile_formats(pool: &SqlitePool, profile_id: i64) -> Result<Vec<ProfileFormatRow>> {
    let rows = sqlx::query_as!(
        ProfileFormatRow,
        r#"
        SELECT qpf.format_id, cf.name, cf.specs, qpf.score
        FROM quality_profile_formats qpf
        JOIN custom_formats cf ON cf.id = qpf.format_id
        WHERE qpf.profile_id = ?
        "#,
        profile_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The seeded quality ladder, best first. `weight` is not unique, so `id` breaks ties for a stable
/// order.
pub async fn tiers(pool: &SqlitePool) -> Result<Vec<QualityTier>> {
    let rows = sqlx::query_as!(
        QualityTier,
        r#"
        SELECT
            id     AS "id!: i64",
            name,
            label,
            weight
        FROM quality_tiers
        ORDER BY weight DESC, id DESC
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The weight of one tier, by id.
///
/// `quality_profiles.cutoff_quality_id` points at a tier row, and what the comparison needs is its
/// weight. `None` for a cutoff pointing at a tier that no longer exists, which the caller reads as
/// no cutoff rather than as the bottom of the ladder.
pub async fn tier_weight(pool: &SqlitePool, tier_id: i64) -> Result<Option<i64>> {
    let weight = sqlx::query_scalar!(
        r#"SELECT weight AS "weight!: i64" FROM quality_tiers WHERE id = ?"#,
        tier_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(weight)
}
