//! `/api/tmdb/browse` and `/api/tmdb/genres/{type}` — what the reference's browse page computed
//! on its server: TMDB search, trending or discover, fetched as enough TMDB pages to fill the
//! chosen page size, movies and shows interleaved when both are shown, sorted and filtered, and
//! narrowed by the viewer's watch state.
//!
//! Not reference routes: the reference's browse page called TMDB and the database itself. The
//! results are TMDB's; the library and request marks are added by the page from
//! `/api/media/by-tmdb` and `/api/requests`, as the search page does.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use um_auth::extract::MaybeSession;
use um_clients::tmdb::{
    SearchKind, SearchPage, SearchResult, TmdbClient, TmdbError, TrendingCategory,
};
use um_db::queries::media::{TmdbKey, WatchMark};

use crate::routes::{error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/tmdb/browse", get(browse))
        .route("/api/tmdb/genres/{kind}", get(genres))
        .route("/api/tmdb/{kind}/{tmdb_id}/page", get(detail_page))
}

#[derive(Debug, Default, Deserialize)]
pub struct BrowseQuery {
    q: Option<String>,
    /// `all`, `movie` or `tv`.
    r#type: Option<String>,
    sort: Option<String>,
    dir: Option<String>,
    year: Option<String>,
    #[serde(rename = "minRating")]
    min_rating: Option<String>,
    genre: Option<String>,
    page: Option<String>,
    count: Option<String>,
    watched: Option<String>,
}

const TMDB_PAGE: i64 = 20;

fn number(text: Option<&str>) -> Option<i64> {
    text.and_then(|t| t.trim().parse().ok())
}

fn interleave(a: Vec<SearchResult>, b: Vec<SearchResult>) -> Vec<SearchResult> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut a, mut b) = (a.into_iter(), b.into_iter());
    loop {
        match (a.next(), b.next()) {
            (None, None) => return out,
            (x, y) => {
                out.extend(x);
                out.extend(y);
            }
        }
    }
}

fn sort_results(list: &mut [SearchResult], sort: &str, asc: bool) {
    let key = |r: &SearchResult| -> f64 {
        match sort {
            "rating" => r.rating.unwrap_or(0.0),
            "date" => r.year.unwrap_or(0) as f64,
            "votes" => r.vote_count.unwrap_or(0) as f64,
            _ => r.popularity.unwrap_or(0.0),
        }
    };
    if sort == "title" {
        list.sort_by_cached_key(|x| um_rank::sort_key(&x.title));
        if !asc {
            list.reverse();
        }
        return;
    }
    list.sort_by(|x, y| {
        let o = key(x)
            .partial_cmp(&key(y))
            .unwrap_or(std::cmp::Ordering::Equal);
        if asc {
            o
        } else {
            o.reverse()
        }
    });
}

/// TMDB did not answer, or answered with an error. The cause goes to the log.
fn tmdb_failed(doing: &str, err: &TmdbError) -> Response {
    tracing::warn!(error = %err, "TMDB failed while {doing}");
    error(axum::http::StatusCode::BAD_GATEWAY, "TMDB did not answer")
}

/// TMDB's own limit: it refuses pages past this one however many it counts.
const LAST_TMDB_PAGE: i64 = 500;

/// How many rows of a list can be paged through.
fn reachable(page: &SearchPage) -> i64 {
    page.total_results
        .min(page.total_pages.min(LAST_TMDB_PAGE) * TMDB_PAGE)
        .max(0)
}

/// The rows of a TMDB list at these positions, from as many of its pages as they fall on, and the
/// list's totals.
///
/// The first page carries the totals, so without it there is nothing to show and its failure is
/// the whole call's. A later one that fails is an empty page, as in the reference.
///
/// A page is cut by each row's place on it rather than counted off as one run, because TMDB's
/// pages can be short: a row belongs to one of our pages and only one either way.
async fn rows<F, Fut>(
    at: Range<i64>,
    fetch: F,
) -> um_clients::tmdb::Result<(Vec<SearchResult>, SearchPage)>
where
    F: Fn(i64) -> Fut,
    Fut: std::future::Future<Output = um_clients::tmdb::Result<SearchPage>>,
{
    let first = (at.start / TMDB_PAGE).min(LAST_TMDB_PAGE - 1);
    let end = ((at.end + TMDB_PAGE - 1) / TMDB_PAGE).clamp(first + 1, LAST_TMDB_PAGE);
    let mut got = futures::future::join_all((first..end).map(|page| fetch(page + 1)))
        .await
        .into_iter();
    let head = got.next().transpose()?.unwrap_or_else(no_rows);
    let totals = SearchPage {
        results: Vec::new(),
        ..head.clone()
    };
    let list = std::iter::once(head)
        .chain(got.map(|page| page.unwrap_or_else(|_| no_rows())))
        .zip(first..)
        .flat_map(|(page, number)| {
            let at = at.clone();
            (number * TMDB_PAGE..)
                .zip(page.results)
                .filter(move |(place, _)| at.contains(place))
                .map(|(_, row)| row)
        })
        .collect();
    Ok((list, totals))
}

fn no_rows() -> SearchPage {
    SearchPage {
        results: Vec::new(),
        total_results: 0,
        total_pages: 0,
        page: 1,
    }
}

/// Where a run of the mixed list falls in the movies and in the shows it is made of: one of each
/// in turn for as long as both last, then what is left of the longer.
fn split(at: Range<i64>, movies: i64, shows: i64) -> (Range<i64>, Range<i64>) {
    let both = 2 * movies.min(shows);
    let places = |longer: bool, first: bool| {
        let before = |n: i64| {
            let alternating = (n.min(both) + i64::from(first)) / 2;
            alternating + if longer { (n - both).max(0) } else { 0 }
        };
        before(at.start)..before(at.end)
    };
    (places(movies >= shows, true), places(shows > movies, false))
}

/// One page of movies and shows mixed. Either half is worth showing without the other, as in the
/// reference.
async fn mixed<M, MF, S, SF>(
    at: Range<i64>,
    movie_page: M,
    show_page: S,
) -> um_clients::tmdb::Result<(Vec<SearchResult>, i64, i64)>
where
    M: Fn(i64) -> MF,
    MF: std::future::Future<Output = um_clients::tmdb::Result<SearchPage>>,
    S: Fn(i64) -> SF,
    SF: std::future::Future<Output = um_clients::tmdb::Result<SearchPage>>,
{
    // The lengths come first: which rows a page takes depends on when the shorter list ends. The
    // client keeps the answers, so a page already read is not asked for twice.
    let (movies, shows) = match futures::join!(movie_page(1), show_page(1)) {
        (Err(err), Err(_)) => return Err(err),
        (movies, shows) => (
            movies.unwrap_or_else(|_| no_rows()),
            shows.unwrap_or_else(|_| no_rows()),
        ),
    };
    let (movie_rows, show_rows) = (reachable(&movies), reachable(&shows));
    let (movies_at, shows_at) = split(at, movie_rows, show_rows);
    let (movie_list, show_list) =
        futures::join!(rows(movies_at, &movie_page), rows(shows_at, &show_page));
    let list = match (movie_list, show_list) {
        (Err(err), Err(_)) => return Err(err),
        (movies, shows) => interleave(
            movies.map(|(list, _)| list).unwrap_or_default(),
            shows.map(|(list, _)| list).unwrap_or_default(),
        ),
    };
    Ok((
        list,
        movie_rows + show_rows,
        movies.total_results + shows.total_results,
    ))
}

async fn fetch(
    tmdb: &TmdbClient,
    q: &BrowseQuery,
) -> um_clients::tmdb::Result<(Vec<SearchResult>, i64, i64)> {
    let count = number(q.count.as_deref())
        .filter(|c| [10, 15, 20, 25, 50, 75, 100].contains(c))
        .unwrap_or(20);
    let page = number(q.page.as_deref())
        .unwrap_or(1)
        .clamp(1, 2 * LAST_TMDB_PAGE * TMDB_PAGE);
    let kind = q.r#type.as_deref().unwrap_or("all");
    let sort = q.sort.as_deref().unwrap_or("popularity");
    let dir = q
        .dir
        .as_deref()
        .unwrap_or(if sort == "title" { "asc" } else { "desc" });
    let year = number(q.year.as_deref());
    let min_rating = number(q.min_rating.as_deref()).filter(|m| *m > 0);
    let query = q.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    let genre = number(q.genre.as_deref()).filter(|_| kind != "all" && query.is_none());
    let at = (page - 1) * count..page * count;
    let browse_pages = |rows: i64| ((rows + count - 1) / count).max(1);
    let one_list = |(list, totals): (Vec<SearchResult>, SearchPage)| {
        (list, browse_pages(reachable(&totals)), totals.total_results)
    };

    if let Some(text) = query {
        let search = |kind| move |p| tmdb.search(text, kind, p);
        let (mut results, total_pages, total) = match kind {
            "movie" => one_list(rows(at, search(SearchKind::Movie)).await?),
            "tv" => one_list(rows(at, search(SearchKind::Tv)).await?),
            _ => {
                let (list, reach, total) =
                    mixed(at, search(SearchKind::Movie), search(SearchKind::Tv)).await?;
                (list, browse_pages(reach), total)
            }
        };
        if let Some(y) = year {
            results.retain(|r| r.year == Some(y));
        }
        if let Some(m) = min_rating {
            results.retain(|r| r.rating.unwrap_or(0.0) >= m as f64);
        }
        sort_results(&mut results, sort, dir == "asc");
        return Ok((results, total_pages, total));
    }

    if kind == "all" {
        let filtered =
            sort != "popularity" || dir != "desc" || year.is_some() || min_rating.is_some();
        if !filtered {
            let trending = |p| tmdb.trending(TrendingCategory::Trending, p);
            return Ok(one_list(rows(at, trending).await?));
        }
        let (list, reach, total) = mixed(
            at,
            |p| tmdb.discover(false, None, sort, dir, year, min_rating, p),
            |p| tmdb.discover(true, None, sort, dir, year, min_rating, p),
        )
        .await?;
        return Ok((list, browse_pages(reach), total));
    }

    let tv = kind == "tv";
    let discover = |p| tmdb.discover(tv, genre, sort, dir, year, min_rating, p);
    Ok(one_list(rows(at, discover).await?))
}

/// `GET /api/tmdb/browse` — `{ results, totalPages, totalResults }`, or 502 when TMDB fails: an
/// empty list would say nothing matched.
async fn browse(
    State(state): State<Arc<AppState>>,
    session: MaybeSession,
    Query(query): Query<BrowseQuery>,
) -> Response {
    let Some(tmdb) = state.tmdb.as_ref() else {
        return error(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "TMDB is not configured",
        );
    };
    let (mut results, total_pages, total_results) = match fetch(tmdb, &query).await {
        Ok(found) => found,
        Err(err) => return tmdb_failed("browsing", &err),
    };
    let watched = query.watched.as_deref().unwrap_or("any");
    if watched != "any" && !results.is_empty() {
        let ids: Vec<i64> = results.iter().map(|r| r.tmdb_id).collect();
        let rows = match um_db::queries::media::watch_by_tmdb(&state.pool, session.user_id(), &ids)
            .await
        {
            Ok(rows) => rows,
            Err(err) => return server_error("reading watch state for browse", err),
        };
        let states: HashMap<TmdbKey, WatchMark> =
            rows.into_iter().map(|mark| (mark.key, mark)).collect();
        results.retain(|r| {
            let key = TmdbKey {
                tv: r.media_type == "tv",
                id: r.tmdb_id,
            };
            match states.get(&key) {
                // Not in the library at all counts as unwatched, as in the reference.
                None => watched == "unwatched",
                Some(mark) => match watched {
                    "watched" => mark.played,
                    "in-progress" => mark.started,
                    "unwatched" => !mark.played && !mark.started,
                    _ => true,
                },
            }
        });
    }
    Json(json!({ "results": results, "totalPages": total_pages, "totalResults": total_results }))
        .into_response()
}

/// `GET /api/tmdb/genres/{movie|tv}` — `[{ id, name }]`, or 502 when TMDB fails.
async fn genres(State(state): State<Arc<AppState>>, Path(kind): Path<String>) -> Response {
    let Some(tmdb) = state.tmdb.as_ref() else {
        return Json(json!([])).into_response();
    };
    let list = match tmdb.genres(kind == "tv").await {
        Ok(list) => list,
        Err(err) => return tmdb_failed("listing genres", &err),
    };
    Json(
        list.into_iter()
            .map(|(id, name)| json!({ "id": id, "name": name }))
            .collect::<Vec<_>>(),
    )
    .into_response()
}

/// `GET /api/tmdb/{movie|tv}/{id}/page` — the TMDB detail page: `{ detail, arcs, displayMode,
/// libraryId }`. A show's arcs are unified media's arc pick (`TmdbClient::arcs`); `displayMode`
/// is the admin's arcs-or-seasons override, `null` when none was set.
async fn detail_page(
    State(state): State<Arc<AppState>>,
    Path((kind, tmdb_id)): Path<(String, String)>,
) -> Response {
    let (Some(tmdb_id), true) = (tmdb_id.parse::<i64>().ok(), kind == "movie" || kind == "tv")
    else {
        return error(axum::http::StatusCode::NOT_FOUND, "Not found");
    };
    let Some(tmdb) = state.tmdb.as_ref() else {
        return error(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "TMDB is not configured",
        );
    };
    let tv = kind == "tv";
    let (detail, arcs) = futures::join!(tmdb.detail_page(tv, tmdb_id), async {
        if tv {
            tmdb.arcs(tmdb_id).await
        } else {
            Vec::new()
        }
    });
    let detail = match detail {
        Ok(detail) => detail,
        Err(TmdbError::Http { status: 404, .. }) => {
            return error(axum::http::StatusCode::NOT_FOUND, "Not found")
        }
        Err(err) => return tmdb_failed("reading a title", &err),
    };
    let library_id = um_db::queries::media::ids_by_tmdb(&state.pool, &[tmdb_id])
        .await
        .ok()
        .and_then(|rows| rows.into_iter().find(|(key, _)| key.tv == tv))
        .map(|(_, id)| id);
    let mode = if tv {
        um_db::queries::media::display_mode(&state.pool, tmdb_id)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    Json(json!({ "detail": detail, "arcs": arcs, "displayMode": mode, "libraryId": library_id }))
        .into_response()
}
