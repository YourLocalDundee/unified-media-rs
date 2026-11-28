//! Reads and writes behind the admin automation pages: monitored items, the grab queue, pending
//! upgrades, the blocklist and import lists.
//!
//! The row reads here go through `query_as::<_, T>` with the models' `FromRow` rather than
//! `query_as!`: they are `SELECT *` into types that already describe the whole row, and the macro
//! would only restate every column. The two edits build their `SET` clause at runtime from a fixed
//! allowlist, never from a request's keys.

use serde::Serialize;
use sqlx::SqlitePool;
use um_models::{GrabBlocklistEntry, GrabHistory, MonitoredItem};

use crate::error::Result;
use crate::queries::import_lists::ImportList;

/// Every monitored item, newest first.
pub async fn all_items(pool: &SqlitePool) -> Result<Vec<MonitoredItem>> {
    Ok(
        sqlx::query_as::<_, MonitoredItem>(
            "SELECT * FROM monitored_items ORDER BY created_at DESC",
        )
        .fetch_all(pool)
        .await?,
    )
}

/// Monitored items that carry a TMDB id, newest first: what the bridge page lists.
pub async fn bridged_items(pool: &SqlitePool) -> Result<Vec<MonitoredItem>> {
    Ok(sqlx::query_as::<_, MonitoredItem>(
        "SELECT * FROM monitored_items WHERE tmdb_id IS NOT NULL ORDER BY created_at DESC",
    )
    .fetch_all(pool)
    .await?)
}

/// The most recent search recorded for an item.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LastSearch {
    pub monitored_item_id: i64,
    pub searched_at: Option<i64>,
    pub skip_reason: Option<String>,
    pub selected_hash: Option<String>,
}

/// Each item's latest `grab_results` row, as the items list joins it.
pub async fn last_searches(pool: &SqlitePool) -> Result<Vec<LastSearch>> {
    Ok(sqlx::query_as::<_, LastSearch>(
        "SELECT gr.monitored_item_id, gr.searched_at, gr.skip_reason, gr.selected_hash
         FROM grab_results gr
         WHERE gr.searched_at = (
             SELECT MAX(searched_at) FROM grab_results WHERE monitored_item_id = gr.monitored_item_id
         )",
    )
    .fetch_all(pool)
    .await?)
}

/// A hand-added monitored item.
#[derive(Debug, Clone)]
pub struct ManualItem<'a> {
    pub media_type: &'a str,
    pub title: &'a str,
    pub tmdb_id: Option<i64>,
    pub tvdb_id: Option<i64>,
    pub year: Option<i64>,
    pub quality_profile_id: i64,
    pub root_path: &'a str,
    pub scope_type: &'a str,
    pub scope_key: &'a str,
}

/// Add an item by hand. Fetch-or-create on `(tmdb_id, type, scope_key)` like every other create:
/// the existing row's id comes back when there is one.
pub async fn create_item(pool: &SqlitePool, item: &ManualItem<'_>, now: i64) -> Result<i64> {
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO monitored_items
            (type, title, tmdb_id, tvdb_id, year, quality_profile_id, root_path, monitored, status,
             scope_type, scope_key, monitor_future, language, audio_mode, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, 1, 'wanted', ?, ?, 0, 'any', 'any', ?, ?)
         ON CONFLICT(tmdb_id, type, scope_key) DO NOTHING
         RETURNING id",
    )
    .bind(item.media_type)
    .bind(item.title)
    .bind(item.tmdb_id)
    .bind(item.tvdb_id)
    .bind(item.year)
    .bind(item.quality_profile_id)
    .bind(item.root_path)
    .bind(item.scope_type)
    .bind(item.scope_key)
    .bind(now)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = inserted {
        return Ok(id);
    }
    Ok(sqlx::query_scalar(
        "SELECT id FROM monitored_items WHERE tmdb_id = ? AND type = ? AND scope_key = ?",
    )
    .bind(item.tmdb_id)
    .bind(item.media_type)
    .bind(item.scope_key)
    .fetch_one(pool)
    .await?)
}

/// A value for one edited column, as a request carried it.
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}

/// The columns an admin may edit on a monitored item.
pub const ITEM_EDITABLE: [&str; 14] = [
    "title",
    "tmdb_id",
    "tvdb_id",
    "year",
    "quality_profile_id",
    "root_path",
    "monitored",
    "status",
    "scope_type",
    "scope_seasons",
    "scope_episodes",
    "monitor_future",
    "language",
    "audio_mode",
];

/// The columns an admin may edit on an import list.
pub const LIST_EDITABLE: [&str; 5] = ["name", "url", "enabled", "quality_profile_id", "media_type"];

async fn apply_edit(
    pool: &SqlitePool,
    table: &str,
    allowed: &[&str],
    id: i64,
    edits: &[(String, Edit)],
    touch_updated_at: Option<i64>,
) -> Result<()> {
    let edits: Vec<_> = edits
        .iter()
        .filter(|(column, _)| allowed.contains(&column.as_str()))
        .collect();
    if edits.is_empty() {
        return Ok(());
    }
    let mut builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(format!("UPDATE {table} SET "));
    let mut set = builder.separated(", ");
    for (column, value) in &edits {
        set.push(format!("{column} = "));
        match value {
            Edit::Null => set.push_bind_unseparated(None::<String>),
            Edit::Integer(n) => set.push_bind_unseparated(*n),
            Edit::Real(n) => set.push_bind_unseparated(*n),
            Edit::Text(text) => set.push_bind_unseparated(text.clone()),
        };
    }
    if let Some(now) = touch_updated_at {
        set.push("updated_at = ");
        set.push_bind_unseparated(now);
    }
    builder.push(" WHERE id = ");
    builder.push_bind(id);
    builder.build().execute(pool).await?;
    Ok(())
}

/// Edit a monitored item. Columns outside [`ITEM_EDITABLE`] are ignored; `updated_at` moves
/// whenever anything changes.
pub async fn update_item(
    pool: &SqlitePool,
    id: i64,
    edits: &[(String, Edit)],
    now: i64,
) -> Result<()> {
    apply_edit(
        pool,
        "monitored_items",
        &ITEM_EDITABLE,
        id,
        edits,
        Some(now),
    )
    .await
}

/// Stop monitoring an item. Its grab history stays. `true` when there was one.
pub async fn delete_item(pool: &SqlitePool, id: i64) -> Result<bool> {
    let result = sqlx::query("DELETE FROM monitored_items WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// The latest 100 grabs across every item: the queue page.
pub async fn recent_grabs(pool: &SqlitePool) -> Result<Vec<GrabHistory>> {
    Ok(sqlx::query_as::<_, GrabHistory>(
        "SELECT * FROM grab_history ORDER BY grabbed_at DESC LIMIT 100",
    )
    .fetch_all(pool)
    .await?)
}

/// One pending or finished upgrade with its item's title, as the upgrades page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct UpgradeRow {
    pub id: i64,
    pub item_id: i64,
    pub title: Option<String>,
    pub new_release: String,
    pub status: String,
    pub created_at: i64,
    pub completed_at: Option<i64>,
}

/// The latest 50 upgrades, newest first.
pub async fn recent_upgrades(pool: &SqlitePool) -> Result<Vec<UpgradeRow>> {
    Ok(sqlx::query_as::<_, UpgradeRow>(
        "SELECT pu.id, pu.item_id, mi.title, pu.new_release, pu.status, pu.created_at, pu.completed_at
         FROM pending_upgrades pu
         LEFT JOIN monitored_items mi ON mi.id = pu.item_id
         ORDER BY pu.created_at DESC
         LIMIT 50",
    )
    .fetch_all(pool)
    .await?)
}

/// The whole blocklist, newest first.
pub async fn blocklist(pool: &SqlitePool) -> Result<Vec<GrabBlocklistEntry>> {
    Ok(sqlx::query_as::<_, GrabBlocklistEntry>(
        "SELECT * FROM grab_blocklist ORDER BY blocked_at DESC",
    )
    .fetch_all(pool)
    .await?)
}

/// Unblock a hash (lowercased, as it was stored). `true` when it was blocked.
pub async fn unblock(pool: &SqlitePool, info_hash: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM grab_blocklist WHERE info_hash = ?")
        .bind(info_hash.to_lowercase())
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Every import list, by name.
pub async fn import_lists(pool: &SqlitePool) -> Result<Vec<ImportList>> {
    Ok(
        sqlx::query_as::<_, ImportList>("SELECT * FROM import_lists ORDER BY name")
            .fetch_all(pool)
            .await?,
    )
}

/// One import list.
pub async fn import_list(pool: &SqlitePool, id: i64) -> Result<Option<ImportList>> {
    Ok(
        sqlx::query_as::<_, ImportList>("SELECT * FROM import_lists WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await?,
    )
}

/// Follow a new list, enabled. Returns its id.
pub async fn create_import_list(
    pool: &SqlitePool,
    name: &str,
    list_type: &str,
    url: &str,
    quality_profile_id: i64,
    media_type: &str,
    now: i64,
) -> Result<i64> {
    let result = sqlx::query(
        "INSERT INTO import_lists (name, list_type, url, enabled, quality_profile_id, media_type,
                                   added_count, created_at)
         VALUES (?, ?, ?, 1, ?, ?, 0, ?)",
    )
    .bind(name)
    .bind(list_type)
    .bind(url)
    .bind(quality_profile_id)
    .bind(media_type)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

/// Edit an import list. Columns outside [`LIST_EDITABLE`] are ignored.
pub async fn update_import_list(
    pool: &SqlitePool,
    id: i64,
    edits: &[(String, Edit)],
) -> Result<()> {
    apply_edit(pool, "import_lists", &LIST_EDITABLE, id, edits, None).await
}

/// Stop following a list, and forget what it added (the titles themselves stay). `true` when
/// there was one.
pub async fn delete_import_list(pool: &SqlitePool, id: i64) -> Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM import_list_items WHERE list_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let result = sqlx::query("DELETE FROM import_lists WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result.rows_affected() > 0)
}
