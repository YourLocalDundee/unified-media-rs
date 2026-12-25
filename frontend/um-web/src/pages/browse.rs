//! `/browse` (TMDB discover, trending and search with filters), `/browse/:id` (a library title,
//! with request options) and `/browse/discover/:type/:id` (a TMDB title: cast, and a show's arcs
//! or seasons with the admin grab controls).

use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::{use_params_map, use_query_map};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::{self, ApiError};
use crate::auth::use_auth;
use crate::discover::{annotate, own_requests, DiscoverItem, DiscoverResults, TmdbResult};
use crate::grab::{n, s};
use crate::icons;
use crate::models::{MediaItem, Request};
use crate::pages::library::thousands;
use crate::request::RequestOptions;
use crate::season::{ArcCard, SeasonCard};
use crate::ui::{enc, load_failed, LoadError, Loading};

const SORTS: [(&str, &str); 5] = [
    ("popularity", "Popularity"),
    ("rating", "Rating"),
    ("date", "Release Year"),
    ("title", "Title"),
    ("votes", "Vote Count"),
];
const COUNTS: [i64; 7] = [10, 15, 20, 25, 50, 75, 100];
const WATCHED: [(&str, &str); 4] = [
    ("any", "Any status"),
    ("unwatched", "Unwatched"),
    ("in-progress", "In progress"),
    ("watched", "Watched"),
];

fn default_dir(sort: &str) -> &'static str {
    if sort == "title" {
        "asc"
    } else {
        "desc"
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Filters {
    query: Option<String>,
    page: i64,
    item_type: String,
    sort: String,
    dir: String,
    year: Option<i64>,
    min_rating: Option<i64>,
    genre: Option<i64>,
    count: i64,
    watched: String,
}

impl Filters {
    fn discover_type(&self) -> &'static str {
        match self.item_type.as_str() {
            "movies" => "movie",
            "shows" => "tv",
            _ => "all",
        }
    }

    /// The reference's `buildQuery`: only the settings that differ from the defaults.
    fn href(&self, change: impl FnOnce(&mut Filters)) -> String {
        let mut f = self.clone();
        change(&mut f);
        let mut p = vec![format!("type={}", f.item_type)];
        if let Some(q) = &f.query {
            p.push(format!("q={}", enc(q)));
        }
        if f.sort != "popularity" {
            p.push(format!("sort={}", f.sort));
        }
        if f.dir != default_dir(&f.sort) {
            p.push(format!("dir={}", f.dir));
        }
        if let Some(y) = f.year {
            p.push(format!("year={y}"));
        }
        if let Some(r) = f.min_rating {
            p.push(format!("minRating={r}"));
        }
        if f.count != 20 {
            p.push(format!("count={}", f.count));
        }
        if f.watched != "any" {
            p.push(format!("watched={}", f.watched));
        }
        if let Some(g) = f.genre {
            p.push(format!("genre={g}"));
        }
        if f.page > 1 {
            p.push(format!("page={}", f.page));
        }
        format!("/browse?{}", p.join("&"))
    }

    fn filtered(&self) -> bool {
        self.query.is_some()
            || self.year.is_some()
            || self.min_rating.is_some()
            || self.sort != "popularity"
            || self.dir != default_dir(&self.sort)
            || self.genre.is_some()
            || self.watched != "any"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BrowseData {
    items: Vec<DiscoverItem>,
    total_pages: i64,
    total_results: i64,
}

/// "1,204 results for “x”", over a search's results.
fn result_count(total: i64, query: &str) -> String {
    let plural = if total == 1 { "" } else { "s" };
    format!("{} result{plural} for “{query}”", thousands(total))
}

/// What a title's page shows when it could not be read: a missing title is the 404 page (`None`),
/// anything else is a failure to say so.
fn detail_failure(err: &ApiError) -> Option<String> {
    (err.status != 404).then(|| load_failed("this title", err))
}

const SELECT: &str = "rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none focus:ring-2 focus:ring-white/20 cursor-pointer";

#[component]
pub fn Browse() -> impl IntoView {
    let query = use_query_map();
    let auth = use_auth();
    let f = Memo::new(move |_| {
        query.with(|p| {
            let num = |k: &str| p.get(k).and_then(|v| v.trim().parse::<i64>().ok());
            let item_type = p
                .get("type")
                .filter(|t| ["movies", "shows", "discover"].contains(&t.as_str()))
                .unwrap_or_else(|| "discover".into());
            let raw_sort = p.get("sort").unwrap_or_else(|| "popularity".into());
            let (sort, legacy) = match raw_sort.as_str() {
                "newest" => ("date".to_owned(), Some("desc")),
                "oldest" => ("date".to_owned(), Some("asc")),
                other if SORTS.iter().any(|(k, _)| *k == other) => (other.to_owned(), None),
                _ => ("popularity".to_owned(), None),
            };
            let dir = legacy
                .map(str::to_owned)
                .or_else(|| p.get("dir").filter(|d| d == "asc" || d == "desc"))
                .unwrap_or_else(|| default_dir(&sort).to_owned());
            let mut f = Filters {
                query: p
                    .get("q")
                    .map(|q| q.trim().to_owned())
                    .filter(|q| !q.is_empty()),
                page: num("page").unwrap_or(1).max(1),
                item_type,
                sort,
                dir,
                year: num("year"),
                min_rating: num("minRating").filter(|r| *r > 0),
                genre: num("genre").filter(|g| *g != 0),
                count: num("count").filter(|c| COUNTS.contains(c)).unwrap_or(20),
                watched: p
                    .get("watched")
                    .filter(|w| WATCHED.iter().any(|(k, _)| k == w))
                    .unwrap_or_else(|| "any".into()),
            };
            if f.discover_type() == "all" || f.query.is_some() {
                f.genre = None;
            }
            f
        })
    });
    let data = Resource::new(
        move || f.get(),
        move |f| async move {
            let mut url = format!(
                "/api/tmdb/browse?type={}&sort={}&dir={}&page={}&count={}&watched={}",
                f.discover_type(),
                f.sort,
                f.dir,
                f.page,
                f.count,
                f.watched
            );
            if let Some(q) = &f.query {
                url.push_str(&format!("&q={}", enc(q)));
            }
            if let Some(y) = f.year {
                url.push_str(&format!("&year={y}"));
            }
            if let Some(r) = f.min_rating {
                url.push_str(&format!("&minRating={r}"));
            }
            if let Some(g) = f.genre {
                url.push_str(&format!("&genre={g}"));
            }
            // A failed call is an error to show, not an empty list.
            let page: Value = api::get(url).await?;
            let results: Vec<TmdbResult> =
                serde_json::from_value(page["results"].clone()).unwrap_or_default();
            Ok::<_, ApiError>(BrowseData {
                items: annotate(results, auth).await,
                total_pages: page["totalPages"].as_i64().unwrap_or(1),
                total_results: page["totalResults"].as_i64().unwrap_or(0),
            })
        },
    );
    let genres = Resource::new(
        move || {
            let f = f.get();
            (f.discover_type(), f.query.is_some())
        },
        |(kind, searching)| async move {
            if kind == "all" || searching {
                return Vec::new();
            }
            api::get::<Vec<Value>>(format!("/api/tmdb/genres/{kind}"))
                .await
                .unwrap_or_default()
        },
    );
    let this_year = crate::ui::date(crate::ui::now_ms())
        .rsplit(' ')
        .next()
        .and_then(|y| y.parse::<i64>().ok())
        .unwrap_or(2026);

    view! {
        <Title text="Browse — Unified Media" />
        <div class="min-h-screen bg-background text-foreground">
            <div class="mx-auto max-w-screen-2xl px-4 py-8 sm:px-6 lg:px-8">
                <div class="mb-8 flex flex-col gap-4">
                    <div class="flex items-center justify-between">
                        <h1 class="text-3xl font-bold tracking-tight">"Browse"</h1>
                        <RescanButton />
                    </div>
                    {move || {
                        let f = f.get();
                        let placeholder = match f.discover_type() { "movie" => "Search movies…", "tv" => "Search TV shows…", _ => "Search TMDB…" };
                        let desc = f.dir == "desc";
                        view! {
                            <form method="GET" action="/browse" class="flex flex-wrap items-center gap-2">
                                <input type="search" name="q" value=f.query.clone().unwrap_or_default() placeholder=placeholder class="min-w-0 flex-1 rounded-lg bg-zinc-800 px-4 py-2 text-sm text-white light:text-foreground placeholder-zinc-500 outline-none focus:ring-2 focus:ring-white/20" />
                                <div class="flex items-center gap-1">
                                    <select name="sort" class=SELECT title="Sort by">
                                        {SORTS.iter().map(|(v, l)| view! { <option value=*v selected=f.sort == *v>{*l}</option> }).collect_view()}
                                    </select>
                                    <input type="hidden" name="dir" value=f.dir.clone() />
                                    <button
                                        type="button"
                                        title=if desc { "Descending — click for ascending" } else { "Ascending — click for descending" }
                                        class="flex items-center justify-center rounded-lg bg-zinc-800 px-2 py-2 text-white light:text-foreground hover:bg-zinc-700 focus:outline-none focus:ring-2 focus:ring-white/20"
                                        on:click=move |ev| crate::browser::flip_dir_and_submit(&ev)
                                    >
                                        <svg class="h-4 w-4" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                                            <path d=if desc { "M8 12L3 6h10z" } else { "M8 4l5 6H3z" } />
                                        </svg>
                                    </button>
                                </div>
                                <select name="year" class=SELECT title="Year">
                                    <option value="" selected=f.year.is_none()>"All years"</option>
                                    {(1950..=this_year).rev().map(|y| view! { <option value=y selected=f.year == Some(y)>{y}</option> }).collect_view()}
                                </select>
                                <select name="minRating" class=SELECT title="Minimum rating">
                                    <option value="" selected=f.min_rating.is_none()>"Any rating"</option>
                                    {[5, 6, 7, 8, 9].into_iter().map(|r| view! { <option value=r selected=f.min_rating == Some(r)>{format!("{r}+ ★")}</option> }).collect_view()}
                                </select>
                                <select name="watched" class=SELECT title="Watch status">
                                    {WATCHED.iter().map(|(v, l)| view! { <option value=*v selected=f.watched == *v>{*l}</option> }).collect_view()}
                                </select>
                                <select name="count" class=SELECT title="Results per page">
                                    {COUNTS.iter().map(|c| view! { <option value=*c selected=f.count == *c>{format!("{c} / page")}</option> }).collect_view()}
                                </select>
                                <input type="hidden" name="type" value=f.item_type.clone() />
                                {f.genre.map(|g| view! { <input type="hidden" name="genre" value=g /> })}
                                <button type="submit" class="rounded-lg bg-white px-4 py-2 text-sm font-medium text-black light:bg-zinc-100 light:text-white hover:bg-zinc-200 light:hover:bg-zinc-200">"Apply"</button>
                                {f.filtered().then(|| view! { <a href=format!("/browse?type={}", f.item_type) class="rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700">"Clear"</a> })}
                            </form>
                            <div class="flex gap-1">
                                {[("discover", "✦ Browse"), ("movies", "Movies"), ("shows", "TV Shows")].into_iter().map(|(v, label)| {
                                    let href = f.href(|x| { x.item_type = v.into(); x.genre = None; x.page = 1; });
                                    view! {
                                        <a href=href class=format!("rounded-lg px-4 py-2 text-sm font-medium transition-colors {}", if f.item_type == v { "bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400" } else { "bg-zinc-800 text-zinc-300 hover:bg-zinc-700 hover:text-white light:hover:text-foreground" })>{label}</a>
                                    }
                                }).collect_view()}
                            </div>
                        }
                    }}
                </div>
                <Suspense fallback=skeleton>
                    {move || data.get().map(|d| {
                        let d = match d {
                            Ok(d) => d,
                            Err(e) => return view! { <LoadError message=load_failed("titles", &e) on_retry=Callback::new(move |_| data.refetch()) /> }.into_any(),
                        };
                        let f = f.get();
                        let fg = f.clone();
                        let chip = |active: bool| format!("rounded-full px-3 py-1 text-xs font-medium transition-colors {}", if active { "bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400" } else { "bg-zinc-800 text-zinc-300 hover:bg-zinc-700 hover:text-white light:hover:text-foreground" });
                        view! {
                            <div class="flex flex-col gap-6">
                                {move || genres.get().filter(|g| !g.is_empty()).map(|list| {
                                    let f = fg.clone();
                                    view! {
                                        <div class="flex flex-wrap gap-1.5">
                                            <a href=f.href(|x| { x.genre = None; x.page = 1; }) class=chip(f.genre.is_none())>"All"</a>
                                            {list.into_iter().map(|g| {
                                                let id = n(&g, "id") as i64;
                                                view! { <a href=f.href(|x| { x.genre = Some(id); x.page = 1; }) class=chip(f.genre == Some(id))>{s(&g, "name")}</a> }
                                            }).collect_view()}
                                        </div>
                                    }
                                })}
                                {f.query.clone().filter(|_| !d.items.is_empty()).map(|q| view! {
                                    <p class="text-sm text-muted-foreground">
                                        {result_count(d.total_results, &q)}
                                        {(f.year.is_some() || f.min_rating.is_some() || f.sort != "popularity").then_some(" (sort/filters applied to this page)")}
                                    </p>
                                })}
                                <DiscoverResults items=d.items query=f.query.clone().unwrap_or_default() />
                                {(d.total_pages > 1).then(|| view! {
                                    <nav class="flex items-center justify-center gap-3">
                                        {(f.page > 1).then(|| view! { <a href=f.href(|x| x.page -= 1) class="rounded bg-zinc-800 px-4 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700">"Prev"</a> })}
                                        <span class="text-sm text-muted-foreground">{format!("Page {} of {}", f.page, d.total_pages)}</span>
                                        {(f.page < d.total_pages).then(|| view! { <a href=f.href(|x| x.page += 1) class="rounded bg-zinc-800 px-4 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700">"Next"</a> })}
                                    </nav>
                                })}
                            </div>
                        }
                            .into_any()
                    })}
                </Suspense>
            </div>
        </div>
    }
}

fn skeleton() -> impl IntoView {
    view! {
        <div class="flex flex-col gap-6">
            <div class="h-4 w-32 animate-pulse rounded bg-zinc-800"></div>
            <div class="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 gap-4">
                {(0..18).map(|_| view! {
                    <div class="flex flex-col gap-2">
                        <div class="aspect-[2/3] animate-pulse rounded-lg bg-zinc-800"></div>
                        <div class="h-3 w-3/4 animate-pulse rounded bg-zinc-800"></div>
                        <div class="h-3 w-1/2 animate-pulse rounded bg-zinc-800"></div>
                    </div>
                }).collect_view()}
            </div>
        </div>
    }
}

/// The admin "Rescan Library" button: queues the scan and follows the job.
#[component]
fn RescanButton() -> impl IntoView {
    let auth = use_auth();
    let state = RwSignal::new("idle");
    let text = RwSignal::new(None::<String>);
    let settle = move |st: &'static str, t: &str| {
        state.set(st);
        text.set(Some(t.to_owned()));
        crate::browser::after(3000, move || {
            state.set("idle");
            text.set(None);
        });
    };
    let scan = move || {
        if state.get_untracked() == "scanning" {
            return;
        }
        state.set("scanning");
        text.set(None);
        leptos::task::spawn_local(async move {
            let Ok(started) = api::write::<Value>(api::Method::Post, "/api/media/scan", None).await
            else {
                settle("error", "Scan failed");
                return;
            };
            let job = s(&started, "jobId");
            for _ in 0..300 {
                crate::browser::sleep(1000).await;
                let Ok(status) = api::get::<Value>(format!("/api/jobs/{job}")).await else {
                    break;
                };
                match status["status"].as_str() {
                    Some("done") => {
                        let found = status["result"]["scanned"].as_i64().unwrap_or(0);
                        let msg = if found > 0 {
                            format!(
                                "Scan complete — {found} new item{}",
                                if found == 1 { "" } else { "s" }
                            )
                        } else {
                            "Scan complete — no new items".into()
                        };
                        settle("done", &msg);
                        return;
                    }
                    Some("failed") => break,
                    _ => {}
                }
            }
            settle("error", "Scan failed");
        });
    };
    view! {
        <Suspense fallback=|| ()>
            {move || auth.is_admin().then(|| view! {
                <div class="flex flex-col items-end gap-1">
                    <button
                        on:click=move |_| scan()
                        disabled=move || state.get() == "scanning"
                        class=move || format!("flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition-colors disabled:cursor-not-allowed {}", match state.get() {
                            "done" => "border-green-600 bg-green-950 text-green-400",
                            "error" => "border-red-600 bg-red-950 text-red-400",
                            _ => "border-zinc-700 bg-transparent text-muted-foreground hover:border-zinc-500 hover:text-foreground",
                        })
                        title="Rescan media library"
                    >
                        <span class=move || if state.get() == "scanning" { "animate-spin" } else { "" }>{icons::refresh_cw("h-3.5 w-3.5 flex-shrink-0")}</span>
                        {move || match state.get() { "done" => "✓ Done", "error" => "Scan failed", "scanning" => "Scanning…", _ => "Rescan Library" }}
                    </button>
                    {move || text.get().filter(|_| state.get() != "idle").map(|t| view! { <p class="text-[11px] text-zinc-500">{t}</p> })}
                </div>
            })}
        </Suspense>
    }
}

#[component]
pub fn BrowseDetail() -> impl IntoView {
    view! { <crate::pages::library::ItemDetail browse=true /> }
}

/// The request control on a library title's browse page, with the viewer's request for it.
#[component]
pub fn LibraryRequest(item: MediaItem) -> impl IntoView {
    let media_type = if item.kind == "movie" { "movie" } else { "tv" };
    let tmdb_id = item.tmdb_id.unwrap_or(0);
    let auth = use_auth();
    let existing = Resource::new(
        || (),
        move |_| async move {
            own_requests(auth)
                .await
                .into_iter()
                .find(|r| r.tmdb_id == tmdb_id && r.media_type == media_type)
        },
    );
    let item = StoredValue::new(item);
    view! {
        <Suspense fallback=|| ()>
            {move || existing.get().map(|req| {
                let it = item.get_value();
                match req {
                    Some(r) => view! { <RequestOptions tmdb_id=tmdb_id media_type=media_type title=it.title year=it.year poster_path=it.poster_path overview=it.overview existing_status=r.status existing_type=r.request_type.unwrap_or_default() /> }.into_any(),
                    None => view! { <RequestOptions tmdb_id=tmdb_id media_type=media_type title=it.title year=it.year poster_path=it.poster_path overview=it.overview /> }.into_any(),
                }
            })}
        </Suspense>
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoverPage {
    page: Value,
    request: Option<Request>,
}

#[component]
pub fn Discover() -> impl IntoView {
    let params = use_params_map();
    let auth = use_auth();
    let key = move || {
        params.with(|p| {
            (
                p.get("media_type").unwrap_or_default(),
                p.get("tmdb_id").and_then(|i| i.parse::<i64>().ok()),
            )
        })
    };
    let data = Resource::new(key, move |(kind, id)| async move {
        let missing = ApiError {
            status: 404,
            message: String::new(),
        };
        let id = id.ok_or(missing.clone())?;
        if kind != "movie" && kind != "tv" {
            return Err(missing);
        }
        let page: Value = api::get(format!("/api/tmdb/{kind}/{id}/page")).await?;
        let request = own_requests(auth)
            .await
            .into_iter()
            .find(|r| r.tmdb_id == id && r.media_type == kind);
        Ok(DiscoverPage { page, request })
    });
    view! {
        <Suspense fallback=|| view! { <Loading /> }>
            {move || data.get().map(|d| match d {
                Err(e) => match detail_failure(&e) {
                    None => view! { <crate::pages::NotFound /> }.into_any(),
                    Some(message) => view! { <LoadError message=message on_retry=Callback::new(move |_| data.refetch()) /> }.into_any(),
                },
                Ok(d) => {
                    let (kind, id) = key();
                    discover_page(kind, id.unwrap_or(0), d, auth).into_any()
                }
            })}
        </Suspense>
    }
}

fn star_rating(rating: Option<f64>) -> impl IntoView {
    rating.filter(|r| *r > 0.0).map(|r| view! {
        <span class="flex items-center gap-1 text-yellow-400 light:text-yellow-700">
            <svg class="h-4 w-4 fill-current" viewBox="0 0 20 20">
                <path d="M9.049 2.927c.3-.921 1.603-.921 1.902 0l1.07 3.292a1 1 0 00.95.69h3.462c.969 0 1.371 1.24.588 1.81l-2.8 2.034a1 1 0 00-.364 1.118l1.07 3.292c.3.921-.755 1.688-1.54 1.118l-2.8-2.034a1 1 0 00-1.175 0l-2.8 2.034c-.784.57-1.838-.197-1.539-1.118l1.07-3.292a1 1 0 00-.364-1.118L2.98 8.72c-.783-.57-.38-1.81.588-1.81h3.461a1 1 0 00.951-.69l1.07-3.292z" />
            </svg>
            <span class="text-sm font-medium">{format!("{r:.1}")}</span>
            <span class="text-xs text-zinc-500">"/ 10"</span>
        </span>
    })
}

fn discover_page(
    kind: String,
    tmdb_id: i64,
    d: DiscoverPage,
    auth: crate::auth::Auth,
) -> impl IntoView {
    let detail = d.page["detail"].clone();
    let arcs = d.page["arcs"].as_array().cloned().unwrap_or_default();
    let mode = d.page["displayMode"].as_str().map(str::to_owned);
    let library_id = d.page["libraryId"].as_str().map(str::to_owned);
    let is_movie = kind == "movie";
    let title = s(&detail, "title");
    let year = detail["date"]
        .as_str()
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse::<i64>().ok());
    let poster = detail["posterPath"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(|p| format!("https://image.tmdb.org/t/p/w342{p}"));
    let backdrop = detail["backdropPath"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(|p| format!("https://image.tmdb.org/t/p/w1280{p}"));
    let poster_path = detail["posterPath"].as_str().map(str::to_owned);
    let overview = detail["overview"].as_str().map(str::to_owned);
    let pill = "rounded-full bg-zinc-800 px-3 py-0.5 text-xs font-medium text-zinc-300";
    let seasons = detail["seasons"].as_array().cloned().unwrap_or_default();
    let show_arcs = !arcs.is_empty() && mode.as_deref() != Some("seasons");
    let has_arcs = !arcs.is_empty();
    let has_backdrop = backdrop.is_some();
    let t = StoredValue::new(title.clone());
    view! {
        <Title text=format!("{title} — Unified Media") />
        <div class="min-h-screen bg-background text-foreground">
            {backdrop.map(|src| view! {
                <div class="relative h-64 sm:h-80 lg:h-96 w-full overflow-hidden">
                    <img src=src alt=title.clone() class="absolute inset-0 h-full w-full object-cover object-top" />
                    <div class="absolute inset-0 bg-gradient-to-t from-zinc-950 via-zinc-950/60 to-transparent"></div>
                </div>
            })}
            <div class="mx-auto max-w-screen-xl px-4 sm:px-6 lg:px-8">
                <div class=format!("{} pb-2", if has_backdrop { "-mt-8" } else { "pt-8" })>
                    <a href="/browse?type=discover" class="text-sm text-muted-foreground hover:text-foreground transition">"← Back to Discover"</a>
                </div>
                <div class="flex flex-col gap-6 sm:flex-row sm:gap-8 pb-10">
                    {poster.map(|src| view! {
                        <div class="relative w-36 sm:w-48 flex-shrink-0 self-start">
                            <div class="relative aspect-[2/3] w-full overflow-hidden rounded-xl shadow-2xl ring-1 ring-white/10">
                                <img src=src alt=title.clone() class="absolute inset-0 h-full w-full object-cover" />
                            </div>
                        </div>
                    })}
                    <div class="flex flex-1 flex-col gap-4">
                        <div>
                            <h1 class="text-3xl font-bold tracking-tight leading-tight">
                                {title.clone()}
                                {year.map(|y| view! { <span class="ml-2 text-xl font-normal text-muted-foreground">{format!("({y})")}</span> })}
                            </h1>
                            {detail["tagline"].as_str().filter(|tl| !tl.is_empty()).map(|tl| view! { <p class="mt-1 text-base italic text-muted-foreground">{tl.to_owned()}</p> })}
                        </div>
                        <div class="flex flex-wrap items-center gap-2">
                            {star_rating(detail["voteAverage"].as_f64())}
                            <span class=pill>{if is_movie { "Movie" } else { "TV Show" }}</span>
                            {detail["runtime"].as_i64().filter(|r| *r > 0).map(|m| view! { <span class=pill>{if m >= 60 { format!("{}h {}m", m / 60, m % 60) } else { format!("{m}m") }}</span> })}
                            {detail["numberOfSeasons"].as_i64().filter(|c| *c > 0).map(|c| view! { <span class=pill>{format!("{c} Season{}", if c == 1 { "" } else { "s" })}</span> })}
                            {detail["status"].as_str().filter(|st| !st.is_empty()).map(|st| view! { <span class=pill>{st.to_owned()}</span> })}
                            {detail["genres"].as_array().cloned().unwrap_or_default().into_iter().take(4).map(|g| view! { <span class=pill>{s(&g, "name")}</span> }).collect_view()}
                        </div>
                        {overview.clone().map(|o| view! { <p class="text-sm text-foreground/80 leading-relaxed max-w-2xl">{o}</p> })}
                        {{
                            let crew = detail["crew"].as_array().cloned().unwrap_or_default();
                            (!crew.is_empty()).then(|| view! {
                                <div class="flex flex-wrap gap-x-6 gap-y-1">
                                    {crew.into_iter().take(4).map(|c| view! {
                                        <div>
                                            <p class="text-xs text-zinc-500">{s(&c, "job")}</p>
                                            <p class="text-sm font-medium">{s(&c, "name")}</p>
                                        </div>
                                    }).collect_view()}
                                </div>
                            })
                        }}
                        {detail["networks"].as_array().filter(|l| !l.is_empty()).map(|l| view! {
                            <p class="text-xs text-muted-foreground">{l.iter().map(|x| s(x, "name")).collect::<Vec<_>>().join(" · ")}</p>
                        })}
                        <div class="mt-2">
                            {match library_id {
                                Some(id) => view! {
                                    <a href=format!("/browse/{id}") class="inline-flex items-center gap-2 rounded-xl bg-green-600 px-6 py-3 text-sm font-semibold text-white hover:bg-green-500 transition">
                                        <svg class="h-4 w-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="2"><path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7" /></svg>
                                        "In Library — Watch Now"
                                    </a>
                                }
                                    .into_any(),
                                None => match d.request {
                                    Some(r) => view! { <RequestOptions tmdb_id=tmdb_id media_type=kind.clone() title=title.clone() year=year poster_path=poster_path.clone() overview=overview.clone() existing_status=r.status existing_type=r.request_type.unwrap_or_default() /> }.into_any(),
                                    None => view! { <RequestOptions tmdb_id=tmdb_id media_type=kind.clone() title=title.clone() year=year poster_path=poster_path.clone() overview=overview.clone() /> }.into_any(),
                                },
                            }}
                        </div>
                    </div>
                </div>
                {{
                    let cast = detail["cast"].as_array().cloned().unwrap_or_default();
                    (!cast.is_empty()).then(|| view! {
                        <section class="pb-12">
                            <h2 class="mb-4 text-lg font-semibold">"Cast"</h2>
                            <div class="grid grid-cols-4 gap-3 sm:grid-cols-6 md:grid-cols-8 lg:grid-cols-10 xl:grid-cols-12">
                                {cast.into_iter().take(12).map(|c| {
                                    let name = s(&c, "name");
                                    let initial = name.chars().next().map(String::from).unwrap_or_default();
                                    view! {
                                        <div class="flex flex-col overflow-hidden rounded-lg bg-zinc-900 ring-1 ring-white/5">
                                            <div class="relative aspect-[2/3] w-full bg-zinc-800">
                                                {match c["profilePath"].as_str().filter(|p| !p.is_empty()) {
                                                    Some(p) => view! { <img src=format!("https://image.tmdb.org/t/p/w185{p}") alt=name.clone() loading="lazy" class="absolute inset-0 h-full w-full object-cover" /> }.into_any(),
                                                    None => view! { <div class="flex h-full w-full items-center justify-center text-zinc-400 text-2xl font-bold select-none">{initial}</div> }.into_any(),
                                                }}
                                            </div>
                                            <div class="p-2">
                                                <p class="text-xs font-semibold text-white light:text-foreground leading-tight line-clamp-1">{name.clone()}</p>
                                                <p class="text-[10px] text-zinc-400 leading-tight line-clamp-1 mt-0.5">{s(&c, "character")}</p>
                                            </div>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        </section>
                    })
                }}
                <Suspense fallback=|| ()>
                    {move || {
                        let admin = auth.is_admin();
                        if show_arcs {
                            view! {
                                <section class="pb-12">
                                    <div class="flex flex-wrap items-baseline justify-between gap-2 mb-1">
                                        <h2 class="text-lg font-semibold">"Arcs"</h2>
                                        {admin.then(|| view! { <DisplayModeToggle tmdb_id=tmdb_id mode="arcs" /> })}
                                    </div>
                                    <p class="mb-4 text-xs text-zinc-500">"Story arcs from TMDB — each grabs only its own episode range."</p>
                                    <div class="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6">
                                        {arcs.clone().into_iter().map(|a| view! { <ArcCard tmdb_id=tmdb_id title=t.get_value() year=year arc=a is_admin=admin /> }).collect_view()}
                                    </div>
                                </section>
                            }
                                .into_any()
                        } else if !seasons.is_empty() {
                            view! {
                                <section class="pb-12">
                                    <div class="flex flex-wrap items-baseline justify-between gap-2 mb-1">
                                        <h2 class="text-lg font-semibold">"Seasons"</h2>
                                        {(admin && has_arcs).then(|| view! { <DisplayModeToggle tmdb_id=tmdb_id mode="seasons" /> })}
                                    </div>
                                    <div class="mt-3 grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6">
                                        {seasons.clone().into_iter().map(|sn| view! { <SeasonCard tmdb_id=tmdb_id title=t.get_value() year=year season=sn is_admin=admin /> }).collect_view()}
                                    </div>
                                </section>
                            }
                                .into_any()
                        } else {
                            ().into_any()
                        }
                    }}
                </Suspense>
            </div>
        </div>
    }
}

/// The admin's arcs-or-seasons switch for one show; saving reloads the page in the new mode.
#[component]
fn DisplayModeToggle(tmdb_id: i64, mode: &'static str) -> impl IntoView {
    let current = RwSignal::new(mode);
    let saving = RwSignal::new(false);
    let choose = move |next: &'static str| {
        if next == current.get_untracked() || saving.get_untracked() {
            return;
        }
        saving.set(true);
        current.set(next);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                api::Method::Patch,
                format!("/api/media/display-mode/{tmdb_id}"),
                Some(json!({ "mode": next })),
            )
            .await
            {
                Ok(_) => crate::browser::reload_to(""),
                Err(_) => current.set(mode),
            }
            saving.set(false);
        });
    };
    view! {
        <div class="mb-4 flex items-center gap-2">
            <span class="text-[10px] text-zinc-500 uppercase tracking-wider">"Display:"</span>
            <div class="inline-flex rounded-md bg-zinc-900 p-0.5 ring-1 ring-white/5">
                {["arcs", "seasons"].into_iter().map(|m| view! {
                    <button
                        type="button"
                        disabled=move || saving.get()
                        on:click=move |_| choose(m)
                        class=move || format!("rounded px-2.5 py-1 text-xs font-medium capitalize transition-colors disabled:opacity-50 {}", if current.get() == m { "bg-zinc-700 text-white light:text-foreground" } else { "text-zinc-400 hover:text-zinc-200" })
                    >
                        {m}
                    </button>
                }).collect_view()}
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_count_groups_its_digits() {
        assert_eq!(result_count(12_345, "dune"), "12,345 results for “dune”");
        assert_eq!(result_count(1, "dune"), "1 result for “dune”");
    }

    #[test]
    fn only_a_missing_title_is_a_404_page() {
        let err = |status, message: &str| ApiError {
            status,
            message: message.to_owned(),
        };
        assert_eq!(detail_failure(&err(404, "Not found")), None);
        assert_eq!(
            detail_failure(&err(503, "TMDB is not configured")).as_deref(),
            Some("Could not load this title: TMDB is not configured")
        );
        // The transport's wording names the server's own address: not for the page.
        assert_eq!(
            detail_failure(&err(
                0,
                "error sending request for url (http://um-api:8084/x)"
            ))
            .as_deref(),
            Some("Could not load this title.")
        );
    }
}
