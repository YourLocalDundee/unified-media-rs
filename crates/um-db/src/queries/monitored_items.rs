use sqlx::SqlitePool;
use um_models::MonitoredItem;

use crate::error::Result;

/// Items the grab cron should look at: monitored and still wanting a release.
///
/// Least recently touched first. A grab attempt that finds nothing releases its claim and stamps
/// `updated_at`, so with more wanted items than `limit` the next call returns the ones this one
/// left out. Ordering by `created_at` would return the same oldest items every time.
pub async fn wanted(pool: &SqlitePool, limit: i64) -> Result<Vec<MonitoredItem>> {
    let rows = sqlx::query_as!(
        MonitoredItem,
        r#"
        SELECT
            id                    AS "id!: i64",
            tmdb_id,
            tvdb_id,
            type                  AS "type!: String",
            title,
            year,
            quality_profile_id,
            root_path,
            monitored,
            status,
            created_at,
            updated_at,
            download_completed_at,
            scope_type,
            scope_seasons,
            scope_episodes,
            monitor_future,
            language,
            scope_label,
            scope_key,
            audio_mode,
            last_upgrade_scan_at,
            alternative_titles
        FROM monitored_items
        WHERE status = 'wanted' AND monitored = 1
        ORDER BY updated_at, id
        LIMIT ?
        "#,
        limit
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Items whose release is with the download client, for the availability sweep.
///
/// Only items with a `tmdb_id`: the library is matched on it, so an item without one can never be
/// confirmed available and would be re-checked on every sweep forever.
pub async fn grabbed_with_tmdb_id(pool: &SqlitePool) -> Result<Vec<MonitoredItem>> {
    let rows = sqlx::query_as!(
        MonitoredItem,
        r#"
        SELECT
            id                    AS "id!: i64",
            tmdb_id,
            tvdb_id,
            type                  AS "type!: String",
            title,
            year,
            quality_profile_id,
            root_path,
            monitored,
            status,
            created_at,
            updated_at,
            download_completed_at,
            scope_type,
            scope_seasons,
            scope_episodes,
            monitor_future,
            language,
            scope_label,
            scope_key,
            audio_mode,
            last_upgrade_scan_at,
            alternative_titles
        FROM monitored_items
        WHERE status = 'grabbed' AND tmdb_id IS NOT NULL
        ORDER BY created_at
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Every item whose release is with the download client, `tmdb_id` or not.
///
/// The importer takes all of them: an item with no TMDB id can still be matched to its download by
/// release name and placed, which is the route that unsticks one the library can never confirm.
pub async fn grabbed(pool: &SqlitePool) -> Result<Vec<MonitoredItem>> {
    let rows = sqlx::query_as!(
        MonitoredItem,
        r#"
        SELECT
            id                    AS "id!: i64",
            tmdb_id,
            tvdb_id,
            type                  AS "type!: String",
            title,
            year,
            quality_profile_id,
            root_path,
            monitored,
            status,
            created_at,
            updated_at,
            download_completed_at,
            scope_type,
            scope_seasons,
            scope_episodes,
            monitor_future,
            language,
            scope_label,
            scope_key,
            audio_mode,
            last_upgrade_scan_at,
            alternative_titles
        FROM monitored_items
        WHERE status = 'grabbed'
        ORDER BY created_at
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Imported movies, least recently scanned first, for the upgrade scan.
///
/// `NULLS FIRST` puts items that have never been scanned ahead of stale ones, so a library larger
/// than one tick's limit rotates through fairly instead of the same head of the list being scanned
/// forever. Movies only, as on the old app: replacing a single file is a clean swap, and a season
/// pack overlaps what is already on disk in ways paths cannot resolve.
pub async fn due_for_upgrade_scan(pool: &SqlitePool, limit: i64) -> Result<Vec<MonitoredItem>> {
    let rows = sqlx::query_as!(
        MonitoredItem,
        r#"
        SELECT
            id                    AS "id!: i64",
            tmdb_id,
            tvdb_id,
            type                  AS "type!: String",
            title,
            year,
            quality_profile_id,
            root_path,
            monitored,
            status,
            created_at,
            updated_at,
            download_completed_at,
            scope_type,
            scope_seasons,
            scope_episodes,
            monitor_future,
            language,
            scope_label,
            scope_key,
            audio_mode,
            last_upgrade_scan_at,
            alternative_titles
        FROM monitored_items
        WHERE type = 'movie' AND status = 'imported' AND tmdb_id IS NOT NULL
        ORDER BY last_upgrade_scan_at ASC NULLS FIRST
        LIMIT ?
        "#,
        limit
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One item by id.
pub async fn by_id(pool: &SqlitePool, id: i64) -> Result<Option<MonitoredItem>> {
    let row = sqlx::query_as!(
        MonitoredItem,
        r#"
        SELECT
            id                    AS "id!: i64",
            tmdb_id,
            tvdb_id,
            type                  AS "type!: String",
            title,
            year,
            quality_profile_id,
            root_path,
            monitored,
            status,
            created_at,
            updated_at,
            download_completed_at,
            scope_type,
            scope_seasons,
            scope_episodes,
            monitor_future,
            language,
            scope_label,
            scope_key,
            audio_mode,
            last_upgrade_scan_at,
            alternative_titles
        FROM monitored_items
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// The scope-aware dedup lookup: `(tmdb_id, type, scope_key)` is the unique index the old app
/// backfilled and enforced, so this returns at most one row.
pub async fn by_scope(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
    scope_key: &str,
) -> Result<Option<MonitoredItem>> {
    let row = sqlx::query_as!(
        MonitoredItem,
        r#"
        SELECT
            id                    AS "id!: i64",
            tmdb_id,
            tvdb_id,
            type                  AS "type!: String",
            title,
            year,
            quality_profile_id,
            root_path,
            monitored,
            status,
            created_at,
            updated_at,
            download_completed_at,
            scope_type,
            scope_seasons,
            scope_episodes,
            monitor_future,
            language,
            scope_label,
            scope_key,
            audio_mode,
            last_upgrade_scan_at,
            alternative_titles
        FROM monitored_items
        WHERE tmdb_id = ? AND type = ? AND scope_key = ?
        "#,
        tmdb_id,
        media_type,
        scope_key
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Every monitored item for a title, unranked.
///
/// A TV series can have several — a whole-series container plus one row per episode of an arc
/// grab. Which of them a request is actually about is
/// `um_grab::resolve::pick_for_request`'s job, and it is separate so the ordering can be tested
/// without a database.
pub async fn by_tmdb(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
) -> Result<Vec<MonitoredItem>> {
    let rows = sqlx::query_as!(
        MonitoredItem,
        r#"
        SELECT
            id                    AS "id!: i64",
            tmdb_id,
            tvdb_id,
            type                  AS "type!: String",
            title,
            year,
            quality_profile_id,
            root_path,
            monitored,
            status,
            created_at,
            updated_at,
            download_completed_at,
            scope_type,
            scope_seasons,
            scope_episodes,
            monitor_future,
            language,
            scope_label,
            scope_key,
            audio_mode,
            last_upgrade_scan_at,
            alternative_titles
        FROM monitored_items
        WHERE tmdb_id = ? AND type = ?
        "#,
        tmdb_id,
        media_type
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
