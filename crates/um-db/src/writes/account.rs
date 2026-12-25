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

/// Give a pending registration a new code, with a fresh attempt count and expiry.
pub async fn replace_pending_code(
    pool: &SqlitePool,
    id: &str,
    code: &str,
    expires_at: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE pending_registrations SET code = ?, attempts = 0, expires_at = ? WHERE id = ?",
        code,
        expires_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Record a password-reset link by the hash of its token, replacing any the account already had
/// and clearing out everyone's expired ones.
pub async fn insert_password_reset(
    pool: &SqlitePool,
    id: &str,
    user_id: &str,
    token_hash: &str,
    expires_at: i64,
    now: i64,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "DELETE FROM password_resets WHERE user_id = ? OR expires_at < ?",
        user_id,
        now
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO password_resets (id, user_id, token_hash, expires_at, used, created_at)
         VALUES (?, ?, ?, ?, 0, ?)",
        id,
        user_id,
        token_hash,
        expires_at,
        now
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Spend a reset link: set the new password, clear the forced-change flag and sign the account
/// out everywhere. `false`, with nothing changed, when the link was already used.
///
/// One transaction, so a link cannot be spent without the password changing or the other way
/// round, and two requests holding the same link cannot both win.
pub async fn complete_password_reset(
    pool: &SqlitePool,
    token_hash: &str,
    user_id: &str,
    password_hash: &str,
    now: i64,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let claimed = sqlx::query!(
        "UPDATE password_resets SET used = 1 WHERE token_hash = ? AND used = 0",
        token_hash
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if claimed == 0 {
        return Ok(false);
    }
    sqlx::query!(
        "UPDATE users SET password_hash = ?, updated_at = ?, force_pw_change = 0 WHERE id = ?",
        password_hash,
        now,
        user_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM sessions WHERE user_id = ?", user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// Drop a pending registration. Not finding one is success — every caller is either finishing it
/// or abandoning it, and both want the row gone.
pub async fn delete_pending_registration(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query!("DELETE FROM pending_registrations WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDb;

    const NOW: i64 = 1_760_000_000_000;

    async fn user(pool: &SqlitePool, id: &str, username: &str, force_pw_change: i64) {
        sqlx::query(
            "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                                is_active, force_pw_change, first_name, last_name, bio, location)
             VALUES (?, ?, ?, 'old-hash', 'user', 0, 0, 1, ?, 'First', 'Last', 'Bio', 'Here')",
        )
        .bind(id)
        .bind(username)
        .bind(format!("{username}@example.test"))
        .bind(force_pw_change)
        .execute(pool)
        .await
        .expect("insert user");
    }

    /// One column of a user row, as text, so NULL is distinguishable from a value.
    async fn column(pool: &SqlitePool, user_id: &str, name: &str) -> Option<String> {
        let sql = format!("SELECT CAST({name} AS TEXT) FROM users WHERE id = ?");
        sqlx::query_scalar(&sql)
            .bind(user_id)
            .fetch_one(pool)
            .await
            .expect("read column")
    }

    #[tokio::test]
    async fn setting_a_password_also_clears_the_forced_change() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", 1).await;

        set_password(db.pool(), "u1", "new-hash", NOW)
            .await
            .unwrap();

        // The two go together in every path that reaches this: splitting them would leave the
        // account funnelled back to the change screen with a password it has already chosen.
        assert_eq!(
            column(db.pool(), "u1", "password_hash").await,
            Some("new-hash".to_string())
        );
        assert_eq!(
            column(db.pool(), "u1", "force_pw_change").await,
            Some("0".to_string())
        );
        assert_eq!(
            column(db.pool(), "u1", "updated_at").await,
            Some(NOW.to_string())
        );
    }

    #[tokio::test]
    async fn a_cleared_display_name_is_null_rather_than_empty() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", 0).await;

        set_display_name(db.pool(), "u1", Some("Joe"), NOW)
            .await
            .unwrap();
        assert_eq!(
            column(db.pool(), "u1", "display_name").await,
            Some("Joe".to_string())
        );

        set_display_name(db.pool(), "u1", None, NOW).await.unwrap();
        assert_eq!(column(db.pool(), "u1", "display_name").await, None);
    }

    #[tokio::test]
    async fn demographics_are_written_as_a_whole_set() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", 0).await;

        // Only one field supplied, and the other three are cleared rather than preserved. That is
        // the reference's behaviour, and the form driving it always submits all four.
        set_demographics(db.pool(), "u1", None, None, Some("Just a bio"), None, NOW)
            .await
            .unwrap();

        assert_eq!(column(db.pool(), "u1", "first_name").await, None);
        assert_eq!(column(db.pool(), "u1", "last_name").await, None);
        assert_eq!(
            column(db.pool(), "u1", "bio").await,
            Some("Just a bio".to_string())
        );
        assert_eq!(column(db.pool(), "u1", "location").await, None);
    }

    #[tokio::test]
    async fn choosing_a_default_quality_profile_leaves_updated_at_alone() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", 0).await;
        sqlx::query("INSERT INTO quality_profiles (id, name) VALUES (1, 'Shared')")
            .execute(db.pool())
            .await
            .unwrap();

        set_default_quality_profile(db.pool(), "u1", Some(1))
            .await
            .unwrap();
        assert_eq!(
            column(db.pool(), "u1", "default_quality_profile_id").await,
            Some("1".to_string())
        );
        // The one profile write in the reference that does not stamp `updated_at`. The admin user
        // list sorts by that column, so moving it would make the two disagree on order.
        assert_eq!(
            column(db.pool(), "u1", "updated_at").await,
            Some("0".to_string())
        );

        set_default_quality_profile(db.pool(), "u1", None)
            .await
            .unwrap();
        assert_eq!(
            column(db.pool(), "u1", "default_quality_profile_id").await,
            None
        );
    }

    #[tokio::test]
    async fn a_session_delete_is_scoped_to_its_owner() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", 0).await;
        user(db.pool(), "u2", "ada", 0).await;
        for (id, owner) in [("mine", "u1"), ("hers", "u2")] {
            sqlx::query(
                "INSERT INTO sessions (id, user_id, created_at, expires_at, last_seen)
                 VALUES (?, ?, 0, ?, 0)",
            )
            .bind(id)
            .bind(owner)
            .bind(NOW)
            .execute(db.pool())
            .await
            .unwrap();
        }

        // Naming another account's session deletes nothing rather than signing it out.
        delete_session_for_user(db.pool(), "hers", "u1")
            .await
            .unwrap();
        delete_session_for_user(db.pool(), "mine", "u1")
            .await
            .unwrap();

        let remaining: Vec<String> = sqlx::query_scalar("SELECT id FROM sessions ORDER BY id")
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(remaining, ["hers"]);
    }

    #[tokio::test]
    async fn a_registered_account_is_an_ordinary_active_user() {
        let db = TestDb::new().await.unwrap();

        insert_registered_user(
            db.pool(),
            "new1",
            "ada",
            "ada@example.test",
            "hash",
            Some("Ada"),
            None,
            None,
            None,
            NOW,
        )
        .await
        .unwrap();

        // Role and is_active are literals in the statement: this path completes a self-service
        // sign-up and may produce nothing else.
        assert_eq!(
            column(db.pool(), "new1", "role").await,
            Some("user".to_string())
        );
        assert_eq!(
            column(db.pool(), "new1", "is_active").await,
            Some("1".to_string())
        );
        assert_eq!(
            column(db.pool(), "new1", "first_name").await,
            Some("Ada".to_string())
        );
        assert_eq!(column(db.pool(), "new1", "bio").await, None);
    }

    #[tokio::test]
    async fn a_pending_registration_counts_its_wrong_codes_and_can_be_discarded() {
        let db = TestDb::new().await.unwrap();
        sqlx::query(
            "INSERT INTO pending_registrations
                 (id, email, username, password_hash, code, attempts, expires_at, created_at)
             VALUES ('p1', 'ada@example.test', 'ada', 'hash', '123456', 0, ?, 0)",
        )
        .bind(NOW)
        .execute(db.pool())
        .await
        .unwrap();

        bump_pending_attempts(db.pool(), "p1").await.unwrap();
        bump_pending_attempts(db.pool(), "p1").await.unwrap();
        let attempts: i64 =
            sqlx::query_scalar("SELECT attempts FROM pending_registrations WHERE id = 'p1'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(attempts, 2);

        delete_pending_registration(db.pool(), "p1").await.unwrap();
        // Deleting one that is already gone is success — every caller is either finishing the
        // registration or abandoning it, and both want the row gone.
        delete_pending_registration(db.pool(), "p1").await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_registrations")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
