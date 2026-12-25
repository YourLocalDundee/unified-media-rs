use sqlx::SqlitePool;
use um_models::GrabHistory;

use crate::error::Result;

/// The live grab behind an item that is still sitting at `grabbed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabbedLink {
    pub item_id: i64,
    pub info_hash: String,
    /// Unix milliseconds, as the app writes them.
    pub grabbed_at: i64,
}

/// The live grab for an item: newest row that the duplicate resolver has not superseded.
///
/// The `superseded_at IS NULL` filter is not optional. A superseded row can still hold the highest
/// `grabbed_at`, and its torrent is already deleted, so skipping the filter makes the importer,
/// reaper and upgrade scan all chase a release that no longer exists.
pub async fn latest_live_for_item(pool: &SqlitePool, item_id: i64) -> Result<Option<GrabHistory>> {
    let row = sqlx::query_as!(
        GrabHistory,
        r#"
        SELECT
            id        AS "id!: i64",
            item_id,
            indexer,
            release_title,
            info_hash,
            grabbed_at,
            import_status,
            superseded_at
        FROM grab_history
        WHERE item_id = ? AND superseded_at IS NULL
        ORDER BY grabbed_at DESC
        LIMIT 1
        "#,
        item_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Every grab recorded for an item, newest first, superseded rows included. This is the history
/// view, not the decision input.
pub async fn all_for_item(pool: &SqlitePool, item_id: i64) -> Result<Vec<GrabHistory>> {
    let rows = sqlx::query_as!(
        GrabHistory,
        r#"
        SELECT
            id        AS "id!: i64",
            item_id,
            indexer,
            release_title,
            info_hash,
            grabbed_at,
            import_status,
            superseded_at
        FROM grab_history
        WHERE item_id = ?
        ORDER BY grabbed_at DESC
        "#,
        item_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Every item still at `grabbed`, with the release it is waiting on.
///
/// One row per item: the newest grab that has not been superseded. The reaper works backwards from
/// a torrent to the item it belongs to, so an item that already imported must not appear here —
/// otherwise a finished torrent that is merely seeding would look like a stalled download and the
/// importer's fallbacks would be reaped out from under it.
pub async fn grabbed_links(pool: &SqlitePool) -> Result<Vec<GrabbedLink>> {
    let rows = sqlx::query_as!(
        GrabbedLink,
        r#"
        SELECT
            gh.item_id    AS "item_id!: i64",
            gh.info_hash  AS "info_hash!: String",
            gh.grabbed_at AS "grabbed_at!: i64"
        FROM grab_history gh
        INNER JOIN (
            SELECT item_id, MAX(grabbed_at) AS latest
            FROM grab_history
            WHERE superseded_at IS NULL
            GROUP BY item_id
        ) last ON gh.item_id = last.item_id AND gh.grabbed_at = last.latest
        INNER JOIN monitored_items mi ON mi.id = gh.item_id
        WHERE gh.superseded_at IS NULL AND mi.status = 'grabbed'
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// How many distinct releases have been grabbed for an item.
///
/// Superseded rows count: an upgrade that replaced a release still consumed an attempt, and the
/// retry ceiling is about how many times this title has been tried, not how many are live.
pub async fn attempts_for_item(pool: &SqlitePool, item_id: i64) -> Result<i64> {
    let count = sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "count!: i64" FROM grab_history WHERE item_id = ?"#,
        item_id
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// The grabs behind items that are downloading and have not been seen to finish yet.
///
/// Deliberately *not* one row per item: an item can hold several live grabs — a season split across
/// packs is the usual case — and any one of them turning up complete is worth recording. The
/// completion write is guarded on the column still being NULL, so several rows for one item settle
/// on the first arrival rather than the last.
pub async fn awaiting_completion(pool: &SqlitePool) -> Result<Vec<GrabbedLink>> {
    let rows = sqlx::query_as!(
        GrabbedLink,
        r#"
        SELECT
            gh.item_id    AS "item_id!: i64",
            gh.info_hash  AS "info_hash!: String",
            gh.grabbed_at AS "grabbed_at!: i64"
        FROM grab_history gh
        JOIN monitored_items mi ON mi.id = gh.item_id
        WHERE mi.status = 'grabbed' AND mi.download_completed_at IS NULL
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Every live grab, with a hash, for items the importer is about to act on.
///
/// Rows with an empty hash are excluded: they name no torrent, so they can neither be kept nor
/// deleted, and counting them would make an item look contested when it is not.
pub async fn live_for_grabbed_items(pool: &SqlitePool) -> Result<Vec<GrabHistory>> {
    let rows = sqlx::query_as!(
        GrabHistory,
        r#"
        SELECT
            gh.id            AS "id!: i64",
            gh.item_id,
            gh.indexer,
            gh.release_title,
            gh.info_hash,
            gh.grabbed_at,
            gh.import_status,
            gh.superseded_at
        FROM grab_history gh
        JOIN monitored_items mi ON mi.id = gh.item_id
        WHERE mi.status = 'grabbed' AND gh.superseded_at IS NULL AND gh.info_hash <> ''
        ORDER BY gh.item_id, gh.grabbed_at
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// What was most recently grabbed for a title, across every one of its monitored items.
///
/// Keyed on the title rather than one item because a series fans out: the progress a requester
/// wants is whatever is downloading now, whichever scope row it hangs off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestGrab {
    pub info_hash: String,
    pub indexer: String,
    pub release_title: String,
}

pub async fn latest_for_title(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
) -> Result<Option<LatestGrab>> {
    let row = sqlx::query_as!(
        LatestGrab,
        r#"
        SELECT
            gh.info_hash        AS "info_hash!: String",
            gh.indexer          AS "indexer!: String",
            gh.release_title    AS "release_title!: String"
        FROM grab_history gh
        JOIN monitored_items mi ON mi.id = gh.item_id
        WHERE mi.tmdb_id = ? AND mi.type = ?
        ORDER BY gh.grabbed_at DESC
        LIMIT 1
        "#,
        tmdb_id,
        media_type
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Every info hash grabbed for a title, so a purge can take its torrents with it.
///
/// Distinct, because the same release can be grabbed more than once — an upgrade, or a retry after
/// a stall — and asking the download client to delete one hash twice is a pointless round trip.
pub async fn hashes_for_title(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
) -> Result<Vec<String>> {
    let rows = sqlx::query_scalar!(
        r#"
        SELECT DISTINCT gh.info_hash AS "info_hash!: String"
        FROM grab_history gh
        JOIN monitored_items mi ON mi.id = gh.item_id
        WHERE mi.tmdb_id = ? AND mi.type = ?
        "#,
        tmdb_id,
        media_type
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter(|hash| !hash.is_empty()).collect())
}

/// Whether another item also holds this release. One pack can fill several items of a show, and
/// then its files are not this item's alone to delete.
pub async fn held_by_another(pool: &SqlitePool, item_id: i64, info_hash: &str) -> Result<bool> {
    let held: i64 = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM grab_history
          WHERE lower(info_hash) = lower(?) AND item_id <> ? AND superseded_at IS NULL)",
    )
    .bind(info_hash)
    .bind(item_id)
    .fetch_one(pool)
    .await?;
    Ok(held != 0)
}

/// The state of every other title's item that also holds this release: a pack of several films, say.
/// Empty when the release is this title's alone.
pub async fn other_titles_holding(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
    info_hash: &str,
) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT mi.status
           FROM grab_history gh JOIN monitored_items mi ON mi.id = gh.item_id
          WHERE lower(gh.info_hash) = lower(?) AND gh.superseded_at IS NULL
            AND (mi.tmdb_id IS NOT ? OR mi.type <> ?)",
    )
    .bind(info_hash)
    .bind(tmdb_id)
    .bind(media_type)
    .fetch_all(pool)
    .await?)
}
