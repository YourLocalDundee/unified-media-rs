//! `/admin/subtitles` — the subtitle want list: scan the library, download pending (a polled
//! job), recheck skipped, the per-series episode-numbering override, and the filtered list with
//! skip and delete.

use leptos::prelude::*;
use serde_json::{json, Value};

use crate::api::{self, Method};
use crate::grab::{n, s};
use crate::icons;
use crate::pages::admin::AdminLayout;
use crate::ui::{action_failed, empty_text, enc, DoubleClick, Pager};

fn status_colour(status: &str) -> &'static str {
    match status {
        "wanted" => "bg-yellow-700 text-white",
        "downloaded" => "bg-green-600 text-white",
        "skipped" => "bg-zinc-600 text-white light:text-foreground",
        "failed" => "bg-red-600 text-white",
        _ => "bg-zinc-700 text-white light:text-foreground",
    }
}

fn rel(ms: i64) -> String {
    let d = crate::ui::now_ms() - ms;
    if d < 60_000 {
        "just now".into()
    } else if d < 3_600_000 {
        format!("{}m ago", d / 60_000)
    } else if d < 86_400_000 {
        format!("{}h ago", d / 3_600_000)
    } else {
        format!("{}d ago", d / 86_400_000)
    }
}

/// How many pages the list with this filter has, from the server's counts; at least one.
fn pages_of(counts: &Value, filter: &str) -> i64 {
    let rows = if filter == "all" {
        n(counts, "total")
    } else {
        n(&counts["counts"], filter)
    };
    ((rows / n(counts, "pageSize").max(1.0)).ceil() as i64).max(1)
}

#[component]
pub fn Subtitles() -> impl IntoView {
    let items = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let filter = RwSignal::new("all");
    let scanning = RwSignal::new(false);
    let downloading = RwSignal::new(false);
    let rechecking = RwSignal::new(false);
    let scan_result = RwSignal::new(None::<String>);
    let dl_result = RwSignal::new(None::<String>);
    let recheck_result = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let numbering = RwSignal::new(Vec::<Value>::new());
    let numbering_saving = RwSignal::new(None::<String>);

    // How many there are of each status, on every page of the list, and how long a page is.
    let counts = RwSignal::new(None::<Value>);
    let page = RwSignal::new(1i64);
    let failed = RwSignal::new(false);
    let newest = StoredValue::new(0u32);
    let fetch_items = move || {
        // `None` once the page has been left.
        let Some(mine) = newest.try_update_value(|n| {
            *n += 1;
            *n
        }) else {
            return;
        };
        loading.set(true);
        let (f, at) = (filter.get_untracked(), page.get_untracked());
        leptos::task::spawn_local(async move {
            let answer = async {
                let c = api::get::<Value>("/api/subtitle/counts").await?;
                let offset = (at - 1) * n(&c, "pageSize") as i64;
                let f = if f == "all" { "" } else { f };
                let l = api::get::<Vec<Value>>(format!("/api/subtitle?filter={f}&offset={offset}"))
                    .await?;
                Ok::<_, api::ApiError>((c, l))
            }
            .await;
            // Another tab may have been opened meanwhile.
            if newest.try_get_value() != Some(mine) {
                return;
            }
            match answer {
                Ok((c, l)) => {
                    let last = pages_of(&c, f);
                    counts.set(Some(c));
                    items.set(l);
                    failed.set(false);
                    // The last rows of the last page may just have been deleted.
                    if at > last {
                        page.set(last);
                    }
                }
                Err(e) => {
                    failed.set(true);
                    error.set(Some(if e.status == 0 {
                        "Network error".into()
                    } else {
                        "Failed to load subtitles".into()
                    }));
                }
            }
            loading.set(false);
        });
    };
    let fetch_numbering = move || {
        leptos::task::spawn_local(async move {
            if let Ok(list) = api::get::<Vec<Value>>("/api/media/series/subtitle-numbering").await {
                let _ = numbering.try_set(list);
            }
        });
    };
    Effect::new(move |started: Option<()>| {
        filter.track();
        page.track();
        fetch_items();
        if started.is_none() {
            fetch_numbering();
        }
    });

    let set_mode = move |series: String, mode: Option<&'static str>| {
        numbering_saving.set(Some(series.clone()));
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Patch,
                format!("/api/media/series/{}/subtitle-numbering", enc(&series)),
                Some(json!({ "mode": mode })),
            )
            .await
            {
                Ok(_) => fetch_numbering(),
                Err(e) => error.set(Some(if e.status == 0 {
                    "Network error".into()
                } else {
                    "Failed to update numbering mode".into()
                })),
            }
            numbering_saving.set(None);
        });
    };
    let scan = move || {
        scanning.set(true);
        scan_result.set(None);
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/subtitle/scan", json!({})).await {
                Ok(d) => {
                    scan_result.set(Some(format!(
                        "Scanned {} items, {} new wanted, {} orphaned pruned",
                        n(&d, "scanned") as i64,
                        n(&d, "created") as i64,
                        n(&d, "pruned") as i64
                    )));
                    fetch_items();
                    fetch_numbering();
                }
                Err(e) => error.set(Some(if e.status == 0 {
                    "Scan error".into()
                } else {
                    "Scan failed".into()
                })),
            }
            scanning.set(false);
        });
    };
    let recheck = move || {
        rechecking.set(true);
        recheck_result.set(None);
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/subtitle/recheck", json!({})).await {
                Ok(d) => {
                    recheck_result.set(Some(format!("{} skipped items reset to wanted — run \"Download Pending\" to re-search them", n(&d, "reset") as i64)));
                    fetch_items();
                }
                Err(e) => error.set(Some(if e.status == 0 {
                    "Recheck error".into()
                } else {
                    "Recheck failed".into()
                })),
            }
            rechecking.set(false);
        });
    };
    let download = move || {
        downloading.set(true);
        dl_result.set(None);
        leptos::task::spawn_local(async move {
            let job = match api::post::<Value>("/api/subtitle/download", json!({})).await {
                Ok(d) => s(&d, "jobId"),
                Err(e) => {
                    error.set(Some(if e.status == 0 {
                        "Download error".into()
                    } else {
                        "Download failed".into()
                    }));
                    downloading.set(false);
                    return;
                }
            };
            for _ in 0..300 {
                crate::browser::sleep(1000).await;
                let Ok(j) = api::get::<Value>(format!("/api/jobs/{}", enc(&job))).await else {
                    error.set(Some(
                        "Lost track of the download. It may still be running.".into(),
                    ));
                    break;
                };
                match j["status"].as_str() {
                    Some("done") => {
                        let r = &j["result"];
                        let msg = if r.is_object() {
                            format!(
                                "{} downloaded, {} skipped, {} failed{}",
                                n(r, "downloaded") as i64,
                                n(r, "skipped") as i64,
                                n(r, "failed") as i64,
                                if r["quotaExhausted"].as_bool() == Some(true) {
                                    " — daily quota exhausted, rest left for tomorrow"
                                } else {
                                    ""
                                }
                            )
                        } else {
                            "Done".into()
                        };
                        let _ = dl_result.try_set(Some(msg));
                        fetch_items();
                        fetch_numbering();
                        break;
                    }
                    Some("failed") => {
                        let _ = error.try_set(Some(
                            j["error"].as_str().unwrap_or("Download failed").to_owned(),
                        ));
                        break;
                    }
                    _ => {}
                }
            }
            let _ = downloading.try_set(false);
        });
    };
    let clicks = DoubleClick::new();
    let skip = move |id: i64| {
        if clicks.is_second() {
            return;
        }
        leptos::task::spawn_local(async move {
            if let Err(e) = api::write::<Value>(
                Method::Patch,
                format!("/api/subtitle/{id}"),
                Some(json!({ "status": "skipped" })),
            )
            .await
            {
                error.set(Some(action_failed("skip the subtitle", &e)));
            }
            fetch_items();
        });
    };
    let delete = move |id: i64| {
        if !crate::browser::confirm("Delete this subtitle entry?") {
            return;
        }
        leptos::task::spawn_local(async move {
            if let Err(e) =
                api::write::<Value>(Method::Delete, format!("/api/subtitle/{id}"), None).await
            {
                error.set(Some(action_failed("delete the subtitle entry", &e)));
            }
            fetch_items();
        });
    };
    let banner = |sig: RwSignal<Option<String>>, box_cls: &'static str, btn_cls: &'static str| {
        move || {
            sig.get().map(|m| view! {
            <div class=format!("rounded-lg border px-4 py-3 text-sm flex justify-between {box_cls}")>
                {m}
                <button on:click=move |_| sig.set(None) class=btn_cls>"✕"</button>
            </div>
        })
        }
    };
    let count = move |st: &'static str| {
        move || {
            counts.with(|c| match c {
                Some(c) => (n(&c["counts"], st) as i64).to_string(),
                None => "—".into(),
            })
        }
    };
    let th = "px-4 py-3 font-medium";
    view! {
        <AdminLayout title="Subtitles">
            <div class="space-y-6">
                <div class="flex flex-wrap items-center justify-between gap-3">
                    <h1 class="text-2xl font-bold text-foreground">"Subtitles"</h1>
                    <div class="flex flex-wrap gap-2">
                        <button on:click=move |_| scan() disabled=move || scanning.get() class="flex items-center gap-2 px-4 py-2 rounded-lg bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 disabled:opacity-50">
                            {move || scanning.get().then(|| icons::loader2("w-4 h-4 animate-spin"))}"Scan Library"
                        </button>
                        <button on:click=move |_| download() disabled=move || downloading.get() class="flex items-center gap-2 px-4 py-2 rounded-lg bg-green-600 text-white text-sm font-medium hover:bg-green-700 disabled:opacity-50">
                            {move || downloading.get().then(|| icons::loader2("w-4 h-4 animate-spin"))}"Download Pending"
                        </button>
                        <button
                            on:click=move |_| recheck()
                            disabled=move || rechecking.get()
                            title="Reset 'skipped' items to 'wanted' so the next download pass re-searches them — OpenSubtitles' catalog grows over time. Also runs automatically every Sunday 2:30 AM."
                            class="flex items-center gap-2 px-4 py-2 rounded-lg bg-zinc-700 text-white light:text-foreground text-sm font-medium hover:bg-zinc-600 disabled:opacity-50"
                        >
                            {move || rechecking.get().then(|| icons::loader2("w-4 h-4 animate-spin"))}"Recheck Skipped"
                        </button>
                    </div>
                </div>
                {banner(error, "bg-red-900/30 light:bg-red-100 border-red-700 text-red-300 light:text-red-800", "text-red-400 light:text-red-700 hover:text-red-200")}
                {banner(scan_result, "bg-green-900/30 light:bg-green-100 border-green-700 text-green-300 light:text-green-800", "text-green-400 light:text-green-700 hover:text-green-200")}
                {banner(dl_result, "bg-blue-900/30 light:bg-blue-100 border-blue-700 text-blue-300 light:text-blue-800", "text-blue-400 light:text-blue-700 hover:text-blue-200")}
                {banner(recheck_result, "bg-zinc-800 border-zinc-600 text-zinc-300", "text-zinc-400 hover:text-zinc-200")}
                <div class="grid grid-cols-2 sm:grid-cols-4 gap-4">
                    {[("Wanted", "wanted", "text-yellow-400 light:text-yellow-800"), ("Downloaded", "downloaded", "text-green-400 light:text-green-700"), ("Skipped", "skipped", "text-muted-foreground"), ("Failed", "failed", "text-red-400 light:text-red-700")].into_iter().map(|(label, st, colour)| view! {
                        <div class="rounded-xl border border-border bg-card p-4">
                            <p class="text-xs text-muted-foreground">{label}</p>
                            <p class=format!("text-2xl font-bold {colour}")>{count(st)}</p>
                        </div>
                    }).collect_view()}
                </div>
                {move || {
                    let rows = numbering.get();
                    (!rows.is_empty()).then(|| view! {
                        <div class="rounded-xl border border-border bg-card overflow-x-auto">
                            <div class="px-4 py-3 border-b border-border">
                                <h2 class="text-sm font-semibold text-foreground">"Episode Numbering"</h2>
                                <p class="text-xs text-muted-foreground mt-0.5">"Shows with skipped subtitles, or a numbering scheme already detected/overridden. \"Absolute\" means OpenSubtitles files this show under one season with flat episode numbers instead of our arc-based seasons."</p>
                            </div>
                            <table class="w-full text-sm">
                                <thead><tr class="border-b border-border text-left text-xs text-muted-foreground uppercase tracking-wider"><th class=th>"Series"</th><th class=th>"Skipped"</th><th class=th>"Numbering"</th></tr></thead>
                                <tbody class="divide-y divide-border">
                                    {rows.into_iter().map(|r| {
                                        let id = s(&r, "id");
                                        let mode = r["subtitle_numbering"].as_str().map(str::to_owned);
                                        let now = mode.clone().unwrap_or_else(|| "auto".into());
                                        let id2 = id.clone();
                                        view! {
                                            <tr class="hover:bg-muted/30 transition-colors">
                                                <td class="px-4 py-3 font-medium text-foreground">{s(&r, "title")}</td>
                                                <td class="px-4 py-3 text-muted-foreground">{format!("{} / {}", n(&r, "skipped_count") as i64, n(&r, "total_count") as i64)}</td>
                                                <td class="px-4 py-3">
                                                    <select
                                                        disabled=move || numbering_saving.get().as_deref() == Some(id2.as_str())
                                                        on:change=move |ev| { let v = event_target_value(&ev); set_mode(id.clone(), match v.as_str() { "season" => Some("season"), "absolute" => Some("absolute"), _ => None }); }
                                                        class="text-xs px-2 py-1 rounded bg-muted border border-border text-foreground disabled:opacity-50"
                                                    >
                                                        <option value="auto" selected=now == "auto">{if mode.is_some() { "Auto" } else { "Auto (undetermined)" }}</option>
                                                        <option value="season" selected=now == "season">"Season-based"</option>
                                                        <option value="absolute" selected=now == "absolute">"Absolute"</option>
                                                    </select>
                                                </td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
                        </div>
                    })
                }}
                <div class="flex gap-1 border-b border-border">
                    {["all", "wanted", "downloaded", "skipped", "failed"].into_iter().map(|f| view! {
                        <button on:click=move |_| { page.set(1); filter.set(f); } class=move || format!("px-4 py-2 text-sm font-medium capitalize transition-colors border-b-2 -mb-px {}", if filter.get() == f { "border-primary text-primary" } else { "border-transparent text-muted-foreground hover:text-foreground" })>{f}</button>
                    }).collect_view()}
                </div>
                <div class="rounded-xl border border-border bg-card overflow-x-auto">
                    {move || {
                        if loading.get() {
                            return view! { <div class="flex items-center justify-center p-12 text-muted-foreground">{icons::loader2("w-5 h-5 animate-spin mr-2")}" Loading…"</div> }.into_any();
                        }
                        let f = filter.get();
                        let list = items.get();
                        if list.is_empty() && failed.get() {
                            return view! { <div class="text-center p-12 text-muted-foreground text-sm">{empty_text(true, "")}</div> }.into_any();
                        }
                        if list.is_empty() && f != "all" {
                            return view! { <div class="text-center p-12 text-muted-foreground text-sm">{format!("No {f} subtitles.")}</div> }.into_any();
                        }
                        if list.is_empty() {
                            return view! { <div class="text-center p-12 text-muted-foreground text-sm">"No subtitle entries found. Run \"Scan Library\" to populate."</div> }.into_any();
                        }
                        view! {
                            <table class="w-full text-sm">
                                <thead><tr class="border-b border-border text-left text-xs text-muted-foreground uppercase tracking-wider">
                                    {["Title", "Lang", "Type", "IMDB", "Status", "Subtitle File", "Updated", "Actions"].into_iter().map(|h| view! { <th class=th>{h}</th> }).collect_view()}
                                </tr></thead>
                                <tbody class="divide-y divide-border">
                                    {list.into_iter().map(|i| {
                                        let id = n(&i, "id") as i64;
                                        let title = s(&i, "title");
                                        let imdb = s(&i, "imdb_id");
                                        let status = s(&i, "status");
                                        let path = s(&i, "subtitle_path");
                                        let file = path.rsplit('/').next().unwrap_or("").to_owned();
                                        view! {
                                            <tr class="hover:bg-muted/30 transition-colors">
                                                <td class="px-4 py-3 font-medium text-foreground max-w-xs truncate" title=title.clone()>{title.clone()}</td>
                                                <td class="px-4 py-3"><span class="px-2 py-0.5 rounded text-xs bg-blue-900/40 light:bg-blue-100 text-blue-300 light:text-blue-800 font-mono">{s(&i, "language")}</span></td>
                                                <td class="px-4 py-3 text-muted-foreground">{s(&i, "media_item_type")}</td>
                                                <td class="px-4 py-3">
                                                    {if imdb.chars().any(|c| c.is_ascii_digit()) {
                                                        view! { <a href=format!("https://www.imdb.com/title/tt{imdb}") target="_blank" rel="noopener noreferrer" class="text-blue-400 light:text-blue-700 hover:underline font-mono text-xs">{format!("tt{imdb}")}</a> }.into_any()
                                                    } else {
                                                        view! { <span class="text-muted-foreground">"—"</span> }.into_any()
                                                    }}
                                                </td>
                                                <td class="px-4 py-3"><span class=format!("px-2 py-0.5 rounded text-xs font-medium {}", status_colour(&status))>{status.clone()}</span></td>
                                                <td class="px-4 py-3 text-muted-foreground text-xs max-w-xs truncate" title=path.clone()>{if path.is_empty() { "—".to_owned() } else { file }}</td>
                                                <td class="px-4 py-3 text-muted-foreground text-xs">{rel(n(&i, "updated_at") as i64)}</td>
                                                <td class="px-4 py-3">
                                                    <div class="flex gap-2">
                                                        {(status == "wanted").then(|| view! { <button on:click=move |_| skip(id) class="text-xs px-2 py-1 rounded bg-zinc-700 hover:bg-zinc-600 text-zinc-200">"Skip"</button> })}
                                                        <button on:click=move |_| delete(id) class="text-red-400 light:text-red-700 hover:text-red-300" title="Delete">{icons::trash2("w-4 h-4")}</button>
                                                    </div>
                                                </td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
                        }
                            .into_any()
                    }}
                </div>
                {move || counts.get().map(|c| view! { <Pager pages=pages_of(&c, filter.get()) page=page /> })}
            </div>
        </AdminLayout>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_come_from_the_whole_count() {
        let counts = json!({ "counts": { "wanted": 200, "skipped": 201, "failed": 0 }, "total": 401, "pageSize": 200 });
        assert_eq!(pages_of(&counts, "all"), 3);
        assert_eq!(pages_of(&counts, "wanted"), 1);
        assert_eq!(pages_of(&counts, "skipped"), 2);
        assert_eq!(pages_of(&counts, "failed"), 1);
    }
}
