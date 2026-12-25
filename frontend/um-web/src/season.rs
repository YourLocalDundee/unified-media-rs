//! A show's seasons and story arcs on its TMDB detail page: the reference's `SeasonCard`,
//! `ArcCard`, `EpisodeGrabList` and the admin `SeasonGrabControl` (grab a season or arc pack,
//! pick a release, or queue it episode by episode).

use leptos::portal::Portal;
use leptos::prelude::*;
use serde_json::{json, Value};

use crate::api;
use crate::dialog::focus_trap;
use crate::grab::{n, s, GrabConfirm, GrabTarget, LANGUAGE_OPTIONS};
use crate::icons;
use crate::ui::{bytes, enc};

const AUDIO_LONG: [(&str, &str); 3] = [
    ("any", "Any audio"),
    ("dub", "Dub (dubbed audio)"),
    ("sub", "Sub (subtitled, original audio)"),
];

/// Which episodes a grab covers: a plain season, or an arc's (or one episode's) explicit list.
#[derive(Debug, Clone, PartialEq)]
pub enum GrabScope {
    Season(i64),
    Arc {
        name: String,
        episodes: Vec<(i64, i64)>,
    },
}

fn runtime_minutes(m: Option<i64>) -> Option<String> {
    let m = m.filter(|m| *m > 0)?;
    Some(if m >= 60 {
        format!("{}h {}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    })
}

fn gate_label(g: &str) -> String {
    match g {
        "dead" => "no seeders".into(),
        other => other.to_owned(),
    }
}

/// Seeded first, then by score; the reference's `sortCandidates`.
fn sort_candidates(list: &mut [Value]) {
    list.sort_by(|a, b| {
        let seeded = |x: &Value| i32::from(n(x, "seeders") > 0.0);
        seeded(b).cmp(&seeded(a)).then(
            n(b, "score")
                .partial_cmp(&n(a, "score"))
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
}

/// What an empty list of releases says: still looking, or nothing there.
fn no_candidates(searching: bool) -> &'static str {
    if searching {
        "Searching indexers…"
    } else {
        "No releases found. Try a manual search."
    }
}

/// One row per info hash, the best-seeded; rows without a hash kept as they are.
fn dedupe(list: Vec<Value>) -> Vec<Value> {
    let mut best: Vec<Value> = Vec::new();
    let mut no_hash = Vec::new();
    for c in list {
        let hash = s(&c, "infoHash");
        if hash.is_empty() {
            no_hash.push(c);
            continue;
        }
        match best.iter_mut().find(|b| s(b, "infoHash") == hash) {
            Some(existing) if n(&c, "seeders") > n(existing, "seeders") => *existing = c,
            Some(_) => {}
            None => best.push(c),
        }
    }
    best.extend(no_hash);
    best
}

#[component]
pub fn SeasonGrab(
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
    scope: GrabScope,
    label: String,
    episode_count: Option<i64>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let language = RwSignal::new("en".to_owned());
    let audio = RwSignal::new("any".to_owned());
    let profiles = RwSignal::new(Vec::<Value>::new());
    let profile = RwSignal::new(1i64);
    let ui = RwSignal::new("idle");
    let msg = RwSignal::new(String::new());
    let candidates = RwSignal::new(Vec::<Value>::new());
    let auto_searching = RwSignal::new(false);
    let grabbing_key = RwSignal::new(None::<String>);
    let tab = RwSignal::new("auto");
    let manual_query = RwSignal::new(String::new());
    let manual = RwSignal::new(Vec::<Value>::new());
    let manual_searching = RwSignal::new(false);
    let manual_searched = RwSignal::new(false);
    let manual_error = RwSignal::new(String::new());
    let grab_target = RwSignal::new(None::<GrabTarget>);
    let kind = if matches!(scope, GrabScope::Arc { .. }) {
        "arc"
    } else {
        "season"
    };
    let found = episode_count.unwrap_or(match &scope {
        GrabScope::Arc { episodes, .. } => episodes.len() as i64,
        GrabScope::Season(_) => 0,
    });
    let query_text = match &scope {
        GrabScope::Arc { episodes, .. } => {
            let mut nums: Vec<i64> = episodes
                .iter()
                .map(|(_, e)| *e)
                .filter(|e| *e > 0)
                .collect();
            nums.sort_unstable();
            match (nums.first(), nums.last()) {
                (Some(a), Some(b)) if a == b => format!("{title} {a}"),
                (Some(a), Some(b)) => format!("{title} {a}-{b}"),
                _ => title.clone(),
            }
        }
        GrabScope::Season(n) => format!("{title} S{n:02}"),
    };
    let scope_body = match &scope {
        GrabScope::Arc { name, episodes } => {
            json!({ "arc": { "name": name, "episodes": episodes.iter().map(|(s, e)| json!({ "s": s, "e": e })).collect::<Vec<_>>() } })
        }
        GrabScope::Season(n) => json!({ "seasonNumber": n }),
    };
    let title = StoredValue::new(title);
    let query_text = StoredValue::new(query_text);
    let scope_body = StoredValue::new(scope_body);

    Effect::new(move |_| {
        if open.get() && profiles.with_untracked(|p| p.is_empty()) {
            leptos::task::spawn_local(async move {
                if let Ok(d) = api::get::<Value>("/api/quality-profiles").await {
                    let list = d["profiles"].as_array().cloned().unwrap_or_default();
                    if let Some(first) = list.first() {
                        profile.set(n(first, "id") as i64);
                    }
                    profiles.set(list);
                }
            });
        }
    });
    let post = move |extra: Value| {
        let mut body = json!({
            "tmdbId": tmdb_id, "title": title.get_value(), "year": year,
            "language": language.get_untracked(), "audioMode": audio.get_untracked(),
            "qualityProfileId": profile.get_untracked(),
        });
        for source in [scope_body.get_value(), extra] {
            if let (Value::Object(into), Value::Object(from)) = (&mut body, source) {
                into.extend(from);
            }
        }
        api::post::<Value>("/api/grab/season", body)
    };
    let fail = move |e: api::ApiError| {
        ui.set("error");
        msg.set(if e.message.is_empty() {
            format!("HTTP {}", e.status)
        } else {
            e.message
        });
    };
    let grab_auto = move || {
        ui.set("searching");
        msg.set(String::new());
        let req = post(json!({ "mode": "auto" }));
        leptos::task::spawn_local(async move {
            match req.await {
                Ok(d)
                    if d["result"].as_str() == Some("pending_confirm") && d["itemId"].is_i64() =>
                {
                    let Some(title) = title.try_get_value() else {
                        return;
                    };
                    open.set(false);
                    grab_target.set(Some(GrabTarget {
                        item_id: d["itemId"].as_i64(),
                        tmdb_id,
                        media_type: "tv".into(),
                        title,
                        year,
                        poster_path: None,
                        overview: None,
                        allow_regrab: false,
                    }));
                }
                Ok(d) => fail(api::ApiError {
                    status: 0,
                    message: d["error"]
                        .as_str()
                        .unwrap_or("Unexpected response")
                        .to_owned(),
                }),
                Err(e) => fail(e),
            }
        });
    };
    let grab_episodes = move || {
        ui.set("queuing");
        let req = post(json!({ "mode": "episodes" }));
        leptos::task::spawn_local(async move {
            match req.await {
                Ok(d) => {
                    let queued = d["queued"]
                        .as_i64()
                        .or(d["total"].as_i64())
                        .unwrap_or(found);
                    let failed = d["failed"].as_i64().unwrap_or(0);
                    let packs = d["packsGrabbed"].as_i64().unwrap_or(0);
                    let covered = d["coveredByPacks"].as_i64().unwrap_or(0);
                    let pl = |k: i64, one: &str, many: &str| {
                        if k == 1 {
                            one.to_owned()
                        } else {
                            many.to_owned()
                        }
                    };
                    let pack_line = if packs > 0 {
                        format!(
                            "Grabbed {packs} {} covering {covered} {} (downloading now). ",
                            pl(packs, "pack", "packs"),
                            pl(covered, "episode", "episodes")
                        )
                    } else {
                        String::new()
                    };
                    ui.set("queued");
                    msg.set(format!(
                        "{pack_line}Scheduled {queued} gap episode {}{} — these are queued for the grab cron (runs every 5 min) and are NOT downloading yet. Track progress in Admin → Automation.",
                        pl(queued, "search", "searches"),
                        if failed > 0 { format!(" ({failed} could not be queued)") } else { String::new() }
                    ));
                }
                Err(e) => fail(e),
            }
        });
    };
    let open_chooser = move || {
        ui.set("choosing");
        msg.set(String::new());
        candidates.set(Vec::new());
        auto_searching.set(true);
        tab.set("auto");
        let q = query_text.get_value();
        leptos::task::spawn_local(async move {
            match api::get::<Value>(format!("/api/torrent-search?q={}&type=tv", enc(&q))).await {
                Ok(d) => {
                    let mut list = d["results"].as_array().cloned().unwrap_or_default();
                    sort_candidates(&mut list);
                    candidates.set(list);
                }
                Err(e) => fail(e),
            }
            auto_searching.set(false);
        });
    };
    let run_manual = move || {
        let q = manual_query.get_untracked().trim().to_owned();
        if q.is_empty() || manual_searching.get_untracked() {
            return;
        }
        manual_searching.set(true);
        manual_searched.set(true);
        manual_error.set(String::new());
        leptos::task::spawn_local(async move {
            match api::get::<Value>(format!("/api/torrent-search?q={}&type=tv", enc(&q))).await {
                Ok(d) => {
                    let mut list = dedupe(d["results"].as_array().cloned().unwrap_or_default());
                    sort_candidates(&mut list);
                    manual.set(list);
                }
                Err(e) => {
                    manual.set(Vec::new());
                    manual_error.set(if e.message.is_empty() {
                        format!("HTTP {}", e.status)
                    } else {
                        e.message
                    });
                }
            }
            manual_searching.set(false);
        });
    };
    let grab_chosen = move |c: Value| {
        let key = Some(s(&c, "infoHash"))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| s(&c, "title"));
        grabbing_key.set(Some(key));
        let req = post(
            json!({ "override": { "magnetUrl": c["magnetUrl"], "downloadUrl": c["downloadUrl"], "title": c["title"], "indexerName": c["indexerName"], "infoHash": c["infoHash"] } }),
        );
        leptos::task::spawn_local(async move {
            match req.await {
                Ok(d) => {
                    ui.set("grabbed");
                    msg.set(match d["release"].as_object() {
                        Some(r) => format!(
                            "{} · {}",
                            r.get("title").and_then(Value::as_str).unwrap_or_default(),
                            r.get("indexer").and_then(Value::as_str).unwrap_or_default()
                        ),
                        None => "Sent to your download client.".into(),
                    });
                }
                Err(e) => fail(e),
            }
            grabbing_key.set(None);
        });
    };
    let table = move |list: Vec<Value>, mark_auto: bool| {
        let auto_hashes: Vec<String> = if mark_auto {
            candidates
                .get_untracked()
                .iter()
                .map(|c| s(c, "infoHash"))
                .filter(|h| !h.is_empty())
                .collect()
        } else {
            Vec::new()
        };
        view! {
            <div class="max-h-72 overflow-y-auto rounded border border-zinc-800">
                <table class="w-full text-left text-xs">
                    <thead class="sticky top-0 bg-zinc-900">
                        <tr class="border-b border-zinc-800 text-zinc-500">
                            <th class="py-1.5 px-2 font-medium">"Release"</th>
                            <th class="py-1.5 px-2 font-medium text-right">"Seeds"</th>
                            <th class="py-1.5 px-2 font-medium text-right">"Size"</th>
                            <th class="py-1.5 px-2 font-medium text-right">"Score"</th>
                            <th class="py-1.5 px-2 font-medium text-right"></th>
                        </tr>
                    </thead>
                    <tbody>
                        {list.into_iter().map(|c| {
                            let key = Some(s(&c, "infoHash")).filter(|h| !h.is_empty()).unwrap_or_else(|| s(&c, "title"));
                            let in_auto = auto_hashes.contains(&s(&c, "infoHash")) && !s(&c, "infoHash").is_empty();
                            let gates: Vec<String> = c["gates"].as_array().map(|g| g.iter().filter_map(|x| x.as_str().map(gate_label)).collect()).unwrap_or_default();
                            let audio_mode = s(&c, "audioMode");
                            let upscale = s(&c, "upscaleWarning");
                            let seeds = n(&c, "seeders") as i64;
                            let busy_key2 = key.clone();
                            let c2 = c.clone();
                            view! {
                                <tr class="border-b border-zinc-800/60 hover:bg-zinc-800/40">
                                    <td class="py-1.5 px-2 text-zinc-300 max-w-sm">
                                        <span class="line-clamp-2">{s(&c, "title")}</span>
                                        {in_auto.then(|| view! { <span class="ml-1 align-middle rounded bg-zinc-800 px-1 py-0.5 text-[10px] text-zinc-500" title="Also in the auto candidate list">"in Auto"</span> })}
                                        {gates.into_iter().map(|g| view! { <span class="ml-1 align-middle rounded bg-amber-900/50 light:bg-amber-100 px-1 py-0.5 text-[10px] text-amber-300 light:text-amber-800" title="Auto-pick would skip this release for this reason; you can still grab it manually.">{g}</span> }).collect_view()}
                                        {(!audio_mode.is_empty()).then(|| view! {
                                            <span class=format!("ml-1 align-middle rounded px-1 py-0.5 text-[10px] {}", if audio_mode == "dub" { "bg-sky-900/60 light:bg-sky-100 text-sky-300 light:text-sky-800" } else { "bg-amber-900/50 light:bg-amber-100 text-amber-300 light:text-amber-800" })>{if audio_mode == "dub" { "Dub" } else { "Sub" }}</span>
                                        })}
                                        {(!upscale.is_empty()).then(|| view! { <span class="ml-1 align-middle rounded bg-orange-900/50 light:bg-orange-100 px-1 py-0.5 text-[10px] text-orange-300 light:text-orange-800" title=upscale.clone()>"⚠ fake 4K?"</span> })}
                                    </td>
                                    <td class="py-1.5 px-2 text-right">
                                        {if seeds > 0 { view! { <span class="text-zinc-400">{seeds}</span> }.into_any() } else { view! { <span class="text-red-400 light:text-red-700" title="0 seeds — dead">"0 ⚠"</span> }.into_any() }}
                                    </td>
                                    <td class="py-1.5 px-2 text-right text-zinc-500">{bytes(n(&c, "size"))}</td>
                                    <td class="py-1.5 px-2 text-right text-zinc-400">{n(&c, "score").round()}</td>
                                    <td class="py-1.5 px-2 text-right">
                                        <button
                                            on:click=move |_| grab_chosen(c2.clone())
                                            disabled=move || grabbing_key.get().is_some()
                                            class="rounded bg-sky-700 px-2 py-0.5 text-xs font-medium text-white hover:bg-sky-600 disabled:opacity-50"
                                        >
                                            {move || if grabbing_key.get().as_deref() == Some(busy_key2.as_str()) { "…" } else { "Grab" }}
                                        </button>
                                    </td>
                                </tr>
                            }
                        }).collect_view()}
                    </tbody>
                </table>
            </div>
        }
    };
    let busy = move || ui.get() == "searching" || ui.get() == "queuing";
    let select_class = "rounded-md bg-zinc-800 px-2 py-1.5 text-sm text-zinc-100 outline-none focus:ring-1 focus:ring-sky-600";
    let label = StoredValue::new(label);

    view! {
        {move || grab_target.get().map(|t| view! { <GrabConfirm target=t on_close=Callback::new(move |_| grab_target.set(None)) /> })}
        <button
            type="button"
            on:click=move |_| {
                ui.set("idle");
                msg.set(String::new());
                candidates.set(Vec::new());
                manual.set(Vec::new());
                manual_searched.set(false);
                manual_error.set(String::new());
                tab.set("auto");
                manual_query.set(title.get_value());
                open.set(true);
            }
            class="mt-1 inline-flex w-full items-center justify-center gap-1 rounded bg-zinc-800 px-2 py-1 text-[11px] font-medium text-zinc-200 hover:bg-zinc-700 transition-colors"
        >
            {icons::download("h-3 w-3")} " Grab"
        </button>
        <Show when=move || open.get()>
            <Portal>
            <div class="site-pages fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4" on:click=move |_| open.set(false)>
                <div
                    use:focus_trap=Callback::new(move |_| open.set(false))
                    role="dialog"
                    aria-modal="true"
                    aria-labelledby="season-grab-title"
                    on:click=|ev| ev.stop_propagation()
                    class=move || format!("w-full {} rounded-xl border border-zinc-700 bg-zinc-900 p-5 shadow-2xl", if ui.get() == "choosing" { "max-w-2xl" } else { "max-w-sm" })
                >
                    <div class="mb-4 flex items-start justify-between">
                        <div>
                            <h2 id="season-grab-title" class="text-base font-semibold text-zinc-100">{format!("Grab {kind}")}</h2>
                            <p class="mt-0.5 text-xs text-zinc-400 line-clamp-1">{format!("{} — {}", title.get_value(), label.get_value())}</p>
                        </div>
                        <button on:click=move |_| open.set(false) class="text-zinc-500 hover:text-zinc-300" aria-label="Close">{icons::x("h-5 w-5")}</button>
                    </div>
                    <div class="flex flex-col gap-3">
                        <label class="flex flex-col gap-1 text-xs text-zinc-400">
                            "Language"
                            <select on:change=move |ev| language.set(event_target_value(&ev)) disabled=busy class=select_class>
                                {LANGUAGE_OPTIONS.iter().map(|(v, l)| view! { <option value=*v selected=move || language.get() == *v>{*l}</option> }).collect_view()}
                            </select>
                        </label>
                        <label class="flex flex-col gap-1 text-xs text-zinc-400">
                            "Audio"
                            <select on:change=move |ev| audio.set(event_target_value(&ev)) disabled=busy class=select_class>
                                {AUDIO_LONG.iter().map(|(v, l)| view! { <option value=*v selected=move || audio.get() == *v>{*l}</option> }).collect_view()}
                            </select>
                        </label>
                        <label class="flex flex-col gap-1 text-xs text-zinc-400">
                            "Quality profile"
                            <select on:change=move |ev| profile.set(event_target_value(&ev).parse().unwrap_or(1)) disabled=move || busy() || profiles.get().is_empty() class=select_class>
                                {move || {
                                    let list = profiles.get();
                                    if list.is_empty() {
                                        view! { <option value="1">"Any"</option> }.into_any()
                                    } else {
                                        list.into_iter().map(|p| { let id = n(&p, "id") as i64; view! { <option value=id selected=move || profile.get() == id>{s(&p, "name")}</option> } }).collect_view().into_any()
                                    }
                                }}
                            </select>
                        </label>
                    </div>
                    <div class="mt-4">
                        {move || match ui.get() {
                            "grabbed" => view! { <p class="flex items-start gap-1.5 rounded-md bg-green-900/40 light:bg-green-100 px-3 py-2 text-xs text-green-300 light:text-green-800">{icons::check("mt-0.5 h-3.5 w-3.5 shrink-0")} {format!(" Sent to your download client — downloading now. {}", msg.get())}</p> }.into_any(),
                            "queued" => view! { <p class="rounded-md bg-sky-900/40 light:bg-sky-100 px-3 py-2 text-xs text-sky-300 light:text-sky-800">{msg.get()}</p> }.into_any(),
                            "error" => view! {
                                <div class="flex flex-col gap-2">
                                    <p class="rounded-md bg-red-900/40 light:bg-red-100 px-3 py-2 text-xs text-red-300 light:text-red-800">{let m = msg.get(); if m.is_empty() { "Something went wrong.".to_owned() } else { m }}</p>
                                    <button type="button" on:click=move |_| ui.set("idle") class="w-full rounded-md bg-zinc-700 px-4 py-2 text-sm font-medium text-white light:text-foreground hover:bg-zinc-600">"Try again"</button>
                                </div>
                            }
                                .into_any(),
                            "choosing" => view! {
                                <div class="flex flex-col gap-2">
                                    <div class="flex gap-1 rounded-md bg-zinc-800 p-0.5 text-xs">
                                        <button type="button" on:click=move |_| tab.set("auto") class=move || format!("flex-1 rounded px-2 py-1 font-medium transition-colors {}", if tab.get() == "auto" { "bg-zinc-700 text-zinc-100" } else { "text-zinc-400 hover:text-zinc-200" })>
                                            {move || { let c = candidates.get().len(); if c > 0 { format!("Auto candidates ({c})") } else { "Auto candidates".into() } }}
                                        </button>
                                        <button type="button" on:click=move |_| tab.set("manual") class=move || format!("flex-1 rounded px-2 py-1 font-medium transition-colors {}", if tab.get() == "manual" { "bg-zinc-700 text-zinc-100" } else { "text-zinc-400 hover:text-zinc-200" })>
                                            {move || if manual_searched.get() { format!("Manual search ({})", manual.get().len()) } else { "Manual search".into() }}
                                        </button>
                                    </div>
                                    {move || if tab.get() == "auto" {
                                        let list = candidates.get();
                                        if list.is_empty() { view! { <p class="rounded-md bg-zinc-800 px-3 py-2 text-xs text-zinc-400">{no_candidates(auto_searching.get())}</p> }.into_any() } else { table(list, false).into_any() }
                                    } else {
                                        view! {
                                            <div class="flex flex-col gap-2">
                                                <form class="flex gap-2" on:submit=move |ev| { ev.prevent_default(); run_manual(); }>
                                                    <input type="text" bind:value=manual_query placeholder="Search indexers (release group, uploader, batch name…)" class="flex-1 rounded-md bg-zinc-800 px-2 py-1.5 text-sm text-zinc-100 outline-none focus:ring-1 focus:ring-sky-600" />
                                                    <button type="submit" disabled=move || manual_searching.get() || manual_query.get().trim().is_empty() class="inline-flex items-center gap-1 rounded-md bg-sky-700 px-3 py-1.5 text-sm font-medium text-white hover:bg-sky-600 disabled:opacity-50">
                                                        {move || if manual_searching.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::search("h-4 w-4").into_any() }}
                                                        "Search"
                                                    </button>
                                                </form>
                                                {move || (!manual_error.get().is_empty()).then(|| view! { <p class="rounded-md bg-red-900/40 light:bg-red-100 px-3 py-2 text-xs text-red-300 light:text-red-800">{manual_error.get()}</p> })}
                                                {move || if manual_searching.get() {
                                                    view! { <p class="rounded-md bg-zinc-800 px-3 py-2 text-xs text-zinc-400">"Searching indexers…"</p> }.into_any()
                                                } else if manual_searched.get() {
                                                    let list = manual.get();
                                                    if list.is_empty() { view! { <p class="rounded-md bg-zinc-800 px-3 py-2 text-xs text-zinc-400">{format!("No releases found for “{}”.", manual_query.get_untracked())}</p> }.into_any() } else { table(list, true).into_any() }
                                                } else {
                                                    view! { <p class="rounded-md bg-zinc-800 px-3 py-2 text-xs text-zinc-400">"Type a query and search to find releases the auto list missed."</p> }.into_any()
                                                }}
                                            </div>
                                        }
                                            .into_any()
                                    }}
                                </div>
                            }
                                .into_any(),
                            _ => view! {
                                <div class="flex flex-col gap-2">
                                    <button on:click=move |_| grab_auto() disabled=busy class="flex w-full items-center justify-center gap-2 rounded-md bg-sky-700 px-4 py-2 text-sm font-medium text-white hover:bg-sky-600 disabled:opacity-60">
                                        {move || (ui.get() == "searching").then(|| icons::loader2("h-4 w-4 animate-spin"))}
                                        {move || if ui.get() == "searching" { "Preparing…".to_owned() } else { format!("Grab {kind} pack") }}
                                    </button>
                                    <button on:click=move |_| open_chooser() disabled=busy class="w-full rounded-md bg-zinc-700 px-4 py-2 text-sm font-medium text-white light:text-foreground hover:bg-zinc-600 disabled:opacity-60">"Choose release (interactive)"</button>
                                    <button on:click=move |_| grab_episodes() disabled=busy class="flex w-full items-center justify-center gap-2 rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-60">
                                        {move || (ui.get() == "queuing").then(|| icons::loader2("h-4 w-4 animate-spin"))}
                                        {move || if ui.get() == "queuing" { "Queuing episodes…" } else { "Grab episode by episode" }}
                                    </button>
                                </div>
                            }
                                .into_any(),
                        }}
                    </div>
                </div>
            </div>
            </Portal>
        </Show>
    }
}

/// One episode as the season and arc lists show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    pub season: i64,
    pub episode: i64,
    pub name: Option<String>,
    pub air_date: Option<String>,
    pub still_path: Option<String>,
    pub overview: Option<String>,
    pub runtime: Option<i64>,
    pub vote_average: Option<f64>,
}

impl Episode {
    pub fn from_json(season: i64, v: &Value) -> Self {
        let text = |k: &str| v[k].as_str().map(str::to_owned).filter(|t| !t.is_empty());
        Self {
            season: v["s"].as_i64().unwrap_or(season),
            episode: v["e"].as_i64().or(v["episodeNumber"].as_i64()).unwrap_or(0),
            name: text("name"),
            air_date: text("airDate"),
            still_path: text("stillPath"),
            overview: text("overview"),
            runtime: v["runtime"].as_i64(),
            vote_average: v["voteAverage"].as_f64(),
        }
    }
}

#[component]
pub fn EpisodeGrabList(
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
    episodes: Vec<Episode>,
    is_admin: bool,
) -> impl IntoView {
    if episodes.is_empty() {
        return view! { <p class="text-[10px] text-zinc-500">"No episode data from TMDB for this scope."</p> }.into_any();
    }
    episodes
        .into_iter()
        .map(|ep| {
            let label = format!("S{}E{}", ep.season, ep.episode);
            let full = format!("{label}{}", ep.name.as_ref().map(|n| format!(" — {n}")).unwrap_or_default());
            let meta = format!(
                "{}{}{}",
                ep.air_date.clone().unwrap_or_else(|| "Unaired".into()),
                runtime_minutes(ep.runtime).map(|r| format!(" · {r}")).unwrap_or_default(),
                ep.vote_average.filter(|v| *v > 0.0).map(|v| format!(" · ★ {v:.1}")).unwrap_or_default()
            );
            view! {
                <div class="flex gap-2 rounded bg-zinc-950/50 p-1.5">
                    <div class="relative h-12 w-20 shrink-0 overflow-hidden rounded bg-zinc-800">
                        {match ep.still_path.clone() {
                            Some(p) => view! { <img src=format!("https://image.tmdb.org/t/p/w300{p}") alt=ep.name.clone().unwrap_or_else(|| label.clone()) loading="lazy" class="absolute inset-0 h-full w-full object-cover" /> }.into_any(),
                            None => view! { <div class="flex h-full w-full items-center justify-center text-[9px] text-zinc-600">"No Image"</div> }.into_any(),
                        }}
                    </div>
                    <div class="min-w-0 flex-1">
                        <p class="text-[11px] font-medium text-zinc-200 line-clamp-1">{full.clone()}</p>
                        <p class="text-[9px] text-zinc-500">{meta}</p>
                        {ep.overview.clone().map(|o| view! { <p class="text-[10px] text-zinc-400 line-clamp-2 mt-0.5">{o}</p> })}
                        {is_admin.then(|| view! {
                            <div class="mt-1 max-w-[140px]">
                                <SeasonGrab
                                    tmdb_id=tmdb_id
                                    title=title.clone()
                                    year=year
                                    scope=GrabScope::Arc { name: label.clone(), episodes: vec![(ep.season, ep.episode)] }
                                    label=full.clone()
                                    episode_count=Some(1)
                                />
                            </div>
                        })}
                    </div>
                </div>
            }
        })
        .collect_view()
        .into_any()
}

/// A TMDB season tile, with its episodes on demand and the admin grab.
#[component]
pub fn SeasonCard(
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
    season: Value,
    is_admin: bool,
) -> impl IntoView {
    let number = n(&season, "seasonNumber") as i64;
    let name = season["name"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Season {number}"));
    let count = season["episodeCount"].as_i64();
    let air = season["airDate"]
        .as_str()
        .map(|d| d.chars().take(4).collect::<String>());
    let poster = season["posterPath"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(|p| format!("https://image.tmdb.org/t/p/w185{p}"));
    let expanded = RwSignal::new(false);
    let episodes = RwSignal::new(None::<Vec<Episode>>);
    let loading = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let toggle = move || {
        if expanded.get_untracked() {
            expanded.set(false);
            return;
        }
        expanded.set(true);
        if episodes.get_untracked().is_some() || loading.get_untracked() {
            return;
        }
        loading.set(true);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            match api::get::<Value>(format!("/api/tmdb/tv/{tmdb_id}/season/{number}")).await {
                Ok(d) => episodes.set(Some(
                    d["episodes"]
                        .as_array()
                        .map(|l| l.iter().map(|e| Episode::from_json(number, e)).collect())
                        .unwrap_or_default(),
                )),
                Err(_) => error.set("Could not load episodes.".into()),
            }
            loading.set(false);
        });
    };
    let title = StoredValue::new(title);
    let name_s = StoredValue::new(name.clone());
    view! {
        <div class="flex flex-col overflow-hidden rounded-lg bg-zinc-900 ring-1 ring-white/5">
            <div class="relative aspect-[2/3] w-full bg-zinc-800">
                {match poster {
                    Some(src) => view! { <img src=src alt=name.clone() loading="lazy" class="absolute inset-0 h-full w-full object-cover" /> }.into_any(),
                    None => view! { <div class="flex h-full w-full items-center justify-center text-zinc-400 text-xs">"No Image"</div> }.into_any(),
                }}
            </div>
            <div class="p-2">
                <p class="text-xs font-semibold text-white light:text-foreground line-clamp-1">{name.clone()}</p>
                {count.filter(|c| *c > 0).map(|c| view! { <p class="text-[10px] text-zinc-400 mt-0.5">{format!("{c} episodes")}</p> })}
                {air.map(|y| view! { <p class="text-[10px] text-zinc-500">{y}</p> })}
                {(number > 0).then(|| view! {
                    <button type="button" on:click=move |_| toggle() class="mt-1 inline-flex w-full items-center justify-center gap-1 rounded bg-zinc-800 px-2 py-1 text-[11px] font-medium text-zinc-300 hover:bg-zinc-700 transition-colors">
                        {move || if expanded.get() { icons::chevron_up("h-3 w-3").into_any() } else { icons::chevron_down("h-3 w-3").into_any() }}
                        "Episodes"
                    </button>
                })}
                {(is_admin && number > 0).then(|| view! {
                    <SeasonGrab tmdb_id=tmdb_id title=title.get_value() year=year scope=GrabScope::Season(number) label=name_s.get_value() episode_count=count />
                })}
            </div>
            <Show when=move || expanded.get()>
                <div class="border-t border-white/5 p-2 flex flex-col gap-2">
                    <Show when=move || loading.get()><p class="text-[10px] text-zinc-500">"Loading episodes…"</p></Show>
                    {move || (!error.get().is_empty()).then(|| view! { <p class="text-[10px] text-red-400 light:text-red-700">{error.get()}</p> })}
                    {move || episodes.get().map(|eps| view! { <EpisodeGrabList tmdb_id=tmdb_id title=title.get_value() year=year episodes=eps is_admin=is_admin /> })}
                </div>
            </Show>
        </div>
    }
}

/// A TMDB story arc, its episodes, and the admin grab of just that range.
#[component]
pub fn ArcCard(
    tmdb_id: i64,
    title: String,
    year: Option<i64>,
    arc: Value,
    is_admin: bool,
) -> impl IntoView {
    let name = s(&arc, "name");
    let episodes: Vec<Episode> = arc["episodes"]
        .as_array()
        .map(|l| l.iter().map(|e| Episode::from_json(0, e)).collect())
        .unwrap_or_default();
    let mut nums: Vec<i64> = episodes
        .iter()
        .map(|e| e.episode)
        .filter(|e| *e > 0)
        .collect();
    nums.sort_unstable();
    let range = match (nums.first(), nums.last()) {
        (Some(a), Some(b)) if a == b => Some(format!("Ep {a}")),
        (Some(a), Some(b)) => Some(format!("Eps {a}–{b}")),
        _ => None,
    };
    let count = arc["episodeCount"]
        .as_i64()
        .unwrap_or(episodes.len() as i64);
    let expanded = RwSignal::new(false);
    let scope = GrabScope::Arc {
        name: name.clone(),
        episodes: episodes.iter().map(|e| (e.season, e.episode)).collect(),
    };
    let episodes = StoredValue::new(episodes);
    let title = StoredValue::new(title);
    view! {
        <div class="flex flex-col justify-between overflow-hidden rounded-lg bg-zinc-900 p-3 ring-1 ring-white/5">
            <div>
                <p class="text-xs font-semibold text-white light:text-foreground line-clamp-2">{name.clone()}</p>
                <p class="mt-0.5 text-[10px] text-zinc-400">{format!("{count} episodes{}", range.map(|r| format!(" · {r}")).unwrap_or_default())}</p>
            </div>
            <button type="button" on:click=move |_| expanded.update(|v| *v = !*v) class="mt-2 inline-flex w-full items-center justify-center gap-1 rounded bg-zinc-800 px-2 py-1 text-[11px] font-medium text-zinc-300 hover:bg-zinc-700 transition-colors">
                {move || if expanded.get() { icons::chevron_up("h-3 w-3").into_any() } else { icons::chevron_down("h-3 w-3").into_any() }}
                "Episodes"
            </button>
            {is_admin.then(|| view! { <SeasonGrab tmdb_id=tmdb_id title=title.get_value() year=year scope=scope label=name episode_count=Some(count) /> })}
            <Show when=move || expanded.get()>
                <div class="mt-2 border-t border-white/5 pt-2 flex flex-col gap-2">
                    <EpisodeGrabList tmdb_id=tmdb_id title=title.get_value() year=year episodes=episodes.get_value() is_admin=is_admin />
                </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_answer_does_not_say_it_is_still_searching() {
        assert!(no_candidates(true).starts_with("Searching"));
        assert!(no_candidates(false).starts_with("No releases found"));
    }
}
