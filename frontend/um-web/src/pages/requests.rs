//! `/requests` — the viewer's requests (an admin's: everyone's), with counts, status tabs, the
//! quick-slot meters, and the admin controls: approve, decline, grab results and the user's
//! preferred release.

use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::use_query_map;
use serde_json::{json, Value};

use crate::api;
use crate::auth::{use_auth, AuthUser};
use crate::grab::{n, s, torrent_search, GrabConfirm, GrabTarget};
use crate::models::Request;
use crate::pages::SignedIn;
use crate::ui::{action_failed, date, load_failed, DoubleClick, LoadError, Loading};

// A finished request is not listed: it removes itself once its download is in the library, quick
// ones included (their 48-hour window still runs from the row, which stays in the database).
const FILTERS: [(&str, &str); 4] = [
    ("all", "All"),
    ("pending", "Pending"),
    ("approved", "Approved"),
    ("declined", "Declined"),
];
const QUICK_MOVIES: usize = 1;
const QUICK_TV: usize = 2;

fn status_badge(status: &str) -> (&'static str, &'static str) {
    match status {
        "pending" => (
            "Pending",
            "bg-yellow-600/30 text-yellow-300 light:text-yellow-800",
        ),
        "approved" => (
            "Approved",
            "bg-blue-600/30 text-blue-300 light:text-blue-700",
        ),
        "declined" => ("Declined", "bg-red-600/30 text-red-300 light:text-red-700"),
        "available" => (
            "Available",
            "bg-green-600/30 text-green-300 light:text-green-700",
        ),
        "expired" => ("Expired", "bg-zinc-600/30 text-zinc-400"),
        _ => ("Unknown", "bg-zinc-600/30 text-zinc-400"),
    }
}

fn mb_gb(bytes: f64) -> String {
    if bytes == 0.0 {
        "—".into()
    } else if bytes < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.0} MB", bytes / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", bytes / 1024.0 / 1024.0 / 1024.0)
    }
}

/// The reference's `formatScope`: what part of a show was asked for.
fn scope(req: &Request) -> Option<String> {
    if req.media_type == "movie" {
        return None;
    }
    let kind = req.scope_type.as_deref().filter(|k| *k != "movie")?;
    if let Some(label) = req.scope_label.clone().filter(|l| !l.is_empty()) {
        return Some(label);
    }
    match kind {
        "full" => Some("Full Series".into()),
        "seasons" => {
            let seasons: Vec<i64> = req
                .scope_seasons
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            match seasons.len() {
                0 => None,
                1 => Some(format!("Season {}", seasons[0])),
                _ => Some(format!(
                    "Seasons {}",
                    seasons
                        .iter()
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            }
        }
        "episodes" => {
            let eps: Vec<Value> = req
                .scope_episodes
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            let eps: Vec<(i64, i64)> = eps
                .iter()
                .map(|e| (e["s"].as_i64().unwrap_or(0), e["e"].as_i64().unwrap_or(0)))
                .collect();
            match eps.len() {
                0 => None,
                1 => Some(format!("S{:02}E{:02}", eps[0].0, eps[0].1)),
                _ => {
                    let mut seasons: Vec<i64> = eps.iter().map(|(s, _)| *s).collect();
                    seasons.sort_unstable();
                    seasons.dedup();
                    let mut parts = Vec::new();
                    for season in seasons {
                        let mut list: Vec<i64> = eps
                            .iter()
                            .filter(|(s, _)| *s == season)
                            .map(|(_, e)| *e)
                            .collect();
                        list.sort_unstable();
                        let consecutive = list.windows(2).all(|w| w[1] == w[0] + 1);
                        if consecutive && list.len() > 1 {
                            parts.push(format!(
                                "S{season:02}E{:02}–E{:02}",
                                list[0],
                                list[list.len() - 1]
                            ));
                        } else {
                            parts.extend(list.iter().map(|e| format!("S{season:02}E{e:02}")));
                        }
                    }
                    Some(parts.join(", "))
                }
            }
        }
        _ => None,
    }
}

fn target_of(req: &Request, item_id: Option<i64>) -> GrabTarget {
    GrabTarget {
        item_id,
        tmdb_id: req.tmdb_id,
        media_type: req.media_type.clone(),
        title: req.title.clone(),
        year: req.year,
        poster_path: req.poster_path.clone(),
        overview: req.overview.clone(),
        allow_regrab: false,
    }
}

#[component]
pub fn Requests() -> impl IntoView {
    // Made here, before the signed-in gate, not inside it: what the gate shows is built once the
    // sign-in check finishes, and a resource made that late is numbered differently on the server
    // than in the browser, which then cannot find its saved result (a release build fails to take
    // the page over).
    let all = Resource::new(|| (), |_| api::get::<Vec<Request>>("/api/requests"));
    view! {
        <Title text="Requests — Unified Media" />
        <SignedIn>
            <RequestsPage all=all />
        </SignedIn>
    }
}

#[component]
fn RequestsPage(all: Resource<Result<Vec<Request>, api::ApiError>>) -> impl IntoView {
    let auth = use_auth();
    let query = use_query_map();
    let filter = Memo::new(move |_| {
        query
            .with(|q| q.get("filter"))
            .filter(|f| FILTERS.iter().any(|(k, _)| k == f))
            .unwrap_or_else(|| "all".into())
    });
    view! {
        <div class="min-h-screen bg-background text-foreground">
            <div class="mx-auto max-w-screen-xl px-4 py-8 sm:px-6 lg:px-8">
                <div class="mb-8"><h1 class="text-3xl font-bold tracking-tight">"Requests"</h1></div>
                <Suspense fallback=|| view! { <Loading /> }>
                    {move || all.get().map(|result| match result {
                        Err(err) => view! { <LoadError message=load_failed("requests", &err) on_retry=Callback::new(move |_| all.refetch()) /> }.into_any(),
                        Ok(rows) => {
                            let user = auth.current().unwrap_or(AuthUser { user_id: String::new(), username: String::new(), display_name: None, role: String::new(), requires_password_change: false });
                            view! { <RequestsBody rows=rows filter=filter user=user /> }.into_any()
                        }
                    })}
                </Suspense>
            </div>
        </div>
    }
}

#[component]
fn RequestsBody(rows: Vec<Request>, filter: Memo<String>, user: AuthUser) -> impl IntoView {
    let is_admin = user.is_admin();
    let me = user.user_id.clone();
    let all_rows = RwSignal::new(rows);
    let admin_mode = RwSignal::new(false);
    let busy = RwSignal::new(Vec::<i64>::new());
    let expanded = RwSignal::new(None::<i64>);
    let grab_target = RwSignal::new(None::<GrabTarget>);
    // What an action had to say, kept above the list: the row it came from is redrawn, or gone,
    // once the action has worked.
    let note = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        if is_admin
            && crate::browser::load("unified-requests-admin-mode").as_deref() == Some("true")
        {
            admin_mode.set(true);
        }
    });
    let set_status = move |id: i64, status: &str| {
        all_rows.update(|rows| {
            if let Some(r) = rows.iter_mut().find(|r| r.id == id) {
                r.status = status.to_owned();
            }
        })
    };
    let set_busy = move |id: i64, on: bool| {
        busy.update(|b| {
            if on {
                b.push(id)
            } else {
                b.retain(|x| *x != id)
            }
        })
    };

    let count =
        move |status: &str| all_rows.with(|r| r.iter().filter(|r| r.status == status).count());
    let stat = move |label: &'static str, status: &'static str, colour: &'static str| {
        view! {
            <div class="flex flex-col gap-1 rounded-lg bg-zinc-900 px-5 py-4">
                <p class="text-xs font-medium uppercase tracking-wide text-zinc-500">{label}</p>
                <p class=format!("text-3xl font-bold {colour}")>{move || count(status)}</p>
            </div>
        }
    };

    let approve = move |id: i64| {
        set_busy(id, true);
        note.set(None);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                api::Method::Post,
                format!("/api/requests/{id}/approve"),
                None,
            )
            .await
            {
                Ok(answer) => {
                    set_status(id, "approved");
                    if let Some(item_id) = answer["itemId"].as_i64() {
                        if let Some(req) = all_rows
                            .try_with_untracked(|r| r.iter().find(|r| r.id == id).cloned())
                            .flatten()
                        {
                            grab_target.set(Some(target_of(&req, Some(item_id))));
                        }
                    }
                }
                Err(e) => note.set(Some(action_failed("approve the request", &e))),
            }
            set_busy(id, false);
        });
    };
    let decline = move |id: i64| {
        if !crate::browser::confirm("Decline this request?") {
            return;
        }
        set_busy(id, true);
        note.set(None);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                api::Method::Post,
                format!("/api/requests/{id}/decline"),
                None,
            )
            .await
            {
                Ok(_) => set_status(id, "declined"),
                Err(e) => note.set(Some(action_failed("decline the request", &e))),
            }
            set_busy(id, false);
        });
    };
    let clicks = DoubleClick::new();
    let delete = move |id: i64| {
        if admin_mode.get_untracked() {
            if !crate::browser::confirm("Delete this request? This cannot be undone.") {
                return;
            }
            set_busy(id, true);
            note.set(None);
            leptos::task::spawn_local(async move {
                match api::write::<Value>(api::Method::Delete, format!("/api/requests/{id}"), None)
                    .await
                {
                    Ok(_) => {
                        all_rows.update(|r| r.retain(|x| x.id != id));
                        expanded.update(|e| *e = e.filter(|e| *e != id));
                    }
                    Err(e) => note.set(Some(action_failed("delete the request", &e))),
                }
                set_busy(id, false);
            });
        } else {
            if clicks.is_second() {
                return;
            }
            // Optimistic, as the reference: the row goes now, and comes back if the delete fails.
            let Some(at) = all_rows.with_untracked(|r| r.iter().position(|x| x.id == id)) else {
                return;
            };
            let Some(row) = all_rows.try_update(|r| r.remove(at)) else {
                return;
            };
            note.set(None);
            leptos::task::spawn_local(async move {
                match api::write::<Value>(api::Method::Delete, format!("/api/requests/{id}"), None)
                    .await
                {
                    // Already gone is what was asked for.
                    Err(e) if e.status != 404 => {
                        all_rows.update(|r| r.insert(at.min(r.len()), row));
                        note.set(Some(action_failed("delete the request", &e)));
                    }
                    _ => {}
                }
            });
        }
    };

    let me_slots = me.clone();
    let slots = move |kind: &str| {
        all_rows.with(|r| {
            r.iter()
                .filter(|r| {
                    r.user_id == me_slots
                        && r.request_type.as_deref() == Some("quick")
                        && (r.status == "approved" || r.status == "available")
                        && r.media_type == kind
                })
                .count()
        })
    };
    let me_meter = me.clone();
    let show_meter = move || {
        !admin_mode.get()
            && all_rows.with(|r| {
                r.iter()
                    .any(|r| r.user_id == me_meter && r.request_type.as_deref() == Some("quick"))
            })
    };
    let me_rows = StoredValue::new(me);

    view! {
        <div class="mb-8 grid grid-cols-3 gap-3">
            {stat("Pending", "pending", "text-yellow-400 light:text-yellow-800")}
            {stat("Approved", "approved", "text-blue-400 light:text-blue-700")}
            {stat("Declined", "declined", "text-red-400 light:text-red-700")}
        </div>
        <div class="mb-6 flex gap-1 flex-wrap">
            {FILTERS.iter().map(|(value, label)| view! {
                <a
                    href=format!("/requests?filter={value}")
                    class=move || if filter.get() == *value { "rounded-lg px-4 py-2 text-sm font-medium transition-colors bg-white text-black light:bg-zinc-100 light:text-white ring-1 ring-zinc-400" } else { "rounded-lg px-4 py-2 text-sm font-medium transition-colors bg-zinc-800 text-zinc-300 hover:bg-zinc-700 hover:text-white light:hover:text-foreground" }
                >
                    {*label}
                </a>
            }).collect_view()}
        </div>
        {move || grab_target.get().map(|t| view! { <GrabConfirm target=t on_close=Callback::new(move |_| grab_target.set(None)) /> })}
        {move || note.get().map(|message| view! {
            <div class="mb-4 flex items-start justify-between gap-3 rounded-lg border border-border bg-card px-4 py-3 text-sm text-foreground" role="status">
                <span>{message}</span>
                <button on:click=move |_| note.set(None) aria-label="Dismiss" class="shrink-0 text-muted-foreground hover:text-foreground">"✕"</button>
            </div>
        })}
        <div class="mb-4 flex items-start gap-4 flex-wrap">
            <Show when=show_meter.clone()>
                <div class="flex w-full min-w-0 gap-3 sm:w-auto sm:flex-1">
                    {let used = slots.clone(); move || slot_meter("Quick Movies", used("movie"), QUICK_MOVIES)}
                    {let used = slots.clone(); move || slot_meter("Quick TV Shows", used("tv"), QUICK_TV)}
                </div>
            </Show>
            {is_admin.then(|| view! {
                <button
                    on:click=move |_| {
                        let next = !admin_mode.get_untracked();
                        admin_mode.set(next);
                        crate::browser::save("unified-requests-admin-mode", if next { "true" } else { "false" });
                        if !next { expanded.set(None); }
                    }
                    class=move || if admin_mode.get() { "flex items-center gap-2 rounded-lg px-3 py-2 text-sm font-medium transition-colors whitespace-nowrap bg-purple-600/30 text-purple-300 light:text-purple-700 hover:bg-purple-600/40 border border-purple-700/50" } else { "flex items-center gap-2 rounded-lg px-3 py-2 text-sm font-medium transition-colors whitespace-nowrap bg-zinc-800 text-zinc-400 hover:bg-zinc-700 hover:text-zinc-300 border border-zinc-700" }
                >
                    <span class=move || format!("relative inline-flex h-4 w-7 items-center rounded-full transition-colors {}", if admin_mode.get() { "bg-purple-500" } else { "bg-zinc-600" })>
                        <span class=move || format!("absolute inline-block h-3 w-3 rounded-full bg-white shadow transition-transform {}", if admin_mode.get() { "translate-x-3.5" } else { "translate-x-0.5" })></span>
                    </span>
                    "Admin Controls"
                </button>
            })}
        </div>
        {move || {
            let f = filter.get();
            let rows: Vec<Request> = all_rows
                .get()
                .into_iter()
                .filter(|r| !is_finished(&r.status))
                .filter(|r| f == "all" || r.status == f)
                .collect();
            if rows.is_empty() {
                return view! { <div class="flex h-40 items-center justify-center rounded-lg bg-zinc-900 text-zinc-500">"No requests found."</div> }.into_any();
            }
            let th = "py-3 px-3 text-xs font-medium uppercase tracking-wide text-zinc-500";
            view! {
                <div class="overflow-x-auto rounded-lg border border-zinc-800">
                    <table class="w-full text-left">
                        <thead>
                            <tr class="border-b border-zinc-800 bg-zinc-900">
                                <th class="py-3 pl-4 pr-3 text-xs font-medium uppercase tracking-wide text-zinc-500 w-14">"Poster"</th>
                                <th class=th>"Title"</th>
                                <th class=format!("{th} hidden sm:table-cell")>"Type"</th>
                                <th class=th>"Status"</th>
                                <th class=format!("{th} hidden sm:table-cell")>"Req. Type"</th>
                                <th class=format!("{th} hidden lg:table-cell")>"Date"</th>
                                <th class="py-3 pl-3 pr-4 text-xs font-medium uppercase tracking-wide text-zinc-500 text-right">"Actions"</th>
                            </tr>
                        </thead>
                        <tbody>
                            {rows.into_iter().map(|req| {
                                let id = req.id;
                                let owner = me_rows.with_value(|me| req.user_id == *me);
                                view! {
                                    <RequestRow
                                        req=req
                                        is_admin=is_admin
                                        is_owner=owner
                                        admin_mode=Signal::derive(move || admin_mode.get() && is_admin)
                                        expanded=Signal::derive(move || expanded.get() == Some(id))
                                        busy=Signal::derive(move || busy.with(|b| b.contains(&id)))
                                        on_toggle=Callback::new(move |_| expanded.update(|e| *e = if *e == Some(id) { None } else { Some(id) }))
                                        on_approve=Callback::new(move |_| approve(id))
                                        on_decline=Callback::new(move |_| decline(id))
                                        on_delete=Callback::new(move |_| delete(id))
                                        on_status=Callback::new(move |status: String| set_status(id, &status))
                                        on_grab=Callback::new(move |target: GrabTarget| grab_target.set(Some(target)))
                                        on_note=Callback::new(move |message: String| note.set(Some(message)))
                                    />
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                </div>
            }
                .into_any()
        }}
    }
}

/// Finished: the download is in the library (`available`), or a quick request's 48 hours are up
/// (`expired`). Not listed.
fn is_finished(status: &str) -> bool {
    matches!(status, "available" | "expired")
}

fn slot_meter(label: &'static str, used: usize, max: usize) -> impl IntoView {
    let full = used >= max;
    let pct = ((used as f64 / max as f64) * 100.0).min(100.0);
    view! {
        <div class="flex-1 rounded-lg bg-zinc-900 border border-zinc-800 px-4 py-3 min-w-0">
            <p class="text-xs font-medium uppercase tracking-wide text-zinc-500 mb-1.5">{label}</p>
            <div class="flex items-center gap-2">
                <div class="flex-1 h-1.5 rounded-full bg-zinc-800">
                    <div class=format!("h-full rounded-full transition-all {}", if full { "bg-red-500" } else { "bg-blue-500" }) style=format!("width: {pct}%")></div>
                </div>
                <span class=format!("text-sm font-bold tabular-nums {}", if full { "text-red-400 light:text-red-700" } else { "text-zinc-300" })>{format!("{used}/{max}")}</span>
            </div>
            {full.then(|| view! { <p class="text-[10px] text-red-400 light:text-red-700 mt-1">"Slot full — frees when its request is deleted, or 48 hours after its download finishes"</p> })}
        </div>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
fn RequestRow(
    req: Request,
    is_admin: bool,
    is_owner: bool,
    admin_mode: Signal<bool>,
    expanded: Signal<bool>,
    busy: Signal<bool>,
    on_toggle: Callback<()>,
    on_approve: Callback<()>,
    on_decline: Callback<()>,
    on_delete: Callback<()>,
    on_status: Callback<String>,
    on_grab: Callback<GrabTarget>,
    on_note: Callback<String>,
) -> impl IntoView {
    let preferred: Option<Value> = req
        .preferred_release
        .as_deref()
        .and_then(|p| serde_json::from_str(p).ok());
    let has_pick = preferred.is_some();
    let scope_text = scope(&req);
    let status = req.status.clone();
    let st = status.clone();
    let can_expand = move || {
        admin_mode.get() && (st == "approved" || st == "available" || (st == "pending" && has_pick))
    };
    let can_expand2 = can_expand.clone();
    let (label, badge_class) = status_badge(&status);
    let quick = req.request_type.as_deref() == Some("quick");
    let interactive = req.request_method.as_deref() == Some("interactive");
    let language = req.language.clone().filter(|l| l != "any");
    let username = req.username.clone().unwrap_or_default();
    let delete_title = if quick && (status == "approved" || status == "available") {
        "Delete to free quick slot"
    } else {
        "Delete request"
    };
    let req_store = StoredValue::new(req.clone());
    let preferred = StoredValue::new(preferred);
    let scope_store = StoredValue::new(scope_text.clone());
    let is_pending = status == "pending";
    let is_approved = status == "approved";
    let shows_results = status == "approved" || status == "available";
    view! {
        <tr
            class=move || format!("border-b border-zinc-800 transition-colors {} {}", if can_expand() { "cursor-pointer hover:bg-muted/50" } else { "hover:bg-muted/50" }, if expanded.get() { "bg-muted/30" } else { "" })
            on:click=move |_| if can_expand2() { on_toggle.run(()) }
        >
            <td class="py-3 pl-4 pr-3 w-14">
                {match req.poster_path.clone().filter(|p| !p.is_empty()) {
                    Some(p) => view! { <img src=format!("https://image.tmdb.org/t/p/w92{p}") alt=req.title.clone() width="44" height="64" class="h-16 w-11 rounded object-cover" /> }.into_any(),
                    None => view! { <div class="h-16 w-11 rounded bg-zinc-800 flex items-center justify-center text-zinc-400 text-[10px] text-center px-1">"No image"</div> }.into_any(),
                }}
            </td>
            <td class="py-3 px-3">
                <p class="font-medium text-foreground leading-tight">{req.title.clone()}</p>
                {req.year.map(|y| view! { <p class="text-xs text-zinc-500 mt-0.5">{y}</p> })}
                {scope_text.map(|s| view! { <span class="text-[10px] text-zinc-500 font-mono">{s}</span> })}
                <Show when=move || admin_mode.get()>
                    <p class="text-[10px] text-zinc-500 mt-0.5">{format!("by {username}")}</p>
                </Show>
                {
                    let ce = can_expand.clone();
                    move || (admin_mode.get() && ce()).then(|| {
                        let open = expanded.get();
                        let text = match (open, is_pending && has_pick) {
                            (true, true) => "▲ hide pick",
                            (true, false) => "▲ hide results",
                            (false, true) => "▼ view pick",
                            (false, false) => "▼ show results",
                        };
                        view! { <p class="text-xs text-muted-foreground mt-0.5">{text}</p> }
                    })
                }
                {move || (!admin_mode.get() && is_approved).then(|| view! { <DownloadProgress request_id=req_store.with_value(|r| r.id) /> })}
            </td>
            <td class="py-3 px-3 hidden sm:table-cell">
                <span class="text-sm text-muted-foreground">{if req.media_type == "movie" { "Movie" } else { "TV Show" }}</span>
            </td>
            <td class="py-3 px-3">
                <span class=format!("inline-flex rounded px-2 py-0.5 text-xs font-semibold {badge_class}")>{label}</span>
            </td>
            <td class="py-3 px-3 hidden sm:table-cell">
                <div class="flex flex-col gap-0.5">
                    <span class=format!("inline-flex rounded px-2 py-0.5 text-xs font-semibold {}", if quick { "bg-amber-900/40 light:bg-amber-100 text-amber-300 light:text-amber-800" } else { "bg-blue-900/30 light:bg-blue-100 text-blue-400 light:text-blue-800" })>
                        {if quick { "Quick (48h)" } else { "Long-term" }}
                    </span>
                    <Show when=move || admin_mode.get()>
                        <span class="text-[10px] text-zinc-500">{if interactive { "Interactive pick" } else { "Auto-pick" }}</span>
                        {language.clone().map(|l| view! { <span class="text-[10px] text-muted-foreground uppercase">{l}</span> })}
                    </Show>
                </div>
            </td>
            <td class="py-3 px-3 text-sm text-zinc-500 hidden lg:table-cell whitespace-nowrap">{date(req.created_at)}</td>
            <td class="py-3 pl-3 pr-4 text-right" on:click=|ev| ev.stop_propagation()>
                <div class="flex items-center justify-end gap-2">
                    <Show when=move || admin_mode.get() && is_pending>
                        <button on:click=move |_| on_approve.run(()) disabled=move || busy.get() class="rounded bg-blue-600/80 px-2.5 py-1 text-xs font-medium text-white hover:bg-blue-600 transition-colors disabled:opacity-50 disabled:cursor-not-allowed">
                            {move || if busy.get() { "…" } else { "Approve" }}
                        </button>
                        <button on:click=move |_| on_decline.run(()) disabled=move || busy.get() class="rounded bg-zinc-700 px-2.5 py-1 text-xs font-medium text-zinc-300 hover:bg-zinc-600 hover:text-white light:hover:text-foreground transition-colors disabled:opacity-50 disabled:cursor-not-allowed">
                            {move || if busy.get() { "…" } else { "Decline" }}
                        </button>
                    </Show>
                    {(is_owner || is_admin).then(|| view! {
                        <button on:click=move |_| on_delete.run(()) disabled=move || busy.get() title=delete_title class="rounded bg-red-600/20 px-2.5 py-1 text-xs font-medium text-red-400 light:text-red-700 hover:bg-red-600/30 transition-colors disabled:opacity-50 disabled:cursor-not-allowed">
                            {move || if busy.get() { "…" } else { "Delete" }}
                        </button>
                    })}
                </div>
            </td>
        </tr>
        {move || (expanded.get() && admin_mode.get() && is_pending).then(|| preferred.get_value().map(|release| view! {
            <PreferredPanel release=release req=req_store.get_value() scope_label=scope_store.get_value() on_status=on_status on_grab=on_grab on_note=on_note />
        }))}
        {move || (expanded.get() && admin_mode.get() && shows_results).then(|| view! {
            <GrabResults req=req_store.get_value() />
        })}
    }
}

/// The reference's `DownloadProgress`: polls `/progress` with backoff until the download is done.
#[component]
fn DownloadProgress(request_id: i64) -> impl IntoView {
    let data = RwSignal::new(None::<Value>);
    let complete = |d: &Value| {
        d["progress"].as_f64() == Some(1.0)
            || d["state"]
                .as_str()
                .map(str::to_lowercase)
                .is_some_and(|s| s.contains("upload") || s == "seeding" || s == "imported")
    };
    fn poll(id: i64, interval: u32, data: RwSignal<Option<Value>>, complete: fn(&Value) -> bool) {
        leptos::task::spawn_local(async move {
            let mut done = false;
            let answer = api::get::<Value>(format!("/api/requests/{id}/progress")).await;
            if data.try_get_untracked().is_none() {
                return;
            }
            if let Ok(d) = answer {
                done = complete(&d);
                // The row may be gone (deleted) by the time an answer lands.
                if data.try_set(Some(d)).is_some() {
                    return;
                }
            }
            if !done {
                let next = ((f64::from(interval) * 1.5).round() as u32).min(30_000);
                crate::browser::after(interval, move || poll(id, next, data, complete));
            }
        });
    }
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            poll(request_id, 5000, data, complete);
        }
    });
    move || {
        match data.get() {
        None => view! { <p class="text-xs text-zinc-500 mt-1 animate-pulse">"Loading…"</p> }.into_any(),
        Some(d) if d["grabbed"].as_bool() != Some(true) => view! { <p class="text-xs text-zinc-500 mt-1">"Searching…"</p> }.into_any(),
        Some(d) if d["progress"].is_null() && d["state"].is_null() => view! { <p class="text-xs text-muted-foreground mt-1">"Grabbed — awaiting queue"</p> }.into_any(),
        Some(d) if complete(&d) => view! {
            <div class="mt-1.5 flex items-center gap-1.5">
                <div class="h-1 flex-1 rounded-full bg-zinc-700"><div class="h-full w-full rounded-full bg-green-500"></div></div>
                <span class="text-xs font-medium text-green-400 light:text-green-700 whitespace-nowrap">"Complete"</span>
            </div>
        }
            .into_any(),
        Some(d) => {
            let pct = (d["progress"].as_f64().unwrap_or(0.0) * 100.0).round();
            let state = d["state"].as_str().unwrap_or_default().to_owned();
            let stalled = state.to_lowercase().contains("stalled");
            let speed = d["dlspeed"].as_f64().filter(|s| *s > 0.0);
            let eta = d["eta"].as_i64();
            view! {
                <div class="mt-1.5 space-y-1">
                    <div class="flex items-center gap-1.5">
                        <div class="h-1 flex-1 rounded-full bg-zinc-700">
                            <div class=format!("h-full rounded-full transition-all duration-500 {}", if stalled { "bg-yellow-500" } else { "bg-blue-500" }) style=format!("width: {pct}%")></div>
                        </div>
                        <span class="text-xs text-muted-foreground tabular-nums w-8 text-right">{format!("{pct}%")}</span>
                    </div>
                    <div class="flex items-center gap-2 text-xs text-zinc-500">
                        <span class=if stalled { "text-yellow-500 light:text-yellow-800" } else { "text-muted-foreground" }>{if state.is_empty() { "Unknown".to_owned() } else { friendly_state(&state) }}</span>
                        {speed.map(|s| view! { <span class="text-blue-400 light:text-blue-700">{format!("{:.1} MB/s", s / 1_048_576.0)}</span> })}
                        {eta.map(|e| {
                            let (m, sec) = (e / 60, e % 60);
                            view! { <span class="text-zinc-500">{if m == 0 { format!("ETA {sec}s") } else { format!("ETA {m}m {sec}s") }}</span> }
                        })}
                    </div>
                </div>
            }
                .into_any()
        }
    }
    }
}

fn friendly_state(state: &str) -> String {
    let lower = state.to_lowercase();
    if lower.contains("upload") || lower == "seeding" {
        "Complete"
    } else if lower == "downloading" || lower == "forceddl" {
        "Downloading"
    } else if lower.contains("stalled") {
        "Stalled"
    } else if lower.contains("queue") {
        "Queued"
    } else if lower.contains("check") {
        "Checking"
    } else if lower.contains("paused") {
        "Paused"
    } else if lower == "imported" {
        "Imported"
    } else if lower == "error" {
        "Error"
    } else {
        return state.to_owned();
    }
    .to_owned()
}

const TH: &str = "py-2 px-2 text-zinc-500 font-medium uppercase tracking-wide";

/// The reference's `GrabResultsPanel`: the last automated search's ranked candidates, with an
/// override grab and a re-search.
#[component]
fn GrabResults(req: Request) -> impl IntoView {
    let id = req.id;
    let data = RwSignal::new(None::<Option<Value>>);
    let loading = RwSignal::new(false);
    let override_busy = RwSignal::new(None::<String>);
    let message = RwSignal::new(None::<String>);
    let grab_target = RwSignal::new(None::<GrabTarget>);
    let failed = RwSignal::new(None::<String>);
    let load = move || {
        loading.set(true);
        failed.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Value>(format!("/api/requests/{id}/grab-results")).await {
                Ok(answer) => data.set(Some(
                    Some(answer["results"].clone()).filter(|r| !r.is_null()),
                )),
                Err(e) => failed.set(Some(load_failed("the grab results", &e))),
            }
            loading.set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            load();
        }
    });
    let can_search = true; // admin mode is the only way this panel opens
    let req = StoredValue::new(req);
    let override_grab = move |candidate: Value| {
        let r = candidate["result"].clone();
        let key = Some(s(&r, "infoHash"))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| s(&r, "title"));
        override_busy.set(Some(key));
        message.set(None);
        let magnet = Some(s(&r, "magnetUrl"))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| s(&r, "downloadUrl"));
        let body = json!({ "magnetUrl": magnet, "title": r["title"], "indexerName": r["indexerName"], "infoHash": r["infoHash"] });
        leptos::task::spawn_local(async move {
            let answer = api::post::<Value>(format!("/api/requests/{id}/grab"), body).await;
            message.set(Some(match answer {
                Ok(a) if a["status"].as_str() == Some("grabbed") => {
                    "Override added to download client.".into()
                }
                Ok(a) => a["error"].as_str().unwrap_or("Override failed.").to_owned(),
                Err(e) if !e.message.is_empty() => e.message,
                Err(_) => "Override failed.".into(),
            }));
            load();
            override_busy.set(None);
        });
    };
    let table = move || {
        if let Some(message) = failed.get() {
            return view! { <tr><td colspan="9" class="bg-card border-b border-border px-4"><LoadError message=message on_retry=Callback::new(move |_| load()) /></td></tr> }.into_any();
        }
        if loading.get() && data.get().is_none() {
            return view! { <tr><td colspan="9" class="px-6 py-4 text-sm text-muted-foreground bg-card">"Loading grab results..."</td></tr> }.into_any();
        }
        let results = data.get().flatten();
        view! {
            <tr>
                <td colspan="9" class="bg-card border-b border-border px-4 pb-4 pt-3">
                    <div class="flex items-center justify-between mb-3">
                        <span class="text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                            "Grab Results"
                            {results.as_ref().map(|r| {
                                let found = n(r, "total_found") as i64;
                                view! { <span class="ml-2 font-normal text-muted-foreground">{format!("— last searched {}, {found} candidate{}", date(n(r, "searched_at") as i64), if found == 1 { "" } else { "s" })}</span> }
                            })}
                        </span>
                        {can_search.then(|| view! {
                            <button
                                on:click=move |_| grab_target.set(Some(req.with_value(|r| target_of(r, None))))
                                disabled=move || loading.get()
                                class="bg-zinc-700 hover:bg-zinc-600 text-white light:text-foreground rounded-lg px-3 py-1 text-xs font-medium transition-colors disabled:opacity-50"
                            >
                                "Re-Search"
                            </button>
                        })}
                    </div>
                    {move || message.get().map(|m| view! { <p class="mb-3 text-xs text-zinc-300 bg-zinc-800 rounded px-3 py-2">{m}</p> })}
                    {match results {
                        None => view! { <p class="text-sm text-muted-foreground">"No grab has been attempted yet. Click Re-Search to trigger an immediate search."</p> }.into_any(),
                        Some(r) => {
                            let mut candidates = r["candidates"].as_array().cloned().unwrap_or_default();
                            if candidates.is_empty() {
                                view! { <p class="text-sm text-muted-foreground">"Search ran but found zero results from all indexers."</p> }.into_any()
                            } else {
                                candidates.sort_by(|a, b| n(b, "score").partial_cmp(&n(a, "score")).unwrap_or(std::cmp::Ordering::Equal));
                                view! {
                                    <div class="overflow-x-auto rounded border border-zinc-800">
                                        <table class="w-full text-left text-xs">
                                            <thead>
                                                <tr class="border-b border-zinc-800 bg-zinc-900">
                                                    <th class="py-2 pl-3 pr-2 text-zinc-500 font-medium uppercase tracking-wide w-5"></th>
                                                    <th class=TH>"Release"</th>
                                                    <th class=TH>"Indexer"</th>
                                                    <th class=format!("{TH} text-right")>"Seeds"</th>
                                                    <th class=format!("{TH} text-right")>"Size"</th>
                                                    <th class=format!("{TH} text-right")>"Score"</th>
                                                    <th class="py-2 pl-2 pr-3 text-zinc-500 font-medium uppercase tracking-wide text-right">"Action"</th>
                                                </tr>
                                            </thead>
                                            <tbody>
                                                {candidates.into_iter().map(|c| {
                                                    let r = c["result"].clone();
                                                    let selected = c["selected"].as_bool() == Some(true);
                                                    let key = Some(s(&r, "infoHash")).filter(|h| !h.is_empty()).unwrap_or_else(|| s(&r, "title"));
                                                    let seeds = n(&r, "seeders") as i64;
                                                    let score = n(&c, "score");
                                                    let c2 = c.clone();
                                                    view! {
                                                        <tr class=if selected { "border-b border-zinc-800/60 bg-blue-900/10 light:bg-blue-100" } else { "border-b border-zinc-800/60 hover:bg-muted/50" }>
                                                            <td class="py-2 pl-3 pr-2 text-center">{selected.then(|| view! { <span class="inline-block w-2 h-2 rounded-full bg-blue-400" title="Selected"></span> })}</td>
                                                            <td class="py-2 px-2 text-foreground/80 max-w-xs"><span class="line-clamp-2 leading-tight">{s(&r, "title")}</span></td>
                                                            <td class="py-2 px-2 text-zinc-500">{s(&r, "indexerName")}</td>
                                                            <td class="py-2 px-2 text-right">
                                                                {if seeds > 0 { view! { <span class="text-muted-foreground">{seeds}</span> }.into_any() } else { view! { <span class="text-red-400 light:text-red-700" title="0 seeds — dead, won't download">"0 ⚠"</span> }.into_any() }}
                                                            </td>
                                                            <td class="py-2 px-2 text-right text-zinc-500">{mb_gb(n(&r, "size"))}</td>
                                                            <td class="py-2 px-2 text-right"><span class={if score < 0.0 { "text-zinc-500" } else { "text-foreground/80" }}>{score.round()}</span></td>
                                                            <td class="py-2 pl-2 pr-3 text-right">
                                                                {if selected {
                                                                    view! { <span class="text-blue-400 light:text-blue-700 text-xs">"Selected"</span> }.into_any()
                                                                } else {
                                                                    let k = key.clone();
                                                                    view! {
                                                                        <button
                                                                            on:click=move |_| override_grab(c2.clone())
                                                                            disabled=move || override_busy.get().as_deref() == Some(k.as_str())
                                                                            class="bg-zinc-700 hover:bg-zinc-600 text-white light:text-foreground rounded px-2 py-0.5 text-xs transition-colors disabled:opacity-50"
                                                                        >
                                                                            {let k = key.clone(); move || if override_busy.get().as_deref() == Some(k.as_str()) { "…" } else { "Grab" }}
                                                                        </button>
                                                                    }
                                                                        .into_any()
                                                                }}
                                                            </td>
                                                        </tr>
                                                    }
                                                }).collect_view()}
                                            </tbody>
                                        </table>
                                    </div>
                                }
                                    .into_any()
                            }
                        }
                    }}
                </td>
            </tr>
        }
            .into_any()
    };
    // Beside the table, not inside it: a grab reloads the results, which redraws the table, and
    // the confirmation still has to say that it worked.
    view! {
        {move || grab_target.get().map(|t| view! { <GrabConfirm target=t on_close=Callback::new(move |_| grab_target.set(None)) on_grabbed=Callback::new(move |_| load()) /> })}
        {table}
    }
}

/// The reference's `PreferredReleasePanel`: the release the user picked, approved as-is, with an
/// auto-search instead, or with a different release found here.
#[component]
fn PreferredPanel(
    release: Value,
    req: Request,
    scope_label: Option<String>,
    on_status: Callback<String>,
    /// Opens the grab confirmation. The page draws it, not this panel, which goes away as soon as
    /// the request is approved.
    on_grab: Callback<GrabTarget>,
    /// Says something once the panel is gone.
    on_note: Callback<String>,
) -> impl IntoView {
    let id = req.id;
    let approving_pick = RwSignal::new(false);
    let approving_auto = RwSignal::new(false);
    let show_search = RwSignal::new(false);
    let search_query = RwSignal::new(String::new());
    let search_results = RwSignal::new(Vec::<Value>::new());
    let search_loading = RwSignal::new(false);
    let search_error = RwSignal::new(None::<String>);
    let picked = RwSignal::new(None::<usize>);
    let submitting = RwSignal::new(false);
    let message = RwSignal::new(None::<String>);
    let busy = move || approving_pick.get() || approving_auto.get() || submitting.get();
    let media_type = StoredValue::new(req.media_type.clone());
    let req = StoredValue::new(req);

    let approve_pick = move || {
        approving_pick.set(true);
        message.set(None);
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                api::Method::Post,
                format!("/api/requests/{id}/approve"),
                None,
            )
            .await
            {
                Ok(a) => {
                    if a["pickGrabbed"].as_bool() == Some(false) {
                        on_note.try_run("Approved — the pick was not grabbed: this item already has a download in progress.".into());
                    }
                    on_status.try_run("approved".into());
                }
                Err(_) => message.set(Some("Approval failed.".into())),
            }
            approving_pick.set(false);
        });
    };
    let approve_auto = move || {
        approving_auto.set(true);
        message.set(None);
        leptos::task::spawn_local(async move {
            match api::post::<Value>(
                format!("/api/requests/{id}/approve"),
                json!({ "ignorePreferred": true }),
            )
            .await
            {
                Ok(a) => {
                    if let Some(target) = a["itemId"]
                        .as_i64()
                        .and_then(|item_id| req.try_with_value(|r| target_of(r, Some(item_id))))
                    {
                        on_grab.try_run(target);
                    }
                    on_status.try_run("approved".into());
                }
                Err(_) => message.set(Some("Approval failed.".into())),
            }
            approving_auto.set(false);
        });
    };
    let run_search = move || {
        let q = search_query.get_untracked();
        if q.trim().is_empty() {
            return;
        }
        search_loading.set(true);
        search_error.set(None);
        picked.set(None);
        leptos::task::spawn_local(async move {
            match torrent_search(q, media_type.get_value()).await {
                Ok(mut list) => {
                    list.sort_by(|a, b| {
                        n(b, "seeders")
                            .partial_cmp(&n(a, "seeders"))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    search_results.set(list);
                }
                Err(e) => search_error.set(Some(e)),
            }
            search_loading.set(false);
        });
    };
    let approve_override = move || {
        let Some(r) = picked
            .get_untracked()
            .and_then(|i| search_results.with_untracked(|l| l.get(i).cloned()))
        else {
            return;
        };
        submitting.set(true);
        message.set(None);
        let body = json!({ "overrideRelease": crate::grab::picked_torrent(&r) });
        leptos::task::spawn_local(async move {
            match api::post::<Value>(format!("/api/requests/{id}/approve"), body).await {
                Ok(a) => {
                    if a["pickGrabbed"].as_bool() == Some(false) {
                        on_note.try_run("Approved — the override was not grabbed: this item already has a download in progress.".into());
                    }
                    on_status.try_run("approved".into());
                }
                Err(_) => message.set(Some("Override approval failed.".into())),
            }
            submitting.set(false);
        });
    };
    let (quick, language) = req.with_value(|r| {
        (
            r.request_type.as_deref() == Some("quick"),
            r.language.clone().filter(|l| l != "any"),
        )
    });
    let small_btn =
        "rounded-lg px-3 py-1.5 text-xs font-medium transition-colors disabled:opacity-50";
    view! {
        <tr>
            <td colspan="9" class="bg-card border-b border-border px-4 pb-4 pt-3">
                <div class="mb-2 flex items-center gap-3 flex-wrap">
                    <span class="text-xs font-semibold uppercase tracking-wider text-muted-foreground">"User's Selected Release"</span>
                    <span class="text-[10px] bg-amber-900/30 light:bg-amber-100 text-amber-400 light:text-amber-800 rounded px-1.5 py-0.5">{if quick { "48hr retention" } else { "Long-term" }}</span>
                    {language.map(|l| view! { <span class="text-[10px] bg-zinc-800 text-zinc-400 rounded px-1.5 py-0.5 uppercase">{format!("{l} only")}</span> })}
                    {scope_label.map(|l| view! { <span class="text-[10px] bg-blue-900/30 light:bg-blue-100 text-blue-400 light:text-blue-800 rounded px-1.5 py-0.5">{l}</span> })}
                </div>
                <div class="overflow-x-auto rounded border border-zinc-800 mb-3">
                    <table class="w-full text-left text-xs">
                        <thead>
                            <tr class="border-b border-zinc-800 bg-zinc-900">
                                <th class="py-2 pl-3 pr-2 text-zinc-500 font-medium uppercase tracking-wide">"Release"</th>
                                <th class=TH>"Indexer"</th>
                                <th class=format!("{TH} text-right")>"Seeds"</th>
                                <th class="py-2 pl-2 pr-3 text-zinc-500 font-medium uppercase tracking-wide text-right">"Size"</th>
                            </tr>
                        </thead>
                        <tbody>
                            <tr class="bg-blue-900/10 light:bg-blue-100 border-b border-zinc-800/60">
                                <td class="py-2 pl-3 pr-2 text-foreground/80 max-w-xs">
                                    <span class="line-clamp-2 leading-tight">{s(&release, "releaseTitle")}</span>
                                    {(!s(&release, "magnetUrl").is_empty()).then(|| view! { <span class="ml-1 text-[10px] text-muted-foreground">"[magnet]"</span> })}
                                </td>
                                <td class="py-2 px-2 text-zinc-500">{s(&release, "indexerName")}</td>
                                <td class="py-2 px-2 text-right text-muted-foreground">{n(&release, "seeders") as i64}</td>
                                <td class="py-2 pl-2 pr-3 text-right text-zinc-500">{mb_gb(n(&release, "size"))}</td>
                            </tr>
                        </tbody>
                    </table>
                </div>
                {move || message.get().map(|m| view! { <p class="mb-3 text-xs bg-zinc-800 rounded px-3 py-2 text-zinc-300">{m}</p> })}
                <div class="flex items-center gap-2 flex-wrap">
                    <button on:click=move |_| approve_pick() disabled=busy class=format!("bg-blue-600 hover:bg-blue-500 text-white {small_btn}")>
                        {move || if approving_pick.get() { "Approving…" } else { "Approve (use pick)" }}
                    </button>
                    <button on:click=move |_| approve_auto() disabled=busy class=format!("bg-zinc-700 hover:bg-zinc-600 text-white light:text-foreground {small_btn}")>
                        {move || if approving_auto.get() { "Approving…" } else { "Approve (auto-search)" }}
                    </button>
                    <button
                        on:click=move |_| { show_search.update(|v| *v = !*v); search_results.set(Vec::new()); picked.set(None); }
                        disabled=busy
                        class=format!("bg-zinc-800 hover:bg-zinc-700 text-zinc-300 {small_btn}")
                    >
                        {move || if show_search.get() { "Hide search" } else { "Pick different release" }}
                    </button>
                </div>
                <Show when=move || show_search.get()>
                    <div class="mt-3 border-t border-zinc-800 pt-3">
                        <form class="flex gap-2 mb-3" on:submit=move |ev| { ev.prevent_default(); run_search(); }>
                            <input
                                bind:value=search_query
                                placeholder="Search for a different release…"
                                class="flex-1 rounded border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs text-white light:text-foreground placeholder:text-zinc-600 focus:outline-none focus:ring-1 focus:ring-zinc-500"
                            />
                            <button type="submit" disabled=move || search_loading.get() class="rounded bg-zinc-700 hover:bg-zinc-600 px-3 py-1.5 text-xs font-medium text-white light:text-foreground disabled:opacity-50 transition-colors">
                                {move || if search_loading.get() { "Searching…" } else { "Search" }}
                            </button>
                        </form>
                        {move || search_error.get().map(|e| view! { <p class="text-xs text-red-400 light:text-red-700 mb-2">{e}</p> })}
                        <Show when=move || !search_results.get().is_empty()>
                            <div class="overflow-x-auto rounded border border-zinc-800 mb-3">
                                <table class="w-full text-left text-xs">
                                    <thead>
                                        <tr class="border-b border-zinc-800 bg-zinc-900">
                                            <th class="py-2 pl-3 pr-2 w-5"></th>
                                            <th class=TH>"Release"</th>
                                            <th class=format!("{TH} hidden sm:table-cell")>"Indexer"</th>
                                            <th class=format!("{TH} text-right")>"Seeds"</th>
                                            <th class=format!("{TH} text-right hidden md:table-cell")>"Size"</th>
                                            <th class="py-2 pl-2 pr-3 text-zinc-500 font-medium uppercase tracking-wide text-right">"Pick"</th>
                                        </tr>
                                    </thead>
                                    <tbody>
                                        {move || search_results.get().into_iter().take(15).enumerate().map(|(i, r)| {
                                            let selected = move || picked.get() == Some(i);
                                            let toggle = move || picked.update(|p| *p = if *p == Some(i) { None } else { Some(i) });
                                            view! {
                                                <tr on:click=move |_| toggle() class=move || if selected() { "border-b border-zinc-800/60 cursor-pointer transition-colors bg-blue-900/20 light:bg-blue-100" } else { "border-b border-zinc-800/60 cursor-pointer transition-colors hover:bg-muted/50" }>
                                                    <td class="py-2 pl-3 pr-2 text-center">
                                                        <div class=move || if selected() { "h-3 w-3 rounded-full border-2 inline-flex items-center justify-center border-blue-400 bg-blue-400" } else { "h-3 w-3 rounded-full border-2 inline-flex items-center justify-center border-zinc-600" }>
                                                            <Show when=selected><div class="h-1.5 w-1.5 rounded-full bg-white"></div></Show>
                                                        </div>
                                                    </td>
                                                    <td class="py-2 px-2 text-foreground/80 max-w-xs"><span class="line-clamp-2 leading-tight">{s(&r, "title")}</span></td>
                                                    <td class="py-2 px-2 text-zinc-500 hidden sm:table-cell">{s(&r, "indexerName")}</td>
                                                    <td class="py-2 px-2 text-right text-muted-foreground">{n(&r, "seeders") as i64}</td>
                                                    <td class="py-2 px-2 text-right text-zinc-500 hidden md:table-cell">{mb_gb(n(&r, "size"))}</td>
                                                    <td class="py-2 pl-2 pr-3 text-right">
                                                        <button
                                                            on:click=move |ev| { ev.stop_propagation(); toggle(); }
                                                            class=move || if selected() { "rounded px-2 py-0.5 text-xs font-medium transition-colors bg-blue-600 text-white" } else { "rounded px-2 py-0.5 text-xs font-medium transition-colors bg-zinc-700 hover:bg-zinc-600 text-zinc-300" }
                                                        >
                                                            {move || if selected() { "Selected" } else { "Pick" }}
                                                        </button>
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                    </tbody>
                                </table>
                            </div>
                            {move || picked.get().and_then(|i| search_results.with(|l| l.get(i).cloned())).map(|r| {
                                let title = s(&r, "title");
                                let short: String = title.chars().take(40).collect();
                                let more = if title.chars().count() > 40 { "…" } else { "" };
                                view! {
                                    <button on:click=move |_| approve_override() disabled=move || submitting.get() class=format!("bg-blue-600 hover:bg-blue-500 text-white {small_btn}")>
                                        {move || if submitting.get() { "Approving…".to_owned() } else { format!("Approve with \"{short}{more}\"") }}
                                    </button>
                                }
                            })}
                        </Show>
                    </div>
                </Show>
            </td>
        </tr>
    }
}
