//! Removing a library row the file behind it no longer has, and the per-show display override.

use sqlx::SqlitePool;

use crate::error::Result;

/// Forget a library item: its watch state first, then the row itself.
///
/// Watch state first because it is the row that would be orphaned — `media_watch_state` has no
/// foreign key to enforce it, so a row deleted the other way round would sit there forever keyed to
/// an id nothing resolves.
pub async fn forget_item(pool: &SqlitePool, media_id: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query!("DELETE FROM media_watch_state WHERE media_id = ?", media_id)
        .execute(&mut *tx)
        .await?;
    delete_row(&mut tx, media_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Delete the row alone, keeping what people watched: the scanner's answer to a file that is gone.
/// A file that comes back at the same path gets the same id, and its progress with it.
pub async fn remove_row(pool: &SqlitePool, media_id: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    delete_row(&mut tx, media_id).await?;
    tx.commit().await?;
    Ok(())
}

/// The row, after the watch party records an older version left pointing at it. That table's
/// foreign key has no cascade, so with one of them left the row cannot be deleted at all.
async fn delete_row(conn: &mut sqlx::SqliteConnection, media_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM watch_parties WHERE media_id = ?")
        .bind(media_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query!("DELETE FROM media_items WHERE id = ?", media_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Hand what belongs to one library row to the row that takes its place (the same title at another
/// path), before the old row goes: everyone's progress, the watch history, and when the title was
/// added. Progress already on the new row is kept where it is the more recent.
///
/// `details` also takes the catalog match and any corrected title or numbering, for a file that was
/// only moved.
pub async fn carry_over(pool: &SqlitePool, old: &str, new: &str, details: bool) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO media_watch_state
             (user_id, media_id, position_ticks, played, play_count, last_played, updated_at)
         SELECT user_id, ?2, position_ticks, played, play_count, last_played, updated_at
         FROM media_watch_state WHERE media_id = ?1
         ON CONFLICT(user_id, media_id) DO UPDATE SET
             position_ticks = CASE WHEN excluded.updated_at > updated_at
                                   THEN excluded.position_ticks ELSE position_ticks END,
             played      = max(played, excluded.played),
             play_count  = max(play_count, excluded.play_count),
             last_played = max(COALESCE(last_played, excluded.last_played),
                               COALESCE(excluded.last_played, last_played)),
             updated_at  = max(updated_at, excluded.updated_at)",
    )
    .bind(old)
    .bind(new)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM media_watch_state WHERE media_id = ?")
        .bind(old)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE OR IGNORE watch_events SET item_id = ? WHERE item_id = ?")
        .bind(new)
        .bind(old)
        .execute(&mut *tx)
        .await?;
    // The earlier date: a title somebody already had must not look newly added, or a quick request
    // made in between would take it away.
    sqlx::query(
        "UPDATE media_items
         SET added_at = min(added_at, (SELECT added_at FROM media_items WHERE id = ?1))
         WHERE id = ?2 AND EXISTS (SELECT 1 FROM media_items WHERE id = ?1)",
    )
    .bind(old)
    .bind(new)
    .execute(&mut *tx)
    .await?;
    if details {
        copy_columns(&mut tx, old, new, &DETAIL_COLUMNS).await?;
        copy_columns(&mut tx, old, new, &MATCH_COLUMNS).await?;
        // A show's name comes from its own row, so an episode takes it only within one show.
        sqlx::query(
            "UPDATE media_items SET title = o.title, sort_title = o.sort_title
             FROM (SELECT type AS kind, title, sort_title, series_id AS show
                   FROM media_items WHERE id = ?1) AS o
             WHERE media_items.id = ?2 AND (o.kind <> 'episode' OR media_items.series_id IS o.show)",
        )
        .bind(old)
        .bind(new)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// What a person may have corrected on a title.
const DETAIL_COLUMNS: [&str; 5] = [
    "year",
    "season_number",
    "episode_number",
    "episode_title",
    "absolute_episode_number",
];

/// What matching a title to the catalog filled in, and a show's own settings.
const MATCH_COLUMNS: [&str; 11] = [
    "overview",
    "tmdb_id",
    "tvdb_id",
    "imdb_id",
    "poster_path",
    "backdrop_path",
    "genres",
    "popularity",
    "vote_average",
    "vote_count",
    "subtitle_numbering",
];

/// Copy columns from one row to another, leaving the target's own value where the source has none.
async fn copy_columns(
    conn: &mut sqlx::SqliteConnection,
    old: &str,
    new: &str,
    columns: &[&str],
) -> Result<()> {
    let set: Vec<String> = columns
        .iter()
        .map(|column| {
            format!(
                "{column} = COALESCE((SELECT {column} FROM media_items WHERE id = ?1), {column})"
            )
        })
        .collect();
    let sql = format!("UPDATE media_items SET {} WHERE id = ?2", set.join(", "));
    sqlx::query(&sql).bind(old).bind(new).execute(conn).await?;
    Ok(())
}

/// Finish moving a show whose folder was renamed: once none of its episodes are left under the old
/// row, the old row goes. `same_show` also carries its catalog match and settings to the new row,
/// for a folder whose name still says the same title.
pub async fn retire_series(pool: &SqlitePool, old: &str, new: &str, same_show: bool) -> Result<()> {
    let mut tx = pool.begin().await?;
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_items WHERE series_id = ?")
        .bind(old)
        .fetch_one(&mut *tx)
        .await?;
    if left > 0 {
        return Ok(());
    }
    if same_show {
        copy_columns(&mut tx, old, new, &MATCH_COLUMNS).await?;
        // Two columns the live database has and the migrations do not.
        let extra: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM pragma_table_info('media_items')
             WHERE name IN ('tmdb_episode_group', 'default_subtitle_lang')",
        )
        .fetch_all(&mut *tx)
        .await?;
        if !extra.is_empty() {
            let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
            copy_columns(&mut tx, old, new, &extra).await?;
        }
    }
    delete_row(&mut tx, old).await?;
    tx.commit().await?;
    Ok(())
}

/// Keep a moved file's subtitles: the ones still on disk, beside the file's new place or where they
/// were. What was fetched and is gone is left to the nightly scan, which looks for it again.
pub async fn carry_subtitles(
    pool: &SqlitePool,
    old: &str,
    new: &str,
    new_path: &str,
) -> Result<()> {
    let wants: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT id, subtitle_path FROM subtitle_wants
         WHERE media_item_id = ? AND status = 'downloaded'",
    )
    .bind(old)
    .fetch_all(pool)
    .await?;
    for (id, subtitle) in wants {
        let Some(subtitle) = subtitle.map(std::path::PathBuf::from) else {
            continue;
        };
        let beside = subtitle
            .file_name()
            .and_then(|name| Some(std::path::Path::new(new_path).parent()?.join(name)));
        let Some(found) = beside
            .into_iter()
            .chain([subtitle])
            .find(|path| path.is_file())
        else {
            continue;
        };
        sqlx::query(
            "UPDATE OR REPLACE subtitle_wants
             SET media_item_id = ?, media_path = ?, subtitle_path = ? WHERE id = ?",
        )
        .bind(new)
        .bind(new_path)
        .bind(found.to_string_lossy().as_ref())
        .bind(id)
        .execute(pool)
        .await?;
    }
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
        delete_row(&mut tx, id).await?;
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
