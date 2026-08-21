//! Recording what an import-list sync did.

use sqlx::SqlitePool;

use crate::error::Result;

/// Add a title to a list's ledger. One already there is left as it was.
pub async fn remember(
    pool: &SqlitePool,
    list_id: i64,
    tmdb_id: i64,
    media_type: &str,
    added_at: i64,
) -> Result<bool> {
    let result = sqlx::query!(
        "INSERT OR IGNORE INTO import_list_items (list_id, tmdb_id, media_type, added_at)
         VALUES (?, ?, ?, ?)",
        list_id,
        tmdb_id,
        media_type,
        added_at
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Record a successful sync and how much it added.
pub async fn record_sync(
    pool: &SqlitePool,
    list_id: i64,
    synced_at: i64,
    added: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE import_lists
         SET last_sync_at = ?, last_error = NULL, added_count = added_count + ?
         WHERE id = ?",
        synced_at,
        added,
        list_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Record a sync that could not read the list. The reason goes on the row, where the admin page
/// shows it — a list that has quietly stopped working otherwise looks like a list with nothing new.
pub async fn record_sync_error(
    pool: &SqlitePool,
    list_id: i64,
    synced_at: i64,
    error: &str,
) -> Result<()> {
    sqlx::query!(
        "UPDATE import_lists SET last_sync_at = ?, last_error = ? WHERE id = ?",
        synced_at,
        error,
        list_id
    )
    .execute(pool)
    .await?;
    Ok(())
}
