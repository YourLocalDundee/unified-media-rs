//! Asking for a title: the reference's `RequestOptions` (retention, auto-grab or pick a release,
//! language, audio and quality profile) and the `SeriesScopeModal` a show's auto-grab opens.

use std::collections::{BTreeMap, BTreeSet};

use leptos::portal::Portal;
use leptos::prelude::*;
use serde_json::{json, Value};

use crate::api;
use crate::dialog::focus_trap;
use crate::grab::{n, s, GrabConfirm, GrabTarget, TorrentPick, LANGUAGE_OPTIONS};

const AUDIO_LONG: [(&str, &str); 3] = [
    ("any", "Any audio"),
    ("dub", "Dub (dubbed audio)"),
    ("sub", "Sub (subtitled, original audio)"),
];

/// What part of a show to request.
#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub kind: &'static str,
    pub seasons: Vec<i64>,
    pub episodes: Vec<(i64, i64)>,
    pub monitor_future: bool,
}

fn this_year() -> i64 {
    crate::ui::date(crate::ui::now_ms())
        .rsplit(' ')
        .next()
        .and_then(|y| y.parse().ok())
        .unwrap_or(0)
}

fn spinner() -> impl IntoView {
    view! {
        <svg class="animate-spin h-3.5 w-3.5" viewBox="0 0 24 24" fill="none">
            <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
            <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8v8H4z" />
        </svg>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
pub fn RequestOptions(
    tmdb_id: i64,
    #[prop(into)] media_type: String,
    #[prop(into)] title: String,
    year: Option<i64>,
    poster_path: Option<String>,
    overview: Option<String>,
    #[prop(optional)] existing_status: Option<String>,
    #[prop(optional)] existing_type: Option<String>,
    #[prop(optional)] compact: bool,
) -> impl IntoView {
    let is_old = year.is_some_and(|y| y < this_year());
    let is_tv = media_type == "tv";
    let ui = RwSignal::new("idle");
    let status = RwSignal::new(existing_status);
    let kind = RwSignal::new(existing_type);
    let error = RwSignal::new(String::new());
    let retention = RwSignal::new(if is_old { "quick" } else { "longterm" });
    let language = RwSignal::new("any".to_owned());
    let audio = RwSignal::new("any".to_owned());
    let profile = RwSignal::new(None::<i64>);
    let profiles = RwSignal::new(Vec::<Value>::new());
    let grab_target = RwSignal::new(None::<GrabTarget>);
    let target = StoredValue::new(GrabTarget {
        item_id: None,
        tmdb_id,
        media_type: media_type.clone(),
        title: title.clone(),
        year,
        poster_path: poster_path.clone(),
        overview: overview.clone(),
        allow_regrab: false,
    });
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            leptos::task::spawn_local(async move {
                if let Ok(d) = api::get::<Value>("/api/automation/profiles").await {
                    profiles.set(d["profiles"].as_array().cloned().unwrap_or_default());
                    if let Some(id) = d["defaultProfileId"].as_i64() {
                        profile.set(Some(id));
                    }
                }
            });
        }
    });

    let submit = move |scope: Option<Scope>| {
        ui.set("loading");
        error.set(String::new());
        let t = target.get_value();
        let ret = retention.get_untracked();
        let mut body = json!({
            "tmdbId": t.tmdb_id, "mediaType": t.media_type, "title": t.title, "year": t.year,
            "posterPath": t.poster_path, "overview": t.overview,
            "requestType": ret, "requestMethod": "auto-pick",
            "language": language.get_untracked(), "audioMode": audio.get_untracked(),
            "quality_profile_id": profile.get_untracked(),
        });
        if let Some(scope) = scope {
            body["scopeType"] = json!(scope.kind);
            if scope.kind == "seasons" {
                body["scopeSeasons"] = json!(scope.seasons);
            }
            if scope.kind == "episodes" {
                body["scopeEpisodes"] = json!(scope
                    .episodes
                    .iter()
                    .map(|(s, e)| json!({ "s": s, "e": e }))
                    .collect::<Vec<_>>());
            }
            body["monitorFuture"] = json!(scope.monitor_future);
        }
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/requests", body).await {
                Ok(answer) => {
                    status.set(Some(
                        answer["status"].as_str().unwrap_or("pending").to_owned(),
                    ));
                    kind.set(Some(ret.to_owned()));
                    ui.set("idle");
                    if let (Some(item_id), Some(target)) =
                        (answer["itemId"].as_i64(), target.try_get_value())
                    {
                        grab_target.set(Some(GrabTarget {
                            item_id: Some(item_id),
                            ..target
                        }));
                    }
                }
                Err(err) if err.status == 409 => {
                    status.set(Some("pending".into()));
                    kind.set(Some(ret.to_owned()));
                    ui.set("idle");
                }
                Err(err) if err.status == 429 => {
                    error.set(if err.message.is_empty() {
                        "48hr limit reached. Try Long-term.".into()
                    } else {
                        err.message
                    });
                    ui.set("error");
                }
                Err(err) => {
                    error.set(if err.message.is_empty() {
                        format!("HTTP {}", err.status)
                    } else {
                        err.message
                    });
                    ui.set("error");
                }
            }
        });
    };

    let sz = if compact {
        "px-2 py-1 text-xs"
    } else {
        "px-3 py-2 text-sm"
    };
    let rnd = if compact { "rounded" } else { "rounded-lg" };
    let loading = move || ui.get() == "loading";
    let toggle = move |active: bool, on: &'static str| {
        format!(
            "{rnd} {sz} font-medium transition-colors {}",
            if active {
                on
            } else {
                "bg-zinc-800 text-zinc-400 hover:bg-zinc-700"
            }
        )
    };

    let body = move || {
        if let Some(st) = status.get().filter(|s| s != "declined" && s != "expired") {
            let (label, colour) = match st.as_str() {
                "approved" => (
                    "Approved",
                    "bg-blue-900/60 light:bg-blue-100 text-blue-300 light:text-blue-800",
                ),
                "available" => (
                    "Available",
                    "bg-green-900/60 light:bg-green-100 text-green-300 light:text-green-800",
                ),
                _ => ("Requested", "bg-zinc-700 text-zinc-400"),
            };
            let shape = if compact {
                "rounded px-2 py-0.5 text-xs"
            } else {
                "rounded-lg px-3 py-2 text-sm"
            };
            return view! {
                <div class="flex flex-col gap-0.5">
                    <span class=format!("inline-flex items-center {shape} font-medium {colour} cursor-default select-none")>{label}</span>
                    {kind.get().map(|k| view! {
                        <span class=format!("text-[10px] {}", if k == "quick" { "text-amber-400 light:text-amber-800" } else { "text-blue-400 light:text-blue-700" })>
                            {if k == "quick" { "48hr (auto-delete)" } else { "Long-term" }}
                        </span>
                    })}
                </div>
            }
                .into_any();
        }
        if ui.get() == "error" {
            return view! {
                <div class="flex flex-col gap-1.5">
                    <span class="text-[10px] text-red-400 light:text-red-700">{error.get()}</span>
                    <button on:click=move |_| ui.set("idle") class=format!("inline-flex items-center {rnd} {sz} font-medium bg-zinc-800 text-zinc-300 hover:bg-zinc-700")>"Try again"</button>
                </div>
            }
                .into_any();
        }
        view! {
            {move || (ui.get() == "scoping").then(|| view! {
                <SeriesScope
                    tmdb_id=tmdb_id
                    title=target.with_value(|t| t.title.clone())
                    on_confirm=Callback::new(move |scope: Scope| { ui.set("idle"); submit(Some(scope)); })
                    on_close=Callback::new(move |_| ui.set("idle"))
                />
            })}
            {move || (ui.get() == "picking").then(|| view! {
                <TorrentPick
                    target=target.get_value()
                    default_language=language.get_untracked()
                    default_audio=audio.get_untracked()
                    default_retention=retention.get_untracked().to_owned()
                    on_close=Callback::new(move |_| ui.set("idle"))
                    on_picked=Callback::new(move |(st, k): (String, String)| { status.set(Some(st)); kind.set(Some(k)); ui.set("idle"); })
                />
            })}
            <div class="flex flex-col gap-2">
                <div class="flex flex-col gap-1">
                    {(!compact).then(|| view! { <span class="text-[10px] text-zinc-500 uppercase tracking-wider">"Retention"</span> })}
                    <div class="flex gap-1">
                        {is_old.then(|| view! {
                            <button on:click=move |_| retention.set("quick") disabled=loading class=move || toggle(retention.get() == "quick", "bg-amber-900 text-amber-300 ring-1 ring-amber-600") title="Auto-deleted 48h after it appears in your library.">"48hr"</button>
                        })}
                        <button on:click=move |_| retention.set("longterm") disabled=loading class=move || toggle(retention.get() == "longterm", "bg-blue-900/60 light:bg-blue-100 text-blue-300 light:text-blue-800 ring-1 ring-blue-700") title="Stays until manually removed.">
                            {if is_old { "Long-term" } else { "+ Request" }}
                        </button>
                    </div>
                </div>
                <div class="flex flex-col gap-1">
                    {(!compact).then(|| view! { <span class="text-[10px] text-zinc-500 uppercase tracking-wider">"Method"</span> })}
                    <div class="flex gap-1.5">
                        <button
                            on:click=move |_| if is_tv { ui.set("scoping") } else { submit(None) }
                            disabled=loading
                            class=format!("inline-flex items-center gap-1.5 {rnd} {sz} font-medium bg-zinc-800 text-white light:text-foreground hover:bg-zinc-700 transition-colors disabled:opacity-50")
                            title=if is_tv { "Choose scope (full series, seasons, or episodes), then auto-grab." } else { "Auto-grab immediately, no approval needed." }
                        >
                            {move || loading().then(spinner)}
                            {move || if loading() { "Requesting…" } else { "Auto-grab" }}
                        </button>
                        <button
                            on:click=move |_| ui.set("picking")
                            disabled=loading
                            class=format!("inline-flex items-center gap-1.5 {rnd} {sz} font-medium bg-zinc-800 text-zinc-300 hover:bg-zinc-700 transition-colors disabled:opacity-50")
                            title="Search indexers and hand-pick a specific release. Always goes to admin queue."
                        >
                            <svg class="h-3.5 w-3.5 shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="2">
                                <circle cx="11" cy="11" r="8" />
                                <path stroke-linecap="round" d="M21 21l-4.35-4.35" />
                            </svg>
                            "Pick release"
                        </button>
                    </div>
                </div>
                {(!compact).then(|| view! {
                    <div class="flex items-center gap-1.5">
                        <span class="text-[10px] text-zinc-500">"Language:"</span>
                        <select on:change=move |ev| language.set(event_target_value(&ev)) class="rounded px-1.5 py-0.5 text-[10px] bg-zinc-900 border border-zinc-700 text-zinc-300 focus:outline-none">
                            {LANGUAGE_OPTIONS.iter().map(|(v, l)| view! { <option value=*v selected=move || language.get() == *v>{*l}</option> }).collect_view()}
                        </select>
                    </div>
                })}
                {(!compact && is_tv).then(|| view! {
                    <div class="flex items-center gap-1.5">
                        <span class="text-[10px] text-zinc-500">"Audio:"</span>
                        <select on:change=move |ev| audio.set(event_target_value(&ev)) class="rounded px-1.5 py-0.5 text-[10px] bg-zinc-900 border border-zinc-700 text-zinc-300 focus:outline-none">
                            {AUDIO_LONG.iter().map(|(v, l)| view! { <option value=*v selected=move || audio.get() == *v>{*l}</option> }).collect_view()}
                        </select>
                    </div>
                })}
                {move || (!compact && !profiles.get().is_empty()).then(|| {
                    let list = profiles.get();
                    let (shared, mine): (Vec<Value>, Vec<Value>) = list.into_iter().partition(|p| p["user_id"].is_null());
                    let option = move |p: Value| {
                        let id = n(&p, "id") as i64;
                        view! { <option value=id selected=move || profile.get() == Some(id)>{s(&p, "name")}</option> }
                    };
                    view! {
                        <div class="flex items-center gap-1.5">
                            <span class="text-[10px] text-zinc-500">"Quality:"</span>
                            <select
                                on:change=move |ev| profile.set(event_target_value(&ev).parse().ok())
                                class="rounded px-1.5 py-0.5 text-[10px] bg-zinc-900 border border-zinc-700 text-zinc-300 focus:outline-none"
                            >
                                <option value="" selected=move || profile.get().is_none()>"Any (default)"</option>
                                {(!shared.is_empty()).then(|| view! { <optgroup label="Shared">{shared.into_iter().map(option).collect_view()}</optgroup> })}
                                {(!mine.is_empty()).then(|| view! { <optgroup label="My Profiles">{mine.into_iter().map(option).collect_view()}</optgroup> })}
                            </select>
                        </div>
                    }
                })}
                {(!compact).then(|| view! {
                    <span class="text-[10px] text-zinc-500">
                        {move || if retention.get() == "quick" { "48hr + auto-grab = immediate · Pick release always queues" } else { "Long-term always needs admin approval" }}
                    </span>
                })}
            </div>
        }
            .into_any()
    };
    // Beside the body, not inside it: a request that was just made turns the body into its status
    // badge, and the confirmation has to outlive that.
    view! {
        {move || grab_target.get().map(|t| view! { <GrabConfirm target=t on_close=Callback::new(move |_| grab_target.set(None)) /> })}
        {body}
    }
}

fn checkbox(
    checked: Signal<bool>,
    mixed: Signal<bool>,
    on_change: Callback<()>,
    label: String,
    sublabel: Option<String>,
) -> impl IntoView {
    view! {
        <label class="flex items-center gap-2 cursor-pointer group">
            <span
                role="checkbox"
                aria-checked=move || if mixed.get() && !checked.get() { "mixed".to_owned() } else { checked.get().to_string() }
                tabindex="0"
                class=move || format!("relative flex-shrink-0 h-4 w-4 rounded border transition-colors {}", if checked.get() || mixed.get() { "bg-blue-600 border-blue-500" } else { "bg-zinc-800 border-zinc-600 group-hover:border-zinc-500" })
                on:click=move |ev| { ev.prevent_default(); on_change.run(()) }
                on:keydown=move |ev| if ev.key() == " " || ev.key() == "Enter" { ev.prevent_default(); on_change.run(()) }
            >
                <Show when=move || mixed.get() && !checked.get()>
                    <span class="absolute inset-0 flex items-center justify-center"><span class="block h-0.5 w-2 bg-white rounded"></span></span>
                </Show>
                <Show when=move || checked.get()>
                    <svg class="absolute inset-0 h-4 w-4 text-white" viewBox="0 0 16 16" fill="currentColor">
                        <path d="M13 4l-6.5 6.5L3 7" stroke="white" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" fill="none" />
                    </svg>
                </Show>
            </span>
            <span class="flex flex-col">
                <span class="text-sm text-zinc-200 leading-tight">{label}</span>
                {sublabel.map(|s| view! { <span class="text-[10px] text-zinc-500">{s}</span> })}
            </span>
        </label>
    }
}

/// The reference's `SeriesScopeModal`: the whole show, some seasons, or some episodes.
#[component]
pub fn SeriesScope(
    tmdb_id: i64,
    title: String,
    on_confirm: Callback<Scope>,
    on_close: Callback<()>,
) -> impl IntoView {
    let title = StoredValue::new(title);
    let kind = RwSignal::new("full");
    let monitor = RwSignal::new(false);
    let seasons = RwSignal::new(Vec::<Value>::new());
    let seasons_loading = RwSignal::new(true);
    let seasons_error = RwSignal::new(String::new());
    let chosen = RwSignal::new(BTreeSet::<i64>::new());
    let expanded = RwSignal::new(None::<i64>);
    let episode_cache = RwSignal::new(BTreeMap::<i64, Vec<Value>>::new());
    let episodes_loading = RwSignal::new(false);
    let chosen_eps = RwSignal::new(BTreeSet::<(i64, i64)>::new());
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            leptos::task::spawn_local(async move {
                match api::get::<Value>(format!("/api/tmdb/tv/{tmdb_id}")).await {
                    Ok(d) => {
                        let regular: Vec<Value> = d["seasons"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|s| n(s, "seasonNumber") > 0.0)
                            .collect();
                        chosen.set(
                            regular
                                .iter()
                                .map(|s| n(s, "seasonNumber") as i64)
                                .collect(),
                        );
                        seasons.set(regular);
                    }
                    Err(e) => seasons_error.set(format!("Error: TMDB {}", e.status)),
                }
                seasons_loading.set(false);
            });
        }
    });
    let episodes_error = RwSignal::new(None::<i64>);
    let load_episodes = move |season: i64, tick_all: bool| {
        if episode_cache.with_untracked(|c| c.contains_key(&season)) {
            return;
        }
        episodes_loading.set(true);
        episodes_error.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Value>(format!("/api/tmdb/tv/{tmdb_id}/season/{season}")).await {
                Ok(d) => {
                    let list = d["episodes"].as_array().cloned().unwrap_or_default();
                    if tick_all {
                        chosen_eps.update(|c| {
                            c.extend(list.iter().map(|e| (season, n(e, "episodeNumber") as i64)))
                        });
                    }
                    episode_cache.update(|c| {
                        c.insert(season, list);
                    });
                }
                Err(_) => episodes_error.set(Some(season)),
            }
            episodes_loading.set(false);
        });
    };
    let numbers = move || {
        seasons.with(|l| {
            l.iter()
                .map(|s| n(s, "seasonNumber") as i64)
                .collect::<Vec<_>>()
        })
    };
    let all_seasons = Signal::derive(move || {
        let ns = numbers();
        chosen.with(|c| ns.iter().all(|x| c.contains(x)))
    });
    let some_seasons = Signal::derive(move || {
        let ns = numbers();
        chosen.with(|c| ns.iter().any(|x| c.contains(x)))
    });
    let eps_of = move |season: i64| {
        episode_cache.with(|c| {
            c.get(&season)
                .map(|e| {
                    e.iter()
                        .map(|x| n(x, "episodeNumber") as i64)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    };
    let all_in = move |season: i64| {
        let eps = eps_of(season);
        !eps.is_empty() && chosen_eps.with(|c| eps.iter().all(|e| c.contains(&(season, *e))))
    };
    let some_in = move |season: i64| {
        let eps = eps_of(season);
        chosen_eps.with(|c| eps.iter().any(|e| c.contains(&(season, *e))))
    };
    let can_confirm = move || match kind.get() {
        "full" => true,
        "seasons" => !chosen.get().is_empty(),
        _ => !chosen_eps.get().is_empty(),
    };
    let confirm = move || match kind.get_untracked() {
        "full" => on_confirm.run(Scope {
            kind: "full",
            seasons: vec![],
            episodes: vec![],
            monitor_future: monitor.get_untracked(),
        }),
        "seasons" => {
            let list: Vec<i64> = chosen.get_untracked().into_iter().collect();
            if !list.is_empty() {
                on_confirm.run(Scope {
                    kind: "seasons",
                    seasons: list,
                    episodes: vec![],
                    monitor_future: monitor.get_untracked(),
                });
            }
        }
        _ => {
            let list: Vec<(i64, i64)> = chosen_eps.get_untracked().into_iter().collect();
            if !list.is_empty() {
                on_confirm.run(Scope {
                    kind: "episodes",
                    seasons: vec![],
                    episodes: list,
                    monitor_future: false,
                });
            }
        }
    };
    let small_spinner = || {
        view! {
            <svg class="animate-spin h-3 w-3 text-zinc-400" viewBox="0 0 24 24" fill="none">
                <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
                <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8v8H4z" />
            </svg>
        }
    };
    view! {
        <Portal>
        <div class="site-pages fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4" on:click=move |_| on_close.run(())>
            <div use:focus_trap=on_close role="dialog" aria-modal="true" aria-labelledby="series-scope-title" on:click=|ev| ev.stop_propagation() class="relative w-full max-w-lg bg-zinc-900 border border-zinc-700 rounded-xl shadow-2xl flex flex-col max-h-[90vh]">
                <div class="flex items-start justify-between px-5 pt-5 pb-3 flex-shrink-0">
                    <div>
                        <h2 id="series-scope-title" class="text-base font-semibold text-zinc-100 leading-tight">"Request Series"</h2>
                        <p class="text-xs text-zinc-400 mt-0.5 line-clamp-1">{title.get_value()}</p>
                    </div>
                    <button on:click=move |_| on_close.run(()) class="text-zinc-500 hover:text-zinc-300 transition-colors ml-4 flex-shrink-0" aria-label="Close">
                        <svg class="h-5 w-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path stroke-linecap="round" stroke-linejoin="round" d="M6 18L18 6M6 6l12 12" /></svg>
                    </button>
                </div>
                <div class="px-5 pb-3 flex-shrink-0">
                    <p class="text-[10px] text-zinc-500 uppercase tracking-wider mb-2">"What to request"</p>
                    <div class="flex gap-1.5">
                        {[("full", "Full Series"), ("seasons", "Seasons"), ("episodes", "Episodes")].into_iter().map(|(k, label)| view! {
                            <button
                                on:click=move |_| kind.set(k)
                                class=move || format!("flex-1 rounded-lg px-3 py-2 text-xs font-medium transition-colors capitalize {}", if kind.get() == k { "bg-blue-900/60 light:bg-blue-100 text-blue-300 light:text-blue-800 ring-1 ring-blue-700" } else { "bg-zinc-800 text-zinc-400 hover:bg-zinc-700 hover:text-zinc-200" })
                            >
                                {label}
                            </button>
                        }).collect_view()}
                    </div>
                </div>
                <div class="border-t border-zinc-800 flex-shrink-0"></div>
                <div class="overflow-y-auto flex-1 px-5 py-4">
                    {move || match kind.get() {
                        "full" => view! { <p class="text-sm text-zinc-400">"All existing seasons will be grabbed. New seasons will be picked up automatically if \"Monitor future\" is enabled below."</p> }.into_any(),
                        k => {
                            if seasons_loading.get() {
                                return view! { <div class="flex items-center gap-2 text-xs text-zinc-500">{small_spinner()} " Loading seasons..."</div> }.into_any();
                            }
                            if !seasons_error.get().is_empty() {
                                return view! { <p class="text-xs text-red-400 light:text-red-700">{seasons_error.get()}</p> }.into_any();
                            }
                            if k == "seasons" {
                                view! {
                                    <div class="space-y-1.5">
                                        {checkbox(all_seasons, some_seasons, Callback::new(move |_| {
                                            if all_seasons.get_untracked() { chosen.set(BTreeSet::new()) } else { chosen.set(numbers().into_iter().collect()) }
                                        }), "All seasons".into(), None)}
                                        <div class="ml-4 space-y-1.5 pt-1 border-l border-zinc-800 pl-3">
                                            {seasons.get().into_iter().map(|season| {
                                                let number = n(&season, "seasonNumber") as i64;
                                                let name = season["name"].as_str().map(str::to_owned).unwrap_or_else(|| format!("Season {number}"));
                                                let sub = season["episodeCount"].as_i64().map(|c| format!("{c} episodes"));
                                                checkbox(
                                                    Signal::derive(move || chosen.with(|c| c.contains(&number))),
                                                    Signal::derive(|| false),
                                                    Callback::new(move |_| chosen.update(|c| if !c.remove(&number) { c.insert(number); })),
                                                    name,
                                                    sub,
                                                )
                                            }).collect_view()}
                                        </div>
                                    </div>
                                }
                                    .into_any()
                            } else {
                                view! {
                                    <div class="space-y-2">
                                        {seasons.get().into_iter().map(|season| {
                                            let number = n(&season, "seasonNumber") as i64;
                                            let name = season["name"].as_str().map(str::to_owned).unwrap_or_else(|| format!("Season {number}"));
                                            let count = season["episodeCount"].as_i64();
                                            view! {
                                                <div class="rounded-lg border border-zinc-800 overflow-hidden">
                                                    <button
                                                        on:click=move |_| if expanded.get_untracked() == Some(number) { expanded.set(None) } else { expanded.set(Some(number)); load_episodes(number, false); }
                                                        class="w-full flex items-center justify-between px-3 py-2.5 bg-zinc-800/50 hover:bg-zinc-800 transition-colors text-left"
                                                    >
                                                        <div class="flex items-center gap-2">
                                                            <span
                                                                role="checkbox"
                                                                aria-checked=move || if all_in(number) { "true" } else if some_in(number) { "mixed" } else { "false" }
                                                                class=move || format!("flex-shrink-0 h-4 w-4 rounded border flex items-center justify-center transition-colors {}", if all_in(number) { "bg-blue-600 border-blue-500" } else if some_in(number) { "bg-blue-900/50 light:bg-blue-100 border-blue-600" } else { "bg-zinc-700 border-zinc-600" })
                                                                on:click=move |ev| {
                                                                    ev.stop_propagation();
                                                                    if episode_cache.with_untracked(|c| c.contains_key(&number)) {
                                                                        let eps = eps_of(number);
                                                                        if all_in(number) {
                                                                            chosen_eps.update(|c| for e in &eps { c.remove(&(number, *e)); });
                                                                        } else {
                                                                            chosen_eps.update(|c| for e in &eps { c.insert((number, *e)); });
                                                                        }
                                                                    } else {
                                                                        // Not opened yet, so its episodes are not known:
                                                                        // open it, and tick them once they are.
                                                                        expanded.set(Some(number));
                                                                        load_episodes(number, true);
                                                                    }
                                                                }
                                                            >
                                                                {move || if all_in(number) {
                                                                    view! { <svg class="h-3 w-3 text-white" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round"><path d="M3 8l3.5 3.5L13 4" /></svg> }.into_any()
                                                                } else if some_in(number) {
                                                                    view! { <span class="block h-0.5 w-2 bg-blue-400 rounded"></span> }.into_any()
                                                                } else {
                                                                    ().into_any()
                                                                }}
                                                            </span>
                                                            <span class="text-sm text-zinc-200 font-medium">{name}</span>
                                                            {count.map(|c| view! { <span class="text-[10px] text-zinc-500">{format!("{c} eps")}</span> })}
                                                        </div>
                                                        <svg class=move || format!("h-4 w-4 text-zinc-500 transition-transform {}", if expanded.get() == Some(number) { "rotate-180" } else { "" }) viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                                                            <path stroke-linecap="round" stroke-linejoin="round" d="M19 9l-7 7-7-7" />
                                                        </svg>
                                                    </button>
                                                    <Show when=move || expanded.get() == Some(number)>
                                                        <div class="px-3 py-2 space-y-1.5 bg-zinc-900">
                                                            <Show when=move || episodes_loading.get() && !episode_cache.with(|c| c.contains_key(&number))>
                                                                <div class="flex items-center gap-2 text-xs text-zinc-500 py-1">{small_spinner()} " Loading episodes..."</div>
                                                            </Show>
                                                            <Show when=move || episodes_error.get() == Some(number)>
                                                                <div class="flex items-center gap-2 py-1 text-xs text-red-400 light:text-red-700">
                                                                    "Could not load the episodes."
                                                                    <button type="button" on:click=move |_| load_episodes(number, false) class="rounded bg-zinc-800 px-2 py-0.5 text-zinc-300 hover:bg-zinc-700">"Try again"</button>
                                                                </div>
                                                            </Show>
                                                            {move || episode_cache.with(|c| c.get(&number).cloned()).unwrap_or_default().into_iter().map(|ep| {
                                                                let e = n(&ep, "episodeNumber") as i64;
                                                                let label = format!("E{e:02}{}", ep["name"].as_str().map(|nm| format!(" — {nm}")).unwrap_or_default());
                                                                checkbox(
                                                                    Signal::derive(move || chosen_eps.with(|c| c.contains(&(number, e)))),
                                                                    Signal::derive(|| false),
                                                                    Callback::new(move |_| chosen_eps.update(|c| if !c.remove(&(number, e)) { c.insert((number, e)); })),
                                                                    label,
                                                                    ep["airDate"].as_str().map(str::to_owned),
                                                                )
                                                            }).collect_view()}
                                                        </div>
                                                    </Show>
                                                </div>
                                            }
                                        }).collect_view()}
                                    </div>
                                }
                                    .into_any()
                            }
                        }
                    }}
                </div>
                <div class="flex-shrink-0 border-t border-zinc-800 px-5 py-4 flex flex-col gap-3">
                    <Show when=move || kind.get() != "episodes">
                        {checkbox(Signal::derive(move || monitor.get()), Signal::derive(|| false), Callback::new(move |_| monitor.update(|m| *m = !*m)), "Monitor future episodes".into(), Some("Automatically grab new seasons/episodes as they release".into()))}
                    </Show>
                    <div class="flex gap-2 justify-end">
                        <button on:click=move |_| on_close.run(()) class="rounded-lg px-4 py-2 text-sm font-medium bg-zinc-800 text-zinc-300 hover:bg-zinc-700 transition-colors">"Cancel"</button>
                        <button on:click=move |_| confirm() disabled=move || !can_confirm() class="rounded-lg px-4 py-2 text-sm font-medium bg-blue-700 text-white hover:bg-blue-600 disabled:opacity-40 disabled:cursor-not-allowed transition-colors">"Confirm"</button>
                    </div>
                </div>
            </div>
        </div>
        </Portal>
    }
}
