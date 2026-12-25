//! Writes behind `/api/admin`.
//!
//! ### The partial update is one statement, not a built one
//!
//! `PATCH /api/admin/users/{id}` accepts three fields from an allowlist and the reference builds
//! its `SET` clause from whichever arrived. `COALESCE(?, column)` does the same job in a literal
//! the macro can check: a `None` leaves the column as it was. The route still has to refuse an
//! empty patch itself — the reference answers 400 `Nothing to update`, and this statement would
//! happily write nothing but `updated_at`.
//!
//! ### Three of these routes do not check that the account exists
//!
//! `activate`, `suspend` and `reset-password` run their `UPDATE` against whatever id they are
//! given and answer `{ ok: true }` either way, so an unknown id is a 200 with no row touched.
//! That is the reference's behaviour and it is reproduced rather than tightened: a 404 here would
//! be a better API and a different one. `PATCH` and `DELETE` *do* read the row first, because
//! they have decisions to make about it.

use sqlx::SqlitePool;

use crate::error::Result;

/// Create the first account of a new install, an active admin with no address.
pub async fn insert_first_admin(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    password_hash: &str,
    force_pw_change: bool,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "INSERT INTO users (id, username, role, password_hash, created_at, updated_at, is_active,
                            force_pw_change)
         VALUES (?, ?, 'admin', ?, ?, ?, 1, ?)",
        id,
        username,
        password_hash,
        now,
        now,
        force_pw_change
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Create an account.
///
/// `force_pw_change` is set on every account made this way: the password an admin types is a
/// handover credential, not the user's own.
#[allow(clippy::too_many_arguments)]
pub async fn create_user(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    email: &str,
    password_hash: &str,
    role: &str,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                            is_active, force_pw_change)
         VALUES (?, ?, ?, ?, ?, ?, ?, 1, 1)",
        id,
        username,
        email,
        password_hash,
        role,
        now,
        now
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The fields `PATCH /api/admin/users/{id}` may set. Anything absent is left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserEdit {
    pub role: Option<String>,
    pub is_active: Option<i64>,
    pub force_pw_change: Option<i64>,
}

impl UserEdit {
    /// Whether the patch would change anything but `updated_at`.
    pub fn is_empty(&self) -> bool {
        self.role.is_none() && self.is_active.is_none() && self.force_pw_change.is_none()
    }
}

/// Apply an allowlisted partial update.
pub async fn patch_user(pool: &SqlitePool, id: &str, edit: &UserEdit, now: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE users
            SET role            = COALESCE(?, role),
                is_active       = COALESCE(?, is_active),
                force_pw_change = COALESCE(?, force_pw_change),
                updated_at      = ?
          WHERE id = ?",
        edit.role,
        edit.is_active,
        edit.force_pw_change,
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete an account, its sessions and its watch history.
///
/// One transaction, where the reference runs three statements loose. The order is the reference's
/// — children before the row they hang off — and the transaction only decides what a failure
/// halfway through leaves behind: nothing, rather than a user whose history is already gone.
pub async fn delete_user(pool: &SqlitePool, id: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query!("DELETE FROM sessions WHERE user_id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("DELETE FROM watch_events WHERE user_id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("DELETE FROM users WHERE id = ?", id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Re-enable an account.
///
/// No `updated_at` — the reference's `activate` and `suspend` both leave it, where its `PATCH`
/// sets it. Reproduced rather than made consistent.
pub async fn activate_user(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query!("UPDATE users SET is_active = 1 WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Suspend an account. The caller drops its sessions; suspension that waited for the next request
/// would leave a live cookie working.
pub async fn suspend_user(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query!("UPDATE users SET is_active = 0 WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Replace an account's password and force a change at next sign-in.
pub async fn reset_password(pool: &SqlitePool, id: &str, hash: &str, now: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE users SET password_hash = ?, force_pw_change = 1, updated_at = ? WHERE id = ?",
        hash,
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Drop every session an account holds, so a demotion, suspension or forced password change takes
/// effect now rather than whenever the holder next asks for something.
pub async fn revoke_user_sessions(pool: &SqlitePool, user_id: &str) -> Result<u64> {
    let result = sqlx::query!("DELETE FROM sessions WHERE user_id = ?", user_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

/// Drop every session except the acting admin's own, and say how many went.
///
/// Keeping the caller's own session is the whole point: a mass revoke that also signed the admin
/// out would leave nobody able to undo it.
pub async fn revoke_all_sessions_except(pool: &SqlitePool, keep_id: &str) -> Result<u64> {
    let result = sqlx::query!("DELETE FROM sessions WHERE id != ?", keep_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

/// Mark an account trusted or not: a trusted account's requests are approved as they are made.
/// Returns how many rows changed (0 = no such account). Runtime-checked rather than `query!`,
/// so the offline query cache did not need regenerating for the new column.
pub async fn set_auto_approve(pool: &SqlitePool, id: &str, trusted: bool, now: i64) -> Result<u64> {
    let result = sqlx::query("UPDATE users SET auto_approve = ?, updated_at = ? WHERE id = ?")
        .bind(i64::from(trusted))
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

/// Set an account's password hash by username, clearing the forced-change flag. Used by the
/// `um-api set-password` command. Returns how many rows changed (0 = no such account).
pub async fn set_password_by_username(
    pool: &SqlitePool,
    username: &str,
    hash: &str,
    now: i64,
) -> Result<u64> {
    let result = sqlx::query(
        "UPDATE users SET password_hash = ?, force_pw_change = 0, updated_at = ? \
         WHERE username = ? COLLATE NOCASE",
    )
    .bind(hash)
    .bind(now)
    .bind(username)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
