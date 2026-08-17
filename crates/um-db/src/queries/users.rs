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
/// authenticate anything, matching the TS `getSession()` behaviour.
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
