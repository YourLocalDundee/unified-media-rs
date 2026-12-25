//! The public library reads: `/api/media/items`, `/api/media/items/{id}`,
//! `/api/media/items/{id}/similar` and `/api/media/filters`.
//!
//! All four are public. That is not an oversight carried over from a draft — since the reference's
//! 2026-08-25 change the browse path is what an anonymous visitor lands on, and gating it would
//! change what the site is. `docs/auth-model.md` has the whole matrix.
//!
//! Playback is not here. `um-media` serves the streaming, HLS and subtitle routes under its own
//! shorter paths, and it owns file access; this module never touches a `file_path` beyond passing
//! the column through.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use um_models::MediaItem;

use crate::routes::params::{clamp_or, js_number, js_parse_int};
use crate::routes::{error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/media/items", get(items))
        .route("/api/media/items/{id}", get(item))
        .route("/api/media/items/{id}/similar", get(similar))
        .route("/api/media/filters", get(filters))
        .route("/api/media/library", get(library_page))
        .route("/api/media/by-tmdb", get(by_tmdb))
        .route("/api/media/items/{id}/page", get(item_page))
}

#[derive(Debug, Default, Deserialize)]
pub struct ItemsQuery {
    q: Option<String>,
    r#type: Option<String>,
    limit: Option<String>,
    offset: Option<String>,
}

/// Search, list-by-type, or recently-added — three queries behind one route.
///
/// The precedence is `q`, then `type`, then neither, and each branch ignores parameters the
/// others use: a search ignores `type` and `offset` entirely, and recently-added ignores `offset`.
/// This is not a consistent three-mode endpoint and porting it as one would change results — a
/// caller sending `q` and `offset=20` gets page one from the reference, and must here too.
async fn items(State(state): State<Arc<AppState>>, Query(query): Query<ItemsQuery>) -> Response {
    let limit = clamp_or(
        js_number(query.limit.as_deref().unwrap_or("50")),
        1,
        200,
        50,
    );

    let query_text = query.q.unwrap_or_default();
    let trimmed = query_text.trim();
    if !trimmed.is_empty() {
        return match um_db::queries::media::search_items(&state.pool, trimmed, limit).await {
            Ok(items) => Json(items).into_response(),
            Err(err) => server_error("searching media items", err),
        };
    }

    let media_type = query.r#type.unwrap_or_default();
    if !media_type.is_empty() {
        // `Number.MAX_SAFE_INTEGER` is the ceiling only because the reference imposes none; the
        // clamp below just keeps a negative offset from reaching SQLite.
        let offset = clamp_or(
            js_number(query.offset.as_deref().unwrap_or("0")),
            0,
            i64::MAX,
            0,
        );
        return match um_db::queries::media::items_by_type(&state.pool, &media_type, limit, offset)
            .await
        {
            Ok(items) => Json(items).into_response(),
            Err(err) => server_error("listing media items by type", err),
        };
    }

    match um_db::queries::media::recently_added(&state.pool, limit).await {
        Ok(items) => Json(items).into_response(),
        Err(err) => server_error("listing recently added media", err),
    }
}

/// One item, or 404.
async fn item(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match um_db::queries::media::item_by_id(&state.pool, &id).await {
        Ok(Some(item)) => Json(item).into_response(),
        Ok(None) => error(axum::http::StatusCode::NOT_FOUND, "Not found"),
        Err(err) => server_error("reading a media item", err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct SimilarQuery {
    limit: Option<String>,
}

/// Items like this one.
///
/// An unknown id is `200 []`, not 404 — the row this hangs off has already been fetched by the
/// page that asks, so a miss here means the library changed underneath, and an empty carousel is
/// the right answer to that.
async fn similar(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<SimilarQuery>,
) -> Response {
    // `parseInt`, not `Number`, so `?limit=10x` is 10 here where it would be the default on
    // `/api/media/items`. Copied from the reference, which uses a different function in each.
    let limit = clamp_or(
        js_parse_int(query.limit.as_deref().unwrap_or("10")),
        1,
        100,
        10,
    );

    match similar_items(&state, &id, limit).await {
        Ok(items) => Json(items).into_response(),
        Err(err) => server_error("reading similar media items", err),
    }
}

/// Same-type items sharing a genre with the subject, padded to `limit` with same-type items.
///
/// A recommendation in the loosest sense: candidates come newest-first, are filtered to those
/// sharing at least one genre, and are topped up from the same type when too few match. Nothing is
/// scored, so an item sharing five genres does not outrank one sharing a single genre. That is the
/// reference's shape and changing it would change what the carousel shows.
///
/// The genre comparison is here rather than in `um-db` because `genres` is a JSON text column and
/// that crate hands JSON columns up as strings without decoding them.
async fn similar_items(
    state: &AppState,
    id: &str,
    limit: i64,
) -> Result<Vec<MediaItem>, um_db::DbError> {
    let Some(subject) = um_db::queries::media::similar_subject(&state.pool, id).await? else {
        return Ok(Vec::new());
    };

    let subject_genres = parse_genres(subject.genres.as_deref());
    if subject_genres.is_empty() {
        // Nothing to match on, so this degrades to "same type, newest first".
        return um_db::queries::media::same_type_by_year(&state.pool, &subject.r#type, id, limit)
            .await;
    }

    // Over-fetch, because the genre filter runs in memory and will discard some of these. The
    // factor of four is the reference's and is not derived from anything.
    let candidates =
        um_db::queries::media::genred_by_year(&state.pool, &subject.r#type, id, limit * 4).await?;

    let mut result: Vec<MediaItem> = candidates
        .into_iter()
        .filter(|row| {
            parse_genres(row.genres.as_deref())
                .iter()
                .any(|genre| subject_genres.contains(genre))
        })
        .take(limit as usize)
        .collect();

    if (result.len() as i64) < limit {
        let seen: HashSet<String> = result.iter().map(|row| row.id.clone()).collect();
        let padding =
            um_db::queries::media::same_type_by_year(&state.pool, &subject.r#type, id, limit * 2)
                .await?;
        for row in padding {
            if seen.contains(&row.id) {
                continue;
            }
            result.push(row);
            if result.len() as i64 >= limit {
                break;
            }
        }
    }

    Ok(result)
}

/// A `genres` column. Malformed or absent is an empty list, never an error — one bad row must not
/// take out the whole carousel.
fn parse_genres(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|text| serde_json::from_str::<Vec<String>>(text).ok())
        .unwrap_or_default()
}

#[derive(Debug, Default, Deserialize)]
pub struct FiltersQuery {
    r#type: Option<String>,
}

#[derive(Debug, Serialize)]
struct Filters {
    genres: Vec<String>,
    years: Vec<i64>,
}

/// The distinct values the library can be filtered by.
///
/// `genres` is **always empty**, which is the reference's behaviour and not a stub. Its
/// `getAvailableFilters` runs a `SELECT DISTINCT genres`, parses every row into a set, and then
/// returns a hard-coded `genres: []` — discarding the set it just built. The running app confirms
/// it: `{"genres":[],"years":[…]}` for every type. Nothing reads the field either; `/library` uses
/// only `years`. Populating it here would be the one difference between the two implementations of
/// this route, for a value no caller looks at.
async fn filters(
    State(state): State<Arc<AppState>>,
    Query(query): Query<FiltersQuery>,
) -> Response {
    // `?type=` scopes to nothing, not to the empty string. The reference picks its query with a
    // truthiness test on the parameter, so `''` takes the unfiltered branch and answers the whole
    // library's years — confirmed against the running app, which returns the same 15 years for
    // `?type=` as for no parameter at all. Dropping the empty string here reproduces that; passing
    // `Some("")` down would filter on `type = ''` and answer nothing.
    let media_type = query.r#type.as_deref().filter(|text| !text.is_empty());
    match um_db::queries::media::available_years(&state.pool, media_type).await {
        Ok(years) => Json(Filters {
            genres: Vec::new(),
            years,
        })
        .into_response(),
        Err(err) => server_error("reading library filters", err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct LibraryQuery {
    r#type: Option<String>,
    sort: Option<String>,
    year: Option<String>,
    limit: Option<String>,
    offset: Option<String>,
}

/// `GET /api/media/library` — the library page's grid: `{ items, total }`.
///
/// Not a reference route: the reference's library page read the database itself. `type` is
/// `movie`, `series` or anything else for both; `sort` is one of the page's six; `year` filters
/// to a release year.
async fn library_page(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LibraryQuery>,
) -> Response {
    let limit = clamp_or(
        js_number(query.limit.as_deref().unwrap_or("25")),
        1,
        200,
        25,
    );
    let offset = clamp_or(
        js_number(query.offset.as_deref().unwrap_or("0")),
        0,
        i64::MAX,
        0,
    );
    let year = query
        .year
        .as_deref()
        .and_then(|y| y.trim().parse::<i64>().ok());
    match um_db::queries::media::library_page(
        &state.pool,
        query.r#type.as_deref().unwrap_or("all"),
        year,
        query.sort.as_deref().unwrap_or("title_asc"),
        limit,
        offset,
    )
    .await
    {
        Ok((items, total)) => {
            Json(serde_json::json!({ "items": items, "total": total })).into_response()
        }
        Err(err) => server_error("listing the library", err),
    }
}

/// `GET /api/media/items/{id}/page` — what the library detail page shows beside the item: its
/// episodes (a series), where the caller is in it, and the episode "Watch Now" opens.
///
/// Not a reference route: the reference's detail page read these from the database itself.
/// Anonymous callers get the page too, with no position and the first episode to watch.
async fn item_page(
    State(state): State<Arc<AppState>>,
    session: um_auth::extract::MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let item = match um_db::queries::media::item_by_id(&state.pool, &id).await {
        Ok(Some(item)) => item,
        Ok(None) => return error(axum::http::StatusCode::NOT_FOUND, "Not found"),
        Err(err) => return server_error("reading a media item", err),
    };
    let user_id = session.user_id().map(str::to_owned);
    let position = match user_id.as_deref() {
        Some(user) => um_db::queries::watch::position_ticks(&state.pool, user, &id)
            .await
            .unwrap_or(0),
        None => 0,
    };
    let (episodes, watch_now) = if item.r#type == "series" {
        let episodes = match um_db::queries::media::episodes_of_series(&state.pool, &id).await {
            Ok(episodes) => episodes,
            Err(err) => return server_error("listing a series' episodes", err),
        };
        let resume =
            um_db::queries::watch::series_resume_episode(&state.pool, user_id.as_deref(), &id)
                .await
                .ok()
                .flatten()
                .or_else(|| {
                    let regular = episodes.iter().find(|e| e.season_number != Some(0));
                    regular.or(episodes.first()).map(|e| e.id.clone())
                });
        (episodes, resume)
    } else {
        let playable = item.file_path.is_some().then(|| item.id.clone());
        (Vec::new(), playable)
    };
    Json(serde_json::json!({
        "item": item,
        "episodes": episodes,
        "positionTicks": position,
        "watchNowId": watch_now,
    }))
    .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct ByTmdbQuery {
    ids: Option<String>,
}

/// `GET /api/media/by-tmdb?ids=movie:603,tv:1399` — `{ "movie:603": "<library id>" }` for the ones
/// in the library. Not a reference route: its search and browse pages read this from the database.
/// TMDB numbers movies and shows separately, so an id sent without its type (`603`) matches
/// either. At most 200 ids; anything that is not one is skipped.
async fn by_tmdb(State(state): State<Arc<AppState>>, Query(query): Query<ByTmdbQuery>) -> Response {
    let text = query.ids.unwrap_or_default();
    let asked: Vec<(&str, Option<bool>, i64)> = text
        .split(',')
        .map(str::trim)
        .filter_map(|asked| {
            let (tv, id) = match asked.split_once(':') {
                Some(("movie", id)) => (Some(false), id),
                Some(("tv", id)) => (Some(true), id),
                Some(_) => return None,
                None => (None, asked),
            };
            Some((asked, tv, id.parse().ok()?))
        })
        .take(200)
        .collect();
    let ids: Vec<i64> = asked.iter().map(|(_, _, id)| *id).collect();
    match um_db::queries::media::ids_by_tmdb(&state.pool, &ids).await {
        Ok(rows) => {
            let map: serde_json::Map<String, serde_json::Value> = asked
                .into_iter()
                .filter_map(|(asked, tv, id)| {
                    let (_, row) = rows
                        .iter()
                        .find(|(key, _)| key.id == id && tv.is_none_or(|tv| tv == key.tv))?;
                    Some((asked.to_owned(), serde_json::Value::String(row.clone())))
                })
                .collect();
            Json(serde_json::Value::Object(map)).into_response()
        }
        Err(err) => server_error("matching TMDB ids to the library", err),
    }
}
