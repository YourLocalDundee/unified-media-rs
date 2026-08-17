use sqlx::SqlitePool;
use um_models::GrabHistory;

use crate::error::Result;

/// The live grab for an item: newest row that the duplicate resolver has not superseded.
///
/// The `superseded_at IS NULL` filter is not optional. A superseded row can still hold the highest
/// `grabbed_at`, and its torrent is already deleted, so skipping the filter makes the importer,
/// reaper and upgrade scan all chase a release that no longer exists.
pub async fn latest_live_for_item(pool: &SqlitePool, item_id: i64) -> Result<Option<GrabHistory>> {
    let row = sqlx::query_as!(
        GrabHistory,
        r#"
        SELECT
            id        AS "id!: i64",
            item_id,
            indexer,
            release_title,
            info_hash,
            grabbed_at,
            import_status,
            superseded_at
        FROM grab_history
        WHERE item_id = ? AND superseded_at IS NULL
        ORDER BY grabbed_at DESC
        LIMIT 1
        "#,
        item_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Every grab recorded for an item, newest first, superseded rows included. This is the history
/// view, not the decision input.
pub async fn all_for_item(pool: &SqlitePool, item_id: i64) -> Result<Vec<GrabHistory>> {
    let rows = sqlx::query_as!(
        GrabHistory,
        r#"
        SELECT
            id        AS "id!: i64",
            item_id,
            indexer,
            release_title,
            info_hash,
            grabbed_at,
            import_status,
            superseded_at
        FROM grab_history
        WHERE item_id = ?
        ORDER BY grabbed_at DESC
        "#,
        item_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
