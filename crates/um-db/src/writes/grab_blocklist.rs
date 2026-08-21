//! Blocking a release from being grabbed again.

use sqlx::SqlitePool;

use crate::error::Result;

/// Block an info hash, or refresh the reason if it is already blocked.
///
/// An upsert rather than an insert, so a release that stalls a second time records why it was
/// blocked most recently instead of failing the write. That matters to the reaper: it blocklists
/// before it deletes, and a failed delete leaves it to try the same hash again next tick.
///
/// Hashes are stored lowercased to match [`crate::queries::grab_blocklist::is_blocked`]. An empty
/// hash is not written at all — there is nothing to block, and the empty string would match every
/// candidate whose indexer omitted a hash.
pub async fn add(
    pool: &SqlitePool,
    info_hash: &str,
    title: Option<&str>,
    reason: &str,
    blocked_at: i64,
) -> Result<bool> {
    if info_hash.is_empty() {
        return Ok(false);
    }
    let key = info_hash.to_lowercase();
    sqlx::query!(
        "INSERT INTO grab_blocklist (info_hash, title, reason, blocked_at)
         VALUES (?, ?, ?, ?)
         ON CONFLICT(info_hash) DO UPDATE SET
             title = excluded.title,
             reason = excluded.reason,
             blocked_at = excluded.blocked_at",
        key,
        title,
        reason,
        blocked_at
    )
    .execute(pool)
    .await?;
    Ok(true)
}
