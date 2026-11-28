use sqlx::SqlitePool;
use um_models::{Session, User};

use crate::error::Result;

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
    let row = sqlx::query_as!(
        um_models::SessionWithUser,
        r#"
        SELECT
            s.id            AS "session_id!: String",
            s.user_id,
            s.created_at,
            s.rotated_at,
            u.username,
            u.display_name,
            u.role,
            u.force_pw_change
        FROM sessions s
        JOIN users u ON s.user_id = u.id
        WHERE s.id = ? AND s.expires_at > ? AND u.is_active = 1
        "#,
        id,
        now_ms
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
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
