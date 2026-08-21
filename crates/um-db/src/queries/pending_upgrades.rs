//! `pending_upgrades` — the record of a replacement in flight.
//!
//! One row per upgrade grab, written before the download starts and closed once the new file is
//! confirmed present. It exists so that a crash between the two halves of an upgrade leaves the old
//! copy intact and a row saying what was meant to happen, rather than a deleted file and no record.

use sqlx::SqlitePool;
use um_models::PendingUpgrade;

use crate::error::Result;

/// Every upgrade still in flight, oldest first — the order they should be resolved in.
pub async fn pending(pool: &SqlitePool) -> Result<Vec<PendingUpgrade>> {
    let rows = sqlx::query_as!(
        PendingUpgrade,
        r#"
        SELECT
            id             AS "id!: i64",
            item_id,
            tmdb_id,
            media_type,
            old_info_hash,
            old_file_paths,
            old_score,
            new_info_hash,
            new_release,
            status,
            created_at,
            completed_at
        FROM pending_upgrades
        WHERE status = 'pending'
        ORDER BY created_at
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Whether this item already has an upgrade downloading.
///
/// The scan checks it before grabbing: two upgrades in flight for one movie means two torrents and
/// two sets of old paths, and whichever finishes second has already had its record overwritten.
pub async fn is_in_flight(pool: &SqlitePool, item_id: i64) -> Result<bool> {
    let found = sqlx::query_scalar!(
        r#"SELECT 1 AS "one!: i64" FROM pending_upgrades WHERE item_id = ? AND status = 'pending' LIMIT 1"#,
        item_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}
