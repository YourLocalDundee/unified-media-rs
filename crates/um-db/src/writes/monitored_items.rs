//! The status transitions the automation makes on a monitored item.

use sqlx::SqlitePool;

use crate::error::Result;

/// Move an item to a new status, stamping `updated_at` the way the TS `updateItem` does.
///
/// Returns whether a row changed. `false` means the id is gone — an item deleted while its torrent
/// was still downloading — which is an ordinary answer for a background job, not an error.
///
/// The status strings are the ones the table's CHECK constraint allows: `wanted`, `grabbing`,
/// `grabbed`, `imported`, `ignored`, `failed`. An unknown one is rejected by the database rather
/// than silently stored, which is why this takes a `&str` and does not re-validate.
pub async fn set_status(pool: &SqlitePool, id: i64, status: &str, updated_at: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET status = ?, updated_at = ? WHERE id = ?",
        status,
        updated_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Stamp when the download finished, if it has not been stamped already.
///
/// The `IS NULL` guard is the point: this is the clock the auto-delete window is measured from, and
/// a torrent that is still seeding shows up as complete on every sweep. Without the guard the
/// window would restart every thirty minutes and nothing would ever expire.
///
/// Returns whether this call was the one that set it.
pub async fn mark_download_completed(
    pool: &SqlitePool,
    id: i64,
    completed_at: i64,
) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET download_completed_at = ?
         WHERE id = ? AND download_completed_at IS NULL",
        completed_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}
