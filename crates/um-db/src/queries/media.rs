use sqlx::SqlitePool;
use um_models::MediaItem;

use crate::error::Result;

/// One library item by its UUID.
pub async fn item_by_id(pool: &SqlitePool, id: &str) -> Result<Option<MediaItem>> {
    let row = sqlx::query_as!(
        MediaItem,
        r#"
        SELECT
            id                      AS "id!: String",
            type                    AS "type!: String",
            title,
            sort_title,
            year,
            overview,
            runtime_ticks,
            tmdb_id,
            tvdb_id,
            imdb_id,
            series_id,
            season_number,
            episode_number,
            file_path,
            poster_path,
            backdrop_path,
            added_at,
            updated_at,
            scanned_at,
            episode_title,
            genres,
            popularity,
            vote_average,
            vote_count,
            absolute_episode_number,
            subtitle_numbering
        FROM media_items
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Every episode of a series in playback order. Uses `idx_media_series_season_ep`.
pub async fn episodes_of_series(pool: &SqlitePool, series_id: &str) -> Result<Vec<MediaItem>> {
    let rows = sqlx::query_as!(
        MediaItem,
        r#"
        SELECT
            id                      AS "id!: String",
            type                    AS "type!: String",
            title,
            sort_title,
            year,
            overview,
            runtime_ticks,
            tmdb_id,
            tvdb_id,
            imdb_id,
            series_id,
            season_number,
            episode_number,
            file_path,
            poster_path,
            backdrop_path,
            added_at,
            updated_at,
            scanned_at,
            episode_title,
            genres,
            popularity,
            vote_average,
            vote_count,
            absolute_episode_number,
            subtitle_numbering
        FROM media_items
        WHERE series_id = ? AND type = 'episode'
        ORDER BY season_number, episode_number
        "#,
        series_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Whether anything in the library already matches this TMDB id — the ownership check the browse
/// pages make before deciding where a card links.
pub async fn owned_tmdb_ids(pool: &SqlitePool, media_type: &str) -> Result<Vec<i64>> {
    let rows = sqlx::query_scalar!(
        r#"
        SELECT tmdb_id AS "tmdb_id!: i64"
        FROM media_items
        WHERE type = ? AND tmdb_id IS NOT NULL
        "#,
        media_type
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
