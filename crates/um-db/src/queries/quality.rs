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
