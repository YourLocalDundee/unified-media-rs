//! Reads for watch state: what a user is in the middle of watching.

use sqlx::SqlitePool;
use um_models::MediaItem;

use crate::error::Result;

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

/// How far a user is into one item, in ticks; 0 when they have not started it, or have finished it.
///
/// A finished item keeps the position it was left at, which is its last few minutes, and opening
/// it there again would show the end. One being watched again is part-way in like any other.
pub async fn position_ticks(pool: &SqlitePool, user_id: &str, media_id: &str) -> Result<i64> {
    let position: Option<i64> = sqlx::query_scalar(
        "SELECT CASE WHEN w.played = 1 AND w.position_ticks * 20 >= m.runtime_ticks * 19
                     THEN 0 ELSE w.position_ticks END
         FROM media_watch_state w
         LEFT JOIN media_items m ON m.id = w.media_id
         WHERE w.user_id = ? AND w.media_id = ?",
    )
    .bind(user_id)
    .bind(media_id)
    .fetch_optional(pool)
    .await?;
    Ok(position.unwrap_or(0))
}

/// The episode a series' "Watch Now" opens, the reference's `getSeriesResumeEpisode`: the one the
/// user is part-way through (most recently touched), else the first they have not finished, in
/// season and episode order, specials (season 0) last. `None` for a series with nothing left, or no episodes.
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
         ORDER BY COALESCE(media_items.season_number = 0, 0), media_items.season_number,
                  media_items.episode_number
         LIMIT 1",
    )
    .bind(user_id)
    .bind(series_id)
    .fetch_optional(pool)
    .await?;
    Ok(next)
}
