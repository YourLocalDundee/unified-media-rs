//! `/admin` and its smaller pages: the shared admin menu, overview, requests (sends to
//! `/requests`), watch activity, audit log, server status, admin settings, user monitoring and the
//! media server.

use std::collections::BTreeSet;

use leptos::prelude::*;
use leptos_meta::Title;
use serde_json::{json, Value};

use crate::api::{self, Method};
use crate::grab::{n, s};
use crate::icons;
use crate::pages::AdminOnly;
use crate::ui::{
    fetch_in_browser, load_failed, local_date, local_date_time, local_time, Fetched, LoadError,
    Pager,
};

const NAV: [(&str, &str); 16] = [
    ("/admin", "Overview"),
    ("/admin/monitoring", "User Monitoring"),
    ("/admin/users", "User Management"),
    ("/admin/requests", "Requests"),
    ("/admin/activity", "Watch Activity"),
    ("/admin/audit", "Audit Log"),
    ("/admin/server", "Server Status"),
    ("/admin/indexers", "Indexers"),
    ("/admin/indexers/search", "Manual Search"),
    ("/admin/automation", "Automation"),
    ("/admin/automation/bridge", "Request Bridge"),
    ("/admin/subtitles", "Subtitles"),
    ("/admin/media-server", "Media Server"),
    ("/admin/quality-profiles", "Quality Profiles"),
    ("/admin/collections", "Collections"),
    ("/admin/settings", "Settings"),
];

/// The reference's admin layout: admins only, the side menu (a scrolling strip on phones).
#[component]
pub fn AdminLayout(title: &'static str, children: ChildrenFn) -> impl IntoView {
    let children = StoredValue::new(children);
    view! {
        <Title text=format!("{title} — Admin") />
        <AdminOnly>
            <div class="flex min-h-screen flex-col bg-background md:flex-row">
                <nav class="hidden md:flex w-48 flex-shrink-0 flex-col border-r border-border bg-card p-4 gap-1">
                    <p class="text-xs font-semibold text-muted-foreground uppercase tracking-wider mb-2 px-3">"Admin"</p>
                    {NAV.iter().map(|(href, label)| view! { <a href=*href class="rounded-lg px-3 py-2 text-sm font-medium text-foreground hover:bg-muted transition-colors">{*label}</a> }).collect_view()}
                </nav>
                // Inside the page's own scrolling area: fixed to the window it covered the site's
                // header, with search and the account menu under it.
                <div class="sticky -top-6 z-10 -mx-6 -mt-6 flex shrink-0 gap-1 overflow-x-auto border-b border-border bg-card px-4 md:hidden">
                    {NAV.iter().map(|(href, label)| view! { <a href=*href class="shrink-0 px-3 py-3 text-xs font-medium text-muted-foreground hover:text-foreground whitespace-nowrap">{*label}</a> }).collect_view()}
                </div>
                <main class="flex-1 min-w-0 py-6 md:p-8 md:pt-6">{children.with_value(|c| c())}</main>
            </div>
        </AdminOnly>
    }
}

/// Load a JSON page once in the browser, as the reference's admin pages did.
fn load_once(path: impl Fn() -> String + Send + Sync + 'static) -> Fetched<Value> {
    fetch_in_browser(path)
}

fn spinner() -> impl IntoView {
    icons::loader2("h-5 w-5 animate-spin text-muted-foreground")
}

// ----------------------------------------------------------------------------------------------
// Overview
// ----------------------------------------------------------------------------------------------

fn event_icon(kind: &str) -> &'static str {
    match kind {
        "login_success" => "✓",
        "login_failure" => "✗",
        "logout" => "→",
        "user_created" => "+",
        "user_suspended" => "⊘",
        "user_activated" => "◉",
        "password_changed" => "🔑",
        "watch_started" => "▶",
        "watch_completed" => "■",
        "admin_action" => "⚡",
        _ => "•",
    }
}

#[component]
pub fn AdminHome() -> impl IntoView {
    let data = load_once(|| "/api/admin/overview".to_owned());
    view! {
        <AdminLayout title="Overview">
            <Show when=move || data.get().is_some() fallback=spinner>
                {move || data.get().map(|r| match r {
                    Err(e) => view! { <LoadError message=load_failed("the overview", &e) on_retry=Callback::new(move |_| data.refetch()) /> }.into_any(),
                    Ok(d) => {
                        let most = d["mostWatched"].as_object().map(|m| m.get("series_title").and_then(Value::as_str).or_else(|| m.get("item_title").and_then(Value::as_str)).unwrap_or("—").to_owned()).unwrap_or_else(|| "—".into());
                        let stats = [
                            ("Total Users", (n(&d, "totalUsers") as i64).to_string()),
                            ("Active Today", (n(&d, "activeToday") as i64).to_string()),
                            ("Watch Hours", format!("{}h", (n(&d, "totalWatchSec") / 3600.0).round() as i64)),
                            ("Most Watched (30d)", most),
                        ];
                        let days = d["watchDays"].as_array().cloned().unwrap_or_default();
                        let max = days.iter().map(|x| n(x, "count")).fold(1.0f64, f64::max);
                        let sessions = d["activeSessions"].as_array().cloned().unwrap_or_default();
                        let audit = d["recentAudit"].as_array().cloned().unwrap_or_default();
                        view! {
                            <div class="space-y-8">
                                <h1 class="text-2xl font-bold text-foreground">"Overview"</h1>
                                <div class="grid grid-cols-2 lg:grid-cols-4 gap-4">
                                    {stats.into_iter().map(|(label, value)| view! {
                                        <div class="rounded-xl border border-border bg-card p-4">
                                            <p class="text-xs text-muted-foreground mb-1">{label}</p>
                                            <p class="text-2xl font-bold text-foreground truncate">{value}</p>
                                        </div>
                                    }).collect_view()}
                                </div>
                                {(!days.is_empty()).then(|| view! {
                                    <section>
                                        <h2 class="text-lg font-semibold text-foreground mb-3">"Watch Volume (14 days)"</h2>
                                        <div class="flex items-end gap-1 h-20 rounded-xl border border-border bg-card p-4">
                                            {days.iter().map(|x| { let c = n(x, "count"); view! { <div class="flex-1 bg-primary rounded-t min-w-[4px]" style=format!("height: {}%", c / max * 100.0) title=format!("{} watches", c as i64)></div> } }).collect_view()}
                                        </div>
                                    </section>
                                })}
                                {(!sessions.is_empty()).then(|| view! {
                                    <section>
                                        <h2 class="text-lg font-semibold text-foreground mb-3">{format!("Active Now ({})", sessions.len())}</h2>
                                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                            <table class="w-full text-sm">
                                                <thead><tr class="border-b border-border">
                                                    <th class="text-left px-4 py-2 text-muted-foreground font-medium">"User"</th>
                                                    <th class="text-left px-4 py-2 text-muted-foreground font-medium">"IP"</th>
                                                    <th class="text-left px-4 py-2 text-muted-foreground font-medium">"Last Seen"</th>
                                                </tr></thead>
                                                <tbody class="divide-y divide-border">
                                                    {sessions.iter().map(|x| view! {
                                                        <tr>
                                                            <td class="px-4 py-2 font-medium">{s(x, "username")}</td>
                                                            <td class="px-4 py-2 text-muted-foreground font-mono text-xs">{x["ip_address"].as_str().unwrap_or("—").to_owned()}</td>
                                                            <td class="px-4 py-2 text-muted-foreground">{crate::ui::date_long(n(x, "last_seen") as i64)}</td>
                                                        </tr>
                                                    }).collect_view()}
                                                </tbody>
                                            </table>
                                        </div>
                                    </section>
                                })}
                                <section>
                                    <h2 class="text-lg font-semibold text-foreground mb-3">"Recent Activity"</h2>
                                    <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                        <ul class="divide-y divide-border">
                                            {audit.iter().map(|e| {
                                                let kind = s(e, "event_type");
                                                view! {
                                                    <li class="flex items-center gap-3 px-4 py-2.5 text-sm">
                                                        <span class="text-base w-5 text-center flex-shrink-0">{event_icon(&kind)}</span>
                                                        <span class="font-medium text-foreground min-w-[80px]">{e["username"].as_str().unwrap_or("system").to_owned()}</span>
                                                        <span class="text-muted-foreground capitalize">{kind.replace('_', " ")}</span>
                                                        <span class="ml-auto text-xs text-muted-foreground whitespace-nowrap">{crate::ui::date_long(n(e, "created_at") as i64)}</span>
                                                    </li>
                                                }
                                            }).collect_view()}
                                        </ul>
                                    </div>
                                </section>
                            </div>
                        }
                            .into_any()
                    }
                })}
            </Show>
        </AdminLayout>
    }
}

#[component]
pub fn AdminRequests() -> impl IntoView {
    view! {
        <AdminOnly>
            <leptos_router::components::Redirect path="/requests" />
        </AdminOnly>
    }
}

// ----------------------------------------------------------------------------------------------
// Activity and audit
// ----------------------------------------------------------------------------------------------

#[component]
pub fn Activity() -> impl IntoView {
    let page = RwSignal::new(1i64);
    let data = load_once(move || format!("/api/admin/activity?page={}", page.get()));
    view! {
        <AdminLayout title="Watch Activity">
            <div class="space-y-6">
                <div class="flex items-center justify-between">
                    <h1 class="text-2xl font-bold text-foreground">"Watch Activity"</h1>
                    <a href="/api/admin/activity/export" download="watch-activity.csv" rel="external" class="rounded-lg bg-muted px-4 py-2 text-sm hover:bg-muted/80">"Export CSV"</a>
                </div>
                <Show when=move || data.get().is_some() fallback=spinner>
                    {move || data.get().map(|r| {
                        let d = match r {
                            Ok(d) => d,
                            Err(e) => return view! { <LoadError message=load_failed("the watch activity", &e) on_retry=Callback::new(move |_| data.refetch()) /> }.into_any(),
                        };
                        let events = d["events"].as_array().cloned().unwrap_or_default();
                        let empty = events.is_empty();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm min-w-[700px]">
                                    <thead><tr class="border-b border-border">
                                        {["User", "Title", "Type", "S/E", "Progress", "Watched", "Started", "Done"].into_iter().map(|h| view! { <th class="px-4 py-2 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}
                                    </tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {events.into_iter().map(|e| {
                                            let series = e["series_title"].as_str().map(str::to_owned);
                                            let se = match (e["season_num"].as_i64(), e["episode_num"].as_i64()) { (Some(a), Some(b)) => format!("S{a}E{b}"), _ => "—".into() };
                                            view! {
                                                <tr>
                                                    <td class="px-4 py-2 font-medium">{s(&e, "username")}</td>
                                                    <td class="px-4 py-2 max-w-[200px] truncate">
                                                        {series.map(|t| view! { <span class="text-muted-foreground">{format!("{t} · ")}</span> })}
                                                        {s(&e, "item_title")}
                                                    </td>
                                                    <td class="px-4 py-2 text-muted-foreground capitalize">{s(&e, "item_type")}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{se}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{e["progress_pct"].as_f64().map(|p| format!("{}%", p.round() as i64)).unwrap_or_else(|| "—".into())}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{e["watched_sec"].as_f64().map(|w| format!("{}m", (w / 60.0).round() as i64)).unwrap_or_else(|| "—".into())}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{local_date(n(&e, "started_at") as i64)}</td>
                                                    <td class="px-4 py-2">{if n(&e, "completed") != 0.0 { "✓" } else { "" }}</td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                        {empty.then(|| view! { <tr><td colspan="8" class="px-4 py-8 text-center text-muted-foreground">"Nothing watched yet."</td></tr> })}
                                    </tbody>
                                </table>
                            </div>
                            <Pager pages=n(&d, "pages") as i64 page=page />
                        }
                            .into_any()
                    })}
                </Show>
            </div>
        </AdminLayout>
    }
}

#[component]
pub fn Audit() -> impl IntoView {
    let page = RwSignal::new(1i64);
    let expanded = RwSignal::new(BTreeSet::<i64>::new());
    let data = load_once(move || format!("/api/admin/audit?page={}", page.get()));
    view! {
        <AdminLayout title="Audit Log">
            <div class="space-y-6">
                <div class="flex items-center justify-between">
                    <h1 class="text-2xl font-bold text-foreground">"Audit Log"</h1>
                    <a href="/api/admin/audit/export" download="audit-log.csv" rel="external" class="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium bg-zinc-800 text-zinc-300 hover:bg-zinc-700">"Export CSV"</a>
                </div>
                <Show when=move || data.get().is_some() fallback=spinner>
                    {move || data.get().map(|r| {
                        let d = match r {
                            Ok(d) => d,
                            Err(e) => return view! { <LoadError message=load_failed("the audit log", &e) on_retry=Callback::new(move |_| data.refetch()) /> }.into_any(),
                        };
                        let entries = d["entries"].as_array().cloned().unwrap_or_default();
                        let empty = entries.is_empty();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm">
                                    <thead><tr class="border-b border-border">
                                        {["Timestamp", "Username", "Event", "IP", "Country", "Details"].into_iter().map(|h| view! { <th class="px-4 py-2 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}
                                    </tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {entries.into_iter().map(|e| {
                                            let id = e["id"].as_i64().unwrap_or(0);
                                            let details = e["details"].as_str().map(str::to_owned);
                                            let has = details.as_deref().is_some_and(|d| d != "{}");
                                            let pretty = details.as_deref().map(|d| serde_json::from_str::<Value>(d).ok().and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or_else(|| d.to_owned()));
                                            let open = move || expanded.with(|x| x.contains(&id));
                                            view! {
                                                <tr class="hover:bg-muted/20 cursor-pointer" on:click=move |_| expanded.update(|x| { if !x.remove(&id) { x.insert(id); } })>
                                                    <td class="px-4 py-2 text-xs text-muted-foreground whitespace-nowrap">{local_date_time(n(&e, "created_at") as i64)}</td>
                                                    <td class="px-4 py-2 font-medium">{e["username"].as_str().unwrap_or("—").to_owned()}</td>
                                                    <td class="px-4 py-2 capitalize text-muted-foreground">{s(&e, "event_type").replace('_', " ")}</td>
                                                    <td class="px-4 py-2 font-mono text-xs text-muted-foreground">{e["ip_address"].as_str().unwrap_or("—").to_owned()}</td>
                                                    <td class="px-4 py-2 text-muted-foreground">{e["country"].as_str().unwrap_or("—").to_owned()}</td>
                                                    <td class="px-4 py-2">{move || has.then(|| if open() { icons::chevron_down("h-4 w-4 text-muted-foreground").into_any() } else { icons::chevron_right("h-4 w-4 text-muted-foreground").into_any() })}</td>
                                                </tr>
                                                {move || (open() && pretty.is_some()).then(|| view! {
                                                    <tr class="bg-muted/10"><td colspan="6" class="px-4 py-2"><pre class="text-xs font-mono text-muted-foreground whitespace-pre-wrap">{pretty.clone()}</pre></td></tr>
                                                })}
                                            }
                                        }).collect_view()}
                                        {empty.then(|| view! { <tr><td colspan="6" class="px-4 py-8 text-center text-muted-foreground">"Nothing logged yet."</td></tr> })}
                                    </tbody>
                                </table>
                            </div>
                            <Pager pages=n(&d, "pages") as i64 page=page />
                        }
                            .into_any()
                    })}
                </Show>
            </div>
        </AdminLayout>
    }
}

// ----------------------------------------------------------------------------------------------
// Server status
// ----------------------------------------------------------------------------------------------

fn uptime(ms: i64) -> String {
    let s = ms / 1000;
    let (d, h, m) = (s / 86_400, (s % 86_400) / 3600, (s % 3600) / 60);
    let mut parts = Vec::new();
    if d > 0 {
        parts.push(format!("{d}d"));
    }
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    parts.push(format!("{m}m"));
    parts.join(" ")
}

#[component]
pub fn Server() -> impl IntoView {
    let data = RwSignal::new(None::<Value>);
    let loading = RwSignal::new(true);
    let checked = RwSignal::new(None::<i64>);
    let failed = RwSignal::new(None::<String>);
    let alive = StoredValue::new(true);
    on_cleanup(move || alive.set_value(false));
    let refresh = move || {
        loading.set(true);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/admin/server-status").await {
                Ok(d) => {
                    let _ = data.try_set(Some(d));
                    let _ = checked.try_set(Some(crate::ui::now_ms()));
                    let _ = failed.try_set(None);
                }
                Err(e) => {
                    let _ = failed.try_set(Some(load_failed("the server status", &e)));
                }
            }
            let _ = loading.try_set(false);
        });
    };
    fn every(alive: StoredValue<bool>, f: impl Fn() + Copy + 'static) {
        crate::browser::after(15_000, move || {
            if alive.try_get_value().unwrap_or(false) {
                f();
                every(alive, f);
            }
        });
    }
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            refresh();
            every(alive, refresh);
        }
    });
    let row = |k: &'static str, v: String| view! { <div class="flex justify-between"><dt class="text-muted-foreground">{k}</dt><dd>{v}</dd></div> };
    view! {
        <AdminLayout title="Server Status">
            <div class="space-y-6">
                <div class="flex items-center justify-between">
                    <h1 class="text-2xl font-bold text-foreground">"Server Status"</h1>
                    <div class="flex items-center gap-3">
                        {move || checked.get().map(|t| view! { <span class="text-xs text-muted-foreground">{format!("Last checked: {}", local_time(t, true))}</span> })}
                        <button on:click=move |_| refresh() class="rounded-lg bg-muted px-3 py-1.5 text-sm hover:bg-muted/80">"Refresh"</button>
                    </div>
                </div>
                {move || failed.get().map(|message| view! { <crate::ui::ErrorNote message=message /> })}
                {move || match data.get() {
                    None if loading.get() => spinner().into_any(),
                    None => ().into_any(),
                    Some(d) => {
                        let mut services = vec![("Unified Media Torrent (UMT)".to_owned(), d["qbit"]["ok"].as_bool().unwrap_or(false), d["qbit"]["version"].as_str().map(str::to_owned))];
                        if d["media"].is_object() {
                            let root = d["media"]["root"].as_str().map(|r| format!(" ({r})")).unwrap_or_default();
                            services.push((format!("Media Root{root}"), d["media"]["ok"].as_bool().unwrap_or(false), None));
                        }
                        let db = &d["db"];
                        view! {
                            <div class="grid md:grid-cols-2 gap-4">
                                <div class="rounded-xl border border-border bg-card p-5">
                                    <div class="flex items-center gap-2 mb-3"><span class="h-2 w-2 rounded-full bg-green-500"></span><h2 class="font-semibold">"Unified Media App"</h2></div>
                                    <dl class="space-y-1 text-sm">
                                        {row("Node", s(&d["app"], "nodeVersion"))}
                                        {row("Uptime", uptime(n(&d["app"], "uptimeMs") as i64))}
                                        {row("Memory", format!("{} MB", n(&d["app"], "memoryMb")))}
                                    </dl>
                                </div>
                                <div class="rounded-xl border border-border bg-card p-5">
                                    <div class="flex items-center gap-2 mb-3"><span class="h-2 w-2 rounded-full bg-green-500"></span><h2 class="font-semibold">"SQLite Database"</h2></div>
                                    <dl class="space-y-1 text-sm">
                                        {row("Size", format!("{:.1} KB", n(db, "size") / 1024.0))}
                                        {row("Users", (n(db, "users") as i64).to_string())}
                                        {row("Sessions", (n(db, "sessions") as i64).to_string())}
                                        {row("Watch Events", (n(db, "watches") as i64).to_string())}
                                        {row("Audit Entries", (n(db, "auditEntries") as i64).to_string())}
                                    </dl>
                                </div>
                                {services.into_iter().map(|(name, ok, version)| view! {
                                    <div class="rounded-xl border border-border bg-card p-5">
                                        <div class="flex items-center gap-2 mb-3">
                                            <span class=format!("h-2 w-2 rounded-full {}", if ok { "bg-green-500" } else { "bg-red-500" })></span>
                                            <h2 class="font-semibold">{name}</h2>
                                            <span class="ml-auto text-xs text-muted-foreground">{if ok { "Online" } else { "Offline" }}</span>
                                        </div>
                                        {version.map(|v| view! { <p class="text-sm text-muted-foreground">{format!("Version: {v}")}</p> })}
                                    </div>
                                }).collect_view()}
                            </div>
                        }
                            .into_any()
                    }
                }}
            </div>
        </AdminLayout>
    }
}

// ----------------------------------------------------------------------------------------------
// Settings
// ----------------------------------------------------------------------------------------------

#[component]
pub fn AdminSettings() -> impl IntoView {
    let auto = RwSignal::new(false);
    let loading = RwSignal::new(true);
    let saving = RwSignal::new(false);
    let saved = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // Nothing to save over until the saved setting is known: the switch would read "off", and
    // saving would turn it off.
    let failed = RwSignal::new(None::<String>);
    let load = move || {
        loading.set(true);
        failed.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/admin/settings").await {
                Ok(d) => auto.set(d["auto_approve"].as_str() == Some("1")),
                Err(e) => failed.set(Some(load_failed("the settings", &e))),
            }
            loading.set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            load();
        }
    });
    let save = move || {
        saving.set(true);
        saved.set(false);
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Put,
                "/api/admin/settings",
                Some(json!({ "auto_approve": if auto.get_untracked() { "1" } else { "0" } })),
            )
            .await
            {
                Ok(_) => {
                    saved.set(true);
                    crate::browser::after(2500, move || {
                        let _ = saved.try_set(false);
                    });
                }
                Err(e) => error.set(Some(if e.status > 0 {
                    format!("Save failed (HTTP {})", e.status)
                } else {
                    "Save failed.".into()
                })),
            }
            saving.set(false);
        });
    };
    view! {
        <AdminLayout title="Settings">
            {move || if loading.get() {
                view! { <div class="animate-pulse h-4 w-48 rounded bg-muted"></div> }.into_any()
            } else if let Some(message) = failed.get() {
                view! { <LoadError message=message on_retry=Callback::new(move |_| load()) /> }.into_any()
            } else {
                view! {
                    <div class="max-w-2xl space-y-8">
                        <div>
                            <h1 class="text-2xl font-bold tracking-tight">"Settings"</h1>
                            <p class="mt-1 text-sm text-muted-foreground">"Admin-level configuration for the unified app."</p>
                        </div>
                        <section class="rounded-xl border border-border bg-card p-6 space-y-6">
                            <h2 class="text-base font-semibold">"Request Settings"</h2>
                            <div class="flex items-start justify-between gap-6">
                                <div class="flex-1">
                                    <p class="text-sm font-medium">"Auto-Approve Requests"</p>
                                    <p class="mt-1 text-xs text-muted-foreground">"When enabled, new requests are approved immediately without manual review. Disabled by default — requests go to the Requests queue for your approval."</p>
                                </div>
                                <button type="button" role="switch" aria-checked=move || auto.get().to_string() on:click=move |_| auto.update(|v| *v = !*v)
                                    class=move || format!("relative inline-flex h-6 w-11 flex-shrink-0 cursor-pointer rounded-full border-2 border-transparent transition-colors duration-200 focus:outline-none focus:ring-2 focus:ring-primary focus:ring-offset-2 focus:ring-offset-background {}", if auto.get() { "bg-primary" } else { "bg-muted" })>
                                    <span class=move || format!("pointer-events-none inline-block h-5 w-5 transform rounded-full bg-white shadow ring-0 transition duration-200 {}", if auto.get() { "translate-x-5" } else { "translate-x-0" })></span>
                                </button>
                            </div>
                            <div class="rounded-lg border border-amber-500/30 bg-amber-500/10 p-4 text-xs text-amber-300 [[data-theme=light]_&]:text-amber-800 space-y-1.5">
                                <p class="font-semibold text-amber-200 [[data-theme=light]_&]:text-amber-800">"Planned auto-approve limits (not yet enforced)"</p>
                                <ul class="list-disc list-inside space-y-1 text-amber-300/80 [[data-theme=light]_&]:text-amber-800">
                                    <li>"TV shows: maximum 2 episodes auto-approved per request to control disk usage"</li>
                                    <li>"Movies: maximum 1 movie at a time"</li>
                                    <li>"Auto-approved content: scheduled for deletion after 24 hours to free space"</li>
                                </ul>
                                <p class="pt-1 text-amber-400/60 [[data-theme=light]_&]:text-amber-800">"These limits will be enforced in a future update once storage management and auto-deletion are implemented."</p>
                            </div>
                        </section>
                        <div class="flex items-center gap-3">
                            <button on:click=move |_| save() disabled=move || saving.get() class="rounded-lg bg-primary px-5 py-2 text-sm font-medium text-primary-foreground hover:bg-primary/90 disabled:opacity-60 transition">{move || if saving.get() { "Saving…" } else { "Save Settings" }}</button>
                            <p aria-live="polite" class="text-sm">
                                <Show when=move || saved.get()><span class="text-green-400 [[data-theme=light]_&]:text-green-700">"Saved."</span></Show>
                                {move || error.get().map(|e| view! { <span class="text-red-400 [[data-theme=light]_&]:text-red-700">{e}</span> })}
                            </p>
                        </div>
                    </div>
                }
                    .into_any()
            }}
        </AdminLayout>
    }
}

// ----------------------------------------------------------------------------------------------
// User monitoring
// ----------------------------------------------------------------------------------------------

fn date_and_time(ms: Option<i64>) -> String {
    match ms.filter(|m| *m != 0) {
        None => "—".into(),
        Some(m) => format!("{} {}", local_date(m), local_time(m, false)),
    }
}

#[component]
pub fn Monitoring() -> impl IntoView {
    let users = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let search = RwSignal::new(String::new());
    let filter = RwSignal::new("all");
    let revoking = RwSignal::new(false);
    let revoke_msg = RwSignal::new(None::<String>);
    let failed = RwSignal::new(None::<String>);
    let load = move || {
        loading.set(true);
        failed.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/admin/monitoring").await {
                Ok(d) => users.set(d["users"].as_array().cloned().unwrap_or_default()),
                Err(e) => failed.set(Some(load_failed("the users", &e))),
            }
            loading.set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            load();
        }
    });
    let filtered = Memo::new(move |_| {
        let q = search.get().to_lowercase();
        let f = filter.get();
        users
            .get()
            .into_iter()
            .filter(|u| {
                let active = n(u, "is_active") != 0.0;
                if (f == "active" && !active) || (f == "suspended" && active) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                let field = |k: &str| s(u, k).to_lowercase();
                field("username").contains(&q)
                    || field("email").contains(&q)
                    || s(u, "last_ip").contains(&q)
                    || field("first_name").contains(&q)
                    || field("last_name").contains(&q)
            })
            .collect::<Vec<_>>()
    });
    let revoke_all = move || {
        if !crate::browser::confirm("Revoke ALL sessions for every user (except your own)? Everyone else will be logged out.") {
            return;
        }
        revoking.set(true);
        leptos::task::spawn_local(async move {
            let msg = match api::post::<Value>("/api/admin/sessions/revoke-all", json!({})).await {
                Ok(d) => format!("Revoked {} session(s).", d["revoked"].as_i64().unwrap_or(0)),
                Err(_) => "Failed to revoke sessions.".into(),
            };
            revoke_msg.set(Some(msg));
            crate::browser::after(3000, move || {
                let _ = revoke_msg.try_set(None);
            });
            revoking.set(false);
            // The session counts on screen have just changed.
            load();
        });
    };
    let total = move |k: &'static str| {
        move || users.with(|l| l.iter().map(|u| n(u, k) as i64).sum::<i64>())
    };
    view! {
        <AdminLayout title="User Monitoring">
            <div class="space-y-6">
                <div class="flex items-center justify-between gap-3 flex-wrap">
                    <h1 class="text-2xl font-bold text-foreground">"User Monitoring"</h1>
                    <div class="flex items-center gap-3">
                        {move || revoke_msg.get().map(|m| view! { <span class="text-xs text-muted-foreground">{m}</span> })}
                        <button on:click=move |_| revoke_all() disabled=move || revoking.get() class="rounded-lg border border-destructive/40 px-3 py-1.5 text-xs font-medium text-destructive hover:bg-destructive/10 disabled:opacity-50">{move || if revoking.get() { "Revoking…" } else { "Revoke all sessions" }}</button>
                    </div>
                </div>
                <div class="grid grid-cols-2 md:grid-cols-4 gap-4">
                    {
                        let card = |label: &'static str, icon: AnyView, value: Signal<i64>| view! {
                            <div class="rounded-xl border border-border bg-card p-4">
                                <div class="flex items-center gap-2 mb-1">{icon}<span class="text-xs text-muted-foreground">{label}</span></div>
                                <p class="text-2xl font-bold">{move || value.get()}</p>
                            </div>
                        };
                        view! {
                            {card("Total Users", icons::user("h-4 w-4 text-muted-foreground").into_any(), Signal::derive(move || users.with(|l| l.len() as i64)))}
                            {card("Active Now", icons::wifi("h-4 w-4 text-muted-foreground").into_any(), Signal::derive(total("active_sessions")))}
                            {card("Total Watches", icons::eye("h-4 w-4 text-muted-foreground").into_any(), Signal::derive(total("watch_count")))}
                            {card("Suspended", icons::shield("h-4 w-4 text-muted-foreground").into_any(), Signal::derive(move || users.with(|l| l.iter().filter(|u| n(u, "is_active") == 0.0).count() as i64)))}
                        }
                    }
                </div>
                <div class="flex flex-wrap gap-2 items-center">
                    <div class="relative">
                        {icons::search("absolute left-3 top-1/2 -translate-y-1/2 h-4 w-4 text-muted-foreground")}
                        <input type="search" placeholder="Search username, email, IP…" bind:value=search class="rounded-lg border border-border bg-card pl-9 pr-4 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary w-64" />
                    </div>
                    <div class="flex rounded-lg border border-border overflow-hidden">
                        {["all", "active", "suspended"].into_iter().map(|f| view! {
                            <button on:click=move |_| filter.set(f) class=move || format!("px-3 py-2 text-xs font-medium capitalize transition-colors {}", if filter.get() == f { "bg-primary text-primary-foreground" } else { "bg-card text-muted-foreground hover:bg-muted" })>{f}</button>
                        }).collect_view()}
                    </div>
                    <span class="ml-auto text-xs text-muted-foreground">{move || { let c = filtered.with(Vec::len); format!("{c} user{}", if c == 1 { "" } else { "s" }) }}</span>
                </div>
                {move || if loading.get() {
                    view! { <div class="flex justify-center py-12">{icons::loader2("h-6 w-6 animate-spin text-muted-foreground")}</div> }.into_any()
                } else if let Some(message) = failed.get() {
                    view! { <LoadError message=message on_retry=Callback::new(move |_| load()) /> }.into_any()
                } else {
                    let list = filtered.get();
                    let empty = list.is_empty();
                    view! {
                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                            <table class="w-full text-sm min-w-[900px]">
                                <thead><tr class="border-b border-border">
                                    {["User", "Status", "Last IP / Location", "Sessions", "Last Watch", "Watches", "Last Login", "Actions"].into_iter().map(|h| view! { <th class="px-4 py-3 text-left text-xs font-semibold text-muted-foreground uppercase tracking-wider">{h}</th> }).collect_view()}
                                </tr></thead>
                                <tbody class="divide-y divide-border">
                                    {list.into_iter().map(|u| {
                                        let names: Vec<String> = ["first_name", "last_name"].iter().map(|k| s(&u, k)).filter(|x| !x.is_empty()).collect();
                                        let active = n(&u, "is_active") != 0.0;
                                        let sessions = n(&u, "active_sessions") as i64;
                                        let ip = s(&u, "last_ip");
                                        let country = s(&u, "last_country");
                                        let location = s(&u, "location");
                                        let watch = s(&u, "last_watch_title");
                                        view! {
                                            <tr class="hover:bg-muted/20 transition-colors">
                                                <td class="px-4 py-3">
                                                    <div>
                                                        <span class="font-medium">{s(&u, "username")}</span>
                                                        {(!names.is_empty()).then(|| view! { <span class="text-muted-foreground ml-1 text-xs">{names.join(" ")}</span> })}
                                                    </div>
                                                    <div class="text-xs text-muted-foreground mt-0.5">{u["email"].as_str().unwrap_or("—").to_owned()}</div>
                                                    {(!location.is_empty()).then(|| view! { <div class="flex items-center gap-1 text-xs text-muted-foreground mt-0.5">{icons::map_pin("h-3 w-3")}{location.clone()}</div> })}
                                                </td>
                                                <td class="px-4 py-3">
                                                    <div class="flex flex-col gap-1">
                                                        <span class=format!("inline-flex w-fit rounded-full px-2 py-0.5 text-xs font-medium {}", if active { "bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700" } else { "bg-red-500/20 text-red-400 [[data-theme=light]_&]:text-red-700" })>{if active { "Active" } else { "Suspended" }}</span>
                                                        {(s(&u, "role") == "admin").then(|| view! { <span class="inline-flex w-fit rounded-full px-2 py-0.5 text-xs font-medium bg-purple-500/20 text-purple-400 [[data-theme=light]_&]:text-purple-700">"Admin"</span> })}
                                                    </div>
                                                </td>
                                                <td class="px-4 py-3">
                                                    {if ip.is_empty() {
                                                        view! { <span class="text-muted-foreground text-xs">"—"</span> }.into_any()
                                                    } else {
                                                        view! { <div><code class="text-xs bg-muted px-1.5 py-0.5 rounded">{ip.clone()}</code>{(!country.is_empty()).then(|| view! { <div class="text-xs text-muted-foreground mt-0.5">{country.clone()}</div> })}</div> }.into_any()
                                                    }}
                                                </td>
                                                <td class="px-4 py-3 text-center"><span class=format!("text-sm font-medium {}", if sessions > 0 { "text-green-400 [[data-theme=light]_&]:text-green-700" } else { "text-muted-foreground" })>{sessions}</span></td>
                                                <td class="px-4 py-3">
                                                    {if watch.is_empty() {
                                                        view! { <span class="text-muted-foreground text-xs">"Never"</span> }.into_any()
                                                    } else {
                                                        view! { <div><span class="text-xs truncate max-w-[160px] block">{watch.clone()}</span><span class="text-xs text-muted-foreground">{date_and_time(u["last_watch"].as_i64())}</span></div> }.into_any()
                                                    }}
                                                </td>
                                                <td class="px-4 py-3 text-center font-medium">{n(&u, "watch_count") as i64}</td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground">{date_and_time(u["last_login"].as_i64())}</td>
                                                <td class="px-4 py-3"><a href=format!("/admin/users/{}", s(&u, "id")) class="rounded px-2 py-1 text-xs bg-primary/10 text-primary hover:bg-primary/20 transition-colors">"View Detail"</a></td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                    {empty.then(|| view! { <tr><td colspan="8" class="px-4 py-8 text-center text-muted-foreground text-sm">"No users found."</td></tr> })}
                                </tbody>
                            </table>
                        </div>
                    }
                        .into_any()
                }}
            </div>
        </AdminLayout>
    }
}

// ----------------------------------------------------------------------------------------------
// Media server
// ----------------------------------------------------------------------------------------------

const ENV_VARS: [(&str, &str, bool); 3] = [
    (
        "MEDIA_ROOTS",
        "Comma-separated absolute paths to media directories (e.g. /media/movies,/media/tv)",
        true,
    ),
    (
        "TMDB_ACCESS_TOKEN",
        "TMDB API read access token — used for metadata enrichment (poster, overview, IDs)",
        true,
    ),
    (
        "TRANSCODE_CACHE",
        "Directory for HLS transcode segments (default: /tmp/transcode)",
        false,
    ),
];

#[component]
pub fn MediaServer() -> impl IntoView {
    let stats = RwSignal::new(None::<Value>);
    let stats_loading = RwSignal::new(true);
    let scanning = RwSignal::new(false);
    let result = RwSignal::new(None::<Value>);
    let error = RwSignal::new(String::new());
    let fetch_stats = move || {
        stats_loading.set(true);
        leptos::task::spawn_local(async move {
            if let Ok(d) = api::get::<Value>("/api/media/stats").await {
                let _ = stats.try_set(Some(d));
            }
            let _ = stats_loading.try_set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            fetch_stats();
        }
    });
    let run_scan = move || {
        scanning.set(true);
        result.set(None);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            let job = match api::post::<Value>("/api/media/scan", json!({})).await {
                Ok(d) => s(&d, "jobId"),
                Err(e) => {
                    error.set(if e.status == 0 {
                        "Network error while triggering scan.".into()
                    } else {
                        "Scan failed — check server logs for details.".into()
                    });
                    scanning.set(false);
                    return;
                }
            };
            for _ in 0..300 {
                crate::browser::sleep(1000).await;
                let Ok(j) = api::get::<Value>(format!("/api/jobs/{}", crate::ui::enc(&job))).await
                else {
                    break;
                };
                match j["status"].as_str() {
                    Some("done") => {
                        if j["result"].is_object() {
                            let _ = result.try_set(Some(j["result"].clone()));
                        }
                        fetch_stats();
                        let _ = scanning.try_set(false);
                        return;
                    }
                    Some("failed") => {
                        let _ = error.try_set(
                            j["error"]
                                .as_str()
                                .unwrap_or("Scan failed — check server logs for details.")
                                .to_owned(),
                        );
                        let _ = scanning.try_set(false);
                        return;
                    }
                    _ => {}
                }
            }
            let _ = error.try_set("Scan timed out — check server logs for details.".into());
            let _ = scanning.try_set(false);
        });
    };
    let stat = move |icon: AnyView, label: &'static str, key: &'static str| {
        view! {
            <div class="rounded-xl border border-border bg-card p-5 flex items-center gap-4">
                <div class="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">{icon}</div>
                <div>
                    <p class="text-xs text-muted-foreground font-medium uppercase tracking-wider">{label}</p>
                    {move || if stats_loading.get() {
                        icons::loader2("mt-1 h-5 w-5 animate-spin text-muted-foreground").into_any()
                    } else {
                        // A count that could not be read is not a count of none.
                        let v = stats.get().map(|d| crate::pages::library::thousands(n(&d, key) as i64)).unwrap_or_else(|| "—".into());
                        view! { <p class="text-2xl font-bold text-foreground tabular-nums">{v}</p> }.into_any()
                    }}
                </div>
            </div>
        }
    };
    view! {
        <AdminLayout title="Media Server">
            <div class="space-y-8">
                <div class="flex items-center justify-between gap-4 flex-wrap">
                    <h1 class="text-2xl font-bold text-foreground">"Media Server"</h1>
                    <button on:click=move |_| run_scan() disabled=move || scanning.get() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition-colors">
                        {move || if scanning.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::scan_line("h-4 w-4").into_any() }}
                        {move || if scanning.get() { "Scanning…" } else { "Scan & Enrich" }}
                    </button>
                </div>
                {move || result.get().map(|r| view! {
                    <div class="flex items-start gap-3 rounded-xl border border-green-500/30 bg-green-500/10 p-4 text-sm text-green-400 [[data-theme=light]_&]:text-green-700">
                        {icons::check_circle("mt-0.5 h-4 w-4 shrink-0")}
                        <span>"Scan complete — " <strong>{n(&r, "scanned") as i64}</strong> " files scanned, " <strong>{n(&r, "enriched") as i64}</strong> " enriched, " <strong>{n(&r, "failed") as i64}</strong> " failed."</span>
                    </div>
                })}
                {move || (!error.get().is_empty()).then(|| view! {
                    <div class="flex items-start gap-3 rounded-xl border border-red-500/30 bg-red-500/10 p-4 text-sm text-red-400 [[data-theme=light]_&]:text-red-700">
                        {icons::alert_circle("mt-0.5 h-4 w-4 shrink-0")}
                        <span>{error.get()}</span>
                    </div>
                })}
                <div class="grid grid-cols-1 sm:grid-cols-3 gap-4">
                    {stat(icons::film("h-5 w-5").into_any(), "Movies", "movies")}
                    {stat(icons::tv("h-5 w-5").into_any(), "Series", "series")}
                    {stat(icons::clapperboard("h-5 w-5").into_any(), "Episodes", "episodes")}
                </div>
                <section class="rounded-xl border border-border bg-card p-6 space-y-4">
                    <h2 class="text-lg font-semibold text-foreground">"Environment Configuration"</h2>
                    <p class="text-sm text-muted-foreground">"These environment variables must be set in the container for full functionality. Missing variables fall back to safe defaults where possible."</p>
                    <div class="space-y-3">
                        {ENV_VARS.iter().map(|(name, desc, required)| view! {
                            <div class="flex items-start gap-3 rounded-lg border border-border bg-background p-4">
                                <div class="mt-0.5 shrink-0">
                                    {if *required {
                                        view! { <span class="inline-flex items-center rounded px-1.5 py-0.5 text-xs font-semibold bg-amber-500/20 text-amber-400 [[data-theme=light]_&]:text-amber-800 border border-amber-500/30">"required"</span> }.into_any()
                                    } else {
                                        view! { <span class="inline-flex items-center rounded px-1.5 py-0.5 text-xs font-semibold bg-muted text-muted-foreground border border-border">"optional"</span> }.into_any()
                                    }}
                                </div>
                                <div class="min-w-0">
                                    <code class="text-sm font-mono text-primary">{*name}</code>
                                    <p class="mt-0.5 text-xs text-muted-foreground">{*desc}</p>
                                </div>
                            </div>
                        }).collect_view()}
                    </div>
                </section>
                <section class="rounded-xl border border-border bg-card p-6">
                    <h2 class="text-lg font-semibold text-foreground mb-2">"About Phase 5"</h2>
                    <p class="text-sm text-muted-foreground leading-relaxed">
                        "Phase 5 is in active development. The built-in media server scans your library directly — configure " <code class="font-mono text-primary">"MEDIA_ROOTS"</code>
                        " to point to your media directories. Direct-play streaming is handled via the " <code class="font-mono text-primary">"/api/media/stream/[id]"</code>
                        " route with full range-request support. HLS transcoding requires " <code class="font-mono text-primary">"ffmpeg"</code>
                        " available in the container. Metadata enrichment uses TMDB at 250 ms/request to stay within rate limits."
                    </p>
                </section>
            </div>
        </AdminLayout>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_reads_like_the_reference() {
        assert_eq!(uptime(0), "0m");
        assert_eq!(uptime(3_660_000), "1h 1m");
        assert_eq!(uptime(90_000_000), "1d 1h 0m");
    }
}
