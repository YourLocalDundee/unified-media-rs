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

/// Sign-in attempts are read back over a few minutes at most.
const LOGIN_ATTEMPTS_KEPT_MS: i64 = 24 * 60 * 60 * 1000;
const AUDIT_LOG_KEPT_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// After its own expiry, not after it was created: an expired session is already unusable, and
/// stays visible for a week in case someone is investigating.
const SESSIONS_KEPT_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// After its own expiry, likewise.
const PENDING_REGISTRATIONS_KEPT_MS: i64 = 24 * 60 * 60 * 1000;

/// Drop sign-in attempts, audit entries, expired sessions and expired sign-ups past their keep
/// time, returning how many rows went. Nothing else removes them, so without this they grow for as
/// long as the database lives.
pub async fn prune_auth_tables(pool: &SqlitePool, now: i64) -> Result<u64> {
    let before = now - LOGIN_ATTEMPTS_KEPT_MS;
    let attempts = sqlx::query!("DELETE FROM login_attempts WHERE created_at < ?", before)
        .execute(pool)
        .await?;
    let before = now - AUDIT_LOG_KEPT_MS;
    let audit = sqlx::query!("DELETE FROM audit_log WHERE created_at < ?", before)
        .execute(pool)
        .await?;
    let before = now - SESSIONS_KEPT_MS;
    let sessions = sqlx::query!("DELETE FROM sessions WHERE expires_at < ?", before)
        .execute(pool)
        .await?;
    let before = now - PENDING_REGISTRATIONS_KEPT_MS;
    let pending = sqlx::query!(
        "DELETE FROM pending_registrations WHERE expires_at < ?",
        before
    )
    .execute(pool)
    .await?;
    Ok(attempts.rows_affected()
        + audit.rows_affected()
        + sessions.rows_affected()
        + pending.rows_affected())
}
