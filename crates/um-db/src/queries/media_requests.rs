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
