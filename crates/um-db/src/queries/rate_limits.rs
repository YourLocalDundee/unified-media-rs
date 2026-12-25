//! The saved rate limits, read once when a service starts.

use sqlx::SqlitePool;

use crate::error::Result;

/// One key's attempts and when they stop counting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitRow {
    pub key: String,
    pub count: i64,
    pub reset_at: i64,
}

/// The limits still running at `now`.
pub async fn live(pool: &SqlitePool, now: i64) -> Result<Vec<RateLimitRow>> {
    let rows = sqlx::query_as!(
        RateLimitRow,
        r#"SELECT key AS "key!: String", count, reset_at FROM rate_limits WHERE reset_at > ?"#,
        now
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
