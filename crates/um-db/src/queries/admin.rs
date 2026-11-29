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

// ── the dashboard ──────────────────────────────────────────────────────────────────────────────

/// A watch as `GET /api/admin/activity` lists it: the whole row plus the watcher's name.
///
/// The join is inner, so a watch whose account has since been deleted disappears from the feed
/// rather than appearing without a name. That is the reference's `JOIN`, and it agrees with the
/// deletion path — `writes::admin::delete_user` removes the events too, so the case only arises
/// for rows orphaned some other way.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdminActivityEvent {
    pub id: i64,
    pub user_id: String,
    pub item_id: String,
    pub item_title: String,
    pub series_title: Option<String>,
    pub item_type: String,
    pub season_num: Option<i64>,
    pub episode_num: Option<i64>,
    pub progress_pct: Option<f64>,
    pub duration_sec: Option<i64>,
    pub watched_sec: Option<i64>,
    pub completed: Option<i64>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub position_ticks: Option<i64>,
    pub username: String,
}

/// How many watches the activity feed has, for its page count.
///
/// Counted over `watch_events` alone, without the join the page itself makes — which is the
/// reference's own `SELECT COUNT(*) FROM watch_events`, and means an orphaned row is counted in
/// the total while never appearing on a page. Reproduced rather than corrected: fixing the count
/// and not the feed, or the feed and not the count, would each be worse than matching.
pub async fn activity_total(pool: &SqlitePool) -> Result<i64> {
    let total = sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: i64" FROM watch_events"#)
        .fetch_one(pool)
        .await?;
    Ok(total)
}

/// One page of the activity feed, newest first.
pub async fn activity_page(
    pool: &SqlitePool,
    limit: i64,
    offset: i64,
) -> Result<Vec<AdminActivityEvent>> {
    let rows = sqlx::query_as!(
        AdminActivityEvent,
        r#"
        SELECT
            we.id           AS "id!: i64",
            we.user_id,
            we.item_id,
            we.item_title,
            we.series_title,
            we.item_type,
            we.season_num,
            we.episode_num,
            we.progress_pct,
            we.duration_sec,
            we.watched_sec,
            we.completed,
            we.started_at,
            we.ended_at,
            we.position_ticks,
            u.username      AS "username!: String"
        FROM watch_events we
        JOIN users u ON we.user_id = u.id
        ORDER BY started_at DESC
        LIMIT ? OFFSET ?
        "#,
        limit,
        offset
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// An audit row as `GET /api/admin/audit` lists it — the whole table, which is what the reference
/// selects there. Wider than [`AdminAuditEntry`], which is the per-account projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminAuditRow {
    pub id: i64,
    pub user_id: Option<String>,
    pub username: Option<String>,
    pub event_type: String,
    pub details: Option<String>,
    pub ip_address: Option<String>,
    pub country: Option<String>,
    pub city: Option<String>,
    pub created_at: i64,
}

pub async fn audit_total(pool: &SqlitePool) -> Result<i64> {
    let total = sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: i64" FROM audit_log"#)
        .fetch_one(pool)
        .await?;
    Ok(total)
}

/// One page of the audit trail, newest first.
pub async fn audit_page(pool: &SqlitePool, limit: i64, offset: i64) -> Result<Vec<AdminAuditRow>> {
    let rows = sqlx::query_as!(
        AdminAuditRow,
        r#"
        SELECT
            id  AS "id!: i64",
            user_id,
            username,
            event_type,
            details,
            ip_address,
            country,
            city,
            created_at
        FROM audit_log
        ORDER BY created_at DESC
        LIMIT ? OFFSET ?
        "#,
        limit,
        offset
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The three headline numbers on the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminStats {
    /// Non-admin accounts only, so the number means "people using this".
    #[serde(rename = "totalUsers")]
    pub total_users: i64,
    /// Distinct accounts whose session was seen in the last day. Distinct because one person with
    /// a phone and a TV is one person.
    #[serde(rename = "activeToday")]
    pub active_today: i64,
    #[serde(rename = "totalWatchHours")]
    pub total_watch_hours: i64,
}

/// The dashboard's headline numbers. `now_ms` is passed rather than read so the day boundary is
/// the caller's clock and the query stays testable.
pub async fn stats(pool: &SqlitePool, now_ms: i64) -> Result<AdminStats> {
    let day_ago = now_ms - 86_400_000;
    let total_users =
        sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: i64" FROM users WHERE role = 'user'"#)
            .fetch_one(pool)
            .await?;
    let active_today = sqlx::query_scalar!(
        r#"SELECT COUNT(DISTINCT user_id) AS "count!: i64" FROM sessions WHERE last_seen > ?"#,
        day_ago
    )
    .fetch_one(pool)
    .await?;
    // COALESCE outside the SUM, so an empty table is 0 seconds rather than NULL.
    let watched_sec = sqlx::query_scalar!(
        r#"SELECT COALESCE(SUM(watched_sec), 0) AS "total!: i64" FROM watch_events"#
    )
    .fetch_one(pool)
    .await?;

    Ok(AdminStats {
        total_users,
        active_today,
        // `Math.round`, which for a non-negative total is the same as rounding half up.
        total_watch_hours: (watched_sec as f64 / 3600.0).round() as i64,
    })
}

/// A row of `GET /api/admin/monitoring`: the account plus five per-user aggregates.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdminMonitoredUser {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub role: String,
    pub is_active: i64,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub location: Option<String>,
    pub created_at: i64,
    pub last_login: Option<i64>,
    pub watch_count: i64,
    pub last_watch: Option<i64>,
    pub last_watch_title: Option<String>,
    pub last_ip: Option<String>,
    pub last_country: Option<String>,
    pub active_sessions: i64,
}

/// The whole roster with its aggregates, in one pass.
///
/// Six correlated subqueries rather than six round trips per user: the page renders every account
/// at once, and the N+1 it replaces was the reference's stated reason for writing it this way.
/// `last_country` comes from `audit_log` because `sessions` stores no geolocation.
pub async fn monitoring_roster(pool: &SqlitePool, now_ms: i64) -> Result<Vec<AdminMonitoredUser>> {
    let rows = sqlx::query_as!(
        AdminMonitoredUser,
        r#"
        SELECT
            u.id            AS "id!: String",
            u.username,
            u.email,
            u.role,
            u.is_active,
            u.first_name,
            u.last_name,
            u.location,
            u.created_at,
            u.last_login,
            (SELECT COUNT(*) FROM watch_events WHERE user_id = u.id)
                AS "watch_count!: i64",
            (SELECT MAX(started_at) FROM watch_events WHERE user_id = u.id)
                AS "last_watch: i64",
            (SELECT item_title FROM watch_events WHERE user_id = u.id
              ORDER BY started_at DESC LIMIT 1)
                AS "last_watch_title: String",
            (SELECT ip_address FROM sessions WHERE user_id = u.id
              ORDER BY last_seen DESC LIMIT 1)
                AS "last_ip: String",
            (SELECT country FROM audit_log WHERE user_id = u.id AND ip_address IS NOT NULL
              ORDER BY created_at DESC LIMIT 1)
                AS "last_country: String",
            (SELECT COUNT(*) FROM sessions WHERE user_id = u.id AND expires_at > ?)
                AS "active_sessions!: i64"
        FROM users u
        ORDER BY u.created_at DESC
        "#,
        now_ms
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A row of the activity CSV. Narrower than the feed, and in the order the columns are written.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityExportRow {
    pub username: String,
    pub item_title: String,
    pub item_type: String,
    pub series_title: Option<String>,
    pub season_num: Option<i64>,
    pub episode_num: Option<i64>,
    pub progress_pct: Option<f64>,
    pub watched_sec: Option<i64>,
    pub duration_sec: Option<i64>,
    pub completed: Option<i64>,
    pub started_at: i64,
}

/// Every watch, for the CSV. Deliberately unpaginated — the export is a full dump.
pub async fn activity_export(pool: &SqlitePool) -> Result<Vec<ActivityExportRow>> {
    let rows = sqlx::query_as!(
        ActivityExportRow,
        r#"
        SELECT
            u.username      AS "username!: String",
            we.item_title,
            we.item_type,
            we.series_title,
            we.season_num,
            we.episode_num,
            we.progress_pct,
            we.watched_sec,
            we.duration_sec,
            we.completed,
            we.started_at
        FROM watch_events we
        JOIN users u ON we.user_id = u.id
        ORDER BY started_at DESC
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A row of the audit CSV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditExportRow {
    pub id: i64,
    pub event_type: String,
    pub user_id: Option<String>,
    pub username: Option<String>,
    pub ip_address: Option<String>,
    pub details: Option<String>,
    pub created_at: i64,
}

/// The audit trail between two instants, **oldest first** — the opposite of the paged view, and
/// the right order for a file somebody reads top to bottom.
///
/// The join is left, where the activity export's is inner: an audit row whose account is gone is
/// still a record of something that happened, and loses only the name. The caller always has a
/// range, because an absent `from` is the epoch and an absent `to` is `Number.MAX_SAFE_INTEGER` —
/// which is what the reference substitutes, so the unfiltered case is the same query.
pub async fn audit_export(
    pool: &SqlitePool,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<AuditExportRow>> {
    let rows = sqlx::query_as!(
        AuditExportRow,
        r#"
        SELECT
            a.id        AS "id!: i64",
            a.event_type,
            a.user_id,
            u.username  AS "username: String",
            a.ip_address,
            a.details,
            a.created_at
        FROM audit_log a
        LEFT JOIN users u ON u.id = a.user_id
        WHERE a.created_at >= ? AND a.created_at <= ?
        ORDER BY a.created_at ASC
        "#,
        from_ms,
        to_ms
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The four table counts under the server-status page's database heading.
///
/// One query rather than four round trips. Every count is of a whole table, so there is nothing
/// to filter and nothing to index for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerCounts {
    pub users: i64,
    pub sessions: i64,
    pub watches: i64,
    #[serde(rename = "auditEntries")]
    pub audit_entries: i64,
}

/// How much of each thing the database holds.
pub async fn server_counts(pool: &SqlitePool) -> Result<ServerCounts> {
    let row = sqlx::query_as!(
        ServerCounts,
        r#"
        SELECT
            (SELECT COUNT(*) FROM users)        AS "users!: i64",
            (SELECT COUNT(*) FROM sessions)     AS "sessions!: i64",
            (SELECT COUNT(*) FROM watch_events) AS "watches!: i64",
            (SELECT COUNT(*) FROM audit_log)    AS "audit_entries!: i64"
        "#
    )
    .fetch_one(pool)
    .await?;
    Ok(row)
}

/// The admin overview's figures, the reference's overview page queries: user count, viewers
/// active in the last day, total watch seconds, the most-watched title of the last 30 days, the
/// 20 newest audit entries, sessions seen in the last five minutes, and watches per day over the
/// last 14 days.
pub async fn overview(pool: &SqlitePool, now: i64) -> Result<serde_json::Value> {
    use sqlx::Row;
    let day = 86_400_000i64;
    let total_users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'user'")
        .fetch_one(pool)
        .await?;
    let active_today: i64 =
        sqlx::query_scalar("SELECT COUNT(DISTINCT user_id) FROM sessions WHERE last_seen > ?")
            .bind(now - day)
            .fetch_one(pool)
            .await?;
    let total_watch_sec: f64 =
        sqlx::query_scalar("SELECT CAST(COALESCE(SUM(watched_sec), 0) AS REAL) FROM watch_events")
            .fetch_one(pool)
            .await?;
    let most = sqlx::query(
        "SELECT item_title, series_title, COUNT(*) AS c FROM watch_events WHERE started_at > ? \
         GROUP BY item_id ORDER BY c DESC LIMIT 1",
    )
    .bind(now - 30 * day)
    .fetch_optional(pool)
    .await?
    .map(|r| {
        serde_json::json!({
            "item_title": r.try_get::<Option<String>, _>("item_title").ok().flatten(),
            "series_title": r.try_get::<Option<String>, _>("series_title").ok().flatten(),
            "c": r.try_get::<i64, _>("c").unwrap_or(0),
        })
    });
    let audit: Vec<serde_json::Value> = sqlx::query(
        "SELECT id, username, event_type, details, ip_address, country, created_at FROM audit_log \
         ORDER BY created_at DESC LIMIT 20",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| {
        serde_json::json!({
            "id": r.try_get::<i64, _>("id").unwrap_or(0),
            "username": r.try_get::<Option<String>, _>("username").ok().flatten(),
            "event_type": r.try_get::<String, _>("event_type").unwrap_or_default(),
            "details": r.try_get::<Option<String>, _>("details").ok().flatten(),
            "ip_address": r.try_get::<Option<String>, _>("ip_address").ok().flatten(),
            "country": r.try_get::<Option<String>, _>("country").ok().flatten(),
            "created_at": r.try_get::<i64, _>("created_at").unwrap_or(0),
        })
    })
    .collect();
    let sessions: Vec<serde_json::Value> = sqlx::query(
        "SELECT s.last_seen, s.ip_address, u.username FROM sessions s JOIN users u ON s.user_id = u.id \
         WHERE s.last_seen > ? ORDER BY s.last_seen DESC",
    )
    .bind(now - 5 * 60 * 1000)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| serde_json::json!({
        "username": r.try_get::<String, _>("username").unwrap_or_default(),
        "ip_address": r.try_get::<Option<String>, _>("ip_address").ok().flatten(),
        "last_seen": r.try_get::<i64, _>("last_seen").unwrap_or(0),
    }))
    .collect();
    let days: Vec<serde_json::Value> = sqlx::query(
        "SELECT (started_at / 86400000) AS day, COUNT(*) AS count FROM watch_events WHERE started_at > ? \
         GROUP BY day ORDER BY day",
    )
    .bind(now - 14 * day)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| serde_json::json!({ "day": r.try_get::<i64, _>("day").unwrap_or(0), "count": r.try_get::<i64, _>("count").unwrap_or(0) }))
    .collect();
    Ok(serde_json::json!({
        "totalUsers": total_users,
        "activeToday": active_today,
        "totalWatchSec": total_watch_sec,
        "mostWatched": most,
        "recentAudit": audit,
        "activeSessions": sessions,
        "watchDays": days,
    }))
}
