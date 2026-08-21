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

/// Whether one specific title is in the library.
///
/// `media_type` is the `media_items` vocabulary, not the automation's: a series is `series` there
/// and `tv` in `monitored_items`. [`crate::queries::media::library_type`] does that translation, and
/// getting it wrong means every TV item stays stuck at `grabbed` forever.
pub async fn is_owned(pool: &SqlitePool, tmdb_id: i64, media_type: &str) -> Result<bool> {
    let found = sqlx::query_scalar!(
        r#"SELECT 1 AS "one!: i64" FROM media_items WHERE tmdb_id = ? AND type = ? LIMIT 1"#,
        tmdb_id,
        media_type
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Translate a `monitored_items.type` into the `media_items.type` the scanner writes.
///
/// Only `movie` survives the trip unchanged. Everything else is a series, which matches the TS
/// `item.type === 'movie' ? 'movie' : 'series'` rather than being stricter than it: an unexpected
/// type must not silently stop matching.
pub fn library_type(monitored_type: &str) -> &'static str {
    if monitored_type == "movie" {
        "movie"
    } else {
        "series"
    }
}

/// Every file path the library holds for a movie.
///
/// The upgrade completion compares this against the paths it recorded before the grab: anything new
/// is the replacement having landed, and only then is the old one safe to remove.
pub async fn movie_file_paths(pool: &SqlitePool, tmdb_id: i64) -> Result<Vec<String>> {
    let rows = sqlx::query_scalar!(
        r#"
        SELECT file_path AS "file_path!: String"
        FROM media_items
        WHERE tmdb_id = ? AND type = 'movie' AND file_path IS NOT NULL
        "#,
        tmdb_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The ids of any library rows pointing at a path — normally one, occasionally none.
pub async fn items_at_path(pool: &SqlitePool, file_path: &str) -> Result<Vec<String>> {
    let rows = sqlx::query_scalar!(
        r#"SELECT id AS "id!: String" FROM media_items WHERE file_path = ?"#,
        file_path
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
