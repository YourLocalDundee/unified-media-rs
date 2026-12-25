//! The two grab dialogs the request, browse and library pages share: the reference's
//! `TorrentPickModal` (search indexers, pick one release) and `GrabConfirmModal` (walk the ranked
//! candidates one at a time and send the chosen one to the download client).
//!
//! Releases are kept as the JSON um-api sent, because `/api/grab/confirm` wants the release back
//! exactly as it was given; the accessors below read the fields the dialogs show.

use leptos::portal::Portal;
use leptos::prelude::*;
use serde_json::{json, Value};

use crate::api;
use crate::dialog::focus_trap;
use crate::ui::enc;

pub fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
pub fn n(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// Decimal sizes, as the dialogs show them (`1.40 GB`).
pub fn size(bytes: f64) -> String {
    if bytes <= 0.0 {
        "—".into()
    } else if bytes >= 1e12 {
        format!("{:.2} TB", bytes / 1e12)
    } else if bytes >= 1e9 {
        format!("{:.2} GB", bytes / 1e9)
    } else if bytes >= 1e6 {
        format!("{:.0} MB", bytes / 1e6)
    } else {
        format!("{:.0} KB", bytes / 1e3)
    }
}

/// `3d`, `2mo`, `1y` since a publish date; `—` when unknown (and on the server, which renders
/// before any search has run).
pub fn age(date: &str) -> String {
    #[cfg(feature = "hydrate")]
    {
        if date.is_empty() {
            return "—".into();
        }
        let then = js_sys::Date::parse(date);
        if then.is_nan() {
            return "—".into();
        }
        let days = ((js_sys::Date::now() - then) / 86_400_000.0).floor() as i64;
        if days < 1 {
            "today".into()
        } else if days < 30 {
            format!("{days}d")
        } else if days < 365 {
            format!("{}mo", days / 30)
        } else {
            format!("{}y", days / 365)
        }
    }
    #[cfg(not(feature = "hydrate"))]
    {
        let _ = date;
        "—".into()
    }
}

fn published_ms(date: &str) -> f64 {
    #[cfg(feature = "hydrate")]
    {
        let t = js_sys::Date::parse(date);
        if t.is_nan() {
            0.0
        } else {
            t
        }
    }
    #[cfg(not(feature = "hydrate"))]
    {
        let _ = date;
        0.0
    }
}

pub fn quality(title: &str) -> &'static str {
    let t = title.to_uppercase();
    if t.contains("2160P") || t.contains("4K") || t.contains("UHD") {
        "4K"
    } else if t.contains("1080P") {
        "1080p"
    } else if t.contains("720P") {
        "720p"
    } else if t.contains("480P") {
        "480p"
    } else {
        ""
    }
}

pub fn quality_class(label: &str) -> &'static str {
    match label {
        "4K" => "bg-purple-950 text-purple-300",
        "1080p" => "bg-blue-950 text-blue-300",
        "720p" => "bg-green-950 text-green-300",
        _ => "bg-zinc-700 text-zinc-400",
    }
}

/// The title's words, lowercased, split on everything that is not a letter or digit — what the
/// reference's `\b…\b` patterns match against.
fn words(title: &str) -> Vec<String> {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

const LANGS: [(&[&str], &str); 11] = [
    (&["english", "eng"], "en"),
    (&["french", "vf", "vostfr", "truefrench"], "fr"),
    (&["german", "deutsch"], "de"),
    (&["spanish", "español", "esp"], "es"),
    (&["italian", "italiano"], "it"),
    (&["portuguese", "portugues"], "pt"),
    (&["dutch", "nl"], "nl"),
    (&["japanese", "jpn"], "ja"),
    (&["chinese", "chi"], "zh"),
    (&["korean", "kor"], "ko"),
    (&["russian", "rus"], "ru"),
];

/// The release's language as an ISO code, from its title.
pub fn lang(title: &str) -> Option<&'static str> {
    let w = words(title);
    LANGS
        .iter()
        .find(|(names, _)| w.iter().any(|x| names.contains(&x.as_str())))
        .map(|(_, code)| *code)
}

/// `dub` or `sub`, from the title.
pub fn audio(title: &str) -> Option<&'static str> {
    let w = words(title);
    let has = |x: &str| w.iter().any(|y| y == x);
    let pair =
        |a: &str, b: &str| w.windows(2).any(|p| p[0] == a && p[1] == b) || has(&format!("{a}{b}"));
    // `\bMULTI\b` is case-sensitive in the reference: only the shouted form counts.
    let shouted_multi = title
        .split(|c: char| !c.is_alphanumeric())
        .any(|x| x == "MULTI");
    if has("dub")
        || has("dubbed")
        || pair("dual", "audio")
        || pair("multi", "audio")
        || shouted_multi
    {
        Some("dub")
    } else if has("sub")
        || has("subbed")
        || has("subs")
        || has("esub")
        || has("vostfr")
        || has("softsub")
        || has("softsubs")
    {
        Some("sub")
    } else {
        None
    }
}

pub const LANGUAGE_OPTIONS: [(&str, &str); 12] = [
    ("any", "Any language"),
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
pub const AUDIO_OPTIONS: [(&str, &str); 3] = [("any", "Any audio"), ("dub", "Dub"), ("sub", "Sub")];

/// What a grab is for.
#[derive(Debug, Clone, PartialEq)]
pub struct GrabTarget {
    pub item_id: Option<i64>,
    pub tmdb_id: i64,
    /// `movie` or `tv`.
    pub media_type: String,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub overview: Option<String>,
    pub allow_regrab: bool,
}

/// A picked release, in the shape `/api/requests` and `/approve` take it.
pub fn picked_torrent(r: &Value) -> Value {
    json!({
        "magnetUrl": r.get("magnetUrl"),
        "downloadUrl": r.get("downloadUrl"),
        "infoHash": r.get("infoHash"),
        "indexerName": r.get("indexerName"),
        "releaseTitle": r.get("title"),
        "seeders": r.get("seeders"),
        "size": r.get("size"),
    })
}

/// Search the indexers for a title: `/api/torrent-search`, results as um-api sent them.
pub async fn torrent_search(query: String, media_type: String) -> Result<Vec<Value>, String> {
    let found: Value = api::get(format!(
        "/api/torrent-search?q={}&type={}",
        enc(query.trim()),
        enc(&media_type)
    ))
    .await
    .map_err(|e| {
        if e.status > 0 {
            format!("Search failed ({})", e.status)
        } else {
            "Search error".into()
        }
    })?;
    Ok(found["results"].as_array().cloned().unwrap_or_default())
}

/// What the picker does with the chosen release, given its retention, language and audio.
pub type OnSubmit = Callback<(Value, String, String, String), ()>;

/// A pick is on its way from the moment it is sent until it fails (a pick that worked closes the
/// dialog), so the button cannot send it twice.
fn in_flight(sent: RwSignal<bool>, error: RwSignal<Option<String>>) -> Signal<bool> {
    Signal::derive(move || sent.get() && error.with(Option::is_none))
}

/// The reference's `TorrentPickModal`. With `on_submit` the pick is handed back (an override);
/// without it the pick becomes an interactive request.
#[component]
pub fn TorrentPick(
    target: GrabTarget,
    #[prop(default = "any".into())] default_language: String,
    #[prop(default = "any".into())] default_audio: String,
    #[prop(optional)] default_retention: Option<String>,
    on_close: Callback<()>,
    /// Called after a request was made: `(status, retention)`.
    #[prop(optional)]
    on_picked: Option<Callback<(String, String)>>,
    /// Hands the pick to the caller instead of requesting it; resolves to an error message or ok.
    #[prop(optional)]
    on_submit: Option<Callback<(Value, String, String, String), ()>>,
    /// Set by the caller's submit when it failed, so the picker shows why.
    #[prop(optional)]
    submit_error: Option<RwSignal<Option<String>>>,
) -> impl IntoView {
    let is_tv = target.media_type == "tv";
    let this_year = crate::ui::date(crate::ui::now_ms())
        .rsplit(' ')
        .next()
        .and_then(|y| y.parse::<i64>().ok())
        .unwrap_or(0);
    let is_old = target.year.is_some_and(|y| y < this_year);
    let query = RwSignal::new(target.title.clone());
    let results = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(false);
    let searched = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let sort = RwSignal::new("seeders");
    let quality_filter = RwSignal::new("all");
    let indexer_filter = RwSignal::new("all".to_owned());
    let picked = RwSignal::new(None::<usize>);
    let duration = RwSignal::new(match default_retention.as_deref() {
        Some("quick") => "quick",
        Some("longterm") => "longterm",
        _ if is_old => "quick",
        _ => "longterm",
    });
    let language = RwSignal::new(default_language);
    let audio_mode = RwSignal::new(default_audio);
    let sent = RwSignal::new(false);
    let local_error = submit_error.unwrap_or_else(|| RwSignal::new(None));
    let submitting = in_flight(sent, local_error);
    let seasons = RwSignal::new(Vec::<Value>::new());
    let scope_season = RwSignal::new(None::<i64>);
    let scope_episode = RwSignal::new(None::<i64>);
    let scope_episodes = RwSignal::new(Vec::<Value>::new());
    let episodes_loading = RwSignal::new(false);
    let generation = StoredValue::new(0u32);
    let media_type = StoredValue::new(target.media_type.clone());
    let target = StoredValue::new(target);

    let run_search = move |q: String| {
        if q.trim().is_empty() {
            return;
        }
        generation.update_value(|g| *g += 1);
        let mine = generation.get_value();
        loading.set(true);
        error.set(None);
        searched.set(true);
        picked.set(None);
        let media_type = media_type.get_value();
        leptos::task::spawn_local(async move {
            let found = torrent_search(q, media_type).await;
            // A newer search superseded this one: drop it, as the reference aborts it.
            if generation.try_get_value() != Some(mine) {
                return;
            }
            match found {
                Ok(list) => {
                    // An indexer picked for the last results may not be in these, and would hide
                    // them all.
                    indexer_filter.update(|f| {
                        if !list.iter().any(|r| s(r, "indexerName") == *f) {
                            *f = "all".to_owned();
                        }
                    });
                    results.set(list)
                }
                Err(message) => {
                    results.set(Vec::new());
                    error.set(Some(message))
                }
            }
            loading.set(false);
        });
    };
    let scoped = move |season: Option<i64>, episode: Option<i64>| {
        let title = target.with_value(|t| t.title.clone());
        match (season, episode) {
            (None, _) => title,
            (Some(s), None) => format!("{title} S{s:02}"),
            (Some(s), Some(e)) => format!("{title} S{s:02}E{e:02}"),
        }
    };
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            run_search(query.get_untracked());
            if is_tv {
                let tmdb = target.with_value(|t| t.tmdb_id);
                leptos::task::spawn_local(async move {
                    if let Ok(show) = api::get::<Value>(format!("/api/tmdb/tv/{tmdb}")).await {
                        let list = show["seasons"].as_array().cloned().unwrap_or_default();
                        seasons.set(
                            list.into_iter()
                                .filter(|s| n(s, "seasonNumber") > 0.0)
                                .collect(),
                        );
                    }
                });
            }
        }
    });
    let on_season = move |value: String| {
        scope_episode.set(None);
        scope_episodes.set(Vec::new());
        let season = value.parse::<i64>().ok();
        scope_season.set(season);
        episodes_loading.set(false);
        if let Some(season) = season {
            episodes_loading.set(true);
            let tmdb = target.with_value(|t| t.tmdb_id);
            leptos::task::spawn_local(async move {
                if let Ok(detail) =
                    api::get::<Value>(format!("/api/tmdb/tv/{tmdb}/season/{season}")).await
                {
                    // Another season may have been chosen while this one was on its way.
                    if scope_season.try_get_untracked() == Some(Some(season)) {
                        scope_episodes
                            .set(detail["episodes"].as_array().cloned().unwrap_or_default());
                    }
                }
                if scope_season.try_get_untracked() == Some(Some(season)) {
                    episodes_loading.set(false);
                }
            });
        }
        let q = scoped(season, None);
        query.set(q.clone());
        run_search(q);
    };
    let on_episode = move |value: String| {
        let episode = value.parse::<i64>().ok();
        scope_episode.set(episode);
        let q = scoped(scope_season.get_untracked(), episode);
        query.set(q.clone());
        run_search(q);
    };

    // Indices into `results`, filtered and sorted, so "picked" survives a re-sort.
    let visible = Memo::new(move |_| {
        let list = results.get();
        let mut idx: Vec<usize> = (0..list.len())
            .filter(|i| {
                let r = &list[*i];
                let q = quality(&s(r, "title"));
                let qf = quality_filter.get();
                let quality_ok = match qf {
                    "all" => true,
                    "other" => !["4K", "1080p", "720p"].contains(&q),
                    wanted => q == wanted,
                };
                let ixf = indexer_filter.get();
                quality_ok && (ixf == "all" || s(r, "indexerName") == ixf)
            })
            .collect();
        let key = sort.get();
        idx.sort_by(|a, b| {
            let (x, y) = (&list[*a], &list[*b]);
            let by = |f: &dyn Fn(&Value) -> f64| {
                f(y).partial_cmp(&f(x)).unwrap_or(std::cmp::Ordering::Equal)
            };
            match key {
                "size" => by(&|r| n(r, "size")),
                "age" => by(&|r| published_ms(&s(r, "publishDate"))),
                "score" => by(&|r| n(r, "score")),
                _ => by(&|r| n(r, "seeders")),
            }
        });
        idx
    });
    let indexers = Memo::new(move |_| {
        let mut names: Vec<String> = results.get().iter().map(|r| s(r, "indexerName")).collect();
        names.sort();
        names.dedup();
        names
    });

    let submit = move || {
        let Some(i) = picked.get_untracked() else {
            return;
        };
        let Some(release) = results.with_untracked(|r| r.get(i).cloned()) else {
            return;
        };
        let (dur, lang_v, audio_v) = (
            duration.get_untracked().to_owned(),
            language.get_untracked(),
            audio_mode.get_untracked(),
        );
        sent.set(true);
        local_error.set(None);
        if let Some(handler) = on_submit {
            handler.run((release, dur, lang_v, audio_v));
            return;
        }
        let t = target.get_value();
        let body = json!({
            "tmdbId": t.tmdb_id,
            "mediaType": t.media_type,
            "title": t.title,
            "year": t.year,
            "posterPath": t.poster_path,
            "overview": t.overview,
            "requestType": dur,
            "requestMethod": "interactive",
            "language": lang_v,
            "audioMode": audio_v,
            "pickedTorrent": picked_torrent(&release),
        });
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/requests", body).await {
                Ok(_) => {
                    if let Some(cb) = on_picked {
                        cb.try_run(("pending".into(), dur));
                    }
                }
                Err(err) if err.status == 409 => {
                    if let Some(cb) = on_picked {
                        cb.try_run(("pending".into(), dur));
                    }
                }
                Err(err) => {
                    local_error.set(Some(if err.message.is_empty() {
                        format!("HTTP {}", err.status)
                    } else {
                        err.message
                    }));
                }
            }
        });
    };

    let filter_btn = |active: bool| {
        if active {
            "rounded px-2 py-0.5 text-xs font-medium transition-colors bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400"
        } else {
            "rounded px-2 py-0.5 text-xs font-medium transition-colors bg-zinc-800 text-zinc-400 hover:bg-zinc-700"
        }
    };
    let t = target.get_value();

    view! {
        <Portal>
        <div class="site-pages fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4" on:click=move |_| on_close.run(())>
            <div
                use:focus_trap=on_close
                role="dialog"
                aria-modal="true"
                aria-labelledby="torrent-pick-title"
                on:click=|ev| ev.stop_propagation()
                class="flex flex-col w-full max-w-4xl max-h-[90vh] rounded-xl border border-border bg-card shadow-2xl overflow-hidden"
            >
                <div class="flex items-start justify-between gap-4 px-5 pt-5 pb-4 border-b border-zinc-800 shrink-0">
                    <div class="flex items-center gap-3 min-w-0">
                        {t.poster_path.clone().filter(|p| !p.is_empty()).map(|p| view! {
                            <img src=format!("https://image.tmdb.org/t/p/w92{p}") alt=t.title.clone() width="40" height="56" class="h-14 w-10 rounded object-cover shrink-0" />
                        })}
                        <div class="min-w-0">
                            <h2 id="torrent-pick-title" class="font-semibold text-foreground truncate">{t.title.clone()}</h2>
                            <p class="text-xs text-zinc-500">
                                {format!("{} · {} · Choose a release", t.year.map(|y| y.to_string()).unwrap_or_default(), if is_tv { "TV Show" } else { "Movie" })}
                            </p>
                        </div>
                    </div>
                    <button on:click=move |_| on_close.run(()) class="shrink-0 text-zinc-500 hover:text-foreground transition-colors text-xl leading-none" aria-label="Close">
                        <span aria-hidden="true">"✕"</span>
                    </button>
                </div>

                <Show when=move || is_tv && !seasons.get().is_empty()>
                    <div class="flex flex-wrap items-center gap-2 px-5 py-3 border-b border-zinc-800 shrink-0">
                        <span class="text-xs text-zinc-500 shrink-0">"Scope:"</span>
                        <select
                            on:change=move |ev| on_season(event_target_value(&ev))
                            class="rounded px-2 py-1 text-xs bg-zinc-900 border border-zinc-700 text-zinc-200 focus:outline-none focus:ring-1 focus:ring-zinc-500"
                        >
                            <option value="all">"Entire series"</option>
                            {move || seasons.get().into_iter().map(|season| {
                                let number = n(&season, "seasonNumber") as i64;
                                let name = season["name"].as_str().map(str::to_owned).unwrap_or_else(|| format!("Season {number}"));
                                let eps = season["episodeCount"].as_i64().map(|c| format!(" ({c} eps)")).unwrap_or_default();
                                view! { <option value=number selected=move || scope_season.get() == Some(number)>{format!("{name}{eps}")}</option> }
                            }).collect_view()}
                        </select>
                        <Show when=move || scope_season.get().is_some()>
                            <select
                                on:change=move |ev| on_episode(event_target_value(&ev))
                                disabled=move || episodes_loading.get()
                                class="rounded px-2 py-1 text-xs bg-zinc-900 border border-zinc-700 text-zinc-200 focus:outline-none focus:ring-1 focus:ring-zinc-500 disabled:opacity-50"
                            >
                                <option value="all">"All episodes (season pack)"</option>
                                {move || scope_episodes.get().into_iter().map(|ep| {
                                    let number = n(&ep, "episodeNumber") as i64;
                                    let name = ep["name"].as_str().map(|nm| format!(" — {nm}")).unwrap_or_default();
                                    view! { <option value=number selected=move || scope_episode.get() == Some(number)>{format!("E{number:02}{name}")}</option> }
                                }).collect_view()}
                            </select>
                        </Show>
                        <span class="text-[10px] text-muted-foreground shrink-0">
                            {move || if episodes_loading.get() { "Loading episodes…" } else { "Results are scoped to this selection." }}
                        </span>
                    </div>
                </Show>

                <div class="px-5 py-3 border-b border-zinc-800 shrink-0">
                    <form class="flex gap-2" on:submit=move |ev| { ev.prevent_default(); run_search(query.get_untracked()); }>
                        <input
                            bind:value=query
                            autofocus
                            placeholder="Search torrent sites…"
                            class="flex-1 rounded-lg border border-zinc-700 bg-zinc-900 px-3 py-2 text-sm text-white light:text-foreground placeholder:text-zinc-600 focus:outline-none focus:ring-1 focus:ring-zinc-500"
                        />
                        <button type="submit" disabled=move || loading.get() class="rounded-lg bg-zinc-700 hover:bg-zinc-600 px-4 py-2 text-sm font-medium text-white light:text-foreground disabled:opacity-50 transition-colors">
                            {move || if loading.get() { "Searching…" } else { "Search" }}
                        </button>
                    </form>
                </div>

                <Show when=move || searched.get() && !results.get().is_empty()>
                    <div class="flex items-center gap-3 px-5 py-2 border-b border-zinc-800 shrink-0 overflow-x-auto">
                        <div class="flex gap-1 shrink-0">
                            {["all", "4K", "1080p", "720p", "other"].into_iter().map(|q| view! {
                                <button on:click=move |_| quality_filter.set(q) class=move || filter_btn(quality_filter.get() == q)>
                                    {if q == "all" { "All quality" } else { q }}
                                </button>
                            }).collect_view()}
                        </div>
                        <div class="h-4 w-px bg-zinc-700 shrink-0"></div>
                        <select
                            on:change=move |ev| indexer_filter.set(event_target_value(&ev))
                            class="rounded px-2 py-0.5 text-xs bg-zinc-800 border border-zinc-700 text-zinc-300 focus:outline-none"
                        >
                            <option value="all">"All indexers"</option>
                            {move || indexers.get().into_iter().map(|i| { let on = i.clone(); view! { <option value=i.clone() selected=move || indexer_filter.get() == on>{i.clone()}</option> } }).collect_view()}
                        </select>
                        <div class="h-4 w-px bg-zinc-700 shrink-0"></div>
                        <div class="flex gap-1 shrink-0">
                            {[("seeders", "Seeds"), ("size", "Size"), ("age", "Newest"), ("score", "Score")].into_iter().map(|(k, label)| view! {
                                <button
                                    on:click=move |_| sort.set(k)
                                    class=move || if sort.get() == k { "rounded px-2 py-0.5 text-xs font-medium transition-colors bg-zinc-600 text-white light:text-foreground" } else { "rounded px-2 py-0.5 text-xs font-medium transition-colors text-zinc-500 hover:text-foreground" }
                                >
                                    {label}
                                </button>
                            }).collect_view()}
                        </div>
                        <span class="ml-auto text-xs text-muted-foreground shrink-0">{move || format!("{} results", visible.get().len())}</span>
                    </div>
                </Show>

                <div class="flex-1 overflow-y-auto">
                    <Show when=move || loading.get()>
                        <div class="flex items-center justify-center h-40 text-zinc-500 text-sm">"Searching all indexers…"</div>
                    </Show>
                    {move || error.get().map(|e| view! { <div class="flex items-center justify-center h-40 text-red-400 light:text-red-700 text-sm">{e}</div> })}
                    <Show when=move || !loading.get() && searched.get() && error.get().is_none() && visible.get().is_empty()>
                        <div class="flex items-center justify-center h-40 text-zinc-500 text-sm">"No results found. Try a different search or filter."</div>
                    </Show>
                    <Show when=move || !loading.get() && !visible.get().is_empty()>
                        <table class="w-full text-sm">
                            <thead class="sticky top-0 bg-card border-b border-border">
                                <tr>
                                    <th class="py-2 pl-4 pr-2 text-left text-xs font-medium text-zinc-500 w-4"></th>
                                    <th class="py-2 px-2 text-left text-xs font-medium text-zinc-500">"Release"</th>
                                    <th class="py-2 px-2 text-left text-xs font-medium text-zinc-500 hidden sm:table-cell">"Indexer"</th>
                                    <th class="py-2 px-2 text-right text-xs font-medium text-zinc-500">"Seeds"</th>
                                    <th class="py-2 px-2 text-right text-xs font-medium text-zinc-500 hidden md:table-cell">"Size"</th>
                                    <th class="py-2 px-2 text-right text-xs font-medium text-zinc-500 hidden lg:table-cell">"Lang"</th>
                                    <th class="py-2 px-2 text-right text-xs font-medium text-zinc-500 hidden lg:table-cell">"Audio"</th>
                                    <th class="py-2 px-2 text-right text-xs font-medium text-zinc-500 hidden lg:table-cell">"Age"</th>
                                    <th class="py-2 pl-2 pr-4 text-right text-xs font-medium text-zinc-500">"Pick"</th>
                                </tr>
                            </thead>
                            <tbody>
                                {move || {
                                    let list = results.get();
                                    visible.get().into_iter().map(|i| {
                                        let r = list[i].clone();
                                        let title = s(&r, "title");
                                        let ql = quality(&title);
                                        let seeds = n(&r, "seeders") as i64;
                                        let selected = move || picked.get() == Some(i);
                                        let toggle = move || picked.update(|p| *p = if *p == Some(i) { None } else { Some(i) });
                                        let upscale = s(&r, "upscaleWarning");
                                        let audio_mode_v = s(&r, "audioMode");
                                        view! {
                                            <tr
                                                on:click=move |_| toggle()
                                                class=move || if selected() { "border-b border-zinc-800/50 cursor-pointer transition-colors bg-blue-900/20 light:bg-blue-100 border-blue-800/50" } else { "border-b border-zinc-800/50 cursor-pointer transition-colors hover:bg-muted/60" }
                                            >
                                                <td class="py-2.5 pl-4 pr-2">
                                                    <div class=move || if selected() { "h-3.5 w-3.5 rounded-full border-2 flex items-center justify-center shrink-0 border-blue-400 bg-blue-400" } else { "h-3.5 w-3.5 rounded-full border-2 flex items-center justify-center shrink-0 border-zinc-600" }>
                                                        <Show when=selected><div class="h-1.5 w-1.5 rounded-full bg-white"></div></Show>
                                                    </div>
                                                </td>
                                                <td class="py-2.5 px-2 max-w-xs">
                                                    <div class="flex items-start gap-1.5">
                                                        {(!ql.is_empty()).then(|| view! { <span class=format!("shrink-0 mt-0.5 rounded px-1 py-0 text-[10px] font-semibold {}", quality_class(ql))>{ql}</span> })}
                                                        {(!upscale.is_empty()).then(|| view! { <span class="shrink-0 mt-0.5 rounded bg-orange-950 px-1 py-0 text-[10px] font-semibold text-orange-300" title=upscale.clone()>"⚠ fake 4K?"</span> })}
                                                        <span class=move || if selected() { "leading-tight text-xs line-clamp-2 text-foreground font-medium" } else { "leading-tight text-xs line-clamp-2 text-foreground/80" }>{title.clone()}</span>
                                                    </div>
                                                </td>
                                                <td class="py-2.5 px-2 hidden sm:table-cell"><span class="text-xs text-zinc-500 truncate block max-w-[130px]">{s(&r, "indexerName")}</span></td>
                                                <td class="py-2.5 px-2 text-right">
                                                    <span class=format!("text-xs font-medium {}", if seeds > 50 { "text-green-400 light:text-green-700" } else if seeds > 5 { "text-yellow-400 light:text-yellow-800" } else { "text-red-400 light:text-red-700" })>{seeds}</span>
                                                </td>
                                                <td class="py-2.5 px-2 text-right hidden md:table-cell"><span class="text-xs text-zinc-500">{size(n(&r, "size"))}</span></td>
                                                <td class="py-2.5 px-2 text-right hidden lg:table-cell">
                                                    {match lang(&title) {
                                                        Some(code) => view! { <span class="text-[10px] font-medium bg-zinc-700 text-zinc-300 rounded px-1">{code.to_uppercase()}</span> }.into_any(),
                                                        None => view! { <span class="text-[10px] text-zinc-500">"—"</span> }.into_any(),
                                                    }}
                                                </td>
                                                <td class="py-2.5 px-2 text-right hidden lg:table-cell">
                                                    {match audio_mode_v.as_str() {
                                                        "dub" => view! { <span class="text-[10px] font-medium rounded px-1 bg-sky-950 text-sky-300">"Dub"</span> }.into_any(),
                                                        "sub" => view! { <span class="text-[10px] font-medium rounded px-1 bg-amber-950 text-amber-300">"Sub"</span> }.into_any(),
                                                        _ => view! { <span class="text-[10px] text-zinc-500">"—"</span> }.into_any(),
                                                    }}
                                                </td>
                                                <td class="py-2.5 px-2 text-right hidden lg:table-cell"><span class="text-xs text-muted-foreground">{age(&s(&r, "publishDate"))}</span></td>
                                                <td class="py-2.5 pl-2 pr-4 text-right">
                                                    <button
                                                        on:click=move |ev| { ev.stop_propagation(); toggle(); }
                                                        class=move || if selected() { "rounded px-2 py-0.5 text-xs font-medium transition-colors bg-blue-600 text-white" } else { "rounded px-2 py-0.5 text-xs font-medium transition-colors bg-zinc-700 hover:bg-zinc-600 text-zinc-300" }
                                                    >
                                                        {move || if selected() { "Selected" } else { "Pick" }}
                                                    </button>
                                                </td>
                                            </tr>
                                        }
                                    }).collect_view()
                                }}
                            </tbody>
                        </table>
                    </Show>
                </div>

                <div class="shrink-0 border-t border-zinc-800 px-5 py-4 flex flex-col gap-3">
                    {move || match picked.get().and_then(|i| results.with(|r| r.get(i).cloned())) {
                        Some(r) => {
                            let title = s(&r, "title");
                            let short: String = title.chars().take(70).collect();
                            let more = if title.chars().count() > 70 { "…" } else { "" };
                            view! {
                                <p class="text-xs text-muted-foreground truncate">
                                    <span class="text-foreground font-medium">{format!("{short}{more}")}</span>
                                    {format!(" · {} · {} seeds", s(&r, "indexerName"), n(&r, "seeders") as i64)}
                                </p>
                            }
                                .into_any()
                        }
                        None => view! { <p class="text-xs text-zinc-500">"Select a release from the list above."</p> }.into_any(),
                    }}
                    <div class="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
                        <div class="flex flex-col gap-1.5">
                            <div class="flex gap-2 items-center flex-wrap">
                                <span class="text-xs text-zinc-500">"Retention:"</span>
                                {is_old.then(|| view! {
                                    <button
                                        on:click=move |_| duration.set("quick")
                                        class=move || if duration.get() == "quick" { "rounded px-2.5 py-1 text-xs font-medium transition-colors bg-amber-900 text-amber-300 ring-1 ring-amber-600" } else { "rounded px-2.5 py-1 text-xs font-medium transition-colors bg-zinc-800 text-zinc-400 hover:bg-zinc-700" }
                                    >
                                        "48hr"
                                    </button>
                                })}
                                <button
                                    on:click=move |_| duration.set("longterm")
                                    class=move || if duration.get() == "longterm" { "rounded px-2.5 py-1 text-xs font-medium transition-colors bg-blue-950 text-blue-300 ring-1 ring-blue-700" } else { "rounded px-2.5 py-1 text-xs font-medium transition-colors bg-zinc-800 text-zinc-400 hover:bg-zinc-700" }
                                >
                                    "Long-term"
                                </button>
                            </div>
                            <div class="flex gap-2 items-center">
                                <span class="text-xs text-zinc-500">"Language:"</span>
                                <select on:change=move |ev| language.set(event_target_value(&ev)) class="rounded px-1.5 py-0.5 text-xs bg-zinc-900 border border-zinc-700 text-zinc-300 focus:outline-none">
                                    {LANGUAGE_OPTIONS.iter().map(|(v, l)| view! { <option value=*v selected=move || language.get() == *v>{*l}</option> }).collect_view()}
                                </select>
                            </div>
                            {is_tv.then(|| view! {
                                <div class="flex gap-2 items-center">
                                    <span class="text-xs text-zinc-500">"Audio:"</span>
                                    <select on:change=move |ev| audio_mode.set(event_target_value(&ev)) class="rounded px-1.5 py-0.5 text-xs bg-zinc-900 border border-zinc-700 text-zinc-300 focus:outline-none">
                                        {AUDIO_OPTIONS.iter().map(|(v, l)| view! { <option value=*v selected=move || audio_mode.get() == *v>{*l}</option> }).collect_view()}
                                    </select>
                                </div>
                            })}
                            <p class="text-[10px] text-muted-foreground">"Interactive picks always go to admin queue regardless of retention."</p>
                        </div>
                        <div class="flex gap-2 items-center self-end sm:self-auto">
                            {move || local_error.get().map(|e| view! { <span class="text-xs text-red-400 light:text-red-700 max-w-[180px]">{e}</span> })}
                            <button on:click=move |_| on_close.run(()) class="rounded-lg border border-border px-4 py-2 text-sm text-foreground hover:bg-muted transition-colors">"Cancel"</button>
                            <button
                                on:click=move |_| submit()
                                disabled=move || picked.get().is_none() || submitting.get()
                                class="rounded-lg bg-blue-600 hover:bg-blue-500 disabled:opacity-40 px-4 py-2 text-sm font-semibold text-white transition-colors min-w-[110px] text-center"
                            >
                                {move || if submitting.get() { "Requesting…".to_owned() } else { format!("Request ({})", if duration.get() == "quick" { "48hr" } else { "Long-term" }) }}
                            </button>
                        </div>
                    </div>
                </div>
            </div>
        </div>
        </Portal>
    }
}

/// The reference's `GrabConfirmModal`: the ranked candidates one at a time, clean ones first.
#[component]
pub fn GrabConfirm(
    target: GrabTarget,
    on_close: Callback<()>,
    #[prop(optional)] on_grabbed: Option<Callback<()>>,
) -> impl IntoView {
    let data = RwSignal::new(None::<Value>);
    let loading = RwSignal::new(true);
    let refreshing = RwSignal::new(false);
    let load_error = RwSignal::new(String::new());
    let pointer = RwSignal::new(0usize);
    let revealed = RwSignal::new(false);
    let pending_override = RwSignal::new(false);
    let grabbing = RwSignal::new(false);
    let grab_error = RwSignal::new(String::new());
    let grabbed_title = RwSignal::new(None::<String>);
    let manual = RwSignal::new(false);
    let manual_error = RwSignal::new(None::<String>);
    let target_query = match target.item_id {
        Some(id) => format!("itemId={id}"),
        None => format!("tmdbId={}&type={}", target.tmdb_id, target.media_type),
    };
    let force = target.allow_regrab;
    let target = StoredValue::new(target);

    let load = move |refresh: bool| {
        if refresh {
            refreshing.set(true)
        } else {
            loading.set(true)
        }
        load_error.set(String::new());
        let path = format!(
            "/api/grab/candidates?{target_query}{}",
            if refresh { "&refresh=true" } else { "" }
        );
        leptos::task::spawn_local(async move {
            match api::get::<Value>(path).await {
                Ok(found) => {
                    data.set(Some(found));
                    pointer.set(0);
                    revealed.set(false);
                    pending_override.set(false);
                }
                Err(err) => load_error.set(if err.message.is_empty() {
                    format!("HTTP {}", err.status)
                } else {
                    err.message
                }),
            }
            loading.set(false);
            refreshing.set(false);
        });
    };
    let load = StoredValue::new(load);
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            load.with_value(|l| l(false));
        }
    });

    let tier = move |name: &str| {
        data.with(|d| {
            d.as_ref()
                .and_then(|d| d[name].as_array().cloned())
                .unwrap_or_default()
        })
    };
    let active = Memo::new(move |_| {
        let mut list = tier("tier1");
        if revealed.get() {
            list.extend(tier("tier2"));
        }
        list
    });
    let current = Memo::new(move |_| active.with(|a| a.get(pointer.get()).cloned()));
    let in_tier2 = move || pointer.get() >= tier("tier1").len();

    let commit = move |candidate: Value, override_: bool| {
        let Some(item_id) = data.with_untracked(|d| d.as_ref().map(|d| d["itemId"].clone())) else {
            return;
        };
        grabbing.set(true);
        grab_error.set(String::new());
        let fallback = s(&candidate["result"], "title");
        let body = json!({ "itemId": item_id, "release": candidate["result"], "override": override_, "force": force });
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/grab/confirm", body).await {
                Ok(answer) => {
                    grabbed_title.set(Some(
                        answer["title"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or(fallback),
                    ));
                    if let Some(cb) = on_grabbed {
                        cb.try_run(());
                    }
                }
                Err(err) => grab_error.set(if err.message.is_empty() {
                    format!("HTTP {}", err.status)
                } else {
                    err.message
                }),
            }
            grabbing.set(false);
            pending_override.set(false);
        });
    };

    let manual_submit = Callback::new(
        move |(release, _dur, _lang, _audio): (Value, String, String, String)| {
            let Some(item_id) = data.with_untracked(|d| d.as_ref().map(|d| d["itemId"].clone()))
            else {
                manual_error.set(Some("Candidates not loaded yet".into()));
                return;
            };
            let fallback = s(&release, "title");
            let body =
                json!({ "itemId": item_id, "release": release, "override": true, "force": force });
            leptos::task::spawn_local(async move {
                match api::post::<Value>("/api/grab/confirm", body).await {
                    Ok(answer) => {
                        grabbed_title.set(Some(
                            answer["title"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or(fallback),
                        ));
                        if let Some(cb) = on_grabbed {
                            cb.try_run(());
                        }
                        manual.set(false);
                    }
                    Err(err) => manual_error.set(Some(if err.message.is_empty() {
                        format!("HTTP {}", err.status)
                    } else {
                        err.message
                    })),
                }
            });
        },
    );

    let header = move || {
        if grabbed_title.get().is_some() {
            return "Grabbed".to_owned();
        }
        if data.get().is_none() || loading.get() {
            return "Loading…".to_owned();
        }
        match current.get() {
            Some(_) => {
                let hidden = tier("tier2").len();
                let more = if !revealed.get() && hidden > 0 {
                    format!(" · {hidden} more hidden")
                } else {
                    String::new()
                };
                format!(
                    "{} ({} of {}{more})",
                    if in_tier2() {
                        "Gated/dead release"
                    } else {
                        "Best match"
                    },
                    pointer.get() + 1,
                    active.get().len()
                )
            }
            None => "No more releases".to_owned(),
        }
    };
    let settled = move || {
        grabbed_title.get().is_none()
            && !loading.get()
            && !refreshing.get()
            && load_error.get().is_empty()
    };
    let needs_search = move || {
        data.with(|d| {
            d.as_ref()
                .is_some_and(|d| d["needsSearch"].as_bool() == Some(true))
        })
    };
    let heading = StoredValue::new(target.with_value(|t| {
        format!(
            "{}{} — ",
            t.title,
            t.year.map(|y| format!(" ({y})")).unwrap_or_default()
        )
    }));
    let btn_main = "flex-1 rounded-md bg-sky-700 px-3 py-2 text-sm font-medium text-white hover:bg-sky-600 disabled:opacity-50";
    let btn_alt = "flex-1 rounded-md bg-zinc-700 px-3 py-2 text-sm text-white light:text-foreground hover:bg-zinc-600 disabled:opacity-50";
    let btn_cancel =
        "rounded-md border border-zinc-700 px-3 py-2 text-sm text-zinc-300 hover:bg-zinc-800";

    view! {
        <Show
            when=move || !manual.get()
            fallback=move || {
                let d = data.get();
                view! {
                    <TorrentPick
                        target=target.get_value()
                        default_language=d.as_ref().map(|d| s(d, "language")).filter(|l| !l.is_empty()).unwrap_or_else(|| "any".into())
                        default_audio=d.as_ref().map(|d| s(d, "audioMode")).filter(|l| !l.is_empty()).unwrap_or_else(|| "any".into())
                        on_close=on_close
                        on_submit=manual_submit
                        submit_error=manual_error
                    />
                }
            }
        >
            <Portal>
            <div class="site-pages fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4" on:click=move |_| on_close.run(())>
                <div use:focus_trap=on_close role="dialog" aria-modal="true" aria-labelledby="grab-confirm-title" on:click=|ev| ev.stop_propagation() class="w-full max-w-lg rounded-xl border border-zinc-700 bg-zinc-900 p-5 shadow-2xl">
                    <div class="mb-4 flex items-start justify-between">
                        <div>
                            <h2 id="grab-confirm-title" class="text-base font-semibold text-zinc-100">"Confirm grab"</h2>
                            <p class="mt-0.5 text-xs text-zinc-400 line-clamp-1">
                                {heading.get_value()}{header}
                            </p>
                        </div>
                        <button on:click=move |_| on_close.run(()) class="text-zinc-500 hover:text-zinc-300" aria-label="Close">"✕"</button>
                    </div>

                    {move || grabbed_title.get().map(|title| view! {
                        <div class="flex flex-col gap-3">
                            <p class="rounded-md bg-green-900/40 light:bg-green-100 px-3 py-2 text-xs text-green-300 light:text-green-800">{format!("Sent to your download client — downloading now. {title}")}</p>
                            <button on:click=move |_| on_close.run(()) class="rounded-md bg-zinc-700 px-4 py-2 text-sm font-medium text-white light:text-foreground hover:bg-zinc-600">"Close"</button>
                        </div>
                    })}

                    <Show when=move || grabbed_title.get().is_none() && (loading.get() || refreshing.get())>
                        <p class="rounded-md bg-zinc-800 px-3 py-2 text-xs text-zinc-400">{move || if refreshing.get() { "Refreshing…" } else { "Loading candidates…" }}</p>
                    </Show>

                    <Show when=move || grabbed_title.get().is_none() && !loading.get() && !refreshing.get() && !load_error.get().is_empty()>
                        <div class="flex flex-col gap-2">
                            <p class="rounded-md bg-red-900/40 light:bg-red-100 px-3 py-2 text-xs text-red-300 light:text-red-800">{move || load_error.get()}</p>
                            <button on:click=move |_| load.with_value(|l| l(false)) class="rounded-md bg-zinc-700 px-3 py-2 text-sm text-white light:text-foreground hover:bg-zinc-600">"Try again"</button>
                        </div>
                    </Show>

                    <Show when=move || settled() && needs_search()>
                        <div class="flex flex-col gap-2">
                            <p class="rounded-md bg-zinc-800 px-3 py-2 text-xs text-zinc-400">"No cached search yet for this item — click Refresh to search indexers now."</p>
                            <div class="flex gap-2">
                                <button on:click=move |_| load.with_value(|l| l(true)) class=btn_main>"Refresh"</button>
                                <button on:click=move |_| manual.set(true) class=btn_alt>"Search manually"</button>
                            </div>
                            <button on:click=move |_| on_close.run(()) class=btn_cancel>"Cancel"</button>
                        </div>
                    </Show>

                    {move || (settled() && data.get().is_some() && !needs_search()).then(|| match current.get() {
                        Some(candidate) => {
                            let d = data.get().unwrap_or_default();
                            let r = candidate["result"].clone();
                            let title = s(&r, "title");
                            let ql = quality(&title);
                            let seeds = n(&r, "seeders") as i64;
                            let lang_pref = s(&d, "language");
                            let audio_pref = s(&d, "audioMode");
                            let gates: Vec<String> = candidate["gates"].as_array().map(|g| g.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
                            let upscale = s(&candidate, "upscaleWarning");
                            let for_grab = candidate.clone();
                            let for_override = candidate.clone();
                            view! {
                                <div class="flex flex-col gap-3">
                                    <div class="rounded-lg bg-zinc-950/60 p-3 ring-1 ring-white/5">
                                        <div class="flex items-start gap-1.5">
                                            {(!ql.is_empty()).then(|| view! { <span class=format!("shrink-0 mt-0.5 rounded px-1 py-0 text-[10px] font-semibold {}", quality_class(ql))>{ql}</span> })}
                                            <span class="text-xs leading-tight text-zinc-200 line-clamp-3">{title.clone()}</span>
                                        </div>
                                        <div class="mt-2 flex flex-wrap items-center gap-1.5 text-[10px]">
                                            <span class={if seeds > 0 { "text-zinc-400" } else { "text-red-400 light:text-red-700" }}>{format!("{seeds} seed{}", if seeds == 1 { "" } else { "s" })}</span>
                                            <span class="text-zinc-600">"·"</span>
                                            <span class="text-zinc-500">{size(n(&r, "size"))}</span>
                                            <span class="text-zinc-600">"·"</span>
                                            <span class="text-zinc-500">{age(&s(&r, "publishDate"))}</span>
                                            <span class="text-zinc-600">"·"</span>
                                            <span class="text-zinc-500">{s(&r, "indexerName")}</span>
                                            <span class="text-zinc-600">"·"</span>
                                            <span class="text-zinc-500">{format!("score {}", n(&candidate, "score").round())}</span>
                                            {(lang_pref != "any" && lang(&title) == Some(lang_pref.as_str())).then(|| view! { <span class="rounded bg-emerald-900/50 light:bg-emerald-100 px-1 py-0.5 text-emerald-300 light:text-emerald-800">"✓ your language"</span> })}
                                            {(audio_pref != "any" && audio(&title) == Some(audio_pref.as_str())).then(|| view! { <span class="rounded bg-emerald-900/50 light:bg-emerald-100 px-1 py-0.5 text-emerald-300 light:text-emerald-800">"✓ your audio"</span> })}
                                            {gates.into_iter().map(|g| {
                                                let label = match g.as_str() { "blocklisted" => "blocklisted".to_owned(), "dead" => "no seeders".to_owned(), "sample" => "sample".to_owned(), "oversize" => "oversize".to_owned(), other => other.to_owned() };
                                                view! { <span class="rounded bg-amber-900/50 light:bg-amber-100 px-1 py-0.5 text-amber-300 light:text-amber-800">{label}</span> }
                                            }).collect_view()}
                                            {(!upscale.is_empty()).then(|| view! { <span class="rounded bg-orange-900/50 light:bg-orange-100 px-1 py-0.5 text-orange-300 light:text-orange-800" title=upscale.clone()>"⚠ possible fake 4K"</span> })}
                                            {(seeds <= 0).then(|| view! { <span class="rounded bg-red-900/50 light:bg-red-100 px-1 py-0.5 text-red-300 light:text-red-800">"0 seeders"</span> })}
                                        </div>
                                    </div>
                                    {move || if pending_override.get() {
                                        let c = for_override.clone();
                                        view! {
                                            <div class="flex flex-col gap-2 rounded-md bg-amber-900/20 light:bg-amber-100 p-3 ring-1 ring-amber-700/40">
                                                <p class="text-xs text-amber-200 light:text-amber-800">"This release is gated or has no seeders — auto-pick would have skipped it. Grab it anyway?"</p>
                                                <div class="flex gap-2">
                                                    <button disabled=move || grabbing.get() on:click=move |_| commit(c.clone(), true) class="flex-1 rounded-md bg-amber-700 px-3 py-2 text-sm font-medium text-white hover:bg-amber-600 disabled:opacity-50">
                                                        {move || if grabbing.get() { "Grabbing…" } else { "Yes, grab anyway" }}
                                                    </button>
                                                    <button disabled=move || grabbing.get() on:click=move |_| pending_override.set(false) class="flex-1 rounded-md bg-zinc-700 px-3 py-2 text-sm text-white light:text-foreground hover:bg-zinc-600">"Back"</button>
                                                </div>
                                            </div>
                                        }
                                            .into_any()
                                    } else {
                                        let c = for_grab.clone();
                                        view! {
                                            <div class="flex flex-col gap-2">
                                                <Show when=move || !grab_error.get().is_empty()>
                                                    <p class="rounded-md bg-red-900/40 light:bg-red-100 px-3 py-2 text-xs text-red-300 light:text-red-800">{move || grab_error.get()}</p>
                                                </Show>
                                                <div class="flex gap-2">
                                                    <button
                                                        disabled=move || grabbing.get()
                                                        on:click=move |_| if in_tier2() { pending_override.set(true) } else { commit(c.clone(), false) }
                                                        class=btn_main
                                                    >
                                                        {move || if grabbing.get() { "Grabbing…" } else { "Grab this" }}
                                                    </button>
                                                    <button disabled=move || grabbing.get() on:click=move |_| { pointer.update(|p| *p += 1); pending_override.set(false); } class=btn_alt>"Next best"</button>
                                                </div>
                                                <div class="flex gap-2">
                                                    <button on:click=move |_| load.with_value(|l| l(true)) disabled=move || grabbing.get() class="flex-1 rounded-md border border-zinc-700 px-3 py-2 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50">"Refresh"</button>
                                                    <button on:click=move |_| manual.set(true) disabled=move || grabbing.get() class="flex-1 rounded-md border border-zinc-700 px-3 py-2 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50">"Search manually"</button>
                                                    <button on:click=move |_| on_close.run(()) disabled=move || grabbing.get() class="flex-1 rounded-md border border-zinc-700 px-3 py-2 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50">"Cancel"</button>
                                                </div>
                                            </div>
                                        }
                                            .into_any()
                                    }}
                                </div>
                            }
                                .into_any()
                        }
                        None if !revealed.get() && !tier("tier2").is_empty() => view! {
                            <div class="flex flex-col gap-2">
                                <p class="rounded-md bg-amber-900/30 light:bg-amber-100 px-3 py-2 text-xs text-amber-200 light:text-amber-800">"No more clean, seeded releases. Remaining options failed a gate or have no seeds."</p>
                                <div class="flex gap-2">
                                    <button on:click=move |_| revealed.set(true) class="flex-1 rounded-md bg-amber-700 px-3 py-2 text-sm font-medium text-white hover:bg-amber-600">"Show gated/dead anyway"</button>
                                    <button on:click=move |_| manual.set(true) class=btn_alt>"Search manually"</button>
                                </div>
                                <button on:click=move |_| on_close.run(()) class=btn_cancel>"Cancel"</button>
                            </div>
                        }
                            .into_any(),
                        None => view! {
                            <div class="flex flex-col gap-2">
                                <p class="rounded-md bg-zinc-800 px-3 py-2 text-xs text-zinc-400">"No more releases found for this title. Try a manual search, or Refresh to search indexers again."</p>
                                <div class="flex gap-2">
                                    <button on:click=move |_| load.with_value(|l| l(true)) class=btn_main>"Refresh"</button>
                                    <button on:click=move |_| manual.set(true) class=btn_alt>"Search manually"</button>
                                </div>
                                <button on:click=move |_| on_close.run(()) class=btn_cancel>"Cancel"</button>
                            </div>
                        }
                            .into_any(),
                    })}
                </div>
            </div>
            </Portal>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_stays_in_flight_until_it_fails() {
        let owner = Owner::new();
        owner.with(|| {
            let (sent, error) = (RwSignal::new(false), RwSignal::new(None));
            let busy = in_flight(sent, error);
            assert!(!busy.get_untracked());
            sent.set(true);
            assert!(busy.get_untracked());
            error.set(Some("HTTP 502".to_owned()));
            assert!(!busy.get_untracked());
            // Sending again clears the message first.
            error.set(None);
            assert!(busy.get_untracked());
        });
    }
}
