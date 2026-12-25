//! The app shell: the reference's `AppLayout`, `Sidebar`, `Header` and `MobileNav`.
//!
//! The watch and play pages get no shell, and nor do the sign-up, forgot-password,
//! reset-password and change-password pages, as in the reference's `ConditionalLayout`.

use leptos::prelude::*;
use leptos_router::hooks::use_location;

use crate::auth::use_auth;
use crate::dialog::close_outside;
use crate::icons;

struct NavItem {
    href: &'static str,
    label: &'static str,
    icon: fn(&'static str) -> AnyView,
    admin_only: bool,
}

fn nav_items() -> [NavItem; 6] {
    [
        NavItem {
            href: "/",
            label: "Dashboard",
            icon: |c| icons::home(c).into_any(),
            admin_only: false,
        },
        NavItem {
            href: "/browse",
            label: "Browse",
            icon: |c| icons::film(c).into_any(),
            admin_only: false,
        },
        NavItem {
            href: "/library",
            label: "Library",
            icon: |c| icons::library(c).into_any(),
            admin_only: false,
        },
        NavItem {
            href: "/books",
            label: "Books",
            icon: |c| icons::book_open(c).into_any(),
            admin_only: false,
        },
        NavItem {
            href: "/requests",
            label: "Requests",
            icon: |c| icons::clipboard_list(c).into_any(),
            admin_only: false,
        },
        NavItem {
            href: "/downloads",
            label: "Downloads",
            icon: |c| icons::download(c).into_any(),
            admin_only: true,
        },
    ]
}

fn is_active(pathname: &str, href: &str) -> bool {
    if href == "/" {
        pathname == "/"
    } else {
        pathname == href || pathname.starts_with(&format!("{href}/"))
    }
}

const BARE_PATHS: [&str; 4] = [
    "/register",
    "/forgot",
    "/reset-password",
    "/change-password",
];

/// Wraps every page, choosing whether it gets the shell.
#[component]
pub fn Shell(children: Children) -> impl IntoView {
    let location = use_location();
    let children = children();
    // Kept here and not in the sidebar: opening the player takes the sidebar away while its links
    // are still being drawn for the new address, and what they read has to be there.
    let sidebar_open = RwSignal::new(true);
    let bare = move || {
        let path = location.pathname.get();
        path.starts_with("/watch/")
            || path.starts_with("/play/")
            || BARE_PATHS
                .iter()
                .any(|p| path == *p || path.starts_with(&format!("{p}/")))
    };
    view! {
        <div class=move || if bare() { "contents" } else { "site-pages relative flex h-screen overflow-hidden bg-background" }>
            <Show when=move || !bare()>
                <Sidebar open=sidebar_open />
            </Show>
            <div class=move || if bare() { "contents" } else { "flex flex-1 flex-col overflow-hidden" }>
                <Show when=move || !bare()>
                    <Header />
                </Show>
                <main class=move || if bare() { "" } else { "flex-1 overflow-y-auto p-6 pb-16 md:pb-6" }>
                    {children}
                </main>
            </div>
            <Show when=move || !bare()>
                <MobileNav />
            </Show>
        </div>
    }
}

#[component]
fn Sidebar(open: RwSignal<bool>) -> impl IntoView {
    let auth = use_auth();
    let location = use_location();
    let prefs = crate::prefs::use_prefs();
    let labels = move || prefs.display.with(|p| p.sidebar_labels);
    // The reference starts from the display preference; it is read after hydration so the
    // server's render and the first browser render agree.
    Effect::new(move |_| {
        if let Some(prefs) = crate::browser::load("unified-display-prefs")
            .and_then(|p| serde_json::from_str::<serde_json::Value>(&p).ok())
        {
            if prefs["sidebarCollapsed"].as_bool() == Some(true) {
                open.set(false);
            }
        }
    });
    view! {
        <aside class=move || {
            format!(
                "tv-rail hidden md:flex flex-col border-r border-border bg-card transition-all duration-300 ease-in-out {}",
                if open.get() { "w-56" } else { "w-16" },
            )
        }>
            <div class=move || {
                format!(
                    "flex h-16 items-center border-b border-border px-4 {}",
                    if open.get() { "justify-between" } else { "justify-center" },
                )
            }>
                <a href="/" class=move || format!("tv-rail-logo items-center gap-0.5 text-lg font-bold select-none {}", if open.get() { "flex" } else { "hidden" })>
                    <span class="text-primary">"U"</span>
                    <span class="tv-rail-label text-foreground">"nified Media"</span>
                </a>
                <button on:click=move |_| open.update(|o| *o = !*o) class="tv:hidden rounded p-2 hover:bg-accent">
                    {move || if open.get() { icons::chevron_left("h-4 w-4").into_any() } else { icons::chevron_right("h-4 w-4").into_any() }}
                </button>
            </div>
            <nav class="flex flex-1 flex-col gap-1 p-2">
                <Suspense fallback=|| ()>
                {move || {
                    let admin = auth.is_admin();
                    let path = location.pathname.get();
                    let labelled = open.get() && labels();
                    nav_items()
                        .into_iter()
                        .filter(|item| !item.admin_only || admin)
                        .map(|item| {
                            let class = format!(
                                "flex items-center gap-3 rounded-md px-3 py-2 text-sm font-medium transition-colors hover:bg-accent hover:text-accent-foreground {} {}",
                                if is_active(&path, item.href) { "bg-primary/10 text-primary" } else { "" },
                                if open.get() { "" } else { "justify-center px-2" },
                            );
                            view! {
                                <a href=item.href class=class title=(!labelled).then_some(item.label)>
                                    {(item.icon)("h-5 w-5 flex-shrink-0")}
                                    // Always there for a TV, whose menu shows them while it is used.
                                    <span class=if labelled { "tv-rail-label" } else { "tv-rail-label hidden" }>{item.label}</span>
                                </a>
                            }
                        })
                        .collect_view()
                }}
                </Suspense>
            </nav>
        </aside>
    }
}

#[component]
fn MobileNav() -> impl IntoView {
    let auth = use_auth();
    let location = use_location();
    view! {
        <nav class="fixed bottom-0 left-0 right-0 z-50 flex h-16 items-center justify-around border-t border-border bg-card md:hidden">
            <Suspense fallback=|| ()>
            {move || {
                let admin = auth.is_admin();
                let path = location.pathname.get();
                nav_items()
                    .into_iter()
                    .filter(|item| !item.admin_only || admin)
                    .map(|item| {
                        let class = format!(
                            "flex flex-col items-center gap-0.5 px-3 py-2 {}",
                            if is_active(&path, item.href) { "text-primary" } else { "text-muted-foreground" },
                        );
                        view! {
                            <a href=item.href class=class>
                                {(item.icon)("h-5 w-5")}
                                <span class="text-[10px] font-medium">{item.label}</span>
                            </a>
                        }
                    })
                    .collect_view()
            }}
            </Suspense>
        </nav>
    }
}

#[component]
fn Header() -> impl IntoView {
    let auth = use_auth();
    let menu_open = RwSignal::new(false);
    view! {
        <header class="tv-header flex h-16 items-center justify-end border-b border-border bg-card px-6">
            <div class="flex flex-shrink-0 items-center gap-2">
                <a
                    href="/search"
                    class="rounded-md p-2 hover:bg-accent text-muted-foreground hover:text-foreground transition-colors"
                >
                    {icons::search("h-5 w-5")}
                </a>
                <crate::theme::ThemeToggle />
                <Suspense fallback=|| view! { <div class="h-8 w-24 rounded-md border border-border"></div> }>
                    {move || {
                        auth.user.get().map(|user| match user {
                            Some(user) => {
                                let name = user.shown_name();
                                let name2 = name.clone();
                                view! {
                                    <div class="relative" use:close_outside=Callback::new(move |()| menu_open.set(false))>
                                        <button
                                            on:click=move |_| menu_open.update(|o| *o = !*o)
                                            class="flex items-center gap-2 rounded-md border border-border px-3 py-1.5 text-sm hover:bg-accent transition-colors"
                                        >
                                            {icons::user("h-4 w-4 text-muted-foreground")}
                                            <span class="hidden sm:inline">{name}</span>
                                        </button>
                                        <Show when=move || menu_open.get()>
                                            <div class="absolute right-0 top-10 z-50 w-52 rounded-lg border border-border bg-card shadow-xl py-1">
                                                <div class="px-3 py-2 text-xs text-muted-foreground font-medium">{name2.clone()}</div>
                                                <div class="border-t border-border my-1"></div>
                                                <a href="/settings/profile" on:click=move |_| menu_open.set(false) class="flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition-colors">
                                                    {icons::settings("h-4 w-4")} " Settings"
                                                </a>
                                                <a href="/settings/shortcuts" on:click=move |_| menu_open.set(false) class="flex items-center gap-2 px-3 py-2 text-sm hover:bg-accent transition-colors">
                                                    {icons::keyboard("h-4 w-4")} " Keyboard Shortcuts"
                                                </a>
                                                <div class="border-t border-border my-1"></div>
                                                <button
                                                    on:click=move |_| {
                                                        menu_open.set(false);
                                                        leptos::task::spawn_local(crate::auth::logout());
                                                    }
                                                    class="flex items-center gap-2 w-full px-3 py-2 text-sm text-destructive hover:bg-accent transition-colors"
                                                >
                                                    {icons::log_out("h-4 w-4")} " Sign Out"
                                                </button>
                                            </div>
                                        </Show>
                                    </div>
                                }
                                    .into_any()
                            }
                            None => view! { <LoginWidget /> }.into_any(),
                        })
                    }}
                </Suspense>
            </div>
        </header>
    }
}

#[component]
fn LoginWidget() -> impl IntoView {
    let open = RwSignal::new(false);
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let show_password = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let sign_in = Action::new(move |_: &()| {
        let body = serde_json::json!({ "username": username.get_untracked(), "password": password.get_untracked() });
        async move {
            match crate::api::post::<serde_json::Value>("/api/auth/login", body).await {
                Ok(data) if data["requiresPasswordChange"].as_bool() == Some(true) => {
                    crate::browser::reload_to("/change-password");
                }
                Ok(_) => crate::browser::reload_to(""),
                Err(err) if err.status == 429 => {
                    error.set("Too many attempts. Please wait before trying again.".into())
                }
                Err(err) if err.status == 0 => {
                    error.set("An unexpected error occurred. Please try again.".into())
                }
                Err(err) => error.set(if err.message.is_empty() {
                    "Invalid username or password.".into()
                } else {
                    err.message
                }),
            }
        }
    });
    let pending = sign_in.pending();
    view! {
        <div class="relative" use:close_outside=Callback::new(move |()| open.set(false))>
            <button
                on:click=move |_| open.update(|o| *o = !*o)
                class="flex items-center gap-2 rounded-md border border-border px-3 py-1.5 text-sm hover:bg-accent transition-colors"
            >
                {icons::log_in("h-4 w-4 text-muted-foreground")}
                <span>"Log In"</span>
            </button>
            <Show when=move || open.get()>
                <div class="absolute right-0 top-10 z-50 w-64 rounded-lg border border-border bg-card p-4 shadow-xl">
                    <form
                        class="space-y-3"
                        on:submit=move |ev| {
                            ev.prevent_default();
                            error.set(String::new());
                            sign_in.dispatch(());
                        }
                    >
                        <div>
                            <label for="corner-username" class="block text-xs font-medium text-foreground mb-1">"Username"</label>
                            <input
                                id="corner-username"
                                type="text"
                                autocomplete="username"
                                autofocus
                                required
                                bind:value=username
                                class="w-full rounded-md border border-border bg-background px-3 py-1.5 text-sm text-foreground placeholder-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary"
                                placeholder="your_username"
                            />
                        </div>
                        <div>
                            <label for="corner-password" class="block text-xs font-medium text-foreground mb-1">"Password"</label>
                            <div class="relative">
                                <input
                                    id="corner-password"
                                    type=move || if show_password.get() { "text" } else { "password" }
                                    autocomplete="current-password"
                                    required
                                    bind:value=password
                                    class="w-full rounded-md border border-border bg-background px-3 py-1.5 pr-9 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary"
                                    placeholder="••••••••"
                                />
                                <button
                                    type="button"
                                    on:click=move |_| show_password.update(|v| *v = !*v)
                                    class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground"
                                    aria-label=move || if show_password.get() { "Hide password" } else { "Show password" }
                                >
                                    {move || if show_password.get() { icons::eye_off("h-3.5 w-3.5").into_any() } else { icons::eye("h-3.5 w-3.5").into_any() }}
                                </button>
                            </div>
                        </div>
                        <Show when=move || !error.get().is_empty()>
                            <p class="text-xs text-red-400 light:text-red-700 rounded-md bg-red-400/10 px-2.5 py-1.5">{move || error.get()}</p>
                        </Show>
                        <button
                            type="submit"
                            disabled=move || pending.get()
                            class="w-full flex items-center justify-center gap-2 rounded-md bg-primary px-3 py-1.5 text-sm font-semibold text-primary-foreground hover:bg-primary/90 focus:outline-none focus:ring-2 focus:ring-primary focus:ring-offset-2 disabled:opacity-50 transition-colors"
                        >
                            {move || pending.get().then(|| icons::loader2("h-3.5 w-3.5 animate-spin"))}
                            {move || if pending.get() { "Signing in…" } else { "Sign In" }}
                        </button>
                    </form>
                </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::BARE_PATHS;

    /// The account pages are for someone who is not signed in, so none may show the menus.
    #[test]
    fn every_account_page_stands_alone() {
        let pages: Vec<&str> = include_str!("app.rs")
            .lines()
            .filter(|line| line.contains("pages::account::"))
            .filter_map(|line| line.split('"').nth(1))
            .collect();
        assert!(!pages.is_empty());
        for page in pages {
            assert!(BARE_PATHS.contains(&page), "{page} is drawn in the shell");
        }
    }
}
