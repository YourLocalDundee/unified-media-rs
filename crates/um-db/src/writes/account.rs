//! Writes for the account surface: profile fields, passwords, sessions and registration.
//!
//! Every statement here is scoped by `user_id` wherever a caller could otherwise name a row it
//! does not own. That is not defence in depth over the route's own check — it is the same check,
//! written once where the SQL is, so a future caller cannot forget it.

use sqlx::SqlitePool;

use crate::error::Result;

/// Set a new password hash and clear the forced-change flag.
///
/// The two go together in every path that reaches this: an account only carries
/// `force_pw_change` until it has chosen a password of its own, and choosing one is exactly what
/// this records. Splitting them would leave a window where the new password is in place but the
/// account is still funnelled back to the change screen.
pub async fn set_password(
    pool: &SqlitePool,
    user_id: &str,
    password_hash: &str,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE users SET password_hash = ?, force_pw_change = 0, updated_at = ? WHERE id = ?",
        password_hash,
        now,
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Set or clear the display name.
///
/// `None` writes NULL rather than an empty string, so the UI's `display_name ?? username`
/// fallback works without also testing for a blank one.
pub async fn set_display_name(
    pool: &SqlitePool,
    user_id: &str,
    display_name: Option<&str>,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE users SET display_name = ?, updated_at = ? WHERE id = ?",
        display_name,
        now,
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Set the email address. The caller lowercases; the column's UNIQUE index is case-sensitive and
/// every read compares the bare column, so storing anything else would break both.
pub async fn set_email(pool: &SqlitePool, user_id: &str, email: &str, now: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE users SET email = ?, updated_at = ? WHERE id = ?",
        email,
        now,
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Overwrite all four demographic columns.
///
/// All four every time, including the ones the request did not mention. That is the reference's
/// behaviour and it is load-bearing for the form that drives it, which always submits the whole
/// set — a partial update here would silently keep a value the user had just cleared.
pub async fn set_demographics(
    pool: &SqlitePool,
    user_id: &str,
    first_name: Option<&str>,
    last_name: Option<&str>,
    bio: Option<&str>,
    location: Option<&str>,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        UPDATE users
        SET first_name = ?, last_name = ?, bio = ?, location = ?, updated_at = ?
        WHERE id = ?
        "#,
        first_name,
        last_name,
        bio,
        location,
        now,
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Set or clear the preferred quality profile.
///
/// `updated_at` is deliberately not touched, matching the reference — this is the one profile
/// write there that leaves it alone, and moving it would make the two implementations disagree
/// on a column the admin user list sorts by.
pub async fn set_default_quality_profile(
    pool: &SqlitePool,
    user_id: &str,
    profile_id: Option<i64>,
) -> Result<()> {
    sqlx::query!(
        "UPDATE users SET default_quality_profile_id = ? WHERE id = ?",
        profile_id,
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Drop one of a user's own sessions.
///
/// Scoped by `user_id`, so naming another account's session id deletes nothing rather than
/// signing that account out.
pub async fn delete_session_for_user(pool: &SqlitePool, id: &str, user_id: &str) -> Result<()> {
    sqlx::query!(
        "DELETE FROM sessions WHERE id = ? AND user_id = ?",
        id,
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Create an account from a verified pending registration.
///
/// Role and `is_active` are literals rather than parameters: this path exists only to complete a
/// self-service sign-up, and an ordinary active user is the only thing it may produce.
#[allow(clippy::too_many_arguments)]
pub async fn insert_registered_user(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    email: &str,
    password_hash: &str,
    first_name: Option<&str>,
    last_name: Option<&str>,
    bio: Option<&str>,
    location: Option<&str>,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO users
            (id, username, email, password_hash, role, first_name, last_name, bio, location,
             created_at, updated_at, is_active)
        VALUES (?, ?, ?, ?, 'user', ?, ?, ?, ?, ?, ?, 1)
        "#,
        id,
        username,
        email,
        password_hash,
        first_name,
        last_name,
        bio,
        location,
        now,
        now
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Count one wrong verification code against a pending registration.
pub async fn bump_pending_attempts(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE pending_registrations SET attempts = attempts + 1 WHERE id = ?",
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Drop a pending registration. Not finding one is success — every caller is either finishing it
/// or abandoning it, and both want the row gone.
pub async fn delete_pending_registration(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query!("DELETE FROM pending_registrations WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(())
}
