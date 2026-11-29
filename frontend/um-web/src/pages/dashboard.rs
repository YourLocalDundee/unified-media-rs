//! `/` — continue watching, recently added, pending requests, and (for admins) active downloads.

use leptos::prelude::*;

use crate::api;
use crate::auth::use_auth;
use crate::media::{card_image, MediaCard};
use crate::models::{
    request_status, torrent_state_class, torrent_state_label, MediaItem, Request, Torrent,
};
use crate::pages::party::JoinPartyButton;
use crate::prefs::use_prefs;
use crate::ui::{badge, bytes, date_long};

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

#[component]
pub fn Dashboard() -> impl IntoView {
    view! {
        <div class="space-y-10">
            <div class="flex items-center justify-end">
                <JoinPartyButton />
            </div>
            <ContinueWatching />
            <RecentlyAdded />
            <PendingRequests />
            <ActiveDownloads />
        </div>
    }
}

#[component]
fn ContinueWatching() -> impl IntoView {
    let prefs = use_prefs();
    let items = Resource::new(
        || (),
        |_| api::get::<Vec<MediaItem>>("/api/media/resume?limit=10"),
    );
    view! {
        <Show when=move || prefs.display.get().show_continue_watching>
            <Suspense fallback=|| skeleton("Continue Watching")>
                {move || items.get().map(|result| {
                    let body = match result {
                        // Signed out: the reference showed the empty state, having no viewer to look up.
                        Err(err) if err.status == 401 => Ok(Vec::new()),
                        other => other,
                    };
                    view! {
                        <section>
                            <SectionHeading title="Continue Watching" view_all="/history" />
                            {match body {
                                Err(_) => unavailable("Media server unavailable — cannot load continue watching.").into_any(),
                                Ok(list) => {
                                    let limit = match prefs.display.get().carousel_limit { 0 => list.len(), n => n };
                                    let visible: Vec<_> = list.into_iter().take(limit).collect();
                                    if visible.is_empty() {
                                        unavailable("Nothing in progress — start watching something to resume here.").into_any()
                                    } else {
                                        view! {
                                            <div class="flex gap-4 overflow-x-auto pb-2">
                                                {visible.into_iter().map(continue_card).collect_view()}
                                            </div>
                                        }
                                            .into_any()
                                    }
                                }
                            }}
                        </section>
                    }
                })}
            </Suspense>
        </Show>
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
            {subtitle.map(|s| view! { <p class="text-xs text-zinc-500 mt-1 truncate max-w-[120px] sm:max-w-[160px]">{s}</p> })}
        </div>
    }
}

#[component]
fn RecentlyAdded() -> impl IntoView {
    let prefs = use_prefs();
    let items = Resource::new(
        || (),
        |_| api::get::<Vec<MediaItem>>("/api/media/items?limit=12"),
    );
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
                                <div class="flex gap-4 overflow-x-auto pb-2">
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
            {move || requests.get().map(|result| view! {
                <section>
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
            })}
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
    view! {
        <section>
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
