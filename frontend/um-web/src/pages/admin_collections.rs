//! `/admin/collections` — TMDB movie collections monitored as a unit: search and add with a
//! quality profile, then toggle, sync now or remove each one.

use leptos::prelude::*;
use serde_json::{json, Value};

use crate::api::{self, Method};
use crate::grab::{n, s};
use crate::icons;
use crate::pages::admin::AdminLayout;
use crate::ui::{action_failed, counted, enc, load_failed};

fn relative(ms: i64) -> String {
    let mins = (crate::ui::now_ms() - ms) / 60_000;
    if mins < 1 {
        return "just now".into();
    }
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hrs = mins / 60;
    if hrs < 24 {
        return format!("{hrs}h ago");
    }
    format!("{}d ago", hrs / 24)
}

const INPUT: &str = "rounded-md border border-border bg-background px-2.5 py-1.5 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-1 focus:ring-ring";

#[component]
pub fn Collections() -> impl IntoView {
    let collections = RwSignal::new(Vec::<Value>::new());
    let profiles = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let busy = RwSignal::new(None::<i64>);
    let sync_msg = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let failed = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let results = RwSignal::new(Vec::<Value>::new());
    let searching = RwSignal::new(false);
    let picked = RwSignal::new(None::<Value>);
    let profile_id = RwSignal::new(1i64);
    let form_error = RwSignal::new(None::<String>);
    let adding = RwSignal::new(false);
    let generation = StoredValue::new(0u64);

    let fetch = move || {
        loading.set(true);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/admin/collections").await {
                Ok(d) => {
                    let _ = collections
                        .try_set(d["collections"].as_array().cloned().unwrap_or_default());
                    let _ = failed.try_set(false);
                }
                Err(e) => {
                    let _ = failed.try_set(true);
                    let _ = error.try_set(Some(load_failed("the collections", &e)));
                }
            }
            let _ = loading.try_set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            fetch();
            leptos::task::spawn_local(async move {
                if let Ok(d) = api::get::<Value>("/api/automation/profiles").await {
                    profiles.set(d["profiles"].as_array().cloned().unwrap_or_default());
                }
            });
        }
    });

    let on_search = move |value: String| {
        query.set(value.clone());
        picked.set(None);
        let mine = generation.try_update_value(|g| {
            *g += 1;
            *g
        });
        if value.trim().is_empty() {
            results.set(Vec::new());
            searching.set(false);
            return;
        }
        crate::browser::after(400, move || {
            if generation.try_get_value() != mine {
                return;
            }
            searching.set(true);
            leptos::task::spawn_local(async move {
                if let Ok(list) = api::get::<Vec<Value>>(format!(
                    "/api/tmdb/collections/search?q={}",
                    enc(value.trim())
                ))
                .await
                {
                    if generation.try_get_value() == mine {
                        let _ = results.try_set(list);
                    }
                }
                if generation.try_get_value() == mine {
                    let _ = searching.try_set(false);
                }
            });
        });
    };
    let clear = move || {
        picked.set(None);
        query.set(String::new());
        results.set(Vec::new());
        form_error.set(None);
    };
    let add = move || {
        form_error.set(None);
        let Some(c) = picked.get_untracked() else {
            form_error.set(Some(
                "Select a collection from the search results first".into(),
            ));
            return;
        };
        adding.set(true);
        leptos::task::spawn_local(async move {
            let body = json!({ "tmdb_collection_id": c["id"], "name": c["name"], "quality_profile_id": profile_id.get_untracked() });
            match api::post::<Value>("/api/admin/collections", body).await {
                Ok(_) => {
                    clear();
                    fetch();
                }
                Err(e) => form_error.set(Some(if e.message.is_empty() {
                    "Failed to add collection".into()
                } else {
                    e.message
                })),
            }
            adding.set(false);
        });
    };
    let toggle = move |id: i64, enabled: bool| {
        busy.set(Some(id));
        leptos::task::spawn_local(async move {
            if let Err(e) = api::write::<Value>(
                Method::Patch,
                format!("/api/admin/collections/{id}"),
                Some(json!({ "enabled": !enabled })),
            )
            .await
            {
                error.set(Some(action_failed("change the collection", &e)));
            }
            busy.set(None);
            fetch();
        });
    };
    let sync = move |id: i64, name: String| {
        busy.set(Some(id));
        sync_msg.set(None);
        leptos::task::spawn_local(async move {
            let msg =
                match api::post::<Value>(format!("/api/admin/collections/{id}/sync"), json!({}))
                    .await
                {
                    Ok(d) => match d["error"].as_str() {
                        Some(e) => format!("{name}: {e}"),
                        None => format!(
                            "{name}: added {} new film(s)",
                            d["added"].as_i64().unwrap_or(0)
                        ),
                    },
                    Err(e) => format!(
                        "{name}: {}",
                        if e.message.is_empty() {
                            "added 0 new film(s)".to_owned()
                        } else {
                            e.message
                        }
                    ),
                };
            sync_msg.set(Some(msg));
            busy.set(None);
            fetch();
        });
    };
    let remove = move |id: i64, name: String| {
        if !crate::browser::confirm(&format!(
            "Remove \"{name}\" from monitoring? Films already added stay in the library."
        )) {
            return;
        }
        busy.set(Some(id));
        leptos::task::spawn_local(async move {
            if let Err(e) =
                api::write::<Value>(Method::Delete, format!("/api/admin/collections/{id}"), None)
                    .await
            {
                error.set(Some(action_failed("remove the collection", &e)));
            }
            busy.set(None);
            fetch();
        });
    };

    view! {
        <AdminLayout title="Collections">
            <div class="space-y-8">
                <h1 class="text-2xl font-bold text-foreground">"Movie Collections"</h1>
                <p class="text-sm text-muted-foreground -mt-6">"Monitor a TMDB franchise as a unit. Every film is auto-added to the want list, including future entries discovered by the daily re-sync."</p>
                {move || error.get().map(|e| view! {
                    <div class="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-400 light:text-red-700">
                        {e}
                        <button on:click=move |_| error.set(None) class="ml-3 underline text-xs">"dismiss"</button>
                    </div>
                })}
                <section class="rounded-xl border border-border bg-card p-5">
                    <div class="flex items-center gap-2 mb-4">
                        {icons::library("h-5 w-5 text-muted-foreground")}
                        <h2 class="text-lg font-semibold text-foreground">"Add Collection"</h2>
                    </div>
                    <div class="flex flex-wrap items-end gap-2 mb-2">
                        <div class="relative flex-1 min-w-[16rem]">
                            <div class="flex items-center gap-1">
                                <div class="relative flex-1">
                                    {icons::search("absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted-foreground pointer-events-none")}
                                    <input prop:value=move || query.get() on:input=move |ev| on_search(event_target_value(&ev)) placeholder="Search TMDB collections…" class=format!("{INPUT} w-full pl-8") />
                                </div>
                                <Show when=move || !query.get().is_empty() || picked.get().is_some()>
                                    <button on:click=move |_| clear() class="rounded-md p-1.5 text-muted-foreground hover:text-foreground hover:bg-accent" aria-label="Clear search">{icons::x("h-4 w-4")}</button>
                                </Show>
                            </div>
                            <Show when=move || !results.get().is_empty() || searching.get()>
                                <div class="absolute z-10 mt-1 w-full rounded-md border border-border bg-card shadow-lg max-h-60 overflow-y-auto">
                                    <Show when=move || searching.get()>
                                        <div class="flex items-center gap-2 px-3 py-2 text-sm text-muted-foreground">{icons::loader2("h-3.5 w-3.5 animate-spin")}" Searching…"</div>
                                    </Show>
                                    {move || results.get().into_iter().map(|r| {
                                        let pick = r.clone();
                                        view! {
                                            <button
                                                on:click=move |_| { query.set(s(&pick, "name")); picked.set(Some(pick.clone())); results.set(Vec::new()); form_error.set(None); }
                                                class="w-full text-left px-3 py-2 text-sm hover:bg-accent focus:bg-accent focus:outline-none"
                                            >
                                                <span class="font-medium text-foreground">{s(&r, "name")}</span>
                                                <span class="ml-2 text-xs text-muted-foreground">{format!("TMDB #{}", n(&r, "id") as i64)}</span>
                                            </button>
                                        }
                                    }).collect_view()}
                                </div>
                            </Show>
                        </div>
                        <select on:change=move |ev| profile_id.set(event_target_value(&ev).parse().unwrap_or(1)) class=INPUT title="Quality profile">
                            {move || {
                                let list = profiles.get();
                                if list.is_empty() {
                                    view! { <option value="1">"Default (Any)"</option> }.into_any()
                                } else {
                                    list.into_iter().map(|p| { let id = n(&p, "id") as i64; view! { <option value=id.to_string() selected=move || profile_id.get() == id>{s(&p, "name")}</option> } }).collect_view().into_any()
                                }
                            }}
                        </select>
                        <button on:click=move |_| add() disabled=move || adding.get() || picked.get().is_none() class="inline-flex items-center gap-1 rounded-md px-3 py-1.5 text-sm bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50">
                            {move || if adding.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::plus("h-4 w-4").into_any() }}
                            "Add"
                        </button>
                    </div>
                    {move || picked.get().map(|c| view! {
                        <p class="text-xs text-muted-foreground mt-1">"Selected: " <span class="text-foreground font-medium">{s(&c, "name")}</span>{format!(" (TMDB #{})", n(&c, "id") as i64)}</p>
                    })}
                    {move || form_error.get().map(|e| view! { <p class="mt-2 text-xs text-destructive">{e}</p> })}
                </section>
                {move || sync_msg.get().map(|m| view! { <p class="text-xs text-muted-foreground">{m}</p> })}
                <section>
                    <h2 class="text-lg font-semibold text-foreground mb-3">{move || if loading.get() { "Monitored Collections ".to_owned() } else { counted("Monitored Collections", failed.get(), collections.get().len()) }}</h2>
                    {move || {
                        if loading.get() {
                            return icons::loader2("h-5 w-5 animate-spin text-muted-foreground").into_any();
                        }
                        let list = collections.get();
                        if list.is_empty() && failed.get() {
                            return ().into_any();
                        }
                        if list.is_empty() {
                            return view! { <p class="text-sm text-muted-foreground">"No collections monitored yet. Search for a franchise above to get started."</p> }.into_any();
                        }
                        let profs = profiles.get();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm">
                                    <thead><tr class="border-b border-border">
                                        {["Collection", "TMDB ID", "Quality Profile", "Films Added", "Last Sync", "Enabled", "Actions"].into_iter().map(|h| view! { <th class="px-4 py-2 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}
                                    </tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {list.into_iter().map(|c| {
                                            let id = n(&c, "id") as i64;
                                            let name = s(&c, "name");
                                            let enabled = n(&c, "enabled") != 0.0;
                                            let qp = n(&c, "quality_profile_id") as i64;
                                            let qp_name = profs.iter().find(|p| n(p, "id") as i64 == qp).map(|p| s(p, "name")).unwrap_or_else(|| format!("#{qp}"));
                                            let err = c["last_error"].as_str().filter(|e| !e.is_empty()).map(str::to_owned);
                                            let (n1, n2) = (name.clone(), name.clone());
                                            let is_busy = move || busy.get() == Some(id);
                                            view! {
                                                <tr>
                                                    <td class="px-4 py-2 font-medium text-foreground">
                                                        {name.clone()}
                                                        {err.map(|e| view! { <span class="ml-2 inline-flex rounded-full px-2 py-0.5 text-xs font-medium bg-red-500/20 text-red-400 light:text-red-700 border border-red-500/30" title=e>"error"</span> })}
                                                    </td>
                                                    <td class="px-4 py-2 text-muted-foreground font-mono text-xs">{n(&c, "tmdb_collection_id") as i64}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{qp_name}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{n(&c, "added_count") as i64}</td>
                                                    <td class="px-4 py-2 text-muted-foreground text-xs">{c["last_sync_at"].as_i64().filter(|t| *t != 0).map(relative).unwrap_or_else(|| "Never".into())}</td>
                                                    <td class="px-4 py-2">
                                                        <button on:click=move |_| toggle(id, enabled) disabled=is_busy title=if enabled { "Enabled — click to disable" } else { "Disabled — click to enable" } class=format!("shrink-0 rounded-full px-2 py-0.5 text-xs font-medium {}", if enabled { "bg-primary/20 text-primary" } else { "bg-muted text-muted-foreground" })>{if enabled { "On" } else { "Off" }}</button>
                                                    </td>
                                                    <td class="px-4 py-2">
                                                        <div class="flex items-center gap-1">
                                                            <button on:click=move |_| sync(id, n1.clone()) disabled=is_busy class="rounded-md p-1.5 text-muted-foreground hover:text-foreground hover:bg-accent" title="Sync now">
                                                                {move || if is_busy() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::refresh_cw("h-4 w-4").into_any() }}
                                                            </button>
                                                            <button on:click=move |_| remove(id, n2.clone()) disabled=is_busy class="rounded-md p-1.5 text-muted-foreground hover:text-destructive hover:bg-accent" title="Remove from monitoring">{icons::trash2("h-4 w-4")}</button>
                                                        </div>
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                    </tbody>
                                </table>
                            </div>
                        }
                            .into_any()
                    }}
                </section>
            </div>
        </AdminLayout>
    }
}
