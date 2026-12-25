//! `/search` — TMDB search, the query, type and page in the URL so results are linkable.

use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde::{Deserialize, Serialize};

use crate::api;
use crate::auth::use_auth;
use crate::discover::{annotate, DiscoverItem, DiscoverResults, TmdbResult};
use crate::ui::{enc, load_failed, LoadError, Loading};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SearchPage {
    results: Vec<TmdbResult>,
    total_results: i64,
    total_pages: i64,
}

/// One answer, with what was asked: the address may already name the next search.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Found {
    q: String,
    page: i64,
    kind: String,
    items: Vec<DiscoverItem>,
    total_results: i64,
    total_pages: i64,
}

/// The address of a search, keeping the chosen type.
fn address(q: &str, kind: &str) -> String {
    let mut parts = Vec::new();
    if !q.is_empty() {
        parts.push(format!("q={}", enc(q)));
    }
    if kind != "all" {
        parts.push(format!("type={kind}"));
    }
    if parts.is_empty() {
        "/search".to_owned()
    } else {
        format!("/search?{}", parts.join("&"))
    }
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
            .await;
            Some(match data {
                Ok(data) => Ok(Found {
                    total_results: data.total_results,
                    total_pages: data.total_pages,
                    items: annotate(data.results, auth).await,
                    q,
                    page,
                    kind,
                }),
                Err(err) => Err(err),
            })
        },
    );

    // The reference's SearchInput: typing navigates after 300 ms, Enter at once.
    let navigate = use_navigate();
    let value = RwSignal::new(params.get_untracked().0);
    // The box follows the address (the back button, a link), but not a search it sent itself: by
    // then it may hold more typing, or the space before the next word.
    let sent = StoredValue::new(params.get_untracked().0);
    Effect::new(move |_| {
        let q = params.get().0;
        if sent.get_value() != q {
            sent.set_value(q.clone());
            value.set(q);
        }
    });
    let generation = StoredValue::new(0u32);
    let go = move |q: String| {
        let trimmed = q.trim().to_owned();
        let target = address(&trimmed, &params.get_untracked().2);
        sent.set_value(trimmed);
        navigate(&target, Default::default());
    };
    let go = StoredValue::new(go);

    view! {
        <Title text="Search — Unified Media" />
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
                                        // `None` once the page has been left.
                                        if generation.try_get_value() == Some(mine) {
                                            go.with_value(|g| g(next));
                                        }
                                    });
                                }
                                placeholder="Search movies and TV shows..."
                                autofocus
                                class="w-full rounded-lg bg-zinc-800 px-4 py-2.5 pr-10 text-sm text-white light:text-foreground placeholder-zinc-500 outline-none focus:ring-2 focus:ring-white/20"
                            />
                        </div>
                        <button type="submit" class="rounded-lg bg-white px-4 py-2.5 text-sm font-medium text-black light:bg-zinc-100 light:text-white hover:bg-zinc-200 light:hover:bg-zinc-200 disabled:opacity-60">"Search"</button>
                    </form>
                    <div class="flex gap-1">
                        {[("all", "All"), ("movie", "Movies"), ("tv", "TV Shows")].into_iter().map(|(v, label)| view! {
                            <a
                                href=move || address(&params.get().0, v)
                                class=move || format!("rounded px-3 py-1.5 text-sm font-medium transition {}", if params.get().2 == v { "bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400" } else { "text-muted-foreground hover:bg-zinc-800 hover:text-white light:hover:text-foreground" })
                            >
                                {label}
                            </a>
                        }).collect_view()}
                    </div>
                </div>
                <Suspense fallback=|| view! { <Loading /> }>
                    {move || found.get().map(|answer| match answer {
                        None => view! {
                            <div class="flex h-64 flex-col items-center justify-center gap-4 text-zinc-500">
                                <svg xmlns="http://www.w3.org/2000/svg" class="h-12 w-12 opacity-40" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.5">
                                    <path stroke-linecap="round" stroke-linejoin="round" d="m21 21-5.197-5.197m0 0A7.5 7.5 0 1 0 5.196 5.196a7.5 7.5 0 0 0 10.607 10.607Z" />
                                </svg>
                                <p class="text-lg">"Search for movies and TV shows"</p>
                            </div>
                        }
                            .into_any(),
                        Some(Err(err)) => view! { <LoadError message=load_failed("search results", &err) on_retry=Callback::new(move |_| found.refetch()) /> }.into_any(),
                        Some(Ok(f)) => {
                            let (q, page, kind) = (f.q, f.page, f.kind);
                            let link = |p: i64| format!("/search?q={}&type={kind}&page={p}", enc(&q));
                            view! {
                                {(!f.items.is_empty()).then(|| view! {
                                    <p class="mb-4 text-sm text-muted-foreground">{format!("{} result{} for “{}”", f.total_results, if f.total_results == 1 { "" } else { "s" }, q)}</p>
                                })}
                                <DiscoverResults items=f.items query=q.clone() />
                                {(f.total_pages > 1).then(|| view! {
                                    <div class="mt-8 flex items-center justify-center gap-3">
                                        {(page > 1).then(|| view! { <a href=link(page - 1) class="rounded bg-zinc-800 px-4 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700">"Prev"</a> })}
                                        <span class="text-sm text-muted-foreground">{format!("Page {page} of {}", f.total_pages)}</span>
                                        {(page < f.total_pages).then(|| view! { <a href=link(page + 1) class="rounded bg-zinc-800 px-4 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700">"Next"</a> })}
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_keeps_the_chosen_type() {
        assert_eq!(address("star wars", "tv"), "/search?q=star%20wars&type=tv");
        assert_eq!(address("star", "all"), "/search?q=star");
        assert_eq!(address("", "movie"), "/search?type=movie");
        assert_eq!(address("", "all"), "/search");
    }
}
