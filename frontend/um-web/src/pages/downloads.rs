//! `/downloads` — the download client's queue: live sync every couple of seconds, tabs, sorting,
//! bulk actions, add and create torrent, the per-torrent detail panel with its piece map, and the
//! client settings drawer.

use std::collections::{BTreeSet, HashMap};

use leptos::prelude::*;
use leptos_meta::Title;
use serde_json::{json, Value};

use crate::api;
use crate::dialog::{close_outside, focus_trap};
use crate::grab::{n, s};
use crate::models::{torrent_state_label, Torrent};
use crate::pages::AdminOnly;
use crate::ui::{bytes, enc};

const PREFS_KEY: &str = "unified-torrent-prefs";

#[derive(Debug, Clone, PartialEq)]
struct UiPrefs {
    rows: Option<usize>,
    sort_column: String,
    sort_reverse: bool,
    confirm_delete: bool,
    confirm_delete_files: bool,
    refresh_ms: u32,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            rows: Some(50),
            sort_column: "added_on".into(),
            sort_reverse: true,
            confirm_delete: true,
            confirm_delete_files: true,
            refresh_ms: 2000,
        }
    }
}

fn load_prefs() -> UiPrefs {
    let d = UiPrefs::default();
    let Some(v) =
        crate::browser::load(PREFS_KEY).and_then(|r| serde_json::from_str::<Value>(&r).ok())
    else {
        return d;
    };
    let mut p = UiPrefs {
        rows: match &v["rowsPerPage"] {
            Value::String(s) if s == "all" => None,
            Value::Number(n) => n.as_u64().map(|n| n as usize),
            _ => d.rows,
        },
        sort_column: v["sortColumn"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or(d.sort_column),
        sort_reverse: v["sortReverse"].as_bool().unwrap_or(d.sort_reverse),
        confirm_delete: v["confirmDelete"].as_bool().unwrap_or(d.confirm_delete),
        confirm_delete_files: v["confirmDeleteFiles"]
            .as_bool()
            .unwrap_or(d.confirm_delete_files),
        refresh_ms: v["refreshInterval"]
            .as_u64()
            .filter(|r| *r > 0)
            .map(|r| r as u32)
            .unwrap_or(d.refresh_ms),
    };
    // A stored "added_on ascending" is the old default's bug, not a choice: newest first.
    if p.sort_column == "added_on" && v["sortReverse"].as_bool() == Some(false) {
        p.sort_reverse = true;
    }
    p
}

/// Why the list is empty: the client could not be asked, it has nothing, or the view has nothing.
fn empty_text(total: usize, failed: bool, tab: &str) -> String {
    match (total, failed) {
        (0, true) => "The torrents could not be loaded.".into(),
        (0, false) => "No torrents. Add one above.".into(),
        _ => format!("No torrents in \"{tab}\" view."),
    }
}

fn save_sort(column: &str, reverse: bool) {
    let mut v = crate::browser::load(PREFS_KEY)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .unwrap_or_else(|| json!({}));
    v["sortColumn"] = json!(column);
    v["sortReverse"] = json!(reverse);
    crate::browser::save(PREFS_KEY, &v.to_string());
}

fn state_priority(state: &str) -> i32 {
    match state {
        "error" | "missingFiles" => 0,
        "downloading" | "forcedDL" => 1,
        "metaDL" | "forcedMetaDL" => 2,
        "stalledDL" => 3,
        "queuedDL" => 4,
        "allocating" | "checkingDL" | "checkingResumeData" | "moving" => 5,
        "uploading" | "forcedUP" => 6,
        "stalledUP" => 7,
        "queuedUP" | "checkingUP" => 8,
        "pausedDL" | "pausedUP" | "stoppedDL" | "stoppedUP" => 9,
        _ => 10,
    }
}

fn sort_torrents(list: &mut [(Torrent, Value)], column: &str, reverse: bool) {
    list.sort_by(|(a, ra), (b, rb)| {
        let mut c = match column {
            "state" => state_priority(&a.state).cmp(&state_priority(&b.state)),
            "name" => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            other => match (&ra[other], &rb[other]) {
                (Value::Number(x), Value::Number(y)) => x
                    .as_f64()
                    .partial_cmp(&y.as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal),
                (Value::String(x), Value::String(y)) => x.cmp(y),
                _ => std::cmp::Ordering::Equal,
            },
        };
        if c.is_eq() {
            c = a.name.to_lowercase().cmp(&b.name.to_lowercase());
        }
        if c.is_eq() {
            c = a.hash.cmp(&b.hash);
        }
        if reverse {
            c.reverse()
        } else {
            c
        }
    });
}

const DOWNLOADING: [&str; 8] = [
    "downloading",
    "forcedDL",
    "metaDL",
    "forcedMetaDL",
    "stalledDL",
    "queuedDL",
    "checkingDL",
    "allocating",
];
const SEEDING: [&str; 5] = [
    "uploading",
    "forcedUP",
    "stalledUP",
    "queuedUP",
    "checkingUP",
];
const PAUSED: [&str; 4] = ["pausedDL", "pausedUP", "stoppedDL", "stoppedUP"];

fn is_complete(state: &str) -> bool {
    [
        "uploading",
        "forcedUP",
        "stalledUP",
        "queuedUP",
        "checkingUP",
        "pausedUP",
        "stoppedUP",
    ]
    .contains(&state)
}
fn is_active(state: &str) -> bool {
    [
        "downloading",
        "forcedDL",
        "metaDL",
        "forcedMetaDL",
        "uploading",
        "forcedUP",
    ]
    .contains(&state)
}

fn eta(eta: i64, state: &str) -> String {
    if is_complete(state) || eta == 0 {
        return "Done".into();
    }
    if !(0..8_640_000).contains(&eta) {
        return "∞".into();
    }
    let (h, m, sec) = (eta / 3600, (eta % 3600) / 60, eta % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    }
}

fn speed(b: f64) -> String {
    if b == 0.0 {
        "—".into()
    } else {
        format!("{}/s", bytes(b))
    }
}

fn state_badge(state: &str) -> impl IntoView {
    let colour = match state {
        "downloading" | "forcedDL" | "metaDL" | "forcedMetaDL" => {
            "bg-blue-100 text-blue-800 dark:bg-blue-900/30 dark:text-blue-400"
        }
        "uploading" | "forcedUP" | "stalledUP" => {
            "bg-green-100 text-green-800 dark:bg-green-900/30 dark:text-green-400"
        }
        "error" | "missingFiles" => "bg-red-100 text-red-800 dark:bg-red-900/30 dark:text-red-400",
        "checkingDL" | "checkingUP" | "checkingResumeData" | "allocating" | "moving"
        | "stalledDL" => "bg-yellow-100 text-yellow-800 dark:bg-yellow-900/30 dark:text-yellow-400",
        _ => "bg-gray-100 text-gray-600 dark:bg-gray-800 dark:text-gray-400",
    };
    view! { <span class=format!("inline-flex items-center rounded-full px-2 py-0.5 text-xs font-medium {colour}")>{torrent_state_label(state)}</span> }
}

fn progress_bar(p: f64) -> impl IntoView {
    view! {
        <div class="h-1.5 w-full rounded-full bg-gray-200 dark:bg-gray-700">
            <div class="h-1.5 rounded-full bg-blue-500 transition-all" style=format!("width: {}%", (p * 100.0).clamp(0.0, 100.0))></div>
        </div>
    }
}

#[component]
pub fn Downloads() -> impl IntoView {
    view! {
        <Title text="Downloads — Unified Media" />
        <AdminOnly>
            <DownloadsPage />
        </AdminOnly>
    }
}

#[component]
fn DownloadsPage() -> impl IntoView {
    let raw = RwSignal::new(HashMap::<String, Value>::new());
    let transfer = RwSignal::new(None::<Value>);
    let connected = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let rid = StoredValue::new(0i64);
    let alive = StoredValue::new(true);
    let prefs = RwSignal::new(UiPrefs::default());
    let history = RwSignal::new(Vec::<(f64, f64)>::new());
    let tab = RwSignal::new("all");
    let selected = RwSignal::new(BTreeSet::<String>::new());
    let expanded = RwSignal::new(None::<String>);
    let show_settings = RwSignal::new(false);
    let show_create = RwSignal::new(false);
    let action_error = RwSignal::new(None::<String>);
    let pending_delete = RwSignal::new(None::<(Vec<String>, String)>);
    let busy = RwSignal::new(false);
    on_cleanup(move || alive.set_value(false));

    // One question at a time: each answer builds on the last, and a slow client would otherwise
    // have several on the way at once.
    let asking = StoredValue::new(false);
    let poll = move || {
        if asking.get_value() {
            return;
        }
        asking.set_value(true);
        leptos::task::spawn_local(async move {
            let since = rid.get_value();
            let answer = api::get::<Value>(format!("/api/qbit/sync/maindata?rid={since}")).await;
            asking.set_value(false);
            match answer {
                Ok(data) => {
                    rid.set_value(data["rid"].as_i64().unwrap_or(0));
                    raw.update(|map| {
                        if data["full_update"].as_bool() == Some(true) {
                            map.clear();
                        }
                        if let Some(changes) = data["torrents"].as_object() {
                            for (hash, partial) in changes {
                                let entry = map.entry(hash.clone()).or_insert_with(|| json!({}));
                                if let (Value::Object(into), Value::Object(from)) = (entry, partial)
                                {
                                    for (k, v) in from {
                                        into.insert(k.clone(), v.clone());
                                    }
                                }
                            }
                        }
                        for gone in data["torrents_removed"].as_array().into_iter().flatten() {
                            if let Some(h) = gone.as_str() {
                                map.remove(h);
                            }
                        }
                    });
                    // A torrent that is gone cannot stay ticked: the count and the next bulk
                    // action would still include it.
                    let gone = raw
                        .try_with_untracked(|map| {
                            selected.try_with_untracked(|s| {
                                s.iter()
                                    .filter(|h| !map.contains_key(*h))
                                    .cloned()
                                    .collect::<Vec<_>>()
                            })
                        })
                        .flatten()
                        .unwrap_or_default();
                    if !gone.is_empty() {
                        selected.update(|s| s.retain(|h| !gone.contains(h)));
                    }
                    if data["server_state"].is_object() {
                        let mut state = transfer
                            .try_get_untracked()
                            .flatten()
                            .unwrap_or_else(|| json!({}));
                        if let (Value::Object(into), Some(from)) =
                            (&mut state, data["server_state"].as_object())
                        {
                            for (k, v) in from {
                                into.insert(k.clone(), v.clone());
                            }
                        }
                        history.update(|h| {
                            h.push((n(&state, "dl_info_speed"), n(&state, "up_info_speed")));
                            if h.len() > 60 {
                                h.remove(0);
                            }
                        });
                        transfer.set(Some(state));
                    }
                    connected.set(true);
                    error.set(None);
                }
                Err(e) => {
                    connected.set(false);
                    error.set(Some(if e.status > 0 {
                        format!("Error: HTTP {}", e.status)
                    } else {
                        e.to_string()
                    }));
                    rid.set_value(0);
                }
            }
        });
    };
    fn tick(poll: impl Fn() + Copy + 'static, alive: StoredValue<bool>, prefs: RwSignal<UiPrefs>) {
        // Read afresh each time, so a changed refresh interval counts from the next one on.
        let Some(interval) = prefs.try_with_untracked(|p| p.refresh_ms) else {
            return;
        };
        crate::browser::after(interval, move || {
            if !alive.try_get_value().unwrap_or(false) {
                return;
            }
            // Hidden tabs do not poll, as in the reference; the next visible tick catches up.
            if !document_hidden() {
                poll();
            }
            tick(poll, alive, prefs);
        });
    }
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            prefs.set(load_prefs());
            poll();
            tick(poll, alive, prefs);
        }
    });
    // Saved elsewhere: in the settings drawer over this page, or in another tab.
    let reread = move || {
        let now = load_prefs();
        if prefs.with_untracked(|p| *p != now) {
            prefs.set(now);
        }
    };
    Effect::new(move |opened: Option<bool>| {
        let open = show_settings.get();
        if opened == Some(true) && !open {
            reread();
        }
        open
    });
    #[cfg(feature = "hydrate")]
    {
        let handle = window_event_listener_untyped("storage", move |_| reread());
        on_cleanup(move || handle.remove());
    }

    let torrents = Memo::new(move |_| {
        raw.with(|map| {
            map.iter()
                .map(|(hash, v)| {
                    let mut t: Torrent = serde_json::from_value(v.clone()).unwrap_or_default();
                    t.hash = hash.clone();
                    (t, v.clone())
                })
                .collect::<Vec<_>>()
        })
    });
    let count = move |states: &[&str]| {
        torrents.with(|l| {
            l.iter()
                .filter(|(t, _)| states.contains(&t.state.as_str()))
                .count()
        })
    };
    let visible = Memo::new(move |_| {
        let mut list: Vec<(Torrent, Value)> = torrents
            .get()
            .into_iter()
            .filter(|(t, _)| match tab.get() {
                "downloading" => DOWNLOADING.contains(&t.state.as_str()),
                "seeding" => SEEDING.contains(&t.state.as_str()),
                "paused" => PAUSED.contains(&t.state.as_str()),
                _ => true,
            })
            .collect();
        let p = prefs.get();
        sort_torrents(&mut list, &p.sort_column, p.sort_reverse);
        if let Some(rows) = p.rows {
            list.truncate(rows);
        }
        list
    });
    let first_load_memo = Memo::new(move |_| !connected.get() && error.get().is_none());
    let first_load = move || first_load_memo.get();
    let visible_empty = Memo::new(move |_| visible.with(Vec::is_empty));

    let act = move |endpoint: &'static str, hashes: Vec<String>, failure: &'static str| {
        action_error.set(None);
        busy.set(true);
        leptos::task::spawn_local(async move {
            if api::post_form(
                format!("/api/qbit/{endpoint}"),
                vec![("hashes", hashes.join("|"))],
            )
            .await
            .is_err()
            {
                action_error.set(Some(failure.into()));
            }
            busy.set(false);
            if alive.try_get_value() == Some(true) {
                poll();
            }
        });
    };
    let delete = move |hashes: Vec<String>, files: bool, failure: &'static str| {
        action_error.set(None);
        busy.set(true);
        leptos::task::spawn_local(async move {
            if api::post_form(
                "/api/qbit/torrents/delete",
                vec![
                    ("hashes", hashes.join("|")),
                    ("deleteFiles", files.to_string()),
                ],
            )
            .await
            .is_err()
            {
                action_error.set(Some(failure.into()));
            }
            busy.set(false);
            if alive.try_get_value() == Some(true) {
                poll();
            }
        });
    };
    let request_delete = move |hash: String, name: String| {
        if !prefs.get_untracked().confirm_delete {
            delete(vec![hash], false, "Failed to delete torrent.");
        } else {
            pending_delete.set(Some((vec![hash], name)));
        }
    };
    let cycle_sort = move |column: &'static str| {
        prefs.update(|p| {
            let d = UiPrefs::default();
            if p.sort_column == column {
                if !p.sort_reverse {
                    p.sort_reverse = true;
                } else {
                    p.sort_column = d.sort_column;
                    p.sort_reverse = d.sort_reverse;
                }
            } else {
                p.sort_column = column.into();
                p.sort_reverse = false;
            }
            save_sort(&p.sort_column, p.sort_reverse);
        });
    };
    let sort_header = move |label: &'static str, column: &'static str, extra: &'static str| {
        view! {
            <th
                class=format!("px-3 py-2.5 {extra}")
                aria-sort=move || { let p = prefs.get(); if p.sort_column == column { if p.sort_reverse { "descending" } else { "ascending" } } else { "none" } }
            >
                <button type="button" on:click=move |_| cycle_sort(column) class="inline-flex items-center gap-1 text-xs font-semibold uppercase tracking-wide text-gray-500 hover:text-gray-700 dark:text-gray-400 dark:hover:text-gray-200">
                    {label}
                    <span class="w-2 text-[10px] leading-none">{move || { let p = prefs.get(); if p.sort_column == column { if p.sort_reverse { "▼" } else { "▲" } } else { "" } }}</span>
                </button>
            </th>
        }
    };

    view! {
        <div class="flex min-h-screen flex-col bg-gray-50 dark:bg-gray-950">
            <div class="border-b border-gray-200 bg-white px-6 py-4 dark:border-gray-800 dark:bg-gray-900">
                <div class="mx-auto max-w-7xl">
                    <div class="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
                        <div>
                            <h1 class="text-xl font-semibold text-gray-900 dark:text-gray-100">"Downloads"</h1>
                            <p class="mt-0.5 text-sm text-gray-500 dark:text-gray-400">"UMT download queue"</p>
                        </div>
                        <div class="flex flex-wrap items-center gap-4 text-sm">
                            <span class="flex items-center gap-1.5" aria-live="polite">
                                <span class=move || format!("h-2 w-2 rounded-full {}", if connected.get() { "bg-green-500" } else if first_load() { "bg-yellow-400 animate-pulse" } else { "bg-red-500" })></span>
                                <span class=move || if connected.get() { "text-green-700 dark:text-green-400" } else { "text-gray-500 dark:text-gray-400" }>
                                    {move || if connected.get() { "Connected" } else if first_load() { "Connecting…" } else { "Disconnected" }}
                                </span>
                            </span>
                            {move || transfer.get().map(|t| view! {
                                <span class="text-blue-600 dark:text-blue-400">{format!("↓ {}", speed(n(&t, "dl_info_speed")))}</span>
                                <span class="text-green-600 dark:text-green-400">{format!("↑ {}", speed(n(&t, "up_info_speed")))}</span>
                                <span class="text-gray-600 dark:text-gray-400">{move || format!("{} active", torrents.with(|l| l.iter().filter(|(x, _)| is_active(&x.state)).count()))}</span>
                                {t["free_space_on_disk"].as_f64().map(|f| view! { <span class="text-gray-500 dark:text-gray-400">{format!("💾 Free: {}", bytes(f))}</span> })}
                            })}
                            // Outside the block above, which is drawn anew on every poll and would close the menu.
                            <Show when=move || transfer.with(Option::is_some)><SpeedLimit /></Show>
                            <button
                                on:click=move |_| show_settings.update(|v| *v = !*v)
                                title="UMT Settings"
                                class="flex items-center gap-1 rounded-md border border-gray-200 bg-white px-2 py-1 text-xs font-medium text-gray-700 hover:bg-gray-50 dark:border-gray-700 dark:bg-gray-800 dark:text-gray-300 dark:hover:bg-gray-700"
                            >
                                "⚙ Settings"
                            </button>
                        </div>
                    </div>
                </div>
            </div>

            <div class="mx-auto w-full max-w-7xl flex-1 px-4 py-6 sm:px-6">
                <div aria-live="assertive" class="sr-only">{move || action_error.get().unwrap_or_default()}</div>
                {move || action_error.get().map(|e| view! {
                    <div class="mb-4 flex items-center justify-between rounded-lg border border-red-200 bg-red-50 px-4 py-3 dark:border-red-800 dark:bg-red-900/20">
                        <span class="text-sm font-medium text-red-700 dark:text-red-400">{e}</span>
                        <button on:click=move |_| action_error.set(None) class="rounded-md px-2 py-1 text-xs font-medium text-red-700 hover:bg-red-100 dark:text-red-400 dark:hover:bg-red-900/40 focus:outline-none focus:ring-2 focus:ring-red-500" aria-label="Dismiss error">"✕"</button>
                    </div>
                })}
                {move || error.get().map(|e| view! {
                    <div class="mb-4 flex items-center justify-between rounded-lg border border-red-200 bg-red-50 px-4 py-3 dark:border-red-800 dark:bg-red-900/20">
                        <div class="flex items-center gap-2">
                            <svg class="h-4 w-4 flex-shrink-0 text-red-500" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true">
                                <path fill-rule="evenodd" d="M10 18a8 8 0 1 0 0-16 8 8 0 0 0 0 16ZM8.28 7.22a.75.75 0 0 0-1.06 1.06L8.94 10l-1.72 1.72a.75.75 0 1 0 1.06 1.06L10 11.06l1.72 1.72a.75.75 0 1 0 1.06-1.06L11.06 10l1.72-1.72a.75.75 0 0 0-1.06-1.06L10 8.94 8.28 7.22Z" clip-rule="evenodd" />
                            </svg>
                            <span class="text-sm font-medium text-red-700 dark:text-red-400">"UMT unreachable"</span>
                            <span class="hidden text-xs text-red-600 dark:text-red-500 sm:inline">{format!("— {e}")}</span>
                        </div>
                        <button
                            on:click=move |_| { rid.set_value(0); raw.set(HashMap::new()); error.set(None); poll(); }
                            class="rounded-md border border-red-300 bg-white px-3 py-1 text-xs font-medium text-red-700 hover:bg-red-50 dark:border-red-700 dark:bg-red-900/30 dark:text-red-400 dark:hover:bg-red-900/50 focus:outline-none focus:ring-2 focus:ring-red-500"
                        >
                            "Retry"
                        </button>
                    </div>
                })}

                <AddTorrent />
                <div class="mb-4">
                    <button
                        on:click=move |_| show_create.set(true)
                        class="flex items-center gap-1.5 rounded-md border border-gray-300 bg-white px-3 py-1.5 text-sm font-medium text-gray-700 hover:bg-gray-50 dark:border-gray-600 dark:bg-gray-800 dark:text-gray-300 dark:hover:bg-gray-700 focus:outline-none focus:ring-2 focus:ring-gray-500 focus:ring-offset-2"
                    >
                        <svg class="h-4 w-4" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true">
                            <path fill-rule="evenodd" d="M2 4.75A2.75 2.75 0 0 1 4.75 2h5.5A2.75 2.75 0 0 1 13 4.75v1.5h1.25A2.75 2.75 0 0 1 17 9v6.25A2.75 2.75 0 0 1 14.25 18h-8.5A2.75 2.75 0 0 1 3 15.25V13.5H1.75A.75.75 0 0 1 1 12.75v-6.5A.75.75 0 0 1 1.75 5.5H2v-.75Zm1.5 2.25v6h1.5v-6h-1.5Zm3-1.5h5v-.75c0-.69-.56-1.25-1.25-1.25h-5A1.25 1.25 0 0 0 4 4.75v.75h2.5Zm-.5 8v1.75c0 .69.56 1.25 1.25 1.25h8.5c.69 0 1.25-.56 1.25-1.25V9a1.25 1.25 0 0 0-1.25-1.25H6.25A1.25 1.25 0 0 0 5 9v4.5h1Z" clip-rule="evenodd" />
                        </svg>
                        "Create Torrent"
                    </button>
                </div>

                <div class="mb-4 flex gap-1 overflow-x-auto border-b border-gray-200 dark:border-gray-800">
                    {[("all", "All"), ("downloading", "Downloading"), ("seeding", "Seeding"), ("paused", "Paused")].into_iter().map(|(id, label)| view! {
                        <button
                            on:click=move |_| tab.set(id)
                            class=move || format!("whitespace-nowrap border-b-2 px-4 py-2 text-sm font-medium transition-colors focus:outline-none {}", if tab.get() == id { "border-blue-600 text-blue-600 dark:border-blue-400 dark:text-blue-400" } else { "border-transparent text-gray-600 hover:border-gray-300 hover:text-gray-800 dark:text-gray-400 dark:hover:border-gray-600 dark:hover:text-gray-200" })
                        >
                            {move || format!("{label} ({})", match id { "downloading" => count(&DOWNLOADING), "seeding" => count(&SEEDING), "paused" => count(&PAUSED), _ => torrents.with(Vec::len) })}
                        </button>
                    }).collect_view()}
                </div>

                {move || speed_graph(history.get())}

                <div class="hidden md:block overflow-hidden rounded-lg border border-gray-200 bg-white dark:border-gray-800 dark:bg-gray-900">
                    <div class="overflow-x-auto">
                        <table class="w-full min-w-[48rem] text-left">
                            <thead>
                                <tr class="border-b border-gray-100 bg-gray-50/80 dark:border-gray-800 dark:bg-gray-800/50">
                                    <th class="w-8 px-3 py-2.5">
                                        <input
                                            type="checkbox"
                                            prop:checked=move || { let v = visible.get(); !v.is_empty() && selected.with(|s| s.len() == v.len()) }
                                            on:change=move |_| {
                                                let v = visible.get_untracked();
                                                if selected.with_untracked(|s| s.len() == v.len()) { selected.set(BTreeSet::new()) } else { selected.set(v.into_iter().map(|(t, _)| t.hash).collect()) }
                                            }
                                            class="h-4 w-4 rounded border-gray-300 text-blue-600 focus:ring-blue-500"
                                            aria-label="Select all"
                                        />
                                    </th>
                                    {sort_header("Name", "name", "")}
                                    {sort_header("Size", "size", "")}
                                    {sort_header("Progress", "progress", "min-w-[6rem]")}
                                    {sort_header("Speed", "dlspeed", "")}
                                    {sort_header("ETA", "eta", "")}
                                    {sort_header("Status", "state", "")}
                                    <th class="px-3 py-2.5 text-xs font-semibold uppercase tracking-wide text-gray-500 dark:text-gray-400">"Actions"</th>
                                </tr>
                            </thead>
                            <tbody>
                                {move || {
                                    if first_load() {
                                        return skeleton_rows().into_any();
                                    }
                                    if visible_empty.get() {
                                        let text = empty_text(torrents.with(Vec::len), error.with(Option::is_some), tab.get());
                                        return view! { <tr><td colspan="8" class="px-4 py-12 text-center text-sm text-gray-500 dark:text-gray-400">{text}</td></tr> }.into_any();
                                    }
                                    let row_keys = move || visible.get().into_iter().map(|(t, _)| (t.hash.clone(), t.name.clone())).collect::<Vec<_>>();
                                    // Keyed by hash: a refresh redraws each row's figures but keeps an
                                    // open detail panel (and its tab) in place.
                                    view! {
                                        <For each=row_keys key=|item: &(String, String)| item.0.clone() let:item>
                                            {
                                                let (hash, name) = item;
                                                let h_row = hash.clone();
                                                let h_sel = hash.clone();
                                                let h_exp = hash.clone();
                                                let is_sel = move || selected.with(|s| s.contains(&h_sel));
                                                let is_exp = move || expanded.get().as_deref() == Some(h_exp.as_str());
                                                let (sel, exp) = (Signal::derive(is_sel), Signal::derive(is_exp.clone()));
                                                view! {
                                                    {move || visible.with(|l| l.iter().find(|(t, _)| t.hash == h_row).map(|(t, _)| t.clone())).map(|t| torrent_row(t, sel, exp, selected, expanded, act, request_delete))}
                                                    <Show when=is_exp.clone()>
                                                        <DetailPanel hash=hash.clone() name=name.clone() on_close=Callback::new(move |_| expanded.set(None)) />
                                                    </Show>
                                                }
                                            }
                                        </For>
                                    }
                                        .into_any()
                                }}
                            </tbody>
                        </table>
                    </div>
                </div>

                <div class="block md:hidden space-y-3">
                    {move || {
                        if first_load() {
                            return (0..3).map(|_| view! {
                                <div class="rounded-lg border border-gray-200 bg-white p-4 dark:border-gray-800 dark:bg-gray-900 animate-pulse">
                                    <div class="mb-2 h-4 w-3/4 rounded bg-gray-200 dark:bg-gray-700"></div>
                                    <div class="mb-3 h-3 w-16 rounded-full bg-gray-200 dark:bg-gray-700"></div>
                                    <div class="h-1.5 w-full rounded-full bg-gray-200 dark:bg-gray-700"></div>
                                </div>
                            }).collect_view().into_any();
                        }
                        let list = visible.get();
                        if list.is_empty() {
                            let text = empty_text(torrents.with(Vec::len), error.with(Option::is_some), tab.get());
                            return view! { <p class="py-12 text-center text-sm text-gray-500 dark:text-gray-400">{text}</p> }.into_any();
                        }
                        list.into_iter().map(|(t, _)| {
                            let (pause, resume) = actions_for(&t.state);
                            let (h1, h2, h3, name) = (t.hash.clone(), t.hash.clone(), t.hash.clone(), t.name.clone());
                            view! {
                                <div class="rounded-lg border border-gray-200 bg-white p-4 dark:border-gray-800 dark:bg-gray-900">
                                    <div class="mb-1 flex items-start justify-between gap-2">
                                        <span class="truncate text-sm font-medium text-gray-900 dark:text-gray-100" title=t.name.clone()>{t.name.clone()}</span>
                                        {state_badge(&t.state)}
                                    </div>
                                    <div class="mb-1">{progress_bar(t.progress)}</div>
                                    <span class="text-xs text-gray-500 dark:text-gray-400">{format!("{:.1}%", t.progress * 100.0)}</span>
                                    <div class="mt-2 flex items-center justify-between text-xs text-gray-600 dark:text-gray-400">
                                        <span>{format!("{} · ETA {}", bytes(t.size), eta(t.eta, &t.state))}</span>
                                        <span class="flex gap-2">
                                            <span class="text-blue-600 dark:text-blue-400">{format!("↓ {}", speed(t.dlspeed))}</span>
                                            <span class="text-green-600 dark:text-green-400">{format!("↑ {}", speed(t.upspeed))}</span>
                                        </span>
                                    </div>
                                    <div class="mt-3 flex items-center gap-2">
                                        {pause.then(|| view! { <button on:click=move |_| act("torrents/stop", vec![h1.clone()], "Failed to pause torrent.") class="min-h-[44px] flex-1 rounded-md border border-gray-300 bg-white px-3 text-sm font-medium text-gray-700 hover:bg-gray-50 dark:border-gray-600 dark:bg-gray-700 dark:text-gray-300 dark:hover:bg-gray-600">"Pause"</button> })}
                                        {resume.then(|| view! { <button on:click=move |_| act("torrents/start", vec![h2.clone()], "Failed to resume torrent.") class="min-h-[44px] flex-1 rounded-md border border-blue-300 bg-blue-50 px-3 text-sm font-medium text-blue-700 hover:bg-blue-100 dark:border-blue-700 dark:bg-blue-900/20 dark:text-blue-400 dark:hover:bg-blue-900/40">"Resume"</button> })}
                                        <button on:click=move |_| request_delete(h3.clone(), name.clone()) class="min-h-[44px] flex-1 rounded-md border border-red-300 bg-red-50 px-3 text-sm font-medium text-red-700 hover:bg-red-100 dark:border-red-700 dark:bg-red-900/20 dark:text-red-400 dark:hover:bg-red-900/40">"Delete"</button>
                                    </div>
                                </div>
                            }
                        }).collect_view().into_any()
                    }}
                </div>
            </div>

            <Show when=move || show_settings.get()>
                <div class="fixed inset-0 z-50 flex">
                    <div class="flex-1 bg-black/60" on:click=move |_| show_settings.set(false)></div>
                    <div use:focus_trap=Callback::new(move |_| show_settings.set(false)) role="dialog" aria-modal="true" aria-labelledby="umt-settings-title" class="w-full max-w-2xl bg-background border-l border-border overflow-y-auto flex flex-col">
                        <div class="flex items-center justify-between px-4 py-3 border-b border-border sticky top-0 bg-background">
                            <h2 id="umt-settings-title" class="text-sm font-semibold text-foreground">"UMT Settings"</h2>
                            <button on:click=move |_| show_settings.set(false) class="text-muted-foreground hover:text-foreground" aria-label="Close"><span aria-hidden="true">"✕"</span></button>
                        </div>
                        <div class="flex-1 p-4"><crate::pages::torrent_settings::TorrentSettings /></div>
                    </div>
                </div>
            </Show>

            <Show when=move || !selected.get().is_empty()>
                <div class="sticky bottom-0 border-t border-gray-200 bg-white px-4 py-3 shadow-lg dark:border-gray-700 dark:bg-gray-900">
                    <div class="mx-auto flex max-w-7xl items-center justify-between gap-4">
                        <span class="text-sm font-medium text-gray-700 dark:text-gray-300">{move || format!("{} selected", selected.get().len())}</span>
                        <div class="flex items-center gap-2">
                            <button
                                on:click=move |_| { act("torrents/stop", selected.get_untracked().into_iter().collect(), "Failed to pause selected torrents."); selected.set(BTreeSet::new()); }
                                disabled=move || busy.get()
                                class="rounded-md border border-gray-300 bg-white px-3 py-1.5 text-sm font-medium text-gray-700 hover:bg-gray-50 disabled:opacity-50 dark:border-gray-600 dark:bg-gray-700 dark:text-gray-300 dark:hover:bg-gray-600 focus:outline-none focus:ring-2 focus:ring-gray-500"
                            >"Pause All"</button>
                            <button
                                on:click=move |_| { act("torrents/start", selected.get_untracked().into_iter().collect(), "Failed to resume selected torrents."); selected.set(BTreeSet::new()); }
                                disabled=move || busy.get()
                                class="rounded-md border border-blue-300 bg-blue-50 px-3 py-1.5 text-sm font-medium text-blue-700 hover:bg-blue-100 disabled:opacity-50 dark:border-blue-700 dark:bg-blue-900/20 dark:text-blue-400 dark:hover:bg-blue-900/40 focus:outline-none focus:ring-2 focus:ring-blue-500"
                            >"Resume All"</button>
                            <button
                                on:click=move |_| {
                                    let hashes: Vec<String> = selected.get_untracked().into_iter().collect();
                                    let c = hashes.len();
                                    if !prefs.get_untracked().confirm_delete {
                                        delete(hashes, false, "Failed to delete selected torrents.");
                                    } else {
                                        pending_delete.set(Some((hashes, format!("{c} torrent{}", if c == 1 { "" } else { "s" }))));
                                    }
                                    selected.set(BTreeSet::new());
                                }
                                disabled=move || busy.get()
                                class="rounded-md border border-red-300 bg-red-50 px-3 py-1.5 text-sm font-medium text-red-700 hover:bg-red-100 disabled:opacity-50 dark:border-red-700 dark:bg-red-900/20 dark:text-red-400 dark:hover:bg-red-900/40 focus:outline-none focus:ring-2 focus:ring-red-500"
                            >"Delete Selected"</button>
                            <button on:click=move |_| selected.set(BTreeSet::new()) class="rounded-md px-3 py-1.5 text-sm font-medium text-gray-500 hover:text-gray-700 dark:text-gray-400 dark:hover:text-gray-200 focus:outline-none">"Clear"</button>
                        </div>
                    </div>
                </div>
            </Show>

            {move || pending_delete.get().map(|(hashes, name)| {
                let allow_files = prefs.get_untracked().confirm_delete_files;
                let h2 = hashes.clone();
                view! {
                    <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4">
                        <div use:focus_trap=Callback::new(move |_| pending_delete.set(None)) role="dialog" aria-modal="true" aria-labelledby="delete-confirm-title" class="w-full max-w-sm rounded-xl border border-border bg-card p-6 shadow-xl">
                            <h2 id="delete-confirm-title" class="mb-2 text-base font-semibold text-foreground">"Delete torrent?"</h2>
                            <p class="mb-5 truncate text-sm text-muted-foreground" title=name.clone()>{name.clone()}</p>
                            <div class="flex flex-col gap-2">
                                <button on:click=move |_| { delete(hashes.clone(), false, "Failed to delete torrent."); pending_delete.set(None); } class="w-full rounded-lg border border-border bg-card px-4 py-2.5 text-sm font-medium text-foreground hover:bg-muted focus:outline-none focus:ring-2 focus:ring-ring">"Delete torrent only"</button>
                                {allow_files.then(|| view! {
                                    <button on:click=move |_| { delete(h2.clone(), true, "Failed to delete torrent."); pending_delete.set(None); } class="w-full rounded-lg border border-red-500/60 bg-red-500/10 px-4 py-2.5 text-sm font-medium text-red-500 hover:bg-red-500/20 focus:outline-none focus:ring-2 focus:ring-red-500 dark:text-red-400">"Delete torrent + files"</button>
                                })}
                                <button on:click=move |_| pending_delete.set(None) class="w-full rounded-lg px-4 py-2.5 text-sm font-medium text-muted-foreground hover:bg-muted focus:outline-none focus:ring-2 focus:ring-ring">"Cancel"</button>
                            </div>
                        </div>
                    </div>
                }
            })}

            <Show when=move || show_create.get()>
                <CreateTorrent on_close=Callback::new(move |_| show_create.set(false)) />
            </Show>
        </div>
    }
}

fn document_hidden() -> bool {
    #[cfg(feature = "hydrate")]
    {
        web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden())
    }
    #[cfg(not(feature = "hydrate"))]
    {
        false
    }
}

/// `(show pause, show resume)` for a state.
fn actions_for(state: &str) -> (bool, bool) {
    let paused = PAUSED.contains(&state);
    let downloading = [
        "downloading",
        "forcedDL",
        "metaDL",
        "forcedMetaDL",
        "stalledDL",
        "queuedDL",
    ]
    .contains(&state);
    let seeding = ["uploading", "forcedUP", "stalledUP", "queuedUP"].contains(&state);
    (downloading || seeding, paused)
}

#[allow(clippy::too_many_arguments)]
fn torrent_row(
    t: Torrent,
    is_sel: Signal<bool>,
    is_exp: Signal<bool>,
    selected: RwSignal<BTreeSet<String>>,
    expanded: RwSignal<Option<String>>,
    act: impl Fn(&'static str, Vec<String>, &'static str) + Copy + 'static,
    request_delete: impl Fn(String, String) + Copy + 'static,
) -> impl IntoView {
    let (pause, resume) = actions_for(&t.state);
    let (h1, h2, h3, h4, h5, name) = (
        t.hash.clone(),
        t.hash.clone(),
        t.hash.clone(),
        t.hash.clone(),
        t.hash.clone(),
        t.name.clone(),
    );
    view! {
        <tr class=move || format!("border-b border-gray-100 transition-colors hover:bg-gray-50 dark:border-gray-800 dark:hover:bg-gray-800/50 {} {}", if is_sel.get() { "bg-blue-50 dark:bg-blue-900/10" } else { "" }, if is_exp.get() { "border-b-0 bg-gray-50/80 dark:bg-gray-800/30" } else { "" })>
            <td class="w-8 px-3 py-2.5">
                <input
                    type="checkbox"
                    prop:checked=move || is_sel.get()
                    on:change=move |ev| { let on = event_target_checked(&ev); let h = h1.clone(); selected.update(|s| { if on { s.insert(h); } else { s.remove(&h); } }); }
                    class="h-4 w-4 rounded border-gray-300 text-blue-600 focus:ring-blue-500"
                    aria-label=format!("Select {}", t.name)
                />
            </td>
            <td class="max-w-xs px-3 py-2.5 cursor-pointer" on:click=move |_| expanded.update(|e| *e = if e.as_deref() == Some(h2.as_str()) { None } else { Some(h2.clone()) })>
                <span class="block truncate text-sm font-medium text-gray-900 dark:text-gray-100" title=t.name.clone()>
                    {move || if is_exp.get() { "▼ " } else { "▶ " }}{t.name.clone()}
                </span>
                {(!t.category.is_empty()).then(|| view! { <span class="text-xs text-gray-500 dark:text-gray-400">{t.category.clone()}</span> })}
            </td>
            <td class="whitespace-nowrap px-3 py-2.5 text-sm text-gray-600 dark:text-gray-400">{bytes(t.size)}</td>
            <td class="min-w-[6rem] px-3 py-2.5">
                <div class="flex flex-col gap-1">
                    {progress_bar(t.progress)}
                    <span class="text-xs text-gray-500 dark:text-gray-400">{format!("{:.1}%", t.progress * 100.0)}</span>
                </div>
            </td>
            <td class="whitespace-nowrap px-3 py-2.5 text-xs text-gray-600 dark:text-gray-400">
                <div class="flex flex-col">
                    <span class="text-blue-600 dark:text-blue-400">{format!("↓ {}", speed(t.dlspeed))}</span>
                    <span class="text-green-600 dark:text-green-400">{format!("↑ {}", speed(t.upspeed))}</span>
                </div>
            </td>
            <td class="whitespace-nowrap px-3 py-2.5 text-sm text-gray-600 dark:text-gray-400">{eta(t.eta, &t.state)}</td>
            <td class="px-3 py-2.5">{state_badge(&t.state)}</td>
            <td class="px-3 py-2.5">
                <div class="flex items-center gap-1.5">
                    {pause.then(|| view! { <button on:click=move |_| act("torrents/stop", vec![h3.clone()], "Failed to pause torrent.") title="Pause" class="rounded px-2 py-1 text-xs font-medium text-gray-600 hover:bg-gray-100 hover:text-gray-900 dark:text-gray-400 dark:hover:bg-gray-700 dark:hover:text-gray-100">"Pause"</button> })}
                    {resume.then(|| view! { <button on:click=move |_| act("torrents/start", vec![h4.clone()], "Failed to resume torrent.") title="Resume" class="rounded px-2 py-1 text-xs font-medium text-blue-600 hover:bg-blue-50 hover:text-blue-700 dark:text-blue-400 dark:hover:bg-blue-900/20 dark:hover:text-blue-300">"Resume"</button> })}
                    <button on:click=move |_| request_delete(h5.clone(), name.clone()) title="Delete" class="rounded px-2 py-1 text-xs font-medium text-red-600 hover:bg-red-50 hover:text-red-700 dark:text-red-400 dark:hover:bg-red-900/20 dark:hover:text-red-300">"Delete"</button>
                </div>
            </td>
        </tr>
    }
}

fn skeleton_rows() -> impl IntoView {
    (0..5)
        .map(|_| {
            let cell = |w: &'static str| view! { <td class="px-3 py-3"><div class=format!("{w} animate-pulse rounded bg-gray-200 dark:bg-gray-700")></div></td> };
            view! {
                <tr class="border-b border-gray-100 dark:border-gray-800">
                    <td class="w-8 px-3 py-3"><div class="h-4 w-4 animate-pulse rounded bg-gray-200 dark:bg-gray-700"></div></td>
                    <td class="max-w-xs px-3 py-3"><div class="h-4 w-full animate-pulse rounded bg-gray-200 dark:bg-gray-700"></div></td>
                    {cell("h-4 w-16")}
                    {cell("h-3 w-24 rounded-full")}
                    {cell("h-4 w-20")}
                    {cell("h-4 w-12")}
                    {cell("h-5 w-20 rounded-full")}
                    <td class="px-3 py-3"><div class="flex gap-2"><div class="h-6 w-12 animate-pulse rounded bg-gray-200 dark:bg-gray-700"></div><div class="h-6 w-12 animate-pulse rounded bg-gray-200 dark:bg-gray-700"></div></div></td>
                </tr>
            }
        })
        .collect_view()
}

fn speed_graph(history: Vec<(f64, f64)>) -> impl IntoView {
    const WIDTH: f64 = 60.0;
    const HEIGHT: f64 = 48.0;
    let max = history.iter().fold(0.0f64, |m, (d, u)| m.max(*d).max(*u));
    let points = |pick: fn(&(f64, f64)) -> f64| -> String {
        history
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let x = (i as f64 / (WIDTH - 1.0)) * 100.0;
                let y = if max == 0.0 {
                    HEIGHT
                } else {
                    HEIGHT - (pick(p) / max) * (HEIGHT - 4.0)
                };
                format!("{x:.1},{y:.1}")
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let latest = history.last().copied();
    let drawn = history.len() > 1;
    view! {
        <div class="relative mb-4 rounded-lg bg-zinc-900 px-3 pb-2 pt-2">
            <svg viewBox="0 0 100 48" preserveAspectRatio="none" class="h-12 w-full" aria-hidden="true">
                <line x1="0" y1="48" x2="100" y2="48" stroke="#3f3f46" stroke-width="0.5" />
                {drawn.then(|| view! { <polyline points=points(|p| p.0) fill="none" stroke="#3b82f6" stroke-width="1.2" stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke" /> })}
                {drawn.then(|| view! { <polyline points=points(|p| p.1) fill="none" stroke="#22c55e" stroke-width="1.2" stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke" /> })}
            </svg>
            <div class="absolute right-3 top-2 flex flex-col items-end gap-0.5 text-[10px] leading-none">
                <span class="text-blue-400 light:text-blue-700">{format!("↓ {}", latest.map(|l| speed(l.0)).unwrap_or_else(|| "—".into()))}</span>
                <span class="text-green-400 light:text-green-700">{format!("↑ {}", latest.map(|l| speed(l.1)).unwrap_or_else(|| "—".into()))}</span>
            </div>
        </div>
    }
}

const PRESETS: [(&str, f64); 6] = [
    ("∞ Unlimited", 0.0),
    ("1 MB/s", 1_048_576.0),
    ("5 MB/s", 5_242_880.0),
    ("10 MB/s", 10_485_760.0),
    ("25 MB/s", 26_214_400.0),
    ("50 MB/s", 52_428_800.0),
];

#[component]
fn SpeedLimit() -> impl IntoView {
    let open = RwSignal::new(false);
    let limit = RwSignal::new(0.0f64);
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            leptos::task::spawn_local(async move {
                if let Ok(p) = api::get::<Value>("/api/qbit/app/preferences").await {
                    if let Some(l) = p["dl_rate_limit"].as_f64() {
                        limit.set(l);
                    }
                }
            });
        }
    });
    let choose = move |b: f64| {
        open.set(false);
        leptos::task::spawn_local(async move {
            if api::post_form(
                "/api/qbit/app/setPreferences",
                vec![("json", json!({ "dl_rate_limit": b }).to_string())],
            )
            .await
            .is_ok()
            {
                limit.set(b);
            }
        });
    };
    view! {
        <div class="relative" use:close_outside=Callback::new(move |_| open.set(false))>
            <button on:click=move |_| open.update(|o| *o = !*o) title="Set download speed limit" class="flex items-center gap-1 rounded-md border border-gray-200 bg-white px-2 py-1 text-xs font-medium text-gray-700 hover:bg-gray-50 dark:border-gray-700 dark:bg-gray-800 dark:text-gray-300 dark:hover:bg-gray-700">
                <svg class="h-3 w-3" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M8 1a7 7 0 1 0 0 14A7 7 0 0 0 8 1ZM0 8a8 8 0 1 1 16 0A8 8 0 0 1 0 8Zm9 3H7V7h2v4Zm0-5H7V4h2v2Z" /></svg>
                {move || format!("DL: {}", if limit.get() == 0.0 { "∞".to_owned() } else { format!("{}/s", bytes(limit.get())) })}
            </button>
            <Show when=move || open.get()>
                <div class="absolute right-0 top-full z-20 mt-1 w-36 rounded-lg border border-gray-200 bg-white py-1 shadow-lg dark:border-gray-700 dark:bg-gray-800">
                    {PRESETS.iter().map(|(label, b)| {
                        let b = *b;
                        view! {
                            <button on:click=move |_| choose(b) class=move || format!("w-full px-3 py-1.5 text-left text-xs hover:bg-gray-100 dark:hover:bg-gray-700 {}", if limit.get() == b { "font-semibold text-blue-600 dark:text-blue-400" } else { "text-gray-700 dark:text-gray-300" })>{*label}</button>
                        }
                    }).collect_view()}
                </div>
            </Show>
        </div>
    }
}

const FIELD: &str = "w-full rounded-md border border-gray-300 bg-white px-3 py-1.5 text-sm text-gray-900 placeholder-gray-400 focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500 dark:border-gray-600 dark:bg-gray-900 dark:text-gray-100";
const LABEL: &str = "mb-1 block text-xs font-medium text-gray-700 dark:text-gray-300";
/// The same on a dialog, which follows the theme.
const CARD_LABEL: &str = "mb-1 block text-xs font-medium text-foreground";
const BTN_GREY: &str = "rounded-md border border-gray-300 bg-white px-4 py-1.5 text-sm font-medium text-gray-700 hover:bg-gray-50 dark:border-gray-600 dark:bg-gray-700 dark:text-gray-300 dark:hover:bg-gray-600 focus:outline-none focus:ring-2 focus:ring-gray-500 focus:ring-offset-2";
const BTN_BLUE: &str = "rounded-md bg-blue-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-blue-700 disabled:cursor-not-allowed disabled:opacity-50 focus:outline-none focus:ring-2 focus:ring-blue-500 focus:ring-offset-2";

#[component]
fn AddTorrent() -> impl IntoView {
    let open = RwSignal::new(false);
    let url = RwSignal::new(String::new());
    let category = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let pending = RwSignal::new(false);
    let submit = move || {
        let u = url.get_untracked().trim().to_owned();
        if u.is_empty() {
            return;
        }
        error.set(None);
        pending.set(true);
        let mut form = vec![("urls", u)];
        let c = category.get_untracked().trim().to_owned();
        if !c.is_empty() {
            form.push(("category", c));
        }
        leptos::task::spawn_local(async move {
            match api::post_form("/api/qbit/torrents/add", form).await {
                Ok(_) => {
                    url.set(String::new());
                    category.set(String::new());
                    open.set(false);
                }
                Err(_) => error.set(Some(
                    "Could not add torrent. Check the link and try again.".into(),
                )),
            }
            pending.set(false);
        });
    };
    view! {
        <div class="mb-4">
            <button on:click=move |_| open.update(|o| *o = !*o) class="flex items-center gap-1.5 rounded-md bg-blue-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-blue-700 focus:outline-none focus:ring-2 focus:ring-blue-500 focus:ring-offset-2">
                <svg class="h-4 w-4" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true"><path d="M10.75 4.75a.75.75 0 0 0-1.5 0v4.5h-4.5a.75.75 0 0 0 0 1.5h4.5v4.5a.75.75 0 0 0 1.5 0v-4.5h4.5a.75.75 0 0 0 0-1.5h-4.5v-4.5Z" /></svg>
                "Add Torrent"
            </button>
            <Show when=move || open.get()>
                <form on:submit=move |ev| { ev.prevent_default(); submit(); } class="mt-3 rounded-lg border border-gray-200 bg-gray-50 p-4 dark:border-gray-700 dark:bg-gray-800/50">
                    <div class="flex flex-col gap-3 sm:flex-row sm:items-end">
                        <div class="flex-1">
                            <label for="torrent-url" class=LABEL>"Magnet link or URL"</label>
                            <input id="torrent-url" type="text" bind:value=url placeholder="magnet:?xt=urn:btih:... or https://..." class=FIELD autofocus />
                        </div>
                        <div class="w-full sm:w-40">
                            <label for="torrent-category" class=LABEL>"Category (optional)"</label>
                            <input id="torrent-category" type="text" bind:value=category placeholder="e.g. movies" class=FIELD />
                        </div>
                        <div class="flex gap-2">
                            <button type="submit" disabled=move || pending.get() || url.get().trim().is_empty() class=BTN_BLUE>{move || if pending.get() { "Adding…" } else { "Add" }}</button>
                            <button type="button" on:click=move |_| open.set(false) class=BTN_GREY>"Cancel"</button>
                        </div>
                    </div>
                    {move || error.get().map(|e| view! { <p role="alert" class="mt-2 text-xs font-medium text-red-600 dark:text-red-400">{e}</p> })}
                </form>
            </Show>
        </div>
    }
}

const TRACKER_STATUS: [&str; 5] = [
    "Disabled",
    "Not contacted",
    "Working",
    "Updating",
    "Not working",
];

#[component]
fn DetailPanel(hash: String, name: String, on_close: Callback<()>) -> impl IntoView {
    let tab = RwSignal::new("overview");
    let matched = RwSignal::new(None::<String>);
    let props = RwSignal::new(None::<Value>);
    let files = RwSignal::new(Vec::<Value>::new());
    let trackers = RwSignal::new(Vec::<Value>::new());
    let peers = RwSignal::new(Vec::<Value>::new());
    let pieces = RwSignal::new(Vec::<i64>::new());
    let loading = RwSignal::new(true);
    let error = RwSignal::new(None::<String>);
    let alive = StoredValue::new(true);
    on_cleanup(move || alive.set_value(false));
    let hash = StoredValue::new(hash);
    let fetch_overview = move || async move {
        let h = hash.get_value();
        let files_r = api::get::<Vec<Value>>(format!("/api/qbit/torrents/files?hash={h}")).await;
        match files_r {
            Ok(f) => {
                let _ = files.try_set(f);
                if let Ok(p) =
                    api::get::<Value>(format!("/api/qbit/torrents/properties?hash={h}")).await
                {
                    let _ = props.try_set(Some(p));
                }
                if let Ok(t) =
                    api::get::<Vec<Value>>(format!("/api/qbit/torrents/trackers?hash={h}")).await
                {
                    let _ = trackers.try_set(t);
                }
                let _ = error.try_set(None);
            }
            Err(e) => {
                let _ = error.try_set(Some(if e.status > 0 {
                    format!("files HTTP {}", e.status)
                } else {
                    e.to_string()
                }));
            }
        }
    };
    let fetch_peers = move || async move {
        if let Ok(d) = api::get::<Value>(format!(
            "/api/qbit/sync/torrentPeers?hash={}",
            hash.get_value()
        ))
        .await
        {
            let _ = peers.try_set(
                d["peers"]
                    .as_object()
                    .map(|m| m.values().cloned().collect())
                    .unwrap_or_default(),
            );
        }
    };
    let fetch_pieces = move || async move {
        if let Ok(d) = api::get::<Vec<i64>>(format!(
            "/api/qbit/torrents/pieceStates?hash={}",
            hash.get_value()
        ))
        .await
        {
            let _ = pieces.try_set(d);
        }
    };
    let name_q = name.clone();
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            let n2 = name_q.clone();
            leptos::task::spawn_local(async move {
                fetch_overview().await;
                let _ = loading.try_set(false);
                if !n2.is_empty() {
                    if let Ok(d) =
                        api::get::<Value>(format!("/api/media/match-torrent?name={}", enc(&n2)))
                            .await
                    {
                        if let Some(id) = d["id"].as_str() {
                            let _ = matched.try_set(Some(id.to_owned()));
                        }
                    }
                }
            });
            fn every(alive: StoredValue<bool>, f: impl Fn() + Copy + 'static) {
                crate::browser::after(2000, move || {
                    if alive.try_get_value().unwrap_or(false) {
                        f();
                        every(alive, f);
                    }
                });
            }
            every(alive, move || {
                let t = tab.get_untracked();
                leptos::task::spawn_local(async move {
                    if t == "overview" || t == "files" {
                        fetch_overview().await;
                    }
                    if t == "files" {
                        fetch_pieces().await;
                    } else if t == "peers" {
                        fetch_peers().await;
                    }
                });
            });
        }
    });
    Effect::new(move |_| match tab.get() {
        "peers" => leptos::task::spawn_local(fetch_peers()),
        "files" => leptos::task::spawn_local(fetch_pieces()),
        _ => {}
    });
    let set_priority = move |index: i64, priority: i64| {
        let h = hash.get_value();
        leptos::task::spawn_local(async move {
            let sent = api::post_form(
                "/api/qbit/torrents/filePrio",
                vec![
                    ("hash", h),
                    ("id", index.to_string()),
                    ("priority", priority.to_string()),
                ],
            )
            .await;
            files.update(|l| {
                for f in l.iter_mut() {
                    // Refused: the list is still drawn afresh, which puts the menu back.
                    if sent.is_ok() && f["index"].as_i64() == Some(index) {
                        f["priority"] = json!(priority);
                    }
                }
            });
        });
    };
    let th = "pb-1.5 pr-4 text-[10px] uppercase tracking-wide text-gray-500 font-medium";
    let th3 = "pb-1.5 pr-3 text-[10px] uppercase tracking-wide text-gray-500 font-medium";
    let speed0 = |b: f64| {
        if b > 0.0 {
            format!("{}/s", bytes(b))
        } else {
            "0 B/s".into()
        }
    };
    view! {
        <tr>
            <td colspan="8" class="p-0">
                <div class="border-t border-gray-200 bg-gray-50 dark:border-gray-700 dark:bg-gray-900/60">
                    <div class="flex items-center justify-between border-b border-gray-200 px-4 py-1.5 dark:border-gray-700">
                        <div class="flex gap-0.5">
                            {["overview", "files", "trackers", "peers"].into_iter().map(|t| view! {
                                <button on:click=move |_| tab.set(t) class=move || format!("rounded px-3 py-1 text-xs font-medium capitalize transition-colors {}", if tab.get() == t { "bg-blue-600 text-white" } else { "text-gray-600 hover:bg-gray-200 dark:text-gray-400 dark:hover:bg-gray-700" })>
                                    {move || match t { "files" => format!("Files ({})", files.get().len()), "overview" => "Overview".into(), "trackers" => "Trackers".into(), _ => "Peers".into() }}
                                </button>
                            }).collect_view()}
                        </div>
                        <button on:click=move |_| on_close.run(()) class="rounded p-1 text-gray-400 hover:text-gray-600 dark:hover:text-gray-200 text-xs" aria-label="Close detail panel">"✕"</button>
                    </div>
                    <div class="max-h-72 overflow-y-auto p-4">
                        {move || {
                            if loading.get() {
                                return view! { <p class="text-xs text-gray-400">"Loading…"</p> }.into_any();
                            }
                            let t = tab.get();
                            if let (Some(e), true) = (error.get(), t != "peers") {
                                return view! { <p class="rounded bg-red-900/30 light:bg-red-100 px-3 py-2 text-xs text-red-300 light:text-red-800">{format!("Couldn’t load torrent detail from the client: {e}. Retrying…")}</p> }.into_any();
                            }
                            match t {
                                "overview" => props.get().map(|p| {
                                    let pair = |a: &str, b: &str| format!("{} / {}", n(&p, a) as i64, n(&p, b) as i64);
                                    let rows: Vec<(&str, String)> = vec![
                                        ("Download speed", speed0(n(&p, "dl_speed"))),
                                        ("Upload speed", speed0(n(&p, "up_speed"))),
                                        ("Seeds", pair("seeds", "seeds_total")),
                                        ("Peers", pair("peers", "peers_total")),
                                        ("Connections", pair("nb_connections", "nb_connections_limit")),
                                        ("Share ratio", format!("{:.3}", n(&p, "share_ratio"))),
                                        ("Downloaded", bytes(n(&p, "total_downloaded"))),
                                        ("Uploaded", bytes(n(&p, "total_uploaded"))),
                                        ("Wasted", bytes(n(&p, "total_wasted"))),
                                        ("Total size", bytes(n(&p, "total_size"))),
                                        ("Pieces", pair("pieces_have", "pieces_num")),
                                        ("Piece size", if n(&p, "piece_size") > 0.0 { bytes(n(&p, "piece_size")) } else { "—".into() }),
                                        ("Avg DL speed", speed0(n(&p, "dl_speed_avg"))),
                                        ("Avg UL speed", speed0(n(&p, "up_speed_avg"))),
                                        ("Private", if p["is_private"].as_bool() == Some(true) { "Yes".into() } else { "No".into() }),
                                        ("Save path", s(&p, "save_path")),
                                    ];
                                    view! {
                                        <div class="space-y-3">
                                            {move || matched.get().map(|id| view! { <a href=format!("/library/{id}") class="inline-flex items-center gap-1.5 rounded-md bg-primary/15 px-2.5 py-1 text-xs font-medium text-primary hover:bg-primary/25">"View in library →"</a> })}
                                            <div class="grid grid-cols-2 gap-x-8 gap-y-2 text-xs sm:grid-cols-3 lg:grid-cols-4">
                                                {rows.into_iter().map(|(label, value)| view! {
                                                    <div class="flex flex-col">
                                                        <span class="text-[10px] uppercase tracking-wide text-gray-500 dark:text-gray-500">{label}</span>
                                                        <span class="font-medium text-gray-900 dark:text-gray-100 break-all">{value}</span>
                                                    </div>
                                                }).collect_view()}
                                            </div>
                                        </div>
                                    }
                                }).into_any(),
                                "files" => {
                                    let list = files.get();
                                    view! {
                                        {props.get().map(|p| piece_map(pieces.get(), n(&p, "pieces_num") as i64, &list))}
                                        {if list.is_empty() {
                                            view! { <p class="text-xs text-gray-400">"This torrent has no files reported by the client."</p> }.into_any()
                                        } else {
                                            view! {
                                                <table class="w-full text-xs">
                                                    <thead><tr class="text-left"><th class=th>"Name"</th><th class=format!("{th} whitespace-nowrap")>"Size"</th><th class=th>"Progress"</th><th class="pb-1.5 text-[10px] uppercase tracking-wide text-gray-500 font-medium">"Priority"</th></tr></thead>
                                                    <tbody>
                                                        {list.into_iter().map(|f| {
                                                            let full = s(&f, "name");
                                                            let (folder, file) = match full.rfind('/') { Some(i) => (Some(format!("{}/", &full[..i])), full[i + 1..].to_owned()), None => (None, full.clone()) };
                                                            let index = f["index"].as_i64().unwrap_or(0);
                                                            let prio = f["priority"].as_i64().unwrap_or(1);
                                                            let pct = (n(&f, "progress") * 100.0).min(100.0);
                                                            view! {
                                                                <tr class=format!("border-t border-gray-100 dark:border-gray-800 {}", if prio == 0 { "opacity-40" } else { "" })>
                                                                    <td class="py-1.5 pr-4 max-w-xs">
                                                                        <span class="block truncate text-gray-900 dark:text-gray-100" title=full.clone()>{file}</span>
                                                                        {folder.map(|d| view! { <span class="block truncate text-gray-400">{d}</span> })}
                                                                    </td>
                                                                    <td class="py-1.5 pr-4 whitespace-nowrap text-gray-500">{bytes(n(&f, "size"))}</td>
                                                                    <td class="py-1.5 pr-4">
                                                                        <div class="flex items-center gap-1.5">
                                                                            <div class="h-1.5 w-20 rounded-full bg-gray-200 dark:bg-gray-700"><div class="h-1.5 rounded-full bg-blue-500" style=format!("width: {pct:.0}%")></div></div>
                                                                            <span class="text-gray-500">{format!("{:.0}%", n(&f, "progress") * 100.0)}</span>
                                                                        </div>
                                                                    </td>
                                                                    <td class="py-1.5">
                                                                        <select on:change=move |ev| set_priority(index, event_target_value(&ev).parse().unwrap_or(1)) class="rounded border border-gray-300 bg-white px-1 py-0.5 text-xs dark:border-gray-600 dark:bg-gray-800 dark:text-gray-100">
                                                                            {[(0, "Skip"), (1, "Normal"), (6, "High"), (7, "Max")].into_iter().map(|(v, l)| view! { <option value=v selected=prio == v>{l}</option> }).collect_view()}
                                                                        </select>
                                                                    </td>
                                                                </tr>
                                                            }
                                                        }).collect_view()}
                                                    </tbody>
                                                </table>
                                            }
                                                .into_any()
                                        }}
                                    }
                                        .into_any()
                                }
                                "trackers" => view! {
                                    <table class="w-full text-xs">
                                        <thead><tr class="text-left"><th class=th3>"Tracker"</th><th class=th3>"Status"</th><th class=th3>"Seeds"</th><th class=th3>"Peers"</th><th class="pb-1.5 text-[10px] uppercase tracking-wide text-gray-500 font-medium">"Message"</th></tr></thead>
                                        <tbody>
                                            {trackers.get().into_iter().filter(|t| !s(t, "url").starts_with("** [")).map(|t| {
                                                let status = t["status"].as_i64().unwrap_or(-1);
                                                let count = |k: &str| { let v = t[k].as_i64().unwrap_or(-1); if v < 0 { "—".to_owned() } else { v.to_string() } };
                                                let msg = s(&t, "msg");
                                                let msg_title = msg.clone();
                                                view! {
                                                    <tr class="border-t border-gray-100 dark:border-gray-800">
                                                        <td class="py-1.5 pr-3 max-w-xs"><span class="block truncate text-gray-900 dark:text-gray-100" title=s(&t, "url")>{s(&t, "url")}</span></td>
                                                        <td class="py-1.5 pr-3">
                                                            <span class=format!("rounded px-1.5 py-0.5 font-medium {}", match status { 2 => "bg-green-100 text-green-700 dark:bg-green-900/30 dark:text-green-400", 4 => "bg-red-100 text-red-700 dark:bg-red-900/30 dark:text-red-400", _ => "bg-gray-100 text-gray-600 dark:bg-gray-800 dark:text-gray-400" })>
                                                                {usize::try_from(status).ok().and_then(|i| TRACKER_STATUS.get(i)).copied().unwrap_or("Unknown")}
                                                            </span>
                                                        </td>
                                                        <td class="py-1.5 pr-3 text-gray-500">{count("num_seeds")}</td>
                                                        <td class="py-1.5 pr-3 text-gray-500">{count("num_peers")}</td>
                                                        <td class="py-1.5 text-gray-400 max-w-xs truncate" title=msg_title>{if msg.is_empty() { "—".to_owned() } else { msg }}</td>
                                                    </tr>
                                                }
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                }
                                    .into_any(),
                                _ => view! {
                                    <table class="w-full text-xs">
                                        <thead><tr class="text-left"><th class=th3>"IP"</th><th class=th3>"Client"</th><th class=th3>"Progress"</th><th class=th3>"Down"</th><th class="pb-1.5 text-[10px] uppercase tracking-wide text-gray-500 font-medium">"Up"</th></tr></thead>
                                        <tbody>
                                            {let list = peers.get(); if list.is_empty() {
                                                view! { <tr><td colspan="5" class="py-4 text-center text-gray-400">"No peers connected"</td></tr> }.into_any()
                                            } else {
                                                list.into_iter().map(|p| view! {
                                                    <tr class="border-t border-gray-100 dark:border-gray-800">
                                                        <td class="py-1.5 pr-3 text-gray-900 dark:text-gray-100 whitespace-nowrap">{format!("{}:{}", s(&p, "ip"), p["port"].as_i64().unwrap_or(0))}</td>
                                                        <td class="py-1.5 pr-3 text-gray-500 max-w-xs truncate">{let c = s(&p, "client"); if c.is_empty() { "—".to_owned() } else { c }}</td>
                                                        <td class="py-1.5 pr-3 text-gray-500">{format!("{:.0}%", n(&p, "progress") * 100.0)}</td>
                                                        <td class="py-1.5 pr-3 text-blue-600 dark:text-blue-400">{speed0(n(&p, "dl_speed"))}</td>
                                                        <td class="py-1.5 text-green-600 dark:text-green-400">{speed0(n(&p, "up_speed"))}</td>
                                                    </tr>
                                                }).collect_view().into_any()
                                            }}
                                        </tbody>
                                    </table>
                                }
                                    .into_any(),
                            }
                        }}
                    </div>
                </div>
            </td>
        </tr>
    }
}

/// The reference's `PieceMap`, as SVG columns: downloaded, downloading or missing, a partly
/// downloaded column a blend of the two, and a line at each file's first piece.
fn piece_map(states: Vec<i64>, pieces_num: i64, files: &[Value]) -> Option<impl IntoView> {
    let total = if pieces_num > 0 {
        pieces_num
    } else {
        states.len() as i64
    };
    if total <= 0 {
        return None;
    }
    let columns = total.min(400);
    let have_count = (!states.is_empty()).then(|| states.iter().filter(|s| **s == 2).count());
    let mut rects = Vec::new();
    for col in 0..columns {
        let start = col * total / columns;
        let end = ((col + 1) * total / columns).max(start + 1);
        let count = end - start;
        let (mut have, mut downloading) = (0, 0);
        for st in states
            .iter()
            .skip(start as usize)
            .take((end - start) as usize)
        {
            match st {
                2 => have += 1,
                1 => downloading += 1,
                _ => {}
            }
        }
        let x = col as f64 / columns as f64 * 1000.0;
        let w = 1000.0 / columns as f64 + 0.5;
        let (fill, overlay) = if downloading > 0 {
            ("var(--theme-accent, #2f81f7)", 0.0)
        } else if count > 0 && have == count {
            ("var(--theme-success, #3fb950)", 0.0)
        } else {
            ("var(--theme-muted, #484f58)", have as f64 / count as f64)
        };
        rects.push((x, w, fill, overlay));
    }
    let boundaries: Vec<f64> = files
        .iter()
        .filter_map(|f| f["piece_range"][0].as_i64())
        .filter(|start| *start > 0)
        .map(|start| start as f64 / total as f64 * 1000.0)
        .collect();
    let label = match have_count {
        Some(h) => format!("Piece map: {h} of {total} pieces downloaded"),
        None => format!("Piece map: {total} pieces, loading state"),
    };
    let several = files.len() > 1;
    Some(view! {
        <div class="mb-3">
            <svg viewBox="0 0 1000 20" preserveAspectRatio="none" role="img" aria-label=label class="block h-5 w-full rounded border border-gray-200 dark:border-gray-700">
                {rects.into_iter().map(|(x, w, fill, overlay)| view! {
                    <rect x=x y="0" width=w height="20" fill=fill />
                    {(overlay > 0.0).then(|| view! { <rect x=x y="0" width=w height="20" fill="var(--theme-success, #3fb950)" fill-opacity=overlay /> })}
                }).collect_view()}
                {boundaries.into_iter().map(|x| view! { <line x1=x y1="0" x2=x y2="20" stroke="var(--theme-border, #30363d)" stroke-width="1" vector-effect="non-scaling-stroke" /> }).collect_view()}
            </svg>
            <div class="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[10px] text-gray-500 dark:text-gray-400">
                <span class="flex items-center gap-1"><span class="inline-block h-2 w-2 rounded-sm" style="background-color: var(--theme-success, #3fb950)"></span>"Downloaded"</span>
                <span class="flex items-center gap-1"><span class="inline-block h-2 w-2 rounded-sm" style="background-color: var(--theme-accent, #2f81f7)"></span>"Downloading"</span>
                <span class="flex items-center gap-1"><span class="inline-block h-2 w-2 rounded-sm" style="background-color: var(--theme-muted, #484f58)"></span>"Missing"</span>
                {several.then(|| view! { <span class="flex items-center gap-1"><span class="inline-block h-2 w-px bg-gray-400 dark:bg-gray-500"></span>"File boundary"</span> })}
            </div>
        </div>
    })
}

#[component]
fn CreateTorrent(on_close: Callback<()>) -> impl IntoView {
    let source_path = RwSignal::new(String::new());
    let trackers = RwSignal::new(String::new());
    let url_seeds = RwSignal::new(String::new());
    let private = RwSignal::new(false);
    let start_seeding = RwSignal::new(true);
    let comment = RwSignal::new(String::new());
    let source = RwSignal::new(String::new());
    let piece_size = RwSignal::new(0i64);
    let validation = RwSignal::new(None::<String>);
    let status = RwSignal::new("idle");
    let task = RwSignal::new(None::<Value>);
    let submit_error = RwSignal::new(None::<String>);
    let alive = StoredValue::new(true);
    on_cleanup(move || alive.set_value(false));
    let lines = |v: String| {
        v.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    };
    fn watch(
        id: String,
        task: RwSignal<Option<Value>>,
        status: RwSignal<&'static str>,
        err: RwSignal<Option<String>>,
        alive: StoredValue<bool>,
        delay: u32,
    ) {
        crate::browser::after(delay, move || {
            if !alive.try_get_value().unwrap_or(false) {
                return;
            }
            leptos::task::spawn_local(async move {
                match api::get::<Value>(format!(
                    "/api/qbit/torrentcreator/status?taskID={}",
                    enc(&id)
                ))
                .await
                {
                    Ok(d) => {
                        let t = if d.is_array() { d[0].clone() } else { d };
                        if t.is_null() {
                            status.set("error");
                            err.set(Some(
                                "Task not found — it may have expired on the download client side."
                                    .into(),
                            ));
                            return;
                        }
                        let st = s(&t, "status");
                        task.set(Some(t));
                        match st.as_str() {
                            "Finished" => status.set("finished"),
                            "Failed" => status.set("failed"),
                            _ => {
                                status.set("polling");
                                watch(id, task, status, err, alive, 1500);
                            }
                        }
                    }
                    Err(e) => {
                        status.set("error");
                        err.set(Some(if e.status > 0 {
                            format!("Status check failed (HTTP {})", e.status)
                        } else {
                            e.to_string()
                        }));
                    }
                }
            });
        });
    }
    let submit = move || {
        let path = source_path.get_untracked().trim().to_owned();
        if path.is_empty() {
            validation.set(Some("Source path is required.".into()));
            return;
        }
        validation.set(None);
        status.set("submitting");
        submit_error.set(None);
        task.set(None);
        let mut form = vec![("sourcePath", path)];
        let tr = lines(trackers.get_untracked());
        if !tr.is_empty() {
            form.push(("trackers", tr));
        }
        let us = lines(url_seeds.get_untracked());
        if !us.is_empty() {
            form.push(("urlSeeds", us));
        }
        form.push(("private", private.get_untracked().to_string()));
        let c = comment.get_untracked().trim().to_owned();
        if !c.is_empty() {
            form.push(("comment", c));
        }
        let so = source.get_untracked().trim().to_owned();
        if !so.is_empty() {
            form.push(("source", so));
        }
        form.push(("startSeeding", start_seeding.get_untracked().to_string()));
        if piece_size.get_untracked() > 0 {
            form.push(("pieceSize", piece_size.get_untracked().to_string()));
        }
        leptos::task::spawn_local(async move {
            match api::post_form("/api/qbit/torrentcreator/addTask", form).await {
                Ok(text) => match serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|d| d["taskID"].as_str().map(str::to_owned))
                {
                    Some(id) => watch(id, task, status, submit_error, alive, 0),
                    None => {
                        status.set("error");
                        submit_error
                            .set(Some("The download client did not return a task ID.".into()));
                    }
                },
                Err(e) => {
                    status.set("error");
                    submit_error.set(Some(if e.message.is_empty() {
                        format!("Create failed (HTTP {})", e.status)
                    } else {
                        e.message
                    }));
                }
            }
        });
    };
    let sizes: Vec<(String, i64)> = std::iter::once(("Auto".to_owned(), 0))
        .chain(
            [
                16384i64, 32768, 65536, 131072, 262144, 524288, 1048576, 2097152, 4194304, 8388608,
                16777216,
            ]
            .into_iter()
            .map(|b| (bytes(b as f64), b)),
        )
        .collect();
    let progress_view =
        move || task.get().is_some() || status.get() == "submitting" || status.get() == "polling";
    let pill = |text: String, tone: &str| {
        let c = match tone {
            "green" => "bg-green-100 text-green-800 dark:bg-green-900/30 dark:text-green-400",
            "red" => "bg-red-100 text-red-800 dark:bg-red-900/30 dark:text-red-400",
            _ => "bg-blue-100 text-blue-800 dark:bg-blue-900/30 dark:text-blue-400",
        };
        view! { <span class=format!("inline-flex items-center rounded-full px-2 py-0.5 text-xs font-medium {c}")>{text}</span> }
    };
    let checkbox = "h-4 w-4 rounded border-gray-300 text-blue-600 focus:ring-blue-500";
    let check_label = "flex items-center gap-2 text-sm text-foreground cursor-pointer select-none";
    view! {
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4">
            <div use:focus_trap=on_close role="dialog" aria-modal="true" aria-labelledby="create-torrent-title" class="flex max-h-[90vh] w-full max-w-lg flex-col rounded-xl border border-border bg-card shadow-xl">
                <div class="flex items-center justify-between border-b border-border px-5 py-3">
                    <h2 id="create-torrent-title" class="text-base font-semibold text-foreground">"Create Torrent"</h2>
                    <button on:click=move |_| on_close.run(()) class="rounded p-1 text-muted-foreground hover:text-foreground" aria-label="Close"><span aria-hidden="true">"✕"</span></button>
                </div>
                <div class="overflow-y-auto px-5 py-4">
                    <Show
                        when=progress_view
                        fallback=move || view! {
                            <form class="space-y-4" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                                <div>
                                    <label for="ct-source-path" class=CARD_LABEL>"Source file or folder path " <span class="text-red-500">"*"</span></label>
                                    <input id="ct-source-path" type="text" bind:value=source_path placeholder="/data/media/Movies/My.Movie.2026" class=FIELD autofocus />
                                    <p class="mt-1 text-xs text-muted-foreground">"A path the download client itself can read — not a path in this browser."</p>
                                </div>
                                <div>
                                    <label for="ct-trackers" class=CARD_LABEL>"Tracker URLs (one per line)"</label>
                                    <textarea id="ct-trackers" rows="3" placeholder="udp://tracker.example.org:1337/announce" class=format!("{FIELD} font-mono") prop:value=move || trackers.get() on:input=move |ev| trackers.set(event_target_value(&ev))></textarea>
                                </div>
                                <div class="grid grid-cols-2 gap-3">
                                    <label class=check_label><input type="checkbox" bind:checked=private class=checkbox />"Private torrent"</label>
                                    <label class=check_label><input type="checkbox" bind:checked=start_seeding class=checkbox />"Start seeding when done"</label>
                                </div>
                                <div class="grid grid-cols-2 gap-3">
                                    <div>
                                        <label for="ct-piece-size" class=CARD_LABEL>"Piece size"</label>
                                        <select id="ct-piece-size" on:change=move |ev| piece_size.set(event_target_value(&ev).parse().unwrap_or(0)) class=FIELD>
                                            {sizes.clone().into_iter().map(|(l, v)| view! { <option value=v selected=move || piece_size.get() == v>{l}</option> }).collect_view()}
                                        </select>
                                    </div>
                                    <div>
                                        <label for="ct-source" class=CARD_LABEL>"Source (optional)"</label>
                                        <input id="ct-source" type="text" bind:value=source placeholder="e.g. tracker tag" class=FIELD />
                                    </div>
                                </div>
                                <div>
                                    <label for="ct-comment" class=CARD_LABEL>"Comment (optional)"</label>
                                    <input id="ct-comment" type="text" bind:value=comment class=FIELD />
                                </div>
                                <div>
                                    <label for="ct-url-seeds" class=CARD_LABEL>"URL seeds (optional, one per line)"</label>
                                    <textarea id="ct-url-seeds" rows="2" placeholder="https://example.org/files/my.movie.2026/" class=format!("{FIELD} font-mono") prop:value=move || url_seeds.get() on:input=move |ev| url_seeds.set(event_target_value(&ev))></textarea>
                                </div>
                                {move || validation.get().or_else(|| submit_error.get().filter(|_| status.get() == "error")).map(|e| view! { <p role="alert" class="text-xs font-medium text-red-600 dark:text-red-400">{e}</p> })}
                                <div class="flex justify-end gap-2 pt-1">
                                    <button type="button" on:click=move |_| on_close.run(()) class=BTN_GREY>"Cancel"</button>
                                    <button type="submit" disabled=move || source_path.get().trim().is_empty() class=BTN_BLUE>"Create Torrent"</button>
                                </div>
                            </form>
                        }
                    >
                        <div class="space-y-4">
                            <div class="flex items-center justify-between">
                                <span class="truncate text-sm font-medium text-foreground" title=move || source_path.get()>{move || source_path.get()}</span>
                                {move || match status.get() {
                                    "finished" => pill("Finished".into(), "green").into_any(),
                                    "failed" => pill("Failed".into(), "red").into_any(),
                                    "error" => pill("Error".into(), "red").into_any(),
                                    _ => pill(task.get().map(|t| s(&t, "status")).filter(|s| !s.is_empty()).unwrap_or_else(|| "Queued".into()), "blue").into_any(),
                                }}
                            </div>
                            <Show when=move || status.get() == "submitting" || status.get() == "polling">
                                {move || {
                                    let p = task.get().and_then(|t| t["progress"].as_f64());
                                    view! {
                                        <div class="h-1.5 w-full rounded-full bg-gray-200 dark:bg-gray-700">
                                            <div class=format!("h-1.5 rounded-full bg-blue-500 transition-all {}", if p.is_none() { "w-1/3 animate-pulse" } else { "" }) style=p.map(|p| format!("width: {}%", (p * 100.0).clamp(0.0, 100.0))).unwrap_or_default()></div>
                                        </div>
                                        <p class="text-xs text-muted-foreground">
                                            {match p { Some(p) => format!("Hashing… {:.0}%", p * 100.0), None => "Waiting for the download client to start hashing…".into() }}
                                            " You can close this dialog — creation continues in the background."
                                        </p>
                                    }
                                }}
                            </Show>
                            {move || (status.get() == "finished").then(|| task.get()).flatten().map(|t| {
                                let id = s(&t, "taskID");
                                view! {
                                    <div class="space-y-2 rounded-lg border border-green-200 bg-green-50 px-4 py-3 text-sm text-green-800 dark:border-green-800 dark:bg-green-900/20 dark:text-green-300">
                                        <p>{if start_seeding.get_untracked() { "Torrent created successfully and added to the download queue." } else { "Torrent created successfully." }}</p>
                                        <a href=format!("/api/qbit/torrentcreator/torrentFile?taskID={}", enc(&id)) download=format!("{id}.torrent") class="inline-flex items-center gap-1.5 rounded-md bg-green-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-green-700">"Download .torrent"</a>
                                    </div>
                                }
                            })}
                            {move || (status.get() == "failed" || status.get() == "error").then(|| view! {
                                <div role="alert" class="rounded-lg border border-red-200 bg-red-50 px-4 py-3 text-sm text-red-700 dark:border-red-800 dark:bg-red-900/20 dark:text-red-400">
                                    {task.get().and_then(|t| t["errorMessage"].as_str().map(str::to_owned)).or(submit_error.get()).unwrap_or_else(|| "Torrent creation failed.".into())}
                                </div>
                            })}
                            <div class="flex justify-end gap-2 pt-1">
                                <button on:click=move |_| on_close.run(()) class=BTN_GREY>{move || if status.get() == "finished" { "Done" } else { "Close" }}</button>
                                <Show when=move || status.get() == "failed" || status.get() == "error">
                                    <button on:click=move |_| { task.set(None); submit_error.set(None); status.set("idle"); } class="rounded-md bg-blue-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-blue-700 focus:outline-none focus:ring-2 focus:ring-blue-500 focus:ring-offset-2">"Try again"</button>
                                </Show>
                            </div>
                        </div>
                    </Show>
                </div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_load_is_not_an_empty_list() {
        assert!(empty_text(0, true, "all").contains("could not be loaded"));
        assert!(empty_text(0, false, "all").starts_with("No torrents. Add"));
        assert!(empty_text(3, true, "paused").contains("paused"));
    }
}
