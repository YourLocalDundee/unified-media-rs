//! `/settings/*` — the viewer's own settings under one side menu: profile (identity, password,
//! about-me, push notifications, sessions), display (themes, home page, library, sidebar),
//! playback, quality profiles, advanced, about, shortcuts, and for admins the download client.

use leptos::prelude::*;
use leptos_meta::Title;
use serde_json::{json, Value};

use crate::api::{self, Method};
use crate::grab::s;
use crate::pages::torrent_settings::{toggle, TorrentSettings};
use crate::pages::{AdminOnly, SignedIn};
use crate::prefs::use_prefs;
use crate::theme::{self, CustomTheme, ThemeColors, BUILTIN_THEMES};
use crate::ui::{action_failed, fetch_in_browser, load_failed, LoadError};

const NAV: [(&str, &str); 7] = [
    ("/settings/profile", "Profile"),
    ("/settings/playback", "Playback"),
    ("/settings/display", "Display"),
    ("/settings/quality", "Quality"),
    ("/settings/advanced", "Advanced"),
    ("/settings/about", "About"),
    ("/settings/shortcuts", "Shortcuts"),
];
const NAV_LINK: &str = "flex-shrink-0 rounded-md px-3 py-2 text-sm font-medium hover:bg-accent hover:text-accent-foreground transition-colors text-muted-foreground";

/// The reference's settings layout: signed-in only, the side menu, admin extras.
#[component]
fn Layout(title: &'static str, children: ChildrenFn) -> impl IntoView {
    let auth = crate::auth::use_auth();
    let children = StoredValue::new(children);
    view! {
        <Title text=format!("{title} — Settings") />
        <SignedIn>
            <div class="max-w-5xl mx-auto">
                <h1 class="text-2xl font-bold mb-6">"Settings"</h1>
                <div class="flex flex-col md:flex-row gap-6">
                    <nav class="flex flex-row md:flex-col gap-1 overflow-x-auto md:overflow-x-visible md:w-48 flex-shrink-0">
                        {NAV.iter().map(|(href, label)| view! { <a href=*href class=NAV_LINK>{*label}</a> }).collect_view()}
                        {move || auth.is_admin().then(|| view! {
                            <a href="/settings/torrent" class=NAV_LINK>"Torrent"</a>
                            <div class="hidden md:block h-px bg-border my-1"></div>
                            <a href="/admin" class="flex-shrink-0 rounded-md px-3 py-2 text-sm font-medium hover:bg-accent hover:text-accent-foreground transition-colors text-purple-400 light:text-purple-700 hover:text-purple-300">"Admin Panel"</a>
                        })}
                    </nav>
                    <div class="flex-1 min-w-0">{children.with_value(|c| c())}</div>
                </div>
            </div>
        </SignedIn>
    }
}

#[component]
pub fn SettingsIndex() -> impl IntoView {
    view! { <leptos_router::components::Redirect path="/settings/profile" /> }
}

fn row(label: &'static str, control: AnyView) -> impl IntoView {
    view! {
        <div class="flex items-center justify-between py-3 border-b border-border last:border-0">
            <span class="text-sm font-medium">{label}</span>
            <div class="ml-4">{control}</div>
        </div>
    }
}

const SELECT: &str = "rounded-md border border-border bg-card px-3 py-1.5 text-sm focus:outline-none focus:ring-1 focus:ring-primary";

fn select(
    options: &'static [(&'static str, &'static str)],
    now: String,
    set: impl Fn(String) + 'static,
) -> AnyView {
    view! {
        <select on:change=move |ev| set(event_target_value(&ev)) class=SELECT>
            {options.iter().map(|(v, l)| { let sel = *v == now; view! { <option value=*v selected=sel>{*l}</option> } }).collect_view()}
        </select>
    }
    .into_any()
}

fn card(title: &'static str, body: AnyView) -> impl IntoView {
    view! {
        <section class="rounded-lg border border-border bg-card p-6">
            <h2 class="text-lg font-semibold mb-4">{title}</h2>
            {body}
        </section>
    }
}

// ----------------------------------------------------------------------------------------------
// Profile
// ----------------------------------------------------------------------------------------------

fn username_hue(username: &str) -> u32 {
    let mut hash: i64 = 0;
    for c in username.encode_utf16() {
        hash = (hash.wrapping_mul(31) + i64::from(c)) & 0xffff_ffff;
    }
    // JS `&` yields a signed 32-bit value.
    let signed = hash as u32 as i32;
    (signed.unsigned_abs()) % 360
}

fn initials(display: &str, username: &str) -> String {
    let name = if display.trim().is_empty() {
        username
    } else {
        display.trim()
    };
    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.len() >= 2 {
        let first = parts[0].chars().next().unwrap_or(' ');
        let last = parts[parts.len() - 1].chars().next().unwrap_or(' ');
        return format!("{first}{last}").to_uppercase();
    }
    name.chars().take(2).collect::<String>().to_uppercase()
}

fn relative(ms: i64) -> String {
    let secs = (crate::ui::now_ms() - ms) / 1000;
    if secs < 60 {
        return "just now".into();
    }
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    let mins = secs / 60;
    if mins < 60 {
        return plural(mins, "minute");
    }
    let hours = mins / 60;
    if hours < 24 {
        return plural(hours, "hour");
    }
    plural(hours / 24, "day")
}

/// The password rules, the same four the server checks (um-auth `password::validate`).
fn password_rules(pw: &str, _username: &str) -> [(bool, &'static str); 4] {
    [
        (pw.chars().count() >= 8, "At least 8 characters"),
        (
            pw.chars().any(char::is_uppercase),
            "At least one uppercase letter",
        ),
        (
            pw.chars().any(|c| c.is_ascii_digit()),
            "At least one number",
        ),
        (
            pw.chars()
                .any(|c| !c.is_alphanumeric() && !c.is_whitespace()),
            "At least one special character",
        ),
    ]
}

const FIELD: &str = "rounded-md border border-border bg-background px-3 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary";
const PRIMARY: &str = "rounded-md bg-primary text-primary-foreground px-4 py-2 text-sm font-medium hover:bg-primary/90 disabled:opacity-50 transition-colors";

fn password_input(
    id: &'static str,
    label: &'static str,
    value: RwSignal<String>,
    autocomplete: &'static str,
) -> impl IntoView {
    let show = RwSignal::new(false);
    view! {
        <div class="flex flex-col gap-1">
            <label for=id class="text-sm font-medium">{label}</label>
            <div class="relative">
                <input id=id type=move || if show.get() { "text" } else { "password" } bind:value=value autocomplete=autocomplete class=format!("w-full {FIELD} pr-10") />
                <button type="button" tabindex="-1" on:click=move |_| show.update(|s| *s = !*s) class="absolute right-2 top-1/2 -translate-y-1/2 text-xs text-muted-foreground hover:text-foreground">{move || if show.get() { "Hide" } else { "Show" }}</button>
            </div>
        </div>
    }
}

/// `idle`, `saving`, `saved` or `error`, with the error text.
#[derive(Clone, Copy)]
struct SaveState {
    status: RwSignal<&'static str>,
    error: RwSignal<String>,
}

impl SaveState {
    fn new() -> Self {
        Self {
            status: RwSignal::new("idle"),
            error: RwSignal::new(String::new()),
        }
    }
    fn run(self, method: Method, path: &'static str, body: Value, hold_ms: u32) {
        self.status.set("saving");
        self.error.set(String::new());
        leptos::task::spawn_local(async move {
            match api::write::<Value>(method, path, Some(body)).await {
                Ok(_) => {
                    self.status.set("saved");
                    crate::browser::after(hold_ms, move || {
                        let _ = self.status.try_set("idle");
                    });
                }
                Err(e) => {
                    self.error.set(if e.status == 0 {
                        "Network error".into()
                    } else if e.message.is_empty() {
                        "Save failed".into()
                    } else {
                        e.message
                    });
                    self.status.set("error");
                }
            }
        });
    }
}

#[component]
pub fn Profile() -> impl IntoView {
    let data = fetch_in_browser::<Value>(|| "/api/auth/profile".to_owned());
    view! {
        <Layout title="Profile">
            <Show when=move || data.get().is_some() fallback=|| view! { <p class="text-sm text-muted-foreground">"Loading…"</p> }>
                {move || data.get().map(|r| match r {
                    Ok(p) => view! { <ProfileForm p=p /> }.into_any(),
                    Err(e) => view! { <LoadError message=load_failed("your profile", &e) on_retry=Callback::new(move |_| data.refetch()) /> }.into_any(),
                })}
            </Show>
        </Layout>
    }
}

#[component]
fn ProfileForm(p: Value) -> impl IntoView {
    let username = s(&p, "username");
    let session_id = s(&p, "currentSessionId");
    let display = RwSignal::new(s(&p, "displayName"));
    let email = RwSignal::new(s(&p, "email"));
    let first = RwSignal::new(s(&p, "firstName"));
    let last = RwSignal::new(s(&p, "lastName"));
    let bio = RwSignal::new(s(&p, "bio"));
    let location = RwSignal::new(s(&p, "location"));
    let (name_save, email_save, demo_save) = (SaveState::new(), SaveState::new(), SaveState::new());
    let current_pw = RwSignal::new(String::new());
    let new_pw = RwSignal::new(String::new());
    let confirm_pw = RwSignal::new(String::new());
    let pw_status = RwSignal::new("idle");
    let pw_error = RwSignal::new(String::new());
    let pw_errors = RwSignal::new(Vec::<String>::new());
    let user = StoredValue::new(username.clone());
    let hue = username_hue(&username);
    let save_pw = move || {
        pw_status.set("saving");
        pw_error.set(String::new());
        pw_errors.set(Vec::new());
        let body = json!({ "currentPassword": current_pw.get_untracked(), "newPassword": new_pw.get_untracked(), "confirmPassword": confirm_pw.get_untracked() });
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/auth/profile/change-password", body).await {
                Ok(_) => {
                    pw_status.set("saved");
                    current_pw.set(String::new());
                    new_pw.set(String::new());
                    confirm_pw.set(String::new());
                    crate::browser::after(3000, move || {
                        let _ = pw_status.try_set("idle");
                    });
                }
                Err(e) if e.status == 0 => {
                    pw_error.set("Network error".into());
                    pw_status.set("error");
                }
                Err(e) => {
                    let lines: Vec<String> = e.message.lines().map(str::to_owned).collect();
                    if lines.len() > 1 {
                        pw_errors.set(lines);
                    } else {
                        pw_error.set(if e.message.is_empty() {
                            "Save failed".into()
                        } else {
                            e.message
                        });
                    }
                    pw_status.set("error");
                }
            }
        });
    };
    let save_label = |st: SaveState| {
        move || match st.status.get() {
            "saving" => "Saving…",
            "saved" => "Saved",
            _ => "Save",
        }
    };
    view! {
        <div class="space-y-6">
            <section class="rounded-lg border border-border bg-card p-6 space-y-6">
                <h2 class="text-lg font-semibold">"Identity"</h2>
                <div class="flex items-center gap-4">
                    <div class="h-16 w-16 rounded-full flex items-center justify-center text-white text-xl font-bold flex-shrink-0" style=format!("background: hsl({hue}, 65%, 45%)")>
                        {move || initials(&display.get(), &user.get_value())}
                    </div>
                    <div>
                        <p class="font-medium">{username.clone()}</p>
                        <p class="text-xs text-muted-foreground mt-0.5">"Your avatar is generated from your username"</p>
                    </div>
                </div>
                <div class="flex flex-col gap-1">
                    <label class="text-sm font-medium">"Username"</label>
                    <p class="rounded-md border border-border bg-muted px-3 py-2 text-sm text-muted-foreground select-all">{username.clone()}</p>
                </div>
                <div class="flex flex-col gap-1">
                    <label for="display-name" class="text-sm font-medium">"Display Name"</label>
                    <div class="flex gap-2">
                        <input id="display-name" type="text" bind:value=display maxlength="64" placeholder=username.clone() class=format!("flex-1 {FIELD}") />
                        <button on:click=move |_| name_save.run(Method::Patch, "/api/auth/profile/display-name", json!({ "displayName": display.get_untracked() }), 2500) disabled=move || name_save.status.get() == "saving" class=PRIMARY>{save_label(name_save)}</button>
                    </div>
                    {move || (!name_save.error.get().is_empty()).then(|| view! { <p class="text-xs text-destructive">{name_save.error.get()}</p> })}
                    <Show when=move || name_save.status.get() == "saved"><p class="text-xs text-green-500 light:text-green-700">"Display name updated."</p></Show>
                    <p class="text-xs text-muted-foreground">{move || format!("{}/64", display.get().encode_utf16().count())}</p>
                </div>
                <div class="flex flex-col gap-1">
                    <label for="email" class="text-sm font-medium">"Email"</label>
                    <div class="flex gap-2">
                        <input id="email" type="email" bind:value=email autocomplete="email" class=format!("flex-1 {FIELD}") />
                        <button on:click=move |_| email_save.run(Method::Patch, "/api/auth/profile/email", json!({ "email": email.get_untracked() }), 2500) disabled=move || email_save.status.get() == "saving" class=PRIMARY>{save_label(email_save)}</button>
                    </div>
                    {move || (!email_save.error.get().is_empty()).then(|| view! { <p class="text-xs text-destructive">{email_save.error.get()}</p> })}
                    <Show when=move || email_save.status.get() == "saved"><p class="text-xs text-green-500 light:text-green-700">"Email updated."</p></Show>
                </div>
            </section>

            <section class="rounded-lg border border-border bg-card p-6 space-y-4">
                <h2 class="text-lg font-semibold">"Change Password"</h2>
                <form class="space-y-4" on:submit=move |ev| { ev.prevent_default(); save_pw(); }>
                    {password_input("current-password", "Current Password", current_pw, "current-password")}
                    {password_input("new-password", "New Password", new_pw, "new-password")}
                    {move || (!new_pw.get().is_empty()).then(|| view! {
                        <ul class="space-y-1 pl-1">
                            {password_rules(&new_pw.get(), &user.get_value()).into_iter().map(|(ok, text)| view! {
                                <li class=format!("flex items-center gap-1.5 text-xs {}", if ok { "text-green-500 light:text-green-700" } else { "text-muted-foreground" })>
                                    <span class="text-base leading-none">{if ok { "✓" } else { "○" }}</span>{text}
                                </li>
                            }).collect_view()}
                        </ul>
                    })}
                    {password_input("confirm-password", "Confirm New Password", confirm_pw, "new-password")}
                    <Show when=move || !confirm_pw.get().is_empty() && new_pw.get() != confirm_pw.get()><p class="text-xs text-destructive">"Passwords do not match."</p></Show>
                    {move || (!pw_error.get().is_empty()).then(|| view! { <p class="text-sm text-destructive">{pw_error.get()}</p> })}
                    {move || (!pw_errors.get().is_empty()).then(|| view! { <ul class="space-y-1">{pw_errors.get().into_iter().map(|e| view! { <li class="text-xs text-destructive">{e}</li> }).collect_view()}</ul> })}
                    <Show when=move || pw_status.get() == "saved"><p class="text-sm text-green-500 light:text-green-700">"Password changed. All other sessions have been signed out."</p></Show>
                    <button type="submit" disabled=move || pw_status.get() == "saving" class=PRIMARY>{move || if pw_status.get() == "saving" { "Saving…" } else { "Change Password" }}</button>
                </form>
            </section>

            <section class="rounded-lg border border-border bg-card p-6 space-y-4">
                <h2 class="text-lg font-semibold">"About Me"</h2>
                <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    <div class="flex flex-col gap-1">
                        <label for="first-name" class="text-sm font-medium">"First Name"</label>
                        <input id="first-name" type="text" bind:value=first maxlength="64" placeholder="Jane" class=FIELD />
                    </div>
                    <div class="flex flex-col gap-1">
                        <label for="last-name" class="text-sm font-medium">"Last Name"</label>
                        <input id="last-name" type="text" bind:value=last maxlength="64" placeholder="Doe" class=FIELD />
                    </div>
                </div>
                <div class="flex flex-col gap-1">
                    <label for="location" class="text-sm font-medium">"Location"</label>
                    <input id="location" type="text" bind:value=location maxlength="128" placeholder="City, State" class=FIELD />
                </div>
                <div class="flex flex-col gap-1">
                    <label for="bio" class="text-sm font-medium">"Bio"</label>
                    <textarea id="bio" rows="3" maxlength="256" placeholder="A short bio…" class=format!("{FIELD} resize-none") prop:value=move || bio.get() on:input=move |ev| bio.set(event_target_value(&ev))></textarea>
                    <p class="text-xs text-muted-foreground">{move || format!("{}/256", bio.get().encode_utf16().count())}</p>
                </div>
                {move || (!demo_save.error.get().is_empty()).then(|| view! { <p class="text-xs text-destructive">{demo_save.error.get()}</p> })}
                <Show when=move || demo_save.status.get() == "saved"><p class="text-xs text-green-500 light:text-green-700">"Profile updated."</p></Show>
                <button
                    on:click=move |_| demo_save.run(Method::Patch, "/api/auth/profile/demographics", json!({ "firstName": first.get_untracked(), "lastName": last.get_untracked(), "bio": bio.get_untracked(), "location": location.get_untracked() }), 2500)
                    disabled=move || demo_save.status.get() == "saving"
                    class=PRIMARY
                >
                    {move || if demo_save.status.get() == "saving" { "Saving…" } else { "Save Profile" }}
                </button>
            </section>

            <crate::push::PushToggle />
            <Sessions current=session_id />
        </div>
    }
}

#[component]
fn Sessions(current: String) -> impl IntoView {
    let sessions = RwSignal::new(Vec::<Value>::new());
    let loading = RwSignal::new(true);
    let revoking = RwSignal::new(None::<String>);
    let revoking_all = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let current = StoredValue::new(current);
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            leptos::task::spawn_local(async move {
                match api::get::<Value>("/api/auth/profile/sessions").await {
                    Ok(d) => sessions.set(d["sessions"].as_array().cloned().unwrap_or_default()),
                    Err(_) => error.set("Could not load sessions.".into()),
                }
                loading.set(false);
            });
        }
    });
    let clicks = crate::ui::DoubleClick::new();
    let revoke = move |id: String| {
        if clicks.is_second() {
            return;
        }
        revoking.set(Some(id.clone()));
        error.set(String::new());
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Delete,
                format!("/api/auth/profile/sessions/{}", crate::ui::enc(&id)),
                None,
            )
            .await
            {
                Ok(_) => sessions.update(|l| l.retain(|s| s["id"].as_str() != Some(id.as_str()))),
                Err(e) if e.status == 0 => error.set("Network error".into()),
                Err(e) => error.set(if e.message.is_empty() {
                    "Failed to revoke session".into()
                } else {
                    e.message
                }),
            }
            revoking.set(None);
        });
    };
    let revoke_others = move || {
        revoking_all.set(true);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/auth/profile/sessions/revoke-others", json!({})).await {
                Ok(_) => {
                    let me = current.try_get_value();
                    sessions.update(|l| l.retain(|s| s["id"].as_str() == me.as_deref()));
                }
                Err(e) if e.status == 0 => error.set("Network error".into()),
                Err(_) => error.set("Failed to revoke sessions".into()),
            }
            revoking_all.set(false);
        });
    };
    let others = move || {
        sessions.with(|l| {
            l.iter()
                .filter(|s| s["id"].as_str() != Some(current.get_value().as_str()))
                .count()
        })
    };
    view! {
        <section class="rounded-lg border border-border bg-card p-6 space-y-4">
            <div class="flex items-center justify-between">
                <h2 class="text-lg font-semibold">"Active Sessions"</h2>
                <Show when=move || { others() > 0 }>
                    <button on:click=move |_| revoke_others() disabled=move || revoking_all.get() class="text-sm text-destructive hover:underline disabled:opacity-50">
                        {move || if revoking_all.get() { "Revoking…".to_owned() } else { format!("Revoke all other sessions ({})", others()) }}
                    </button>
                </Show>
            </div>
            {move || (!error.get().is_empty()).then(|| view! { <p class="text-sm text-destructive">{error.get()}</p> })}
            {move || {
                if loading.get() {
                    return view! { <p class="text-sm text-muted-foreground">"Loading…"</p> }.into_any();
                }
                let list = sessions.get();
                if list.is_empty() {
                    return view! { <p class="text-sm text-muted-foreground">"No active sessions."</p> }.into_any();
                }
                view! {
                    <div class="divide-y divide-border">
                        {list.into_iter().map(|row| {
                            let id = s(&row, "id");
                            let is_current = id == current.get_value();
                            let ip = row["ip_address"].as_str().map(str::to_owned).unwrap_or_else(|| "Unknown IP".into());
                            let last_seen = row["last_seen"].as_i64().unwrap_or(0);
                            let created = row["created_at"].as_i64().unwrap_or(0);
                            let (id_btn, id_busy) = (id.clone(), id.clone());
                            view! {
                                <div class="flex items-center justify-between py-3 gap-4">
                                    <div class="min-w-0 flex-1">
                                        <div class="flex items-center gap-2">
                                            <span class="text-sm font-medium">{s(&row, "device_name")}</span>
                                            {is_current.then(|| view! { <span class="rounded-full bg-primary/10 px-2 py-0.5 text-xs font-medium text-primary">"Current"</span> })}
                                        </div>
                                        <p class="text-xs text-muted-foreground mt-0.5 truncate">{format!("{ip} · Last seen {}", relative(last_seen))}</p>
                                        <p class="text-xs text-muted-foreground">{format!("Created {}", crate::ui::date(created))}</p>
                                    </div>
                                    <button
                                        on:click=move |_| revoke(id_btn.clone())
                                        disabled=move || is_current || revoking.get().as_deref() == Some(id_busy.as_str())
                                        class="flex-shrink-0 rounded-md border border-border px-3 py-1.5 text-xs font-medium hover:bg-destructive hover:text-destructive-foreground hover:border-destructive transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                                    >
                                        {let id = id.clone(); move || if revoking.get().as_deref() == Some(id.as_str()) { "Revoking…" } else if is_current { "Current" } else { "Revoke" }}
                                    </button>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }
                    .into_any()
            }}
        </section>
    }
}

// ----------------------------------------------------------------------------------------------
// Display
// ----------------------------------------------------------------------------------------------

#[component]
pub fn Display() -> impl IntoView {
    let prefs = use_prefs();
    let d = move || prefs.display.get();
    view! {
        <Layout title="Display">
            <div class="space-y-6">
                {card("Appearance", view! { <ThemeSection /> }.into_any())}
                {card("Home Page", view! {
                    {row("Show Continue Watching", view! { {move || toggle(d().show_continue_watching, move |v| prefs.set_display(|p| p.show_continue_watching = v))} }.into_any())}
                    {row("Show Recently Added", view! { {move || toggle(d().show_recently_added, move |v| prefs.set_display(|p| p.show_recently_added = v))} }.into_any())}
                    {row("Carousel Item Limit", view! { {move || select(&[("5", "5 items"), ("8", "8 items"), ("10", "10 items"), ("0", "No limit")], d().carousel_limit.to_string(), move |v| prefs.set_display(|p| p.carousel_limit = v.parse().unwrap_or(0)))} }.into_any())}
                }.into_any())}
                {card("Library", view! {
                    {row("Default View", view! { {move || select(&[("grid", "Grid"), ("list", "List")], d().default_view, move |v| prefs.set_display(|p| p.default_view = v))} }.into_any())}
                    {row("Poster Size", view! { {move || select(&[("small", "Small"), ("medium", "Medium"), ("large", "Large")], d().poster_size, move |v| prefs.set_display(|p| p.poster_size = v))} }.into_any())}
                    {row("Show Type Badge", view! { {move || toggle(d().show_type_badge, move |v| prefs.set_display(|p| p.show_type_badge = v))} }.into_any())}
                    {row("Show Release Year", view! { {move || toggle(d().show_year, move |v| prefs.set_display(|p| p.show_year = v))} }.into_any())}
                }.into_any())}
                {card("Sidebar", view! {
                    {row("Collapsed by Default", view! { {move || toggle(d().sidebar_collapsed, move |v| prefs.set_display(|p| p.sidebar_collapsed = v))} }.into_any())}
                    {row("Show Labels", view! { {move || toggle(d().sidebar_labels, move |v| prefs.set_display(|p| p.sidebar_labels = v))} }.into_any())}
                }.into_any())}
            </div>
        </Layout>
    }
}

const SHARE_PREFIX: &str = "umt-theme-v1:";
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(bytes: &[u8], url: bool) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else if !url {
                out.push('=');
            }
        }
    }
    if url {
        out.replace('+', "-").replace('/', "_")
    } else {
        out
    }
}

fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = text
        .trim_end_matches('=')
        .bytes()
        .map(|b| match b {
            b'-' => b'+',
            b'_' => b'/',
            b => b,
        })
        .collect();
    let mut out = Vec::new();
    for chunk in clean.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = B64.iter().position(|x| x == c)? as u32;
            n |= v << (18 - 6 * i);
        }
        let take = match chunk.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        for i in 0..take {
            out.push(((n >> (16 - 8 * i)) & 255) as u8);
        }
    }
    Some(out)
}

fn encode_share(t: &CustomTheme) -> String {
    let payload = json!({ "n": t.name, "c": t.colors.sanitized() });
    format!(
        "{SHARE_PREFIX}{}",
        b64_encode(payload.to_string().as_bytes(), true)
    )
}

/// A share string (or the old bare base64 JSON) as a fresh theme, or `None` when malformed.
fn decode_share(raw: &str) -> Option<CustomTheme> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = trimmed.strip_prefix(SHARE_PREFIX).unwrap_or(trimmed);
    let text = String::from_utf8(b64_decode(body)?).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    if !v.is_object() {
        return None;
    }
    let name = v["n"].as_str().or_else(|| v["name"].as_str()).unwrap_or("");
    let name: String = name.trim().chars().take(48).collect();
    let colours = if v["c"].is_object() {
        &v["c"]
    } else {
        &v["colors"]
    };
    if !colours.is_object() {
        return None;
    }
    let colors: ThemeColors = serde_json::from_value(colours.clone()).unwrap_or_default();
    let stamp = crate::ui::now_ms();
    Some(CustomTheme {
        id: format!("custom-{stamp}-{:05x}", stamp % 0xfffff),
        name: if name.is_empty() {
            "Imported theme".into()
        } else {
            name
        },
        colors: colors.sanitized(),
    })
}

#[component]
fn ThemeSection() -> impl IntoView {
    let active = RwSignal::new("dark".to_owned());
    let custom = RwSignal::new(Vec::<CustomTheme>::new());
    let creating = RwSignal::new(false);
    let copied = RwSignal::new(None::<String>);
    let import_open = RwSignal::new(false);
    let import_value = RwSignal::new(String::new());
    let import_error = RwSignal::new(None::<String>);
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            let saved = theme::load_custom();
            for t in &saved {
                theme::inject(&t.id, &theme::custom_css(&t.id, &t.colors));
            }
            custom.set(saved);
            active.set(theme::initial());
        }
    });
    // Another tab picked, added or removed a theme: show it here too. The picker in the header of
    // that tab has already saved it.
    #[cfg(feature = "hydrate")]
    {
        let handle =
            window_event_listener(leptos::ev::storage, move |e| match e.key().as_deref() {
                Some("unified-theme") => {
                    if let Some(id) = e.new_value().filter(|id| !id.is_empty()) {
                        active.set(id);
                    }
                }
                Some("unified-custom-themes") => {
                    let saved = theme::load_custom();
                    for t in &saved {
                        theme::inject(&t.id, &theme::custom_css(&t.id, &t.colors));
                    }
                    custom.set(saved);
                }
                _ => {}
            });
        on_cleanup(move || handle.remove());
    }
    let clicks = crate::ui::DoubleClick::new();
    let select_theme = move |id: String| {
        theme::apply(&id);
        active.set(id);
    };
    let flash_error = move |msg: &str| {
        import_error.set(Some(msg.to_owned()));
        crate::browser::after(2500, move || {
            let _ = import_error.try_set(None);
        });
    };
    let do_import = move || {
        import_error.set(None);
        let Some(t) = decode_share(&import_value.get_untracked()) else {
            flash_error("Invalid theme string");
            return;
        };
        theme::inject(&t.id, &theme::custom_css(&t.id, &t.colors));
        let id = t.id.clone();
        custom.update(|l| l.push(t));
        theme::save_custom(&custom.get_untracked());
        import_value.set(String::new());
        import_open.set(false);
        select_theme(id);
    };
    let tile = "group relative cursor-pointer rounded-lg border-2 p-3 transition-all w-28";
    let dot = |c: String| view! { <span class="inline-block h-4 w-4 rounded-full border border-white/10 flex-shrink-0" style=format!("background-color: {c}")></span> };
    view! {
        <div class="flex flex-wrap gap-3">
            {BUILTIN_THEMES.iter().map(|(id, label, colours)| {
                let id = *id;
                view! {
                    <div on:click=move |_| select_theme(id.to_owned()) class=move || format!("{tile} {}", if active.get() == id { "border-primary" } else { "border-border hover:border-primary/50" })>
                        <div class="flex gap-1.5 mb-2">{colours.iter().map(|c| dot((*c).to_owned())).collect_view()}</div>
                        <p class="text-xs font-medium text-foreground truncate">{*label}</p>
                        <Show when=move || active.get() == id><span class="absolute top-1.5 right-1.5 text-primary">{crate::icons::check("h-3 w-3")}</span></Show>
                    </div>
                }
            }).collect_view()}
            <For each=move || custom.get() key=|t| t.id.clone() let:t>
                {
                    let id = StoredValue::new(t.id.clone());
                    let name = t.name.clone();
                    let share = encode_share(&t);
                    view! {
                        <div on:click=move |_| select_theme(id.get_value()) class=move || format!("{tile} {}", if active.get() == id.get_value() { "border-primary" } else { "border-border hover:border-primary/50" })>
                            <div class="flex gap-1.5 mb-2">{dot(t.colors.bg.clone())}{dot(t.colors.surface.clone())}{dot(t.colors.accent.clone())}</div>
                            <p class="text-xs font-medium text-foreground truncate">{name.clone()}</p>
                            <Show when=move || active.get() == id.get_value()><span class="absolute top-1.5 right-6 text-primary">{crate::icons::check("h-3 w-3")}</span></Show>
                            <button
                                on:click=move |ev| {
                                    ev.stop_propagation();
                                    let share = share.clone();
                                    leptos::task::spawn_local(async move {
                                        if crate::browser::copy_text(&share).await {
                                            copied.set(id.try_get_value());
                                            crate::browser::after(1800, move || { let _ = copied.try_update(|c| if *c == id.try_get_value() { *c = None }); });
                                        } else {
                                            flash_error("Could not copy to clipboard");
                                        }
                                    });
                                }
                                class="absolute top-1 left-1 rounded p-0.5 text-muted-foreground hover:text-primary opacity-0 group-hover:opacity-100 transition-opacity"
                                aria-label=format!("Copy {name} share string")
                                title="Copy share string"
                            >
                                {move || if copied.get().as_deref() == Some(id.get_value().as_str()) { crate::icons::check("h-3 w-3 text-primary").into_any() } else { crate::icons::download("h-3 w-3").into_any() }}
                            </button>
                            <button
                                on:click=move |ev| {
                                    ev.stop_propagation();
                                    if clicks.is_second() {
                                        return;
                                    }
                                    let gone = id.get_value();
                                    theme::remove_style(&gone);
                                    custom.update(|l| l.retain(|t| t.id != gone));
                                    theme::save_custom(&custom.get_untracked());
                                    if active.get_untracked() == gone {
                                        select_theme("dark".into());
                                    }
                                }
                                class="absolute top-1 right-1 rounded p-0.5 text-muted-foreground hover:text-destructive opacity-0 group-hover:opacity-100 transition-opacity"
                                aria-label=format!("Delete {name} theme")
                            >
                                {crate::icons::x("h-3 w-3")}
                            </button>
                        </div>
                    }
                }
            </For>
            <div on:click=move |_| creating.set(true) class="group relative cursor-pointer rounded-lg border-2 border-dashed border-border hover:border-primary/50 p-3 transition-all w-28 flex flex-col items-center justify-center gap-1.5 min-h-[4.5rem]">
                <span class="inline-flex h-7 w-7 items-center justify-center rounded-full border border-dashed border-border group-hover:border-primary/50 transition-colors">{crate::icons::plus("h-3.5 w-3.5 text-muted-foreground")}</span>
                <p class="text-xs text-muted-foreground">"Add custom"</p>
            </div>
            <div on:click=move |_| { import_open.update(|o| *o = !*o); import_error.set(None); } class="group relative cursor-pointer rounded-lg border-2 border-dashed border-border hover:border-primary/50 p-3 transition-all w-28 flex flex-col items-center justify-center gap-1.5 min-h-[4.5rem]">
                <span class="inline-flex h-7 w-7 items-center justify-center rounded-full border border-dashed border-border group-hover:border-primary/50 transition-colors">{crate::icons::upload("h-3.5 w-3.5 text-muted-foreground")}</span>
                <p class="text-xs text-muted-foreground">"Import"</p>
            </div>
        </div>
        <Show when=move || import_open.get()>
            <div class="mt-3 rounded-lg border border-border bg-card p-3 max-w-md">
                <label class="block text-xs text-muted-foreground mb-1">"Paste a theme share string"</label>
                <div class="flex gap-2">
                    <input type="text" bind:value=import_value on:keydown=move |ev| if ev.key() == "Enter" { do_import() } placeholder="umt-theme-v1:…" class="flex-1 rounded-md border border-border bg-background px-3 py-1.5 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-1 focus:ring-ring" />
                    <button on:click=move |_| do_import() disabled=move || import_value.get().trim().is_empty() class="px-3 py-1.5 rounded-md text-sm bg-primary text-primary-foreground hover:opacity-90 transition-opacity disabled:opacity-40 disabled:cursor-not-allowed">"Import"</button>
                </div>
                {move || import_error.get().map(|e| view! { <p class="mt-1.5 text-xs text-destructive">{e}</p> })}
                <p class="mt-1.5 text-xs text-muted-foreground">"Hover a custom theme and click the " {crate::icons::download("inline h-3 w-3 align-text-bottom")} " icon to copy its share string."</p>
            </div>
        </Show>
        <Show when=move || creating.get()>
            <theme::CreateTheme
                on_close=Callback::new(move |_| creating.set(false))
                on_save=Callback::new(move |t: CustomTheme| {
                    let id = t.id.clone();
                    custom.update(|l| { l.retain(|x| x.id != t.id); l.push(t); });
                    theme::save_custom(&custom.get_untracked());
                    active.set(id);
                })
            />
        </Show>
    }
}

// ----------------------------------------------------------------------------------------------
// Playback
// ----------------------------------------------------------------------------------------------

const LANGS: &[(&str, &str)] = &[
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("ja", "Japanese"),
    ("zh", "Chinese"),
];
const SUB_LANGS: &[(&str, &str)] = &[
    ("", "Off"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("ja", "Japanese"),
    ("zh", "Chinese"),
];

#[component]
pub fn Playback() -> impl IntoView {
    let prefs = use_prefs();
    let p = move || prefs.playback.get();
    view! {
        <Layout title="Playback">
            <div class="space-y-6">
                {card("Video Quality", view! {
                    {row("Preferred Quality", view! { {move || select(&[("0", "Auto (Best available)"), ("120000000", "4K (120 Mbps)"), ("20000000", "1080p (20 Mbps)"), ("8000000", "1080p (8 Mbps)"), ("4000000", "720p (4 Mbps)"), ("1500000", "480p (1.5 Mbps)")], p().quality.to_string(), move |v| prefs.set_playback(|x| x.quality = v.parse().unwrap_or(0)))} }.into_any())}
                    {row("Hardware Acceleration", view! { {move || select(&[("auto", "Auto (recommended)"), ("software", "Software only")], p().hw_accel, move |v| prefs.set_playback(|x| x.hw_accel = v))} }.into_any())}
                }.into_any())}
                {card("Audio & Subtitles", view! {
                    {row("Audio Language", view! { {move || select(LANGS, p().audio_lang, move |v| prefs.set_playback(|x| x.audio_lang = v))} }.into_any())}
                    {row("Subtitle Language", view! { {move || select(SUB_LANGS, p().subtitle_lang, move |v| prefs.set_playback(|x| x.subtitle_lang = v))} }.into_any())}
                    {row("Subtitle Size", view! { {move || select(&[("small", "Small"), ("normal", "Normal"), ("large", "Large")], p().subtitle_size, move |v| prefs.set_playback(|x| x.subtitle_size = v))} }.into_any())}
                    {row("Subtitle Background", view! { {move || select(&[("none", "None"), ("semi", "Semi-transparent"), ("opaque", "Opaque")], p().subtitle_bg, move |v| prefs.set_playback(|x| x.subtitle_bg = v))} }.into_any())}
                    {row("Subtitle Color", view! { {move || select(&[("white", "White"), ("yellow", "Yellow")], p().subtitle_color, move |v| prefs.set_playback(|x| x.subtitle_color = v))} }.into_any())}
                }.into_any())}
                {card("Playback Behavior", view! {
                    {row("Auto-play Next Episode", view! { {move || toggle(p().auto_play_next, move |v| prefs.set_playback(|x| x.auto_play_next = v))} }.into_any())}
                    {row("Auto-play Delay", view! { {move || select(&[("5", "5 seconds"), ("10", "10 seconds"), ("15", "15 seconds"), ("0", "Immediately")], p().auto_play_delay.to_string(), move |v| prefs.set_playback(|x| x.auto_play_delay = v.parse().unwrap_or(10)))} }.into_any())}
                    {row("Skip Intro", view! { {move || toggle(p().skip_intro, move |v| prefs.set_playback(|x| x.skip_intro = v))} }.into_any())}
                    {row("Resume Mode", view! { {move || select(&[("ask", "Always ask"), ("resume", "Resume automatically"), ("restart", "Always restart")], p().resume_mode, move |v| prefs.set_playback(|x| x.resume_mode = v))} }.into_any())}
                }.into_any())}
            </div>
        </Layout>
    }
}

// ----------------------------------------------------------------------------------------------
// Quality profiles
// ----------------------------------------------------------------------------------------------

fn cond_values(kind: &str) -> &'static [&'static str] {
    match kind {
        "source" => &[
            "BluRay",
            "BluRay REMUX",
            "WEB-DL",
            "WEBRip",
            "HDTV",
            "DVDRip",
            "CAM",
            "TS",
        ],
        "codec" => &["x264", "x265", "xvid", "divx"],
        _ => &["480p", "576p", "720p", "1080p", "2160p"],
    }
}

/// The reference's condition editor, shared with the admin quality-profiles page.
pub fn condition_editor(conditions: RwSignal<Vec<Value>>) -> impl IntoView {
    let sel = "rounded bg-zinc-800 border border-zinc-700 px-2 py-1 text-xs text-zinc-200 focus:outline-none";
    view! {
        <div class="space-y-2">
            {move || conditions.get().into_iter().enumerate().map(|(i, c)| {
                let kind = s(&c, "type");
                let value = s(&c, "value");
                let set = move |k: &'static str, v: Value| conditions.update(|l| if let Some(x) = l.get_mut(i) {
                    if k == "type" && x["type"] != v { x["value"] = json!(cond_values(v.as_str().unwrap_or(""))[0]); }
                    x[k] = v;
                });
                view! {
                    <div class="flex flex-wrap items-center gap-2 rounded-lg bg-zinc-900 border border-zinc-800 px-3 py-2">
                        <select on:change=move |ev| set("type", json!(event_target_value(&ev))) class=sel>
                            {["resolution", "source", "codec"].into_iter().map(|t| view! { <option value=t selected=t == kind>{t}</option> }).collect_view()}
                        </select>
                        <select on:change=move |ev| set("value", json!(event_target_value(&ev))) class=sel>
                            {cond_values(&kind).iter().map(|v| view! { <option value=*v selected=*v == value>{*v}</option> }).collect_view()}
                        </select>
                        <label class="flex items-center gap-1 cursor-pointer text-xs text-zinc-300">
                            <input type="checkbox" prop:checked=c["required"].as_bool().unwrap_or(false) on:change=move |ev| set("required", json!(event_target_checked(&ev))) />"Required"
                        </label>
                        <label class="flex items-center gap-1 cursor-pointer text-xs text-zinc-300">
                            <input type="checkbox" prop:checked=c["negate"].as_bool().unwrap_or(false) on:change=move |ev| set("negate", json!(event_target_checked(&ev))) />"Exclude"
                        </label>
                        <button on:click=move |_| conditions.update(|l| { l.remove(i); }) class="ml-auto text-zinc-500 hover:text-red-400 text-xs px-1">"✕"</button>
                    </div>
                }
            }).collect_view()}
            <button
                on:click=move |_| conditions.update(|l| l.push(json!({ "type": "resolution", "value": "1080p", "required": false, "negate": false })))
                class="rounded-lg border border-dashed border-zinc-700 px-3 py-1.5 text-xs text-zinc-500 hover:border-zinc-500 hover:text-zinc-300 transition-colors"
            >
                "+ Add condition"
            </button>
        </div>
    }
}

fn condition_summary(conditions: &[Value]) -> String {
    if conditions.is_empty() {
        return "Any release".into();
    }
    conditions
        .iter()
        .map(|c| {
            let required = c["required"].as_bool().unwrap_or(false);
            let negate = c["negate"].as_bool().unwrap_or(false);
            format!(
                "{}{}",
                if required {
                    if negate {
                        "✕ "
                    } else {
                        "✓ "
                    }
                } else {
                    "~ "
                },
                s(c, "value")
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What a profile editor hands back on save: name, conditions, and its error and busy signals.
type SaveArgs = (String, Vec<Value>, RwSignal<String>, RwSignal<bool>);
#[component]
fn ProfileEditor(
    name: String,
    conditions: Vec<Value>,
    on_save: Callback<SaveArgs>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let name = RwSignal::new(name);
    let conditions = RwSignal::new(conditions);
    let busy = RwSignal::new(false);
    let err = RwSignal::new(String::new());
    view! {
        <div class="rounded-xl border border-border bg-card p-5 space-y-4">
            <div>
                <label class="block text-xs text-muted-foreground mb-1">"Profile name"</label>
                <input bind:value=name placeholder="e.g. My 1080p WEB-DL" class="w-full rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary" />
            </div>
            <div>
                <p class="text-xs text-muted-foreground mb-2">"Conditions — Required + Exclude = hard-reject. Required = must match. Not required = scoring bonus."</p>
                {condition_editor(conditions)}
            </div>
            {move || (!err.get().is_empty()).then(|| view! { <p class="text-xs text-red-400 light:text-red-700">{err.get()}</p> })}
            <div class="flex gap-2">
                <button
                    on:click=move |_| {
                        let n = name.get_untracked().trim().to_owned();
                        if n.is_empty() { err.set("Name is required".into()); return; }
                        err.set(String::new());
                        busy.set(true);
                        on_save.run((n, conditions.get_untracked(), err, busy));
                    }
                    disabled=move || busy.get()
                    class="rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground hover:bg-primary/90 disabled:opacity-50"
                >
                    {move || if busy.get() { "Saving…" } else { "Save" }}
                </button>
                <button on:click=move |_| on_cancel.run(()) class="rounded-lg border border-border px-4 py-2 text-sm hover:bg-muted">"Cancel"</button>
            </div>
        </div>
    }
}

#[component]
pub fn Quality() -> impl IntoView {
    let data = RwSignal::new(None::<Value>);
    let default_id = RwSignal::new(None::<i64>);
    let creating = RwSignal::new(false);
    let editing = RwSignal::new(None::<i64>);
    let saving_default = RwSignal::new(false);
    let msg = RwSignal::new(String::new());
    let failed = RwSignal::new(None::<String>);
    let load = move || {
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/automation/profiles").await {
                Ok(d) => {
                    default_id.set(d["defaultProfileId"].as_i64());
                    data.set(Some(d));
                    failed.set(None);
                }
                Err(e) => failed.set(Some(load_failed("the quality profiles", &e))),
            }
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            load();
        }
    });
    let set_default = move |id: Option<i64>| {
        saving_default.set(true);
        msg.set(String::new());
        leptos::task::spawn_local(async move {
            match api::write::<Value>(
                Method::Patch,
                "/api/auth/profile/default-quality-profile",
                Some(json!({ "profileId": id })),
            )
            .await
            {
                Ok(_) => {
                    default_id.set(id);
                    msg.set("Default saved.".into());
                    crate::browser::after(2500, move || {
                        let _ = msg.try_set(String::new());
                    });
                }
                Err(_) => msg.set("Failed to save default.".into()),
            }
            saving_default.set(false);
        });
    };
    let save = move |id: Option<i64>, (name, conditions, err, busy): SaveArgs| {
        leptos::task::spawn_local(async move {
            let body = json!({ "name": name, "conditions": conditions });
            let result = match id {
                None => api::post::<Value>("/api/automation/profiles", body)
                    .await
                    .map_err(|e| {
                        if e.message.is_empty() {
                            "Failed to create profile".to_owned()
                        } else {
                            e.message
                        }
                    }),
                Some(id) => api::write::<Value>(
                    Method::Patch,
                    format!("/api/quality-profiles/{id}"),
                    Some(body),
                )
                .await
                .map_err(|_| "Save failed".to_owned()),
            };
            let _ = busy.try_set(false);
            match result {
                Ok(_) => {
                    if id.is_none() {
                        creating.set(false)
                    } else {
                        editing.set(None)
                    }
                    load();
                }
                Err(e) => {
                    let _ = err.try_set(e);
                }
            }
        });
    };
    let delete = move |id: i64, name: String| {
        if !crate::browser::confirm(&format!("Delete profile \"{name}\"?")) {
            return;
        }
        leptos::task::spawn_local(async move {
            if let Err(e) =
                api::write::<Value>(Method::Delete, format!("/api/quality-profiles/{id}"), None)
                    .await
            {
                failed.set(Some(action_failed("delete the profile", &e)));
                return;
            }
            if default_id.try_get_untracked().flatten() == Some(id) {
                set_default(None);
            }
            load();
        });
    };
    view! {
        <Layout title="Quality">
            {move || match data.get() {
                None => match failed.get() {
                    Some(message) => view! { <LoadError message=message on_retry=Callback::new(move |_| load()) /> }.into_any(),
                    None => view! { <div class="text-sm text-muted-foreground">"Loading…"</div> }.into_any(),
                },
                Some(d) => {
                    let profiles = d["profiles"].as_array().cloned().unwrap_or_default();
                    let (shared, mine): (Vec<Value>, Vec<Value>) = profiles.into_iter().partition(|p| p["user_id"].is_null());
                    let now = default_id.get();
                    let opt = |p: &Value| { let id = p["id"].as_i64().unwrap_or(0); view! { <option value=id.to_string() selected=now == Some(id)>{s(p, "name")}</option> } };
                    view! {
                        <div class="space-y-8 max-w-2xl">
                            {move || failed.get().map(|message| view! { <crate::ui::ErrorNote message=message /> })}
                            <div>
                                <h2 class="text-lg font-semibold mb-1">"Quality Profiles"</h2>
                                <p class="text-sm text-muted-foreground">"Set a default profile that pre-fills the quality selector when you request content. You can also build your own profiles."</p>
                            </div>
                            <section class="rounded-lg border border-border bg-card p-5 space-y-3">
                                <h3 class="text-sm font-semibold">"Default Profile"</h3>
                                <p class="text-xs text-muted-foreground">"Pre-selected in the request options on the browse page. You can still override per-request."</p>
                                <div class="flex items-center gap-3">
                                    <select on:change=move |ev| set_default(event_target_value(&ev).parse().ok()) disabled=move || saving_default.get() class="rounded-lg border border-border bg-background px-3 py-2 text-sm focus:outline-none focus:ring-1 focus:ring-primary flex-1">
                                        <option value="" selected=now.is_none()>"None (choose per request)"</option>
                                        {(!shared.is_empty()).then(|| view! { <optgroup label="Shared">{shared.iter().map(opt).collect_view()}</optgroup> })}
                                        {(!mine.is_empty()).then(|| view! { <optgroup label="My Profiles">{mine.iter().map(opt).collect_view()}</optgroup> })}
                                    </select>
                                    {move || (!msg.get().is_empty()).then(|| view! { <span class=if msg.get().starts_with("Failed") { "text-xs text-destructive" } else { "text-xs text-green-500 light:text-green-700" }>{msg.get()}</span> })}
                                </div>
                            </section>
                            <section class="space-y-3">
                                <div class="flex items-center justify-between">
                                    <h3 class="text-sm font-semibold">"My Profiles"</h3>
                                    <Show when=move || !creating.get()>
                                        <button on:click=move |_| { creating.set(true); editing.set(None); } class="rounded-lg bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground hover:bg-primary/90">"+ New Profile"</button>
                                    </Show>
                                </div>
                                <Show when=move || creating.get()>
                                    <ProfileEditor name=String::new() conditions=Vec::new() on_save=Callback::new(move |a| save(None, a)) on_cancel=Callback::new(move |_| creating.set(false)) />
                                </Show>
                                {(mine.is_empty() && !creating.get()).then(|| view! { <p class="text-sm text-muted-foreground">"No custom profiles yet."</p> })}
                                {mine.into_iter().map(|p| {
                                    let id = p["id"].as_i64().unwrap_or(0);
                                    let name = s(&p, "name");
                                    let conds = p["conditions"].as_array().cloned().unwrap_or_default();
                                    if editing.get() == Some(id) {
                                        return view! { <div><ProfileEditor name=name conditions=conds on_save=Callback::new(move |a| save(Some(id), a)) on_cancel=Callback::new(move |_| editing.set(None)) /></div> }.into_any();
                                    }
                                    let n2 = name.clone();
                                    view! {
                                        <div>
                                            <div class="rounded-xl border border-border bg-card px-4 py-3 flex items-center justify-between gap-4">
                                                <div class="min-w-0">
                                                    <p class="text-sm font-medium flex items-center gap-2">
                                                        {name.clone()}
                                                        {(now == Some(id)).then(|| view! { <span class="text-xs rounded-full px-2 py-0.5 bg-primary/20 text-primary border border-primary/30">"Default"</span> })}
                                                    </p>
                                                    <p class="text-xs text-muted-foreground truncate">{condition_summary(&conds)}</p>
                                                </div>
                                                <div class="flex items-center gap-2 shrink-0">
                                                    <button on:click=move |_| { editing.set(Some(id)); creating.set(false); } class="rounded px-2 py-1 text-xs hover:bg-muted text-muted-foreground">"Edit"</button>
                                                    <button on:click=move |_| delete(id, n2.clone()) class="rounded px-2 py-1 text-xs hover:bg-red-500/10 text-red-400 light:text-red-700">"Delete"</button>
                                                </div>
                                            </div>
                                        </div>
                                    }
                                        .into_any()
                                }).collect_view()}
                            </section>
                        </div>
                    }
                        .into_any()
                }
            }}
        </Layout>
    }
}

// ----------------------------------------------------------------------------------------------
// Advanced, About, Shortcuts, Torrent
// ----------------------------------------------------------------------------------------------

#[component]
pub fn Advanced() -> impl IntoView {
    let clear = move |_| {
        if crate::browser::confirm("Clear all saved preferences? This cannot be undone.") {
            for key in [
                "unified-playback-prefs",
                "unified-display-prefs",
                "unified-theme",
            ] {
                crate::browser::remove(key);
            }
            crate::browser::reload();
        }
    };
    view! {
        <Layout title="Advanced">
            <div class="space-y-6">
                <div class="flex items-start gap-3 rounded-lg border border-yellow-500/40 bg-yellow-500/10 p-4">
                    {crate::icons::alert_triangle("h-5 w-5 text-yellow-500 light:text-yellow-800 flex-shrink-0 mt-0.5")}
                    <p class="text-sm text-yellow-200 light:text-yellow-800">"Advanced settings are intended for debugging. Incorrect values may break functionality."</p>
                </div>
                <section class="rounded-lg border border-border bg-card p-6 space-y-3">
                    <h2 class="text-lg font-semibold">"Download Client"</h2>
                    <div class="flex items-center justify-between py-2">
                        <span class="text-sm font-medium">"Active Client"</span>
                        <span class="text-sm text-muted-foreground">"UMT"</span>
                    </div>
                    <p class="text-xs text-muted-foreground">"Changing the download client requires a container restart and is configured via environment variables."</p>
                </section>
                <section class="rounded-lg border border-destructive/40 bg-card p-6 space-y-3">
                    <h2 class="text-lg font-semibold text-destructive">"Danger Zone"</h2>
                    <div class="flex items-center justify-between gap-4">
                        <div>
                            <p class="text-sm font-medium">"Clear All Preferences"</p>
                            <p class="text-xs text-muted-foreground mt-0.5">"Resets all playback, display, and theme settings to defaults."</p>
                        </div>
                        <button on:click=clear class="rounded-md border border-destructive px-4 py-2 text-sm font-medium text-destructive hover:bg-destructive hover:text-destructive-foreground transition-colors">"Clear"</button>
                    </div>
                </section>
            </div>
        </Layout>
    }
}

struct Release {
    version: String,
    date: String,
    sections: Vec<(String, Vec<String>)>,
}

/// The three newest releases of the changelog, read as the reference read it: `## [version] —
/// date` headings, `### Added|Changed|Fixed|Security|Removed` sections, the first line of each
/// `- ` bullet with bold marks dropped.
fn changelog() -> Vec<Release> {
    const RAW: &str = include_str!("../changelog.md");
    RAW.split("\n## [")
        .skip(1)
        .take(3)
        .map(|chunk| {
            let first = chunk.lines().next().unwrap_or("");
            let version = first.split(']').next().unwrap_or("?").trim().to_owned();
            let date = first
                .split_once('—')
                .map(|(_, d)| d.trim().to_owned())
                .unwrap_or_default();
            let mut sections = Vec::new();
            let mut current: Option<(String, Vec<String>)> = None;
            for line in chunk.lines().skip(1) {
                if let Some(h) = line.strip_prefix("### ") {
                    if let Some(done) = current.take() {
                        sections.push(done);
                    }
                    current = ["Added", "Changed", "Fixed", "Security", "Removed"]
                        .contains(&h.trim())
                        .then(|| (h.trim().to_owned(), Vec::new()));
                } else if line.starts_with("---") || line.starts_with("## ") {
                    if let Some(done) = current.take() {
                        sections.push(done);
                    }
                } else if let (Some((_, bullets)), Some(b)) =
                    (current.as_mut(), line.strip_prefix("- "))
                {
                    bullets.push(b.replace("**", ""));
                }
            }
            if let Some(done) = current.take() {
                sections.push(done);
            }
            sections.retain(|(_, b)| !b.is_empty());
            Release {
                version,
                date,
                sections,
            }
        })
        .collect()
}

const TIPS: [(&str, &str); 4] = [
    ("Searching", "Typing in the search bar finds content in your library or discovers new titles to request."),
    ("Requesting Content", "If something isn't in the library, hit Request on its detail page and it will be queued for download."),
    ("Player Tools", "The sliders icon during playback opens equalizer, speed controls, A/B loop, bookmarks, and more."),
    ("Keyboard Shortcuts", "Space plays or pauses, F toggles fullscreen, M mutes, and arrow keys seek and adjust volume."),
];

#[component]
pub fn About() -> impl IntoView {
    view! {
        <Layout title="About">
            <div class="space-y-6">
                <section class="rounded-lg border border-border bg-card p-6 space-y-4">
                    <h2 class="text-lg font-semibold">"Version"</h2>
                    <div class="flex items-center justify-between py-3">
                        <span class="text-sm font-medium">"Unified Media"</span>
                        <span class="text-sm text-muted-foreground font-mono">{env!("CARGO_PKG_VERSION")}</span>
                    </div>
                </section>
                <section class="rounded-lg border border-border bg-card p-6 space-y-4">
                    <h2 class="text-lg font-semibold">"What's New"</h2>
                    {let releases = changelog(); if releases.is_empty() {
                        view! { <p class="text-sm text-muted-foreground">"Changelog unavailable."</p> }.into_any()
                    } else {
                        view! {
                            <div class="space-y-2">
                                {releases.into_iter().enumerate().map(|(i, r)| view! {
                                    <details open=i == 0 class="rounded-md border border-border bg-background">
                                        <summary class="cursor-pointer select-none px-4 py-3 text-sm font-medium">{format!("v{} — {}", r.version, r.date)}</summary>
                                        <div class="px-4 pb-4 pt-2 space-y-3">
                                            {r.sections.into_iter().map(|(heading, bullets)| view! {
                                                <div>
                                                    <p class="text-xs font-bold uppercase tracking-wide text-muted-foreground mb-1">{heading}</p>
                                                    <ul class="space-y-1">
                                                        {bullets.into_iter().map(|b| view! { <li class="text-sm text-muted-foreground flex gap-2"><span class="mt-0.5 shrink-0 text-muted-foreground">"–"</span><span>{b}</span></li> }).collect_view()}
                                                    </ul>
                                                </div>
                                            }).collect_view()}
                                        </div>
                                    </details>
                                }).collect_view()}
                            </div>
                        }
                            .into_any()
                    }}
                </section>
                <section class="rounded-lg border border-border bg-card p-6 space-y-4">
                    <h2 class="text-lg font-semibold">"Help & Tips"</h2>
                    <div class="grid grid-cols-2 gap-4">
                        {TIPS.iter().map(|(t, b)| view! { <div class="rounded-lg border border-border bg-card p-4 space-y-2"><p class="text-sm font-bold">{*t}</p><p class="text-sm text-muted-foreground">{*b}</p></div> }).collect_view()}
                    </div>
                </section>
                <section class="rounded-lg border border-border bg-card p-6">
                    <h2 class="text-lg font-semibold mb-2">"About"</h2>
                    <p class="text-sm text-muted-foreground">"Unified Media brings your entire media collection into one place. Browse, request, and watch — all without switching apps."</p>
                </section>
            </div>
        </Layout>
    }
}

/// The player's shortcuts, shared with the player's own help overlay.
pub const SHORTCUTS: [(&str, &[(&str, &str)]); 4] = [
    (
        "Playback",
        &[
            ("Space / K", "Play / Pause"),
            ("M", "Toggle mute"),
            ("F", "Toggle fullscreen"),
            (", .", "Step one frame backward / forward (while paused)"),
        ],
    ),
    (
        "Seeking",
        &[
            ("← → / J L", "Seek ±10 seconds"),
            ("Shift + ← →", "Seek ±30 seconds"),
            ("0 – 9", "Seek to 0% – 90% of duration"),
        ],
    ),
    ("Volume", &[("↑ ↓", "Volume ±10%")]),
    (
        "Tracks & navigation",
        &[
            ("S", "Cycle subtitle tracks (off → first → … → off)"),
            ("N", "Skip to next episode"),
            ("I", "Toggle stats overlay"),
        ],
    ),
];

#[component]
pub fn Shortcuts() -> impl IntoView {
    view! {
        <Layout title="Keyboard Shortcuts">
            <div class="space-y-6">
                <section class="rounded-lg border border-border bg-card p-6">
                    <h2 class="text-lg font-semibold mb-4">"Player Shortcuts"</h2>
                    <div class="space-y-6">
                        {SHORTCUTS.iter().map(|(title, list)| view! {
                            <div>
                                <h3 class="text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-2">{*title}</h3>
                                <div class="divide-y divide-border">
                                    {list.iter().map(|(keys, action)| view! {
                                        <div class="flex items-center justify-between py-3">
                                            <span class="text-sm text-muted-foreground">{*action}</span>
                                            <kbd class="inline-flex items-center rounded border border-border bg-muted px-2 py-1 text-xs font-mono font-medium">{*keys}</kbd>
                                        </div>
                                    }).collect_view()}
                                </div>
                            </div>
                        }).collect_view()}
                    </div>
                    <p class="mt-4 text-xs text-muted-foreground">"Shortcuts are active when the video player is open. Keyboard shortcut customization is not yet supported."</p>
                </section>
            </div>
        </Layout>
    }
}

#[component]
pub fn Torrent() -> impl IntoView {
    view! {
        <Layout title="Torrent">
            <AdminOnly>
                <TorrentSettings />
            </AdminOnly>
        </Layout>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_strings_round_trip() {
        let t = CustomTheme {
            id: "custom-1".into(),
            name: "Night ✨".into(),
            colors: ThemeColors::default(),
        };
        let back = decode_share(&encode_share(&t)).expect("decodes");
        assert_eq!(back.name, "Night ✨");
        assert_eq!(back.colors, t.colors.sanitized());
        assert!(decode_share("not a theme").is_none());
    }

    #[test]
    fn base64_matches_btoa() {
        assert_eq!(b64_encode(b"hello", false), "aGVsbG8=");
        assert_eq!(b64_encode(b"hello", true), "aGVsbG8");
        assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello");
    }

    #[test]
    fn password_rules_are_the_four() {
        assert!(password_rules("Abcdef1!", "joe").iter().all(|(ok, _)| *ok));
        assert!(password_rules("Abbb!joe1", "joe").iter().all(|(ok, _)| *ok));
        assert!(!password_rules("Abcdefg!", "joe")[2].0); // no number
        assert!(!password_rules("abcdef1!", "joe")[1].0); // no uppercase
    }

    #[test]
    fn initials_and_hue() {
        assert_eq!(initials("Jane Doe", "jd"), "JD");
        assert_eq!(initials("", "joseph"), "JO");
        assert!(username_hue("joe") < 360);
    }

    #[test]
    fn changelog_parses() {
        let c = changelog();
        assert_eq!(c.len(), 3);
        assert!(c.iter().any(|r| !r.sections.is_empty()));
    }
}
