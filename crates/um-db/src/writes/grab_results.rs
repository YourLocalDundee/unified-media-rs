//! Recording what a search found, whether or not anything was grabbed.
//!
//! One row per search, holding every scored candidate. It is what the admin picker reads back when
//! someone asks why a title has not downloaded, so it is written even when the answer is "nothing
//! was taken" — a search that skipped is exactly the case worth explaining.

use sqlx::SqlitePool;

use crate::error::Result;

/// Append a search result set.
///
/// `candidates` is the JSON array the picker renders; the caller owns its shape, since it is the
/// decision's own output and the contract belongs with it.
pub async fn record(
    pool: &SqlitePool,
    item_id: i64,
    searched_at: i64,
    candidates: &str,
    selected_hash: Option<&str>,
    total_found: i64,
    skip_reason: Option<&str>,
) -> Result<i64> {
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO grab_results
            (monitored_item_id, searched_at, candidates, selected_hash, total_found, skip_reason)
        VALUES (?, ?, ?, ?, ?, ?)
        RETURNING id AS "id!: i64"
        "#,
        item_id,
        searched_at,
        candidates,
        selected_hash,
        total_found,
        skip_reason
    )
    .fetch_one(pool)
    .await?;
    Ok(id)
}
