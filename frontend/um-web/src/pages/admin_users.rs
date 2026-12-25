//! `/admin/users` (search, filters, bulk suspend/activate, per-user actions) and
//! `/admin/users/:id` (profile, stats, sessions, watches, audit, logins, and the role and account
//! actions).
//!
//! One change from the reference: the detail page showed a reset password in a browser `alert`;
//! here it uses the same one-time dialog the list page uses.

use std::collections::BTreeSet;

use leptos::prelude::*;
use leptos_router::hooks::use_params_map;
use serde_json::{json, Value};

use crate::api::{self, Method};
use crate::dialog::focus_trap;
use crate::grab::{n, s};
use crate::icons;
use crate::pages::admin::AdminLayout;
use crate::ui::{
    action_failed, enc, load_failed, local_date, local_date_time, now_ms, LoadError, Pager,
};

fn joined(ms: Option<i64>) -> String {
    match ms.filter(|m| *m != 0) {
        Some(m) => local_date(m),
        None => "Never".into(),
    }
}

/// The one-time temporary-password dialog.
fn temp_password_dialog(temp: RwSignal<Option<String>>) -> impl IntoView {
    move || {
        temp.get().map(|pw| view! {
        <div class="fixed inset-0 bg-black/60 flex items-center justify-center z-50 p-4">
            <div use:focus_trap=Callback::new(move |()| temp.set(None)) role="dialog" aria-modal="true" aria-labelledby="temp-password-title" class="rounded-xl border border-border bg-card p-6 max-w-sm w-full">
                <h2 id="temp-password-title" class="text-lg font-semibold mb-2">"Temporary Password"</h2>
                <p class="text-sm text-muted-foreground mb-3">"Share this with the user. It will only be shown once."</p>
                <code class="block rounded-lg bg-muted px-4 py-2 text-sm font-mono break-all">{pw}</code>
                <button on:click=move |_| temp.set(None) class="mt-4 w-full rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground">"Done"</button>
            </div>
        </div>
    })
    }
}

#[component]
pub fn Users() -> impl IntoView {
    let data = RwSignal::new(None::<Value>);
    let loading = RwSignal::new(true);
    let search = RwSignal::new(String::new());
    let role = RwSignal::new("all".to_owned());
    let status = RwSignal::new("all".to_owned());
    let page = RwSignal::new(1i64);
    let selected = RwSignal::new(BTreeSet::<String>::new());
    let busy = RwSignal::new(false);
    let temp = RwSignal::new(None::<String>);
    let failed = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let newest = StoredValue::new(0u32);
    let fetch = move || {
        // `None` once the page has been left.
        let Some(mine) = newest.try_update_value(|n| {
            *n += 1;
            *n
        }) else {
            return;
        };
        loading.set(true);
        failed.set(None);
        let qs = format!(
            "page={}&search={}&role={}&status={}",
            page.get_untracked(),
            enc(&search.get_untracked()),
            enc(&role.get_untracked()),
            enc(&status.get_untracked())
        );
        leptos::task::spawn_local(async move {
            let answer = api::get::<Value>(format!("/api/admin/users?{qs}")).await;
            // Typing sends one of these per letter, and they can come back out of order.
            if newest.try_get_value() != Some(mine) {
                return;
            }
            match answer {
                Ok(d) => data.set(Some(d)),
                Err(e) => failed.set(Some(load_failed("the users", &e))),
            }
            loading.set(false);
        });
    };
    Effect::new(move |_| {
        page.track();
        search.track();
        role.track();
        status.track();
        fetch();
    });
    async fn action(
        id: String,
        act: &'static str,
        temp: RwSignal<Option<String>>,
        error: RwSignal<Option<String>>,
    ) {
        match api::post::<Value>(format!("/api/admin/users/{}/{act}", enc(&id)), json!({})).await {
            Ok(d) if act == "reset-password" => {
                temp.set(d["tempPassword"].as_str().map(str::to_owned))
            }
            Ok(_) => {}
            Err(e) => error.set(Some(action_failed(
                match act {
                    "reset-password" => "reset the password",
                    "suspend" => "suspend the user",
                    _ => "activate the user",
                },
                &e,
            ))),
        }
    }
    let do_action = move |id: String, act: &'static str| {
        busy.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            action(id, act, temp, error).await;
            busy.set(false);
            fetch();
        });
    };
    let bulk = move |act: &'static str| {
        let ids: Vec<String> = selected.get_untracked().into_iter().collect();
        busy.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            for id in ids {
                action(id, act, temp, error).await;
            }
            selected.set(BTreeSet::new());
            busy.set(false);
            fetch();
        });
    };
    // A trusted user's requests are approved as soon as they are made.
    let set_trusted = move |id: String, trusted: bool| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            error.set(None);
            if let Err(e) = api::post::<Value>(
                format!("/api/admin/users/{}/trusted", enc(&id)),
                json!({ "trusted": trusted }),
            )
            .await
            {
                error.set(Some(action_failed("change the user", &e)));
            }
            busy.set(false);
            fetch();
        });
    };
    let delete = move |id: String| {
        if !crate::browser::confirm("Delete this user permanently? This cannot be undone.") {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            error.set(None);
            match api::write::<Value>(
                Method::Delete,
                format!("/api/admin/users/{}", enc(&id)),
                None,
            )
            .await
            {
                // Gone, so no longer ticked either.
                Ok(_) => selected.update(|s| {
                    s.remove(&id);
                }),
                Err(e) => error.set(Some(action_failed("delete the user", &e))),
            }
            busy.set(false);
            fetch();
        });
    };
    let filter_select =
        "rounded-lg border border-border bg-card px-3 py-2 text-sm focus:outline-none";
    view! {
        <AdminLayout title="Users">
            <div class="space-y-6">
                <h1 class="text-2xl font-bold text-foreground">"Users"</h1>
                {temp_password_dialog(temp)}
                {move || error.get().map(|message| view! { <crate::ui::ErrorNote message=message /> })}
                <div class="flex flex-wrap gap-2 items-center">
                    <div class="relative">
                        {icons::search("absolute left-3 top-1/2 -translate-y-1/2 h-4 w-4 text-muted-foreground")}
                        <input type="search" placeholder="Search username or email…" prop:value=move || search.get() on:input=move |ev| { search.set(event_target_value(&ev)); page.set(1); } class="rounded-lg border border-border bg-card pl-9 pr-4 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary w-64" />
                    </div>
                    <select on:change=move |ev| { role.set(event_target_value(&ev)); page.set(1); } class=filter_select>
                        <option value="all">"All roles"</option><option value="admin">"Admin"</option><option value="user">"User"</option>
                    </select>
                    <select on:change=move |ev| { status.set(event_target_value(&ev)); page.set(1); } class=filter_select>
                        <option value="all">"All statuses"</option><option value="active">"Active"</option><option value="suspended">"Suspended"</option>
                    </select>
                    <Show when=move || !selected.get().is_empty()>
                        <div class="flex gap-2 ml-auto">
                            <button on:click=move |_| bulk("suspend") disabled=move || busy.get() class="rounded-lg bg-yellow-500/20 text-yellow-400 [[data-theme=light]_&]:text-yellow-800 px-3 py-2 text-sm hover:bg-yellow-500/30">{move || format!("Suspend {}", selected.get().len())}</button>
                            <button on:click=move |_| bulk("activate") disabled=move || busy.get() class="rounded-lg bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700 px-3 py-2 text-sm hover:bg-green-500/30">{move || format!("Activate {}", selected.get().len())}</button>
                        </div>
                    </Show>
                </div>
                {move || if let Some(message) = failed.get() {
                    view! { <LoadError message=message on_retry=Callback::new(move |_| fetch()) /> }.into_any()
                } else if loading.get() && data.get().is_none() {
                    view! { <div class="flex justify-center py-12">{icons::loader2("h-6 w-6 animate-spin text-muted-foreground")}</div> }.into_any()
                } else {
                    let users = data.get().and_then(|d| d["users"].as_array().cloned()).unwrap_or_default();
                    let all_ids: Vec<String> = users.iter().map(|u| s(u, "id")).collect();
                    let none = users.is_empty();
                    view! {
                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                            <table class="w-full text-sm min-w-[700px]">
                                <thead><tr class="border-b border-border">
                                    <th class="px-4 py-3 text-left"><input type="checkbox" on:change=move |ev| selected.set(if event_target_checked(&ev) { all_ids.iter().cloned().collect() } else { BTreeSet::new() }) /></th>
                                    {["Username", "Email", "Role", "Status", "Trusted", "Joined", "Last Login", "Watches", "Actions"].into_iter().map(|h| view! { <th class="px-4 py-3 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}
                                </tr></thead>
                                <tbody class="divide-y divide-border">
                                    {users.into_iter().map(|u| {
                                        let id = s(&u, "id");
                                        let active = n(&u, "is_active") != 0.0;
                                        let is_admin = s(&u, "role") == "admin";
                                        let trusted = u["auto_approve"].as_bool().unwrap_or(false);
                                        let (i1, i2, i3, i4) = (id.clone(), id.clone(), id.clone(), id.clone());
                                        let i5 = id.clone();
                                        view! {
                                            <tr class="hover:bg-muted/30">
                                                <td class="px-4 py-3"><input type="checkbox" prop:checked=move || selected.with(|x| x.contains(&i1)) on:change=move |ev| { let on = event_target_checked(&ev); let i = i2.clone(); selected.update(|x| { if on { x.insert(i); } else { x.remove(&i); } }); } /></td>
                                                <td class="px-4 py-3 font-medium">{s(&u, "username")}</td>
                                                <td class="px-4 py-3 text-muted-foreground">{u["email"].as_str().unwrap_or("—").to_owned()}</td>
                                                <td class="px-4 py-3"><span class=format!("rounded-full px-2 py-0.5 text-xs font-medium {}", if is_admin { "bg-purple-500/20 text-purple-400 [[data-theme=light]_&]:text-purple-700" } else { "bg-muted text-muted-foreground" })>{s(&u, "role")}</span></td>
                                                <td class="px-4 py-3"><span class=format!("rounded-full px-2 py-0.5 text-xs font-medium {}", if active { "bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700" } else { "bg-red-500/20 text-red-400 [[data-theme=light]_&]:text-red-700" })>{if active { "Active" } else { "Suspended" }}</span></td>
                                                <td class="px-4 py-3">
                                                    <button on:click=move |_| set_trusted(i5.clone(), !trusted) disabled=move || busy.get() title="A trusted user's requests are approved right away" class=format!("rounded-full px-2 py-0.5 text-xs font-medium {}", if trusted { "bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700" } else { "bg-muted text-muted-foreground" })>{if trusted { "Trusted" } else { "Not trusted" }}</button>
                                                </td>
                                                <td class="px-4 py-3 text-muted-foreground">{joined(u["created_at"].as_i64())}</td>
                                                <td class="px-4 py-3 text-muted-foreground">{joined(u["last_login"].as_i64())}</td>
                                                <td class="px-4 py-3 text-muted-foreground">{n(&u, "watch_count") as i64}</td>
                                                <td class="px-4 py-3">
                                                    <div class="flex gap-1">
                                                        <button on:click=move |_| do_action(i3.clone(), if active { "suspend" } else { "activate" }) disabled=move || busy.get() class="rounded px-2 py-1 text-xs bg-muted hover:bg-muted/80">{if active { "Suspend" } else { "Activate" }}</button>
                                                        <button on:click={let i = id.clone(); move |_| do_action(i.clone(), "reset-password")} disabled=move || busy.get() class="rounded px-2 py-1 text-xs bg-muted hover:bg-muted/80">"Reset PW"</button>
                                                        <button on:click=move |_| delete(i4.clone()) disabled=move || busy.get() || is_admin class="rounded px-2 py-1 text-xs bg-red-500/20 text-red-400 [[data-theme=light]_&]:text-red-700 hover:bg-red-500/30 disabled:opacity-40">"Delete"</button>
                                                    </div>
                                                </td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                    {none.then(|| empty_row(10, "No users found."))}
                                </tbody>
                            </table>
                        </div>
                    }
                        .into_any()
                }}
                {move || {
                    let pages = data.get().map(|d| n(&d, "pages") as i64).unwrap_or(0);
                    view! { <Pager pages=pages page=page /> }
                }}
            </div>
        </AdminLayout>
    }
}

fn fmt(ms: Option<i64>) -> String {
    match ms.filter(|m| *m != 0) {
        Some(m) => local_date_time(m),
        None => "—".into(),
    }
}

fn duration(sec: Option<f64>) -> String {
    match sec.filter(|s| *s != 0.0) {
        None => "—".into(),
        Some(sec) => {
            let (h, m) = (
                (sec / 3600.0).floor() as i64,
                ((sec % 3600.0) / 60.0).floor() as i64,
            );
            if h > 0 {
                format!("{h}h {m}m")
            } else {
                format!("{m}m")
            }
        }
    }
}

const TH: &str =
    "px-4 py-3 text-left text-xs font-semibold text-muted-foreground uppercase tracking-wider";

fn head(cols: &'static [&'static str]) -> impl IntoView {
    view! { <thead><tr class="border-b border-border">{cols.iter().map(|h| view! { <th class=TH>{*h}</th> }).collect_view()}</tr></thead> }
}

fn empty_row(cols: usize, text: &'static str) -> impl IntoView {
    view! { <tr><td colspan=cols.to_string() class="px-4 py-8 text-center text-muted-foreground">{text}</td></tr> }
}

#[component]
pub fn UserDetail() -> impl IntoView {
    let params = use_params_map();
    let id = move || params.with(|p| p.get("id").unwrap_or_default());
    // After a delete the list is reloaded from the server, so a full navigation is fine here.
    let data = RwSignal::new(None::<Value>);
    let loading = RwSignal::new(true);
    let tab = RwSignal::new("overview");
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let temp = RwSignal::new(None::<String>);
    let failed = RwSignal::new(None::<String>);
    let reload = move || {
        // `None` once the page has been left.
        let Some(uid) = params.try_with_untracked(|p| p.get("id").unwrap_or_default()) else {
            return;
        };
        leptos::task::spawn_local(async move {
            let answer =
                api::get::<Value>(format!("/api/admin/users/{}/monitoring", enc(&uid))).await;
            if params.try_with_untracked(|p| p.get("id").unwrap_or_default()) != Some(uid) {
                return;
            }
            match answer {
                Err(e) if e.status != 404 => failed.set(Some(load_failed("this user", &e))),
                answer => {
                    failed.set(None);
                    data.set(answer.ok().filter(|d| d["user"].is_object()));
                }
            }
            loading.set(false);
        });
    };
    Effect::new(move |_| {
        id();
        reload();
    });
    let act = move |which: &'static str| {
        busy.set(true);
        error.set(None);
        let uid = enc(&id());
        leptos::task::spawn_local(async move {
            let result = match which {
                "reset-password" => {
                    api::post::<Value>(format!("/api/admin/users/{uid}/reset-password"), json!({}))
                        .await
                        .map(|d| temp.set(d["tempPassword"].as_str().map(str::to_owned)))
                        .map_err(|e| format!("Reset failed (HTTP {})", e.status))
                }
                "suspend" | "activate" => {
                    api::post::<Value>(format!("/api/admin/users/{uid}/{which}"), json!({}))
                        .await
                        .map(|_| ())
                        .map_err(|e| format!("Action failed (HTTP {})", e.status))
                }
                other => {
                    let body = match other {
                        "force-pw-change" => json!({ "force_pw_change": 1 }),
                        "promote" => json!({ "role": "admin" }),
                        _ => json!({ "role": "user" }),
                    };
                    api::write::<Value>(
                        Method::Patch,
                        format!("/api/admin/users/{uid}"),
                        Some(body),
                    )
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("Action failed (HTTP {})", e.status))
                }
            };
            match result {
                Ok(()) => reload(),
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };
    let delete = move || {
        let name = data
            .get_untracked()
            .map(|d| s(&d["user"], "username"))
            .unwrap_or_default();
        if !crate::browser::confirm(&format!(
            "Delete user \"{name}\" permanently? This cannot be undone."
        )) {
            return;
        }
        busy.set(true);
        error.set(None);
        let uid = enc(&id());
        leptos::task::spawn_local(async move {
            match api::write::<Value>(Method::Delete, format!("/api/admin/users/{uid}"), None).await
            {
                Ok(_) => crate::browser::reload_to("/admin/users"),
                Err(e) => error.set(Some(if e.status > 0 {
                    format!("Delete failed (HTTP {})", e.status)
                } else {
                    "Delete failed.".into()
                })),
            }
            busy.set(false);
        });
    };
    let btn = "rounded-lg px-3 py-1.5 text-xs font-medium transition-colors";
    view! {
        <AdminLayout title="User">
            {temp_password_dialog(temp)}
            {move || {
                if loading.get() {
                    return view! { <div class="flex justify-center py-16">{icons::loader2("h-6 w-6 animate-spin text-muted-foreground")}</div> }.into_any();
                }
                if let Some(message) = failed.get() {
                    return view! { <LoadError message=message on_retry=Callback::new(move |_| reload()) /> }.into_any();
                }
                let Some(d) = data.get() else {
                    return view! { <div class="text-center py-16 text-muted-foreground">"User not found."</div> }.into_any();
                };
                let user = d["user"].clone();
                let list = |k: &str| d[k].as_array().cloned().unwrap_or_default();
                let (sessions, watches, audit, logins) = (list("sessions"), list("watches"), list("auditLog"), list("loginAttempts"));
                let stats = d["stats"].clone();
                let active = n(&user, "is_active") != 0.0;
                let is_admin = s(&user, "role") == "admin";
                let names: Vec<String> = ["first_name", "last_name"].iter().map(|k| s(&user, k)).filter(|x| !x.is_empty()).collect();
                let now = now_ms();
                let tabs: [(&'static str, String, AnyView); 5] = [
                    ("overview", "Overview".into(), icons::monitor("h-3.5 w-3.5").into_any()),
                    ("sessions", format!("Sessions ({})", sessions.len()), icons::shield("h-3.5 w-3.5").into_any()),
                    ("watches", format!("Watches ({})", watches.len()), icons::film("h-3.5 w-3.5").into_any()),
                    ("audit", format!("Audit ({})", audit.len()), icons::scroll_text("h-3.5 w-3.5").into_any()),
                    ("logins", format!("Logins ({})", logins.len()), icons::log_in("h-3.5 w-3.5").into_any()),
                ];
                let or_dash = |k: &str| user[k].as_str().filter(|v| !v.is_empty()).unwrap_or("—").to_owned();
                let kv = |k: &'static str, v: String, right: &'static str| view! { <div class="flex justify-between text-sm gap-4"><span class="text-muted-foreground shrink-0">{k}</span><span class=right>{v}</span></div> };
                let body = match tab.get() {
                    "sessions" => view! {
                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                            <table class="w-full text-sm min-w-[600px]">
                                {head(&["IP Address", "User Agent", "Created", "Last Seen", "Expires", "Status"])}
                                <tbody class="divide-y divide-border">
                                    {sessions.iter().map(|x| {
                                        let expired = n(x, "expires_at") < now as f64;
                                        let ua = s(x, "user_agent");
                                        let ua_text = if ua.is_empty() { "—".to_owned() } else { ua.clone() };
                                        view! {
                                            <tr class="hover:bg-muted/20">
                                                <td class="px-4 py-3"><code class="text-xs bg-muted px-1.5 py-0.5 rounded">{x["ip_address"].as_str().unwrap_or("—").to_owned()}</code></td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground max-w-[200px] truncate" title=ua.clone()>{ua_text}</td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground">{fmt(x["created_at"].as_i64())}</td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground">{fmt(x["last_seen"].as_i64())}</td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground">{fmt(x["expires_at"].as_i64())}</td>
                                                <td class="px-4 py-3"><span class=format!("rounded-full px-2 py-0.5 text-xs font-medium {}", if expired { "bg-muted text-muted-foreground" } else { "bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700" })>{if expired { "Expired" } else { "Active" }}</span></td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                    {sessions.is_empty().then(|| empty_row(6, "No sessions."))}
                                </tbody>
                            </table>
                        </div>
                    }
                        .into_any(),
                    "watches" => view! {
                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                            <table class="w-full text-sm min-w-[700px]">
                                {head(&["Title", "Type", "S/E", "Progress", "Watch Time", "Started", "Done"])}
                                <tbody class="divide-y divide-border">
                                    {watches.iter().map(|w| view! {
                                        <tr class="hover:bg-muted/20">
                                            <td class="px-4 py-3">
                                                {w["series_title"].as_str().map(|t| view! { <span class="text-muted-foreground">{format!("{t} · ")}</span> })}
                                                <span class="font-medium">{s(w, "item_title")}</span>
                                            </td>
                                            <td class="px-4 py-3 text-xs capitalize text-muted-foreground">{s(w, "item_type")}</td>
                                            <td class="px-4 py-3 text-xs text-muted-foreground">{w["season_num"].as_i64().map(|sn| format!("S{sn}E{}", w["episode_num"].as_i64().map(|e| e.to_string()).unwrap_or_else(|| "null".into()))).unwrap_or_else(|| "—".into())}</td>
                                            <td class="px-4 py-3 text-xs text-muted-foreground">{w["progress_pct"].as_f64().map(|p| format!("{}%", p.round() as i64)).unwrap_or_else(|| "—".into())}</td>
                                            <td class="px-4 py-3 text-xs text-muted-foreground">{duration(w["watched_sec"].as_f64())}</td>
                                            <td class="px-4 py-3 text-xs text-muted-foreground">{fmt(w["started_at"].as_i64())}</td>
                                            <td class="px-4 py-3 text-center">{if n(w, "completed") != 0.0 { "✓" } else { "" }}</td>
                                        </tr>
                                    }).collect_view()}
                                    {watches.is_empty().then(|| empty_row(7, "No watch history."))}
                                </tbody>
                            </table>
                        </div>
                    }
                        .into_any(),
                    "audit" => view! {
                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                            <table class="w-full text-sm min-w-[600px]">
                                {head(&["Event", "Details", "IP", "Location", "When"])}
                                <tbody class="divide-y divide-border">
                                    {audit.iter().map(|e| {
                                        let details = s(e, "details");
                                        let details_text = if details.is_empty() { "—".to_owned() } else { details.clone() };
                                        let place: Vec<String> = ["city", "country"].iter().map(|k| s(e, k)).filter(|x| !x.is_empty()).collect();
                                        view! {
                                            <tr class="hover:bg-muted/20">
                                                <td class="px-4 py-3"><code class="text-xs bg-muted px-1.5 py-0.5 rounded">{s(e, "event_type")}</code></td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground max-w-[200px] truncate" title=details.clone()>{details_text}</td>
                                                <td class="px-4 py-3"><code class="text-xs">{e["ip_address"].as_str().unwrap_or("—").to_owned()}</code></td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground">{if place.is_empty() { "—".to_owned() } else { place.join(", ") }}</td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground">{fmt(e["created_at"].as_i64())}</td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                    {audit.is_empty().then(|| empty_row(5, "No audit events."))}
                                </tbody>
                            </table>
                        </div>
                    }
                        .into_any(),
                    "logins" => view! {
                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                            <table class="w-full text-sm min-w-[400px]">
                                {head(&["IP Address", "Result", "When"])}
                                <tbody class="divide-y divide-border">
                                    {logins.iter().map(|a| {
                                        let ok = n(a, "success") != 0.0;
                                        view! {
                                            <tr class="hover:bg-muted/20">
                                                <td class="px-4 py-3"><code class="text-xs bg-muted px-1.5 py-0.5 rounded">{s(a, "ip_address")}</code></td>
                                                <td class="px-4 py-3"><span class=format!("rounded-full px-2 py-0.5 text-xs font-medium {}", if ok { "bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700" } else { "bg-red-500/20 text-red-400 [[data-theme=light]_&]:text-red-700" })>{if ok { "Success" } else { "Failed" }}</span></td>
                                                <td class="px-4 py-3 text-xs text-muted-foreground">{fmt(a["created_at"].as_i64())}</td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                    {logins.is_empty().then(|| empty_row(3, "No login attempts recorded."))}
                                </tbody>
                            </table>
                        </div>
                    }
                        .into_any(),
                    _ => view! {
                        <div class="grid grid-cols-1 md:grid-cols-2 gap-6">
                            <div class="rounded-xl border border-border bg-card p-5 space-y-3">
                                <h3 class="text-sm font-semibold text-muted-foreground uppercase tracking-wider">"Profile"</h3>
                                {kv("Username", s(&user, "username"), "text-right break-all")}
                                {kv("Email", or_dash("email"), "text-right break-all")}
                                {kv("Display Name", or_dash("display_name"), "text-right break-all")}
                                {kv("First Name", or_dash("first_name"), "text-right break-all")}
                                {kv("Last Name", or_dash("last_name"), "text-right break-all")}
                                {kv("Location", or_dash("location"), "text-right break-all")}
                                {kv("Bio", or_dash("bio"), "text-right break-all")}
                                {kv("Role", s(&user, "role"), "text-right break-all")}
                                {kv("Force PW Change", if n(&user, "force_pw_change") != 0.0 { "Yes".into() } else { "No".into() }, "text-right break-all")}
                            </div>
                            <div class="rounded-xl border border-border bg-card p-5 space-y-3">
                                <h3 class="text-sm font-semibold text-muted-foreground uppercase tracking-wider">"Activity Stats"</h3>
                                {kv("Joined", fmt(user["created_at"].as_i64()), "text-right")}
                                {kv("Last Login", fmt(user["last_login"].as_i64()), "text-right")}
                                {kv("Total Watches", (n(&stats, "total_watches") as i64).to_string(), "text-right")}
                                {kv("Completed", (n(&stats, "completed_watches") as i64).to_string(), "text-right")}
                                {kv("Total Watch Time", duration(stats["total_watched_sec"].as_f64()), "text-right")}
                                {kv("Active Sessions", sessions.iter().filter(|x| n(x, "expires_at") > now as f64).count().to_string(), "text-right")}
                            </div>
                        </div>
                    }
                        .into_any(),
                };
                view! {
                    <div class="space-y-6">
                        <div class="flex items-start justify-between gap-4 flex-wrap">
                            <div class="flex items-center gap-3">
                                <a href="/admin/monitoring" class="rounded-lg p-2 hover:bg-muted transition-colors">{icons::arrow_left("h-4 w-4")}</a>
                                <div>
                                    <h1 class="text-2xl font-bold">{s(&user, "username")}</h1>
                                    {(!names.is_empty()).then(|| view! { <p class="text-sm text-muted-foreground">{names.join(" ")}</p> })}
                                </div>
                                <span class=format!("rounded-full px-2 py-0.5 text-xs font-medium {}", if active { "bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700" } else { "bg-red-500/20 text-red-400 [[data-theme=light]_&]:text-red-700" })>{if active { "Active" } else { "Suspended" }}</span>
                                {is_admin.then(|| view! { <span class="rounded-full px-2 py-0.5 text-xs font-medium bg-purple-500/20 text-purple-400 [[data-theme=light]_&]:text-purple-700">"Admin"</span> })}
                            </div>
                            <div class="flex flex-wrap gap-2">
                                <button on:click=move |_| act(if active { "suspend" } else { "activate" }) disabled=move || busy.get() class=format!("{btn} {}", if active { "bg-yellow-500/20 text-yellow-400 [[data-theme=light]_&]:text-yellow-800 hover:bg-yellow-500/30" } else { "bg-green-500/20 text-green-400 [[data-theme=light]_&]:text-green-700 hover:bg-green-500/30" })>{if active { "Suspend" } else { "Activate" }}</button>
                                <button on:click=move |_| act("reset-password") disabled=move || busy.get() class=format!("{btn} bg-muted hover:bg-muted/80")>"Reset Password"</button>
                                <button on:click=move |_| act("force-pw-change") disabled=move || busy.get() class=format!("{btn} bg-muted hover:bg-muted/80")>"Force PW Change"</button>
                                {if is_admin {
                                    view! { <button on:click=move |_| act("demote") disabled=move || busy.get() class=format!("{btn} bg-muted hover:bg-muted/80")>"Demote to User"</button> }.into_any()
                                } else {
                                    view! { <button on:click=move |_| act("promote") disabled=move || busy.get() class=format!("{btn} bg-purple-500/20 text-purple-400 [[data-theme=light]_&]:text-purple-700 hover:bg-purple-500/30")>"Promote to Admin"</button> }.into_any()
                                }}
                                {(!is_admin).then(|| { view! { <button on:click=move |_| delete() disabled=move || busy.get() class=format!("{btn} bg-red-500/20 text-red-400 [[data-theme=light]_&]:text-red-700 hover:bg-red-500/30")>"Delete Account"</button> } })}
                            </div>
                        </div>
                        <div aria-live="assertive" class="sr-only">{move || error.get().unwrap_or_default()}</div>
                        {move || error.get().map(|e| view! { <div class="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-2.5 text-sm font-medium text-red-400 [[data-theme=light]_&]:text-red-700">{e}</div> })}
                        <div class="flex gap-1 border-b border-border overflow-x-auto">
                            {tabs.into_iter().map(|(tid, label, icon)| view! {
                                <button on:click=move |_| tab.set(tid) class=move || format!("flex items-center gap-1.5 px-4 py-2.5 text-sm font-medium whitespace-nowrap border-b-2 transition-colors {}", if tab.get() == tid { "border-primary text-foreground" } else { "border-transparent text-muted-foreground hover:text-foreground" })>{icon}{label}</button>
                            }).collect_view()}
                        </div>
                        {body}
                    </div>
                }
                    .into_any()
            }}
        </AdminLayout>
    }
}
