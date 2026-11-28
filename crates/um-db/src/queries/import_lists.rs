//! `import_lists` and its ledger — following an external list.

use sqlx::SqlitePool;

use crate::error::Result;

/// A list the app is following.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct ImportList {
    pub id: i64,
    pub name: String,
    /// `trakt` or `rss`.
    pub list_type: String,
    pub url: String,
    pub enabled: i64,
    pub quality_profile_id: i64,
    /// `movie` or `tv`. For an RSS feed this is the only hint about what its titles are.
    pub media_type: String,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
    pub added_count: i64,
    pub created_at: i64,
}

/// Every list the sync should visit.
pub async fn enabled(pool: &SqlitePool) -> Result<Vec<ImportList>> {
    let rows = sqlx::query_as!(
        ImportList,
        r#"
        SELECT
            id                 AS "id!: i64",
            name,
            list_type,
            url,
            enabled,
            quality_profile_id,
            media_type,
            last_sync_at,
            last_error,
            added_count,
            created_at
        FROM import_lists
        WHERE enabled = 1
        ORDER BY name
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// What this list has already put into the library, as `(tmdb_id, media_type)`.
///
/// Keyed on both because one TMDB id can name a film and a show, and a list that follows both should
/// be able to add each.
pub async fn ledger(pool: &SqlitePool, list_id: i64) -> Result<Vec<(i64, String)>> {
    let rows = sqlx::query!(
        r#"
        SELECT tmdb_id AS "tmdb_id!: i64", media_type AS "media_type!: String"
        FROM import_list_items
        WHERE list_id = ?
        "#,
        list_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.tmdb_id, row.media_type))
        .collect())
}
