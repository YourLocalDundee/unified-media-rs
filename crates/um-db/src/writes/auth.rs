//! Writes the sign-in path makes.

use sqlx::SqlitePool;

use crate::error::Result;

/// Record a sign-in attempt, successful or not.
///
/// Written for every attempt, including ones that fail before a password is checked, because it
/// is what the repeated-failure delay counts and what the audit trail reads.
pub async fn record_login_attempt(
    pool: &SqlitePool,
    ip: &str,
    username: &str,
    success: bool,
    now: i64,
) -> Result<()> {
    let lowered = username.to_lowercase();
    let success = i64::from(success);
    sqlx::query!(
        "INSERT INTO login_attempts (ip_address, username, success, created_at)
         VALUES (?, ?, ?, ?)",
        ip,
        lowered,
        success,
        now
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Note that an account signed in.
pub async fn touch_last_login(pool: &SqlitePool, user_id: &str, now: i64) -> Result<()> {
    sqlx::query!("UPDATE users SET last_login = ? WHERE id = ?", now, user_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Append to the audit trail.
///
/// `details` is a JSON string; the column is TEXT, not a JSON type. Callers treat a failure here
/// as non-fatal — an audit write that fails must never turn a successful action into an error.
///
/// `country` and `city` say where `ip` is, and are empty for an event with no address.
#[allow(clippy::too_many_arguments)]
pub async fn record_audit_event(
    pool: &SqlitePool,
    event_type: &str,
    details: &str,
    user_id: Option<&str>,
    username: Option<&str>,
    ip: Option<&str>,
    country: &str,
    city: &str,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "INSERT INTO audit_log (user_id, username, event_type, details, ip_address, country, city, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        user_id,
        username,
        event_type,
        details,
        ip,
        country,
        city,
        now
    )
    .execute(pool)
    .await?;
    Ok(())
}
