//! Session writes.
//!
//! The lifecycle rules live in `um-auth`; this is only the SQL that carries them out.

use sqlx::SqlitePool;

use crate::error::Result;

/// Record a new session.
#[allow(clippy::too_many_arguments)]
pub async fn insert(
    pool: &SqlitePool,
    id: &str,
    user_id: &str,
    ip_address: Option<&str>,
    user_agent: Option<&str>,
    device_name: &str,
    created_at: i64,
    expires_at: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO sessions
            (id, user_id, ip_address, user_agent, device_name, created_at, expires_at, last_seen)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        "#,
        id,
        user_id,
        ip_address,
        user_agent,
        device_name,
        created_at,
        expires_at,
        created_at
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Replace a session's id, restarting the rotation clock.
///
/// `created_at` is deliberately not touched: it is what the absolute ceiling is measured from,
/// and moving it is what makes that ceiling unreachable in the reference.
///
/// Answers whether this call did it: of two requests rotating the same id at once, the second
/// finds nothing left to replace, and its `new_id` must not be given to anyone.
pub async fn rotate(
    pool: &SqlitePool,
    old_id: &str,
    new_id: &str,
    now: i64,
    expires_at: i64,
) -> Result<bool> {
    // The old id is kept in `previous_id` so requests already in flight with it still resolve
    // for a short grace period (see `um_auth::session::ROTATION_GRACE`).
    let result = sqlx::query(
        "UPDATE sessions
         SET id = ?, previous_id = ?, rotated_at = ?, last_seen = ?, expires_at = ?
         WHERE id = ?",
    )
    .bind(new_id)
    .bind(old_id)
    .bind(now)
    .bind(now)
    .bind(expires_at)
    .bind(old_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Give a session whose current id was never used a fresh grace period for its previous one.
///
/// Does nothing once the current id has been used. The expiry is left alone on purpose, so an
/// id nobody ever acknowledges still runs out.
pub async fn reoffer(pool: &SqlitePool, id: &str, previous_id: &str, now: i64) -> Result<()> {
    sqlx::query(
        "UPDATE sessions SET rotated_at = ?, last_seen = ?
         WHERE id = ? AND previous_id = ? AND last_seen <= rotated_at",
    )
    .bind(now)
    .bind(now)
    .bind(id)
    .bind(previous_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Record that a session was used, and push the rolling expiry out.
pub async fn touch(pool: &SqlitePool, id: &str, now: i64, expires_at: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE sessions SET last_seen = ?, expires_at = ? WHERE id = ?",
        now,
        expires_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Drop a session. Not finding one is success — signing out twice is not an error.
pub async fn delete(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query!("DELETE FROM sessions WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Drop every session a user has except one. Returns how many went.
pub async fn delete_others(pool: &SqlitePool, user_id: &str, keep_id: &str) -> Result<u64> {
    let result = sqlx::query!(
        "DELETE FROM sessions WHERE user_id = ? AND id <> ?",
        user_id,
        keep_id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
