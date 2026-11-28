//! The per-indexer daily counters.
//!
//! Trackers cap what an account may grab in a day, and exceeding it costs the account rather than
//! the download. The counters live on the indexer row so both sides of the conversion read the same
//! numbers.

use sqlx::SqlitePool;

use crate::error::Result;

/// Roll the daily counters over when the stored date is not today.
///
/// Called before any read of a limit, which is what makes the reset lazy: nothing has to run at
/// midnight, and a service that was down over the boundary still starts the new day at zero.
/// `today` is a UTC `YYYY-MM-DD` string, as the old app writes it.
pub async fn reset_daily_stats_if_stale(pool: &SqlitePool, id: i64, today: &str) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE indexers
         SET daily_query_count = 0, daily_grab_count = 0, daily_stats_date = ?
         WHERE id = ? AND daily_stats_date <> ?",
        today,
        id,
        today
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Count a grab against an indexer's daily allowance.
pub async fn increment_daily_grab_count(pool: &SqlitePool, id: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE indexers SET daily_grab_count = daily_grab_count + 1 WHERE id = ?",
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}
