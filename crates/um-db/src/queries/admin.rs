//! Reads behind `/api/admin`.
//!
//! ### One literal query, three optional filters
//!
//! The reference builds `GET /api/admin/users`'s `WHERE` by appending clauses to a string.
//! `query_as!` checks a literal and cannot, and the matrix here is three independent filters —
//! eight shapes — rather than the two `queries::media::items_by_type` writes out longhand. Each
//! filter is instead a guard term that is a tautology when the filter is off:
//!
//! ```sql
//! (? = ''        OR LOWER(username) LIKE ?)   -- no search: the first disjunct carries it
//! (? = 'all'     OR role = ?)                 -- no role filter: likewise
//! (? <> 'active' OR is_active = 1)            -- any status but `active` leaves this open
//! ```
//!
//! That is the reference's matrix including its two quirks, both reproduced on purpose: a
//! `status` that is neither `active` nor `suspended` filters **nothing**, so `?status=bogus`
//! lists everyone; a `role` that is not a real role filters **everything**, so `?role=bogus`
//! lists nobody.
//!
//! ### `password_hash` is not in the projection
//!
//! The reference selects `u.*`, which puts every account's bcrypt hash in the admin user list.
//! This omits it — recorded as a departure in `PLAN.md`. Nothing renders it, the contract's own
//! property list does not name it, and an admin page is still a page: it reaches devtools, proxy
//! logs and screenshots.

use serde::Serialize;
use sqlx::SqlitePool;

use crate::error::Result;

/// A row of `GET /api/admin/users`: the account, minus its hash, plus its watch count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminUserSummary {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub role: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_login: Option<i64>,
    pub is_active: i64,
    pub invite_used: Option<String>,
    pub force_pw_change: Option<i64>,
    pub display_name: Option<String>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub bio: Option<String>,
    pub location: Option<String>,
    pub default_quality_profile_id: Option<i64>,
    pub is_guest: i64,
    pub watch_count: i64,
}

/// How many accounts match the filters, for the page count.
pub async fn users_total(pool: &SqlitePool, search: &str, role: &str, status: &str) -> Result<i64> {
    let like = format!("%{}%", search.to_lowercase());
    let row = sqlx::query_scalar!(
        r#"
        SELECT COUNT(*) AS "count!: i64"
        FROM users
        WHERE (? = '' OR LOWER(username) LIKE ? OR LOWER(COALESCE(email, '')) LIKE ?)
          AND (? = 'all' OR role = ?)
          AND (? <> 'active' OR is_active = 1)
          AND (? <> 'suspended' OR is_active = 0)
        "#,
        search,
        like,
        like,
        role,
        role,
        status,
        status
    )
    .fetch_one(pool)
    .await?;
    Ok(row)
}

/// One page of the filtered list, newest account first.
pub async fn users_page(
    pool: &SqlitePool,
    search: &str,
    role: &str,
    status: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<AdminUserSummary>> {
    let like = format!("%{}%", search.to_lowercase());
    let rows = sqlx::query_as!(
        AdminUserSummary,
        r#"
        SELECT
            u.id                            AS "id!: String",
            u.username,
            u.email,
            u.role,
            u.created_at,
            u.updated_at,
            u.last_login,
            u.is_active,
            u.invite_used,
            u.force_pw_change,
            u.display_name,
            u.first_name,
            u.last_name,
            u.bio,
            u.location,
            u.default_quality_profile_id,
            u.is_guest,
            (SELECT COUNT(*) FROM watch_events WHERE user_id = u.id) AS "watch_count!: i64"
        FROM users u
        WHERE (? = '' OR LOWER(u.username) LIKE ? OR LOWER(COALESCE(u.email, '')) LIKE ?)
          AND (? = 'all' OR u.role = ?)
          AND (? <> 'active' OR u.is_active = 1)
          AND (? <> 'suspended' OR u.is_active = 0)
        ORDER BY u.created_at DESC
        LIMIT ? OFFSET ?
        "#,
        search,
        like,
        like,
        role,
        role,
        status,
        status,
        limit,
        offset
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The account behind `GET /api/admin/users/{id}/monitoring`, in the reference's projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminUserDetail {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub role: String,
    pub is_active: i64,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub bio: Option<String>,
    pub location: Option<String>,
    pub display_name: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_login: Option<i64>,
    pub force_pw_change: Option<i64>,
}

/// The detail page's account, or `None` for an id nothing owns.
pub async fn user_detail(pool: &SqlitePool, id: &str) -> Result<Option<AdminUserDetail>> {
    let row = sqlx::query_as!(
        AdminUserDetail,
        r#"
        SELECT
            id  AS "id!: String",
            username,
            email,
            role,
            is_active,
            first_name,
            last_name,
            bio,
            location,
            display_name,
            created_at,
            updated_at,
            last_login,
            force_pw_change
        FROM users
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// A session as the detail page lists it. No `device_name`: the reference does not select it here,
/// though `/api/auth/profile/sessions` does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminUserSession {
    pub id: String,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_seen: i64,
}

/// Up to 50 sessions, most recently seen first. Expired rows are included — the page is a record
/// of what happened, not a list of what is live.
pub async fn user_sessions(pool: &SqlitePool, id: &str) -> Result<Vec<AdminUserSession>> {
    let rows = sqlx::query_as!(
        AdminUserSession,
        r#"
        SELECT
            id  AS "id!: String",
            ip_address,
            user_agent,
            created_at,
            expires_at,
            last_seen
        FROM sessions
        WHERE user_id = ?
        ORDER BY last_seen DESC
        LIMIT 50
        "#,
        id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A watch as the detail page lists it.
///
/// The column list is the reference's, which is narrower than the contract's
/// `AdminActivityEvent`: no `username` (the page already knows whose page it is) and no
/// `position_ticks`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdminUserWatch {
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

/// Up to 100 watches, newest first.
pub async fn user_watches(pool: &SqlitePool, id: &str) -> Result<Vec<AdminUserWatch>> {
    let rows = sqlx::query_as!(
        AdminUserWatch,
        r#"
        SELECT
            id  AS "id!: i64",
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
        ORDER BY started_at DESC
        LIMIT 100
        "#,
        id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// An audit row as the detail page lists it. `details` stays JSON **text**, as it is stored and as
/// the reference passes it through — same class as `MediaItem.genres`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminAuditEntry {
    pub id: i64,
    pub event_type: String,
    pub details: Option<String>,
    pub ip_address: Option<String>,
    pub country: Option<String>,
    pub city: Option<String>,
    pub created_at: i64,
}

/// Up to 100 audit rows for one account, newest first.
pub async fn user_audit(pool: &SqlitePool, id: &str) -> Result<Vec<AdminAuditEntry>> {
    let rows = sqlx::query_as!(
        AdminAuditEntry,
        r#"
        SELECT
            id  AS "id!: i64",
            event_type,
            details,
            ip_address,
            country,
            city,
            created_at
        FROM audit_log
        WHERE user_id = ?
        ORDER BY created_at DESC
        LIMIT 100
        "#,
        id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A sign-in attempt as the detail page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminLoginAttempt {
    pub ip_address: Option<String>,
    pub username: String,
    pub success: i64,
    pub created_at: i64,
}

/// Up to 50 sign-in attempts, newest first.
///
/// `login_attempts` is keyed by username rather than by user id, so this resolves the name through
/// a subquery the way the reference does. An account renamed since an attempt keeps only the
/// attempts under its current name, which is the reference's behaviour and not a bug being fixed
/// here.
pub async fn user_login_attempts(pool: &SqlitePool, id: &str) -> Result<Vec<AdminLoginAttempt>> {
    let rows = sqlx::query_as!(
        AdminLoginAttempt,
        r#"
        SELECT
            ip_address,
            username  AS "username!: String",
            success,
            created_at
        FROM login_attempts
        WHERE username = (SELECT username FROM users WHERE id = ?)
        ORDER BY created_at DESC
        LIMIT 50
        "#,
        id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The three totals under the detail page's header.
///
/// Two of the three are nullable because `SUM` over no rows is `NULL`, and the reference serves
/// that null rather than a zero. A user who has watched nothing gets
/// `{ total_watches: 0, completed_watches: null, total_watched_sec: null }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminUserStats {
    pub total_watches: i64,
    pub completed_watches: Option<i64>,
    pub total_watched_sec: Option<i64>,
}

/// Watch totals for one account.
pub async fn user_stats(pool: &SqlitePool, id: &str) -> Result<AdminUserStats> {
    let row = sqlx::query_as!(
        AdminUserStats,
        r#"
        SELECT
            COUNT(*)                                       AS "total_watches!: i64",
            SUM(CASE WHEN completed = 1 THEN 1 ELSE 0 END) AS "completed_watches: i64",
            SUM(COALESCE(watched_sec, 0))                  AS "total_watched_sec: i64"
        FROM watch_events
        WHERE user_id = ?
        "#,
        id
    )
    .fetch_one(pool)
    .await?;
    Ok(row)
}

/// Whether an email is already registered. Exact match, not case-folded — the reference's
/// uniqueness check on email is `= ?` where its username check is `LOWER(...) = LOWER(?)`.
pub async fn email_taken(pool: &SqlitePool, email: &str) -> Result<bool> {
    let row = sqlx::query_scalar!("SELECT id FROM users WHERE email = ?", email)
        .fetch_optional(pool)
        .await?;
    Ok(row.is_some())
}
