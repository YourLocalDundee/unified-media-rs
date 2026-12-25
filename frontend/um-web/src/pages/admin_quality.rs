//! `/admin/quality-profiles` — the grab engine's quality profiles: cutoff tier, custom-format
//! scores, language and audio constraints, release delay, conditions, upgrades, and new custom
//! formats; with the tier reference table below.

use leptos::prelude::*;
use serde_json::{json, Value};

use crate::api::{self, Method};
use crate::dialog::focus_trap;
use crate::grab::{n, s};
use crate::pages::admin::AdminLayout;
use crate::pages::settings::condition_editor;
use crate::ui::{action_failed, load_failed, LoadError};

/// The custom-format flag keys, in `um_rank::flags::FLAG_KEYS` order (the reference derived its
/// dropdown from the same list).
const FLAGS: [&str; 18] = [
    "proper",
    "repack",
    "internal",
    "real",
    "extended",
    "uncut",
    "remux",
    "hybrid",
    "hdr10plus",
    "hdr",
    "dv",
    "atmos",
    "imax",
    "directors_cut",
    "theatrical",
    "remastered",
    "unrated",
    "hc",
];
const SPEC_TYPES: [(&str, &str); 8] = [
    ("title_regex", "regex pattern…"),
    ("resolution", "1080p, 2160p…"),
    ("source", "web-dl, bluray…"),
    ("codec", "x265, x264…"),
    ("language", "ISO code: en, fr, ja…"),
    ("release_group", "scene group, e.g. NTb"),
    ("size", "GB range: 2-8, -25, 4-"),
    ("flag", ""),
];
const LANGS: [(&str, &str); 12] = [
    ("any", "Any language (no constraint)"),
    ("en", "English"),
    ("fr", "French"),
    ("de", "German"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("nl", "Dutch"),
    ("ja", "Japanese"),
    ("zh", "Chinese"),
    ("ko", "Korean"),
    ("ru", "Russian"),
];

const FIELD: &str = "w-full rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none focus:ring-1 focus:ring-white/20";
const LABEL: &str = "block text-xs text-zinc-400 mb-1";

#[component]
fn AddFormat(on_close: Callback<()>, on_add: Callback<(String, Vec<Value>)>) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let specs = RwSignal::new(vec![
        json!({ "type": "title_regex", "value": "", "required": true, "negate": false }),
    ]);
    let set = move |i: usize, k: &'static str, v: Value| {
        specs.update(|l| {
            if let Some(x) = l.get_mut(i) {
                x[k] = v
            }
        })
    };
    view! {
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/70">
            <div use:focus_trap=on_close role="dialog" aria-modal="true" aria-labelledby="add-format-title" class="bg-zinc-900 rounded-xl border border-zinc-700 p-6 max-h-[90vh] w-full max-w-lg overflow-y-auto mx-4">
                <h3 id="add-format-title" class="text-lg font-semibold text-white light:text-foreground mb-4">"New Custom Format"</h3>
                <div class="mb-4">
                    <label class=LABEL>"Name"</label>
                    <input bind:value=name class=FIELD placeholder="e.g. Remux, 4K HDR, Proper" />
                </div>
                <div class="mb-4">
                    <div class="flex items-center justify-between mb-2">
                        <label class="text-xs text-zinc-400">"Conditions (all must match)"</label>
                        <button on:click=move |_| specs.update(|l| l.push(json!({ "type": "title_regex", "value": "", "required": true, "negate": false }))) class="text-xs text-zinc-400 hover:text-white light:hover:text-foreground">"+ Add"</button>
                    </div>
                    {move || specs.get().into_iter().enumerate().map(|(i, sp)| {
                        let kind = s(&sp, "type");
                        let value = s(&sp, "value");
                        let hint = SPEC_TYPES.iter().find(|t| t.0 == kind).map(|t| t.1).unwrap_or("value…");
                        view! {
                            <div class="flex gap-2 mb-2 items-start">
                                <select on:change=move |ev| set(i, "type", json!(event_target_value(&ev))) class="rounded bg-zinc-800 px-2 py-1.5 text-xs text-white light:text-foreground outline-none">
                                    {SPEC_TYPES.iter().map(|(t, _)| view! { <option value=*t selected=*t == kind>{*t}</option> }).collect_view()}
                                </select>
                                {if kind == "flag" {
                                    view! {
                                        <select on:change=move |ev| set(i, "value", json!(event_target_value(&ev))) class="min-w-0 flex-1 rounded bg-zinc-800 px-2 py-1.5 text-xs text-white light:text-foreground outline-none">
                                            <option value="" selected=value.is_empty()>"select a flag…"</option>
                                            {FLAGS.iter().map(|f| view! { <option value=*f selected=*f == value>{*f}</option> }).collect_view()}
                                        </select>
                                    }
                                        .into_any()
                                } else {
                                    view! { <input prop:value=value.clone() on:change=move |ev| set(i, "value", json!(event_target_value(&ev))) placeholder=hint class="min-w-0 flex-1 rounded bg-zinc-800 px-2 py-1.5 text-xs text-white light:text-foreground outline-none" /> }.into_any()
                                }}
                                <label class="flex items-center gap-1 text-xs text-zinc-400 whitespace-nowrap">
                                    <input type="checkbox" prop:checked=sp["negate"].as_bool().unwrap_or(false) on:change=move |ev| set(i, "negate", json!(event_target_checked(&ev))) />"NOT"
                                </label>
                                <button on:click=move |_| specs.update(|l| { l.remove(i); }) class="text-zinc-500 hover:text-red-400 text-xs px-1">"✕"</button>
                            </div>
                        }
                    }).collect_view()}
                </div>
                <div class="flex justify-end gap-2">
                    <button on:click=move |_| on_close.run(()) class="rounded-lg bg-zinc-800 px-4 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700">"Cancel"</button>
                    <button
                        on:click=move |_| { let nm = name.get_untracked().trim().to_owned(); if !nm.is_empty() { on_add.run((nm, specs.get_untracked())); on_close.run(()); } }
                        disabled=move || name.get().trim().is_empty() || specs.get().is_empty()
                        class="rounded-lg bg-blue-600 px-4 py-2 text-sm text-white hover:bg-blue-500 disabled:opacity-50"
                    >
                        "Add Format"
                    </button>
                </div>
            </div>
        </div>
    }
}

#[component]
fn Editor(
    profile: Value,
    tiers: Vec<Value>,
    all_formats: Vec<Value>,
    on_saved: Callback<Value>,
    on_deleted: Callback<i64>,
) -> impl IntoView {
    let id = n(&profile, "id") as i64;
    let name = RwSignal::new(s(&profile, "name"));
    let upgrade = RwSignal::new(
        n(&profile, "upgrade_allowed") != 0.0 || profile["upgrade_allowed"].as_bool() == Some(true),
    );
    let cutoff = RwSignal::new(profile["cutoff_quality_id"].as_i64());
    let min_score = RwSignal::new(n(&profile, "min_format_score") as i64);
    let cutoff_score = RwSignal::new(n(&profile, "cutoff_format_score") as i64);
    let language = RwSignal::new(profile["language"].as_str().unwrap_or("any").to_owned());
    let audio = RwSignal::new(profile["audio_mode"].as_str().unwrap_or("any").to_owned());
    let delay = RwSignal::new(n(&profile, "delay_minutes") as i64);
    let formats = RwSignal::new(profile["formats"].as_array().cloned().unwrap_or_default());
    let conditions = RwSignal::new(
        profile["conditions"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    let busy = RwSignal::new(false);
    let show_add = RwSignal::new(false);
    let message = RwSignal::new(None::<String>);
    let all_formats = StoredValue::new(all_formats);

    let save = move || {
        busy.set(true);
        message.set(None);
        let body = json!({
            "name": name.get_untracked(),
            "upgrade_allowed": upgrade.get_untracked(),
            "cutoff_quality_id": cutoff.get_untracked(),
            "min_format_score": min_score.get_untracked(),
            "cutoff_format_score": cutoff_score.get_untracked(),
            "language": language.get_untracked(),
            "audio_mode": audio.get_untracked(),
            "delay_minutes": delay.get_untracked(),
            "conditions": conditions.get_untracked(),
            "formats": formats.get_untracked().iter().map(|f| json!({ "format_id": f["format_id"], "score": f["score"] })).collect::<Vec<_>>(),
        });
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Patch,
                format!("/api/quality-profiles/{id}"),
                Some(body),
            )
            .await
            {
                Ok(updated) => {
                    on_saved.try_run(updated);
                    let _ = message.try_set(Some("Saved.".into()));
                }
                Err(_) => {
                    let _ = message.try_set(Some("Save failed.".into()));
                }
            }
            let _ = busy.try_set(false);
        });
    };
    let new_format = move |(fmt_name, specs): (String, Vec<Value>)| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Patch,
                format!("/api/quality-profiles/{id}"),
                Some(json!({ "new_format": { "name": fmt_name, "specs": specs } })),
            )
            .await
            {
                Ok(updated) => {
                    formats.set(updated["formats"].as_array().cloned().unwrap_or_default());
                    on_saved.try_run(updated);
                }
                Err(e) => message.set(Some(action_failed("add the format", &e))),
            }
            let _ = busy.try_set(false);
        });
    };
    let delete = move || {
        if !crate::browser::confirm(&format!(
            "Delete profile \"{}\"? This cannot be undone.",
            name.get_untracked()
        )) {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(Method::Delete, format!("/api/quality-profiles/{id}"), None)
                .await
            {
                Ok(_) => {
                    on_deleted.try_run(id);
                }
                Err(e) => {
                    message.set(Some(action_failed("delete the profile", &e)));
                    busy.set(false);
                }
            }
        });
    };
    let clicks = crate::ui::DoubleClick::new();
    let attached = move || {
        formats.with(|l| {
            l.iter()
                .map(|f| f["format_id"].as_i64().unwrap_or(-1))
                .collect::<Vec<_>>()
        })
    };
    let num = |sig: RwSignal<i64>, floor: Option<i64>| {
        view! {
            <input type="number" min=floor.map(|f| f.to_string()) prop:value=move || sig.get().to_string()
                on:input=move |ev| { let v = event_target_value(&ev).trim().parse::<i64>().unwrap_or(0); sig.set(floor.map_or(v, |f| v.max(f))); }
                class="w-full rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none focus:ring-1 focus:ring-white/20" />
        }
    };
    view! {
        <div class="bg-zinc-900 rounded-xl border border-zinc-800 p-5">
            <Show when=move || show_add.get()>
                <AddFormat on_close=Callback::new(move |_| show_add.set(false)) on_add=Callback::new(new_format) />
            </Show>
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-4 mb-5">
                <div><label class=LABEL>"Profile Name"</label><input bind:value=name class=FIELD /></div>
                <div>
                    <label class=LABEL>"Cutoff Quality Tier"</label>
                    <select on:change=move |ev| cutoff.set(event_target_value(&ev).parse().ok()) class="w-full rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none">
                        <option value="" selected=cutoff.get_untracked().is_none()>"None (any tier satisfies)"</option>
                        {tiers.iter().map(|t| { let tid = n(t, "id") as i64; view! { <option value=tid.to_string() selected=cutoff.get_untracked() == Some(tid)>{s(t, "label")}</option> } }).collect_view()}
                    </select>
                </div>
                <div><label class=LABEL>"Min Custom Format Score"</label>{num(min_score, None)}</div>
                <div><label class=LABEL>"Cutoff Format Score"</label>{num(cutoff_score, None)}</div>
                <div>
                    <label class=LABEL>"Language Constraint"</label>
                    <select on:change=move |ev| language.set(event_target_value(&ev)) class="w-full rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none">
                        {LANGS.iter().map(|(v, l)| view! { <option value=*v selected=language.get_untracked() == *v>{*l}</option> }).collect_view()}
                    </select>
                    <p class="mt-1 text-[10px] text-zinc-500">"Hard constraint on auto-pick. “Any” is the safest choice — most English releases carry no language tag."</p>
                </div>
                <div>
                    <label class=LABEL>"Audio Constraint"</label>
                    <select on:change=move |ev| audio.set(event_target_value(&ev)) class="w-full rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none">
                        {[("any", "Any audio (no constraint)"), ("dub", "Dub (dubbed audio)"), ("sub", "Sub (subtitled, original audio)")].into_iter().map(|(v, l)| view! { <option value=v selected=audio.get_untracked() == v>{l}</option> }).collect_view()}
                    </select>
                    <p class="mt-1 text-[10px] text-zinc-500">"“Any” is the safest choice — untagged releases are common for both dub and sub."</p>
                </div>
                <div>
                    <label class=LABEL>"Release delay (minutes)"</label>
                    {num(delay, Some(0))}
                    <p class="mt-1 text-[10px] text-zinc-500">"0 = grab immediately. A release must be visible for this many minutes before auto-grab picks it up."</p>
                </div>
            </div>
            <label class="flex items-center gap-2 mb-5 text-sm text-zinc-300">
                <input type="checkbox" bind:checked=upgrade />"Allow upgrades (grab a better release if one appears)"
            </label>
            <div class="mb-5">
                <span class="mb-2 block text-xs font-semibold uppercase tracking-wider text-zinc-400">"Conditions"</span>
                <p class="mb-3 text-[10px] text-zinc-500">"Required + Exclude = hard-reject matching releases. Required without Exclude = must match or skip. Non-required = preferred bonus (+10 score) but never rejects."</p>
                {condition_editor(conditions)}
            </div>
            <div class="mb-5">
                <div class="flex items-center justify-between mb-2">
                    <span class="text-xs font-semibold uppercase tracking-wider text-zinc-400">"Custom Formats & Scores"</span>
                    <div class="flex gap-2">
                        {move || {
                            let have = attached();
                            let free: Vec<Value> = all_formats.with_value(|l| l.iter().filter(|f| !have.contains(&(n(f, "id") as i64))).cloned().collect());
                            (!free.is_empty()).then(|| {
                                let pool = free.clone();
                                view! {
                                    <select
                                        on:change=move |ev| {
                                            let v = event_target_value(&ev);
                                            if let Some(f) = pool.iter().find(|f| (n(f, "id") as i64).to_string() == v) {
                                                let entry = json!({ "format_id": f["id"], "name": f["name"], "specs": f["specs"], "score": 0 });
                                                formats.update(|l| l.push(entry));
                                            }
                                        }
                                        class="rounded bg-zinc-800 px-2 py-1 text-xs text-white light:text-foreground outline-none"
                                    >
                                        <option value="" selected=true>"+ Add existing…"</option>
                                        {free.iter().map(|f| view! { <option value=(n(f, "id") as i64).to_string()>{s(f, "name")}</option> }).collect_view()}
                                    </select>
                                }
                            })
                        }}
                        <button on:click=move |_| show_add.set(true) class="rounded bg-zinc-700 hover:bg-zinc-600 text-white light:text-foreground px-3 py-1 text-xs">"New format…"</button>
                    </div>
                </div>
                {move || {
                    let list = formats.get();
                    if list.is_empty() {
                        return view! { <p class="text-xs text-zinc-500 py-2">"No custom formats attached. All releases score 0."</p> }.into_any();
                    }
                    view! {
                        <div class="rounded border border-zinc-800">
                            {list.into_iter().map(|f| {
                                let fid = f["format_id"].as_i64().unwrap_or(-1);
                                view! {
                                    <div class="flex items-center gap-3 py-1.5 border-b border-zinc-800/60 last:border-0">
                                        <span class="flex-1 text-sm text-zinc-300">{s(&f, "name")}</span>
                                        <input type="number" prop:value=(n(&f, "score") as i64).to_string()
                                            on:change=move |ev| { let sc = event_target_value(&ev).trim().parse::<i64>().unwrap_or(0); formats.update(|l| for x in l.iter_mut() { if x["format_id"].as_i64() == Some(fid) { x["score"] = json!(sc); } }); }
                                            class="w-20 rounded bg-zinc-800 px-2 py-1 text-sm text-white light:text-foreground text-right outline-none focus:ring-1 focus:ring-white/20" />
                                        <button on:click=move |_| if !clicks.is_second() { formats.update(|l| l.retain(|x| x["format_id"].as_i64() != Some(fid))) } class="text-zinc-500 hover:text-red-400 text-xs px-1" title="Remove from profile">"✕"</button>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    }
                        .into_any()
                }}
            </div>
            {move || message.get().map(|m| view! { <p class="mb-3 text-xs text-zinc-300 bg-zinc-800 rounded px-3 py-2">{m}</p> })}
            <div class="flex items-center justify-between">
                <button on:click=move |_| delete() disabled=move || busy.get() class="rounded-lg bg-red-900/40 light:bg-red-100 hover:bg-red-900/70 light:hover:bg-red-200 text-red-400 light:text-red-800 px-4 py-2 text-sm font-medium disabled:opacity-50">"Delete Profile"</button>
                <button on:click=move |_| save() disabled=move || busy.get() class="rounded-lg bg-blue-600 hover:bg-blue-500 text-white px-4 py-2 text-sm font-medium disabled:opacity-50">{move || if busy.get() { "Saving…" } else { "Save Profile" }}</button>
            </div>
        </div>
    }
}

#[component]
pub fn QualityProfiles() -> impl IntoView {
    let data = RwSignal::new(None::<Value>);
    let selected = RwSignal::new(None::<i64>);
    let creating = RwSignal::new(false);
    let new_name = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let adding = RwSignal::new(false);
    let load = move |then_select: Option<i64>| {
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/quality-profiles").await {
                Ok(d) => {
                    if let Some(id) = then_select {
                        selected.set(Some(id));
                    } else if selected.try_get_untracked() == Some(None) {
                        selected.set(d["profiles"][0]["id"].as_i64());
                    }
                    let _ = data.try_set(Some(d));
                }
                Err(e) => error.set(Some(load_failed("the quality profiles", &e))),
            }
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            load(None);
        }
    });
    let create = move || {
        let nm = new_name.get_untracked().trim().to_owned();
        if nm.is_empty() || adding.get_untracked() {
            return;
        }
        adding.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/quality-profiles", json!({ "name": nm })).await {
                Ok(d) => {
                    new_name.set(String::new());
                    creating.set(false);
                    load(d["id"].as_i64());
                }
                Err(e) => error.set(Some(action_failed("create the profile", &e))),
            }
            adding.set(false);
        });
    };
    // The editor is drawn afresh only when another profile is picked (the reference keyed it by
    // id), never when a save writes the updated profile back.
    let editor_key = Memo::new(move |_| (selected.get(), data.with(|d| d.is_some())));
    let loaded = Memo::new(move |_| data.with(Option::is_some));
    view! {
        <AdminLayout title="Quality Profiles">
            {move || error.get().map(|message| if loaded.get() {
                view! { <crate::ui::ErrorNote message=message /> }.into_any()
            } else {
                view! { <LoadError message=message on_retry=Callback::new(move |_| load(None)) /> }.into_any()
            })}
            {move || match loaded.get().then(|| data.get_untracked()).flatten() {
                None if error.with(Option::is_some) => ().into_any(),
                None => view! { <div class="flex h-40 items-center justify-center text-zinc-500">"Loading quality profiles…"</div> }.into_any(),
                Some(d) => {
                    let tiers = d["tiers"].as_array().cloned().unwrap_or_default();
                    view! {
                        <div class="max-w-4xl">
                            <div class="mb-6 flex items-start justify-between gap-4">
                                <div>
                                    <h1 class="text-2xl font-bold text-foreground">"Quality Profiles"</h1>
                                    <p class="mt-1 text-sm text-muted-foreground">"Define quality tiers, custom format scoring, and upgrade rules for the grab engine."</p>
                                </div>
                                <button on:click=move |_| creating.update(|c| *c = !*c) class="rounded-lg bg-white px-4 py-2 text-sm font-medium text-black light:bg-zinc-100 light:text-white hover:bg-zinc-200 light:hover:bg-zinc-200 shrink-0">"New Profile"</button>
                            </div>
                            <Show when=move || creating.get()>
                                <div class="mb-4 flex gap-2">
                                    <input bind:value=new_name on:keydown=move |ev| if ev.key() == "Enter" { create() } placeholder="Profile name…" autofocus class="flex-1 rounded-lg bg-zinc-800 px-3 py-2 text-sm text-white light:text-foreground outline-none focus:ring-1 focus:ring-white/20" />
                                    <button on:click=move |_| create() disabled=move || adding.get() || new_name.get().trim().is_empty() class="rounded-lg bg-blue-600 px-4 py-2 text-sm text-white hover:bg-blue-500 disabled:opacity-50">"Create"</button>
                                    <button on:click=move |_| { creating.set(false); new_name.set(String::new()); } class="rounded-lg bg-zinc-800 px-4 py-2 text-sm text-white light:text-foreground hover:bg-zinc-700">"Cancel"</button>
                                </div>
                            </Show>
                            <div class="flex gap-1 flex-wrap mb-6">
                                {move || data.get().and_then(|d| d["profiles"].as_array().cloned()).unwrap_or_default().iter().map(|p| {
                                    let pid = n(p, "id") as i64;
                                    view! { <button on:click=move |_| selected.set(Some(pid)) class=move || format!("rounded-lg px-4 py-2 text-sm font-medium transition-colors {}", if selected.get() == Some(pid) { "bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400" } else { "bg-zinc-800 text-zinc-300 hover:bg-zinc-700" })>{s(p, "name")}</button> }
                                }).collect_view()}
                            </div>
                            {move || {
                                let (sel, _) = editor_key.get();
                                let d = data.get_untracked().unwrap_or_default();
                                let profiles = d["profiles"].as_array().cloned().unwrap_or_default();
                                match profiles.iter().find(|p| p["id"].as_i64() == sel).cloned() {
                                    Some(p) => view! {
                                        <Editor
                                            profile=p
                                            tiers=d["tiers"].as_array().cloned().unwrap_or_default()
                                            all_formats=d["formats"].as_array().cloned().unwrap_or_default()
                                            on_saved=Callback::new(move |updated: Value| data.update(|d| if let Some(d) = d {
                                                if let Some(list) = d["profiles"].as_array_mut() {
                                                    for p in list.iter_mut() { if p["id"] == updated["id"] { *p = updated.clone(); } }
                                                }
                                            }))
                                            on_deleted=Callback::new(move |gone: i64| {
                                                selected.set(None);
                                                data.update(|d| if let Some(d) = d { if let Some(list) = d["profiles"].as_array_mut() { list.retain(|p| p["id"].as_i64() != Some(gone)); } });
                                            })
                                        />
                                    }
                                        .into_any(),
                                    None => view! { <div class="flex h-40 items-center justify-center rounded-lg bg-zinc-900 text-zinc-500">{if profiles.is_empty() { "No profiles. Create one above." } else { "Select a profile to edit." }}</div> }.into_any(),
                                }
                            }}
                            {(!tiers.is_empty()).then(|| view! {
                                <div class="mt-8">
                                    <h2 class="text-sm font-semibold uppercase tracking-wider text-muted-foreground mb-3">"Quality Tier Reference"</h2>
                                    <div class="overflow-x-auto rounded-lg border border-zinc-800">
                                        <table class="w-full text-sm text-left">
                                            <thead><tr class="border-b border-zinc-800 bg-zinc-900">
                                                <th class="py-2 pl-4 pr-3 text-xs text-zinc-500 font-medium uppercase tracking-wide">"Tier"</th>
                                                <th class="py-2 px-3 text-xs text-zinc-500 font-medium uppercase tracking-wide text-right">"Weight"</th>
                                            </tr></thead>
                                            <tbody>
                                                {tiers.iter().map(|t| view! { <tr class="border-b border-zinc-800/60 hover:bg-muted/40"><td class="py-2 pl-4 pr-3 text-foreground">{s(t, "label")}</td><td class="py-2 px-3 text-right text-zinc-500">{n(t, "weight") as i64}</td></tr> }).collect_view()}
                                            </tbody>
                                        </table>
                                    </div>
                                </div>
                            })}
                        </div>
                    }
                        .into_any()
                }
            }}
        </AdminLayout>
    }
}
