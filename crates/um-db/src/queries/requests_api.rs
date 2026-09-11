//! Reads for the requests and grab surface.
//!
//! Every list and lookup here goes through [`RequestRecord`], which is the reference's `JOIN_USERS`
//! projection: the whole `media_requests` row plus the requester's `username`. The join is in the
//! base query rather than at the call sites because it is in the reference's — `getAllRequests`,
//! `getUserRequests` and `getRequestById` all share one `SELECT r.*, u.username`, so every caller
//! gets a name without a second lookup.
//!
//! **The join is inner, and that is load-bearing.** `JOIN users` drops a request whose user row is
//! gone, so a deleted account's requests disappear from every one of these reads rather than
//! appearing with a null name. `queries::media_requests::awaiting_availability` deliberately does
//! the opposite with a `LEFT JOIN`, because a notification for an orphaned request is still worth
//! sending. Both are copied from the reference rather than made consistent.

use serde::Serialize;
use sqlx::SqlitePool;

use crate::error::Result;

/// A `media_requests` row as the API serves it.
///
/// Field order and names are the column order and names, because the reference answers with the
/// row as SQLite hands it over and the frontend reads `snake_case` keys off it.
///
/// `seasons`, `scope_seasons`, `scope_episodes` and `preferred_release` stay **JSON text** rather
/// than being parsed into arrays or structs. SQLite has no array type, the reference passes the
/// text straight through, and the contract records them as strings. Same class as
/// `MediaItem.genres`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestRecord {
    pub id: i64,
    pub user_id: String,
    pub tmdb_id: i64,
    pub media_type: String,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub overview: Option<String>,
    pub seasons: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub request_type: Option<String>,
    pub auto_approved: Option<i64>,
    pub auto_delete_at: Option<i64>,
    pub available_at: Option<i64>,
    pub release_date: Option<String>,
    pub preferred_release: Option<String>,
    pub request_method: String,
    pub language: String,
    pub audio_mode: String,
    pub scope_type: Option<String>,
    pub scope_seasons: Option<String>,
    pub scope_episodes: Option<String>,
    pub monitor_future: Option<i64>,
    pub scope_label: Option<String>,
    pub quality_profile_id: Option<i64>,
    pub username: String,
}

/// Every request, newest first — the admin view.
///
/// `status` filters when present. The reference builds two prepared statements rather than one
/// with an `OR ? IS NULL`, and the two are equivalent here, so this uses the single-statement form.
pub async fn all_requests(pool: &SqlitePool, status: Option<&str>) -> Result<Vec<RequestRecord>> {
    let rows = sqlx::query_as!(
        RequestRecord,
        r#"
        SELECT
            r.id                    AS "id!: i64",
            r.user_id               AS "user_id!: String",
            r.tmdb_id               AS "tmdb_id!: i64",
            r.media_type            AS "media_type!: String",
            r.title                 AS "title!: String",
            r.year                  AS "year?: i64",
            r.poster_path           AS "poster_path?: String",
            r.overview              AS "overview?: String",
            r.seasons               AS "seasons?: String",
            r.status                AS "status!: String",
            r.created_at            AS "created_at!: i64",
            r.updated_at            AS "updated_at!: i64",
            r.request_type          AS "request_type?: String",
            r.auto_approved         AS "auto_approved?: i64",
            r.auto_delete_at        AS "auto_delete_at?: i64",
            r.available_at          AS "available_at?: i64",
            r.release_date          AS "release_date?: String",
            r.preferred_release     AS "preferred_release?: String",
            r.request_method        AS "request_method!: String",
            r.language              AS "language!: String",
            r.audio_mode            AS "audio_mode!: String",
            r.scope_type            AS "scope_type?: String",
            r.scope_seasons         AS "scope_seasons?: String",
            r.scope_episodes        AS "scope_episodes?: String",
            r.monitor_future        AS "monitor_future?: i64",
            r.scope_label           AS "scope_label?: String",
            r.quality_profile_id    AS "quality_profile_id?: i64",
            u.username              AS "username!: String"
        FROM media_requests r
        JOIN users u ON r.user_id = u.id
        WHERE (?1 IS NULL OR r.status = ?1)
        ORDER BY r.created_at DESC
        "#,
        status
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One user's requests, newest first.
///
/// The reference answers an empty list for a null user id rather than querying. There is no null
/// user id to pass here — a caller has a session or it has been refused — so that branch has no
/// equivalent and is not reproduced.
pub async fn user_requests(
    pool: &SqlitePool,
    user_id: &str,
    status: Option<&str>,
) -> Result<Vec<RequestRecord>> {
    let rows = sqlx::query_as!(
        RequestRecord,
        r#"
        SELECT
            r.id                    AS "id!: i64",
            r.user_id               AS "user_id!: String",
            r.tmdb_id               AS "tmdb_id!: i64",
            r.media_type            AS "media_type!: String",
            r.title                 AS "title!: String",
            r.year                  AS "year?: i64",
            r.poster_path           AS "poster_path?: String",
            r.overview              AS "overview?: String",
            r.seasons               AS "seasons?: String",
            r.status                AS "status!: String",
            r.created_at            AS "created_at!: i64",
            r.updated_at            AS "updated_at!: i64",
            r.request_type          AS "request_type?: String",
            r.auto_approved         AS "auto_approved?: i64",
            r.auto_delete_at        AS "auto_delete_at?: i64",
            r.available_at          AS "available_at?: i64",
            r.release_date          AS "release_date?: String",
            r.preferred_release     AS "preferred_release?: String",
            r.request_method        AS "request_method!: String",
            r.language              AS "language!: String",
            r.audio_mode            AS "audio_mode!: String",
            r.scope_type            AS "scope_type?: String",
            r.scope_seasons         AS "scope_seasons?: String",
            r.scope_episodes        AS "scope_episodes?: String",
            r.monitor_future        AS "monitor_future?: i64",
            r.scope_label           AS "scope_label?: String",
            r.quality_profile_id    AS "quality_profile_id?: i64",
            u.username              AS "username!: String"
        FROM media_requests r
        JOIN users u ON r.user_id = u.id
        WHERE r.user_id = ?1 AND (?2 IS NULL OR r.status = ?2)
        ORDER BY r.created_at DESC
        "#,
        user_id,
        status
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One request by id, with its requester's name.
pub async fn request_by_id(pool: &SqlitePool, id: i64) -> Result<Option<RequestRecord>> {
    let row = sqlx::query_as!(
        RequestRecord,
        r#"
        SELECT
            r.id                    AS "id!: i64",
            r.user_id               AS "user_id!: String",
            r.tmdb_id               AS "tmdb_id!: i64",
            r.media_type            AS "media_type!: String",
            r.title                 AS "title!: String",
            r.year                  AS "year?: i64",
            r.poster_path           AS "poster_path?: String",
            r.overview              AS "overview?: String",
            r.seasons               AS "seasons?: String",
            r.status                AS "status!: String",
            r.created_at            AS "created_at!: i64",
            r.updated_at            AS "updated_at!: i64",
            r.request_type          AS "request_type?: String",
            r.auto_approved         AS "auto_approved?: i64",
            r.auto_delete_at        AS "auto_delete_at?: i64",
            r.available_at          AS "available_at?: i64",
            r.release_date          AS "release_date?: String",
            r.preferred_release     AS "preferred_release?: String",
            r.request_method        AS "request_method!: String",
            r.language              AS "language!: String",
            r.audio_mode            AS "audio_mode!: String",
            r.scope_type            AS "scope_type?: String",
            r.scope_seasons         AS "scope_seasons?: String",
            r.scope_episodes        AS "scope_episodes?: String",
            r.monitor_future        AS "monitor_future?: i64",
            r.scope_label           AS "scope_label?: String",
            r.quality_profile_id    AS "quality_profile_id?: i64",
            u.username              AS "username!: String"
        FROM media_requests r
        JOIN users u ON r.user_id = u.id
        WHERE r.id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// The status of this user's existing request for a title, if there is one.
///
/// Only the two fields the duplicate check needs, and **no user join**: the reference's
/// `getRequestByTmdb` is a bare `SELECT *` rather than the joined projection, so it still finds a
/// row whose user has since been deleted. That matters — the row it finds is the one holding the
/// `UNIQUE(user_id, tmdb_id, media_type)` slot, and missing it would turn a 409 into a constraint
/// violation on insert.
pub async fn request_by_tmdb(
    pool: &SqlitePool,
    user_id: &str,
    tmdb_id: i64,
    media_type: &str,
) -> Result<Option<(i64, String)>> {
    let row = sqlx::query!(
        r#"
        SELECT id AS "id!: i64", status AS "status!: String"
        FROM media_requests
        WHERE user_id = ? AND tmdb_id = ? AND media_type = ?
        "#,
        user_id,
        tmdb_id,
        media_type
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| (row.id, row.status)))
}

/// How many *other* requests reference the same title.
///
/// The co-owner guard on delete: a non-zero count means the shared `monitored_items` and torrents
/// are still wanted by somebody, so only the request row goes.
pub async fn other_requests_for(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
    excluding: i64,
) -> Result<i64> {
    let count = sqlx::query_scalar!(
        r#"
        SELECT COUNT(*) AS "count!: i64"
        FROM media_requests
        WHERE tmdb_id = ? AND media_type = ? AND id != ?
        "#,
        tmdb_id,
        media_type,
        excluding
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// The torrent hashes behind a title's monitored items.
///
/// Read *before* any row is deleted, because afterwards the join has nothing to walk. Empty
/// hashes are dropped here rather than at the call site, matching the reference's
/// `.filter(Boolean)`.
pub async fn info_hashes_for(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
) -> Result<Vec<String>> {
    let rows = sqlx::query_scalar!(
        r#"
        SELECT DISTINCT gh.info_hash AS "info_hash!: String"
        FROM grab_history gh
        JOIN monitored_items mi ON mi.id = gh.item_id
        WHERE mi.tmdb_id = ? AND mi.type = ? AND gh.info_hash IS NOT NULL AND gh.info_hash != ''
        "#,
        tmdb_id,
        media_type
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// How many quick requests of this type are holding one of the caller's slots.
///
/// `available` counts as well as `approved`. A quick request that has arrived is still occupying
/// the slot until its 48-hour window closes and the auto-delete job expires it — counting only
/// `approved` would hand the user a second slot the moment the first download finished.
pub async fn active_quick_count(pool: &SqlitePool, user_id: &str, media_type: &str) -> Result<i64> {
    let count = sqlx::query_scalar!(
        r#"
        SELECT COUNT(*) AS "count!: i64"
        FROM media_requests
        WHERE user_id = ? AND media_type = ? AND request_type = 'quick'
          AND status IN ('approved', 'available')
        "#,
        user_id,
        media_type
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}
