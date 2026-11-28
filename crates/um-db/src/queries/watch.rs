//! Reads for watch state and watch parties.
//!
//! One module for two subjects because they answer the same question from opposite ends — what a
//! user is in the middle of watching — not because the tables are related.
//!
//! The party row structs are declared here rather than in `um-models`. They are ordinary row
//! structs and belong there; that crate is another lane's file while this work is in flight.

use sqlx::SqlitePool;
use um_models::MediaItem;

use crate::error::Result;

/// A `watch_parties` row, narrowed to what the REST surface reads.
///
/// `last_position_ticks` / `last_paused` are deliberately absent. They are the checkpoint the
/// socket server on :3002 rehydrates from after a restart, and no HTTP route here reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchParty {
    pub id: String,
    pub join_code: String,
    pub host_user_id: String,
    pub media_id: String,
    /// `active` | `ended`.
    pub status: String,
}

/// A party member, with the name the member panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartyMember {
    pub user_id: String,
    /// `display_name`, falling back to `username`.
    pub display_name: String,
    /// 0/1, as the column stores it.
    pub is_host: i64,
}

/// What a `watch_events` row needs to know about the item being watched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEventSubject {
    pub r#type: String,
    pub title: String,
    pub series_id: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub runtime_ticks: Option<i64>,
}

/// Items the user is part-way through, most recently touched first.
///
/// "In progress" is `played = 0 AND position_ticks > 0`, so a finished item and one that was
/// opened but never advanced are both excluded, and the type filter keeps series and season
/// containers out of a row of resumable cards.
pub async fn resume_items(pool: &SqlitePool, user_id: &str, limit: i64) -> Result<Vec<MediaItem>> {
    let rows = sqlx::query_as!(
        MediaItem,
        r#"
        SELECT
            media_items.id                      AS "id!: String",
            media_items.type                    AS "type!: String",
            media_items.title                   AS "title!: String",
            media_items.sort_title              AS "sort_title: String",
            media_items.year                    AS "year: i64",
            media_items.overview                AS "overview: String",
            media_items.runtime_ticks           AS "runtime_ticks: i64",
            media_items.tmdb_id                 AS "tmdb_id: i64",
            media_items.tvdb_id                 AS "tvdb_id: i64",
            media_items.imdb_id                 AS "imdb_id: String",
            media_items.series_id               AS "series_id: String",
            media_items.season_number           AS "season_number: i64",
            media_items.episode_number          AS "episode_number: i64",
            media_items.file_path               AS "file_path: String",
            media_items.poster_path             AS "poster_path: String",
            media_items.backdrop_path           AS "backdrop_path: String",
            media_items.added_at                AS "added_at!: i64",
            media_items.updated_at              AS "updated_at!: i64",
            media_items.scanned_at              AS "scanned_at: i64",
            media_items.episode_title           AS "episode_title: String",
            media_items.genres                  AS "genres: String",
            media_items.popularity              AS "popularity: f64",
            media_items.vote_average            AS "vote_average: f64",
            media_items.vote_count              AS "vote_count: i64",
            media_items.absolute_episode_number AS "absolute_episode_number: i64",
            media_items.subtitle_numbering      AS "subtitle_numbering: String"
        FROM media_items
        JOIN media_watch_state ON media_items.id = media_watch_state.media_id
        WHERE media_watch_state.user_id = ?
          AND media_watch_state.played = 0
          AND media_watch_state.position_ticks > 0
          AND media_items.type IN ('movie', 'episode')
        ORDER BY media_watch_state.updated_at DESC
        LIMIT ?
        "#,
        user_id,
        limit
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The item a progress report is about, for the history row that goes with it.
pub async fn watch_event_subject(
    pool: &SqlitePool,
    media_id: &str,
) -> Result<Option<WatchEventSubject>> {
    let row = sqlx::query_as!(
        WatchEventSubject,
        r#"
        SELECT
            type            AS "type!: String",
            title           AS "title!: String",
            series_id       AS "series_id: String",
            season_number   AS "season_number: i64",
            episode_number  AS "episode_number: i64",
            runtime_ticks   AS "runtime_ticks: i64"
        FROM media_items
        WHERE id = ?
        "#,
        media_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// One item's title, for the parent series title on an episode's history row.
pub async fn media_title(pool: &SqlitePool, media_id: &str) -> Result<Option<String>> {
    let row = sqlx::query_scalar!(
        r#"SELECT title AS "title!: String" FROM media_items WHERE id = ?"#,
        media_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Whether an item exists, and whether it is directly playable.
///
/// Three answers, because the party-create route gives a different 400 for each of the last two:
/// `None` is no such item, `Some(false)` is a series or season container (`file_path IS NULL`),
/// and `Some(true)` is something a party can actually watch.
pub async fn playable(pool: &SqlitePool, media_id: &str) -> Result<Option<bool>> {
    let row = sqlx::query_scalar!(
        r#"SELECT file_path AS "file_path: String" FROM media_items WHERE id = ?"#,
        media_id
    )
    .fetch_optional(pool)
    .await?;
    // The reference tests `!item.file_path`, so an empty string is as unplayable as a NULL.
    Ok(row.map(|path| path.is_some_and(|path| !path.is_empty())))
}

/// An active party by its opaque id.
pub async fn active_party_by_id(pool: &SqlitePool, party_id: &str) -> Result<Option<WatchParty>> {
    let row = sqlx::query_as!(
        WatchParty,
        r#"
        SELECT
            id              AS "id!: String",
            join_code       AS "join_code!: String",
            host_user_id    AS "host_user_id!: String",
            media_id        AS "media_id!: String",
            status          AS "status!: String"
        FROM watch_parties
        WHERE id = ? AND status = 'active'
        "#,
        party_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// An active party by its shareable code.
///
/// The comparison is exact. `join_code` is stored uppercase, and whether a route folds case
/// before calling this differs per route in the reference — `/api/party/guest-session` does and
/// `/api/party/join` does not — so the case decision stays with the caller.
pub async fn active_party_by_code(
    pool: &SqlitePool,
    join_code: &str,
) -> Result<Option<WatchParty>> {
    let row = sqlx::query_as!(
        WatchParty,
        r#"
        SELECT
            id              AS "id!: String",
            join_code       AS "join_code!: String",
            host_user_id    AS "host_user_id!: String",
            media_id        AS "media_id!: String",
            status          AS "status!: String"
        FROM watch_parties
        WHERE join_code = ? AND status = 'active'
        "#,
        join_code
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Who hosts a party, whatever its status.
///
/// Not filtered on `status = 'active'`: ending a party that is already ended has to resolve the
/// host so it can still answer 403 to someone who is not it, rather than 404 to everyone.
pub async fn party_host(pool: &SqlitePool, party_id: &str) -> Result<Option<String>> {
    let row = sqlx::query_scalar!(
        r#"SELECT host_user_id AS "host_user_id!: String" FROM watch_parties WHERE id = ?"#,
        party_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Whether a join code is already in use, by a party in any state.
///
/// Ended parties count. The column is UNIQUE across the whole table, so reusing the code of an
/// ended party is a constraint violation rather than a collision worth allowing.
pub async fn join_code_taken(pool: &SqlitePool, join_code: &str) -> Result<bool> {
    let row = sqlx::query_scalar!(
        r#"SELECT 1 AS "one!: i64" FROM watch_parties WHERE join_code = ?"#,
        join_code
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

/// Whether a user is a current member: joined, not left, not kicked.
pub async fn is_active_member(pool: &SqlitePool, party_id: &str, user_id: &str) -> Result<bool> {
    let row = sqlx::query_scalar!(
        r#"
        SELECT 1 AS "one!: i64"
        FROM watch_party_members
        WHERE party_id = ? AND user_id = ? AND left_at IS NULL AND kicked_at IS NULL
        "#,
        party_id,
        user_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

/// A party's current members, in the order they joined.
pub async fn members(pool: &SqlitePool, party_id: &str) -> Result<Vec<PartyMember>> {
    let rows = sqlx::query_as!(
        PartyMember,
        r#"
        SELECT
            m.user_id                               AS "user_id!: String",
            COALESCE(u.display_name, u.username)    AS "display_name!: String",
            m.is_host                               AS "is_host!: i64"
        FROM watch_party_members m
        JOIN users u ON u.id = m.user_id
        WHERE m.party_id = ? AND m.left_at IS NULL AND m.kicked_at IS NULL
        ORDER BY m.joined_at ASC
        "#,
        party_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// How far a user is into one item, in ticks; 0 when they have not started it.
pub async fn position_ticks(pool: &SqlitePool, user_id: &str, media_id: &str) -> Result<i64> {
    let position: Option<i64> = sqlx::query_scalar(
        "SELECT position_ticks FROM media_watch_state WHERE user_id = ? AND media_id = ?",
    )
    .bind(user_id)
    .bind(media_id)
    .fetch_optional(pool)
    .await?;
    Ok(position.unwrap_or(0))
}

/// The episode a series' "Watch Now" opens, the reference's `getSeriesResumeEpisode`: the one the
/// user is part-way through (most recently touched), else the first they have not finished, in
/// season and episode order. `None` for a series with nothing left, or no episodes.
pub async fn series_resume_episode(
    pool: &SqlitePool,
    user_id: Option<&str>,
    series_id: &str,
) -> Result<Option<String>> {
    if let Some(user_id) = user_id {
        let in_progress: Option<String> = sqlx::query_scalar(
            "SELECT media_items.id FROM media_items
             JOIN media_watch_state ON media_items.id = media_watch_state.media_id
             WHERE media_watch_state.user_id = ? AND media_items.series_id = ?
               AND media_items.type = 'episode' AND media_watch_state.played = 0
               AND media_watch_state.position_ticks > 0
             ORDER BY media_watch_state.updated_at DESC LIMIT 1",
        )
        .bind(user_id)
        .bind(series_id)
        .fetch_optional(pool)
        .await?;
        if in_progress.is_some() {
            return Ok(in_progress);
        }
    }
    let next: Option<String> = sqlx::query_scalar(
        "SELECT media_items.id FROM media_items
         LEFT JOIN media_watch_state
           ON media_watch_state.media_id = media_items.id AND media_watch_state.user_id = ?
         WHERE media_items.series_id = ? AND media_items.type = 'episode'
           AND COALESCE(media_watch_state.played, 0) = 0
         ORDER BY media_items.season_number, media_items.episode_number LIMIT 1",
    )
    .bind(user_id)
    .bind(series_id)
    .fetch_optional(pool)
    .await?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDb;

    const NOW: i64 = 1_760_000_000_000;

    async fn user(pool: &SqlitePool, id: &str, username: &str, display_name: Option<&str>) {
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at,
                                is_active, display_name)
             VALUES (?, ?, 'hash', 'user', 0, 0, 1, ?)",
        )
        .bind(id)
        .bind(username)
        .bind(display_name)
        .execute(pool)
        .await
        .expect("insert user");
    }

    async fn item(pool: &SqlitePool, id: &str, media_type: &str, file_path: Option<&str>) {
        sqlx::query(
            "INSERT INTO media_items (id, type, title, file_path, added_at, updated_at)
             VALUES (?, ?, ?, ?, 0, 0)",
        )
        .bind(id)
        .bind(media_type)
        .bind(format!("Title {id}"))
        .bind(file_path)
        .execute(pool)
        .await
        .expect("insert media item");
    }

    async fn party(pool: &SqlitePool, id: &str, code: &str, host: &str, status: &str) {
        sqlx::query(
            "INSERT INTO watch_parties (id, join_code, host_user_id, media_id, status,
                                        created_at, updated_at)
             VALUES (?, ?, ?, 'm1', ?, 0, 0)",
        )
        .bind(id)
        .bind(code)
        .bind(host)
        .bind(status)
        .execute(pool)
        .await
        .expect("insert party");
    }

    async fn member(
        pool: &SqlitePool,
        party_id: &str,
        user_id: &str,
        joined_at: i64,
        left_at: Option<i64>,
        kicked_at: Option<i64>,
        is_host: i64,
    ) {
        sqlx::query(
            "INSERT INTO watch_party_members (party_id, user_id, joined_at, left_at, kicked_at,
                                              is_host)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(party_id)
        .bind(user_id)
        .bind(joined_at)
        .bind(left_at)
        .bind(kicked_at)
        .bind(is_host)
        .execute(pool)
        .await
        .expect("insert member");
    }

    #[tokio::test]
    async fn an_empty_file_path_is_as_unplayable_as_a_missing_one() {
        let db = TestDb::new().await.unwrap();
        item(db.pool(), "m1", "movie", Some("/media/film.mkv")).await;
        item(db.pool(), "s1", "series", None).await;
        // The reference tests `!item.file_path`, which an empty string fails as surely as a NULL.
        item(db.pool(), "e0", "episode", Some("")).await;

        assert_eq!(playable(db.pool(), "m1").await.unwrap(), Some(true));
        assert_eq!(playable(db.pool(), "s1").await.unwrap(), Some(false));
        assert_eq!(playable(db.pool(), "e0").await.unwrap(), Some(false));
        // Three answers, not two: a missing item and an unplayable one are different refusals.
        assert_eq!(playable(db.pool(), "ghost").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_join_code_is_taken_even_by_a_party_that_has_ended() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", None).await;
        item(db.pool(), "m1", "movie", Some("/media/film.mkv")).await;
        party(db.pool(), "p1", "AAAAAA", "u1", "active").await;
        party(db.pool(), "p2", "BBBBBB", "u1", "ended").await;

        assert!(join_code_taken(db.pool(), "AAAAAA").await.unwrap());
        // The column is UNIQUE across the whole table, so reusing an ended party's code is a
        // constraint violation rather than a collision worth allowing.
        assert!(join_code_taken(db.pool(), "BBBBBB").await.unwrap());
        assert!(!join_code_taken(db.pool(), "CCCCCC").await.unwrap());
    }

    #[tokio::test]
    async fn a_party_is_found_by_id_or_code_only_while_it_is_active() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", None).await;
        item(db.pool(), "m1", "movie", Some("/media/film.mkv")).await;
        party(db.pool(), "p1", "AAAAAA", "u1", "active").await;
        party(db.pool(), "p2", "BBBBBB", "u1", "ended").await;

        assert_eq!(
            active_party_by_id(db.pool(), "p1")
                .await
                .unwrap()
                .map(|p| p.join_code),
            Some("AAAAAA".to_string())
        );
        assert_eq!(active_party_by_id(db.pool(), "p2").await.unwrap(), None);

        // The comparison is exact: codes are stored uppercase and folding case is the caller's
        // decision, because the reference's two entry points disagree about it.
        assert!(active_party_by_code(db.pool(), "AAAAAA")
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            active_party_by_code(db.pool(), "aaaaaa").await.unwrap(),
            None
        );
        assert_eq!(
            active_party_by_code(db.pool(), "BBBBBB").await.unwrap(),
            None
        );

        // The host resolves whatever the status is, so ending a party twice can still answer 403
        // to someone who is not the host rather than 404 to everyone.
        assert_eq!(
            party_host(db.pool(), "p2").await.unwrap(),
            Some("u1".to_string())
        );
        assert_eq!(party_host(db.pool(), "gone").await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_member_list_leaves_out_everyone_who_left_or_was_kicked() {
        let db = TestDb::new().await.unwrap();
        user(db.pool(), "u1", "joe", Some("Joe B")).await;
        // No display name, so the username is what the panel shows.
        user(db.pool(), "u2", "ada", None).await;
        user(db.pool(), "u3", "bob", None).await;
        user(db.pool(), "u4", "eve", None).await;
        item(db.pool(), "m1", "movie", Some("/media/film.mkv")).await;
        party(db.pool(), "p1", "AAAAAA", "u1", "active").await;
        member(db.pool(), "p1", "u1", 300, None, None, 1).await;
        member(db.pool(), "p1", "u2", 100, None, None, 0).await;
        member(db.pool(), "p1", "u3", 200, Some(NOW), None, 0).await;
        member(db.pool(), "p1", "u4", 150, None, Some(NOW), 0).await;

        let rows = members(db.pool(), "p1").await.unwrap();
        // In the order they joined, which is what the member panel renders.
        let names: Vec<&str> = rows.iter().map(|m| m.display_name.as_str()).collect();
        assert_eq!(names, ["ada", "Joe B"]);
        assert_eq!(rows[1].is_host, 1);

        assert!(is_active_member(db.pool(), "p1", "u2").await.unwrap());
        assert!(!is_active_member(db.pool(), "p1", "u3").await.unwrap());
        assert!(!is_active_member(db.pool(), "p1", "u4").await.unwrap());
        assert!(!is_active_member(db.pool(), "p1", "nobody").await.unwrap());
    }
}
