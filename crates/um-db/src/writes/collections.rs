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

/// Start following a collection, answering with its new id.
///
/// `tmdb_collection_id` is UNIQUE, so following the same franchise twice is a constraint failure
/// rather than a second row — the caller turns that into a 409. Letting the constraint decide is
/// deliberate: a check-then-insert would have a race in it, and this way the database is the only
/// thing that has to be right.
pub async fn create(
    pool: &SqlitePool,
    tmdb_collection_id: i64,
    name: &str,
    quality_profile_id: i64,
    now_ms: i64,
) -> Result<i64> {
    let result = sqlx::query!(
        "INSERT INTO monitored_collections
             (tmdb_collection_id, name, quality_profile_id, enabled, added_count, created_at)
         VALUES (?, ?, ?, 1, 0, ?)",
        tmdb_collection_id,
        name,
        quality_profile_id,
        now_ms
    )
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

/// The two fields the admin page may change. `None` leaves a column alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionEdit {
    pub enabled: Option<i64>,
    pub quality_profile_id: Option<i64>,
}

/// Apply a partial update.
///
/// An edit that names neither field is not an error: the reference answers with the unchanged row
/// rather than the 400 its user routes give, so a form that submits nothing is a no-op here.
pub async fn update(pool: &SqlitePool, id: i64, edit: &CollectionEdit) -> Result<()> {
    sqlx::query!(
        "UPDATE monitored_collections
            SET enabled            = COALESCE(?, enabled),
                quality_profile_id = COALESCE(?, quality_profile_id)
          WHERE id = ?",
        edit.enabled,
        edit.quality_profile_id,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Stop following a collection, answering whether there was one.
///
/// The ledger goes with it through `ON DELETE CASCADE`, and the films it already added stay in the
/// library — unfollowing a franchise is not a request to delete what it brought in.
pub async fn delete(pool: &SqlitePool, id: i64) -> Result<bool> {
    let result = sqlx::query!("DELETE FROM monitored_collections WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}
