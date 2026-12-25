//! Recording a grab.

use sqlx::SqlitePool;

use crate::error::Result;

/// The outcome of trying to record a grab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabRecord {
    /// This process recorded the grab and owns pushing it to the download client.
    Recorded(i64),
    /// The same release was already recorded for this item, so another path got there first and
    /// this one must not push the torrent a second time.
    AlreadyGrabbed,
}

/// Record a grab, or report that this release was already grabbed for this item.
///
/// The uniqueness is enforced by the database, not by a check-then-insert: two callers that both
/// checked and both found nothing would both insert. `ON CONFLICT DO NOTHING` makes the loser's
/// insert a no-op and tells it so, which is what closes the race the old app had to clean up after the
/// fact.
///
/// Requires the `idx_grab_history_item_release` index. Without it the conflict never fires and both
/// callers record a grab, which is exactly the duplicate-download bug.
pub async fn record(
    pool: &SqlitePool,
    item_id: i64,
    indexer: &str,
    release_title: &str,
    info_hash: &str,
    grabbed_at: i64,
) -> Result<GrabRecord> {
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
        VALUES (?, ?, ?, ?, ?)
        ON CONFLICT DO NOTHING
        RETURNING id AS "id!: i64"
        "#,
        item_id,
        indexer,
        release_title,
        info_hash,
        grabbed_at
    )
    .fetch_optional(pool)
    .await?;

    if let Some(id) = id {
        return Ok(GrabRecord::Recorded(id));
    }
    // The release was handed to the client again, so its row is live again and is the latest one.
    // Left superseded, or older than another grab, the importer would never look for it.
    sqlx::query(
        "UPDATE grab_history SET superseded_at = NULL, grabbed_at = max(grabbed_at, ?)
         WHERE item_id = ? AND info_hash = ?",
    )
    .bind(grabbed_at)
    .bind(item_id)
    .bind(info_hash)
    .execute(pool)
    .await?;
    Ok(GrabRecord::AlreadyGrabbed)
}

/// Whether this release has already been grabbed for this item.
///
/// A cheap pre-check so the usual case never builds a torrent add that the database would refuse.
/// It is not the guard — [`record`] is — because anything checked before an insert can be raced.
pub async fn already_grabbed(pool: &SqlitePool, item_id: i64, info_hash: &str) -> Result<bool> {
    let found = sqlx::query_scalar!(
        r#"SELECT 1 AS "one!: i64" FROM grab_history WHERE item_id = ? AND info_hash = ? LIMIT 1"#,
        item_id,
        info_hash
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Mark every live grab of a release for an item as superseded.
///
/// Written *before* the losing torrent is deleted, so an item always has one unambiguous live grab
/// even if the delete then fails. An orphaned torrent is a cleanup chore; an importer that cannot
/// tell which of two releases to place is the bug this closes.
pub async fn supersede(
    pool: &SqlitePool,
    item_id: i64,
    info_hash: &str,
    superseded_at: i64,
) -> Result<u64> {
    let result = sqlx::query!(
        "UPDATE grab_history SET superseded_at = ?
         WHERE item_id = ? AND lower(info_hash) = lower(?) AND superseded_at IS NULL",
        superseded_at,
        item_id,
        info_hash
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
