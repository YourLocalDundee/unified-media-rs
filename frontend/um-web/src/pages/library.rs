//! `/library` (the grid, with type tabs, year, sort and page size) and `/library/:id` (one title,
//! its episodes by season, and titles like it).

use leptos::portal::Portal;
use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::{use_params_map, use_query_map};
use serde::Deserialize;

use crate::api;
use crate::auth::use_auth;
use crate::dialog::{close_outside, focus_trap};
use crate::icons;
use crate::media::MediaCard;
use crate::models::MediaItem;
use crate::prefs::use_prefs;
use crate::ui::{button, load_failed, runtime, tmdb_image, LoadError, Loading};

const SORTS: [(&str, &str); 6] = [
    ("title_asc", "Title A–Z"),
    ("title_desc", "Title Z–A"),
    ("year_desc", "Year (Newest)"),
    ("year_asc", "Year (Oldest)"),
    ("added_desc", "Recently Added"),
    ("added_asc", "Oldest Added"),
];
const COUNTS: [i64; 3] = [25, 50, 100];

#[derive(Debug, Clone, PartialEq)]
struct LibraryQuery {
    kind: String,
    sort: String,
    year: Option<i64>,
    page: i64,
    count: i64,
    view: String,
}

impl LibraryQuery {
    fn href(&self, page: i64) -> String {
        let year = self.year.map(|y| format!("&year={y}")).unwrap_or_default();
        format!(
            "?page={page}&type={}&sort={}&count={}&view={}{year}",
            self.kind, self.sort, self.count, self.view
        )
    }
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
struct LibraryPage {
    items: Vec<MediaItem>,
    total: i64,
}

#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
struct Filters {
    #[serde(default)]
    years: Vec<i64>,
}

const SELECT: &str = "rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none focus:ring-2 focus:ring-white/20 cursor-pointer";

#[component]
pub fn Library() -> impl IntoView {
    let query = use_query_map();
    let q = Memo::new(move |_| {
        query.with(|p| {
            let kind = p
                .get("type")
                .filter(|t| ["all", "movies", "shows"].contains(&t.as_str()))
                .unwrap_or_else(|| "all".into());
            let sort = p
                .get("sort")
                .filter(|s| SORTS.iter().any(|(k, _)| k == s))
                .unwrap_or_else(|| "title_asc".into());
            let count = p
                .get("count")
                .and_then(|c| c.parse().ok())
                .filter(|c| COUNTS.contains(c))
                .unwrap_or(25);
            LibraryQuery {
                kind,
                sort,
                year: p
                    .get("year")
                    .and_then(|y| y.parse().ok())
                    .filter(|y| *y != 0),
                page: p
                    .get("page")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1)
                    .max(1),
                count,
                view: if p.get("view").as_deref() == Some("list") {
                    "list".into()
                } else {
                    "grid".into()
                },
            }
        })
    });
    let db_type = move |kind: &str| match kind {
        "movies" => "movie",
        "shows" => "series",
        _ => "all",
    };
    let page = Resource::new(
        move || q.get(),
        move |q| {
            let year = q.year.map(|y| format!("&year={y}")).unwrap_or_default();
            api::get::<LibraryPage>(format!(
                "/api/media/library?type={}&sort={}&limit={}&offset={}{year}",
                db_type(&q.kind),
                q.sort,
                q.count,
                (q.page - 1) * q.count
            ))
        },
    );
    let filters = Resource::new(
        move || q.get().kind,
        move |kind| {
            let scope = match kind.as_str() {
                "movies" => "?type=movie",
                "shows" => "?type=series",
                _ => "",
            };
            api::get::<Filters>(format!("/api/media/filters{scope}"))
        },
    );

    view! {
        <Title text="Library — Unified Media" />
        <div class="min-h-screen bg-background text-foreground">
            <div class="mx-auto max-w-screen-2xl px-4 py-8 sm:px-6 lg:px-8">
                <div class="mb-8 flex flex-col gap-4">
                    <div class="flex items-center justify-between gap-4">
                        <h1 class="text-3xl font-bold tracking-tight">"Library"</h1>
                        {move || {
                            let q = q.get();
                            let grid = q.view == "grid";
                            let toggled = LibraryQuery { view: if grid { "list".into() } else { "grid".into() }, ..q };
                            let year = toggled.year.map(|y| format!("&year={y}")).unwrap_or_default();
                            let href = format!("/library?type={}&sort={}&count={}&view={}{year}", toggled.kind, toggled.sort, toggled.count, toggled.view);
                            view! {
                                <a
                                    href=href
                                    title=if grid { "Switch to list view" } else { "Switch to grid view" }
                                    class="flex items-center gap-1.5 rounded-lg bg-zinc-800 px-3 py-2 text-sm text-zinc-300 hover:bg-zinc-700 hover:text-white light:hover:text-foreground transition-colors"
                                >
                                    <svg class="h-4 w-4" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                                        <path d=if grid { "M1 2h6v6H1V2zm8 0h6v6H9V2zM1 10h6v4H1v-4zm8 0h6v4H9v-4z" } else { "M1 2h14v3H1V2zm0 5h14v3H1V7zm0 5h14v2H1v-2z" } />
                                    </svg>
                                    {if grid { "List" } else { "Grid" }}
                                </a>
                            }
                        }}
                    </div>

                    {move || {
                        let q = q.get();
                        view! {
                            <form method="GET" action="/library" class="flex flex-wrap items-center gap-2">
                                <Suspense fallback=|| ()>
                                    {move || filters.get().and_then(|f| f.ok()).filter(|f| !f.years.is_empty()).map(|f| {
                                        let current = q.year;
                                        view! {
                                            <select name="year" class=SELECT>
                                                <option value="" selected=current.is_none()>"All years"</option>
                                                {f.years.into_iter().map(|y| view! { <option value=y selected=current == Some(y)>{y}</option> }).collect_view()}
                                            </select>
                                        }
                                    })}
                                </Suspense>
                                <select name="sort" class=SELECT>
                                    {SORTS.iter().map(|(value, label)| view! { <option value=*value selected=q.sort == *value>{*label}</option> }).collect_view()}
                                </select>
                                <select name="count" class=SELECT title="Items per page">
                                    {COUNTS.iter().map(|n| view! { <option value=*n selected=q.count == *n>{format!("{n} / page")}</option> }).collect_view()}
                                </select>
                                <input type="hidden" name="type" value=q.kind.clone() />
                                <input type="hidden" name="view" value=q.view.clone() />
                                <button type="submit" class="rounded-lg bg-white px-4 py-2 text-sm font-medium text-black light:bg-zinc-100 light:text-white hover:bg-zinc-200 light:hover:bg-zinc-200">"Apply"</button>
                                {q.year.map(|_| view! {
                                    <a
                                        href=format!("/library?type={}&sort={}&count={}&view={}", q.kind, q.sort, q.count, q.view)
                                        class="rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700"
                                    >
                                        "Clear"
                                    </a>
                                })}
                            </form>
                            <div class="flex gap-1">
                                {[("all", "All"), ("movies", "Movies"), ("shows", "TV Shows")]
                                    .into_iter()
                                    .map(|(value, label)| {
                                        let class = if q.kind == value { "bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400" } else { "bg-zinc-800 text-zinc-300 hover:bg-zinc-700 hover:text-white light:hover:text-foreground" };
                                        view! {
                                            <a
                                                href=format!("/library?type={value}&sort={}&count={}&view={}", q.sort, q.count, q.view)
                                                class=format!("rounded-lg px-4 py-2 text-sm font-medium transition-colors {class}")
                                            >
                                                {label}
                                            </a>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        }
                    }}
                </div>

                <Suspense fallback=grid_skeleton>
                    {move || page.get().map(|result| match result {
                        Err(err) => view! { <LoadError message=load_failed("the library", &err) on_retry=Callback::new(move |_| page.refetch()) /> }.into_any(),
                        Ok(data) => {
                            let q = q.get();
                            let total_pages = ((data.total + q.count - 1) / q.count).max(1);
                            view! {
                                <div class="flex flex-col gap-6">
                                    <p class="text-sm text-muted-foreground">{format!("{} item{}", thousands(data.total), if data.total == 1 { "" } else { "s" })}</p>
                                    {if data.items.is_empty() {
                                        view! { <div class="flex h-40 items-center justify-center text-zinc-500">{nothing_here(data.total, q.kind != "all" || q.year.is_some())}</div> }.into_any()
                                    } else {
                                        view! { <LibraryItems items=data.items list=q.view == "list" /> }.into_any()
                                    }}
                                    {(total_pages > 1 || q.page > total_pages).then(|| pagination(&q, total_pages))}
                                </div>
                            }
                                .into_any()
                        }
                    })}
                </Suspense>
            </div>
        </div>
    }
}

/// Why the grid is empty: a page past the last one, a filter nothing matches, or no library.
fn nothing_here(total: i64, filtered: bool) -> &'static str {
    if total > 0 {
        "There is nothing on this page."
    } else if filtered {
        "Nothing in the library matches."
    } else {
        "Nothing in library yet."
    }
}

pub fn thousands(n: i64) -> String {
    let digits = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn grid_skeleton() -> impl IntoView {
    view! {
        <div class="flex flex-col gap-6">
            <div class="h-4 w-32 animate-pulse rounded bg-zinc-800"></div>
            <div class="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 gap-4">
                {(0..18)
                    .map(|_| view! {
                        <div class="flex flex-col gap-2">
                            <div class="aspect-[2/3] animate-pulse rounded-lg bg-zinc-800"></div>
                            <div class="h-3 w-3/4 animate-pulse rounded bg-zinc-800"></div>
                            <div class="h-3 w-1/2 animate-pulse rounded bg-zinc-800"></div>
                        </div>
                    })
                    .collect_view()}
            </div>
        </div>
    }
}

fn pagination(q: &LibraryQuery, total: i64) -> impl IntoView {
    let current = q.page;
    let pages: Vec<i64> = (1..=total)
        .filter(|p| *p == 1 || *p == total || (*p >= current - 2 && *p <= current + 2))
        .collect();
    let link = "rounded bg-zinc-800 px-3 py-1.5 text-sm text-white light:text-foreground hover:bg-zinc-700";
    view! {
        <nav class="flex items-center justify-center gap-1 flex-wrap" aria-label="Pagination">
            {(current > 1).then(|| view! { <a href=q.href(current - 1) class=link>"Prev"</a> })}
            {pages
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let gap = i > 0 && p - pages[i - 1] > 1;
                    let class = if *p == current { "rounded px-3 py-1.5 text-sm bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400 font-semibold" } else { "rounded px-3 py-1.5 text-sm bg-zinc-800 text-white light:text-foreground hover:bg-zinc-700" };
                    view! {
                        <span class="flex items-center gap-1">
                            {gap.then(|| view! { <span class="px-1 text-zinc-500">"…"</span> })}
                            <a href=q.href(*p) class=class>{*p}</a>
                        </span>
                    }
                })
                .collect_view()}
            {(current < total).then(|| view! { <a href=q.href(current + 1) class=link>"Next"</a> })}
        </nav>
    }
}

/// The reference's `LibraryViewLayout`: a poster grid sized by preference, or a list.
#[component]
fn LibraryItems(items: Vec<MediaItem>, list: bool) -> impl IntoView {
    let prefs = use_prefs();
    let kind = |item: &MediaItem| {
        if item.kind == "movie" {
            "Movie"
        } else {
            "Series"
        }
    };
    let poster = |item: &MediaItem| tmdb_image(item.poster_path.as_deref(), "w300");
    if list {
        return view! {
            <div class="divide-y divide-zinc-800 rounded-lg border border-zinc-800 overflow-hidden">
                {items
                    .into_iter()
                    .map(|item| view! {
                        <a href=format!("/library/{}", item.id) class="flex items-center gap-4 px-4 py-3 hover:bg-zinc-800/50 transition-colors">
                            {match poster(&item) {
                                Some(src) => view! {
                                    <div class="relative h-14 w-10 flex-shrink-0 overflow-hidden rounded">
                                        <img src=src alt="" loading="lazy" class="absolute inset-0 h-full w-full object-cover" />
                                    </div>
                                }
                                    .into_any(),
                                None => view! { <div class="h-14 w-10 flex-shrink-0 rounded bg-zinc-700"></div> }.into_any(),
                            }}
                            <div class="min-w-0 flex-1">
                                <p class="truncate text-sm font-medium text-foreground">{item.title.clone()}</p>
                                <p class="text-xs text-muted-foreground">{format!("{}{}", kind(&item), item.year.map(|y| format!(" · {y}")).unwrap_or_default())}</p>
                            </div>
                        </a>
                    })
                    .collect_view()}
            </div>
        }
            .into_any();
    }
    view! {
        <div class=move || match prefs.display.get().poster_size.as_str() {
            "small" => "grid grid-cols-3 sm:grid-cols-4 md:grid-cols-6 lg:grid-cols-8 xl:grid-cols-10 gap-3",
            "large" => "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-6",
            _ => "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 gap-4",
        }>
            {items
                .into_iter()
                .map(|item| {
                    let image = poster(&item);
                    let label = kind(&item);
                    let year = item.year;
                    view! {
                        <a href=format!("/library/{}", item.id) class="group flex flex-col gap-2">
                            <div class="relative aspect-[2/3] overflow-hidden rounded-lg bg-zinc-800">
                                {match image {
                                    Some(src) => view! {
                                        <img src=src alt=item.title.clone() loading="lazy" class="absolute inset-0 h-full w-full object-cover transition-transform duration-200 group-hover:scale-105" />
                                    }
                                        .into_any(),
                                    None => view! {
                                        <div class="flex h-full items-center justify-center text-zinc-600">
                                            <svg class="h-8 w-8" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M4 4h16v12H4zM2 18h20v2H2z" /></svg>
                                        </div>
                                    }
                                        .into_any(),
                                }}
                                <Show when=move || prefs.display.get().show_type_badge>
                                    <span class="absolute bottom-1.5 left-1.5 rounded bg-black/70 px-1.5 py-0.5 text-[10px] font-medium text-white">{label}</span>
                                </Show>
                            </div>
                            <div>
                                <p class="truncate text-sm font-medium text-foreground leading-tight">{item.title.clone()}</p>
                                {year.map(|y| view! {
                                    <Show when=move || prefs.display.get().show_year>
                                        <p class="text-xs text-muted-foreground">{y}</p>
                                    </Show>
                                })}
                            </div>
                        </a>
                    }
                })
                .collect_view()}
        </div>
    }
        .into_any()
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DetailPage {
    item: MediaItem,
    #[serde(default)]
    episodes: Vec<MediaItem>,
    #[serde(default)]
    position_ticks: i64,
    #[serde(default)]
    watch_now_id: Option<String>,
}

#[component]
pub fn LibraryDetail() -> impl IntoView {
    view! { <ItemDetail browse=false /> }
}

/// One library title. `browse` is the `/browse/:id` variant: request options instead of the
/// admin menu, and similar titles opening their own detail pages.
#[component]
pub fn ItemDetail(browse: bool) -> impl IntoView {
    let params = use_params_map();
    let auth = use_auth();
    let id = move || params.with(|p| p.get("id")).unwrap_or_default();
    let page = Resource::new(id, |id| {
        api::get::<DetailPage>(format!("/api/media/items/{id}/page"))
    });
    let similar = Resource::new(id, |id| {
        api::get::<Vec<MediaItem>>(format!("/api/media/items/{id}/similar?limit=12"))
    });
    view! {
        <Suspense fallback=|| view! { <Loading /> }>
            {move || page.get().map(|result| match result {
                Err(err) if err.status == 404 => view! { <crate::pages::NotFound /> }.into_any(),
                Err(err) => view! { <LoadError message=load_failed("this title", &err) on_retry=Callback::new(move |_| page.refetch()) /> }.into_any(),
                Ok(data) => detail(data, auth, similar, browse).into_any(),
            })}
        </Suspense>
    }
}

fn detail(
    data: DetailPage,
    auth: crate::auth::Auth,
    similar: Resource<Result<Vec<MediaItem>, api::ApiError>>,
    browse: bool,
) -> impl IntoView {
    let item = data.item;
    let poster = tmdb_image(item.poster_path.as_deref(), "w342");
    let backdrop = tmdb_image(item.backdrop_path.as_deref(), "w1280");
    let run = item.runtime_ticks.filter(|t| *t > 0).map(runtime);
    let watch_now = data.watch_now_id.map(|id| format!("/play/{id}"));
    let is_series = item.kind == "series";
    let not_episode = item.kind != "episode";
    let (item_id, item_title) = (item.id.clone(), item.title.clone());
    let request_slot = (browse && item.tmdb_id.is_some() && item.kind != "episode")
        .then(|| view! { <crate::pages::browse::LibraryRequest item=item.clone() /> });
    view! {
        <Title text=format!("{} — Unified Media", item.title) />
        <div class="relative min-h-screen">
            <Suspense fallback=|| ()>
                {move || (!browse && auth.is_admin()).then(|| view! {
                    <div class="absolute right-4 top-4 z-20">
                        <AdminMenu item_id=item_id.clone() title=item_title.clone() />
                    </div>
                })}
            </Suspense>
            {backdrop.map(|src| view! {
                <div class="absolute inset-0 -z-10">
                    <img src=src alt="" class="absolute inset-0 h-full w-full object-cover opacity-20" />
                    <div class="absolute inset-0 bg-gradient-to-t from-background via-background/80 to-transparent"></div>
                </div>
            })}
            <div class="container mx-auto px-6 pt-20 pb-12">
                <div class="flex flex-col gap-6 sm:flex-row sm:gap-8">
                    <div class="flex-shrink-0 w-48 h-72 rounded-lg overflow-hidden bg-zinc-900">
                        {match poster {
                            Some(src) => view! { <img src=src alt=item.title.clone() class="h-full w-full object-cover" /> }.into_any(),
                            None => view! { <div class="flex w-full h-full items-center justify-center text-zinc-500 text-sm px-3 text-center">{item.title.clone()}</div> }.into_any(),
                        }}
                    </div>
                    <div class="flex-1 min-w-0">
                        <h1 class="text-3xl font-bold text-foreground mb-2">{item.title.clone()}</h1>
                        <div class="flex items-center gap-2 text-muted-foreground text-sm mb-4 flex-wrap">
                            {item.year.map(|y| view! { <span>{y}</span> })}
                            {run.map(|r| view! {
                                {item.year.is_some().then(|| view! { <span class="text-zinc-600">"·"</span> })}
                                <span>{r}</span>
                            })}
                        </div>
                        {item.overview.clone().filter(|o| !o.is_empty()).map(|o| view! { <p class="text-foreground/80 leading-relaxed mb-6 max-w-2xl">{o}</p> })}
                        <div class="flex items-center gap-3 flex-wrap">
                            {watch_now.map(|href| view! { <a href=href class=button("default", "md")>"▶ Watch Now"</a> })}
                            {(data.position_ticks > 0).then(|| view! {
                                <span class="text-muted-foreground text-sm">{format!("Continue from {}", runtime(data.position_ticks))}</span>
                            })}
                            {request_slot}
                        </div>
                    </div>
                </div>
                {(is_series && !data.episodes.is_empty()).then(|| view! {
                    <section class="mt-12">
                        <h2 class="text-xl font-semibold text-foreground mb-4">"Episodes"</h2>
                        <SeasonEpisodeList episodes=data.episodes />
                    </section>
                })}
                {not_episode.then(|| view! {
                    <Suspense fallback=|| ()>
                        {move || similar.get().and_then(|r| r.ok()).filter(|s| !s.is_empty()).map(|list| view! {
                            <section class="mt-12">
                                <h2 class="text-xl font-semibold text-foreground mb-4">"More Like This"</h2>
                                <div class="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 gap-4">
                                    {list.into_iter().map(|s| {
                                        let href = if browse || s.kind == "series" { format!("/library/{}", s.id) } else { format!("/play/{}", s.id) };
                                        view! {
                                            <MediaCard
                                                title=s.title.clone()
                                                href=href
                                                year=s.year
                                                image=tmdb_image(s.poster_path.as_deref(), "w300")
                                                kind=if s.kind == "movie" { "Movie" } else { "Series" }
                                                fill_width=true
                                            />
                                        }
                                    }).collect_view()}
                                </div>
                            </section>
                        })}
                    </Suspense>
                })}
            </div>
        </div>
    }
}

/// The reference's `SeasonEpisodeList`: episodes grouped by the season their files are in, the
/// first season open.
#[component]
fn SeasonEpisodeList(episodes: Vec<MediaItem>) -> impl IntoView {
    let mut seasons: Vec<(i64, Vec<MediaItem>)> = Vec::new();
    for ep in episodes {
        let number = ep.season_number.unwrap_or(0);
        match seasons.iter_mut().find(|(n, _)| *n == number) {
            Some((_, list)) => list.push(ep),
            None => seasons.push((number, vec![ep])),
        }
    }
    seasons.sort_by_key(|(n, _)| *n);
    let open = RwSignal::new(seasons.first().map(|(n, _)| vec![*n]).unwrap_or_default());
    seasons
        .into_iter()
        .map(|(number, eps)| {
            let is_open = move || open.with(|o| o.contains(&number));
            let count = eps.len();
            let eps = StoredValue::new(eps);
            view! {
                <div class="mb-4">
                    <button
                        type="button"
                        on:click=move |_| open.update(|o| if let Some(i) = o.iter().position(|n| *n == number) { o.remove(i); } else { o.push(number); })
                        aria-expanded=move || is_open().to_string()
                        class="flex w-full items-center justify-between rounded-lg px-1 py-2 text-left hover:bg-muted/50 transition-colors"
                    >
                        <h3 class="text-lg font-medium text-foreground">
                            {if number == 0 { "Specials".to_owned() } else { format!("Season {number}") }}
                            <span class="ml-2 text-sm text-zinc-500">{format!("({count})")}</span>
                        </h3>
                        {move || if is_open() { icons::chevron_up("h-5 w-5 text-zinc-500").into_any() } else { icons::chevron_down("h-5 w-5 text-zinc-500").into_any() }}
                    </button>
                    <Show when=is_open>
                        <div class="flex flex-col gap-2 mt-1">
                            {eps.get_value().into_iter().map(|ep| view! {
                                <a href=format!("/play/{}", ep.id) class="flex items-center gap-3 rounded-lg bg-zinc-900 hover:bg-zinc-800 px-4 py-3 transition-colors">
                                    <div class="relative h-[68px] w-[120px] flex-shrink-0 overflow-hidden rounded bg-zinc-800">
                                        {match tmdb_image(ep.poster_path.as_deref(), "w300") {
                                            Some(src) => view! { <img src=src alt="" loading="lazy" class="absolute inset-0 h-full w-full object-cover" /> }.into_any(),
                                            None => view! { <div class="flex h-full w-full items-center justify-center text-zinc-600">{icons::clapperboard("h-5 w-5")}</div> }.into_any(),
                                        }}
                                    </div>
                                    <div class="min-w-0 flex flex-col">
                                        <span class="text-white light:text-foreground text-sm font-medium">
                                            {format!("S{:02} E{:02} — {}", ep.season_number.unwrap_or(0), ep.episode_number.unwrap_or(0), ep.episode_title.clone().unwrap_or_else(|| ep.title.clone()))}
                                        </span>
                                        {ep.overview.clone().filter(|o| !o.is_empty()).map(|o| view! { <span class="text-zinc-500 text-xs mt-1 line-clamp-2">{o}</span> })}
                                    </div>
                                </a>
                            }).collect_view()}
                        </div>
                    </Show>
                </div>
            }
        })
        .collect_view()
}

/// The admin gear on a detail page: "Delete from server", behind a confirmation.
#[component]
fn AdminMenu(item_id: String, title: String) -> impl IntoView {
    let menu = RwSignal::new(false);
    let confirm = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let delete = Action::new(move |_: &()| {
        let path = format!("/api/admin/media/{item_id}");
        async move { api::write::<serde_json::Value>(api::Method::Delete, path, None).await }
    });
    let deleting = delete.pending();
    Effect::new(move |_| match delete.value().get() {
        Some(Ok(_)) => crate::browser::reload_to("/library"),
        Some(Err(err)) => error.set(if err.message.is_empty() {
            format!("HTTP {}", err.status)
        } else {
            err.message
        }),
        None => {}
    });
    let close = move || {
        if !deleting.get_untracked() {
            confirm.set(false)
        }
    };
    let title = StoredValue::new(title);
    view! {
        <div class="relative" use:close_outside=Callback::new(move |_| menu.set(false))>
            <button
                type="button"
                on:click=move |_| menu.update(|m| *m = !*m)
                class="flex h-9 w-9 items-center justify-center rounded-full bg-black/50 text-zinc-200 backdrop-blur hover:bg-black/70 hover:text-white transition-colors"
                aria-label="Admin options"
            >
                {icons::settings("h-5 w-5")}
            </button>
            <Show when=move || menu.get()>
                <div class="absolute right-0 mt-1 w-48 overflow-hidden rounded-lg border border-zinc-700 bg-zinc-900 py-1 shadow-xl">
                    <button
                        type="button"
                        on:click=move |_| { menu.set(false); error.set(String::new()); confirm.set(true); }
                        class="flex w-full items-center gap-2 px-3 py-2 text-left text-sm text-red-400 light:text-red-700 hover:bg-zinc-800"
                    >
                        {icons::trash2("h-4 w-4")} " Delete from server"
                    </button>
                </div>
            </Show>
            <Show when=move || confirm.get()>
                <Portal>
                <div class="site-pages fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4" on:click=move |_| close()>
                    <div use:focus_trap=Callback::new(move |_| close()) role="dialog" aria-modal="true" aria-labelledby="library-delete-title" on:click=|ev| ev.stop_propagation() class="w-full max-w-md rounded-xl border border-zinc-700 bg-zinc-900 p-5 shadow-2xl">
                        <div class="mb-3 flex items-start justify-between">
                            <div class="flex items-center gap-2">
                                {icons::alert_triangle("h-5 w-5 text-red-400 light:text-red-700")}
                                <h2 id="library-delete-title" class="text-base font-semibold text-zinc-100">"Delete from server"</h2>
                            </div>
                            <button on:click=move |_| close() class="text-zinc-500 hover:text-zinc-300" aria-label="Close">{icons::x("h-5 w-5")}</button>
                        </div>
                        <p class="text-sm text-zinc-300">
                            "Permanently delete " <span class="font-semibold text-white light:text-foreground">{title.get_value()}</span>
                            "? This removes the file(s) from storage, deletes the matching torrent(s) from the download client, and clears it from the library, monitoring, and request lists. "
                            <span class="text-red-300 light:text-red-700">"This cannot be undone."</span>
                        </p>
                        <Show when=move || !error.get().is_empty()>
                            <p class="mt-3 rounded-md bg-red-900/40 light:bg-red-100 px-3 py-2 text-xs text-red-300 light:text-red-800">{move || error.get()}</p>
                        </Show>
                        <div class="mt-5 flex justify-end gap-2">
                            <button on:click=move |_| close() disabled=move || deleting.get() class="rounded-lg bg-zinc-800 px-4 py-2 text-sm font-medium text-zinc-300 hover:bg-zinc-700 disabled:opacity-60">"Cancel"</button>
                            <button
                                on:click=move |_| { delete.dispatch(()); }
                                disabled=move || deleting.get()
                                class="flex items-center gap-2 rounded-lg bg-red-700 px-4 py-2 text-sm font-medium text-white hover:bg-red-600 disabled:opacity-60"
                            >
                                {move || deleting.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                                {move || if deleting.get() { "Deleting…" } else { "Delete permanently" }}
                            </button>
                        </div>
                    </div>
                </div>
                </Portal>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_grid_says_why() {
        assert_eq!(nothing_here(0, false), "Nothing in library yet.");
        assert_eq!(nothing_here(0, true), "Nothing in the library matches.");
        assert_eq!(nothing_here(40, false), "There is nothing on this page.");
    }
}
