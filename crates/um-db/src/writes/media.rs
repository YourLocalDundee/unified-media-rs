//! Removing a library row the file behind it no longer has, and the per-show display override.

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

/// Delete everything a purge removes from the database, in one transaction.
///
/// Returns how many `media_items` rows went, which is what the admin sees.
///
/// One transaction where the reference runs a `db.transaction()` around the same statements, and
/// for the same reason: a purge that removed the item but left its watch state, or took the
/// monitored item and left the request that created it, would leave the library describing
/// something that is not there any more.
///
/// The automation rows are matched on `tmdb_id + type` rather than by id, because that is what
/// ties a library title to the thing that fetched it — and unlike the file deletion, a row is
/// recoverable by asking for the title again.
pub async fn purge(
    pool: &SqlitePool,
    row_ids: &[String],
    tmdb_id: Option<i64>,
    media_type: &str,
) -> Result<u64> {
    let mut tx = pool.begin().await?;
    let mut removed = 0;

    for id in row_ids {
        sqlx::query!("DELETE FROM media_watch_state WHERE media_id = ?", id)
            .execute(&mut *tx)
            .await?;
        sqlx::query!("DELETE FROM media_items WHERE id = ?", id)
            .execute(&mut *tx)
            .await?;
        removed += 1;
    }

    if let Some(tmdb_id) = tmdb_id {
        // A subquery where the reference loops over the ids it just read. Same rows, one
        // statement, and no window in which a monitored item could appear between the two.
        sqlx::query!(
            "DELETE FROM grab_results
              WHERE monitored_item_id IN
                    (SELECT id FROM monitored_items WHERE tmdb_id = ? AND type = ?)",
            tmdb_id,
            media_type
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "DELETE FROM grab_history
              WHERE item_id IN
                    (SELECT id FROM monitored_items WHERE tmdb_id = ? AND type = ?)",
            tmdb_id,
            media_type
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "DELETE FROM monitored_items WHERE tmdb_id = ? AND type = ?",
            tmdb_id,
            media_type
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "DELETE FROM media_requests WHERE tmdb_id = ? AND media_type = ?",
            tmdb_id,
            media_type
        )
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(removed)
}

/// Pin a show to Arcs or Seasons on the discover page, replacing whatever it was pinned to.
///
/// Keyed on the TMDB id rather than a library row, because the discover page shows titles the
/// library does not hold. The table's `CHECK` is the last word on `mode`.
pub async fn set_display_mode(
    pool: &SqlitePool,
    tmdb_id: i64,
    mode: &str,
    now_ms: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO show_display_prefs (tmdb_id, mode, updated_at) VALUES (?, ?, ?)
        ON CONFLICT(tmdb_id) DO UPDATE SET mode = excluded.mode, updated_at = excluded.updated_at
        "#,
        tmdb_id,
        mode,
        now_ms
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Forget everything that grabbed these torrents: their download history, the monitored items
/// behind them and those items' requests. For a title deleted from the server whose library row
/// was never matched to the catalog, these hashes are the only link back to how it was asked for.
///
/// Runtime queries: newer than the `.sqlx/` cache.
pub async fn forget_by_hashes(pool: &SqlitePool, hashes: &[String]) -> Result<u64> {
    if hashes.is_empty() {
        return Ok(0);
    }
    let marks = vec!["?"; hashes.len()].join(",");
    let sql = format!(
        "SELECT DISTINCT mi.id, mi.tmdb_id, mi.type
           FROM grab_history gh JOIN monitored_items mi ON mi.id = gh.item_id
          WHERE lower(gh.info_hash) IN ({marks})"
    );
    let mut query = sqlx::query_as::<_, (i64, Option<i64>, String)>(&sql);
    for hash in hashes {
        query = query.bind(hash.to_lowercase());
    }
    let items = query.fetch_all(pool).await?;

    let mut tx = pool.begin().await?;
    for (item_id, tmdb_id, kind) in &items {
        for sql in [
            "DELETE FROM grab_results WHERE monitored_item_id = ?",
            "DELETE FROM release_seen_timestamps WHERE monitored_item_id = ?",
            "DELETE FROM pending_upgrades WHERE item_id = ?",
            "DELETE FROM grab_history WHERE item_id = ?",
            "DELETE FROM monitored_items WHERE id = ?",
        ] {
            sqlx::query(sql).bind(item_id).execute(&mut *tx).await?;
        }
        if let Some(tmdb_id) = tmdb_id {
            sqlx::query("DELETE FROM media_requests WHERE tmdb_id = ? AND media_type = ?")
                .bind(tmdb_id)
                .bind(kind)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(items.len() as u64)
}
