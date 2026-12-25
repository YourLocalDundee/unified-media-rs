//! `/search` — TMDB search, the query, type and page in the URL so results are linkable.

use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde::{Deserialize, Serialize};

use crate::api;
use crate::auth::use_auth;
use crate::discover::{annotate, DiscoverItem, DiscoverResults, TmdbResult};
use crate::ui::{enc, Loading};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SearchPage {
    results: Vec<TmdbResult>,
    total_results: i64,
    total_pages: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Found {
    items: Vec<DiscoverItem>,
    total_results: i64,
    total_pages: i64,
}

#[component]
pub fn Search() -> impl IntoView {
    let query = use_query_map();
    let auth = use_auth();
    let params = Memo::new(move |_| {
        query.with(|p| {
            let q = p.get("q").map(|q| q.trim().to_owned()).unwrap_or_default();
            let page = p
                .get("page")
                .and_then(|n| n.parse::<i64>().ok())
                .unwrap_or(1)
                .max(1);
            let kind = p
                .get("type")
                .filter(|t| t == "movie" || t == "tv")
                .unwrap_or_else(|| "all".into());
            (q, page, kind)
        })
    });
    let found = Resource::new(
        move || params.get(),
        move |(q, page, kind)| async move {
            if q.is_empty() {
                return None;
            }
            let data = api::get::<SearchPage>(format!(
                "/api/search?q={}&type={kind}&page={page}",
                enc(&q)
            ))
            .await
            .unwrap_or_default();
            Some(Found {
                total_results: data.total_results,
                total_pages: data.total_pages,
                items: annotate(data.results, auth).await,
            })
        },
    );

    // The reference's SearchInput: typing navigates after 300 ms, Enter at once.
    let navigate = use_navigate();
    let value = RwSignal::new(params.get_untracked().0);
    Effect::new(move |_| value.set(params.get().0));
    let generation = StoredValue::new(0u32);
    let go = move |q: String| {
        let trimmed = q.trim().to_owned();
        let target = if trimmed.is_empty() {
            "/search".to_owned()
        } else {
            format!("/search?q={}", enc(&trimmed))
        };
        navigate(&target, Default::default());
    };
    let go = StoredValue::new(go);

    view! {
        <Title text="Search — unified-frontend" />
        <div class="min-h-screen bg-background text-foreground">
            <div class="mx-auto max-w-screen-2xl px-4 py-8 sm:px-6 lg:px-8">
                <div class="mb-8 flex flex-col gap-4">
                    <h1 class="text-3xl font-bold tracking-tight">"Search"</h1>
                    <form
                        class="flex gap-2"
                        on:submit=move |ev| {
                            ev.prevent_default();
                            generation.update_value(|g| *g += 1);
                            go.with_value(|g| g(value.get_untracked()));
                        }
                    >
                        <div class="relative flex-1">
                            <input
                                type="search"
                                prop:value=move || value.get()
                                on:input=move |ev| {
                                    let next = event_target_value(&ev);
                                    value.set(next.clone());
                                    generation.update_value(|g| *g += 1);
                                    let mine = generation.get_value();
                                    crate::browser::after(300, move || {
                                        if generation.get_value() == mine {
                                            go.with_value(|g| g(next));
                                        }
                                    });
                                }
                                placeholder="Search movies and TV shows..."
                                autofocus
                                class="w-full rounded-lg bg-zinc-800 px-4 py-2.5 pr-10 text-sm text-white placeholder-zinc-500 outline-none focus:ring-2 focus:ring-white/20"
                            />
                        </div>
                        <button type="submit" class="rounded-lg bg-white px-4 py-2.5 text-sm font-medium text-black hover:bg-zinc-200 disabled:opacity-60">"Search"</button>
                    </form>
                    <div class="flex gap-1">
                        {[("all", "All"), ("movie", "Movies"), ("tv", "TV Shows")].into_iter().map(|(v, label)| view! {
                            <a
                                href=move || { let q = params.get().0; if q.is_empty() { format!("/search?type={v}") } else { format!("/search?q={}&type={v}", enc(&q)) } }
                                class=move || format!("rounded px-3 py-1.5 text-sm font-medium transition {}", if params.get().2 == v { "bg-white text-black" } else { "text-zinc-400 hover:bg-zinc-800 hover:text-white" })
                            >
                                {label}
                            </a>
                        }).collect_view()}
                    </div>
                </div>
                <Suspense fallback=|| view! { <Loading /> }>
                    {move || found.get().map(|found| match found {
                        None => view! {
                            <div class="flex h-64 flex-col items-center justify-center gap-4 text-zinc-500">
                                <svg xmlns="http://www.w3.org/2000/svg" class="h-12 w-12 opacity-40" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.5">
                                    <path stroke-linecap="round" stroke-linejoin="round" d="m21 21-5.197-5.197m0 0A7.5 7.5 0 1 0 5.196 5.196a7.5 7.5 0 0 0 10.607 10.607Z" />
                                </svg>
                                <p class="text-lg">"Search for movies and TV shows"</p>
                            </div>
                        }
                            .into_any(),
                        Some(f) => {
                            let (q, page, kind) = params.get();
                            let link = |p: i64| format!("/search?q={}&type={kind}&page={p}", enc(&q));
                            view! {
                                {(!f.items.is_empty()).then(|| view! {
                                    <p class="mb-4 text-sm text-zinc-400">{format!("{} result{} for “{}”", f.total_results, if f.total_results == 1 { "" } else { "s" }, q)}</p>
                                })}
                                <DiscoverResults items=f.items query=q.clone() />
                                {(f.total_pages > 1).then(|| view! {
                                    <div class="mt-8 flex items-center justify-center gap-3">
                                        {(page > 1).then(|| view! { <a href=link(page - 1) class="rounded bg-zinc-800 px-4 py-2 text-sm text-white hover:bg-zinc-700">"Prev"</a> })}
                                        <span class="text-sm text-zinc-400">{format!("Page {page} of {}", f.total_pages)}</span>
                                        {(page < f.total_pages).then(|| view! { <a href=link(page + 1) class="rounded bg-zinc-800 px-4 py-2 text-sm text-white hover:bg-zinc-700">"Next"</a> })}
                                    </div>
                                })}
                            }
                                .into_any()
                        }
                    })}
                </Suspense>
            </div>
        </div>
    }
}
