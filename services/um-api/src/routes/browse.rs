//! `/api/tmdb/browse` and `/api/tmdb/genres/{type}` — what the reference's browse page computed
//! on its server: TMDB search, trending or discover, fetched as enough TMDB pages to fill the
//! chosen page size, movies and shows interleaved when both are shown, sorted and filtered, and
//! narrowed by the viewer's watch state.
//!
//! Not reference routes: the reference's browse page called TMDB and the database itself. The
//! results are TMDB's; the library and request marks are added by the page from
//! `/api/media/by-tmdb` and `/api/requests`, as the search page does.

use std::collections::HashMap;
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
        list.sort_by_key(|x| x.title.to_lowercase());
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

/// TMDB pages `start .. start + n`, concurrently.
///
/// The first page carries the totals, so without it there is nothing to show and its failure is
/// the whole call's. A later one that fails is an empty page, as in the reference.
async fn pages<F, Fut>(
    start: i64,
    n: i64,
    fetch: F,
) -> um_clients::tmdb::Result<Vec<Option<SearchPage>>>
where
    F: Fn(i64) -> Fut,
    Fut: std::future::Future<Output = um_clients::tmdb::Result<SearchPage>>,
{
    let mut got = futures::future::join_all((0..n).map(|i| fetch(start + i)))
        .await
        .into_iter();
    let first = got.next().transpose()?;
    Ok(std::iter::once(first).chain(got.map(Result::ok)).collect())
}

async fn fetch(
    tmdb: &TmdbClient,
    q: &BrowseQuery,
) -> um_clients::tmdb::Result<(Vec<SearchResult>, i64, i64)> {
    let count = number(q.count.as_deref())
        .filter(|c| [10, 15, 20, 25, 50, 75, 100].contains(c))
        .unwrap_or(20);
    let page = number(q.page.as_deref()).unwrap_or(1).max(1);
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
    let needed = (count + TMDB_PAGE - 1) / TMDB_PAGE;
    let start = (page - 1) * needed + 1;
    let browse_pages = |tmdb_pages: i64| (tmdb_pages + needed - 1).div_euclid(needed).max(1);

    if let Some(text) = query {
        let search_kind = match kind {
            "movie" => SearchKind::Movie,
            "tv" => SearchKind::Tv,
            _ => SearchKind::All,
        };
        let got = pages(start, needed, |p| tmdb.search(text, search_kind, p)).await?;
        let total_pages = got
            .first()
            .and_then(|r| r.as_ref())
            .map_or(1, |r| r.total_pages);
        let total = got
            .first()
            .and_then(|r| r.as_ref())
            .map_or(0, |r| r.total_results);
        let mut results: Vec<SearchResult> =
            got.into_iter().flatten().flat_map(|r| r.results).collect();
        if let Some(y) = year {
            results.retain(|r| r.year == Some(y));
        }
        if let Some(m) = min_rating {
            results.retain(|r| r.rating.unwrap_or(0.0) >= m as f64);
        }
        sort_results(&mut results, sort, dir == "asc");
        results.truncate(count as usize);
        return Ok((results, browse_pages(total_pages), total));
    }

    if kind == "all" {
        let filtered =
            sort != "popularity" || dir != "desc" || year.is_some() || min_rating.is_some();
        if !filtered {
            let got = pages(start, needed, |p| {
                tmdb.trending(TrendingCategory::Trending, p)
            })
            .await?;
            let total_pages = got
                .first()
                .and_then(|r| r.as_ref())
                .map_or(1, |r| r.total_pages);
            let total = got
                .first()
                .and_then(|r| r.as_ref())
                .map_or(0, |r| r.total_results);
            let mut results: Vec<SearchResult> =
                got.into_iter().flatten().flat_map(|r| r.results).collect();
            results.truncate(count as usize);
            return Ok((results, browse_pages(total_pages), total));
        }
        let (movies, shows) = futures::join!(
            pages(start, needed, |p| {
                tmdb.discover(false, None, sort, dir, year, min_rating, p)
            }),
            pages(start, needed, |p| {
                tmdb.discover(true, None, sort, dir, year, min_rating, p)
            })
        );
        // Either half is worth showing without the other, as in the reference.
        let (movies, shows) = match (movies, shows) {
            (Err(err), Err(_)) => return Err(err),
            (movies, shows) => (movies.unwrap_or_default(), shows.unwrap_or_default()),
        };
        let first = |l: &Vec<Option<SearchPage>>| {
            l.first()
                .and_then(|r| r.as_ref())
                .map(|r| (r.total_pages, r.total_results))
                .unwrap_or((1, 0))
        };
        let ((mp, mt), (tp, tt)) = (first(&movies), first(&shows));
        let mut results = Vec::new();
        let (mut movies, mut shows) = (movies.into_iter(), shows.into_iter());
        for _ in 0..needed {
            results.extend(interleave(
                movies
                    .next()
                    .flatten()
                    .map(|r| r.results)
                    .unwrap_or_default(),
                shows
                    .next()
                    .flatten()
                    .map(|r| r.results)
                    .unwrap_or_default(),
            ));
        }
        results.truncate(count as usize);
        return Ok((results, browse_pages(mp.max(tp)), mt + tt));
    }

    let tv = kind == "tv";
    let got = pages(start, needed, |p| {
        tmdb.discover(tv, genre, sort, dir, year, min_rating, p)
    })
    .await?;
    let total_pages = got
        .first()
        .and_then(|r| r.as_ref())
        .map_or(1, |r| r.total_pages);
    let total = got
        .first()
        .and_then(|r| r.as_ref())
        .map_or(0, |r| r.total_results);
    let mut results: Vec<SearchResult> =
        got.into_iter().flatten().flat_map(|r| r.results).collect();
    results.truncate(count as usize);
    Ok((results, browse_pages(total_pages), total))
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
        let states: HashMap<i64, (i64, i64)> = rows
            .into_iter()
            .map(|(t, played, pos)| (t, (played, pos)))
            .collect();
        results.retain(|r| match states.get(&r.tmdb_id) {
            // Not in the library at all counts as unwatched, as in the reference.
            None => watched == "unwatched",
            Some(&(played, pos)) => {
                let done = played == 1;
                let partway = pos > 0 && played == 0;
                match watched {
                    "watched" => done,
                    "in-progress" => partway,
                    "unwatched" => !done && !partway,
                    _ => true,
                }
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
        .and_then(|rows| rows.into_iter().next().map(|(_, id)| id));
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
