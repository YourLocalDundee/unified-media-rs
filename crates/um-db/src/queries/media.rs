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
/// Only `movie` survives the trip unchanged. Everything else is a series, which matches the old app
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

/// A library row, with what auto-delete needs to decide whether it may take it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LibraryFile {
    pub id: String,
    /// `movie`, `episode` or `series`.
    #[sqlx(rename = "type")]
    pub kind: String,
    pub file_path: Option<String>,
    pub added_at: i64,
    pub series_id: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
}

/// The library rows a title covers: the film, or the show and its episodes, episodes first. An
/// episode is found through its show, since only the show's row is matched to the catalog.
pub async fn items_for_request(
    pool: &SqlitePool,
    tmdb_id: i64,
    media_type: &str,
) -> Result<Vec<LibraryFile>> {
    let sql = if media_type == "movie" {
        "SELECT id, type, file_path, added_at, series_id, season_number, episode_number
         FROM media_items WHERE tmdb_id = ?1 AND type = 'movie'"
    } else {
        "SELECT id, type, file_path, added_at, series_id, season_number, episode_number
         FROM media_items
         WHERE (tmdb_id = ?1 AND type IN ('episode', 'series'))
            OR (type = 'episode' AND series_id IN
                    (SELECT id FROM media_items WHERE tmdb_id = ?1 AND type = 'series'))
         ORDER BY type"
    };
    Ok(sqlx::query_as(sql).bind(tmdb_id).fetch_all(pool).await?)
}

/// Whether a show's row still has episodes under it.
pub async fn has_episodes(pool: &SqlitePool, series_id: &str) -> Result<bool> {
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_items WHERE series_id = ?")
        .bind(series_id)
        .fetch_one(pool)
        .await?;
    Ok(left > 0)
}

// --- The browse surface ------------------------------------------------------------------
//
// What `/api/media/items`, `/api/media/items/{id}/similar` and `/api/media/filters` read. The old app
// reference keeps these in `src/lib/media-server/library.ts`; the ordering and the
// `type IN ('movie','series')` restrictions below are ported from it rather than reasoned out,
// because the browse pages depend on the exact order.

/// Items of one type, paginated.
///
/// `media_type` is either a concrete `media_items.type` or the pseudo-type `all`, which spans the
/// two top-level owned types. The two are separate queries because `query_as!` checks a literal.
///
/// Sorting is fixed at title-ascending. The reference's `getItemsByType` takes `sort` and `year`
/// too, but `/api/media/items` passes neither — they are page-level parameters on `/library`,
/// which queries in-process rather than through this route.
///
/// `COALESCE(sort_title, title) COLLATE NOCASE` rather than `title`: a NULL `sort_title` would
/// otherwise sort as a blank key and pile those rows at the head, and case-sensitive ordering
/// puts every lowercase title after every uppercase one.
pub async fn items_by_type(
    pool: &SqlitePool,
    media_type: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<MediaItem>> {
    let rows = if media_type == "all" {
        sqlx::query_as!(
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
            WHERE type IN ('movie', 'series')
            ORDER BY COALESCE(sort_title, title) COLLATE NOCASE ASC
            LIMIT ? OFFSET ?
            "#,
            limit,
            offset
        )
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query_as!(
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
            WHERE type = ?
            ORDER BY COALESCE(sort_title, title) COLLATE NOCASE ASC
            LIMIT ? OFFSET ?
            "#,
            media_type,
            limit,
            offset
        )
        .fetch_all(pool)
        .await?
    };
    Ok(rows)
}

/// Title search across the top-level owned types.
///
/// Two things here are load-bearing, and both were bugs on the old app first:
///
/// * **LIKE wildcards in the query are escaped.** A user typing `%` would otherwise match the
///   whole library, and `_` would match any single character.
/// * **Episodes are excluded.** `media_items` holds one row per episode, so an unrestricted search
///   returns hundreds of episode rows for a show whose title the user typed, in a context that
///   only knows how to render movie and series cards.
pub async fn search_items(pool: &SqlitePool, query: &str, limit: i64) -> Result<Vec<MediaItem>> {
    let like = format!("%{}%", escape_like(query));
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
        WHERE type IN ('movie', 'series')
          AND (title LIKE ? ESCAPE '\' OR sort_title LIKE ? ESCAPE '\')
        ORDER BY COALESCE(sort_title, title) COLLATE NOCASE ASC
        LIMIT ?
        "#,
        like,
        like,
        limit
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Backslash-escape the two LIKE metacharacters, and the escape character itself.
///
/// Paired with `ESCAPE '\'` in the query. Escaping the backslash in a second pass would
/// double-escape the ones this function itself adds, so all three are handled in one.
fn escape_like(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for ch in query.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// The most recently scanned top-level items.
///
/// `title ASC` breaks ties on `added_at`, which matters more than it looks: a directory scan
/// stamps everything it finds in one pass with the same millisecond, so without the tie-break the
/// home page's order is whatever SQLite happens to return.
pub async fn recently_added(pool: &SqlitePool, limit: i64) -> Result<Vec<MediaItem>> {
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
        WHERE type IN ('movie', 'series')
        ORDER BY added_at DESC, title ASC
        LIMIT ?
        "#,
        limit
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// What [`crate::queries::media::genred_by_year`] needs to know about the item being matched
/// against: its type, and its genres as the raw JSON text the column stores.
///
/// Parsing that text is the caller's job. This crate hands JSON columns up as strings everywhere
/// else and does not start decoding them here.
pub struct SimilarSubject {
    pub r#type: String,
    pub genres: Option<String>,
}

/// The subject of a similar-items lookup, or `None` when the id is unknown.
pub async fn similar_subject(pool: &SqlitePool, id: &str) -> Result<Option<SimilarSubject>> {
    let row = sqlx::query_as!(
        SimilarSubject,
        r#"SELECT type AS "type!: String", genres FROM media_items WHERE id = ?"#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Same-type candidates, newest first.
pub async fn same_type_by_year(
    pool: &SqlitePool,
    media_type: &str,
    exclude_id: &str,
    limit: i64,
) -> Result<Vec<MediaItem>> {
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
        WHERE type = ? AND id != ?
        ORDER BY year DESC
        LIMIT ?
        "#,
        media_type,
        exclude_id,
        limit
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// [`same_type_by_year`], restricted to rows that actually carry genres — the only ones the genre
/// filter can ever match.
pub async fn genred_by_year(
    pool: &SqlitePool,
    media_type: &str,
    exclude_id: &str,
    limit: i64,
) -> Result<Vec<MediaItem>> {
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
        WHERE type = ? AND id != ? AND genres IS NOT NULL AND genres != '[]'
        ORDER BY year DESC
        LIMIT ?
        "#,
        media_type,
        exclude_id,
        limit
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The distinct years present in the library, newest first, optionally scoped to one type.
///
/// **Genres are deliberately not collected**, because the reference does not return them. Its
/// `getAvailableFilters` runs a `SELECT DISTINCT genres`, parses every row into a set — and then
/// returns a hard-coded `genres: []`, discarding the set it just built. Confirmed against the
/// running app, which answers `{"genres":[],"years":[…]}` for every type. Nothing reads the field:
/// `/library` uses only `filters.years`. Collecting genres here would be the sole difference
/// between the two implementations of this route, for a value no caller reads, so the route
/// returns the empty list the reference returns and the query is not run at all.
pub async fn available_years(pool: &SqlitePool, media_type: Option<&str>) -> Result<Vec<i64>> {
    let years = match media_type {
        Some(media_type) => {
            sqlx::query_scalar!(
                r#"
                SELECT DISTINCT year AS "year!: i64"
                FROM media_items
                WHERE type = ? AND year IS NOT NULL
                ORDER BY year DESC
                "#,
                media_type
            )
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query_scalar!(
                r#"
                SELECT DISTINCT year AS "year!: i64"
                FROM media_items
                WHERE year IS NOT NULL
                ORDER BY year DESC
                "#
            )
            .fetch_all(pool)
            .await?
        }
    };
    Ok(years)
}

/// The library item a purge is aimed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeTarget {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub tmdb_id: Option<i64>,
}

impl PurgeTarget {
    /// `movie` or `tv`, which is how `monitored_items` and `media_requests` name the same thing.
    ///
    /// Anything that is not a movie is `tv` — an episode, a season and a series all sit under one
    /// `tv` row over there, which is the reference's mapping.
    pub fn media_type(&self) -> &'static str {
        if self.kind == "movie" {
            "movie"
        } else {
            "tv"
        }
    }
}

/// The item a purge is about, or `None` when nothing owns that id.
pub async fn purge_target(pool: &SqlitePool, id: &str) -> Result<Option<PurgeTarget>> {
    let row = sqlx::query_as!(
        PurgeTarget,
        r#"
        SELECT
            id      AS "id!: String",
            type    AS "kind!: String",
            title,
            tmdb_id
        FROM media_items
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// A row a purge will remove, and the file it points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeRow {
    pub id: String,
    pub file_path: Option<String>,
}

/// Every row a purge covers: the item, plus a series' seasons and episodes.
///
/// **Scoped to the explicit id**, never to `tmdb_id + type`. The reference's own comment records
/// that as an audit finding: a broad match would let deleting one title take the files of another
/// row that happened to share a TMDB id, and file deletion is not a mistake that can be undone.
/// The two branches are written out because `query_as!` checks a literal.
pub async fn purge_rows(pool: &SqlitePool, id: &str, series: bool) -> Result<Vec<PurgeRow>> {
    let rows = if series {
        sqlx::query_as!(
            PurgeRow,
            r#"
            SELECT id AS "id!: String", file_path
            FROM media_items
            WHERE id = ? OR series_id = ?
            "#,
            id,
            id
        )
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query_as!(
            PurgeRow,
            r#"
            SELECT id AS "id!: String", file_path
            FROM media_items
            WHERE id = ?
            "#,
            id
        )
        .fetch_all(pool)
        .await?
    };
    Ok(rows)
}

/// The library page's grid: movies, shows or both (`movie`, `series`, `all`), an optional release
/// year, one of the reference's six sorts, one page of it, and the total for the pager.
///
/// The reference's `getItemsByType` and `getCountByType`. The sort is matched against a fixed
/// list before it reaches the SQL, so the text spliced into `ORDER BY` is always one of these.
pub async fn library_page(
    pool: &SqlitePool,
    media_type: &str,
    year: Option<i64>,
    sort: &str,
    limit: i64,
    offset: i64,
) -> Result<(Vec<MediaItem>, i64)> {
    let order = match sort {
        "title_desc" => "COALESCE(sort_title, title) COLLATE TITLE DESC",
        "year_desc" => "year DESC, COALESCE(sort_title, title) COLLATE TITLE ASC",
        "year_asc" => "year ASC, COALESCE(sort_title, title) COLLATE TITLE ASC",
        "added_desc" => "added_at DESC",
        "added_asc" => "added_at ASC",
        _ => "COALESCE(sort_title, title) COLLATE TITLE ASC",
    };
    let types = match media_type {
        "movie" => "type = 'movie'",
        "series" => "type = 'series'",
        _ => "type IN ('movie', 'series')",
    };
    let filter = format!("WHERE {types} AND (?1 IS NULL OR year = ?1)");
    let items: Vec<MediaItem> = sqlx::query_as(&format!(
        "SELECT * FROM media_items {filter} ORDER BY {order} LIMIT ?2 OFFSET ?3"
    ))
    .bind(year)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    let total: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM media_items {filter}"))
        .bind(year)
        .fetch_one(pool)
        .await?;
    Ok((items, total))
}

/// A TMDB title. TMDB numbers movies and shows separately, so 1399 alone names one of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TmdbKey {
    pub tv: bool,
    pub id: i64,
}

/// Library row ids for TMDB ids, movies and shows only: the reference's `getItemsByTmdbIds`, which
/// the search and browse pages use to mark what is already in the library. A number held by both a
/// movie and a show answers both rows.
pub async fn ids_by_tmdb(pool: &SqlitePool, tmdb_ids: &[i64]) -> Result<Vec<(TmdbKey, String)>> {
    if tmdb_ids.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; tmdb_ids.len()].join(",");
    let sql = format!(
        "SELECT type = 'series', tmdb_id, id FROM media_items
         WHERE tmdb_id IN ({marks}) AND type IN ('movie','series')"
    );
    let mut query = sqlx::query_as::<_, (bool, i64, String)>(&sql);
    for id in tmdb_ids {
        query = query.bind(id);
    }
    let rows = query.fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|(tv, id, row)| (TmdbKey { tv, id }, row))
        .collect())
}

/// How far one user is through a library title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchMark {
    pub key: TmdbKey,
    /// Finished; for a show, every episode in the library.
    pub played: bool,
    /// Begun but not finished; for a show, any episode begun or finished.
    pub started: bool,
}

/// Watch state for each of these TMDB ids that is in the library. The browse page's watched
/// filter. A show's is worked out from its episodes, since nothing is recorded against the show.
pub async fn watch_by_tmdb(
    pool: &SqlitePool,
    user_id: Option<&str>,
    tmdb_ids: &[i64],
) -> Result<Vec<WatchMark>> {
    if tmdb_ids.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; tmdb_ids.len()].join(",");
    let sql = format!(
        "SELECT mi.type = 'series', mi.tmdb_id,
                COUNT(*) = COALESCE(SUM(w.played = 1), 0),
                COALESCE(MAX(w.played = 1 OR w.position_ticks > 0), 0)
         FROM media_items mi
         LEFT JOIN media_items e ON e.series_id = mi.id AND e.type = 'episode'
                                AND mi.type = 'series'
         LEFT JOIN media_watch_state w
                ON w.media_id = CASE mi.type WHEN 'movie' THEN mi.id ELSE e.id END
               AND w.user_id = ?
         WHERE mi.tmdb_id IN ({marks}) AND mi.type IN ('movie', 'series')
         GROUP BY mi.id"
    );
    let mut query = sqlx::query_as::<_, (bool, i64, bool, bool)>(&sql).bind(user_id);
    for id in tmdb_ids {
        query = query.bind(id);
    }
    let rows = query.fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|(tv, id, played, started)| WatchMark {
            key: TmdbKey { tv, id },
            played,
            started: started && !played,
        })
        .collect())
}

/// A show's arcs-or-seasons override (`show_display_prefs`), when an admin set one.
pub async fn display_mode(pool: &SqlitePool, tmdb_id: i64) -> Result<Option<String>> {
    let mode: Option<String> =
        sqlx::query_scalar("SELECT mode FROM show_display_prefs WHERE tmdb_id = ?")
            .bind(tmdb_id)
            .fetch_optional(pool)
            .await?;
    Ok(mode)
}

/// Every library row that has a file, as `(id, path)`.
pub async fn file_paths(pool: &SqlitePool) -> Result<Vec<(String, String)>> {
    Ok(
        sqlx::query_as("SELECT id, file_path FROM media_items WHERE file_path IS NOT NULL")
            .fetch_all(pool)
            .await?,
    )
}
