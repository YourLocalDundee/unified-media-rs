//! Matching library rows to TMDB and filling in what TMDB knows.
//!
//! A port of the reference's `enricher.ts`. Two passes:
//!
//! * [`enrich_all`] — every movie and series with no TMDB id or no poster: search by title and
//!   year, then fetch the details, because the search result is thin (no IMDB id, runtime, genres
//!   or TVDB id). A failed detail call falls back to the search result rather than losing the match.
//! * [`enrich_episode_stills`] — every episode of a matched series that lacks a still, a title or
//!   an overview: one TMDB call per season, or one per series when the series follows an episode
//!   group. It only fills gaps: a title the file name gave is never overwritten.
//!
//! TMDB is asked at most four times a second, as the reference paces it.

use std::time::Duration;

use sqlx::SqlitePool;
use tracing::warn;
use um_clients::tmdb::{SeasonEpisode, TmdbClient};

const PACE: Duration = Duration::from_millis(250);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The year at the front of a TMDB date, or `None`.
fn year_of(date: &str) -> Option<i64> {
    date.get(..4)
        .and_then(|y| y.parse().ok())
        .filter(|y| *y != 0)
}

#[derive(sqlx::FromRow)]
struct Unmatched {
    id: String,
    r#type: String,
    title: String,
    year: Option<i64>,
}

/// Match one movie or series row. `true` when it ended with a TMDB id.
async fn enrich_item(pool: &SqlitePool, tmdb: &TmdbClient, item: &Unmatched) -> sqlx::Result<bool> {
    let year = item.year.map(|y| y as i32);
    let now = now_ms();
    if item.r#type == "movie" {
        let Some(found) = tmdb.search_movie(&item.title, year).await else {
            return Ok(false);
        };
        let movie = match tmdb.movie(found.id).await {
            Ok(movie) => movie,
            Err(err) => {
                warn!(tmdb_id = found.id, error = %err, "movie details failed; using the search result");
                found
            }
        };
        let genres: Vec<String> = movie
            .genres
            .iter()
            .flatten()
            .map(|g| g.name.clone())
            .collect();
        sqlx::query(
            "UPDATE media_items SET tmdb_id = ?, imdb_id = ?, overview = ?, year = ?,
                 runtime_ticks = ?, poster_path = ?, backdrop_path = ?, genres = ?,
                 popularity = ?, vote_average = ?, vote_count = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(movie.id)
        .bind(movie.imdb_id)
        .bind(Some(movie.overview).filter(|o| !o.is_empty()))
        .bind(year_of(&movie.release_date))
        .bind(movie.runtime.filter(|r| *r > 0).map(|r| r * 600_000_000))
        .bind(movie.poster_path)
        .bind(movie.backdrop_path)
        .bind(serde_json::to_string(&genres).unwrap_or_else(|_| "[]".to_owned()))
        .bind(movie.popularity)
        .bind(movie.vote_average)
        .bind(movie.vote_count)
        .bind(now)
        .bind(&item.id)
        .execute(pool)
        .await?;
        return Ok(true);
    }
    let Some(found) = tmdb.search_tv(&item.title, year).await else {
        return Ok(false);
    };
    let show = match tmdb.tv(found.id).await {
        Ok(show) => show,
        Err(err) => {
            warn!(tmdb_id = found.id, error = %err, "show details failed; using the search result");
            found
        }
    };
    let genres: Vec<String> = show
        .genres
        .iter()
        .flatten()
        .map(|g| g.name.clone())
        .collect();
    sqlx::query(
        "UPDATE media_items SET tmdb_id = ?, tvdb_id = ?, overview = ?, year = ?, poster_path = ?,
             backdrop_path = ?, genres = ?, popularity = ?, vote_average = ?, vote_count = ?,
             updated_at = ?
         WHERE id = ?",
    )
    .bind(show.id)
    .bind(show.external_ids.as_ref().and_then(|ids| ids.tvdb_id))
    .bind(Some(show.overview).filter(|o| !o.is_empty()))
    .bind(year_of(&show.first_air_date))
    .bind(show.poster_path)
    .bind(show.backdrop_path)
    .bind(serde_json::to_string(&genres).unwrap_or_else(|_| "[]".to_owned()))
    .bind(show.popularity)
    .bind(show.vote_average)
    .bind(show.vote_count)
    .bind(now)
    .bind(&item.id)
    .execute(pool)
    .await?;
    Ok(true)
}

/// Counts from an enrichment pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Enriched {
    pub enriched: u64,
    pub failed: u64,
}

/// Match every movie and series still missing a TMDB id or a poster.
pub async fn enrich_all(pool: &SqlitePool, tmdb: &TmdbClient) -> sqlx::Result<Enriched> {
    let items: Vec<Unmatched> = sqlx::query_as(
        "SELECT id, type, title, year FROM media_items
         WHERE (tmdb_id IS NULL OR poster_path IS NULL) AND type IN ('movie', 'series')",
    )
    .fetch_all(pool)
    .await?;
    let mut counts = Enriched::default();
    for item in &items {
        let had: Option<i64> = sqlx::query_scalar("SELECT tmdb_id FROM media_items WHERE id = ?")
            .bind(&item.id)
            .fetch_one(pool)
            .await?;
        if let Err(err) = enrich_item(pool, tmdb, item).await {
            warn!(id = %item.id, error = %err, "could not record a match");
        }
        let has: Option<i64> = sqlx::query_scalar("SELECT tmdb_id FROM media_items WHERE id = ?")
            .bind(&item.id)
            .fetch_one(pool)
            .await?;
        match (had, has) {
            (None, Some(_)) => counts.enriched += 1,
            (_, None) => counts.failed += 1,
            _ => {}
        }
        tokio::time::sleep(PACE).await;
    }
    Ok(counts)
}

#[derive(sqlx::FromRow)]
struct MatchedSeries {
    id: String,
    tmdb_id: i64,
    tmdb_episode_group: Option<String>,
}

#[derive(sqlx::FromRow)]
struct BareEpisode {
    id: String,
    season_number: i64,
    episode_number: i64,
}

async fn fill(
    pool: &SqlitePool,
    id: &str,
    found: Option<&SeasonEpisode>,
    counts: &mut Enriched,
) -> sqlx::Result<()> {
    let Some(found) = found else {
        counts.failed += 1;
        return Ok(());
    };
    sqlx::query(
        "UPDATE media_items SET
             poster_path   = COALESCE(poster_path, ?),
             episode_title = COALESCE(episode_title, ?),
             overview      = COALESCE(overview, ?),
             updated_at    = ?
         WHERE id = ?",
    )
    .bind(&found.still_path)
    .bind(&found.name)
    .bind(&found.overview)
    .bind(now_ms())
    .bind(id)
    .execute(pool)
    .await?;
    counts.enriched += 1;
    Ok(())
}

/// Stills, titles and overviews for episodes of matched series, filling only what is missing.
pub async fn enrich_episode_stills(pool: &SqlitePool, tmdb: &TmdbClient) -> sqlx::Result<Enriched> {
    // The live database has the group column and the migrations do not.
    let has_group: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('media_items') WHERE name = 'tmdb_episode_group')",
    )
    .fetch_one(pool)
    .await?;
    let series: Vec<MatchedSeries> = sqlx::query_as(if has_group {
        "SELECT id, tmdb_id, tmdb_episode_group FROM media_items WHERE type = 'series' AND tmdb_id IS NOT NULL"
    } else {
        "SELECT id, tmdb_id, NULL AS tmdb_episode_group FROM media_items WHERE type = 'series' AND tmdb_id IS NOT NULL"
    })
    .fetch_all(pool)
    .await?;
    let mut counts = Enriched::default();
    for show in &series {
        let episodes: Vec<BareEpisode> = sqlx::query_as(
            "SELECT id, season_number, episode_number FROM media_items
             WHERE series_id = ? AND type = 'episode'
               AND season_number IS NOT NULL AND episode_number IS NOT NULL
               AND (poster_path IS NULL OR episode_title IS NULL OR overview IS NULL)",
        )
        .bind(&show.id)
        .fetch_all(pool)
        .await?;
        if episodes.is_empty() {
            continue;
        }
        if let Some(group) = show.tmdb_episode_group.as_deref() {
            match tmdb.episode_group_episodes(group).await {
                Ok(by_key) => {
                    for ep in &episodes {
                        fill(
                            pool,
                            &ep.id,
                            by_key.get(&(ep.season_number, ep.episode_number)),
                            &mut counts,
                        )
                        .await?;
                    }
                }
                Err(err) => {
                    warn!(series = %show.id, group, error = %err, "episode group lookup failed");
                    counts.failed += episodes.len() as u64;
                }
            }
            tokio::time::sleep(PACE).await;
            continue;
        }
        let mut seasons: Vec<i64> = episodes.iter().map(|e| e.season_number).collect();
        seasons.sort_unstable();
        seasons.dedup();
        for season in seasons {
            let in_season: Vec<&BareEpisode> = episodes
                .iter()
                .filter(|e| e.season_number == season)
                .collect();
            match tmdb.season_episodes(show.tmdb_id, season).await {
                Ok(details) => {
                    for ep in in_season {
                        let found = details
                            .iter()
                            .find(|d| d.episode_number == ep.episode_number);
                        fill(pool, &ep.id, found, &mut counts).await?;
                    }
                }
                Err(err) => {
                    warn!(series = %show.id, season, error = %err, "season lookup failed");
                    counts.failed += in_season.len() as u64;
                }
            }
            tokio::time::sleep(PACE).await;
        }
    }
    Ok(counts)
}
