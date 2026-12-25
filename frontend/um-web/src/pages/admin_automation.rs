//! `/admin/automation` (grab gates, notifications, upgrades, monitored items with grab-now, recent
//! grabs, the blocklist and import lists) and `/admin/automation/bridge` (approved requests
//! queued for the grabber).

use leptos::prelude::*;
use serde_json::{json, Value};

use crate::api::{self, Method};
use crate::dialog::focus_trap;
use crate::grab::{n, s, GrabConfirm, GrabTarget};
use crate::icons;
use crate::pages::admin::AdminLayout;
use crate::ui::{action_failed, counted, empty_text, load_failed, DoubleClick};

fn rel(ms: i64) -> String {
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

fn status_badge(status: &str) -> &'static str {
    match status {
        "wanted" | "pending" => {
            "bg-yellow-500/20 text-yellow-400 light:text-yellow-800 border border-yellow-500/30"
        }
        "grabbed" => "bg-blue-500/20 text-blue-400 light:text-blue-700 border border-blue-500/30",
        "imported" => {
            "bg-green-500/20 text-green-400 light:text-green-700 border border-green-500/30"
        }
        "failed" => "bg-red-500/20 text-red-400 light:text-red-700 border border-red-500/30",
        _ => "bg-muted text-muted-foreground border border-border",
    }
}

fn type_badge(kind: &str) -> &'static str {
    if kind == "movie" {
        "bg-purple-500/20 text-purple-400 light:text-purple-700 border border-purple-500/30"
    } else {
        "bg-cyan-500/20 text-cyan-400 light:text-cyan-700 border border-cyan-500/30"
    }
}

fn skip_reason(reason: &str) -> (&'static str, &'static str) {
    match reason {
        "no_results" => (
            "No indexer hits",
            "bg-zinc-500/20 text-zinc-400 border border-zinc-500/30",
        ),
        "scope_mismatch" => (
            "Scope filter: no match",
            "bg-orange-500/20 text-orange-400 light:text-orange-700 border border-orange-500/30",
        ),
        "language_mismatch" => (
            "Wrong language",
            "bg-violet-500/20 text-violet-400 light:text-violet-700 border border-violet-500/30",
        ),
        "quality_reject" => (
            "Quality profile: rejected",
            "bg-amber-500/20 text-amber-400 light:text-amber-800 border border-amber-500/30",
        ),
        "degenerate_scope" => (
            "Empty scope",
            "bg-red-500/20 text-red-400 light:text-red-700 border border-red-500/30",
        ),
        _ => ("", "bg-muted text-muted-foreground border border-border"),
    }
}

const INPUT: &str = "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary";
const PRIMARY: &str = "rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50";

fn flash(sig: RwSignal<bool>) {
    sig.set(true);
    crate::browser::after(2500, move || {
        let _ = sig.try_set(false);
    });
}

fn section_head(icon: AnyView, title: impl IntoView + 'static) -> impl IntoView {
    view! { <div class="flex items-center gap-2 mb-3">{icon}<h2 class="text-lg font-semibold text-foreground">{title}</h2></div> }
}

#[component]
pub fn Automation() -> impl IntoView {
    let items = RwSignal::new(Vec::<Value>::new());
    // Whether the last load of each list failed: an empty table must not then say there is nothing.
    let items_failed = RwSignal::new(false);
    let history_failed = RwSignal::new(false);
    let block_failed = RwSignal::new(false);
    let profiles = RwSignal::new(Vec::<Value>::new());
    let history = RwSignal::new(Vec::<Value>::new());
    let loading_items = RwSignal::new(true);
    let loading_history = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let show_all = RwSignal::new(false);
    let grab_target = RwSignal::new(None::<GrabTarget>);

    let gate = RwSignal::new(("1".to_owned(), "100".to_owned(), "200".to_owned()));
    // The gates and the notification addresses start as blanks and defaults. Until the saved ones
    // are in, saving would write those over them.
    let settings_loaded = RwSignal::new(false);
    let gate_saving = RwSignal::new(false);
    let gate_saved = RwSignal::new(false);
    let gate_error = RwSignal::new(String::new());
    let notify_on = RwSignal::new(true);
    let discord = RwSignal::new(String::new());
    let ntfy = RwSignal::new(String::new());
    let notify_saving = RwSignal::new(false);
    let notify_saved = RwSignal::new(false);
    let notify_error = RwSignal::new(String::new());
    let notify_testing = RwSignal::new(false);
    let notify_msg = RwSignal::new(String::new());
    let upgrades = RwSignal::new(Vec::<Value>::new());
    let upgrade_scanning = RwSignal::new(false);
    let upgrade_msg = RwSignal::new(String::new());
    let blocklist = RwSignal::new(Vec::<Value>::new());
    let loading_block = RwSignal::new(true);
    let block_hash = RwSignal::new(String::new());
    let block_title = RwSignal::new(String::new());
    let block_busy = RwSignal::new(false);
    let block_error = RwSignal::new(String::new());

    let modal = RwSignal::new(false);
    let f_title = RwSignal::new(String::new());
    let f_type = RwSignal::new("movie");
    let f_year = RwSignal::new(String::new());
    let f_profile = RwSignal::new(String::new());
    let f_tmdb = RwSignal::new(String::new());
    let f_root = RwSignal::new(String::new());
    let f_error = RwSignal::new(String::new());
    let creating = RwSignal::new(false);

    let fetch_items = move || {
        loading_items.set(true);
        leptos::task::spawn_local(async move {
            match api::get::<Vec<Value>>("/api/automation/items").await {
                Ok(l) => {
                    let _ = items.try_set(l);
                    let _ = items_failed.try_set(false);
                }
                Err(e) => {
                    let _ = items_failed.try_set(true);
                    let _ = error.try_set(format!("Failed to load items ({})", e.status));
                }
            }
            let _ = loading_items.try_set(false);
        });
    };
    let fetch_history = move || {
        loading_history.set(true);
        leptos::task::spawn_local(async move {
            match api::get::<Vec<Value>>("/api/automation/queue").await {
                Ok(l) => {
                    let _ = history.try_set(l);
                    let _ = history_failed.try_set(false);
                }
                Err(e) => {
                    let _ = history_failed.try_set(true);
                    let _ = error.try_set(format!("Failed to load grab history ({})", e.status));
                }
            }
            let _ = loading_history.try_set(false);
        });
    };
    let fetch_block = move || {
        loading_block.set(true);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/automation/blocklist").await {
                Ok(d) => {
                    let _ =
                        blocklist.try_set(d["blocklist"].as_array().cloned().unwrap_or_default());
                    let _ = block_failed.try_set(false);
                }
                Err(e) => {
                    let _ = block_failed.try_set(true);
                    let _ = block_error.try_set(format!("Failed to load blocklist ({})", e.status));
                }
            }
            let _ = loading_block.try_set(false);
        });
    };
    let fetch_upgrades = move || {
        leptos::task::spawn_local(async move {
            if let Ok(d) = api::get::<Value>("/api/automation/upgrades").await {
                let _ = upgrades.try_set(d["upgrades"].as_array().cloned().unwrap_or_default());
            }
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_some() {
            return;
        }
        fetch_items();
        fetch_history();
        fetch_block();
        fetch_upgrades();
        leptos::task::spawn_local(async move {
            if let Ok(d) = api::get::<Value>("/api/automation/profiles").await {
                profiles.set(d["profiles"].as_array().cloned().unwrap_or_default());
            }
            match api::get::<Value>("/api/admin/settings").await {
                Ok(d) => {
                    let get = |k: &str, def: &str| d[k].as_str().unwrap_or(def).to_owned();
                    gate.set((
                        get("gate_min_seeders", "1"),
                        get("gate_max_size_movie_gb", "100"),
                        get("gate_max_size_tv_gb", "200"),
                    ));
                    notify_on.set(get("notify_on_available", "1") == "1");
                    discord.set(get("notify_discord_webhook", ""));
                    ntfy.set(get("notify_ntfy_url", ""));
                    settings_loaded.set(true);
                }
                Err(e) => error.set(load_failed("the saved settings", &e)),
            }
        });
    });

    let save_gate = move || {
        gate_saving.set(true);
        gate_saved.set(false);
        gate_error.set(String::new());
        let clean = |v: &str, def: &str| match v.trim().parse::<i64>() {
            Ok(n) if n >= 0 => n.to_string(),
            _ => def.to_owned(),
        };
        let (a, b, c) = gate.get_untracked();
        let payload = (clean(&a, "1"), clean(&b, "100"), clean(&c, "200"));
        leptos::task::spawn_local(async move {
            let body = json!({ "gate_min_seeders": payload.0, "gate_max_size_movie_gb": payload.1, "gate_max_size_tv_gb": payload.2 });
            match api::write::<Value>(Method::Put, "/api/admin/settings", Some(body)).await {
                Ok(_) => {
                    gate.set(payload);
                    flash(gate_saved);
                }
                Err(e) => gate_error.set(format!("Save failed (HTTP {})", e.status)),
            }
            gate_saving.set(false);
        });
    };
    let save_notify = move || {
        notify_saving.set(true);
        notify_saved.set(false);
        notify_error.set(String::new());
        notify_msg.set(String::new());
        let (d, nt) = (
            discord.get_untracked().trim().to_owned(),
            ntfy.get_untracked().trim().to_owned(),
        );
        let on = notify_on.get_untracked();
        leptos::task::spawn_local(async move {
            let body = json!({ "notify_on_available": if on { "1" } else { "0" }, "notify_discord_webhook": d, "notify_ntfy_url": nt });
            match api::write::<Value>(Method::Put, "/api/admin/settings", Some(body)).await {
                Ok(_) => {
                    discord.set(d);
                    ntfy.set(nt);
                    flash(notify_saved);
                }
                Err(e) => notify_error.set(format!("Save failed (HTTP {})", e.status)),
            }
            notify_saving.set(false);
        });
    };
    let test_notify = move || {
        notify_testing.set(true);
        notify_msg.set(String::new());
        notify_error.set(String::new());
        leptos::task::spawn_local(async move {
            let msg = match api::post::<Value>("/api/admin/notify/test", json!({})).await {
                Err(e) if e.status == 0 => e.to_string(),
                Err(e) => {
                    if e.message.is_empty() {
                        format!("Test failed (HTTP {})", e.status)
                    } else {
                        e.message
                    }
                }
                Ok(d) => {
                    let parts: Vec<String> = d["results"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|r| {
                            format!(
                                "{}: {}",
                                s(r, "channel"),
                                if r["ok"].as_bool() == Some(true) {
                                    "sent ✓".to_owned()
                                } else {
                                    format!("failed ({})", r["error"].as_str().unwrap_or("error"))
                                }
                            )
                        })
                        .collect();
                    if parts.is_empty() {
                        "No channels configured.".into()
                    } else {
                        parts.join(" · ")
                    }
                }
            };
            notify_msg.set(msg);
            notify_testing.set(false);
        });
    };
    let scan_upgrades = move || {
        upgrade_scanning.set(true);
        upgrade_msg.set(String::new());
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/automation/upgrades", json!({})).await {
                Ok(d) => {
                    upgrade_msg.set(format!(
                        "Scanned {} movie(s), grabbed {} upgrade(s).",
                        n(&d, "scanned") as i64,
                        n(&d, "upgraded") as i64
                    ));
                    fetch_upgrades();
                }
                Err(e) => upgrade_msg.set(if e.message.is_empty() {
                    format!("Scan failed (HTTP {})", e.status)
                } else {
                    e.message
                }),
            }
            upgrade_scanning.set(false);
        });
    };
    let block_add = move || {
        block_error.set(String::new());
        let hash = block_hash.get_untracked().trim().to_owned();
        if hash.is_empty() {
            block_error.set("Info hash is required".into());
            return;
        }
        block_busy.set(true);
        let title = block_title.get_untracked().trim().to_owned();
        leptos::task::spawn_local(async move {
            let mut body = json!({ "infoHash": hash });
            if !title.is_empty() {
                body["title"] = json!(title);
            }
            match api::post::<Value>("/api/automation/blocklist", body).await {
                Ok(_) => {
                    block_hash.set(String::new());
                    block_title.set(String::new());
                    fetch_block();
                }
                Err(e) => block_error.set(if e.message.is_empty() {
                    format!("Block failed (HTTP {})", e.status)
                } else {
                    e.message
                }),
            }
            block_busy.set(false);
        });
    };
    let clicks = DoubleClick::new();
    let block_remove = move |hash: String| {
        if clicks.is_second() {
            return;
        }
        block_error.set(String::new());
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Delete,
                "/api/automation/blocklist",
                Some(json!({ "infoHash": hash })),
            )
            .await
            {
                Ok(_) => fetch_block(),
                Err(e) => block_error.set(format!("Unblock failed (HTTP {})", e.status)),
            }
        });
    };
    let delete_item = move |id: i64, title: String| {
        if !crate::browser::confirm(&format!(
            "Delete \"{title}\" from monitoring? This cannot be undone."
        )) {
            return;
        }
        leptos::task::spawn_local(async move {
            match api::write::<Value>(Method::Delete, format!("/api/automation/items/{id}"), None)
                .await
            {
                Ok(_) => fetch_items(),
                Err(_) => error.set("Failed to delete item".into()),
            }
        });
    };
    let close_modal = move || {
        modal.set(false);
        f_error.set(String::new());
        f_title.set(String::new());
        f_type.set("movie");
        f_year.set(String::new());
        f_profile.set(String::new());
        f_tmdb.set(String::new());
        f_root.set(String::new());
    };
    let create = move || {
        f_error.set(String::new());
        let title = f_title.get_untracked().trim().to_owned();
        if title.is_empty() {
            f_error.set("Title is required".into());
            return;
        }
        creating.set(true);
        let int = |v: String| v.trim().parse::<i64>().ok();
        let mut body = json!({ "title": title, "type": f_type.get_untracked() });
        if let Some(y) = int(f_year.get_untracked()) {
            body["year"] = json!(y);
        }
        if let Some(p) = int(f_profile.get_untracked()) {
            body["quality_profile_id"] = json!(p);
        }
        if let Some(t) = int(f_tmdb.get_untracked()) {
            body["tmdb_id"] = json!(t);
        }
        let root = f_root.get_untracked();
        if !root.is_empty() {
            body["root_path"] = json!(root);
        }
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/automation/items", body).await {
                Ok(_) => {
                    close_modal();
                    fetch_items();
                }
                Err(e) => f_error.set(if e.message.is_empty() {
                    "Failed to add item".into()
                } else {
                    e.message
                }),
            }
            creating.set(false);
        });
    };
    let profile_name = move |id: i64| {
        profiles
            .with(|l| {
                l.iter()
                    .find(|p| n(p, "id") as i64 == id)
                    .map(|p| s(p, "name"))
            })
            .unwrap_or_else(|| format!("#{id}"))
    };
    let gate_input = move |label: &'static str,
                           hint: &'static str,
                           get: fn(&(String, String, String)) -> String,
                           set: fn(&mut (String, String, String), String)| {
        view! {
            <label class="flex flex-col gap-1">
                <span class="text-xs text-muted-foreground">{label}</span>
                <input type="number" min="0" prop:value=move || gate.with(get) on:input=move |ev| { let v = event_target_value(&ev); gate.update(|g| set(g, v)); } class=INPUT />
                <span class="text-[11px] text-muted-foreground">{hint}</span>
            </label>
        }
    };

    view! {
        <AdminLayout title="Automation">
            <div class="space-y-8">
                {move || grab_target.get().map(|t| view! {
                    <GrabConfirm target=t on_close=Callback::new(move |_| grab_target.set(None)) on_grabbed=Callback::new(move |_| { fetch_items(); fetch_history(); }) />
                })}
                <h1 class="text-2xl font-bold text-foreground">"Download Automation"</h1>
                {move || (!error.get().is_empty()).then(|| view! {
                    <div class="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-400 light:text-red-700">{error.get()}<button on:click=move |_| error.set(String::new()) class="ml-3 underline text-xs">"dismiss"</button></div>
                })}

                <section>
                    {section_head(icons::sliders_horizontal("h-4 w-4 text-muted-foreground").into_any(), "Grab Gates")}
                    <div class="rounded-xl border border-border bg-card p-5 space-y-4">
                        <p class="text-xs text-muted-foreground">"Hard limits applied to every " <span class="font-medium text-foreground">"automatic"</span> " grab. A release that fails any gate is never auto-grabbed (the interactive picker can still override it)."</p>
                        <div class="grid gap-4 sm:grid-cols-3">
                            {gate_input("Minimum seeders", "Below this is gated as “dead”. Default 1.", |g| g.0.clone(), |g, v| g.0 = v)}
                            {gate_input("Max movie size (GB)", "0 disables the cap. Default 100.", |g| g.1.clone(), |g, v| g.1 = v)}
                            {gate_input("Max TV size (GB)", "0 disables the cap. Default 200.", |g| g.2.clone(), |g, v| g.2 = v)}
                        </div>
                        <div class="flex items-center gap-3">
                            <button on:click=move |_| save_gate() disabled=move || gate_saving.get() || !settings_loaded.get() class=PRIMARY>{move || if gate_saving.get() { "Saving…" } else { "Save gates" }}</button>
                            <p aria-live="polite" class="text-sm">
                                <Show when=move || gate_saved.get()><span class="text-green-400 light:text-green-700">"Saved."</span></Show>
                                {move || (!gate_error.get().is_empty()).then(|| view! { <span class="text-red-400 light:text-red-700">{gate_error.get()}</span> })}
                            </p>
                        </div>
                    </div>
                </section>

                <section>
                    {section_head(icons::bell("h-4 w-4 text-muted-foreground").into_any(), "Notifications")}
                    <div class="rounded-xl border border-border bg-card p-5 space-y-4">
                        <p class="text-xs text-muted-foreground">"Sent when a requested item becomes " <span class="font-medium text-foreground">"available"</span> " in the library. Configure a Discord webhook and/or an ntfy topic; leave a field blank to disable that channel."</p>
                        <label class="flex items-center gap-2">
                            <input type="checkbox" bind:checked=notify_on class="h-4 w-4 rounded border-border" />
                            <span class="text-sm text-foreground">"Notify when requested media becomes available"</span>
                        </label>
                        <label class="flex flex-col gap-1">
                            <span class="text-xs text-muted-foreground">"Discord webhook URL"</span>
                            <input type="url" placeholder="https://discord.com/api/webhooks/…" bind:value=discord class=INPUT />
                        </label>
                        <label class="flex flex-col gap-1">
                            <span class="text-xs text-muted-foreground">"ntfy topic URL"</span>
                            <input type="url" placeholder="https://ntfy.sh/your-topic" bind:value=ntfy class=INPUT />
                            <span class="text-[11px] text-muted-foreground">"Full URL including the topic, e.g. https://ntfy.sh/minime-media."</span>
                        </label>
                        <div class="flex flex-wrap items-center gap-3">
                            <button on:click=move |_| save_notify() disabled=move || notify_saving.get() || !settings_loaded.get() class=PRIMARY>{move || if notify_saving.get() { "Saving…" } else { "Save notifications" }}</button>
                            <button on:click=move |_| test_notify() disabled=move || notify_testing.get() class="rounded-lg border border-border bg-background px-4 py-2 text-sm font-medium text-foreground hover:bg-accent disabled:opacity-50">{move || if notify_testing.get() { "Sending…" } else { "Send test" }}</button>
                            <p aria-live="polite" class="text-sm">
                                <Show when=move || notify_saved.get()><span class="text-green-400 light:text-green-700">"Saved."</span></Show>
                                {move || (!notify_error.get().is_empty()).then(|| view! { <span class="text-red-400 light:text-red-700">{notify_error.get()}</span> })}
                                {move || (!notify_msg.get().is_empty()).then(|| view! { <span class="text-muted-foreground">{notify_msg.get()}</span> })}
                            </p>
                        </div>
                    </div>
                </section>

                <section>
                    {section_head(icons::arrow_up_circle("h-4 w-4 text-muted-foreground").into_any(), "Upgrades")}
                    <div class="rounded-xl border border-border bg-card p-5 space-y-4">
                        <p class="text-xs text-muted-foreground">"Imported " <span class="font-medium text-foreground">"movies"</span> " whose quality profile allows upgrades and whose release is still below the profile cutoff are re-searched every 6 hours; a strictly-better release is grabbed and swapped in. (TV upgrades are not yet supported.)"</p>
                        <div class="flex flex-wrap items-center gap-3">
                            <button on:click=move |_| scan_upgrades() disabled=move || upgrade_scanning.get() class=PRIMARY>{move || if upgrade_scanning.get() { "Scanning…" } else { "Scan for upgrades now" }}</button>
                            <p aria-live="polite" class="text-sm text-muted-foreground">{move || upgrade_msg.get()}</p>
                        </div>
                        {move || {
                            let list = upgrades.get();
                            (!list.is_empty()).then(|| view! {
                                <div class="overflow-x-auto">
                                    <table class="w-full text-sm">
                                        <thead><tr class="text-left text-xs text-muted-foreground border-b border-border"><th class="py-2 pr-3">"Title"</th><th class="py-2 pr-3">"Upgrade release"</th><th class="py-2 pr-3">"Status"</th><th class="py-2 pr-3">"When"</th></tr></thead>
                                        <tbody>
                                            {list.into_iter().map(|u| {
                                                let st = s(&u, "status");
                                                let rel_name = s(&u, "new_release");
                                                view! {
                                                    <tr class="border-b border-border/50">
                                                        <td class="py-2 pr-3 text-foreground">{u["title"].as_str().map(str::to_owned).unwrap_or_else(|| format!("item {}", n(&u, "item_id") as i64))}</td>
                                                        <td class="py-2 pr-3 text-muted-foreground truncate max-w-xs" title=rel_name.clone()>{rel_name.clone()}</td>
                                                        <td class="py-2 pr-3"><span class=match st.as_str() { "completed" => "text-green-400 light:text-green-700", "failed" => "text-red-400 light:text-red-700", _ => "text-yellow-400 light:text-yellow-800" }>{st.clone()}</span></td>
                                                        <td class="py-2 pr-3 text-muted-foreground">{rel(n(&u, "created_at") as i64)}</td>
                                                    </tr>
                                                }
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                </div>
                            })
                        }}
                    </div>
                </section>

                <section>
                    <div class="flex items-center justify-between mb-3">
                        <h2 class="text-lg font-semibold text-foreground">{move || if loading_items.get() { "Monitored Items ".to_owned() } else { counted("Monitored Items", items_failed.get(), items.get().len()) }}</h2>
                        <button on:click=move |_| modal.set(true) class="flex items-center gap-1.5 rounded-lg bg-primary px-3 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90">{icons::plus("h-4 w-4")}"Add Item"</button>
                    </div>
                    {move || if loading_items.get() {
                        icons::loader2("h-5 w-5 animate-spin text-muted-foreground").into_any()
                    } else {
                        let list = items.get();
                        let empty = list.is_empty();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm">
                                    <thead><tr class="border-b border-border">{["Title", "Type", "Year", "Status", "Quality Profile", "Last Search", "Actions"].into_iter().map(|h| view! { <th class="px-4 py-2 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}</tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {list.into_iter().map(|item| {
                                            let id = n(&item, "id") as i64;
                                            let title = s(&item, "title");
                                            let kind = s(&item, "type");
                                            let status = s(&item, "status");
                                            let tmdb = item["tmdb_id"].as_i64();
                                            let last = item["last_searched_at"].as_i64();
                                            let selected = !item["last_selected_hash"].is_null();
                                            let reason = item["last_skip_reason"].as_str().map(str::to_owned);
                                            let last_view = match (last, selected, reason) {
                                                (None, _, _) => view! { <span class="text-xs text-muted-foreground">"Never"</span> }.into_any(),
                                                (Some(_), true, _) => view! { <span class="inline-flex rounded-full px-2 py-0.5 text-xs font-medium bg-green-500/20 text-green-400 light:text-green-700 border border-green-500/30">"Grabbed"</span> }.into_any(),
                                                (Some(t), false, Some(r)) => {
                                                    let (label, cls) = skip_reason(&r);
                                                    view! { <span class=format!("inline-flex rounded-full px-2 py-0.5 text-xs font-medium {cls}") title=rel(t)>{if label.is_empty() { r.clone() } else { label.to_owned() }}</span> }.into_any()
                                                }
                                                _ => view! { <span class="text-xs text-muted-foreground">"—"</span> }.into_any(),
                                            };
                                            let target = tmdb.map(|t| GrabTarget {
                                                item_id: Some(id), tmdb_id: t, media_type: kind.clone(), title: title.clone(), year: item["year"].as_i64(), poster_path: None, overview: None, allow_regrab: true,
                                            });
                                            let t2 = title.clone();
                                            view! {
                                                <tr>
                                                    <td class="px-4 py-2 font-medium text-foreground">{title.clone()}</td>
                                                    <td class="px-4 py-2"><span class=format!("inline-flex rounded-full px-2 py-0.5 text-xs font-medium {}", type_badge(&kind))>{kind.clone()}</span></td>
                                                    <td class="px-4 py-2 text-muted-foreground">{item["year"].as_i64().map(|y| y.to_string()).unwrap_or_else(|| "—".into())}</td>
                                                    <td class="px-4 py-2"><span class=format!("inline-flex rounded-full px-2 py-0.5 text-xs font-medium {}", status_badge(&status))>{status.clone()}</span></td>
                                                    <td class="px-4 py-2 text-muted-foreground">{profile_name(n(&item, "quality_profile_id") as i64)}</td>
                                                    <td class="px-4 py-2">{last_view}</td>
                                                    <td class="px-4 py-2">
                                                        <div class="flex items-center gap-1">
                                                            <button
                                                                on:click={let target = target.clone(); move |_| if let Some(t) = target.clone() { grab_target.set(Some(t)) }}
                                                                disabled=tmdb.is_none()
                                                                title=tmdb.is_none().then_some("No TMDB match — cannot open grab confirmation")
                                                                class="flex items-center gap-1 rounded px-2 py-1 text-xs font-medium transition-colors bg-primary/10 hover:bg-primary/20 text-primary disabled:opacity-50"
                                                            >
                                                                {icons::play("h-3 w-3")}"Grab Now"
                                                            </button>
                                                            <button on:click=move |_| delete_item(id, t2.clone()) class="rounded p-1 hover:bg-red-500/20 text-red-400 light:text-red-700" title="Delete">{icons::trash2("h-3 w-3")}</button>
                                                        </div>
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                        {empty.then(|| view! { <tr><td colspan="7" class="px-4 py-8 text-center text-muted-foreground">{empty_text(items_failed.get(), "No monitored items. Add one to get started.")}</td></tr> })}
                                    </tbody>
                                </table>
                            </div>
                        }
                            .into_any()
                    }}
                </section>

                <section>
                    <h2 class="text-lg font-semibold text-foreground mb-3">{move || if loading_history.get() { "Recent Grabs ".to_owned() } else { counted("Recent Grabs", history_failed.get(), history.get().len()) }}</h2>
                    {move || if loading_history.get() {
                        icons::loader2("h-5 w-5 animate-spin text-muted-foreground").into_any()
                    } else {
                        let all = history.get();
                        let total = all.len();
                        let shown: Vec<Value> = if show_all.get() { all } else { all.into_iter().take(20).collect() };
                        let its = items.get();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm">
                                    <thead><tr class="border-b border-border">{["Release Title", "Indexer", "Item", "Grabbed", "Status"].into_iter().map(|h| view! { <th class="px-4 py-2 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}</tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {shown.into_iter().map(|g| {
                                            let item_id = n(&g, "item_id") as i64;
                                            let linked = its.iter().find(|i| n(i, "id") as i64 == item_id).map(|i| s(i, "title"));
                                            let rt = s(&g, "release_title");
                                            let st = s(&g, "import_status");
                                            let cls = match st.as_str() { "pending" | "imported" | "failed" => status_badge(&st), _ => "bg-muted text-muted-foreground border border-border" };
                                            view! {
                                                <tr>
                                                    <td class="px-4 py-2 font-mono text-xs text-foreground max-w-xs truncate" title=rt.clone()>{rt.clone()}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{s(&g, "indexer")}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{match linked { Some(t) => t.into_any(), None => view! { <span class="opacity-50">{format!("#{item_id}")}</span> }.into_any() }}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{rel(n(&g, "grabbed_at") as i64)}</td>
                                                    <td class="px-4 py-2"><span class=format!("inline-flex rounded-full px-2 py-0.5 text-xs font-medium {cls}")>{st.clone()}</span></td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                        {(total == 0).then(|| view! { <tr><td colspan="5" class="px-4 py-8 text-center text-muted-foreground">{empty_text(history_failed.get(), "No grabs recorded yet.")}</td></tr> })}
                                    </tbody>
                                </table>
                            </div>
                            {(total > 20).then(|| view! {
                                <button on:click=move |_| show_all.update(|v| *v = !*v) class="mt-2 flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground">
                                    {move || if show_all.get() { view! { {icons::chevron_up("h-3 w-3")}"Show less" }.into_any() } else { view! { {icons::chevron_down("h-3 w-3")}{format!("Show all {total} grabs")} }.into_any() }}
                                </button>
                            })}
                        }
                            .into_any()
                    }}
                </section>

                <section>
                    {section_head(icons::ban("h-4 w-4 text-muted-foreground").into_any(), move || if loading_block.get() { "Blocklist ".to_owned() } else { counted("Blocklist", block_failed.get(), blocklist.get().len()) })}
                    <p class="mb-3 text-xs text-muted-foreground">"Releases here are never auto-grabbed. The reaper adds dead torrents automatically (stuck metadata with no peers, or a stalled/errored download), then re-searches the item for the next-best release; you can also block a hash by hand or remove one to allow it again."</p>
                    {move || (!block_error.get().is_empty()).then(|| view! {
                        <div class="mb-3 rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-2 text-sm text-red-400 light:text-red-700">{block_error.get()}<button on:click=move |_| block_error.set(String::new()) class="ml-3 underline text-xs">"dismiss"</button></div>
                    })}
                    <form class="mb-3 flex flex-col gap-2 sm:flex-row" on:submit=move |ev| { ev.prevent_default(); block_add(); }>
                        <input bind:value=block_hash placeholder="Info hash to block" class="flex-1 rounded-lg border border-border bg-background px-3 py-2 text-sm font-mono focus:outline-none focus:ring-1 focus:ring-primary" />
                        <input bind:value=block_title placeholder="Label (optional)" class="flex-1 rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary" />
                        <button type="submit" disabled=move || block_busy.get() class="flex items-center justify-center gap-1.5 rounded-lg bg-primary px-3 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50">
                            {move || if block_busy.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::ban("h-4 w-4").into_any() }}"Block"
                        </button>
                    </form>
                    {move || if loading_block.get() {
                        icons::loader2("h-5 w-5 animate-spin text-muted-foreground").into_any()
                    } else {
                        let list = blocklist.get();
                        let empty = list.is_empty();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm">
                                    <thead><tr class="border-b border-border">{["Info Hash", "Title", "Reason", "Blocked", ""].into_iter().map(|h| view! { <th class="px-4 py-2 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}</tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {list.into_iter().map(|r| {
                                            let hash = s(&r, "info_hash");
                                            let title = r["title"].as_str().map(str::to_owned);
                                            let h2 = hash.clone();
                                            let label = title.clone().unwrap_or_else(|| hash.clone());
                                            view! {
                                                <tr>
                                                    <td class="px-4 py-2 font-mono text-xs text-foreground max-w-[12rem] truncate" title=hash.clone()>{hash.clone()}</td>
                                                    <td class="px-4 py-2 text-muted-foreground max-w-xs truncate" title=title.clone().unwrap_or_default()>{title.clone().unwrap_or_else(|| "—".into())}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{r["reason"].as_str().unwrap_or("—").to_owned()}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{rel(n(&r, "blocked_at") as i64)}</td>
                                                    <td class="px-4 py-2 text-right">
                                                        <button on:click=move |_| block_remove(h2.clone()) class="rounded p-1 hover:bg-muted text-muted-foreground hover:text-foreground" title="Remove from blocklist (allow again)" aria-label=format!("Unblock {label}")>{icons::trash2("h-3.5 w-3.5")}</button>
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                        {empty.then(|| view! { <tr><td colspan="5" class="px-4 py-8 text-center text-muted-foreground">{empty_text(block_failed.get(), "Nothing blocklisted.")}</td></tr> })}
                                    </tbody>
                                </table>
                            </div>
                        }
                            .into_any()
                    }}
                </section>

                <ImportLists profiles=profiles />

                <Show when=move || modal.get()>
                    <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4">
                        <div use:focus_trap=Callback::new(move |_| close_modal()) role="dialog" aria-modal="true" aria-labelledby="add-item-title" class="w-full max-w-md rounded-xl border border-border bg-card p-6 shadow-xl">
                            <div class="flex items-center justify-between mb-5">
                                <h2 id="add-item-title" class="text-lg font-semibold">"Add Monitored Item"</h2>
                                <button on:click=move |_| close_modal() class="rounded p-1 hover:bg-muted" aria-label="Close">{icons::x("h-4 w-4")}</button>
                            </div>
                            <form class="space-y-4" on:submit=move |ev| { ev.prevent_default(); create(); }>
                                <div>
                                    <label class="block text-xs text-muted-foreground mb-1">"Title " <span class="text-red-400 light:text-red-700">"*"</span></label>
                                    <input bind:value=f_title placeholder="e.g. The Matrix" class=INPUT />
                                    {move || { let e = f_error.get(); e.to_lowercase().contains("title").then(|| view! { <p class="mt-1 text-xs text-red-400 light:text-red-700">{e.clone()}</p> }) }}
                                </div>
                                <div>
                                    <label class="block text-xs text-muted-foreground mb-2">"Type"</label>
                                    <div class="flex gap-4">
                                        {[("movie", "Movie"), ("tv", "TV Show")].into_iter().map(|(v, l)| view! {
                                            <label class="flex items-center gap-2 cursor-pointer">
                                                <input type="radio" name="type" value=v prop:checked=move || f_type.get() == v on:change=move |_| f_type.set(v) class="accent-primary" />
                                                <span class="text-sm capitalize">{l}</span>
                                            </label>
                                        }).collect_view()}
                                    </div>
                                </div>
                                <div class="grid grid-cols-2 gap-3">
                                    <div><label class="block text-xs text-muted-foreground mb-1">"Year (optional)"</label><input type="number" bind:value=f_year placeholder="2024" min="1900" max="2100" class=INPUT /></div>
                                    <div><label class="block text-xs text-muted-foreground mb-1">"TMDB ID (optional)"</label><input type="number" bind:value=f_tmdb placeholder="603" class=INPUT /></div>
                                </div>
                                <div>
                                    <label class="block text-xs text-muted-foreground mb-1">"Quality Profile"</label>
                                    <select on:change=move |ev| f_profile.set(event_target_value(&ev)) class="w-full rounded-lg border border-border bg-card px-3 py-2 text-sm focus:outline-none">
                                        <option value="">"Default (Any)"</option>
                                        {move || profiles.get().into_iter().map(|p| view! { <option value=(n(&p, "id") as i64).to_string()>{s(&p, "name")}</option> }).collect_view()}
                                    </select>
                                </div>
                                <div><label class="block text-xs text-muted-foreground mb-1">"Root Path (optional)"</label><input bind:value=f_root placeholder="/media/movies" class=INPUT /></div>
                                {move || { let e = f_error.get(); (!e.is_empty() && !e.to_lowercase().contains("title")).then(|| view! { <p class="text-xs text-red-400 light:text-red-700">{e.clone()}</p> }) }}
                                <div class="flex justify-end gap-2 pt-1">
                                    <button type="button" on:click=move |_| close_modal() class="rounded-lg border border-border px-4 py-2 text-sm hover:bg-muted">"Cancel"</button>
                                    <button type="submit" disabled=move || creating.get() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50">
                                        {move || creating.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}"Add Item"
                                    </button>
                                </div>
                            </form>
                        </div>
                    </div>
                </Show>
            </div>
        </AdminLayout>
    }
}

const SMALL: &str = "rounded-md border border-border bg-background px-2.5 py-1.5 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-1 focus:ring-ring";

#[component]
fn ImportLists(profiles: RwSignal<Vec<Value>>) -> impl IntoView {
    let lists = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let busy = RwSignal::new(None::<i64>);
    let name = RwSignal::new(String::new());
    let list_type = RwSignal::new("trakt".to_owned());
    let url = RwSignal::new(String::new());
    let media_type = RwSignal::new("movie".to_owned());
    let profile_id = RwSignal::new(1i64);
    let form_error = RwSignal::new(None::<String>);
    let sync_msg = RwSignal::new(None::<String>);
    let trakt = RwSignal::new(String::new());
    let trakt_saved = RwSignal::new(false);
    let trakt_loaded = RwSignal::new(false);
    let adding = RwSignal::new(false);
    let failed = RwSignal::new(None::<String>);
    let fetch = move || {
        loading.set(true);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/automation/import-lists").await {
                Ok(d) => {
                    let _ = lists.try_set(d["lists"].as_array().cloned().unwrap_or_default());
                    let _ = failed.try_set(None);
                }
                Err(e) => {
                    let _ = failed.try_set(Some(load_failed("the import lists", &e)));
                }
            }
            let _ = loading.try_set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            fetch();
            leptos::task::spawn_local(async move {
                if let Ok(d) = api::get::<Value>("/api/admin/settings").await {
                    if let Some(id) = d["trakt_client_id"].as_str() {
                        trakt.set(id.to_owned());
                    }
                    trakt_loaded.set(true);
                }
            });
        }
    });
    let save_trakt = move || {
        leptos::task::spawn_local(async move {
            form_error.set(None);
            match api::write::<Value>(
                Method::Put,
                "/api/admin/settings",
                Some(json!({ "trakt_client_id": trakt.get_untracked().trim() })),
            )
            .await
            {
                Ok(_) => {
                    trakt_saved.set(true);
                    crate::browser::after(1800, move || {
                        let _ = trakt_saved.try_set(false);
                    });
                }
                Err(e) => form_error.set(Some(action_failed("save the client ID", &e))),
            }
        });
    };
    let add = move || {
        form_error.set(None);
        let (nm, u) = (name.get_untracked(), url.get_untracked());
        if nm.trim().is_empty() || u.trim().is_empty() {
            form_error.set(Some("Name and URL are required".into()));
            return;
        }
        let body = json!({ "name": nm, "listType": list_type.get_untracked(), "url": u, "mediaType": media_type.get_untracked(), "qualityProfileId": profile_id.get_untracked() });
        adding.set(true);
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/automation/import-lists", body).await {
                Ok(_) => {
                    name.set(String::new());
                    url.set(String::new());
                    fetch();
                }
                Err(e) => form_error.set(Some(if e.message.is_empty() {
                    "Failed to add list".into()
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
                format!("/api/automation/import-lists/{id}"),
                Some(json!({ "enabled": !enabled })),
            )
            .await
            {
                sync_msg.set(Some(action_failed("change the list", &e)));
            }
            busy.set(None);
            fetch();
        });
    };
    let sync = move |id: i64, nm: String| {
        busy.set(Some(id));
        sync_msg.set(None);
        leptos::task::spawn_local(async move {
            let msg = match api::post::<Value>(
                format!("/api/automation/import-lists/{id}/sync"),
                json!({}),
            )
            .await
            {
                Ok(d) => match d["error"].as_str() {
                    Some(e) => format!("{nm}: {e}"),
                    None => format!(
                        "{nm}: added {} of {} seen",
                        d["added"].as_i64().unwrap_or(0),
                        d["seen"].as_i64().unwrap_or(0)
                    ),
                },
                Err(e) => format!(
                    "{nm}: {}",
                    if e.message.is_empty() {
                        "added 0 of 0 seen".to_owned()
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
    let delete = move |id: i64, nm: String| {
        if !crate::browser::confirm(&format!(
            "Delete import list \"{nm}\"? Titles already added stay in the library."
        )) {
            return;
        }
        busy.set(Some(id));
        leptos::task::spawn_local(async move {
            if let Err(e) = api::write::<Value>(
                Method::Delete,
                format!("/api/automation/import-lists/{id}"),
                None,
            )
            .await
            {
                sync_msg.set(Some(action_failed("delete the list", &e)));
            }
            busy.set(None);
            fetch();
        });
    };
    view! {
        <section class="rounded-xl border border-border bg-card p-5">
            <div class="flex items-center gap-2 mb-1">{icons::list_plus("h-5 w-5 text-muted-foreground")}<h2 class="text-lg font-semibold text-foreground">"Import Lists"</h2></div>
            <p class="text-xs text-muted-foreground mb-4">"Auto-add titles from a Trakt list or RSS feed. Every add is long-term (never auto-deleted)."</p>
            <div class="mb-4 flex flex-wrap items-end gap-2">
                <div class="flex flex-col">
                    <label class="text-xs text-muted-foreground mb-1">"Trakt client ID (for Trakt lists)"</label>
                    <input bind:value=trakt placeholder="trakt-api client id" class=format!("{SMALL} w-72") />
                </div>
                <button on:click=move |_| save_trakt() disabled=move || !trakt_loaded.get() class="rounded-md px-3 py-1.5 text-sm bg-secondary text-secondary-foreground hover:opacity-90">{move || if trakt_saved.get() { "Saved" } else { "Save" }}</button>
            </div>
            <div class="mb-4 flex flex-wrap items-end gap-2">
                <input bind:value=name placeholder="List name" class=format!("{SMALL} w-40") />
                <select on:change=move |ev| list_type.set(event_target_value(&ev)) class=SMALL><option value="trakt">"Trakt"</option><option value="rss">"RSS"</option></select>
                <input bind:value=url placeholder=move || if list_type.get() == "trakt" { "https://api.trakt.tv/users/…/items" } else { "https://…/feed.xml" } class=format!("{SMALL} flex-1 min-w-[16rem]") />
                <Show when=move || list_type.get() == "rss">
                    <select on:change=move |ev| media_type.set(event_target_value(&ev)) class=SMALL title="RSS items resolve to this media type"><option value="movie">"Movies"</option><option value="tv">"TV"</option></select>
                </Show>
                <select on:change=move |ev| profile_id.set(event_target_value(&ev).parse().unwrap_or(1)) class=SMALL title="Quality profile">
                    {move || profiles.get().into_iter().map(|p| { let id = n(&p, "id") as i64; view! { <option value=id.to_string() selected=move || profile_id.get() == id>{s(&p, "name")}</option> } }).collect_view()}
                </select>
                <button on:click=move |_| add() disabled=move || adding.get() class="inline-flex items-center gap-1 rounded-md px-3 py-1.5 text-sm bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50">{icons::plus("h-4 w-4")}" Add"</button>
            </div>
            {move || form_error.get().map(|e| view! { <p class="mb-3 text-xs text-destructive">{e}</p> })}
            {move || sync_msg.get().map(|m| view! { <p class="mb-3 text-xs text-muted-foreground">{m}</p> })}
            {move || {
                if loading.get() {
                    return icons::loader2("h-5 w-5 animate-spin text-muted-foreground").into_any();
                }
                if let Some(message) = failed.get() {
                    return view! { <crate::ui::LoadError message=message on_retry=Callback::new(move |_| fetch()) /> }.into_any();
                }
                let all = lists.get();
                if all.is_empty() {
                    return view! { <p class="text-sm text-muted-foreground">"No import lists configured."</p> }.into_any();
                }
                view! {
                    <div class="divide-y divide-border">
                        {all.into_iter().map(|l| {
                            let id = n(&l, "id") as i64;
                            let nm = s(&l, "name");
                            let enabled = n(&l, "enabled") != 0.0;
                            let err = s(&l, "last_error");
                            let synced = l["last_sync_at"].as_i64().filter(|t| *t != 0).map(|t| format!(" · synced {}", crate::ui::local_date_time(t))).unwrap_or_else(|| " · never synced".into());
                            let is_busy = move || busy.get() == Some(id);
                            let (n1, n2) = (nm.clone(), nm.clone());
                            view! {
                                <div class="flex items-center gap-3 py-2.5">
                                    <button on:click=move |_| toggle(id, enabled) disabled=is_busy title=if enabled { "Enabled — click to disable" } else { "Disabled — click to enable" } class=format!("shrink-0 rounded-full px-2 py-0.5 text-xs font-medium {}", if enabled { "bg-primary/20 text-primary" } else { "bg-muted text-muted-foreground" })>{if enabled { "On" } else { "Off" }}</button>
                                    <div class="min-w-0 flex-1">
                                        <p class="text-sm font-medium text-foreground truncate">{nm.clone()} " " <span class="text-xs uppercase text-muted-foreground">{s(&l, "list_type")}</span></p>
                                        <p class="text-xs text-muted-foreground truncate">{s(&l, "url")}</p>
                                        <p class="text-xs text-muted-foreground">{format!("added {}{synced}", n(&l, "added_count") as i64)}{(!err.is_empty()).then(|| view! { <span class="text-destructive">{format!(" · {err}")}</span> })}</p>
                                    </div>
                                    <button on:click=move |_| sync(id, n1.clone()) disabled=is_busy class="shrink-0 rounded-md p-1.5 text-muted-foreground hover:text-foreground hover:bg-accent" title="Sync now">
                                        {move || if is_busy() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::refresh_cw("h-4 w-4").into_any() }}
                                    </button>
                                    <button on:click=move |_| delete(id, n2.clone()) disabled=is_busy class="shrink-0 rounded-md p-1.5 text-muted-foreground hover:text-destructive hover:bg-accent" title="Delete list">{icons::trash2("h-4 w-4")}</button>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }
                    .into_any()
            }}
        </section>
    }
}

#[component]
pub fn Bridge() -> impl IntoView {
    let items = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let syncing = RwSignal::new(false);
    let sync_result = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let failed = RwSignal::new(false);
    let fetch = move || {
        loading.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Vec<Value>>("/api/automation/bridge").await {
                Ok(l) => {
                    let _ = items.try_set(l);
                    let _ = failed.try_set(false);
                }
                Err(e) => {
                    let _ = failed.try_set(true);
                    let _ = error.try_set(Some(if e.status == 0 {
                        e.message
                    } else {
                        format!("Error: HTTP {}", e.status)
                    }));
                }
            }
            let _ = loading.try_set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            fetch();
        }
    });
    let sync = move || {
        syncing.set(true);
        sync_result.set(None);
        leptos::task::spawn_local(async move {
            let msg = match api::post::<Value>("/api/automation/sync", json!({})).await {
                Ok(d) => {
                    let c = d["updated"].as_i64().unwrap_or(0);
                    if c > 0 {
                        format!("{c} item{} updated", if c == 1 { "" } else { "s" })
                    } else {
                        "Nothing new found".into()
                    }
                }
                Err(e) => format!(
                    "Error: {}",
                    if e.message.is_empty() {
                        "Unknown error".to_owned()
                    } else {
                        e.message
                    }
                ),
            };
            sync_result.set(Some(msg));
            fetch();
            syncing.set(false);
        });
    };
    let count = move |st: Option<&'static str>| {
        move || {
            if failed.get() {
                return "—".to_owned();
            }
            items.with(|l| {
                l.iter()
                    .filter(|i| st.is_none_or(|st| s(i, "status") == st))
                    .count()
                    .to_string()
            })
        }
    };
    view! {
        <AdminLayout title="Request Bridge">
            <div class="space-y-6">
                <div class="flex items-center justify-between gap-4">
                    <h1 class="text-2xl font-bold text-foreground">"Request Bridge"</h1>
                    <div class="flex items-center gap-2">
                        {move || sync_result.get().map(|m| view! { <span class="text-sm text-muted-foreground">{m}</span> })}
                        <button on:click=move |_| sync() disabled=move || syncing.get() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50">
                            {move || syncing.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}"Check Availability Now"
                        </button>
                        <button on:click=move |_| fetch() disabled=move || loading.get() class="flex items-center gap-2 rounded-lg border border-border bg-card px-3 py-2 text-sm font-medium text-foreground hover:bg-muted disabled:opacity-50">
                            {move || icons::refresh_cw(if loading.get() { "h-4 w-4 animate-spin" } else { "h-4 w-4" })}
                        </button>
                    </div>
                </div>
                <div class="grid grid-cols-2 sm:grid-cols-4 gap-3">
                    {[("Total", None, "text-foreground"), ("Wanted", Some("wanted"), "text-yellow-400 light:text-yellow-800"), ("Grabbed", Some("grabbed"), "text-blue-400 light:text-blue-700"), ("Imported", Some("imported"), "text-green-400 light:text-green-700")].into_iter().map(|(label, st, colour)| view! {
                        <div class="rounded-xl border border-border bg-card p-4"><p class="text-xs text-muted-foreground mb-1">{label}</p><p class=format!("text-2xl font-bold {colour}")>{count(st)}</p></div>
                    }).collect_view()}
                </div>
                {move || error.get().map(|e| view! { <div class="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-400 light:text-red-700">{e}</div> })}
                <section>
                    {move || if loading.get() {
                        view! { <div class="flex items-center gap-2 text-muted-foreground">{icons::loader2("h-5 w-5 animate-spin")}<span class="text-sm">"Loading..."</span></div> }.into_any()
                    } else {
                        let list = items.get();
                        let empty = list.is_empty();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm">
                                    <thead><tr class="border-b border-border">{["Title", "Type", "TMDB", "Status", "Year", "Updated"].into_iter().map(|h| view! { <th class="px-4 py-3 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}</tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {list.into_iter().map(|i| {
                                            let kind = s(&i, "type");
                                            let tmdb = n(&i, "tmdb_id") as i64;
                                            let st = s(&i, "status");
                                            view! {
                                                <tr class="hover:bg-muted/40 transition-colors">
                                                    <td class="px-4 py-3 font-medium text-foreground">{s(&i, "title")}</td>
                                                    <td class="px-4 py-3"><span class=format!("inline-flex items-center rounded-full px-2 py-0.5 text-xs font-medium {}", type_badge(&kind))>{if kind == "movie" { "Movie" } else { "TV" }}</span></td>
                                                    <td class="px-4 py-3 text-muted-foreground"><a href=format!("https://www.themoviedb.org/{}/{tmdb}", if kind == "tv" { "tv" } else { "movie" }) target="_blank" rel="noopener noreferrer" class="hover:text-primary hover:underline">{tmdb}</a></td>
                                                    <td class="px-4 py-3"><span class=format!("inline-flex items-center rounded-full px-2 py-0.5 text-xs font-medium {}", if st == "failed" { "bg-muted text-muted-foreground border border-border" } else { status_badge(&st) })>{st.clone()}</span></td>
                                                    <td class="px-4 py-3 text-muted-foreground">{i["year"].as_i64().map(|y| y.to_string()).unwrap_or_else(|| "—".into())}</td>
                                                    <td class="px-4 py-3 text-muted-foreground">{rel(n(&i, "updated_at") as i64)}</td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                        {empty.then(|| view! { <tr><td colspan="6" class="px-4 py-8 text-center text-muted-foreground">{empty_text(failed.get(), "No bridged items yet. Approve a request to queue it here.")}</td></tr> })}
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
