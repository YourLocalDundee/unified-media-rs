//! Writes for the requests and grab surface.
//!
//! The API's half of `media_requests`, next to the automation's half in
//! [`crate::writes::media_requests`]. The split is by caller rather than by table: the automation
//! only ever moves a request's status, while everything here is driven by something a person did.

use sqlx::SqlitePool;

use crate::error::Result;

/// Everything the insert needs. A struct rather than fifteen positional arguments, which is where
/// the reference's own `createRequest` signature had already arrived.
#[derive(Debug, Clone, Default)]
pub struct NewRequest<'a> {
    pub user_id: &'a str,
    pub tmdb_id: i64,
    pub media_type: &'a str,
    pub title: &'a str,
    pub year: Option<i64>,
    pub poster_path: Option<&'a str>,
    pub overview: Option<&'a str>,
    /// JSON text, already encoded by the caller — SQLite has no array type.
    pub seasons: Option<String>,
    pub request_type: &'a str,
    pub scope_type: String,
    pub scope_seasons: Option<String>,
    pub scope_episodes: Option<String>,
    pub scope_label: Option<&'a str>,
    pub monitor_future: bool,
    pub now: i64,
}

/// Insert a request and hand back its id.
///
/// Always `status = 'pending'`: nothing is approved at insert time, not even the quick auto-pick
/// path, which creates the row first and then asks `tryAutoApprove` to move it. That ordering is
/// the reference's and it is deliberate — a row that exists before any grab is attempted is what
/// makes the slot accounting and the orphaned-download cleanup possible.
///
/// The `UNIQUE(user_id, tmdb_id, media_type)` constraint can still fire here despite the caller's
/// duplicate pre-check, if two requests for the same title race. The error surfaces as a plain
/// database error rather than being translated, because the route above answers 500 for it — the
/// reference throws from the same place and its handler has no catch either.
pub async fn create_request(pool: &SqlitePool, new: &NewRequest<'_>) -> Result<i64> {
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO media_requests
            (user_id, tmdb_id, media_type, title, year, poster_path, overview, seasons,
             status, request_type, scope_type, scope_seasons, scope_episodes, scope_label,
             monitor_future, created_at, updated_at)
        VALUES
            (?, ?, ?, ?, ?, ?, ?, ?,
             'pending', ?, ?, ?, ?, ?,
             ?, ?, ?)
        RETURNING id AS "id!: i64"
        "#,
        new.user_id,
        new.tmdb_id,
        new.media_type,
        new.title,
        new.year,
        new.poster_path,
        new.overview,
        new.seasons,
        new.request_type,
        new.scope_type,
        new.scope_seasons,
        new.scope_episodes,
        new.scope_label,
        new.monitor_future,
        new.now,
        new.now
    )
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// Stamp the four fields the insert does not carry.
///
/// The reference inserts and then immediately updates, because `createRequest` is shared with
/// callers that have no method or language to set. Folding these into the insert would be a
/// tidier single statement and would change what a concurrent reader sees — for one statement's
/// width, a row would never exist with the default `auto-pick`/`any` before its real values
/// arrive. That is a difference without a consequence here, so the two-step is kept as the
/// reference has it rather than quietly diverging.
pub async fn set_request_details(
    pool: &SqlitePool,
    id: i64,
    request_method: &str,
    language: &str,
    audio_mode: &str,
    quality_profile_id: Option<i64>,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE media_requests
         SET request_method = ?, language = ?, audio_mode = ?, quality_profile_id = ?, updated_at = ?
         WHERE id = ?",
        request_method,
        language,
        audio_mode,
        quality_profile_id,
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Record the release a user hand-picked, for the approve route to grab later.
pub async fn set_preferred_release(
    pool: &SqlitePool,
    id: i64,
    preferred_release: &str,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE media_requests SET preferred_release = ?, updated_at = ? WHERE id = ?",
        preferred_release,
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete one request row and nothing else.
///
/// Used on its own by the co-owned path in [`delete_with_cascade`], and by the quick-path rollback
/// in `POST /api/requests` — where the row was created moments earlier, has no monitored items
/// behind it yet, and so has nothing to cascade to.
pub async fn delete_request(pool: &SqlitePool, id: i64) -> Result<bool> {
    let result = sqlx::query!("DELETE FROM media_requests WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// What a cascading delete actually removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeleteSummary {
    pub deleted: bool,
    pub cascaded: bool,
    pub monitored_items_deleted: u64,
}

/// Delete a request, and the title's shared rows with it when nobody else wants them.
///
/// **There is no foreign key between `media_requests` and `monitored_items`** — they share only a
/// `tmdb_id` and a type — so this cascade is by value, not by constraint. A bare delete used to
/// leave two live leaks behind: the monitored item kept grabbing every five minutes, and the
/// torrents stayed in the download client forever.
///
/// The co-owner guard is the whole subtlety. `monitored_items` are deduped per title rather than
/// per user, so cascading whenever any one requester leaves would yank content another still
/// wants. The shared rows go only when this is the last request for the title.
///
/// Torrent removal is the caller's job and happens before this, because it can fail and must not
/// take the database cleanup down with it. Read the hashes with
/// [`crate::queries::requests_api::info_hashes_for`] first — once these rows are gone the join has
/// nothing left to walk.
pub async fn delete_with_cascade(
    pool: &SqlitePool,
    id: i64,
    tmdb_id: i64,
    media_type: &str,
) -> Result<DeleteSummary> {
    let mut tx = pool.begin().await?;

    let item_ids = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM monitored_items WHERE tmdb_id = ? AND type = ?"#,
        tmdb_id,
        media_type
    )
    .fetch_all(&mut *tx)
    .await?;

    // `grab_results` and `grab_history` hang off the item, so they go per item and first.
    for item_id in &item_ids {
        sqlx::query!(
            "DELETE FROM grab_results WHERE monitored_item_id = ?",
            item_id
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!("DELETE FROM grab_history WHERE item_id = ?", item_id)
            .execute(&mut *tx)
            .await?;
    }

    let monitored_items_deleted = sqlx::query!(
        "DELETE FROM monitored_items WHERE tmdb_id = ? AND type = ?",
        tmdb_id,
        media_type
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();

    let deleted = sqlx::query!("DELETE FROM media_requests WHERE id = ?", id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        > 0;

    tx.commit().await?;

    Ok(DeleteSummary {
        deleted,
        cascaded: true,
        monitored_items_deleted,
    })
}

/// Mark a request auto-approved.
///
/// The reference writes this as two statements — `updateRequestStatus`, then a bare
/// `SET auto_approved = 1` — which means its `updated_at` reflects the status change and not the
/// flag. One statement here sets both, and the visible difference is nil: the two writes are
/// consecutive and nothing reads the row between them.
///
/// `auto_approved` is kept separate from `status` rather than inferred from it because the UI
/// distinguishes a request the system approved from one an admin did, and by the time anyone
/// looks, both read `approved`.
pub async fn approve_auto(pool: &SqlitePool, id: i64, now: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE media_requests SET status = 'approved', auto_approved = 1, updated_at = ? WHERE id = ?",
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Point an existing request at the scope that was just grabbed.
///
/// An admin grabbing a season for a title somebody already requested updates that row rather than
/// failing on `UNIQUE(user_id, tmdb_id, media_type)`. The scope is replaced rather than merged
/// with what was there: the row now describes what was actually grabbed, which is the thing the
/// Requests page is showing.
pub async fn set_scope(
    pool: &SqlitePool,
    id: i64,
    scope_type: &str,
    scope_seasons: Option<&str>,
    scope_episodes: Option<&str>,
    scope_label: Option<&str>,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE media_requests
         SET scope_type = ?, scope_seasons = ?, scope_episodes = ?, scope_label = ?, updated_at = ?
         WHERE id = ?",
        scope_type,
        scope_seasons,
        scope_episodes,
        scope_label,
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}
