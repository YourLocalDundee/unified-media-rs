//! `/history` — the viewer's watch history, a page at a time, filtered by kind.
//!
//! Browser-only, as in the reference: the list is the viewer's own and is fetched after hydrating.

use leptos::prelude::*;
use leptos_meta::Title;
use serde::{Deserialize, Serialize};

use crate::api::{self, ApiError};
use crate::icons;
use crate::ui::{load_failed, LoadError};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Event {
    id: i64,
    item_title: String,
    series_title: Option<String>,
    item_type: String,
    season_num: Option<i64>,
    episode_num: Option<i64>,
    progress_pct: Option<f64>,
    watched_sec: Option<i64>,
    completed: Option<i64>,
    started_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct HistoryPage {
    events: Vec<Event>,
    total: i64,
    pages: i64,
}

fn duration(sec: Option<i64>) -> Option<String> {
    let sec = sec.filter(|s| *s > 0)?;
    let (h, m) = (sec / 3600, (sec % 3600) / 60);
    Some(if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    })
}

/// "Today, 14:05", "Yesterday, 09:30", else the date — in the viewer's own time zone.
fn when(ms: i64) -> String {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::JsValue;
        let d = js_sys::Date::new(&JsValue::from_f64(ms as f64));
        let today = js_sys::Date::new_0();
        let yesterday = js_sys::Date::new_0();
        yesterday.set_date(today.get_date() - 1);
        let day = |x: &js_sys::Date| x.to_date_string().as_string().unwrap_or_default();
        let time = || {
            let opts = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&opts, &"hour".into(), &"2-digit".into());
            let _ = js_sys::Reflect::set(&opts, &"minute".into(), &"2-digit".into());
            d.to_locale_time_string_with_options("default", &opts)
                .as_string()
                .unwrap_or_default()
        };
        if day(&d) == day(&today) {
            return format!("Today, {}", time());
        }
        if day(&d) == day(&yesterday) {
            return format!("Yesterday, {}", time());
        }
        let opts = js_sys::Object::new();
        for (part, style) in [("month", "short"), ("day", "numeric"), ("year", "numeric")] {
            let _ = js_sys::Reflect::set(&opts, &part.into(), &style.into());
        }
        String::from(d.to_locale_date_string("default", &opts))
    }
    #[cfg(not(feature = "hydrate"))]
    crate::ui::date(ms)
}

/// The page to draw: signed out there is no history, any other refusal is a failure to say so.
fn page_or_error(answer: Result<HistoryPage, ApiError>) -> Result<HistoryPage, String> {
    match answer {
        Err(e) if e.status == 401 => Ok(HistoryPage::default()),
        other => other.map_err(|e| load_failed("your watch history", &e)),
    }
}

#[component]
pub fn History() -> impl IntoView {
    let page = RwSignal::new(1i64);
    let filter = RwSignal::new("all");
    let data = LocalResource::new(move || {
        let (p, f) = (page.get(), filter.get());
        api::get::<HistoryPage>(format!("/api/auth/history?page={p}&filter={f}"))
    });
    view! {
        <Title text="Watch History — Unified Media" />
        <div class="max-w-4xl mx-auto px-4 py-8 space-y-6">
            <div class="flex items-start justify-between gap-4 flex-wrap">
                <div>
                    <h1 class="text-2xl font-bold text-foreground">"Watch History"</h1>
                    {move || data.get().and_then(|d| d.ok()).map(|d| {
                        let total_watch: i64 = d.events.iter().map(|e| e.watched_sec.unwrap_or(0)).sum();
                        view! {
                            <p class="text-sm text-muted-foreground mt-1">
                                {format!("{} item{} · {} watched this page", d.total, if d.total == 1 { "" } else { "s" }, duration(Some(total_watch)).unwrap_or_else(|| "0m".into()))}
                            </p>
                        }
                    })}
                </div>
                <div class="flex rounded-lg border border-border overflow-hidden">
                    {["all", "movies", "episodes", "completed"].into_iter().map(|f| view! {
                        <button
                            on:click=move |_| { filter.set(f); page.set(1); }
                            class=move || format!("px-3 py-2 text-xs font-medium capitalize transition-colors {}", if filter.get() == f { "bg-primary text-primary-foreground" } else { "bg-card text-muted-foreground hover:bg-muted" })
                        >
                            {f}
                        </button>
                    }).collect_view()}
                </div>
            </div>
            {move || match data.get() {
                None => view! { <div class="flex justify-center py-16">{icons::loader2("h-6 w-6 animate-spin text-muted-foreground")}</div> }.into_any(),
                Some(result) => {
                    let d = match page_or_error(result) {
                        Ok(d) => d,
                        Err(message) => return view! { <LoadError message=message on_retry=Callback::new(move |_| data.refetch()) /> }.into_any(),
                    };
                    if d.events.is_empty() {
                        return view! {
                            <div class="flex flex-col items-center py-16 text-muted-foreground gap-3">
                                {icons::clock("h-10 w-10 opacity-30")}
                                <p class="text-sm">"No watch history yet. Start watching something!"</p>
                            </div>
                        }
                            .into_any();
                    }
                    let pages = d.pages;
                    view! {
                        <div class="space-y-2">
                            {d.events.into_iter().map(|ev| {
                                let done = ev.completed.unwrap_or(0) != 0;
                                let pct = ev.progress_pct.map(f64::round);
                                view! {
                                    <div class="flex items-center gap-4 rounded-xl border border-border bg-card px-4 py-3 hover:bg-muted/20 transition-colors">
                                        <div class="flex-shrink-0 text-muted-foreground">
                                            {if ev.item_type == "episode" { icons::tv("h-4 w-4").into_any() } else { icons::film("h-4 w-4").into_any() }}
                                        </div>
                                        <div class="flex-1 min-w-0">
                                            <div class="flex items-center gap-2 flex-wrap">
                                                <span class="font-medium text-sm truncate">
                                                    {match ev.series_title.clone() {
                                                        Some(series) => view! { <span class="text-muted-foreground">{series}</span> " · " {ev.item_title.clone()} }.into_any(),
                                                        None => view! { {ev.item_title.clone()} }.into_any(),
                                                    }}
                                                </span>
                                                {ev.season_num.zip(ev.episode_num).map(|(s, e)| view! {
                                                    <span class="text-xs text-muted-foreground bg-muted px-1.5 py-0.5 rounded">{format!("S{s}E{e}")}</span>
                                                })}
                                                {if done {
                                                    icons::check_circle2("h-3.5 w-3.5 text-green-400 flex-shrink-0").into_any()
                                                } else {
                                                    pct.map(|p| view! { <span class="text-xs text-muted-foreground">{format!("{p}%")}</span> }).into_any()
                                                }}
                                            </div>
                                            <div class="flex items-center gap-3 mt-0.5 text-xs text-muted-foreground">
                                                <span>{when(ev.started_at)}</span>
                                                {duration(ev.watched_sec).map(|w| view! { <span>{format!("{w} watched")}</span> })}
                                            </div>
                                        </div>
                                        {pct.filter(|_| !done).map(|p| view! {
                                            <div class="flex-shrink-0 w-16">
                                                <div class="h-1 bg-muted rounded-full overflow-hidden">
                                                    <div class="h-full bg-primary rounded-full" style=format!("width: {p}%")></div>
                                                </div>
                                            </div>
                                        })}
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                        {(pages > 1).then(|| view! {
                            <div class="flex justify-center gap-1">
                                {(1..=pages).map(|p| view! {
                                    <button
                                        on:click=move |_| page.set(p)
                                        class=move || format!("rounded px-3 py-1 text-sm {}", if page.get() == p { "bg-primary text-primary-foreground" } else { "bg-muted hover:bg-muted/80" })
                                    >
                                        {p}
                                    </button>
                                }).collect_view()}
                            </div>
                        })}
                    }
                        .into_any()
                }
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_load_is_not_an_empty_history() {
        let refused = |status| {
            page_or_error(Err(ApiError {
                status,
                message: String::new(),
            }))
        };
        assert_eq!(
            refused(500).err().as_deref(),
            Some("Could not load your watch history.")
        );
        assert_eq!(refused(401).map(|p| p.events.len()), Ok(0));
        assert_eq!(
            page_or_error(Ok(HistoryPage::default())).map(|p| p.total),
            Ok(0)
        );
    }
}
