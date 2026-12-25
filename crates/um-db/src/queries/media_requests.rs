//! `media_requests` — what users asked for, and who to tell when it arrives.

use sqlx::SqlitePool;

use crate::error::Result;

/// A request about to transition to `available`, with the requester's name resolved.
///
/// Read *before* the update that flips the status, since afterwards there is nothing left in the
/// old status to find. The name is best-effort: a request whose user was deleted still notifies the
/// channels, it just cannot say who asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableNotification {
    pub user_id: Option<String>,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub requested_by: Option<String>,
}

/// Every request for this title in `status`, in the shape a notification needs.
pub async fn awaiting_availability(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
    status: &str,
) -> Result<Vec<AvailableNotification>> {
    let rows = sqlx::query_as!(
        AvailableNotification,
        r#"
        SELECT
            mr.user_id                                  AS "user_id?: String",
            mr.title                                    AS "title!: String",
            mr.year                                     AS "year?: i64",
            mr.poster_path                              AS "poster_path?: String",
            COALESCE(u.display_name, u.username)        AS "requested_by?: String"
        FROM media_requests mr
        LEFT JOIN users u ON u.id = mr.user_id
        WHERE mr.tmdb_id = ? AND mr.media_type = ? AND mr.status = ?
        "#,
        tmdb_id,
        media_type,
        status
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// A quick request whose window has run out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiredRequest {
    pub id: i64,
    pub tmdb_id: i64,
    pub media_type: String,
    pub title: String,
    pub created_at: i64,
}

/// Quick requests past their deletion time.
///
/// `auto_approved = 1` is the guard that keeps this to quick requests: it is the flag the quick path
/// sets, and a long-term request that somehow acquired an `auto_delete_at` must not have its files
/// taken away.
pub async fn due_for_deletion(pool: &SqlitePool, now_ms: i64) -> Result<Vec<ExpiredRequest>> {
    let rows = sqlx::query_as!(
        ExpiredRequest,
        r#"
        SELECT
            id          AS "id!: i64",
            tmdb_id     AS "tmdb_id!: i64",
            media_type  AS "media_type!: String",
            title       AS "title!: String",
            created_at  AS "created_at!: i64"
        FROM media_requests
        WHERE auto_approved = 1
          AND status = 'available'
          AND auto_delete_at IS NOT NULL
          AND auto_delete_at <= ?
        ORDER BY auto_delete_at
        "#,
        now_ms
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Whether anyone else still wants this title.
///
/// `expired` and `declined` are the terminal states; anything else — pending, approved, available —
/// is a request that would lose its content if these files went. Without this check, one user's
/// window closing takes the copy another user is still waiting on.
pub async fn another_live_request(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
    excluding: i64,
) -> Result<bool> {
    let found = sqlx::query_scalar!(
        r#"
        SELECT 1 AS "one!: i64" FROM media_requests
        WHERE tmdb_id = ? AND media_type = ? AND id <> ?
          AND status NOT IN ('expired', 'declined')
        LIMIT 1
        "#,
        tmdb_id,
        media_type,
        excluding
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// The release a user picked by hand for this title, if any request carried one.
///
/// The `preferred_release` column verbatim; the caller parses it, since the shape belongs to the
/// picker that wrote it. Newest first, because a later request supersedes an earlier one.
pub async fn preferred_release(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
) -> Result<Option<String>> {
    let raw = sqlx::query_scalar!(
        r#"
        SELECT preferred_release AS "preferred_release!: String"
        FROM media_requests
        WHERE tmdb_id = ? AND media_type = ? AND preferred_release IS NOT NULL
        ORDER BY updated_at DESC
        LIMIT 1
        "#,
        tmdb_id,
        media_type
    )
    .fetch_optional(pool)
    .await?;
    Ok(raw)
}

/// Which part of a show a request asked for, as `(scope_type, scope_seasons, scope_episodes)`.
pub async fn scope(
    pool: &SqlitePool,
    id: i64,
) -> Result<(Option<String>, Option<String>, Option<String>)> {
    let found = sqlx::query_as(
        "SELECT scope_type, scope_seasons, scope_episodes FROM media_requests WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(found.unwrap_or_default())
}
