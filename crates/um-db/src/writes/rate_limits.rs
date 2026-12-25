//! Saving rate limits, so a restart does not forgive them.

use sqlx::SqlitePool;

use crate::error::Result;

/// Save one key's count and the time it resets.
pub async fn set(pool: &SqlitePool, key: &str, count: i64, reset_at: i64) -> Result<()> {
    sqlx::query!(
        "INSERT INTO rate_limits (key, count, reset_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET count = excluded.count, reset_at = excluded.reset_at",
        key,
        count,
        reset_at
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Drop every limit that has finished by `now`.
pub async fn sweep(pool: &SqlitePool, now: i64) -> Result<()> {
    sqlx::query!("DELETE FROM rate_limits WHERE reset_at <= ?", now)
        .execute(pool)
        .await?;
    Ok(())
}

/// Forget one key.
pub async fn clear(pool: &SqlitePool, key: &str) -> Result<()> {
    sqlx::query!("DELETE FROM rate_limits WHERE key = ?", key)
        .execute(pool)
        .await?;
    Ok(())
}
