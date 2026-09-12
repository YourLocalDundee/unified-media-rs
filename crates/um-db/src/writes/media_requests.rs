//! Marking a request available.
//!
//! The only place the automation writes to `media_requests`. Several paths can reach it — the
//! availability sweep and each of the importer's routes — so the write is guarded on the previous
//! status: whichever path arrives first changes the row, and the rest match nothing and notify
//! nobody. That guard is what stops one arrival notifying a user twice.

use sqlx::SqlitePool;

use crate::error::Result;

/// Flip every `approved` request for this title to `available`, returning how many moved.
///
/// `auto_delete_at` lands only on quick requests; a long-term request keeps its copy and gets NULL.
/// It is measured from when the download finished, not from when the library scan noticed, so a
/// scan that runs hours late does not hand the user a shorter window than they asked for.
pub async fn mark_available(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
    available_at: i64,
    auto_delete_at: i64,
) -> Result<u64> {
    let result = sqlx::query!(
        "UPDATE media_requests
         SET status = 'available',
             available_at = ?,
             auto_delete_at = CASE WHEN request_type = 'quick' THEN ? ELSE NULL END
         WHERE tmdb_id = ? AND media_type = ? AND status = 'approved'",
        available_at,
        auto_delete_at,
        tmdb_id,
        media_type
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Mark a request expired and clear its deletion time.
///
/// Clearing `auto_delete_at` matters: if the status is ever reset by hand, a stale timestamp in the
/// past would make the next hourly pass delete the content again.
pub async fn expire(pool: &SqlitePool, id: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE media_requests SET status = 'expired', auto_delete_at = NULL WHERE id = ?",
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Flip a title's approved requests to available without setting a deletion window.
///
/// The importer's version of [`mark_available`]. The window runs from when the download finished,
/// and the availability sweep is what knows that time, so an import that gets there first records
/// only the status and lets the sweep fill the rest in.
pub async fn mark_available_now(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
    updated_at: i64,
) -> Result<u64> {
    let result = sqlx::query!(
        "UPDATE media_requests SET status = 'available', updated_at = ?
         WHERE tmdb_id = ? AND media_type = ? AND status = 'approved'",
        updated_at,
        tmdb_id,
        media_type
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Move a request to a new status.
///
/// The API's counterpart to the automation's guarded transitions above. Unguarded on purpose: an
/// admin approving or declining is deciding, not racing, and the routes check the current status
/// themselves where it matters.
pub async fn set_status(pool: &SqlitePool, id: i64, status: &str, now: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE media_requests SET status = ?, updated_at = ? WHERE id = ?",
        status,
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Flag a request as auto-approved without touching its status.
///
/// A quick request approved by an admin needs this too, and the reason is a slot leak: the
/// availability sweep sets `auto_delete_at` from `request_type = 'quick'`, while the auto-delete
/// job keys on `auto_approved = 1`. Without the flag the 48-hour timer is set, the file is never
/// deleted, and the user's quick slot is never given back.
pub async fn mark_auto_approved(pool: &SqlitePool, id: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE media_requests SET auto_approved = 1 WHERE id = ?",
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}
