//! Creating, editing and deleting quality profiles.
//!
//! Only the API writes here. The automation reads profiles to score against and never changes
//! one, which is why this module did not exist until the profile routes were ported.

use sqlx::SqlitePool;

use crate::error::Result;

/// The fields a PATCH may set. `None` means the caller did not mention the field.
///
/// `cutoff_quality_id` is `Option<Option<i64>>` because it has three states the route has to keep
/// apart: absent, set to a tier, and explicitly cleared. Collapsing the last two would make
/// "remove the cutoff" impossible to express, and the reference distinguishes them with
/// `!== undefined`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileEdit<'a> {
    pub name: Option<&'a str>,
    pub upgrade_allowed: Option<bool>,
    pub cutoff_quality_id: Option<Option<i64>>,
    pub min_format_score: Option<i64>,
    pub cutoff_format_score: Option<i64>,
    pub language: Option<&'a str>,
    pub audio_mode: Option<&'a str>,
    pub delay_minutes: Option<i64>,
    /// JSON text, already encoded by the caller.
    pub conditions: Option<&'a str>,
}

impl ProfileEdit<'_> {
    pub fn touches_anything(&self) -> bool {
        self.name.is_some()
            || self.upgrade_allowed.is_some()
            || self.cutoff_quality_id.is_some()
            || self.min_format_score.is_some()
            || self.cutoff_format_score.is_some()
            || self.language.is_some()
            || self.audio_mode.is_some()
            || self.delay_minutes.is_some()
            || self.conditions.is_some()
    }
}

/// Apply a partial edit.
///
/// **One statement per named field, inside a transaction**, rather than the reference's
/// dynamically-assembled `SET` list. `query!` checks a literal, so a clause that varies with the
/// body cannot be one — the same constraint `queries/media.rs` meets by writing a query per
/// branch. Nine fields make 512 branches, so the per-field form is what is left, and a transaction
/// is what keeps a half-applied edit off the table. This is an admin edit, not a hot path.
pub async fn update_profile(pool: &SqlitePool, id: i64, edit: &ProfileEdit<'_>) -> Result<()> {
    let mut tx = pool.begin().await?;

    if let Some(name) = edit.name {
        sqlx::query!(
            "UPDATE quality_profiles SET name = ? WHERE id = ?",
            name,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(upgrade_allowed) = edit.upgrade_allowed {
        let flag = i64::from(upgrade_allowed);
        sqlx::query!(
            "UPDATE quality_profiles SET upgrade_allowed = ? WHERE id = ?",
            flag,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(cutoff) = edit.cutoff_quality_id {
        sqlx::query!(
            "UPDATE quality_profiles SET cutoff_quality_id = ? WHERE id = ?",
            cutoff,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(score) = edit.min_format_score {
        sqlx::query!(
            "UPDATE quality_profiles SET min_format_score = ? WHERE id = ?",
            score,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(score) = edit.cutoff_format_score {
        sqlx::query!(
            "UPDATE quality_profiles SET cutoff_format_score = ? WHERE id = ?",
            score,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(language) = edit.language {
        sqlx::query!(
            "UPDATE quality_profiles SET language = ? WHERE id = ?",
            language,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(audio_mode) = edit.audio_mode {
        sqlx::query!(
            "UPDATE quality_profiles SET audio_mode = ? WHERE id = ?",
            audio_mode,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(minutes) = edit.delay_minutes {
        sqlx::query!(
            "UPDATE quality_profiles SET delay_minutes = ? WHERE id = ?",
            minutes,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    if let Some(conditions) = edit.conditions {
        sqlx::query!(
            "UPDATE quality_profiles SET conditions = ? WHERE id = ?",
            conditions,
            id
        )
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/// Create a shared profile — one with no owner, visible to everyone.
///
/// `upgrade_allowed` defaults off at the route rather than here: re-grabbing until the cutoff is
/// opt-in for a new profile, which the reference changed deliberately in July 2026.
pub async fn create_shared_profile(
    pool: &SqlitePool,
    name: &str,
    upgrade_allowed: bool,
    cutoff_quality_id: Option<i64>,
    min_format_score: i64,
    cutoff_format_score: i64,
) -> Result<i64> {
    let flag = i64::from(upgrade_allowed);
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO quality_profiles
            (name, conditions, upgrade_allowed, cutoff_quality_id, min_format_score,
             cutoff_format_score)
        VALUES (?, '[]', ?, ?, ?, ?)
        RETURNING id AS "id!: i64"
        "#,
        name,
        flag,
        cutoff_quality_id,
        min_format_score,
        cutoff_format_score
    )
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// Create a profile owned by one user.
///
/// `upgrade_allowed` is 1 here and 0 for a shared profile. That asymmetry is the reference's and
/// is kept: a profile someone made for themselves is assumed to want upgrades, while a shared one
/// an admin creates affects everybody and starts conservative.
pub async fn create_user_profile(
    pool: &SqlitePool,
    name: &str,
    conditions: &str,
    user_id: &str,
) -> Result<i64> {
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO quality_profiles
            (name, conditions, user_id, upgrade_allowed, min_format_score, cutoff_format_score)
        VALUES (?, ?, ?, 1, 0, 0)
        RETURNING id AS "id!: i64"
        "#,
        name,
        conditions,
        user_id
    )
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// Delete a profile and its format attachments.
///
/// Items still pointing at it keep a `quality_profile_id` that no longer resolves, and that is
/// survivable by design: `um_grab::context::ProfileContext::load` falls back to a profile matching
/// anything, precisely so a deleted profile cannot leave an item permanently ungrabbable.
pub async fn delete_profile(pool: &SqlitePool, id: i64) -> Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "DELETE FROM quality_profile_formats WHERE profile_id = ?",
        id
    )
    .execute(&mut *tx)
    .await?;
    let deleted = sqlx::query!("DELETE FROM quality_profiles WHERE id = ?", id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        > 0;
    tx.commit().await?;
    Ok(deleted)
}

/// Replace every format attachment on a profile with the given set.
///
/// All-or-nothing, as the reference's delete-then-insert is, and in a transaction so a failure
/// part-way cannot leave a profile with some of its old scores and some of its new ones.
pub async fn replace_profile_formats(
    pool: &SqlitePool,
    profile_id: i64,
    formats: &[(i64, i64)],
) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "DELETE FROM quality_profile_formats WHERE profile_id = ?",
        profile_id
    )
    .execute(&mut *tx)
    .await?;
    for (format_id, score) in formats {
        sqlx::query!(
            "INSERT INTO quality_profile_formats (profile_id, format_id, score) VALUES (?, ?, ?)",
            profile_id,
            format_id,
            score
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Find a custom format by name or create it, then attach it to a profile at score 0.
///
/// Reusing by name is the reference's behaviour and matters: custom formats are global and
/// `custom_formats.name` is UNIQUE, so two profiles asking for "HDR" get the same row rather than
/// the second failing.
pub async fn attach_new_format(
    pool: &SqlitePool,
    profile_id: i64,
    name: &str,
    specs: &str,
) -> Result<i64> {
    let mut tx = pool.begin().await?;

    let existing = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM custom_formats WHERE name = ?"#,
        name
    )
    .fetch_optional(&mut *tx)
    .await?;

    let format_id = match existing {
        Some(id) => id,
        None => sqlx::query_scalar!(
            r#"INSERT INTO custom_formats (name, specs) VALUES (?, ?) RETURNING id AS "id!: i64""#,
            name,
            specs
        )
        .fetch_one(&mut *tx)
        .await?,
    };

    // `INSERT OR IGNORE`: a format already on this profile keeps the score it has rather than
    // being reset to zero by a second attach.
    sqlx::query!(
        "INSERT OR IGNORE INTO quality_profile_formats (profile_id, format_id, score)
         VALUES (?, ?, 0)",
        profile_id,
        format_id
    )
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(format_id)
}
