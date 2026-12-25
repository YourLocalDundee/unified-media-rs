//! `/` — continue watching, recently added, pending requests, and (for admins) active downloads.

use leptos::prelude::*;

use crate::api;
use crate::auth::use_auth;
use crate::icons;
use crate::media::{card_image, MediaCard};
use crate::models::{
    request_status, torrent_state_class, torrent_state_label, MediaItem, Request, Torrent,
};
use crate::prefs::use_prefs;
use crate::ui::{badge, bytes, date_long, tmdb_image};

#[component]
fn SectionHeading(
    title: &'static str,
    #[prop(optional)] view_all: Option<&'static str>,
) -> impl IntoView {
    view! {
        <div class="mb-4 flex items-center justify-between">
            <h2 class="text-xl font-semibold">{title}</h2>
            {view_all.map(|href| view! { <a href=href class="text-sm text-primary hover:underline">"View all →"</a> })}
        </div>
    }
}

fn skeleton(title: &'static str) -> impl IntoView {
    view! {
        <section>
            <SectionHeading title />
            <div class="flex items-center gap-4 overflow-x-hidden pb-2">
                {(0..6)
                    .map(|i| view! {
                        <div class="h-48 w-32 flex-shrink-0 animate-pulse rounded-lg bg-muted" style=format!("animation-delay: {}ms", i * 75)></div>
                    })
                    .collect_view()}
            </div>
        </section>
    }
}

fn unavailable(message: &'static str) -> impl IntoView {
    view! { <p class="rounded-md border border-border bg-card px-4 py-3 text-sm text-muted-foreground">{message}</p> }
}

type Items = Resource<Result<Vec<MediaItem>, api::ApiError>>;

#[component]
pub fn Dashboard() -> impl IntoView {
    let resume: Items = Resource::new(|| (), |_| api::get("/api/media/resume?limit=10"));
    let recent: Items = Resource::new(|| (), |_| api::get("/api/media/items?limit=12"));
    view! {
        <div class="space-y-10 tv:space-y-8">
            <Featured resume recent />
            <ContinueWatching items=resume />
            <RecentlyAdded items=recent />
            <PendingRequests />
            <ActiveDownloads />
        </div>
    }
}

#[component]
fn ContinueWatching(items: Items) -> impl IntoView {
    let prefs = use_prefs();
    view! {
        <Show when=move || prefs.display.get().show_continue_watching>
            <Suspense fallback=|| skeleton("Continue Watching")>
                {move || items.get().map(|result| {
                    let body = match result {
                        // Signed out: nothing in progress, having no viewer to look up.
                        Err(err) if err.status == 401 => Ok(Vec::new()),
                        other => other,
                    };
                    // Nothing in progress takes no room, as an empty Recently Added does not.
                    if matches!(&body, Ok(list) if list.is_empty()) {
                        return ().into_any();
                    }
                    // On a TV the first one is the banner above.
                    let only_one = matches!(&body, Ok(list) if list.len() == 1);
                    view! {
                        <section class=if only_one { "tv:hidden" } else { "" }>
                            <SectionHeading title="Continue Watching" view_all="/history" />
                            {match body {
                                Err(_) => unavailable("Media server unavailable — cannot load continue watching.").into_any(),
                                Ok(list) => {
                                    let limit = match prefs.display.get().carousel_limit { 0 => list.len(), n => n };
                                    let visible: Vec<_> = list.into_iter().take(limit).collect();
                                    view! {
                                        <div class="tv-row tv-skip-first flex gap-4 overflow-x-auto pb-2">
                                            {visible.into_iter().map(continue_card).collect_view()}
                                        </div>
                                    }
                                        .into_any()
                                }
                            }}
                        </section>
                    }
                        .into_any()
                })}
            </Suspense>
        </Show>
    }
}

/// A section with nothing to list and no failure to tell about only takes room on a TV.
fn section_class<T>(result: &Result<Vec<T>, api::ApiError>) -> &'static str {
    match result {
        Ok(list) if !list.is_empty() => "",
        Err(err) if err.status != 401 => "",
        _ => "tv:hidden",
    }
}

/// The TV's banner: what was being watched, or else the newest title, across the top of the page.
/// Drawn on every screen and shown on a TV only, where one big thing to look at takes the place of
/// a short row and the space beside it.
#[component]
fn Featured(resume: Items, recent: Items) -> impl IntoView {
    let prefs = use_prefs();
    view! {
        <Suspense fallback=|| view! { <div class="tv-banner hidden tv:block animate-pulse bg-muted"></div> }>
            {move || {
                let (resume, recent) = (resume.get()?, recent.get()?);
                let p = prefs.display.get();
                let first = |on: bool, list: Result<Vec<MediaItem>, api::ApiError>| {
                    list.ok().filter(|_| on)?.into_iter().next()
                };
                first(p.show_continue_watching, resume)
                    .map(|item| (item, true))
                    .or_else(|| first(p.show_recently_added, recent).map(|item| (item, false)))
                    .map(|(item, started)| banner(item, started))
            }}
        </Suspense>
    }
}

/// `1h 12m left`, `48m left`.
fn time_left(position: i64, runtime: i64) -> Option<String> {
    let minutes = (runtime - position) / 600_000_000;
    (position > 0 && minutes > 0).then(|| match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m left"),
        (h, m) => format!("{h}h {m}m left"),
    })
}

fn banner(item: MediaItem, started: bool) -> impl IntoView {
    let series = item.series.clone().unwrap_or_default();
    // An episode's own picture is a still; its show's makes the better banner.
    let image = tmdb_image(series.backdrop_path.as_deref(), "w1280")
        .or_else(|| tmdb_image(item.backdrop_path.as_deref(), "w1280"));
    let title = if series.title.is_empty() {
        item.title.clone()
    } else {
        series.title.clone()
    };
    let (position, runtime) = (
        item.position_ticks.unwrap_or(0),
        item.runtime_ticks.unwrap_or(0),
    );
    let mut facts: Vec<String> = Vec::new();
    if item.kind == "episode" {
        facts.extend(item.episode_code());
        facts.extend(item.episode_title.clone());
    } else {
        facts.extend(item.year.map(|y| y.to_string()));
    }
    facts.extend(time_left(position, runtime));
    let progress = (started && runtime > 0)
        .then(|| (position as f64 / runtime as f64 * 100.0).clamp(0.0, 100.0));
    let href = if item.kind == "series" {
        format!("/library/{}", item.id)
    } else {
        format!("/play/{}", item.id)
    };
    let action = match (started, item.kind.as_str()) {
        (true, _) => "Resume",
        (_, "series") => "View",
        _ => "Play",
    };
    let kicker = if started {
        "Last Watched"
    } else {
        "Recently Added"
    };
    view! {
        <section class="tv-banner hidden tv:flex">
            {image.map(|src| view! { <img src=src alt="" loading="lazy" class="tv-banner-image" /> })}
            <div class="tv-banner-text">
                <p class="text-sm font-semibold text-primary">{kicker}</p>
                <h1 class="text-4xl font-bold leading-tight line-clamp-2">{title}</h1>
                <p class="text-base text-foreground/80">{facts.join(" · ")}</p>
                {item.overview.filter(|o| !o.is_empty()).map(|o| view! { <p class="text-sm text-foreground/80 line-clamp-2">{o}</p> })}
                {progress.map(|pct| view! {
                    <div class="h-1.5 w-80 overflow-hidden rounded-full bg-white/25">
                        <div class="h-full rounded-full bg-primary" style=format!("width: {pct:.0}%")></div>
                    </div>
                })}
                <div class="mt-1 flex gap-3">
                    <a href=href data-tv-first="" class="flex items-center gap-2 rounded-lg bg-primary px-6 py-2 text-base font-semibold text-primary-foreground">
                        {icons::play("h-5 w-5 fill-current")} {action}
                    </a>
                    {started.then(|| view! {
                        <a href="/history" class="flex items-center rounded-lg bg-black/50 px-5 py-2 text-base font-medium text-white">"History"</a>
                    })}
                </div>
            </div>
        </section>
    }
}

fn continue_card(item: MediaItem) -> impl IntoView {
    let prefs = use_prefs();
    let progress = match (item.position_ticks, item.runtime_ticks) {
        (Some(pos), Some(run)) if run > 0 => pos as f64 / run as f64,
        _ => 0.0,
    };
    let series = item.series.clone();
    let image = card_image(
        &item,
        series.as_ref().map(|s| (&s.poster_path, &s.backdrop_path)),
    );
    let (title, subtitle, kind) = if item.kind == "episode" {
        let title = series
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| item.title.clone());
        let subtitle = item.episode_code().map(|code| {
            format!(
                "{code} · {}",
                item.episode_title
                    .clone()
                    .unwrap_or_else(|| item.title.clone())
            )
        });
        (title, subtitle, "Episode")
    } else {
        (item.title.clone(), None, "Movie")
    };
    let p = prefs.display.get_untracked();
    view! {
        <div class="flex-shrink-0">
            <MediaCard
                title=title
                href=format!("/play/{}", item.id)
                image=image
                kind=kind
                progress=progress
                show_type_badge=p.show_type_badge
                show_year=p.show_year
            />
            {subtitle.map(|s| view! { <p class="text-xs text-zinc-500 mt-1 truncate max-w-[213px] sm:max-w-[284px] tv:max-w-[17rem]">{s}</p> })}
        </div>
    }
}

#[component]
fn RecentlyAdded(items: Items) -> impl IntoView {
    let prefs = use_prefs();
    view! {
        <Show when=move || prefs.display.get().show_recently_added>
            <Suspense fallback=|| skeleton("Recently Added")>
                {move || items.get().map(|result| match result {
                    Err(_) => view! {
                        <section>
                            <SectionHeading title="Recently Added" />
                            {unavailable("Media server unavailable — cannot load recently added.")}
                        </section>
                    }
                        .into_any(),
                    Ok(list) if list.is_empty() => ().into_any(),
                    Ok(list) => {
                        let p = prefs.display.get();
                        let limit = match p.carousel_limit { 0 => list.len(), n => n };
                        view! {
                            <section>
                                <SectionHeading title="Recently Added" view_all="/library" />
                                <div class="tv-row flex gap-4 overflow-x-auto pb-2">
                                    {list
                                        .into_iter()
                                        .take(limit)
                                        .map(|item| {
                                            let href = if item.kind == "series" { format!("/library/{}", item.id) } else { format!("/play/{}", item.id) };
                                            view! {
                                                <div class="flex-shrink-0">
                                                    <MediaCard
                                                        title=item.title.clone()
                                                        href=href
                                                        year=item.year
                                                        image=card_image(&item, None)
                                                        kind=if item.kind == "movie" { "Movie" } else { "Series" }
                                                        show_type_badge=p.show_type_badge
                                                        show_year=p.show_year
                                                    />
                                                </div>
                                            }
                                        })
                                        .collect_view()}
                                </div>
                            </section>
                        }
                            .into_any()
                    }
                })}
            </Suspense>
        </Show>
    }
}

#[component]
fn PendingRequests() -> impl IntoView {
    let requests = Resource::new(
        || (),
        |_| api::get::<Vec<Request>>("/api/requests?status=pending"),
    );
    view! {
        <Suspense fallback=|| skeleton("Pending Requests")>
            {move || requests.get().map(|result| { let class = section_class(&result); view! {
                <section class=class>
                    <SectionHeading title="Pending Requests" view_all="/requests" />
                    {match result {
                        Err(err) if err.status == 401 => view! { <p class="text-sm text-muted-foreground">"No pending requests."</p> }.into_any(),
                        Err(_) => unavailable("Requests unavailable.").into_any(),
                        Ok(list) if list.is_empty() => view! { <p class="text-sm text-muted-foreground">"No pending requests."</p> }.into_any(),
                        Ok(list) => view! {
                            <div class="overflow-hidden rounded-lg border border-border bg-card">
                                <ul class="divide-y divide-border">
                                    {list.into_iter().take(5).map(request_row).collect_view()}
                                </ul>
                            </div>
                        }
                            .into_any(),
                    }}
                </section>
            }})}
        </Suspense>
    }
}

fn request_row(req: Request) -> impl IntoView {
    let (variant, label) = request_status(&req.status);
    let requested = if req.created_at > 0 {
        date_long(req.created_at)
    } else {
        "—".into()
    };
    view! {
        <li class="hover:bg-accent/30 transition-colors">
            <a href="/requests" class="flex items-center gap-4 px-4 py-3">
                {match req.poster_path.clone().filter(|p| !p.is_empty()) {
                    Some(p) => view! {
                        <img src=format!("https://image.tmdb.org/t/p/w92{p}") alt=req.title.clone() width="40" height="56" class="h-14 w-10 flex-shrink-0 rounded object-cover" />
                    }
                        .into_any(),
                    None => view! { <div class="h-14 w-10 flex-shrink-0 rounded bg-muted"></div> }.into_any(),
                }}
                <div class="min-w-0 flex-1">
                    <p class="truncate text-sm font-medium">{req.title.clone()}</p>
                    <p class="mt-0.5 text-xs text-muted-foreground">{requested}</p>
                </div>
                <div class="flex flex-shrink-0 items-center gap-2">
                    <span class=format!("{} capitalize", badge("outline"))>{if req.media_type == "tv" { "TV Show" } else { "Movie" }}</span>
                    <span class=badge(variant)>{label}</span>
                </div>
            </a>
        </li>
    }
}

#[component]
fn ActiveDownloads() -> impl IntoView {
    // Admins only, but created with the page rather than once the sign-in check has finished: a
    // resource made late is made at a different point on the server than in the browser, the
    // two disagree about which saved result is its, and a release build fails to take the page
    // over. So the resource always exists and asks who the viewer is itself.
    let auth = use_auth();
    let torrents = Resource::new(
        || (),
        move |_| async move {
            let admin = auth.user.await.is_some_and(|u| u.is_admin());
            if !admin {
                return Ok(None);
            }
            api::get::<Vec<Torrent>>("/api/qbit/torrents/info?filter=downloading")
                .await
                .map(Some)
        },
    );
    view! {
        <Suspense fallback=|| ()>
            {move || torrents.get().map(|result| match result {
                Ok(None) => ().into_any(),
                Ok(Some(list)) => active_downloads(Ok(list)).into_any(),
                Err(err) => active_downloads(Err(err)).into_any(),
            })}
        </Suspense>
    }
}

fn active_downloads(result: Result<Vec<Torrent>, api::ApiError>) -> impl IntoView {
    let class = section_class(&result);
    view! {
        <section class=class>
            <SectionHeading title="Active Downloads" view_all="/downloads" />
            {match result {
                Err(_) => unavailable("UMT unavailable.").into_any(),
                Ok(list) if list.is_empty() => view! { <p class="text-sm text-muted-foreground">"No active downloads."</p> }.into_any(),
                Ok(list) => view! {
                    <div class="overflow-hidden rounded-lg border border-border bg-card">
                        <ul class="divide-y divide-border">
                            {list.into_iter().take(5).map(torrent_row).collect_view()}
                        </ul>
                    </div>
                }
                    .into_any(),
            }}
        </section>
    }
}

fn torrent_row(t: Torrent) -> impl IntoView {
    let name = if t.name.chars().count() > 60 {
        format!("{}...", t.name.chars().take(57).collect::<String>())
    } else {
        t.name.clone()
    };
    let pct = (t.progress * 100.0).round();
    let speed = (t.dlspeed > 0.0).then(|| format!("{}/s", bytes(t.dlspeed)));
    view! {
        <li class="px-4 py-3">
            <div class="mb-1.5 flex items-center justify-between gap-4">
                <p class="min-w-0 truncate text-sm font-medium" title=t.name.clone()>{name}</p>
                <div class="flex flex-shrink-0 items-center gap-3 text-xs">
                    {speed.map(|s| view! { <span class="text-muted-foreground">{s}</span> })}
                    <span class=torrent_state_class(&t.state)>{torrent_state_label(&t.state)}</span>
                    <span class="text-muted-foreground">{format!("{pct}%")}</span>
                </div>
            </div>
            <div class="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                <div class="h-full rounded-full bg-primary transition-all duration-500" style=format!("width: {pct}%")></div>
            </div>
        </li>
    }
}

#[cfg(test)]
mod tests {
    use super::time_left;

    #[test]
    fn time_left_reads_plainly() {
        const MINUTE: i64 = 600_000_000;
        assert_eq!(
            time_left(10 * MINUTE, 58 * MINUTE).as_deref(),
            Some("48m left")
        );
        assert_eq!(
            time_left(8 * MINUTE, 80 * MINUTE).as_deref(),
            Some("1h 12m left")
        );
        assert_eq!(time_left(0, 80 * MINUTE), None);
        assert_eq!(time_left(80 * MINUTE, 80 * MINUTE), None);
    }
}
