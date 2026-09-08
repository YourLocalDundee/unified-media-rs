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

/// The username behind an address, when the account is active.
///
/// Only ever used to name an account in a log line: the caller answers the same `200 {ok:true}`
/// whether this finds anything or not, which is what stops the route being an address oracle.
pub async fn active_username_by_email(pool: &SqlitePool, email: &str) -> Result<Option<String>> {
    let row = sqlx::query_scalar!(
        "SELECT username FROM users WHERE email = ? AND is_active = 1",
        email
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
