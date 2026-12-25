//! The status transitions the automation makes on a monitored item.

use sqlx::SqlitePool;

use crate::error::Result;

/// Move an item to a new status, stamping `updated_at` the way the old app `updateItem` does.
///
/// Returns whether a row changed. `false` means the id is gone — an item deleted while its torrent
/// was still downloading — which is an ordinary answer for a background job, not an error.
///
/// The status strings are the ones the table's CHECK constraint allows: `wanted`, `grabbing`,
/// `grabbed`, `imported`, `ignored`, `failed`. An unknown one is rejected by the database rather
/// than silently stored, which is why this takes a `&str` and does not re-validate.
pub async fn set_status(pool: &SqlitePool, id: i64, status: &str, updated_at: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET status = ?, updated_at = ? WHERE id = ?",
        status,
        updated_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Stamp when the download finished, if it has not been stamped already.
///
/// The `IS NULL` guard is the point: this is the clock the auto-delete window is measured from, and
/// a torrent that is still seeding shows up as complete on every sweep. Without the guard the
/// window would restart every thirty minutes and nothing would ever expire.
///
/// Returns whether this call was the one that set it.
pub async fn mark_download_completed(
    pool: &SqlitePool,
    id: i64,
    completed_at: i64,
) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET download_completed_at = ?
         WHERE id = ? AND download_completed_at IS NULL",
        completed_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// The profile a new item gets when the caller names none. The 1080p profile, not `Any` — the same
/// constant the old app calls `DEFAULT_QUALITY_PROFILE_ID`.
pub const DEFAULT_QUALITY_PROFILE_ID: i64 = 2;

/// What a caller wants monitored. Only the fields the automation's own callers set; the admin
/// paths that fill in the rest are Phase 4's problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewItem<'a> {
    /// `movie` or `tv`.
    pub media_type: &'a str,
    pub title: &'a str,
    pub tmdb_id: Option<i64>,
    pub year: Option<i64>,
    pub quality_profile_id: i64,
    /// Precomputed by the caller with `um_rank::compute_scope_key`, which owns that shape.
    pub scope_type: &'a str,
    pub scope_key: &'a str,
    /// JSON text, or `None` for a scope that names no seasons.
    pub scope_seasons: Option<&'a str>,
    /// JSON text, or `None` for a scope that names no episodes.
    pub scope_episodes: Option<&'a str>,
    /// A story arc's name, for an episode scope that is one. It is what makes the confirmation
    /// search look for the arc's packs rather than its first episode.
    pub scope_label: Option<&'a str>,
    /// Keep watching for new episodes after the first grab.
    pub monitor_future: bool,
    /// ISO 639-1 code, or `any` for no constraint. A hard filter on the grab path.
    pub language: &'a str,
    /// `any`, `dub` or `sub`. A soft preference on the grab path, never a hard reject.
    pub audio_mode: &'a str,
}

impl Default for NewItem<'_> {
    /// The shape a list-driven create wants: a whole title, no scope narrowing, no language or
    /// audio constraint. A request-driven create overrides the last five from what the user asked
    /// for, which is the only reason they are on this struct at all.
    fn default() -> Self {
        Self {
            media_type: "movie",
            title: "",
            tmdb_id: None,
            year: None,
            quality_profile_id: 1,
            scope_type: "movie",
            scope_key: "movie",
            scope_seasons: None,
            scope_episodes: None,
            scope_label: None,
            monitor_future: false,
            language: "any",
            audio_mode: "any",
        }
    }
}

/// Whether a create found the item or made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Created {
    /// This call inserted the row.
    New(i64),
    /// A row for this `(tmdb_id, type, scope_key)` already existed; here it is.
    Existing(i64),
}

impl Created {
    pub fn id(self) -> i64 {
        match self {
            Created::New(id) | Created::Existing(id) => id,
        }
    }

    pub fn is_new(self) -> bool {
        matches!(self, Created::New(_))
    }
}

/// Fetch-or-create, resolved by the database rather than by looking first.
///
/// `UNIQUE(tmdb_id, type, scope_key)` turns a duplicate into a no-op, and the existing row is
/// returned, so every caller that wants the same thing monitored ends up pointing at one item.
/// Checking first and inserting after is the version of this that spawns duplicate rows under
/// concurrency, and then splits an item's status transitions and grab results across them.
///
/// A new item always starts `monitored = 1, status = 'wanted'`, which is what makes the next grab
/// tick pick it up.
pub async fn create(pool: &SqlitePool, item: &NewItem<'_>, now: i64) -> Result<Created> {
    let inserted = sqlx::query_scalar!(
        r#"
        INSERT INTO monitored_items
            (type, title, tmdb_id, year, quality_profile_id, root_path, monitored, status,
             scope_type, scope_key, scope_seasons, scope_episodes, scope_label, monitor_future,
             language, audio_mode, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, '', 1, 'wanted', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(tmdb_id, type, scope_key) DO NOTHING
        RETURNING id AS "id!: i64"
        "#,
        item.media_type,
        item.title,
        item.tmdb_id,
        item.year,
        item.quality_profile_id,
        item.scope_type,
        item.scope_key,
        item.scope_seasons,
        item.scope_episodes,
        item.scope_label,
        item.monitor_future,
        item.language,
        item.audio_mode,
        now,
        now
    )
    .fetch_optional(pool)
    .await?;

    if let Some(id) = inserted {
        return Ok(Created::New(id));
    }

    let existing = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM monitored_items WHERE tmdb_id = ? AND type = ? AND scope_key = ?"#,
        item.tmdb_id,
        item.media_type,
        item.scope_key
    )
    .fetch_one(pool)
    .await?;
    Ok(Created::Existing(existing))
}

/// Claim an item for grabbing, atomically.
///
/// The claim is the whole double-grab guard: the row moves from `wanted` to `grabbing` in one
/// statement, so of two callers that both saw it wanted, exactly one gets `true` and the other
/// stops. Checking the status and then updating it is the version of this that grabs twice.
pub async fn claim_for_grab(pool: &SqlitePool, id: i64, now: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET status = 'grabbing', updated_at = ? WHERE id = ? AND status = 'wanted'",
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Hand a claim back, so the next tick tries the item again.
///
/// Guarded on the row still being `grabbing`: an item that has moved on since — grabbed by the
/// caller, or edited by an admin — must not be dragged back to `wanted` by a late release.
pub async fn release_grab_claim(pool: &SqlitePool, id: i64, now: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET status = 'wanted', updated_at = ? WHERE id = ? AND status = 'grabbing'",
        now,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Return every claim older than `max_age_ms` to `wanted`, and say how many there were.
///
/// A claim is held across a search and a download-client add — seconds. Anything still holding one
/// after fifteen minutes belongs to a process that died mid-grab, and without this it would sit at
/// `grabbing` forever: the grab loop only looks at `wanted`, so nothing would ever retry it.
pub async fn release_stale_grab_claims(
    pool: &SqlitePool,
    now: i64,
    max_age_ms: i64,
) -> Result<u64> {
    let cutoff = now - max_age_ms;
    let result = sqlx::query!(
        "UPDATE monitored_items SET status = 'wanted', updated_at = ? WHERE status = 'grabbing' AND updated_at < ?",
        now,
        cutoff
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Store a title's alternative names, as the JSON array of strings the grab search reads back.
///
/// Returns whether a row changed. `false` means the item was deleted while they were being fetched.
pub async fn set_alternative_titles(
    pool: &SqlitePool,
    id: i64,
    titles_json: &str,
    updated_at: i64,
) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET alternative_titles = ?, updated_at = ? WHERE id = ?",
        titles_json,
        updated_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Move the upgrade scan's rotation cursor for an item.
///
/// A direct column write, deliberately not touching `updated_at`: that column orders the admin
/// queue, and a scan that looked at an item and did nothing should not push it to the top of it.
pub async fn touch_upgrade_scan(pool: &SqlitePool, id: i64, scanned_at: i64) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE monitored_items SET last_upgrade_scan_at = ? WHERE id = ?",
        scanned_at,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}
