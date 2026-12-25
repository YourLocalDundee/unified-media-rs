//! Reads behind the smaller `/api/media` routes: the library totals, a season's episodes with
//! watch state, the next unwatched episode, a release-name title match, and the subtitle-numbering
//! panel.

use serde::Serialize;
use sqlx::SqlitePool;

use crate::error::Result;

/// How many of each kind of item the library holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryCounts {
    pub movies: i64,
    pub episodes: i64,
    pub series: i64,
}

/// Movie, episode and series totals. Seasons are not counted, as in the reference.
pub async fn counts(pool: &SqlitePool) -> Result<LibraryCounts> {
    let counts = sqlx::query_as!(
        LibraryCounts,
        r#"
        SELECT
            (SELECT COUNT(*) FROM media_items WHERE type = 'movie')   AS "movies!: i64",
            (SELECT COUNT(*) FROM media_items WHERE type = 'episode') AS "episodes!: i64",
            (SELECT COUNT(*) FROM media_items WHERE type = 'series')  AS "series!: i64"
        "#
    )
    .fetch_one(pool)
    .await?;
    Ok(counts)
}

/// Where a season row sits: its series and its number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonLocator {
    pub series_id: Option<String>,
    pub season_number: Option<i64>,
}

/// The series and number of a `type = 'season'` row, or `None` when the id is not a season.
pub async fn season_locator(pool: &SqlitePool, season_id: &str) -> Result<Option<SeasonLocator>> {
    let row = sqlx::query_as!(
        SeasonLocator,
        r#"
        SELECT series_id, season_number
        FROM media_items
        WHERE id = ? AND type = 'season'
        "#,
        season_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// An episode row with one user's progress through it, in the shape the season page renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeasonEpisode {
    pub id: String,
    pub title: String,
    pub episode_title: Option<String>,
    pub episode_number: Option<i64>,
    pub season_number: Option<i64>,
    pub overview: Option<String>,
    pub runtime_ticks: Option<i64>,
    pub poster_path: Option<String>,
    pub series_id: Option<String>,
    pub series_poster_path: Option<String>,
    pub position_ticks: i64,
    pub played: i64,
}

/// A season's episodes in episode order, with `user_id`'s watch state joined on.
///
/// `season_number` is bound as given, so a season row with no number matches no episode — `=
/// NULL` is never true — which is what the reference's bind of a null does too.
pub async fn season_episodes(
    pool: &SqlitePool,
    user_id: &str,
    series_id: &str,
    season_number: Option<i64>,
) -> Result<Vec<SeasonEpisode>> {
    let rows = sqlx::query_as!(
        SeasonEpisode,
        r#"
        SELECT
            mi.id                                   AS "id!: String",
            mi.title                                AS "title!: String",
            mi.episode_title,
            mi.episode_number,
            mi.season_number,
            mi.overview,
            mi.runtime_ticks,
            mi.poster_path,
            mi.series_id,
            s.poster_path                           AS "series_poster_path?: String",
            COALESCE(mws.position_ticks, 0)         AS "position_ticks!: i64",
            COALESCE(mws.played, 0)                 AS "played!: i64"
        FROM media_items mi
        LEFT JOIN media_items s ON mi.series_id = s.id
        LEFT JOIN media_watch_state mws
            ON mi.id = mws.media_id AND mws.user_id = ?
        WHERE mi.series_id = ?
          AND mi.season_number = ?
          AND mi.type = 'episode'
        ORDER BY mi.episode_number ASC
        "#,
        user_id,
        series_id,
        season_number
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One season of a series, counted from its episodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeriesSeason {
    pub season_number: Option<i64>,
    pub episode_count: i64,
    pub poster_path: Option<String>,
}

/// A series' seasons, derived from its episodes: the scanner makes no `season` rows, so asking for
/// those would find nothing.
pub async fn series_seasons(pool: &SqlitePool, series_id: &str) -> Result<Vec<SeriesSeason>> {
    let rows = sqlx::query_as!(
        SeriesSeason,
        r#"
        SELECT
            e.season_number                                    AS "season_number: i64",
            COUNT(*)                                           AS "episode_count!: i64",
            COALESCE(MAX(e.poster_path), MAX(s.poster_path))   AS "poster_path: String"
        FROM media_items e
        LEFT JOIN media_items s ON s.id = e.series_id
        WHERE e.series_id = ? AND e.type = 'episode'
        GROUP BY e.season_number
        ORDER BY e.season_number ASC
        "#,
        series_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// An episode in a series listing. [`SeasonEpisode`] with its `type`, which clients filter
/// playable rows on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeriesEpisode {
    pub id: String,
    pub r#type: String,
    pub title: String,
    pub episode_title: Option<String>,
    pub episode_number: Option<i64>,
    pub season_number: Option<i64>,
    pub overview: Option<String>,
    pub runtime_ticks: Option<i64>,
    pub poster_path: Option<String>,
    pub series_id: Option<String>,
    pub series_poster_path: Option<String>,
    pub position_ticks: i64,
    pub played: i64,
}

/// A series' episodes in order, one season of them or all, with `user_id`'s watch state joined on.
/// With no user nothing has been watched: a `NULL` never equals a `user_id`.
pub async fn series_episodes(
    pool: &SqlitePool,
    user_id: Option<&str>,
    series_id: &str,
    season: Option<i64>,
) -> Result<Vec<SeriesEpisode>> {
    let rows = sqlx::query_as!(
        SeriesEpisode,
        r#"
        SELECT
            e.id                            AS "id!: String",
            e.type                          AS "type!: String",
            e.title                         AS "title!: String",
            e.episode_title,
            e.episode_number,
            e.season_number,
            e.overview,
            e.runtime_ticks,
            e.poster_path,
            e.series_id,
            s.poster_path                   AS "series_poster_path?: String",
            COALESCE(w.position_ticks, 0)   AS "position_ticks!: i64",
            COALESCE(w.played, 0)           AS "played!: i64"
        FROM media_items e
        LEFT JOIN media_items s ON s.id = e.series_id
        LEFT JOIN media_watch_state w ON w.media_id = e.id AND w.user_id = ?
        WHERE e.series_id = ? AND e.type = 'episode'
          AND (? IS NULL OR e.season_number = ?)
        ORDER BY e.season_number ASC, e.episode_number ASC
        "#,
        user_id,
        series_id,
        season,
        season
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The episode autoplay moves on to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextEpisode {
    pub id: String,
    pub title: String,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
}

/// The first episode of `series_id` after (`season`, `episode`) that `user_id` has not finished.
///
/// Crosses season boundaries, and skips anything already played so autoplay never replays a seen
/// episode. With no user nothing has been played — a `NULL` never equals a `user_id` — so an
/// anonymous viewer simply gets the next one in order.
pub async fn next_unwatched_episode(
    pool: &SqlitePool,
    user_id: Option<&str>,
    series_id: &str,
    season: i64,
    episode: i64,
) -> Result<Option<NextEpisode>> {
    let row = sqlx::query_as!(
        NextEpisode,
        r#"
        SELECT
            mi.id               AS "id!: String",
            mi.title            AS "title!: String",
            mi.season_number,
            mi.episode_number
        FROM media_items mi
        LEFT JOIN media_watch_state mws
            ON mws.media_id = mi.id AND mws.user_id = ?
        WHERE mi.series_id = ? AND mi.type = 'episode'
          AND COALESCE(mws.played, 0) = 0
          AND (
            mi.season_number > ?
            OR (mi.season_number = ? AND mi.episode_number > ?)
          )
        ORDER BY mi.season_number ASC, mi.episode_number ASC
        LIMIT 1
        "#,
        user_id,
        series_id,
        season,
        season,
        episode
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// A library item a release name was matched to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TitleMatch {
    pub id: String,
    pub title: String,
}

/// The first item whose title matches `pattern`, case-insensitively, with `\` as the escape.
///
/// The caller builds the pattern and is responsible for escaping `%`, `_` and `\` in whatever it
/// wraps; this runs it as given.
pub async fn first_title_like(pool: &SqlitePool, pattern: &str) -> Result<Option<TitleMatch>> {
    let row = sqlx::query_as!(
        TitleMatch,
        r#"
        SELECT id AS "id!: String", title AS "title!: String"
        FROM media_items
        WHERE LOWER(title) LIKE LOWER(?) ESCAPE '\'
        LIMIT 1
        "#,
        pattern
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// A film or show by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleRow {
    pub id: String,
    pub title: String,
    pub year: Option<i64>,
    pub series: bool,
}

/// Every film and show, for matching a name against in code.
pub async fn titles(pool: &SqlitePool) -> Result<Vec<TitleRow>> {
    let rows: Vec<(String, String, Option<i64>, bool)> = sqlx::query_as(
        "SELECT id, title, year, type = 'series' FROM media_items
         WHERE type IN ('movie', 'series') ORDER BY added_at",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, title, year, series)| TitleRow {
            id,
            title,
            year,
            series,
        })
        .collect())
}

/// One series on the subtitle-numbering admin panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NumberingRow {
    pub id: String,
    pub title: String,
    pub tmdb_id: Option<i64>,
    pub subtitle_numbering: Option<String>,
    pub skipped_count: i64,
    pub total_count: i64,
}

/// Series worth reviewing: any with a skipped episode subtitle, or with a numbering mode already
/// settled, most-skipped first.
///
/// **The reference's version of this query cannot run.** It filters with `HAVING` and no `GROUP
/// BY`, and SQLite refuses that on a query with no aggregate at its own level — the `COUNT`s are in
/// scalar subqueries, which do not count. Measured: the reference's exact SQL, run in its own
/// container's better-sqlite3 (SQLite 3.53.1), fails with "HAVING clause on a non-aggregate
/// query", so its route has only ever answered 500. The same filter as a `WHERE` over a subquery
/// is what it meant, and the columns and order are its.
pub async fn numbering_panel(pool: &SqlitePool) -> Result<Vec<NumberingRow>> {
    let rows = sqlx::query_as!(
        NumberingRow,
        r#"
        SELECT
            id                  AS "id!: String",
            title               AS "title!: String",
            tmdb_id,
            subtitle_numbering,
            skipped_count       AS "skipped_count!: i64",
            total_count         AS "total_count!: i64"
        FROM (
        SELECT
            s.id,
            s.title,
            s.tmdb_id,
            s.subtitle_numbering,
            (SELECT COUNT(*) FROM subtitle_wants sw
                JOIN media_items e ON e.id = sw.media_item_id
                WHERE e.series_id = s.id AND sw.status = 'skipped') AS skipped_count,
            (SELECT COUNT(*) FROM subtitle_wants sw
                JOIN media_items e ON e.id = sw.media_item_id
                WHERE e.series_id = s.id)                           AS total_count
        FROM media_items s
        WHERE s.type = 'series'
        )
        WHERE skipped_count > 0 OR subtitle_numbering IS NOT NULL
        ORDER BY skipped_count DESC
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Whether `id` is a `type = 'series'` row.
pub async fn is_series(pool: &SqlitePool, id: &str) -> Result<bool> {
    let found = sqlx::query_scalar!(
        r#"SELECT 1 AS "found!: i64" FROM media_items WHERE id = ? AND type = 'series'"#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}
