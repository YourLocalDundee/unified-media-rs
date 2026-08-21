//! Opening and closing an upgrade record.

use sqlx::SqlitePool;

use crate::error::Result;

/// Record an upgrade that is about to be downloaded, returning its id.
///
/// `old_file_paths` is a JSON array, captured *before* the grab: it is the only record of what the
/// upgrade is replacing, and the library rows it names will have been rewritten by the time the
/// replacement imports.
#[allow(clippy::too_many_arguments)]
pub async fn open(
    pool: &SqlitePool,
    item_id: i64,
    tmdb_id: i64,
    media_type: &str,
    old_info_hash: Option<&str>,
    old_file_paths: &str,
    old_score: i64,
    new_info_hash: &str,
    new_release: &str,
    created_at: i64,
) -> Result<i64> {
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO pending_upgrades
            (item_id, tmdb_id, media_type, old_info_hash, old_file_paths, old_score,
             new_info_hash, new_release, status, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?)
        RETURNING id AS "id!: i64"
        "#,
        item_id,
        tmdb_id,
        media_type,
        old_info_hash,
        old_file_paths,
        old_score,
        new_info_hash,
        new_release,
        created_at
    )
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// Close a row as `completed` or `failed`.
pub async fn finish(pool: &SqlitePool, id: i64, status: &str, completed_at: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE pending_upgrades SET status = ?, completed_at = ? WHERE id = ? AND status = 'pending'",
        status,
        completed_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}
