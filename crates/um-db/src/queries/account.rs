//! Reads for the account surface: profile, sessions, watch history and registration.
//!
//! Everything here is scoped to one account. Nothing in this module takes a user id as an
//! *optional* filter, because every route that reaches it has already required a session — a
//! query that could accidentally answer for the whole table is the IDOR the reference's
//! `WHERE ... AND user_id = ?` clauses exist to prevent, and the shape is kept here rather than
//! left to the caller.

use serde::Serialize;
use sqlx::SqlitePool;

use crate::error::Result;

/// The stored hash for one account.
///
/// Read on its own rather than as part of a whole [`um_models::User`], because the routes that
/// want it want nothing else and a password hash should travel no further than it has to.
pub async fn password_hash(pool: &SqlitePool, user_id: &str) -> Result<Option<String>> {
    let row = sqlx::query_scalar!("SELECT password_hash FROM users WHERE id = ?", user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

/// Whether some *other* account already holds this address.
///
/// The address is compared against the bare `email` column, not `LOWER(email)`: every write
/// lowercases before storing, so the bare compare is both correct and able to use the UNIQUE
/// index, where wrapping the column in a function would force a scan.
pub async fn email_held_by_other(pool: &SqlitePool, email: &str, user_id: &str) -> Result<bool> {
    let taken = sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT 1 FROM users WHERE email = ? AND id <> ?) AS "taken!: i64""#,
        email,
        user_id
    )
    .fetch_one(pool)
    .await?;
    Ok(taken == 1)
}

/// Whether an address belongs to any account at all.
pub async fn email_registered(pool: &SqlitePool, email: &str) -> Result<bool> {
    let taken = sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT 1 FROM users WHERE email = ?) AS "taken!: i64""#,
        email
    )
    .fetch_one(pool)
    .await?;
    Ok(taken == 1)
}

/// Whether a username is already an account, case-insensitively.
pub async fn username_registered(pool: &SqlitePool, username: &str) -> Result<bool> {
    let taken = sqlx::query_scalar!(
        r#"
        SELECT EXISTS(SELECT 1 FROM users WHERE LOWER(username) = LOWER(?)) AS "taken!: i64"
        "#,
        username
    )
    .fetch_one(pool)
    .await?;
    Ok(taken == 1)
}

/// Whether a username is unavailable — held by an account, or by a live pending registration.
///
/// One round trip where the reference makes two, which changes nothing about the answer: both
/// halves are read at the same instant either way, and the route combines them with an `and`.
/// A pending row that has expired does not count, so a registration abandoned mid-verification
/// releases the name.
pub async fn username_taken(pool: &SqlitePool, username: &str, now: i64) -> Result<bool> {
    let taken = sqlx::query_scalar!(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM users WHERE LOWER(username) = LOWER(?)
            UNION ALL
            SELECT 1 FROM pending_registrations
            WHERE LOWER(username) = LOWER(?) AND expires_at > ?
        ) AS "taken!: i64"
        "#,
        username,
        username,
        now
    )
    .fetch_one(pool)
    .await?;
    Ok(taken == 1)
}

/// Who a password-reset mail goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetTarget {
    pub id: String,
    pub username: String,
    pub email: String,
}

/// The active account behind an address.
///
/// The caller answers the same `200 {ok:true}` whether this finds anything or not, which is what
/// stops the route being an address oracle.
pub async fn active_account_by_email(
    pool: &SqlitePool,
    email: &str,
) -> Result<Option<ResetTarget>> {
    let row = sqlx::query_as!(
        ResetTarget,
        r#"SELECT id AS "id!: String", username, email AS "email!: String"
           FROM users WHERE email = ? AND is_active = 1"#,
        email
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// An account's username, whatever state the account is in.
pub async fn username_by_id(pool: &SqlitePool, user_id: &str) -> Result<Option<String>> {
    let row = sqlx::query_scalar!("SELECT username FROM users WHERE id = ?", user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

/// An issued password-reset link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordReset {
    pub user_id: String,
    pub expires_at: i64,
    pub used: i64,
}

/// The reset a token's hash names, used or not.
pub async fn password_reset(pool: &SqlitePool, token_hash: &str) -> Result<Option<PasswordReset>> {
    let row = sqlx::query_as!(
        PasswordReset,
        "SELECT user_id, expires_at, used FROM password_resets WHERE token_hash = ?",
        token_hash
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Who owns a quality profile: `Some(None)` is a shared profile, `None` is no such profile.
///
/// The two are deliberately not collapsed. A missing profile is a 404 and a profile owned by
/// someone else is a 403, and telling them apart is the whole point of the read.
pub async fn quality_profile_owner(
    pool: &SqlitePool,
    profile_id: i64,
) -> Result<Option<Option<String>>> {
    let row = sqlx::query_scalar!(
        "SELECT user_id FROM quality_profiles WHERE id = ?",
        profile_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// One row of the sessions list, as the settings page renders it.
///
/// `device_name` is nullable because rows predating the column exist; the route derives a label
/// from the user agent when it is absent rather than backfilling, since the same pure function
/// produces the same answer either way and old rows age out inside the 30-day TTL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountSession {
    pub id: String,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub device_name: Option<String>,
    pub created_at: i64,
    pub last_seen: i64,
    pub expires_at: i64,
}

/// Every session a user holds, most recently used first.
pub async fn sessions_for_user(pool: &SqlitePool, user_id: &str) -> Result<Vec<AccountSession>> {
    let rows = sqlx::query_as!(
        AccountSession,
        r#"
        SELECT
            id          AS "id!: String",
            ip_address,
            user_agent,
            device_name,
            created_at,
            last_seen,
            expires_at
        FROM sessions
        WHERE user_id = ?
        ORDER BY last_seen DESC
        "#,
        user_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Whether a session id names a session belonging to this user.
///
/// Scoped by `user_id` so that one account cannot learn whether another account's session id
/// exists — the check and the delete that follows it are both written the same way.
pub async fn session_belongs_to(pool: &SqlitePool, id: &str, user_id: &str) -> Result<bool> {
    let found = sqlx::query_scalar!(
        r#"
        SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ? AND user_id = ?) AS "found!: i64"
        "#,
        id,
        user_id
    )
    .fetch_one(pool)
    .await?;
    Ok(found == 1)
}

/// One row of `/api/auth/history`.
///
/// The column names are the wire names: the reference selects these columns and hands the rows
/// straight out, so renaming any of them here would change the response.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WatchHistoryEvent {
    pub id: i64,
    pub item_id: String,
    pub item_title: String,
    pub series_title: Option<String>,
    pub item_type: String,
    pub season_num: Option<i64>,
    pub episode_num: Option<i64>,
    pub progress_pct: Option<f64>,
    pub watched_sec: Option<i64>,
    pub duration_sec: Option<i64>,
    pub completed: Option<i64>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

/// How many history rows match, for the page count the client renders.
///
/// The filter arrives as two ordinary bind parameters rather than as four hand-written queries,
/// which is the shape `queries::media::items_by_type` is forced into. It works here and not
/// there because the clause being varied is a *value* comparison: `item_type = ?` with an empty
/// sentinel meaning "any" says exactly what the reference's appended `AND item_type = ?` says,
/// where `type IN (…)` versus `type = ?` differs in structure and cannot be one literal.
pub async fn watch_history_count(
    pool: &SqlitePool,
    user_id: &str,
    item_type: &str,
    completed_only: i64,
) -> Result<i64> {
    let count = sqlx::query_scalar!(
        r#"
        SELECT COUNT(*) AS "count!: i64"
        FROM watch_events
        WHERE user_id = ?
          AND (? = '' OR item_type = ?)
          AND (? = 0 OR completed = 1)
        "#,
        user_id,
        item_type,
        item_type,
        completed_only
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// One page of history, newest first.
pub async fn watch_history_page(
    pool: &SqlitePool,
    user_id: &str,
    item_type: &str,
    completed_only: i64,
    limit: i64,
    offset: i64,
) -> Result<Vec<WatchHistoryEvent>> {
    let rows = sqlx::query_as!(
        WatchHistoryEvent,
        r#"
        SELECT
            id            AS "id!: i64",
            item_id,
            item_title,
            series_title,
            item_type,
            season_num,
            episode_num,
            progress_pct,
            watched_sec,
            duration_sec,
            completed,
            started_at,
            ended_at
        FROM watch_events
        WHERE user_id = ?
          AND (? = '' OR item_type = ?)
          AND (? = 0 OR completed = 1)
        ORDER BY started_at DESC
        LIMIT ? OFFSET ?
        "#,
        user_id,
        item_type,
        item_type,
        completed_only,
        limit,
        offset
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A registration waiting on its emailed code.
///
/// Nothing in the running reference can create one of these any more — `POST /api/auth/register`
/// answers `403 Registration is closed` unconditionally — so in practice the table is empty and
/// the routes that read it always take their refusal branch. The read is ported anyway because a
/// database seeded from a snapshot taken before registration closed can still carry rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRegistration {
    pub id: String,
    pub email: String,
    pub username: String,
    pub password_hash: String,
    pub code: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub bio: Option<String>,
    pub location: Option<String>,
    pub attempts: i64,
    pub expires_at: i64,
}

/// One pending registration by id, or nothing.
pub async fn pending_registration(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<PendingRegistration>> {
    let row = sqlx::query_as!(
        PendingRegistration,
        r#"
        SELECT
            id            AS "id!: String",
            email,
            username,
            password_hash,
            code,
            first_name,
            last_name,
            bio,
            location,
            attempts,
            expires_at
        FROM pending_registrations
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Which profile this user's new requests default to, if they have chosen one.
///
/// `Ok(None)` covers both "no such user" and "has not chosen", which the caller cannot tell apart
/// and does not need to: it holds a live session, so the user exists, and the answer either way is
/// the same null the reference sends.
pub async fn default_quality_profile(pool: &SqlitePool, user_id: &str) -> Result<Option<i64>> {
    let row = sqlx::query_scalar!(
        r#"SELECT default_quality_profile_id AS "id?: i64" FROM users WHERE id = ?"#,
        user_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.flatten())
}

/// The caller's own profile fields, as the settings page shows them.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub username: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub bio: Option<String>,
    pub location: Option<String>,
}

/// One user's [`Profile`].
pub async fn profile(pool: &SqlitePool, user_id: &str) -> Result<Option<Profile>> {
    let row = sqlx::query_as::<_, Profile>(
        "SELECT username, email, display_name, first_name, last_name, bio, location FROM users WHERE id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDb;

    const NOW: i64 = 1_760_000_000_000;

    async fn user(pool: &SqlitePool, id: &str, username: &str, email: Option<&str>, active: i64) {
        sqlx::query(
            "INSERT INTO users (id, username, email, password_hash, role, created_at, updated_at,
                                is_active)
             VALUES (?, ?, ?, 'hash', 'user', 0, 0, ?)",
        )
        .bind(id)
        .bind(username)
        .bind(email)
        .bind(active)
        .execute(pool)
        .await
        .expect("insert user");
    }

    async fn pending(pool: &SqlitePool, id: &str, username: &str, expires_at: i64) {
        sqlx::query(
            "INSERT INTO pending_registrations
                 (id, email, username, password_hash, code, attempts, expires_at, created_at)
             VALUES (?, ?, ?, 'hash', '123456', 0, ?, 0)",
        )
        .bind(id)
        .bind(format!("{username}@example.test"))
        .bind(username)
        .bind(expires_at)
        .execute(pool)
        .await
        .expect("insert pending registration");
    }

    async fn session(pool: &SqlitePool, id: &str, user_id: &str, last_seen: i64) {
        sqlx::query(
            "INSERT INTO sessions (id, user_id, created_at, expires_at, last_seen)
             VALUES (?, ?, 0, ?, ?)",
        )
        .bind(id)
        .bind(user_id)
        .bind(NOW + 1000)
        .bind(last_seen)
        .execute(pool)
        .await
        .expect("insert session");
    }

    async fn event(
        pool: &SqlitePool,
        user_id: &str,
        item_id: &str,
        item_type: &str,
        completed: i64,
        started_at: i64,
    ) {
        sqlx::query(
            "INSERT INTO watch_events
                 (user_id, item_id, item_title, item_type, completed, started_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(item_id)
        .bind(format!("Title {item_id}"))
        .bind(item_type)
        .bind(completed)
        .bind(started_at)
        .execute(pool)
        .await
        .expect("insert watch event");
    }

    #[tokio::test]
    async fn an_address_is_compared_case_sensitively_and_a_username_is_not() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", Some("joe@example.test"), 1).await;

        // Every write lowercases before storing, so the bare compare is the correct one — and it
        // is the one that can use the UNIQUE index.
        assert!(email_registered(db.pool(), "joe@example.test")
            .await
            .unwrap());
        assert!(!email_registered(db.pool(), "JOE@EXAMPLE.TEST")
            .await
            .unwrap());

        // Usernames are matched with LOWER() on both sides, because sign-in is case-insensitive.
        assert!(username_registered(db.pool(), "JOE").await.unwrap());
        assert!(!username_registered(db.pool(), "ada").await.unwrap());
    }

    #[tokio::test]
    async fn an_address_you_already_hold_is_not_held_by_another() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", Some("joe@example.test"), 1).await;
        user(db.pool(), "u2", "ada", Some("ada@example.test"), 1).await;

        assert!(!email_held_by_other(db.pool(), "joe@example.test", "u1")
            .await
            .unwrap());
        assert!(email_held_by_other(db.pool(), "ada@example.test", "u1")
            .await
            .unwrap());
        assert!(!email_held_by_other(db.pool(), "nobody@example.test", "u1")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn a_username_is_taken_by_an_account_or_by_a_live_registration() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", Some("joe@example.test"), 1).await;
        pending(db.pool(), "p1", "ada", NOW + 1).await;
        // Abandoned mid-verification: the name is released.
        pending(db.pool(), "p2", "bob", NOW).await;

        assert!(username_taken(db.pool(), "JOE", NOW).await.unwrap());
        assert!(username_taken(db.pool(), "ADA", NOW).await.unwrap());
        // The boundary is strict: `expires_at > now`, so a row expiring exactly now is free.
        assert!(!username_taken(db.pool(), "bob", NOW).await.unwrap());
        assert!(!username_taken(db.pool(), "free", NOW).await.unwrap());
    }

    #[tokio::test]
    async fn only_an_active_account_is_named_for_a_password_reset() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", Some("joe@example.test"), 1).await;
        user(db.pool(), "u2", "ada", Some("ada@example.test"), 0).await;

        assert_eq!(
            active_account_by_email(db.pool(), "joe@example.test")
                .await
                .unwrap(),
            Some(ResetTarget {
                id: "u1".to_string(),
                username: "joe".to_string(),
                email: "joe@example.test".to_string(),
            })
        );
        // Suspended, so nothing to reset. The route answers the same 200 either way.
        assert_eq!(
            active_account_by_email(db.pool(), "ada@example.test")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_missing_quality_profile_is_told_apart_from_a_shared_one() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", None, 1).await;
        sqlx::query("INSERT INTO quality_profiles (id, name, user_id) VALUES (1, 'Shared', NULL)")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO quality_profiles (id, name, user_id) VALUES (2, 'Joe''s', 'u1')")
            .execute(db.pool())
            .await
            .unwrap();

        // Three answers, and the route turns them into a 404, a success and a 403.
        assert_eq!(quality_profile_owner(db.pool(), 99).await.unwrap(), None);
        assert_eq!(
            quality_profile_owner(db.pool(), 1).await.unwrap(),
            Some(None)
        );
        assert_eq!(
            quality_profile_owner(db.pool(), 2).await.unwrap(),
            Some(Some("u1".to_string()))
        );
    }

    #[tokio::test]
    async fn sessions_are_the_users_own_most_recently_used_first() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", None, 1).await;
        user(db.pool(), "u2", "ada", None, 1).await;
        session(db.pool(), "a", "u1", 100).await;
        session(db.pool(), "b", "u1", 300).await;
        session(db.pool(), "c", "u1", 200).await;
        session(db.pool(), "hers", "u2", 999).await;

        let rows = sessions_for_user(db.pool(), "u1").await.unwrap();
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["b", "c", "a"]);

        // Scoped, so one account cannot learn whether another's session id exists.
        assert!(session_belongs_to(db.pool(), "a", "u1").await.unwrap());
        assert!(!session_belongs_to(db.pool(), "hers", "u1").await.unwrap());
        assert!(!session_belongs_to(db.pool(), "nothing", "u1")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn the_history_filter_is_a_value_comparison_not_four_queries() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", None, 1).await;
        user(db.pool(), "u2", "ada", None, 1).await;
        event(db.pool(), "u1", "m1", "movie", 0, 10).await;
        event(db.pool(), "u1", "m2", "movie", 1, 20).await;
        event(db.pool(), "u1", "e1", "episode", 0, 30).await;
        event(db.pool(), "u2", "hers", "movie", 1, 40).await;

        // The empty sentinel means "any type", which is what the reference's omitted clause says.
        for (item_type, completed_only, expected) in [
            ("", 0, 3),
            ("movie", 0, 2),
            ("episode", 0, 1),
            ("", 1, 1),
            // No caller combines the two, but the clauses are independent and stay so.
            ("movie", 1, 1),
        ] {
            let count = watch_history_count(db.pool(), "u1", item_type, completed_only)
                .await
                .unwrap();
            assert_eq!(count, expected, "{item_type}/{completed_only}");
            let rows = watch_history_page(db.pool(), "u1", item_type, completed_only, 30, 0)
                .await
                .unwrap();
            assert_eq!(rows.len() as i64, expected, "{item_type}/{completed_only}");
        }

        // Newest first, and paginated.
        let page = watch_history_page(db.pool(), "u1", "", 0, 2, 0)
            .await
            .unwrap();
        let ids: Vec<&str> = page.iter().map(|row| row.item_id.as_str()).collect();
        assert_eq!(ids, ["e1", "m2"]);
        let page = watch_history_page(db.pool(), "u1", "", 0, 2, 2)
            .await
            .unwrap();
        let ids: Vec<&str> = page.iter().map(|row| row.item_id.as_str()).collect();
        assert_eq!(ids, ["m1"]);
    }

    #[tokio::test]
    async fn a_pending_registration_reads_back_whole_or_not_at_all() {
        let db = TestDb::new().await.unwrap();
        pending(db.pool(), "p1", "ada", NOW).await;

        let row = pending_registration(db.pool(), "p1").await.unwrap();
        let row = row.expect("the pending row");
        assert_eq!(row.username, "ada");
        assert_eq!(row.email, "ada@example.test");
        assert_eq!(row.code, "123456");
        assert_eq!(row.attempts, 0);
        assert_eq!(row.expires_at, NOW);

        assert_eq!(pending_registration(db.pool(), "gone").await.unwrap(), None);
    }
}
