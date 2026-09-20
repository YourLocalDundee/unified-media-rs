//! `monitored_collections` and its ledger — watching a franchise as a unit.

use sqlx::SqlitePool;

use crate::error::Result;

/// A collection the app is following.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow, serde::Serialize)]
pub struct MonitoredCollection {
    pub id: i64,
    pub tmdb_collection_id: i64,
    pub name: String,
    pub quality_profile_id: i64,
    pub enabled: i64,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
    pub added_count: i64,
    pub created_at: i64,
}

/// Every collection the sync should visit.
pub async fn enabled(pool: &SqlitePool) -> Result<Vec<MonitoredCollection>> {
    let rows = sqlx::query_as!(
        MonitoredCollection,
        r#"
        SELECT
            id                 AS "id!: i64",
            tmdb_collection_id,
            name,
            quality_profile_id,
            enabled,
            last_sync_at,
            last_error,
            added_count,
            created_at
        FROM monitored_collections
        WHERE enabled = 1
        ORDER BY name
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The TMDB ids this collection has already put into the library.
///
/// The ledger is the whole duplicate-prevention story: once a film is in it, it is never added
/// again — not even if the user later deleted the monitored item. Re-adding something somebody
/// removed on purpose is worse than missing it.
pub async fn ledger(pool: &SqlitePool, collection_id: i64) -> Result<Vec<i64>> {
    let rows = sqlx::query_scalar!(
        r#"SELECT tmdb_id AS "tmdb_id!: i64" FROM collection_items WHERE collection_id = ?"#,
        collection_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Every collection, enabled or not — the admin page lists both.
pub async fn all(pool: &SqlitePool) -> Result<Vec<MonitoredCollection>> {
    let rows = sqlx::query_as!(
        MonitoredCollection,
        r#"
        SELECT
            id                 AS "id!: i64",
            tmdb_collection_id,
            name,
            quality_profile_id,
            enabled,
            last_sync_at,
            last_error,
            added_count,
            created_at
        FROM monitored_collections
        ORDER BY name
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One collection, or `None`.
pub async fn by_id(pool: &SqlitePool, id: i64) -> Result<Option<MonitoredCollection>> {
    let row = sqlx::query_as!(
        MonitoredCollection,
        r#"
        SELECT
            id                 AS "id!: i64",
            tmdb_collection_id,
            name,
            quality_profile_id,
            enabled,
            last_sync_at,
            last_error,
            added_count,
            created_at
        FROM monitored_collections
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}
