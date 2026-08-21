//! Recording what a collection sync did.

use sqlx::SqlitePool;

use crate::error::Result;

/// Add a film to a collection's ledger. A film already there is left as it was.
pub async fn remember(
    pool: &SqlitePool,
    collection_id: i64,
    tmdb_id: i64,
    added_at: i64,
) -> Result<bool> {
    let result = sqlx::query!(
        "INSERT OR IGNORE INTO collection_items (collection_id, tmdb_id, added_at)
         VALUES (?, ?, ?)",
        collection_id,
        tmdb_id,
        added_at
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Record a successful sync and how much it added.
pub async fn record_sync(
    pool: &SqlitePool,
    collection_id: i64,
    synced_at: i64,
    added: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE monitored_collections
         SET last_sync_at = ?, last_error = NULL, added_count = added_count + ?
         WHERE id = ?",
        synced_at,
        added,
        collection_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Record a sync that could not read the collection.
///
/// The reason is kept on the row rather than only logged, because the admin page is where anyone
/// looks when a franchise stops picking up its sequels.
pub async fn record_sync_error(
    pool: &SqlitePool,
    collection_id: i64,
    synced_at: i64,
    error: &str,
) -> Result<()> {
    sqlx::query!(
        "UPDATE monitored_collections SET last_sync_at = ?, last_error = ? WHERE id = ?",
        synced_at,
        error,
        collection_id
    )
    .execute(pool)
    .await?;
    Ok(())
}
