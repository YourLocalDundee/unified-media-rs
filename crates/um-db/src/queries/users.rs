use sqlx::SqlitePool;
use um_models::{Session, User};

use crate::error::Result;

/// Whether there is any account at all.
pub async fn any(pool: &SqlitePool) -> Result<bool> {
    let row = sqlx::query_scalar!("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(pool)
        .await?;
    Ok(row != 0)
}

/// Look up an account by username. `username` carries a unique index.
pub async fn by_username(pool: &SqlitePool, username: &str) -> Result<Option<User>> {
    let row = sqlx::query_as!(
        User,
        r#"
        SELECT
            id                          AS "id!: String",
            username,
            email,
            password_hash,
            role,
            created_at,
            updated_at,
            last_login,
            is_active,
            invite_used,
            force_pw_change,
            display_name,
            first_name,
            last_name,
            bio,
            location,
            default_quality_profile_id,
            is_guest
        FROM users
        WHERE username = ?
        "#,
        username
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// A session that has not expired yet. Expiry is checked in SQL so a stale row can never
/// authenticate anything, matching the old app `getSession()` behaviour.
pub async fn live_session(pool: &SqlitePool, id: &str, now_ms: i64) -> Result<Option<Session>> {
    let row = sqlx::query_as!(
        Session,
        r#"
        SELECT
            id          AS "id!: String",
            user_id,
            ip_address,
            user_agent,
            created_at,
            expires_at,
            last_seen,
            device_name
        FROM sessions
        WHERE id = ? AND expires_at > ?
        "#,
        id,
        now_ms
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// A live session and the account behind it, or nothing.
///
/// Expiry and `is_active` are both checked in SQL so neither a stale row nor a suspended account
/// can authenticate anything, matching the old app `getSession()` join.
pub async fn session_with_user(
    pool: &SqlitePool,
    id: &str,
    now_ms: i64,
) -> Result<Option<um_models::SessionWithUser>> {
    let row = sqlx::query(
        "SELECT s.id, s.user_id, s.created_at, s.rotated_at, s.last_seen, u.username,
                u.display_name, u.role, u.force_pw_change
         FROM sessions s
         JOIN users u ON s.user_id = u.id
         WHERE s.id = ? AND s.expires_at > ? AND u.is_active = 1",
    )
    .bind(id)
    .bind(now_ms)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(session_with_user_row))
}

/// A session found by the id it had before its last rotation, if that rotation happened at or
/// after `rotated_since`, or if the id it was given then has never been used. Same expiry and
/// `is_active` checks as `session_with_user`.
pub async fn session_by_previous_id(
    pool: &SqlitePool,
    previous_id: &str,
    now_ms: i64,
    rotated_since: i64,
) -> Result<Option<um_models::SessionWithUser>> {
    let row = sqlx::query(
        "SELECT s.id, s.user_id, s.created_at, s.rotated_at, s.last_seen, u.username,
                u.display_name, u.role, u.force_pw_change
         FROM sessions s
         JOIN users u ON s.user_id = u.id
         WHERE s.previous_id = ? AND (s.rotated_at >= ? OR s.last_seen <= s.rotated_at)
           AND s.expires_at > ? AND u.is_active = 1",
    )
    .bind(previous_id)
    .bind(rotated_since)
    .bind(now_ms)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(session_with_user_row))
}

fn session_with_user_row(r: &sqlx::sqlite::SqliteRow) -> um_models::SessionWithUser {
    use sqlx::Row;
    um_models::SessionWithUser {
        session_id: r.get("id"),
        user_id: r.get("user_id"),
        created_at: r.get("created_at"),
        rotated_at: r.get("rotated_at"),
        last_seen: r.get("last_seen"),
        username: r.get("username"),
        display_name: r.get("display_name"),
        role: r.get("role"),
        force_pw_change: r.get("force_pw_change"),
    }
}

/// Look up an account by username, case-insensitively.
///
/// Sign-in is case-insensitive in the reference, so "Admin" and "admin" are the same account.
/// The unique index on `username` is case-sensitive, so this is a scan rather than a seek — fine
/// at this table's size, and the alternative is a schema change the reference does not have.
pub async fn by_username_ci(pool: &SqlitePool, username: &str) -> Result<Option<User>> {
    let row = sqlx::query_as!(
        User,
        r#"
        SELECT
            id                          AS "id!: String",
            username, email, password_hash, role, created_at, updated_at, last_login,
            is_active, invite_used, force_pw_change, display_name, first_name, last_name,
            bio, location, default_quality_profile_id, is_guest
        FROM users
        WHERE LOWER(username) = LOWER(?)
        "#,
        username
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// How many times this username has failed to sign in since `since_ms`.
///
/// Drives the artificial delay on repeated failures. Counted per username rather than per IP so
/// that spreading an attack across addresses does not reset it.
pub async fn recent_failed_logins(pool: &SqlitePool, username: &str, since_ms: i64) -> Result<i64> {
    let count = sqlx::query_scalar!(
        r#"
        SELECT COUNT(*) AS "count!: i64"
        FROM login_attempts
        WHERE LOWER(username) = LOWER(?) AND success = 0 AND created_at > ?
        "#,
        username,
        since_ms
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// The ids of every trusted account (`users.auto_approve = 1`).
pub async fn trusted_ids(pool: &SqlitePool) -> Result<Vec<String>> {
    Ok(
        sqlx::query_scalar::<_, String>("SELECT id FROM users WHERE auto_approve = 1")
            .fetch_all(pool)
            .await?,
    )
}

/// Whether one account is trusted. An unknown id is not.
pub async fn is_trusted(pool: &SqlitePool, id: &str) -> Result<bool> {
    let flag = sqlx::query_scalar::<_, i64>("SELECT auto_approve FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(flag == Some(1))
}
