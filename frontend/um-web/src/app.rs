//! The document, the router, and every page's route: the reference's `app/` directory as one
//! table.

use leptos::prelude::*;
use leptos_meta::{provide_meta_context, MetaTags, Stylesheet, Title};
use leptos_router::components::{Route, Router, Routes};
use leptos_router::path;

use crate::layout::Shell;
use crate::pages;

/// The theme restore the reference ran before first paint, so a light-theme viewer never sees a
/// dark flash.
const THEME_RESTORE: &str = "(function(){try{var t=localStorage.getItem('unified-theme');if(t)document.documentElement.setAttribute('data-theme',t);else if(window.matchMedia('(prefers-color-scheme: light)').matches)document.documentElement.setAttribute('data-theme','light');}catch(e){}})();";

/// The HTML document the server renders around the app.
pub fn shell(options: LeptosOptions) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="en" class="dark" data-theme="dark">
            <head>
                <meta charset="utf-8" />
                <meta name="viewport" content="width=device-width, initial-scale=1" />
                <meta name="theme-color" media="(prefers-color-scheme: dark)" content="#0f1729" />
                <meta name="theme-color" media="(prefers-color-scheme: light)" content="#ffffff" />
                <meta name="apple-mobile-web-app-capable" content="yes" />
                <meta name="apple-mobile-web-app-title" content="Unified" />
                <meta name="apple-mobile-web-app-status-bar-style" content="black-translucent" />
                <meta name="description" content="Unified media dashboard" />
                <link rel="icon" href="/favicon.ico" />
                <link rel="apple-touch-icon" href="/apple-touch-icon.png" />
                <script inner_html=THEME_RESTORE></script>
                <AutoReload options=options.clone() />
                <HydrationScripts options />
                <MetaTags />
            </head>
            <body class="min-h-screen bg-background font-sans antialiased">
                <App />
            </body>
        </html>
    }
}

#[component]
pub fn App() -> impl IntoView {
    provide_meta_context();
    crate::auth::provide_auth();
    crate::prefs::provide_prefs();
    // The service worker the reference registered for push and the offline page.
    Effect::new(|_| register_service_worker());
    view! {
        <Stylesheet id="leptos" href="/pkg/um-web.css" />
        <Title text="minime" />
        <Router>
            <Shell>
                <Routes fallback=|| view! { <pages::NotFound /> }>
                    <Route path=path!("/") view=pages::dashboard::Dashboard />
                    <Route path=path!("/join") view=pages::party::Join />
                    <Route path=path!("/offline") view=pages::Offline />
                </Routes>
            </Shell>
        </Router>
    }
}

fn register_service_worker() {
    #[cfg(feature = "hydrate")]
    if let Some(window) = web_sys::window() {
        // Only on a secure origin: elsewhere (plain http on the LAN) the browser has no
        // serviceWorker at all, and calling into it throws.
        let navigator = window.navigator();
        let container =
            js_sys::Reflect::get(&navigator, &"serviceWorker".into()).unwrap_or_default();
        if window.is_secure_context() && !container.is_undefined() && !container.is_null() {
            let _ = navigator.service_worker().register("/sw.js");
        }
    }
}
