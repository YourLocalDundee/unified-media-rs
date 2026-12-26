//! One module per area of the reference's `app/` directory.

use leptos::prelude::*;

pub mod account;
pub mod admin;
pub mod admin_automation;
pub mod admin_collections;
pub mod admin_indexers;
pub mod admin_quality;
pub mod admin_subtitles;
pub mod admin_users;
pub mod books;
pub mod browse;
pub mod dashboard;
pub mod downloads;
pub mod history;
pub mod library;
pub mod native_play;
pub mod player;
pub mod player_tools;
pub mod requests;
pub mod search;
pub mod settings;
pub mod torrent_settings;

fn centred(
    big: &'static str,
    title: &'static str,
    text: &'static str,
    link: &'static str,
) -> impl IntoView {
    view! {
        <div class="flex min-h-[60vh] flex-col items-center justify-center px-6 text-center">
            <div class="max-w-md space-y-4">
                <p class="text-5xl font-bold text-muted-foreground">{big}</p>
                <h1 class="text-2xl font-bold text-foreground">{title}</h1>
                <p class="text-sm text-muted-foreground">{text}</p>
                <div class="pt-2">
                    <a
                        href="/"
                        class="inline-block rounded-lg bg-primary px-5 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 focus:outline-none focus:ring-2 focus:ring-primary focus:ring-offset-2 focus:ring-offset-background"
                    >
                        {link}
                    </a>
                </div>
            </div>
        </div>
    }
}

#[component]
pub fn NotFound() -> impl IntoView {
    #[cfg(feature = "ssr")]
    if let Some(response) = use_context::<leptos_axum::ResponseOptions>() {
        response.set_status(axum::http::StatusCode::NOT_FOUND);
    }
    centred(
        "404",
        "Page not found",
        "The page you are looking for does not exist or may have been moved.",
        "Go home",
    )
}

#[component]
pub fn Offline() -> impl IntoView {
    view! {
        <leptos_meta::Title text="Offline — Unified Media" />
        {centred(
            "Offline",
            "No connection",
            "Unified Media needs a connection to load your library, requests, and downloads. Reconnect and try again.",
            "Try again",
        )}
    }
}

/// A page only admins see: the reference redirected everyone else home; here they get the same
/// "not found" a guessed URL gets, rendered by the page instead of a redirect. An account owing a
/// password change is sent to make it, as on every signed-in page.
#[component]
pub fn AdminOnly(children: ChildrenFn) -> impl IntoView {
    let auth = crate::auth::use_auth();
    let children = StoredValue::new(children);
    view! {
        <Suspense fallback=|| view! { <crate::ui::Loading /> }>
            {move || {
                auth.user.get().map(|user| {
                    if user.as_ref().is_some_and(|u| u.requires_password_change) {
                        view! { <leptos_router::components::Redirect path="/change-password" /> }.into_any()
                    } else if user.is_some_and(|u| u.is_admin()) {
                        children.with_value(|c| c()).into_any()
                    } else {
                        view! { <NotFound /> }.into_any()
                    }
                })
            }}
        </Suspense>
    }
}

/// A page for signed-in viewers: anyone else is sent home, as the reference's middleware did.
#[component]
pub fn SignedIn(children: ChildrenFn) -> impl IntoView {
    let auth = crate::auth::use_auth();
    let children = StoredValue::new(children);
    view! {
        <Suspense fallback=|| view! { <crate::ui::Loading /> }>
            {move || {
                auth.user.get().map(|user| {
                    if user.as_ref().is_some_and(|u| u.requires_password_change) {
                        view! { <leptos_router::components::Redirect path="/change-password" /> }.into_any()
                    } else if user.is_some() {
                        children.with_value(|c| c()).into_any()
                    } else {
                        view! { <leptos_router::components::Redirect path="/" /> }.into_any()
                    }
                })
            }}
        </Suspense>
    }
}

#[cfg(test)]
mod tests {
    /// `LocalResource` inside a gate kills the page on start-up when the viewer is already known;
    /// see `ui::Fetched`.
    #[test]
    fn gated_pages_do_not_read_local_resources() {
        for (file, text) in [
            ("admin.rs", include_str!("admin.rs")),
            ("admin_automation.rs", include_str!("admin_automation.rs")),
            ("admin_collections.rs", include_str!("admin_collections.rs")),
            ("admin_indexers.rs", include_str!("admin_indexers.rs")),
            ("admin_quality.rs", include_str!("admin_quality.rs")),
            ("admin_subtitles.rs", include_str!("admin_subtitles.rs")),
            ("admin_users.rs", include_str!("admin_users.rs")),
            ("downloads.rs", include_str!("downloads.rs")),
            ("settings.rs", include_str!("settings.rs")),
            ("torrent_settings.rs", include_str!("torrent_settings.rs")),
        ] {
            assert!(!text.contains("LocalResource"), "{file}");
        }
    }
}
