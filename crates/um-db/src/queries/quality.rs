use std::collections::{HashMap, HashSet};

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
        ORDER BY user_id, id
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
/// Deliberately unordered, matching the old app query it replaces: the order rows come back in is the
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

/// A profile as the API serves it: the row, its attached formats, and its conditions parsed.
///
/// `conditions` is the one JSON column in this service that is **parsed** rather than passed
/// through as text. `media_requests.seasons` and `MediaItem.genres` stay as strings because the
/// reference hands them over as strings; this one the reference parses in `getProfileFull`, and
/// the contract records it as an array. Following the reference each time is what keeps the two
/// agreeing, even where it makes them inconsistent with each other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityProfileFull {
    pub id: i64,
    pub name: String,
    pub upgrade_allowed: i64,
    pub cutoff_quality_id: Option<i64>,
    pub min_format_score: i64,
    pub cutoff_format_score: i64,
    pub language: String,
    pub audio_mode: String,
    pub delay_minutes: i64,
    pub formats: Vec<ProfileFormatRow>,
    pub conditions: serde_json::Value,
    pub user_id: Option<String>,
}

/// `conditions` as an array, treating malformed JSON as none.
///
/// The reference's `try { JSON.parse } catch { [] }`. A profile whose conditions column was
/// hand-edited into nonsense scores as unconstrained rather than failing the whole request, which
/// is the behaviour the grab chain already assumes — `um_grab`'s `parse_conditions` does the same.
fn parse_conditions(raw: &str) -> serde_json::Value {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(value @ serde_json::Value::Array(_)) => value,
        _ => serde_json::Value::Array(Vec::new()),
    }
}

fn into_full(profile: QualityProfile, formats: Vec<ProfileFormatRow>) -> QualityProfileFull {
    QualityProfileFull {
        conditions: parse_conditions(&profile.conditions),
        id: profile.id,
        name: profile.name,
        upgrade_allowed: profile.upgrade_allowed,
        cutoff_quality_id: profile.cutoff_quality_id,
        min_format_score: profile.min_format_score,
        cutoff_format_score: profile.cutoff_format_score,
        language: profile.language,
        audio_mode: profile.audio_mode,
        delay_minutes: profile.delay_minutes,
        formats,
        user_id: profile.user_id,
    }
}

/// A profile's custom formats, ordered by name — the projection the API renders.
///
/// Deliberately **not** [`profile_formats`], which is unordered on purpose because the scorer
/// reports matched formats in the order they arrive. The reference has these as two separate
/// queries for the same reason: `getProfileFull` sorts by `cf.name` for the editor, and the
/// scoring query does not sort at all. Collapsing them would change one of the two outputs.
pub async fn profile_formats_by_name(
    pool: &SqlitePool,
    profile_id: i64,
) -> Result<Vec<ProfileFormatRow>> {
    let rows = sqlx::query_as!(
        ProfileFormatRow,
        r#"
        SELECT qpf.format_id, cf.name, cf.specs, qpf.score
        FROM quality_profile_formats qpf
        JOIN custom_formats cf ON cf.id = qpf.format_id
        WHERE qpf.profile_id = ?
        ORDER BY cf.name
        "#,
        profile_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One profile in full, or `None` if there is no such row.
pub async fn profile_full(pool: &SqlitePool, id: i64) -> Result<Option<QualityProfileFull>> {
    let Some(profile) = profile_by_id(pool, id).await? else {
        return Ok(None);
    };
    let formats = profile_formats_by_name(pool, id).await?;
    Ok(Some(into_full(profile, formats)))
}

/// Every profile a caller may see, in full.
///
/// `Some(user)` is the shared profiles plus that user's own; `None` is the shared ones alone,
/// which is what the admin listing asks for.
///
/// **Two queries rather than one per profile.** The reference maps `getProfileFull` over every
/// row, which is a query per profile plus one; this reads the profiles and then every attached
/// format in one go and groups them in memory. Same answer, same order, and the format rows stay
/// sorted by name within each profile exactly as the per-profile query sorts them.
pub async fn all_profiles_full(
    pool: &SqlitePool,
    user_id: Option<&str>,
) -> Result<Vec<QualityProfileFull>> {
    let profiles = match user_id {
        Some(user_id) => profiles_for_user(pool, user_id).await?,
        None => shared_profiles(pool).await?,
    };

    let ids: Vec<i64> = profiles.iter().map(|profile| profile.id).collect();
    let mut grouped: HashMap<i64, Vec<ProfileFormatRow>> = HashMap::new();
    for (profile_id, row) in formats_for_profiles(pool, &ids).await? {
        grouped.entry(profile_id).or_default().push(row);
    }

    Ok(profiles
        .into_iter()
        .map(|profile| {
            let formats = grouped.remove(&profile.id).unwrap_or_default();
            into_full(profile, formats)
        })
        .collect())
}

/// The shared profiles — the ones with no owner.
pub async fn shared_profiles(pool: &SqlitePool) -> Result<Vec<QualityProfile>> {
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
        WHERE user_id IS NULL
        ORDER BY id
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Every attached format for a set of profiles, tagged with which profile it belongs to.
///
/// Reads them all and filters in Rust rather than building an `IN (?, ?, …)` list, because
/// `query_as!` checks a literal and a variable-length clause cannot be one — the same constraint
/// `queries/media.rs` works around by writing a query per branch. The table holds one row per
/// profile-format pair, so this is small.
async fn formats_for_profiles(
    pool: &SqlitePool,
    ids: &[i64],
) -> Result<Vec<(i64, ProfileFormatRow)>> {
    let wanted: HashSet<i64> = ids.iter().copied().collect();
    let rows = sqlx::query!(
        r#"
        SELECT
            qpf.profile_id  AS "profile_id!: i64",
            qpf.format_id   AS "format_id!: i64",
            cf.name         AS "name!: String",
            cf.specs        AS "specs!: String",
            qpf.score       AS "score!: i64"
        FROM quality_profile_formats qpf
        JOIN custom_formats cf ON cf.id = qpf.format_id
        ORDER BY cf.name
        "#
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .filter(|row| wanted.contains(&row.profile_id))
        .map(|row| {
            (
                row.profile_id,
                ProfileFormatRow {
                    format_id: row.format_id,
                    name: row.name,
                    specs: row.specs,
                    score: row.score,
                },
            )
        })
        .collect())
}

/// Every custom format there is, for the admin editor's picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFormat {
    pub id: i64,
    pub name: String,
    /// Raw JSON from `custom_formats.specs`, passed through as the reference passes it.
    pub specs: String,
}

pub async fn custom_formats(pool: &SqlitePool) -> Result<Vec<CustomFormat>> {
    let rows = sqlx::query_as!(
        CustomFormat,
        r#"
        SELECT id AS "id!: i64", name AS "name!: String", specs AS "specs!: String"
        FROM custom_formats
        ORDER BY name
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Who owns a profile: `Ok(None)` for no such row, `Ok(Some(None))` for a shared one.
///
/// The shape matters because the two cases answer differently — a missing profile is a 404 before
/// any auth check runs, and a shared one needs an admin.
pub async fn profile_owner(pool: &SqlitePool, id: i64) -> Result<Option<Option<String>>> {
    let row = sqlx::query!(
        r#"SELECT user_id AS "user_id?: String" FROM quality_profiles WHERE id = ?"#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| row.user_id))
}
