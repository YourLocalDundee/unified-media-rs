//! Downloaded external subtitle files.
//!
//! Embedded subtitles are read out of the media file itself and never appear here; this is only
//! what the OpenSubtitles downloader has fetched and written beside it.

use sqlx::SqlitePool;

use crate::error::Result;

/// One downloaded subtitle file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedSubtitle {
    pub subtitle_path: String,
    pub language: String,
    pub forced: bool,
    pub hi: bool,
}

/// Every downloaded subtitle for a media file, in the order the player numbers them.
///
/// The player addresses these by **position in this list**, not by any id, so the ordering is part
/// of the contract: change it and every subtitle URL a client is holding points at a different
/// track. `language, forced, hi` is what the old app ordered by and is what the unique index
/// on the table already keys on.
///
/// Keyed on `media_path` rather than `media_item_id` because that is what the old app route
/// used, and the two disagree for a file that has been rescanned into a new row.
pub async fn downloaded_for_path(
    pool: &SqlitePool,
    media_path: &str,
) -> Result<Vec<DownloadedSubtitle>> {
    let rows = sqlx::query!(
        r#"
        SELECT subtitle_path AS "subtitle_path!: String",
               language      AS "language!: String",
               forced        AS "forced!: i64",
               hi            AS "hi!: i64"
        FROM subtitle_wants
        WHERE media_path = ?
          AND status = 'downloaded'
          AND subtitle_path IS NOT NULL
        ORDER BY language, forced, hi
        "#,
        media_path
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| DownloadedSubtitle {
            subtitle_path: r.subtitle_path,
            language: r.language,
            forced: r.forced == 1,
            hi: r.hi == 1,
        })
        .collect())
}

/// A `subtitle_wants` row, as the downloader needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleWant {
    pub id: i64,
    pub media_item_id: String,
    /// `Movie` or `Episode`, in the `subtitle_wants` vocabulary rather than `media_items`'.
    pub media_item_type: String,
    pub title: String,
    pub imdb_id: Option<String>,
    pub media_path: Option<String>,
    pub language: String,
    pub forced: bool,
    pub hi: bool,
}

/// Everything still waiting to be downloaded.
pub async fn wanted(pool: &SqlitePool) -> Result<Vec<SubtitleWant>> {
    let rows = sqlx::query!(
        r#"
        SELECT id              AS "id!: i64",
               media_item_id   AS "media_item_id!: String",
               media_item_type AS "media_item_type!: String",
               title           AS "title!: String",
               imdb_id         AS "imdb_id: String",
               media_path      AS "media_path: String",
               language        AS "language!: String",
               forced          AS "forced!: i64",
               hi              AS "hi!: i64"
        FROM subtitle_wants
        WHERE status = 'wanted'
        ORDER BY id
        "#
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| SubtitleWant {
            id: r.id,
            media_item_id: r.media_item_id,
            media_item_type: r.media_item_type,
            title: r.title,
            imdb_id: r.imdb_id,
            media_path: r.media_path,
            language: r.language,
            forced: r.forced == 1,
            hi: r.hi == 1,
        })
        .collect())
}

/// Record what happened to a want.
///
/// `subtitle_path` is left alone unless one is given, so a re-run that finds nothing does not
/// erase the path of a file that is still on disk.
pub async fn set_status(
    pool: &SqlitePool,
    id: i64,
    status: &str,
    file_id: Option<i64>,
    subtitle_path: Option<&str>,
    now_ms: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        UPDATE subtitle_wants
        SET status = ?,
            subtitle_file_id = COALESCE(?, subtitle_file_id),
            subtitle_path = COALESCE(?, subtitle_path),
            updated_at = ?
        WHERE id = ?
        "#,
        status,
        file_id,
        subtitle_path,
        now_ms,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Record that fetching a want failed, unless it already has its subtitle: trying for another one
/// and not getting it does not take the first one away.
pub async fn mark_failed(pool: &SqlitePool, id: i64, now_ms: i64) -> Result<()> {
    sqlx::query(
        "UPDATE subtitle_wants SET status = 'failed', updated_at = ?
         WHERE id = ? AND status <> 'downloaded'",
    )
    .bind(now_ms)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Create a want if there is not one already.
///
/// `INSERT OR IGNORE` against the unique index on (item, language, forced, hi), so a nightly scan
/// is safe to run as often as anyone likes. It also means a row that ended `failed` is never
/// recreated — which is why the downloader is careful about what it calls a failure.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_want(
    pool: &SqlitePool,
    media_item_id: &str,
    media_item_type: &str,
    title: &str,
    imdb_id: Option<&str>,
    media_path: Option<&str>,
    language: &str,
    forced: bool,
    hi: bool,
    now_ms: i64,
) -> Result<bool> {
    let forced = i64::from(forced);
    let hi = i64::from(hi);
    let result = sqlx::query!(
        r#"
        INSERT OR IGNORE INTO subtitle_wants
            (media_item_id, media_item_type, title, imdb_id, media_path, language, forced, hi,
             status, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'wanted', ?, ?)
        "#,
        media_item_id,
        media_item_type,
        title,
        imdb_id,
        media_path,
        language,
        forced,
        hi,
        now_ms,
        now_ms
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Whether an item already has a subtitle in this language, or one on the way: any want that has
/// not failed, forced and hearing-impaired ones included.
pub async fn has_live_want(pool: &SqlitePool, media_item_id: &str, language: &str) -> Result<bool> {
    let found = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM subtitle_wants
            WHERE media_item_id = ? AND language = ? AND status <> 'failed'
        ) AS "found!: i64"
        "#,
        media_item_id,
        language
    )
    .fetch_one(pool)
    .await?;
    Ok(found != 0)
}

/// Delete wants whose media row has gone.
///
/// A rename or a reorganise gives a file a fresh `media_items` row on the next scan, which orphans
/// the want pointing at the old one. Left alone they are searched for forever and can never be
/// written anywhere.
pub async fn prune_orphaned(pool: &SqlitePool) -> Result<u64> {
    let result = sqlx::query!(
        r#"
        DELETE FROM subtitle_wants
        WHERE media_item_id NOT IN (SELECT id FROM media_items)
        "#
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// What the numbering probe cached for a series, if anything.
pub async fn numbering_mode(pool: &SqlitePool, series_id: &str) -> Result<Option<String>> {
    let row = sqlx::query_scalar!(
        r#"SELECT subtitle_numbering AS "mode: String" FROM media_items WHERE id = ? AND type = 'series'"#,
        series_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.flatten())
}

/// Remember which numbering scheme OpenSubtitles files this series under.
pub async fn set_numbering_mode(
    pool: &SqlitePool,
    series_id: &str,
    mode: Option<&str>,
) -> Result<()> {
    sqlx::query!(
        "UPDATE media_items SET subtitle_numbering = ? WHERE id = ? AND type = 'series'",
        mode,
        series_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// What the downloader needs about a media row, joined at download time rather than copied into
/// the want.
///
/// Kept out of `subtitle_wants` on purpose: a later TMDB match or a corrected filename parse is
/// then picked up on the next retry with no re-scan and no migration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaMeta {
    pub title: String,
    pub tmdb_id: Option<i64>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub series_id: Option<String>,
    pub absolute_episode_number: Option<i64>,
}

pub async fn media_meta(pool: &SqlitePool, media_item_id: &str) -> Result<Option<MediaMeta>> {
    let row = sqlx::query!(
        r#"
        SELECT title                   AS "title!: String",
               tmdb_id                 AS "tmdb_id: i64",
               season_number           AS "season_number: i64",
               episode_number          AS "episode_number: i64",
               series_id               AS "series_id: String",
               absolute_episode_number AS "absolute_episode_number: i64"
        FROM media_items WHERE id = ?
        "#,
        media_item_id
    )
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| MediaMeta {
        title: r.title,
        tmdb_id: r.tmdb_id,
        season_number: r.season_number,
        episode_number: r.episode_number,
        series_id: r.series_id,
        absolute_episode_number: r.absolute_episode_number,
    }))
}

/// Number a series' episodes 1..N in broadcast order.
///
/// Ordering by (season, episode) reproduces OpenSubtitles' absolute numbering without an external
/// data source, because the arc-based seasons the scanner assigns are already in the show's own
/// order.
pub async fn recompute_absolute_numbers(pool: &SqlitePool, series_id: &str) -> Result<u64> {
    let ids = sqlx::query_scalar!(
        r#"
        SELECT id AS "id!: String" FROM media_items
        WHERE series_id = ? AND type = 'episode'
          AND season_number IS NOT NULL AND episode_number IS NOT NULL
        ORDER BY season_number ASC, episode_number ASC
        "#,
        series_id
    )
    .fetch_all(pool)
    .await?;

    let mut tx = pool.begin().await?;
    for (i, id) in ids.iter().enumerate() {
        let n = i as i64 + 1;
        sqlx::query!(
            "UPDATE media_items SET absolute_episode_number = ? WHERE id = ?",
            n,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(ids.len() as u64)
}

/// Every playable library row, for the scan that creates wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannableItem {
    pub id: String,
    pub media_type: String,
    pub title: String,
    pub year: Option<i64>,
    pub imdb_id: Option<String>,
    pub file_path: String,
    pub series_id: Option<String>,
    /// The show's title, for an episode whose show is in the library.
    pub series_title: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
}

pub async fn scannable_items(pool: &SqlitePool) -> Result<Vec<ScannableItem>> {
    let rows = sqlx::query!(
        r#"
        SELECT mi.id             AS "id!: String",
               mi.type           AS "media_type!: String",
               mi.title          AS "title!: String",
               mi.year           AS "year: i64",
               mi.imdb_id        AS "imdb_id: String",
               mi.file_path      AS "file_path!: String",
               mi.series_id      AS "series_id: String",
               s.title           AS "series_title?: String",
               mi.season_number  AS "season_number: i64",
               mi.episode_number AS "episode_number: i64"
        FROM media_items mi
        LEFT JOIN media_items s ON s.id = mi.series_id
        WHERE mi.type IN ('movie', 'episode') AND mi.file_path IS NOT NULL AND mi.file_path <> ''
        ORDER BY mi.id
        "#
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| ScannableItem {
            id: r.id,
            media_type: r.media_type,
            title: r.title,
            year: r.year,
            imdb_id: r.imdb_id,
            file_path: r.file_path,
            series_id: r.series_id,
            series_title: r.series_title,
            season_number: r.season_number,
            episode_number: r.episode_number,
        })
        .collect())
}

/// The series ids that have episodes, so absolute numbering can be recomputed per series.
pub async fn series_with_episodes(pool: &SqlitePool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar!(
        r#"
        SELECT DISTINCT series_id AS "series_id!: String" FROM media_items
        WHERE type = 'episode' AND series_id IS NOT NULL
        ORDER BY series_id
        "#
    )
    .fetch_all(pool)
    .await?)
}

/// Put `skipped` wants back to `wanted`.
///
/// `skipped` means "nothing matched when we last looked", not "nothing ever will" — the
/// OpenSubtitles catalogue grows as people upload. A periodic reset is what gets those a second
/// look. It deliberately leaves `failed` and `downloaded` alone: one is a real error worth
/// noticing rather than retrying forever, and the other is done.
pub async fn reset_skipped_to_wanted(pool: &SqlitePool, now_ms: i64) -> Result<u64> {
    let result = sqlx::query!(
        "UPDATE subtitle_wants SET status = 'wanted', updated_at = ? WHERE status = 'skipped'",
        now_ms
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// A whole `subtitle_wants` row, in the shape the admin subtitles page renders: every column, as
/// the reference's `SELECT *` sends it. `forced` and `hi` stay integers, because that is what the
/// page receives and compares.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SubtitleWantRow {
    pub id: i64,
    pub media_item_id: String,
    pub media_item_type: String,
    pub title: String,
    pub imdb_id: Option<String>,
    pub media_path: Option<String>,
    pub language: String,
    pub forced: i64,
    pub hi: i64,
    pub status: String,
    pub subtitle_file_id: Option<i64>,
    pub subtitle_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// How many wants [`list_wants`] answers at a time. Its queries spell the number out.
pub const WANTS_PAGE: i64 = 200;

/// [`WANTS_PAGE`] wants, newest first and after the first `offset`, optionally only those with one
/// status.
///
/// Two literal queries rather than one with a variable clause, because `query_as!` checks a
/// literal (see the module notes in `queries::media`).
pub async fn list_wants(
    pool: &SqlitePool,
    status: Option<&str>,
    offset: i64,
) -> Result<Vec<SubtitleWantRow>> {
    let rows = match status {
        None => {
            sqlx::query_as!(
                SubtitleWantRow,
                r#"
                SELECT id AS "id!: i64", media_item_id, media_item_type, title, imdb_id, media_path,
                       language, forced AS "forced!: i64", hi AS "hi!: i64", status,
                       subtitle_file_id, subtitle_path, created_at AS "created_at!: i64",
                       updated_at AS "updated_at!: i64"
                FROM subtitle_wants
                ORDER BY created_at DESC, id DESC
                LIMIT 200 OFFSET ?
                "#,
                offset
            )
            .fetch_all(pool)
            .await?
        }
        Some(status) => {
            sqlx::query_as!(
                SubtitleWantRow,
                r#"
                SELECT id AS "id!: i64", media_item_id, media_item_type, title, imdb_id, media_path,
                       language, forced AS "forced!: i64", hi AS "hi!: i64", status,
                       subtitle_file_id, subtitle_path, created_at AS "created_at!: i64",
                       updated_at AS "updated_at!: i64"
                FROM subtitle_wants
                WHERE status = ?
                ORDER BY created_at DESC, id DESC
                LIMIT 200 OFFSET ?
                "#,
                status,
                offset
            )
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows)
}

/// How many wants there are with each status that has any.
pub async fn count_wants(pool: &SqlitePool) -> Result<Vec<(String, i64)>> {
    let rows = sqlx::query!(
        r#"SELECT status, COUNT(*) AS "count!: i64" FROM subtitle_wants GROUP BY status"#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|r| (r.status, r.count)).collect())
}

/// One want by id.
pub async fn want_by_id(pool: &SqlitePool, id: i64) -> Result<Option<SubtitleWantRow>> {
    let row = sqlx::query_as!(
        SubtitleWantRow,
        r#"
        SELECT id AS "id!: i64", media_item_id, media_item_type, title, imdb_id, media_path,
               language, forced AS "forced!: i64", hi AS "hi!: i64", status,
               subtitle_file_id, subtitle_path, created_at AS "created_at!: i64",
               updated_at AS "updated_at!: i64"
        FROM subtitle_wants
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Set only the status, as the admin page's status change does: the file id and path are left
/// exactly as they were.
pub async fn set_status_only(pool: &SqlitePool, id: i64, status: &str, now_ms: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE subtitle_wants SET status = ?, updated_at = ? WHERE id = ?",
        status,
        now_ms,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete a want. `true` when there was one to delete.
pub async fn delete_want(pool: &SqlitePool, id: i64) -> Result<bool> {
    let result = sqlx::query!("DELETE FROM subtitle_wants WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// The id of the want for one (item, language, forced, hi), once [`upsert_want`] has made sure
/// there is one.
pub async fn want_id_for(
    pool: &SqlitePool,
    media_item_id: &str,
    language: &str,
    forced: bool,
    hi: bool,
) -> Result<Option<i64>> {
    let (forced, hi) = (i64::from(forced), i64::from(hi));
    let id = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM subtitle_wants
           WHERE media_item_id = ? AND language = ? AND forced = ? AND hi = ?"#,
        media_item_id,
        language,
        forced,
        hi
    )
    .fetch_optional(pool)
    .await?;
    Ok(id)
}
