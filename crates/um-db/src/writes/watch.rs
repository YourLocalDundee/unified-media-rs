//! Writes for watch state.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDb;

    const NOW: i64 = 1_760_000_000_000;

    async fn user(pool: &SqlitePool, id: &str, username: &str) {
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at,
                                is_active)
             VALUES (?, ?, 'hash', 'user', 0, 0, 1)",
        )
        .bind(id)
        .bind(username)
        .execute(pool)
        .await
        .expect("insert user");
    }

    #[tokio::test]
    async fn a_history_row_is_refreshed_rather_than_duplicated() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe").await;

        let mut event = WatchEvent {
            user_id: "u1",
            item_id: "m1",
            item_title: "A film",
            series_title: None,
            item_type: "movie",
            season_num: None,
            episode_num: None,
            progress_pct: Some(50.0),
            duration_sec: Some(3600),
            watched_sec: 1800,
            completed: 1,
            at: NOW,
        };
        record_watch_event(db.pool(), &event).await.unwrap();

        // A later beacon from further back: the position-derived fields follow the player, the
        // watched total and the completion flag do not go backwards.
        event.progress_pct = Some(10.0);
        event.watched_sec = 360;
        event.completed = 0;
        event.at = NOW + 1000;
        record_watch_event(db.pool(), &event).await.unwrap();

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM watch_events WHERE user_id = 'u1' AND item_id = 'm1'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 1, "one row per (user, item)");

        let row = sqlx::query_as::<_, (Option<f64>, Option<i64>, Option<i64>, i64, Option<i64>)>(
            "SELECT progress_pct, watched_sec, completed, started_at, ended_at
             FROM watch_events WHERE user_id = 'u1' AND item_id = 'm1'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(row.0, Some(10.0));
        assert_eq!(row.1, Some(1800));
        assert_eq!(row.2, Some(1));
        // `started_at` is only ever the first one; `ended_at` follows the latest beacon.
        assert_eq!(row.3, NOW);
        assert_eq!(row.4, Some(NOW + 1000));
    }
}
