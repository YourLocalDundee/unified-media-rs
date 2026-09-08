//! Writes for watch state and watch parties.
//!
//! These are the first user-scoped writes in the workspace, and the shape they establish is that
//! `user_id` is always a parameter the *service* supplies from the session — never a column read
//! back out of a request body. Nothing here takes a user id from anywhere else.

use sqlx::SqlitePool;

use crate::error::Result;

/// Record a playback position for one (user, item).
///
/// Two statements rather than one because `played` changes what the write means. Marking an item
/// played is also a play: it stamps `last_played` and increments `play_count`, and on a conflict
/// it *adds* to the count rather than replacing it. An ordinary progress beacon touches neither —
/// the reference's non-played branch updates only `position_ticks` and `updated_at`, so a beacon
/// arriving after an item was finished cannot silently un-mark it.
pub async fn upsert_watch_state(
    pool: &SqlitePool,
    user_id: &str,
    media_id: &str,
    position_ticks: i64,
    played: bool,
    now: i64,
) -> Result<()> {
    if played {
        sqlx::query!(
            r#"
            INSERT INTO media_watch_state
                (user_id, media_id, position_ticks, played, play_count, last_played, updated_at)
            VALUES (?, ?, ?, 1, 1, ?, ?)
            ON CONFLICT(user_id, media_id) DO UPDATE SET
                position_ticks = excluded.position_ticks,
                played         = 1,
                play_count     = play_count + 1,
                last_played    = excluded.last_played,
                updated_at     = excluded.updated_at
            "#,
            user_id,
            media_id,
            position_ticks,
            now,
            now
        )
        .execute(pool)
        .await?;
    } else {
        sqlx::query!(
            r#"
            INSERT INTO media_watch_state
                (user_id, media_id, position_ticks, played, play_count, last_played, updated_at)
            VALUES (?, ?, ?, 0, 0, NULL, ?)
            ON CONFLICT(user_id, media_id) DO UPDATE SET
                position_ticks = excluded.position_ticks,
                updated_at     = excluded.updated_at
            "#,
            user_id,
            media_id,
            position_ticks,
            now
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// One `watch_events` row, already reduced to what the column list wants.
///
/// The arithmetic — ticks to seconds, position to a percentage — is done by the caller rather
/// than in SQL, for the same reason the genre matching in `/api/media/items/{id}/similar` is:
/// this crate stores rows, and a rounding rule copied from another language is a decision worth
/// keeping where it can be read next to the route that owns it.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchEvent<'a> {
    pub user_id: &'a str,
    pub item_id: &'a str,
    pub item_title: &'a str,
    /// The parent series' title, on an episode.
    pub series_title: Option<&'a str>,
    pub item_type: &'a str,
    pub season_num: Option<i64>,
    pub episode_num: Option<i64>,
    /// `None` when the item has no runtime to measure against.
    pub progress_pct: Option<f64>,
    pub duration_sec: Option<i64>,
    pub watched_sec: i64,
    /// 0/1.
    pub completed: i64,
    pub at: i64,
}

/// Insert or refresh the history row for one (user, item).
///
/// One row per pair, via the unique index, so a progress beacon every few seconds refreshes a row
/// rather than flooding the log. `watched_sec` and `completed` are kept monotonic by `MAX(…)`, so
/// scrubbing backwards — or a stale beacon arriving late — cannot shrink what was recorded.
pub async fn record_watch_event(pool: &SqlitePool, event: &WatchEvent<'_>) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO watch_events
            (user_id, item_id, item_title, series_title, item_type, season_num, episode_num,
             progress_pct, duration_sec, watched_sec, completed, started_at, ended_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(user_id, item_id) DO UPDATE SET
            progress_pct = excluded.progress_pct,
            duration_sec = excluded.duration_sec,
            watched_sec  = MAX(watched_sec, excluded.watched_sec),
            completed    = MAX(completed, excluded.completed),
            ended_at     = excluded.ended_at
        "#,
        event.user_id,
        event.item_id,
        event.item_title,
        event.series_title,
        event.item_type,
        event.season_num,
        event.episode_num,
        event.progress_pct,
        event.duration_sec,
        event.watched_sec,
        event.completed,
        event.at,
        event.at
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Open a party and seat its host, in one transaction.
///
/// The two statements go together or not at all: a `watch_parties` row with no host member row
/// would answer 404 to the person who just created it, because `GET /api/party/{id}` checks
/// membership rather than hosting.
pub async fn create_party(
    pool: &SqlitePool,
    id: &str,
    join_code: &str,
    host_user_id: &str,
    media_id: &str,
    now: i64,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        r#"
        INSERT INTO watch_parties
            (id, join_code, host_user_id, media_id, status, created_at, updated_at, ended_at,
             last_position_ticks, last_paused)
        VALUES (?, ?, ?, ?, 'active', ?, ?, NULL, 0, 1)
        "#,
        id,
        join_code,
        host_user_id,
        media_id,
        now,
        now
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        r#"
        INSERT INTO watch_party_members (party_id, user_id, joined_at, left_at, is_host)
        VALUES (?, ?, ?, NULL, 1)
        "#,
        id,
        host_user_id,
        now
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Seat a member, or re-seat one who had left.
///
/// Idempotent through `UNIQUE(party_id, user_id)`: joining twice reactivates the row instead of
/// duplicating it. `kicked_at` is deliberately not cleared, so a kicked member rejoining stays
/// kicked and does not reappear in the member list.
pub async fn upsert_member(
    pool: &SqlitePool,
    party_id: &str,
    user_id: &str,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO watch_party_members (party_id, user_id, joined_at, left_at, is_host)
        VALUES (?, ?, ?, NULL, 0)
        ON CONFLICT(party_id, user_id)
        DO UPDATE SET left_at = NULL, joined_at = excluded.joined_at
        "#,
        party_id,
        user_id,
        now
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// End a party. Guarded on `status = 'active'`, so ending one twice changes nothing.
pub async fn end_party(pool: &SqlitePool, party_id: &str, now: i64) -> Result<()> {
    sqlx::query!(
        r#"
        UPDATE watch_parties
        SET status = 'ended', ended_at = ?, updated_at = ?
        WHERE id = ? AND status = 'active'
        "#,
        now,
        now,
        party_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Mark a member gone and end the party if that was the last of them. Returns whether it ended.
///
/// The mark, the count and the conditional end run in one transaction on one connection, which is
/// the whole point: as two separate calls, a member leaving and another joining can interleave so
/// that the leaver counts zero and ends a party someone has just walked into.
///
/// A host leaving is not special. Only an empty party ends.
pub async fn leave_and_maybe_end(
    pool: &SqlitePool,
    party_id: &str,
    user_id: &str,
    now: i64,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        r#"
        UPDATE watch_party_members
        SET left_at = ?
        WHERE party_id = ? AND user_id = ? AND left_at IS NULL
        "#,
        now,
        party_id,
        user_id
    )
    .execute(&mut *tx)
    .await?;

    let remaining = sqlx::query_scalar!(
        r#"
        SELECT COUNT(*) AS "count!: i64"
        FROM watch_party_members
        WHERE party_id = ? AND left_at IS NULL
        "#,
        party_id
    )
    .fetch_one(&mut *tx)
    .await?;

    let ended = remaining == 0;
    if ended {
        sqlx::query!(
            r#"
            UPDATE watch_parties
            SET status = 'ended', ended_at = ?, updated_at = ?
            WHERE id = ? AND status = 'active'
            "#,
            now,
            now,
            party_id
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(ended)
}

/// Create the throwaway account behind a party guest session.
///
/// `password_hash` is the empty string, which is what makes the account unusable as a login: no
/// password verifies against it. `is_guest = 1` is what lets admin tooling tell these apart from
/// real accounts, since nothing else about the row does.
pub async fn create_guest_user(
    pool: &SqlitePool,
    id: &str,
    username: &str,
    display_name: &str,
    now: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO users
            (id, username, password_hash, role, created_at, updated_at, is_active, display_name,
             is_guest)
        VALUES (?, ?, '', 'user', ?, ?, 1, ?, 1)
        "#,
        id,
        username,
        now,
        now,
        display_name
    )
    .execute(pool)
    .await?;
    Ok(())
}
