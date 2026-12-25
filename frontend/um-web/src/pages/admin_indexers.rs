//! `/admin/indexers` (the list: health, categories, enable, test, test all, edit, delete, and the
//! credential cards for indexers that need an account), `/admin/indexers/search` (the raw manual
//! search with grab) and `/admin/indexers/compare` (two indexers, one query, side by side).

use std::collections::{BTreeSet, HashMap};

use leptos::prelude::*;
use serde_json::{json, Map, Value};

use crate::api::{self, Method};
use crate::dialog::focus_trap;
use crate::grab::{n, s};
use crate::icons;
use crate::pages::admin::AdminLayout;
use crate::ui::{enc, now_ms};

fn relative(ms: i64) -> String {
    let secs = (now_ms() - ms) / 1000;
    if secs < 60 {
        return format!("{secs}s ago");
    }
    let m = secs / 60;
    if m < 60 {
        return format!("{m}m ago");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h ago");
    }
    format!("{}d ago", h / 24)
}

/// The indexer pages' size format: one decimal under ten, none above, `—` for nothing.
fn size(bytes: f64) -> String {
    if bytes <= 0.0 {
        return "—".into();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (bytes, 0);
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 10.0 || i == 0 {
        format!("{v:.0} {}", units[i])
    } else {
        format!("{v:.1} {}", units[i])
    }
}

fn health(status: Option<&str>, last: Option<i64>) -> AnyView {
    let when = last.map(|l| view! { <span class="text-muted-foreground text-xs">{format!("({})", relative(l))}</span> });
    match status {
        Some("ok") => view! { <span class="flex items-center gap-1.5 text-sm"><span class="h-2 w-2 rounded-full bg-green-500 shrink-0"></span><span class="text-green-500 [[data-theme=light]_&]:text-green-700 font-medium">"OK"</span>{when}</span> }.into_any(),
        Some("error") => view! { <span class="flex items-center gap-1.5 text-sm"><span class="h-2 w-2 rounded-full bg-red-500 shrink-0"></span><span class="text-red-400 [[data-theme=light]_&]:text-red-700 font-medium">"Error"</span>{when}</span> }.into_any(),
        _ => view! { <span class="text-muted-foreground text-sm">"—"</span> }.into_any(),
    }
}

fn categories(cats: Option<Vec<Value>>) -> AnyView {
    let Some(cats) = cats else {
        return view! { <span class="text-muted-foreground text-xs">"Not probed"</span> }
            .into_any();
    };
    if cats.is_empty() {
        return view! { <span class="text-muted-foreground text-xs">"None advertised"</span> }
            .into_any();
    }
    let overflow: Vec<String> = cats.iter().skip(3).map(|c| s(c, "name")).collect();
    view! {
        <div class="flex flex-wrap gap-1 max-w-[14rem]">
            {cats.iter().take(3).map(|c| {
                let subs: Vec<String> = c["subcats"].as_array().map(|l| l.iter().map(|x| s(x, "name")).collect()).unwrap_or_default();
                let title = if subs.is_empty() { s(c, "name") } else { format!("{}: {}", s(c, "name"), subs.join(", ")) };
                view! { <span title=title class="rounded px-1.5 py-0.5 text-xs bg-muted text-muted-foreground">{s(c, "name")}</span> }
            }).collect_view()}
            {(!overflow.is_empty()).then(|| view! { <span title=overflow.join(", ") class="rounded px-1.5 py-0.5 text-xs bg-muted text-muted-foreground">{format!("+{}", overflow.len())}</span> })}
        </div>
    }
    .into_any()
}

#[derive(Clone, Default)]
struct Form {
    name: String,
    url: String,
    key: String,
    per_min: String,
    per_day: String,
    grabs: String,
}

const INPUT: &str = "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary";

/// The fields an indexer still needs, `{"name": "label"}`, in the order they are written (a
/// username before its password). A JSON map here would sort them by name.
fn pending_fields(json: &str) -> Vec<(String, String)> {
    struct Fields(Vec<(String, String)>);
    impl<'de> serde::Deserialize<'de> for Fields {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct InOrder;
            impl<'de> serde::de::Visitor<'de> for InOrder {
                type Value = Fields;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("an object of field names and labels")
                }
                fn visit_map<M: serde::de::MapAccess<'de>>(
                    self,
                    mut map: M,
                ) -> Result<Fields, M::Error> {
                    let mut out = Vec::new();
                    while let Some((key, label)) = map.next_entry::<String, Value>()? {
                        out.push((key, label.as_str().unwrap_or("").to_owned()));
                    }
                    Ok(Fields(out))
                }
            }
            d.deserialize_map(InOrder)
        }
    }
    serde_json::from_str::<Fields>(json)
        .map(|f| f.0)
        .unwrap_or_default()
}

#[component]
fn PendingCard(indexer: Value, on_activated: Callback<()>) -> impl IntoView {
    let id = n(&indexer, "id") as i64;
    let fields = pending_fields(indexer["pending_credentials"].as_str().unwrap_or_default());
    let values = RwSignal::new(
        fields
            .iter()
            .map(|(k, _)| (k.clone(), String::new()))
            .collect::<HashMap<_, _>>(),
    );
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let success = RwSignal::new(false);
    let activate = move || {
        busy.set(true);
        error.set(None);
        let creds: Map<String, Value> = values
            .get_untracked()
            .into_iter()
            .map(|(k, v)| (k, json!(v)))
            .collect();
        leptos::task::spawn_local(async move {
            match api::post::<Value>(
                format!("/api/indexer/{id}/activate"),
                json!({ "credentials": creds }),
            )
            .await
            {
                Ok(_) => {
                    success.set(true);
                    on_activated.run(());
                }
                Err(e) => error.set(Some(if e.status == 0 {
                    e.message
                } else if e.message.is_empty() {
                    format!("Activation failed ({})", e.status)
                } else {
                    e.message
                })),
            }
            busy.set(false);
        });
    };
    let base = s(&indexer, "base_url");
    let desc = s(&indexer, "description");
    view! {
        <div class="rounded-xl border border-border bg-card p-5">
            <div class="flex items-start justify-between gap-4 mb-3">
                <div>
                    <h3 class="font-semibold text-foreground">{s(&indexer, "name")}</h3>
                    {(!desc.is_empty()).then(|| view! { <p class="text-sm text-muted-foreground mt-0.5">{desc.clone()}</p> })}
                    {(!base.is_empty()).then(|| view! { <a href=base.clone() target="_blank" rel="noopener noreferrer" class="text-xs text-primary hover:underline">{base.clone()}</a> })}
                </div>
                <span class="shrink-0 rounded px-2 py-0.5 text-xs font-medium bg-yellow-600/20 text-yellow-400 [[data-theme=light]_&]:text-yellow-800">"Needs credentials"</span>
            </div>
            <Show
                when=move || !success.get()
                fallback=|| view! { <p class="text-sm text-green-400 [[data-theme=light]_&]:text-green-700">"Activated successfully."</p> }
            >
                <form class="space-y-3" on:submit=move |ev| { ev.prevent_default(); activate(); }>
                    {fields.iter().map(|(key, label)| {
                        let secret = { let k = key.to_lowercase(); k.contains("key") || k.contains("pass") };
                        let (k1, k2) = (key.clone(), key.clone());
                        view! {
                            <div>
                                <label class="block text-xs text-muted-foreground mb-1">{label.clone()}</label>
                                <input type=if secret { "password" } else { "text" } required placeholder=label.clone()
                                    prop:value=move || values.with(|v| v.get(&k1).cloned().unwrap_or_default())
                                    on:input=move |ev| { let val = event_target_value(&ev); values.update(|v| { v.insert(k2.clone(), val); }); }
                                    class=format!("{INPUT} font-mono") />
                            </div>
                        }
                    }).collect_view()}
                    {move || error.get().map(|e| view! { <p class="text-xs text-red-400 [[data-theme=light]_&]:text-red-700 bg-red-500/10 rounded px-3 py-2">{e}</p> })}
                    <button type="submit" disabled=move || busy.get() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50">
                        {move || busy.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                        {move || if busy.get() { "Testing & Enabling…" } else { "Test & Enable" }}
                    </button>
                </form>
            </Show>
        </div>
    }
}

/// A test's state for one row: running, or its answer.
#[derive(Clone)]
enum Test {
    Running,
    Done(Value),
}

#[component]
pub fn Indexers() -> impl IntoView {
    let indexers = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let error = RwSignal::new(None::<String>);
    let modal = RwSignal::new(false);
    let editing = RwSignal::new(None::<i64>);
    let form = RwSignal::new(Form::default());
    let form_errors = RwSignal::new((None::<String>, None::<String>));
    let submitting = RwSignal::new(false);
    let tests = RwSignal::new(HashMap::<i64, Test>::new());
    let testing_all = RwSignal::new(false);
    let summary = RwSignal::new(None::<(usize, usize)>);
    let toggling = RwSignal::new(BTreeSet::<i64>::new());

    let fetch = move || {
        loading.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Vec<Value>>("/api/indexer").await {
                Ok(list) => {
                    let _ = indexers.try_set(list);
                }
                Err(e) => {
                    let _ = error.try_set(Some(if e.status == 0 {
                        e.message
                    } else {
                        format!("Failed to load indexers ({})", e.status)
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
    let pending = Memo::new(move |_| {
        indexers
            .get()
            .into_iter()
            .filter(|i| n(i, "requires_auth") == 1.0 && n(i, "enabled") == 0.0)
            .collect::<Vec<_>>()
    });
    let open_add = move || {
        error.set(None);
        editing.set(None);
        form.set(Form {
            per_min: "0".into(),
            per_day: "0".into(),
            grabs: "0".into(),
            ..Default::default()
        });
        form_errors.set((None, None));
        modal.set(true);
    };
    let open_edit = move |row: Value| {
        error.set(None);
        editing.set(row["id"].as_i64());
        form.set(Form {
            name: s(&row, "name"),
            url: s(&row, "torznab_url"),
            key: String::new(),
            per_min: (n(&row, "rate_limit_per_min") as i64).to_string(),
            per_day: (n(&row, "rate_limit_queries_per_day") as i64).to_string(),
            grabs: (n(&row, "rate_limit_grabs_per_day") as i64).to_string(),
        });
        form_errors.set((None, None));
        modal.set(true);
    };
    let close = move || {
        modal.set(false);
        editing.set(None);
        form.set(Form::default());
        form_errors.set((None, None));
    };
    let submit = move || {
        let f = form.get_untracked();
        let errs = (
            f.name
                .trim()
                .is_empty()
                .then(|| "Name is required".to_owned()),
            f.url
                .trim()
                .is_empty()
                .then(|| "Torznab URL is required".to_owned()),
        );
        let bad = errs.0.is_some() || errs.1.is_some();
        form_errors.set(errs);
        if bad {
            return;
        }
        submitting.set(true);
        error.set(None);
        let limit = |v: &str| v.trim().parse::<i64>().unwrap_or(0).max(0);
        let body = json!({
            "name": f.name.trim(), "torznab_url": f.url.trim(), "api_key": f.key.trim(),
            "rate_limit_per_min": limit(&f.per_min), "rate_limit_queries_per_day": limit(&f.per_day), "rate_limit_grabs_per_day": limit(&f.grabs),
        });
        let target = editing.get_untracked();
        leptos::task::spawn_local(async move {
            let result = match target {
                Some(id) => {
                    api::write::<Value>(Method::Patch, format!("/api/indexer/{id}"), Some(body))
                        .await
                }
                None => api::post::<Value>("/api/indexer", body).await,
            };
            match result {
                Ok(_) => {
                    close();
                    fetch();
                }
                Err(e) => error.set(Some(if e.message.is_empty() {
                    format!("Request failed ({})", e.status)
                } else {
                    e.message
                })),
            }
            submitting.set(false);
        });
    };
    let delete = move |id: i64, name: String| {
        if !crate::browser::confirm(&format!(
            "Delete indexer \"{name}\"? This cannot be undone."
        )) {
            return;
        }
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(Method::Delete, format!("/api/indexer/{id}"), None).await {
                Ok(_) => fetch(),
                Err(e) => error.set(Some(format!("Delete failed ({})", e.status))),
            }
        });
    };
    let toggle = move |id: i64, enabled: bool| {
        if toggling.with_untracked(|t| t.contains(&id)) {
            return;
        }
        toggling.update(|t| {
            t.insert(id);
        });
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Patch,
                format!("/api/indexer/{id}"),
                Some(json!({ "enabled": if enabled { 0 } else { 1 } })),
            )
            .await
            {
                Ok(_) => fetch(),
                Err(e) => error.set(Some(format!("Toggle failed ({})", e.status))),
            }
            toggling.update(|t| {
                t.remove(&id);
            });
        });
    };
    async fn run_test(id: i64, tests: RwSignal<HashMap<i64, Test>>) -> bool {
        tests.update(|t| {
            t.insert(id, Test::Running);
        });
        let result = match api::post::<Value>(format!("/api/indexer/{id}/test"), json!({})).await {
            Ok(d) => d,
            Err(e) => {
                json!({ "status": "error", "responseTimeMs": 0, "errorMessage": if e.message.is_empty() { "Network error".to_owned() } else { e.message } })
            }
        };
        let ok = result["status"].as_str() == Some("ok");
        let _ = tests.try_update(|t| {
            t.insert(id, Test::Done(result));
        });
        ok
    }
    let test_one = move |id: i64| {
        error.set(None);
        leptos::task::spawn_local(async move {
            run_test(id, tests).await;
            fetch();
        });
    };
    let test_all = move || {
        let targets: Vec<i64> = indexers
            .get_untracked()
            .iter()
            .filter(|i| !(n(i, "requires_auth") == 1.0 && n(i, "enabled") == 0.0))
            .map(|i| n(i, "id") as i64)
            .collect();
        if targets.is_empty() {
            return;
        }
        testing_all.set(true);
        summary.set(None);
        error.set(None);
        // Four at a time, as the reference's worker pool did.
        let queue = StoredValue::new(targets);
        let done = RwSignal::new((0usize, 0usize));
        let workers = queue.with_value(|q| q.len().min(4));
        let finished = RwSignal::new(0usize);
        for _ in 0..workers {
            leptos::task::spawn_local(async move {
                while let Some(id) = queue
                    .try_update_value(|q| {
                        if q.is_empty() {
                            None
                        } else {
                            Some(q.remove(0))
                        }
                    })
                    .flatten()
                {
                    let ok = run_test(id, tests).await;
                    done.update(|d| if ok { d.0 += 1 } else { d.1 += 1 });
                }
                finished.update(|f| *f += 1);
                // `None` once the page has been left.
                if finished.try_get_untracked() == Some(workers) {
                    summary.set(done.try_get_untracked());
                    testing_all.set(false);
                    fetch();
                }
            });
        }
    };

    let field = move |label: &'static str,
                      required: bool,
                      value: Box<dyn Fn(&Form) -> String + Send + Sync>,
                      set: fn(&mut Form, String),
                      placeholder: Signal<String>,
                      mono: bool,
                      number: bool| {
        let value = std::sync::Arc::new(value);
        view! {
            <div>
                <label class="block text-xs text-muted-foreground mb-1">{label}{required.then(|| view! { " " <span class="text-red-400 [[data-theme=light]_&]:text-red-700">"*"</span> })}</label>
                <input type=if number { "number" } else { "text" } min=number.then_some("0") placeholder=move || placeholder.get()
                    prop:value={ let value = value.clone(); move || form.with(|f| value(f)) }
                    on:input=move |ev| { let v = event_target_value(&ev); form.update(|f| set(f, v)); }
                    class=format!("{INPUT}{}", if mono { " font-mono" } else { "" }) />
            </div>
        }
    };

    view! {
        <AdminLayout title="Indexers">
            <div class="space-y-8">
                {move || error.get().map(|e| view! { <div class="rounded-lg bg-red-500/15 border border-red-500/30 px-4 py-3 text-sm text-red-400 [[data-theme=light]_&]:text-red-700">{e}</div> })}
                {move || summary.get().map(|(ok, bad)| view! {
                    <div class=format!("rounded-lg border px-4 py-3 text-sm {}", if bad > 0 { "bg-yellow-500/10 border-yellow-500/30 text-yellow-400 [[data-theme=light]_&]:text-yellow-800" } else { "bg-green-500/10 border-green-500/30 text-green-500 [[data-theme=light]_&]:text-green-700" })>
                        "Test All finished: " <span class="font-semibold">{format!("{ok} ok")}</span>
                        {(bad > 0).then(|| view! { <span class="font-semibold">{format!(", {bad} error{}", if bad == 1 { "" } else { "s" })}</span> " — scroll the table for which ones." })}
                    </div>
                })}
                <div class="flex flex-wrap items-center justify-between gap-3">
                    <h1 class="text-2xl font-bold text-foreground">"Indexers"</h1>
                    <div class="flex flex-wrap items-center gap-2">
                        <a href="/admin/indexers/search" class="rounded-lg border border-border px-4 py-2 text-sm font-semibold text-foreground hover:bg-muted">"Manual Search"</a>
                        <a href="/admin/indexers/compare" class="rounded-lg border border-border px-4 py-2 text-sm font-semibold text-foreground hover:bg-muted">"Compare Indexers"</a>
                        <button on:click=move |_| test_all() disabled=move || testing_all.get() || loading.get() class="flex items-center gap-2 rounded-lg border border-border px-4 py-2 text-sm font-semibold text-foreground hover:bg-muted disabled:opacity-50">
                            {move || testing_all.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                            {move || if testing_all.get() { "Testing All…" } else { "Test All" }}
                        </button>
                        <button on:click=move |_| open_add() class="rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90">"Add Indexer"</button>
                    </div>
                </div>
                <section>
                    {move || if loading.get() && indexers.with(Vec::is_empty) {
                        icons::loader2("h-5 w-5 animate-spin text-muted-foreground").into_any()
                    } else {
                        let list = indexers.get();
                        let empty = list.is_empty();
                        view! {
                            <div class="rounded-xl border border-border bg-card overflow-x-auto">
                                <table class="w-full text-sm">
                                    <thead><tr class="border-b border-border">
                                        {["Name", "URL", "Status", "Categories", "Enabled", "Actions"].into_iter().map(|h| view! { <th class="px-4 py-2 text-left text-muted-foreground font-medium">{h}</th> }).collect_view()}
                                    </tr></thead>
                                    <tbody class="divide-y divide-border">
                                        {list.into_iter().map(|row| {
                                            let id = n(&row, "id") as i64;
                                            let name = s(&row, "name");
                                            let enabled = n(&row, "enabled") == 1.0;
                                            let (qd, gd) = (n(&row, "rate_limit_queries_per_day") as i64, n(&row, "rate_limit_grabs_per_day") as i64);
                                            let url = s(&row, "torznab_url");
                                            let stored_cats = row["caps_categories"].as_str().and_then(|j| serde_json::from_str::<Vec<Value>>(j).ok());
                                            let unparsable = row["caps_categories"].as_str().is_some() && stored_cats.is_none();
                                            let health_status = row["health_status"].as_str().map(str::to_owned);
                                            let last_check = row["last_health_check"].as_i64();
                                            let row_edit = row.clone();
                                            let n_del = name.clone();
                                            let test = move || tests.with(|t| t.get(&id).cloned());
                                            view! {
                                                <tr>
                                                    <td class="px-4 py-3">
                                                        <span class="font-medium text-foreground">{name.clone()}</span>
                                                        {(qd > 0 || gd > 0).then(|| view! {
                                                            <span class="block text-xs text-muted-foreground mt-0.5">
                                                                {(qd > 0).then(|| format!("Queries: {}/{qd} today", n(&row, "daily_query_count") as i64))}
                                                                {(qd > 0 && gd > 0).then_some(" · ")}
                                                                {(gd > 0).then(|| format!("Grabs: {}/{gd} today", n(&row, "daily_grab_count") as i64))}
                                                            </span>
                                                        })}
                                                    </td>
                                                    <td class="px-4 py-3 text-muted-foreground max-w-xs"><span class="truncate block font-mono text-xs" title=url.clone()>{url.clone()}</span></td>
                                                    <td class="px-4 py-3">
                                                        {let hs = health_status.clone(); move || match test() {
                                                            Some(Test::Done(r)) => {
                                                                let ok = r["status"].as_str() == Some("ok");
                                                                view! {
                                                                    <span class="flex items-center gap-1.5 text-sm">
                                                                        <span class=format!("h-2 w-2 rounded-full shrink-0 {}", if ok { "bg-green-500" } else { "bg-red-500" })></span>
                                                                        {if ok {
                                                                            view! { <span class="text-green-500 [[data-theme=light]_&]:text-green-700 font-medium">"OK " <span class="text-muted-foreground font-normal text-xs">{format!("({}ms)", n(&r, "responseTimeMs") as i64)}</span></span> }.into_any()
                                                                        } else {
                                                                            view! { <span class="text-red-400 [[data-theme=light]_&]:text-red-700 font-medium" title=s(&r, "errorMessage")>"Error"</span> }.into_any()
                                                                        }}
                                                                    </span>
                                                                }
                                                                    .into_any()
                                                            }
                                                            _ => health(hs.as_deref(), last_check),
                                                        }}
                                                    </td>
                                                    <td class="px-4 py-3">
                                                        {let stored = stored_cats.clone(); move || match test() {
                                                            Some(Test::Done(r)) if r.get("categories").is_some() => categories(r["categories"].as_array().cloned()),
                                                            _ if unparsable => view! { <span class="text-muted-foreground text-xs">"—"</span> }.into_any(),
                                                            _ => categories(stored.clone()),
                                                        }}
                                                    </td>
                                                    <td class="px-4 py-3">
                                                        <button on:click=move |_| toggle(id, enabled) disabled=move || toggling.with(|t| t.contains(&id)) aria-label=if enabled { "Disable indexer" } else { "Enable indexer" }
                                                            class=format!("relative inline-flex h-5 w-9 shrink-0 cursor-pointer rounded-full border-2 border-transparent transition-colors focus:outline-none disabled:opacity-50 {}", if enabled { "bg-primary" } else { "bg-muted" })>
                                                            <span class=format!("inline-block h-4 w-4 transform rounded-full bg-white shadow transition-transform {}", if enabled { "translate-x-4" } else { "translate-x-0" })></span>
                                                        </button>
                                                    </td>
                                                    <td class="px-4 py-3">
                                                        <div class="flex items-center gap-1">
                                                            <button on:click=move |_| test_one(id) disabled=move || matches!(test(), Some(Test::Running)) title="Test indexer" class="flex items-center gap-1 rounded px-2 py-1 text-xs hover:bg-muted disabled:opacity-50">
                                                                {move || if matches!(test(), Some(Test::Running)) { icons::loader2("h-3 w-3 animate-spin").into_any() } else { icons::flask_conical("h-3 w-3").into_any() }}
                                                                "Test"
                                                            </button>
                                                            <button on:click=move |_| open_edit(row_edit.clone()) title="Edit indexer" class="rounded p-1 hover:bg-muted">{icons::pencil("h-3 w-3")}</button>
                                                            <button on:click=move |_| delete(id, n_del.clone()) title="Delete indexer" class="rounded p-1 hover:bg-red-500/20 text-red-400 [[data-theme=light]_&]:text-red-700">{icons::trash2("h-3 w-3")}</button>
                                                        </div>
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                        {empty.then(|| view! { <tr><td colspan="6" class="px-4 py-8 text-center text-muted-foreground">"No indexers configured. Add one to get started."</td></tr> })}
                                    </tbody>
                                </table>
                            </div>
                        }
                            .into_any()
                    }}
                </section>
                // Keyed, and left alone while the list reloads, so a test or an edit elsewhere on
                // the page does not wipe credentials that are half typed.
                <Show when=move || pending.with(|p| !p.is_empty())>
                        <section class="space-y-4">
                            <div>
                                <h2 class="text-lg font-semibold text-foreground">"Pending Indexers"</h2>
                                <p class="text-sm text-muted-foreground mt-0.5">"These indexers require account credentials. Enter them below to test and enable."</p>
                            </div>
                            <div class="grid gap-4 sm:grid-cols-2">
                                <For each=move || pending.get() key=|i| n(i, "id") as i64 let:i>
                                    <PendingCard indexer=i on_activated=Callback::new(move |_| fetch()) />
                                </For>
                            </div>
                        </section>
                </Show>
                <Show when=move || modal.get()>
                    <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60" on:click=move |ev| { if ev.target() == ev.current_target() { close() } }>
                        <div use:focus_trap=Callback::new(move |_| close()) role="dialog" aria-modal="true" aria-labelledby="indexer-modal-title" class="w-full max-w-md rounded-xl border border-border bg-card p-6 shadow-xl mx-4">
                            <h2 id="indexer-modal-title" class="text-lg font-semibold mb-5">{move || if editing.get().is_some() { "Edit Indexer" } else { "Add Indexer" }}</h2>
                            <form class="space-y-4" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                                {field("Name", true, Box::new(|f| f.name.clone()), |f, v| f.name = v, Signal::derive(|| "e.g. My Tracker".to_owned()), false, false)}
                                {move || form_errors.get().0.map(|e| view! { <p class="-mt-3 text-xs text-red-400 [[data-theme=light]_&]:text-red-700">{e}</p> })}
                                {field("Torznab URL", true, Box::new(|f| f.url.clone()), |f, v| f.url = v, Signal::derive(|| "https://tracker.example.com/api/torznab/".to_owned()), true, false)}
                                {move || form_errors.get().1.map(|e| view! { <p class="-mt-3 text-xs text-red-400 [[data-theme=light]_&]:text-red-700">{e}</p> })}
                                {field("API Key", false, Box::new(|f| f.key.clone()), |f, v| f.key = v, Signal::derive(move || if editing.get().is_some() { "leave blank to keep current key".to_owned() } else { "leave blank if not required".to_owned() }), false, false)}
                                <div>
                                    {field("Rate limit (searches/min)", false, Box::new(|f| f.per_min.clone()), |f, v| f.per_min = v, Signal::derive(|| "0 = unlimited".to_owned()), false, true)}
                                    <p class="mt-1 text-xs text-muted-foreground">"0 = unlimited. Caps searches/min to this indexer to avoid tripping a tracker's query limit."</p>
                                </div>
                                {field("Queries/day limit (0 = unlimited)", false, Box::new(|f| f.per_day.clone()), |f, v| f.per_day = v, Signal::derive(|| "0 = unlimited".to_owned()), false, true)}
                                {field("Grabs/day limit (0 = unlimited)", false, Box::new(|f| f.grabs.clone()), |f, v| f.grabs = v, Signal::derive(|| "0 = unlimited".to_owned()), false, true)}
                                // Here too: the page's own notice is behind this dialog.
                                {move || error.get().map(|e| view! { <p role="alert" class="rounded bg-red-500/10 px-3 py-2 text-xs text-red-400 [[data-theme=light]_&]:text-red-700">{e}</p> })}
                                <div class="flex justify-end gap-2 pt-2">
                                    <button type="button" on:click=move |_| close() class="rounded-lg border border-border px-4 py-2 text-sm font-medium hover:bg-muted">"Cancel"</button>
                                    <button type="submit" disabled=move || submitting.get() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50">
                                        {move || submitting.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                                        {move || if editing.get().is_some() { "Save" } else { "Add" }}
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

const CATEGORIES: [(&str, &str); 10] = [
    ("2000", "Movies"),
    ("2040", "Movies/HD"),
    ("2045", "Movies/UHD"),
    ("5000", "TV"),
    ("5040", "TV/HD"),
    ("5045", "TV/UHD"),
    ("5070", "TV/Anime"),
    ("5080", "TV/Documentary"),
    ("3000", "Audio"),
    ("7000", "Books"),
];

fn back_link() -> impl IntoView {
    view! { <a href="/admin/indexers" class="inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground mb-2">{icons::arrow_left("h-4 w-4")}" Indexers"</a> }
}

#[component]
pub fn IndexerSearch() -> impl IntoView {
    let q = RwSignal::new(String::new());
    let cats = RwSignal::new(BTreeSet::<&'static str>::new());
    let loading = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let results = RwSignal::new(None::<Vec<Value>>);
    let grabbing = RwSignal::new(BTreeSet::<String>::new());
    let grabbed = RwSignal::new(BTreeSet::<String>::new());
    let search = move || {
        let query = q.get_untracked().trim().to_owned();
        if query.is_empty() {
            return;
        }
        loading.set(true);
        error.set(None);
        results.set(None);
        let mut qs = format!("q={}", enc(&query));
        let picked = cats.get_untracked();
        if !picked.is_empty() {
            qs.push_str(&format!(
                "&cats={}",
                enc(&picked.into_iter().collect::<Vec<_>>().join(","))
            ));
        }
        leptos::task::spawn_local(async move {
            match api::get::<Value>(format!("/api/torznab/search?{qs}")).await {
                Ok(d) => results.set(Some(d["results"].as_array().cloned().unwrap_or_default())),
                Err(e) => error.set(Some(if e.status == 0 {
                    e.message
                } else {
                    format!("Search failed ({})", e.status)
                })),
            }
            loading.set(false);
        });
    };
    let grab = move |r: Value| {
        let url = [s(&r, "magnetUrl"), s(&r, "downloadUrl")]
            .into_iter()
            .find(|u| !u.is_empty());
        let Some(url) = url else { return };
        let key = Some(s(&r, "infoHash"))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| url.clone());
        grabbing.update(|g| {
            g.insert(key.clone());
        });
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::post_form("/api/qbit/torrents/add", vec![("urls", url)]).await {
                Ok(_) => grabbed.update(|g| {
                    g.insert(key.clone());
                }),
                Err(e) => error.set(Some(format!("Add failed ({})", e.status))),
            }
            grabbing.update(|g| {
                g.remove(&key);
            });
        });
    };
    view! {
        <AdminLayout title="Manual Search">
            <div class="space-y-6">
                <div>
                    {back_link()}
                    <h1 class="text-2xl font-bold text-foreground">"Manual Search"</h1>
                    <p class="text-sm text-muted-foreground mt-1">"Debug tool — searches every enabled indexer directly. Grab bypasses quality profiles and gates and adds the raw release straight to the download client."</p>
                </div>
                <form class="space-y-3 rounded-xl border border-border bg-card p-5" on:submit=move |ev| { ev.prevent_default(); search(); }>
                    <div>
                        <label class="block text-xs text-muted-foreground mb-1">"Query"</label>
                        <input type="text" bind:value=q placeholder="e.g. The Movie 2024" class=INPUT />
                    </div>
                    <div>
                        <label class="block text-xs text-muted-foreground mb-1">"Categories (optional — leave empty for all)"</label>
                        <div class="flex flex-wrap gap-2">
                            {CATEGORIES.iter().map(|(id, name)| {
                                let id = *id;
                                view! {
                                    <button type="button" on:click=move |_| cats.update(|c| { if !c.remove(id) { c.insert(id); } })
                                        class=move || format!("rounded px-2 py-1 text-xs font-medium border transition-colors {}", if cats.with(|c| c.contains(id)) { "bg-primary text-primary-foreground border-primary" } else { "bg-muted text-muted-foreground border-border hover:text-foreground" })>{*name}</button>
                                }
                            }).collect_view()}
                        </div>
                    </div>
                    <button type="submit" disabled=move || loading.get() || q.get().trim().is_empty() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50">
                        {move || if loading.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::search("h-4 w-4").into_any() }}
                        {move || if loading.get() { "Searching…" } else { "Search" }}
                    </button>
                    {move || error.get().map(|e| view! { <p class="text-xs text-red-400 [[data-theme=light]_&]:text-red-700 bg-red-500/10 rounded px-3 py-2">{e}</p> })}
                </form>
                {move || results.get().map(|list| view! {
                    <section class="rounded-xl border border-border bg-card overflow-x-auto">
                        <div class="px-5 py-3 border-b border-border text-sm text-muted-foreground">{format!("{} result{}", list.len(), if list.len() == 1 { "" } else { "s" })}</div>
                        {if list.is_empty() {
                            view! { <p class="p-5 text-sm text-muted-foreground">"No results."</p> }.into_any()
                        } else {
                            view! {
                                <table class="w-full text-sm">
                                    <thead><tr class="text-left text-xs text-muted-foreground border-b border-border">
                                        <th class="px-4 py-2 font-medium">"Title"</th><th class="px-4 py-2 font-medium">"Indexer"</th><th class="px-4 py-2 font-medium">"Size"</th><th class="px-4 py-2 font-medium">"S/L"</th><th class="px-4 py-2 font-medium"></th>
                                    </tr></thead>
                                    <tbody>
                                        {list.into_iter().map(|r| {
                                            let key = [s(&r, "infoHash"), s(&r, "magnetUrl"), s(&r, "downloadUrl")].into_iter().find(|k| !k.is_empty()).unwrap_or_default();
                                            let can = !s(&r, "magnetUrl").is_empty() || !s(&r, "downloadUrl").is_empty();
                                            let (k1, k2, k3) = (key.clone(), key.clone(), key.clone());
                                            let title = s(&r, "title");
                                            let rr = r.clone();
                                            view! {
                                                <tr class="border-b border-border last:border-0">
                                                    <td class="px-4 py-2 text-foreground max-w-md truncate" title=title.clone()>{title.clone()}</td>
                                                    <td class="px-4 py-2 text-muted-foreground whitespace-nowrap">{s(&r, "indexerName")}</td>
                                                    <td class="px-4 py-2 text-muted-foreground whitespace-nowrap">{size(n(&r, "size"))}</td>
                                                    <td class="px-4 py-2 whitespace-nowrap"><span class="text-green-500 [[data-theme=light]_&]:text-green-700">{n(&r, "seeders") as i64}</span>" / "<span class="text-muted-foreground">{n(&r, "leechers") as i64}</span></td>
                                                    <td class="px-4 py-2 text-right">
                                                        <button on:click=move |_| grab(rr.clone()) disabled=move || !can || grabbing.with(|g| g.contains(&k1)) || grabbed.with(|g| g.contains(&k1)) class="inline-flex items-center gap-1 rounded px-2 py-1 text-xs font-medium bg-muted text-muted-foreground hover:text-foreground disabled:opacity-50">
                                                            {move || if grabbing.with(|g| g.contains(&k2)) { icons::loader2("h-3 w-3 animate-spin").into_any() } else { icons::download("h-3 w-3").into_any() }}
                                                            {move || if grabbed.with(|g| g.contains(&k3)) { "Grabbed" } else if grabbing.with(|g| g.contains(&k3)) { "Grabbing…" } else { "Grab" }}
                                                        </button>
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                    </tbody>
                                </table>
                            }
                                .into_any()
                        }}
                    </section>
                })}
            </div>
        </AdminLayout>
    }
}

/// The likely other half of a native/proxy pair: the first indexer whose name contains this one's
/// or is contained by it.
fn suggest_twin(native: &Value, all: &[Value]) -> Option<i64> {
    let me = s(native, "name").to_lowercase();
    all.iter()
        .find(|c| {
            c["id"] != native["id"] && {
                let other = s(c, "name").to_lowercase();
                other.contains(&me) || me.contains(&other)
            }
        })
        .and_then(|c| c["id"].as_i64())
}

fn result_card(side: &Value, label: &'static str) -> impl IntoView {
    let ok = side["status"].as_str() == Some("ok");
    let count = n(side, "resultCount") as i64;
    let ms = n(side, "responseTimeMs") as i64;
    let sample = side["sample"].as_array().cloned().unwrap_or_default();
    let name = s(side, "indexerName");
    view! {
        <div class="rounded-xl border border-border bg-card p-5 flex-1 min-w-0">
            <div class="flex items-center justify-between gap-2 mb-1">
                <h3 class="font-semibold text-foreground truncate" title=name.clone()>{name.clone()}</h3>
                <span class="shrink-0 rounded px-2 py-0.5 text-xs font-medium bg-muted text-muted-foreground">{label}</span>
            </div>
            <p class="text-xs text-muted-foreground mb-3">{s(side, "searchType")}</p>
            {if ok {
                view! { <p class="text-sm mb-3"><span class="text-green-500 [[data-theme=light]_&]:text-green-700 font-medium">{format!("{count} result{}", if count == 1 { "" } else { "s" })}</span><span class="text-muted-foreground">{format!(" in {ms}ms")}</span></p> }.into_any()
            } else {
                view! { <p class="text-sm text-red-400 [[data-theme=light]_&]:text-red-700 bg-red-500/10 rounded px-3 py-2 mb-3">{format!("Error after {ms}ms: {}", s(side, "errorMessage"))}</p> }.into_any()
            }}
            {(!sample.is_empty()).then(|| view! {
                <table class="w-full text-xs">
                    <thead><tr class="text-left text-muted-foreground border-b border-border"><th class="py-1 font-medium">"Title"</th><th class="py-1 font-medium">"Size"</th><th class="py-1 font-medium">"S/L"</th><th class="py-1 font-medium">"Hash"</th></tr></thead>
                    <tbody>
                        {sample.iter().map(|r| { let t = s(r, "title"); view! {
                            <tr class="border-b border-border last:border-0">
                                <td class="py-1 pr-2 text-foreground max-w-[16rem] truncate" title=t.clone()>{t.clone()}</td>
                                <td class="py-1 pr-2 text-muted-foreground whitespace-nowrap">{size(n(r, "size"))}</td>
                                <td class="py-1 pr-2 whitespace-nowrap"><span class="text-green-500 [[data-theme=light]_&]:text-green-700">{n(r, "seeders") as i64}</span>" / "<span class="text-muted-foreground">{n(r, "leechers") as i64}</span></td>
                                <td class="py-1 text-muted-foreground">{if r["hasHash"].as_bool() == Some(true) { "yes" } else { "no" }}</td>
                            </tr>
                        } }).collect_view()}
                    </tbody>
                </table>
            })}
        </div>
    }
}

#[component]
pub fn Compare() -> impl IntoView {
    let indexers = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let id_a = RwSignal::new(None::<i64>);
    let id_b = RwSignal::new(None::<i64>);
    let q = RwSignal::new(String::new());
    let imdb = RwSignal::new(String::new());
    let running = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let result = RwSignal::new(None::<Value>);
    let suggested = RwSignal::new(false);
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            leptos::task::spawn_local(async move {
                match api::get::<Vec<Value>>("/api/indexer").await {
                    Ok(mut list) => {
                        list.sort_by_key(|i| s(i, "name").to_lowercase());
                        indexers.set(list);
                    }
                    Err(_) => error.set(Some("Failed to load indexers".into())),
                }
                loading.set(false);
            });
        }
    });
    let pick_a = move |v: String| {
        let id = v.parse::<i64>().ok();
        id_a.set(id);
        result.set(None);
        let Some(id) = id else { return };
        let all = indexers.get_untracked();
        let Some(native) = all.iter().find(|i| i["id"].as_i64() == Some(id)) else {
            return;
        };
        match suggest_twin(native, &all) {
            Some(t) => {
                id_b.set(Some(t));
                suggested.set(true);
            }
            None => {
                id_b.set(None);
                suggested.set(false);
            }
        }
    };
    let ready = move || {
        id_a.get().is_some()
            && id_b.get().is_some()
            && (!q.get().trim().is_empty() || !imdb.get().trim().is_empty())
    };
    let compare = move || {
        let (Some(a), Some(b)) = (id_a.get_untracked(), id_b.get_untracked()) else {
            return;
        };
        let (query, imdbid) = (
            q.get_untracked().trim().to_owned(),
            imdb.get_untracked().trim().to_owned(),
        );
        if query.is_empty() && imdbid.is_empty() {
            return;
        }
        running.set(true);
        error.set(None);
        result.set(None);
        let mut body = json!({ "indexerAId": a, "indexerBId": b });
        if !query.is_empty() {
            body["q"] = json!(query);
        }
        if !imdbid.is_empty() {
            body["imdbid"] = json!(imdbid);
        }
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/admin/indexers/compare", body).await {
                Ok(d) => result.set(Some(d)),
                Err(e) => error.set(Some(if e.message.is_empty() {
                    format!("Compare failed ({})", e.status)
                } else {
                    e.message
                })),
            }
            running.set(false);
        });
    };
    let options = move |selected: RwSignal<Option<i64>>| {
        move || {
            let now = selected.get();
            view! {
                <option value="" selected=now.is_none()>"Select…"</option>
                {indexers.get().into_iter().map(|i| { let id = n(&i, "id") as i64; view! { <option value=id.to_string() selected=now == Some(id)>{format!("{} ({})", s(&i, "name"), s(&i, "search_type"))}</option> } }).collect_view()}
            }
        }
    };
    view! {
        <AdminLayout title="Compare Indexers">
            <div class="space-y-6">
                <div>
                    {back_link()}
                    <h1 class="text-2xl font-bold text-foreground">"Compare Indexers"</h1>
                    <p class="text-sm text-muted-foreground mt-1">"Runs the same query against two indexers independently — no merge, no dedup — so a native adapter's standalone results are visible instead of being masked by whichever side the live search fan-out keeps. Neither side's health/backoff/quota is affected."</p>
                </div>
                <form class="space-y-3 rounded-xl border border-border bg-card p-5" on:submit=move |ev| { ev.prevent_default(); compare(); }>
                    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                        <div>
                            <label class="block text-xs text-muted-foreground mb-1">"Indexer A"</label>
                            <select on:change=move |ev| pick_a(event_target_value(&ev)) disabled=move || loading.get() class=INPUT>{options(id_a)}</select>
                            {move || id_a.get().and_then(|a| indexers.get().into_iter().find(|i| i["id"].as_i64() == Some(a))).map(|i| {
                                let until = i["disabled_until"].as_i64().filter(|u| *u > now_ms());
                                let tag = match (until, i["health_status"].as_str()) {
                                    (Some(u), _) => view! { <span class="text-xs text-yellow-400 [[data-theme=light]_&]:text-yellow-800">{format!("in backoff until {}", crate::ui::local_date_time(u))}</span> }.into_any(),
                                    (None, Some("ok")) => view! { <span class="text-xs text-green-500 [[data-theme=light]_&]:text-green-700">"ok"</span> }.into_any(),
                                    (None, Some("error")) => view! { <span class="text-xs text-red-400 [[data-theme=light]_&]:text-red-700">"error"</span> }.into_any(),
                                    _ => view! { <span class="text-xs text-muted-foreground">"unknown"</span> }.into_any(),
                                };
                                view! { <div class="mt-1">{tag}</div> }
                            })}
                        </div>
                        <div>
                            <label class="block text-xs text-muted-foreground mb-1">"Indexer B"{move || (suggested.get() && id_b.get().is_some()).then(|| view! { <span class="text-primary">" (suggested)"</span> })}</label>
                            <select on:change=move |ev| { id_b.set(event_target_value(&ev).parse().ok()); suggested.set(false); result.set(None); } disabled=move || loading.get() class=INPUT>{options(id_b)}</select>
                            <Show when=move || id_a.get().is_some() && id_b.get().is_none() && !loading.get()>
                                <p class="mt-1 text-xs text-muted-foreground">"No likely twin found for this tracker — pick a second indexer manually to compare."</p>
                            </Show>
                        </div>
                    </div>
                    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
                        <div><label class="block text-xs text-muted-foreground mb-1">"Query"</label><input type="text" bind:value=q placeholder="e.g. The Movie 2024" class=INPUT /></div>
                        <div><label class="block text-xs text-muted-foreground mb-1">"IMDb ID (optional — for eztv-shaped indexers)"</label><input type="text" bind:value=imdb placeholder="e.g. tt0111161" class=INPUT /></div>
                    </div>
                    <button type="submit" disabled=move || running.get() || !ready() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50">
                        {move || if running.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::git_compare("h-4 w-4").into_any() }}
                        {move || if running.get() { "Comparing…" } else { "Compare" }}
                    </button>
                    {move || error.get().map(|e| view! { <p class="text-xs text-red-400 [[data-theme=light]_&]:text-red-700 bg-red-500/10 rounded px-3 py-2">{e}</p> })}
                </form>
                {move || result.get().map(|r| {
                    let overlap = r["hashOverlapCount"].as_i64();
                    view! {
                        <section class="space-y-3">
                            <div class="flex flex-col sm:flex-row gap-4">{result_card(&r["a"], "A")}{result_card(&r["b"], "B")}</div>
                            <p class="text-sm text-muted-foreground">{match overlap {
                                None => "Hash overlap: not meaningful (one or both sides returned no infoHash).".to_owned(),
                                Some(c) => format!("Hash overlap: {c} result{} on B share an infohash with A.", if c == 1 { "" } else { "s" }),
                            }}</p>
                        </section>
                    }
                })}
            </div>
        </AdminLayout>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_the_reference() {
        assert_eq!(size(0.0), "—");
        assert_eq!(size(512.0), "512 B");
        assert_eq!(size(1536.0), "1.5 KB");
        assert_eq!(size(15.0 * 1024.0 * 1024.0), "15 MB");
    }

    #[test]
    fn pending_fields_keep_their_order() {
        let fields = pending_fields(r#"{"username":"Username","password":"Password","apikey":3}"#);
        let keys: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["username", "password", "apikey"]);
        assert_eq!(fields[1].1, "Password");
        assert!(pending_fields("").is_empty());
    }

    #[test]
    fn twins_match_by_name() {
        let all = vec![
            json!({ "id": 1, "name": "EZTV" }),
            json!({ "id": 2, "name": "EZTV (Jackett)" }),
            json!({ "id": 3, "name": "Other" }),
        ];
        assert_eq!(suggest_twin(&all[0], &all), Some(2));
        assert_eq!(suggest_twin(&all[2], &all), None);
    }
}
