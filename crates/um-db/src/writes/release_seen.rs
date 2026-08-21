//! First-seen timestamps, which is what the delay gate is measured from.
//!
//! A profile with a delay says "do not grab a release until it has been visible for N minutes",
//! which needs a record of when each release was first offered to each item. The insert is
//! `OR IGNORE`, so the timestamp is written once and never moved — a release that keeps appearing
//! must not keep resetting its own clock, or a delayed profile would never grab anything.

use std::collections::HashMap;

use sqlx::SqlitePool;

use crate::error::Result;

/// Record that these releases were offered to an item now, keeping any timestamp already there.
pub async fn mark_seen(pool: &SqlitePool, item_id: i64, guids: &[String], now: i64) -> Result<()> {
    for guid in guids {
        sqlx::query!(
            "INSERT OR IGNORE INTO release_seen_timestamps (monitored_item_id, release_guid, first_seen_at)
             VALUES (?, ?, ?)",
            item_id,
            guid,
            now
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// When each release the item has ever been offered was first seen.
pub async fn first_seen(pool: &SqlitePool, item_id: i64) -> Result<HashMap<String, i64>> {
    let rows = sqlx::query!(
        r#"
        SELECT release_guid AS "release_guid!: String", first_seen_at AS "first_seen_at!: i64"
        FROM release_seen_timestamps
        WHERE monitored_item_id = ?
        "#,
        item_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.release_guid, row.first_seen_at))
        .collect())
}
