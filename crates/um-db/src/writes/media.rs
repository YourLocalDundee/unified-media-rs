//! Removing a library row the file behind it no longer has.

use sqlx::SqlitePool;

use crate::error::Result;

/// Forget a library item: its watch state first, then the row itself.
///
/// Watch state first because it is the row that would be orphaned — `media_watch_state` has no
/// foreign key to enforce it, so a row deleted the other way round would sit there forever keyed to
/// an id nothing resolves.
pub async fn forget_item(pool: &SqlitePool, media_id: &str) -> Result<()> {
    sqlx::query!("DELETE FROM media_watch_state WHERE media_id = ?", media_id)
        .execute(pool)
        .await?;
    sqlx::query!("DELETE FROM media_items WHERE id = ?", media_id)
        .execute(pool)
        .await?;
    Ok(())
}
