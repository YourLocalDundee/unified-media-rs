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

    async fn item(pool: &SqlitePool, id: &str) {
        sqlx::query(
            "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at)
             VALUES (?, 'movie', 'A film', '/media/film.mkv', 0, 0)",
        )
        .bind(id)
        .execute(pool)
        .await
        .expect("insert media item");
    }

    /// A party with its host seated, which is what every test below starts from.
    async fn seed(pool: &SqlitePool) {
        user(pool, "host", "joe").await;
        user(pool, "guest", "ada").await;
        item(pool, "m1").await;
        create_party(pool, "p1", "AAAAAA", "host", "m1", NOW)
            .await
            .unwrap();
    }

    async fn status(pool: &SqlitePool, party_id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM watch_parties WHERE id = ?")
            .bind(party_id)
            .fetch_one(pool)
            .await
            .expect("read status")
    }

    async fn active_members(pool: &SqlitePool, party_id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT user_id FROM watch_party_members
             WHERE party_id = ? AND left_at IS NULL AND kicked_at IS NULL
             ORDER BY user_id",
        )
        .bind(party_id)
        .fetch_all(pool)
        .await
        .expect("read members")
    }

    #[tokio::test]
    async fn creating_a_party_seats_its_host_in_the_same_transaction() {
        let db = TestDb::new().await.unwrap();
        seed(db.pool()).await;

        // A party row with no host member row would answer 404 to the person who just created
        // it, because reading a party checks membership rather than hosting.
        assert_eq!(active_members(db.pool(), "p1").await, ["host"]);
        let is_host: i64 = sqlx::query_scalar(
            "SELECT is_host FROM watch_party_members WHERE party_id = 'p1' AND user_id = 'host'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(is_host, 1);
        assert_eq!(status(db.pool(), "p1").await, "active");
    }

    #[tokio::test]
    async fn a_party_that_cannot_be_created_leaves_nothing_behind() {
        let db = TestDb::new().await.unwrap();
        seed(db.pool()).await;

        // The join code is UNIQUE, so the first statement fails and the transaction rolls back —
        // no orphan member row for a party that does not exist.
        let err = create_party(db.pool(), "p2", "AAAAAA", "host", "m1", NOW).await;
        assert!(err.is_err(), "a duplicate join code must not be accepted");

        let members: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM watch_party_members WHERE party_id = 'p2'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(members, 0);
    }

    #[tokio::test]
    async fn joining_twice_reactivates_a_row_rather_than_duplicating_it() {
        let db = TestDb::new().await.unwrap();
        seed(db.pool()).await;

        upsert_member(db.pool(), "p1", "guest", NOW).await.unwrap();
        upsert_member(db.pool(), "p1", "guest", NOW + 1)
            .await
            .unwrap();

        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM watch_party_members WHERE party_id = 'p1' AND user_id = 'guest'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(active_members(db.pool(), "p1").await, ["guest", "host"]);
    }

    #[tokio::test]
    async fn a_kicked_member_who_rejoins_stays_kicked() {
        let db = TestDb::new().await.unwrap();
        seed(db.pool()).await;
        upsert_member(db.pool(), "p1", "guest", NOW).await.unwrap();
        sqlx::query(
            "UPDATE watch_party_members SET kicked_at = ?
             WHERE party_id = 'p1' AND user_id = 'guest'",
        )
        .bind(NOW)
        .execute(db.pool())
        .await
        .unwrap();

        // The upsert clears `left_at` and nothing else, so rejoining does not undo a kick.
        upsert_member(db.pool(), "p1", "guest", NOW + 1)
            .await
            .unwrap();
        assert_eq!(active_members(db.pool(), "p1").await, ["host"]);
    }

    #[tokio::test]
    async fn only_an_empty_party_ends_when_someone_leaves() {
        let db = TestDb::new().await.unwrap();
        seed(db.pool()).await;
        upsert_member(db.pool(), "p1", "guest", NOW).await.unwrap();

        // The host leaving is not special. Only zero active members ends a party.
        let ended = leave_and_maybe_end(db.pool(), "p1", "host", NOW)
            .await
            .unwrap();
        assert!(!ended);
        assert_eq!(status(db.pool(), "p1").await, "active");

        let ended = leave_and_maybe_end(db.pool(), "p1", "guest", NOW)
            .await
            .unwrap();
        assert!(ended);
        assert_eq!(status(db.pool(), "p1").await, "ended");

        // Leaving again cannot end it a second time, and the timestamps do not move.
        let ended = leave_and_maybe_end(db.pool(), "p1", "guest", NOW + 1)
            .await
            .unwrap();
        assert!(ended, "an empty party still counts zero members");
        let ended_at: i64 =
            sqlx::query_scalar("SELECT ended_at FROM watch_parties WHERE id = 'p1'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(ended_at, NOW, "the end is guarded on status = 'active'");
    }

    #[tokio::test]
    async fn a_kicked_member_who_has_not_left_still_holds_the_party_open() {
        let db = TestDb::new().await.unwrap();
        seed(db.pool()).await;
        upsert_member(db.pool(), "p1", "guest", NOW).await.unwrap();
        sqlx::query(
            "UPDATE watch_party_members SET kicked_at = ?
             WHERE party_id = 'p1' AND user_id = 'guest'",
        )
        .bind(NOW)
        .execute(db.pool())
        .await
        .unwrap();

        // The remaining-member count filters on `left_at IS NULL` alone, where the member list
        // also excludes kicked rows. So a party whose only other member was kicked but never
        // left does not end when the host walks out. That is the reference's own shape — its
        // `leaveAndMaybeEnd` counts the same way — and it is reproduced rather than tightened,
        // because changing it would end parties the reference keeps alive.
        let ended = leave_and_maybe_end(db.pool(), "p1", "host", NOW)
            .await
            .unwrap();
        assert!(!ended);
        assert_eq!(status(db.pool(), "p1").await, "active");
        assert!(active_members(db.pool(), "p1").await.is_empty());
    }

    #[tokio::test]
    async fn ending_a_party_twice_changes_nothing_the_second_time() {
        let db = TestDb::new().await.unwrap();
        seed(db.pool()).await;

        end_party(db.pool(), "p1", NOW).await.unwrap();
        end_party(db.pool(), "p1", NOW + 5000).await.unwrap();

        assert_eq!(status(db.pool(), "p1").await, "ended");
        let ended_at: i64 =
            sqlx::query_scalar("SELECT ended_at FROM watch_parties WHERE id = 'p1'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(ended_at, NOW);
    }

    #[tokio::test]
    async fn a_guest_account_cannot_be_signed_into() {
        let db = TestDb::new().await.unwrap();

        create_guest_user(db.pool(), "g1", "guest-abc", "Ada (guest)", NOW)
            .await
            .unwrap();

        let row = sqlx::query_as::<_, (String, String, i64, Option<String>)>(
            "SELECT password_hash, role, is_guest, display_name FROM users WHERE id = 'g1'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        // The empty hash is what makes it unusable as a login: no password verifies against it.
        assert_eq!(row.0, "");
        assert_eq!(row.1, "user");
        assert_eq!(row.2, 1);
        assert_eq!(row.3.as_deref(), Some("Ada (guest)"));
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
