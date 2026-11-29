//! What the live watch-party server (um-api's `/api/party/ws`) reads and writes: the checkpoint
//! columns it rehydrates from, the shared queue, the host's kick and control lock, and the media a
//! queued item names.
//!
//! These use sqlx's runtime API rather than the checked macros the rest of this module uses: the
//! socket server came after the `.sqlx/` cache was last prepared, and every statement here is a
//! one-table read or write against columns the baseline migration has had from the start, the
//! same statements the reference's `lib/party/db.ts` runs.

use sqlx::{Row, SqlitePool};

use crate::Result;

/// The parts of an active `watch_parties` row the live server needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveParty {
    pub id: String,
    pub join_code: String,
    pub host_user_id: String,
    pub media_id: String,
    pub last_position_ticks: i64,
    pub last_paused: bool,
    pub control_locked: bool,
}

/// One item of a party's shared queue, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRow {
    pub id: String,
    pub media_id: String,
    pub title: String,
    pub added_by: String,
    pub added_by_name: String,
    pub added_at: i64,
}

fn live_party(r: &sqlx::sqlite::SqliteRow) -> LiveParty {
    LiveParty {
        id: r.try_get("id").unwrap_or_default(),
        join_code: r.try_get("join_code").unwrap_or_default(),
        host_user_id: r.try_get("host_user_id").unwrap_or_default(),
        media_id: r.try_get("media_id").unwrap_or_default(),
        last_position_ticks: r
            .try_get::<Option<i64>, _>("last_position_ticks")
            .ok()
            .flatten()
            .unwrap_or(0),
        last_paused: r
            .try_get::<Option<i64>, _>("last_paused")
            .ok()
            .flatten()
            .unwrap_or(1)
            == 1,
        control_locked: r
            .try_get::<Option<i64>, _>("control_locked")
            .ok()
            .flatten()
            .unwrap_or(0)
            == 1,
    }
}

const PARTY_COLUMNS: &str =
    "id, join_code, host_user_id, media_id, last_position_ticks, last_paused, control_locked";

/// An active party by id.
pub async fn active_party(pool: &SqlitePool, party_id: &str) -> Result<Option<LiveParty>> {
    let row = sqlx::query(&format!(
        "SELECT {PARTY_COLUMNS} FROM watch_parties WHERE id = ? AND status = 'active'"
    ))
    .bind(party_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(live_party))
}

/// Every active party, for rehydrating after a restart.
pub async fn active_parties(pool: &SqlitePool) -> Result<Vec<LiveParty>> {
    let rows = sqlx::query(&format!(
        "SELECT {PARTY_COLUMNS} FROM watch_parties WHERE status = 'active'"
    ))
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(live_party).collect())
}

/// Whether the user is in the party: joined, not left, not kicked.
pub async fn is_active_member(pool: &SqlitePool, party_id: &str, user_id: &str) -> Result<bool> {
    let row = sqlx::query("SELECT 1 FROM watch_party_members WHERE party_id = ? AND user_id = ? AND left_at IS NULL AND kicked_at IS NULL")
        .bind(party_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.is_some())
}

/// Record where the party is, for a restart to resume from.
pub async fn checkpoint(
    pool: &SqlitePool,
    party_id: &str,
    position_ticks: i64,
    paused: bool,
    now: i64,
) -> Result<()> {
    sqlx::query("UPDATE watch_parties SET last_position_ticks = ?, last_paused = ?, updated_at = ? WHERE id = ? AND status = 'active'")
        .bind(position_ticks)
        .bind(i64::from(paused))
        .bind(now)
        .bind(party_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Stamp `kicked_at`; a kicked member cannot rejoin this party.
pub async fn kick_member(pool: &SqlitePool, party_id: &str, user_id: &str, now: i64) -> Result<()> {
    sqlx::query("UPDATE watch_party_members SET kicked_at = ? WHERE party_id = ? AND user_id = ?")
        .bind(now)
        .bind(party_id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_control_locked(
    pool: &SqlitePool,
    party_id: &str,
    locked: bool,
    now: i64,
) -> Result<()> {
    sqlx::query("UPDATE watch_parties SET control_locked = ?, updated_at = ? WHERE id = ?")
        .bind(i64::from(locked))
        .bind(now)
        .bind(party_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The party moved on to the next queued title: start it from the top, paused.
pub async fn set_party_media(
    pool: &SqlitePool,
    party_id: &str,
    media_id: &str,
    now: i64,
) -> Result<()> {
    sqlx::query("UPDATE watch_parties SET media_id = ?, last_position_ticks = 0, last_paused = 1, updated_at = ? WHERE id = ? AND status = 'active'")
        .bind(media_id)
        .bind(now)
        .bind(party_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// A library item that can be played (it has a file), as `(id, title)`.
pub async fn playable_media(pool: &SqlitePool, media_id: &str) -> Result<Option<(String, String)>> {
    let row = sqlx::query("SELECT id, title, file_path FROM media_items WHERE id = ?")
        .bind(media_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.and_then(|r| {
        let file: Option<String> = r.try_get("file_path").ok().flatten();
        file.filter(|f| !f.is_empty())?;
        let title: Option<String> = r.try_get("title").ok().flatten();
        Some((
            r.try_get("id").unwrap_or_default(),
            title.unwrap_or_else(|| "Untitled".into()),
        ))
    }))
}

/// Replace a party's queue with `items`, positions 0..n, in one transaction.
pub async fn persist_queue(pool: &SqlitePool, party_id: &str, items: &[QueueRow]) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM watch_party_queue WHERE party_id = ?")
        .bind(party_id)
        .execute(&mut *tx)
        .await?;
    for (i, it) in items.iter().enumerate() {
        sqlx::query("INSERT INTO watch_party_queue (id, party_id, media_id, title, position, added_by, added_by_name, added_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(&it.id)
            .bind(party_id)
            .bind(&it.media_id)
            .bind(&it.title)
            .bind(i as i64)
            .bind(&it.added_by)
            .bind(&it.added_by_name)
            .bind(it.added_at)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn load_queue(pool: &SqlitePool, party_id: &str) -> Result<Vec<QueueRow>> {
    let rows = sqlx::query("SELECT id, media_id, title, added_by, added_by_name, added_at FROM watch_party_queue WHERE party_id = ? ORDER BY position ASC")
        .bind(party_id)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .iter()
        .map(|r| QueueRow {
            id: r.try_get("id").unwrap_or_default(),
            media_id: r.try_get("media_id").unwrap_or_default(),
            title: r
                .try_get::<Option<String>, _>("title")
                .ok()
                .flatten()
                .unwrap_or_else(|| "Untitled".into()),
            added_by: r.try_get("added_by").unwrap_or_default(),
            added_by_name: r
                .try_get::<Option<String>, _>("added_by_name")
                .ok()
                .flatten()
                .unwrap_or_else(|| "Someone".into()),
            added_at: r
                .try_get::<Option<i64>, _>("added_at")
                .ok()
                .flatten()
                .unwrap_or(0),
        })
        .collect())
}
