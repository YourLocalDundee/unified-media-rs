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

/// Marks the page as being on a TV (Samsung, LG, or any browser opened once with `?tv=1`) before
/// first paint, so the big-screen layout in `main.css` and the remote in `tv.js` agree from the start.
const TV_MARK: &str = "(function(){var on=/Tizen|SMART-TV|Web0S|webOS|NetCast/i.test(navigator.userAgent);try{var t=new URLSearchParams(location.search).get('tv');if(t==='1')localStorage.setItem('um_tv','1');if(t==='0')localStorage.removeItem('um_tv');on=on||localStorage.getItem('um_tv')==='1';}catch(e){}if(on)document.documentElement.classList.add('tv-mode');})();";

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
                <link rel="manifest" href="/manifest.webmanifest" />
                <link rel="icon" href="/favicon.ico" />
                <link rel="apple-touch-icon" href="/apple-touch-icon.png" />
                <script inner_html=THEME_RESTORE></script>
                <script inner_html=TV_MARK></script>
                // TV remote control: does nothing unless the page is on a TV (or opened with ?tv=1).
                <script src="/tv.js" defer></script>
                // The Android app's own video player: does nothing outside that app.
                <script src="/native.js" defer></script>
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
    #[cfg(feature = "hydrate")]
    for name in ["fullscreenchange", "webkitfullscreenchange"] {
        let handle = window_event_listener_untyped(name, |_| pages::player::tell_shell());
        on_cleanup(move || handle.remove());
    }
    view! {
        <Stylesheet id="leptos" href="/pkg/um-web.css" />
        <Title text="Unified Media" />
        <Router>
            <Shell>
                <Routes fallback=|| view! { <pages::NotFound /> }>
                    <Route path=path!("/") view=pages::dashboard::Dashboard />
                    <Route path=path!("/search") view=pages::search::Search />
                    <Route path=path!("/browse") view=pages::browse::Browse />
                    <Route path=path!("/browse/discover/:media_type/:tmdb_id") view=pages::browse::Discover />
                    <Route path=path!("/browse/:id") view=pages::browse::BrowseDetail />
                    <Route path=path!("/library") view=pages::library::Library />
                    <Route path=path!("/library/:id") view=pages::library::LibraryDetail />
                    <Route path=path!("/books") view=pages::books::Books />
                    <Route path=path!("/requests") view=pages::requests::Requests />
                    <Route path=path!("/history") view=pages::history::History />
                    <Route path=path!("/downloads") view=pages::downloads::Downloads />
                    <Route path=path!("/watch/:id") view=pages::player::Watch />
                    <Route path=path!("/play/:id") view=pages::player::Play />
                    <Route path=path!("/offline") view=pages::Offline />
                    <Route path=path!("/register") view=pages::account::Register />
                    <Route path=path!("/forgot") view=pages::account::Forgot />
                    <Route path=path!("/reset-password") view=pages::account::ResetPassword />
                    <Route path=path!("/change-password") view=pages::account::ChangePassword />
                    <Route path=path!("/settings") view=pages::settings::SettingsIndex />
                    <Route path=path!("/settings/profile") view=pages::settings::Profile />
                    <Route path=path!("/settings/display") view=pages::settings::Display />
                    <Route path=path!("/settings/playback") view=pages::settings::Playback />
                    <Route path=path!("/settings/quality") view=pages::settings::Quality />
                    <Route path=path!("/settings/shortcuts") view=pages::settings::Shortcuts />
                    <Route path=path!("/settings/advanced") view=pages::settings::Advanced />
                    <Route path=path!("/settings/about") view=pages::settings::About />
                    <Route path=path!("/settings/torrent") view=pages::settings::Torrent />
                    <Route path=path!("/admin") view=pages::admin::AdminHome />
                    <Route path=path!("/admin/requests") view=pages::admin::AdminRequests />
                    <Route path=path!("/admin/activity") view=pages::admin::Activity />
                    <Route path=path!("/admin/server") view=pages::admin::Server />
                    <Route path=path!("/admin/audit") view=pages::admin::Audit />
                    <Route path=path!("/admin/settings") view=pages::admin::AdminSettings />
                    <Route path=path!("/admin/monitoring") view=pages::admin::Monitoring />
                    <Route path=path!("/admin/media-server") view=pages::admin::MediaServer />
                    <Route path=path!("/admin/users") view=pages::admin_users::Users />
                    <Route path=path!("/admin/users/:id") view=pages::admin_users::UserDetail />
                    <Route path=path!("/admin/collections") view=pages::admin_collections::Collections />
                    <Route path=path!("/admin/subtitles") view=pages::admin_subtitles::Subtitles />
                    <Route path=path!("/admin/quality-profiles") view=pages::admin_quality::QualityProfiles />
                    <Route path=path!("/admin/indexers") view=pages::admin_indexers::Indexers />
                    <Route path=path!("/admin/indexers/search") view=pages::admin_indexers::IndexerSearch />
                    <Route path=path!("/admin/indexers/compare") view=pages::admin_indexers::Compare />
                    <Route path=path!("/admin/automation") view=pages::admin_automation::Automation />
                    <Route path=path!("/admin/automation/bridge") view=pages::admin_automation::Bridge />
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

#[cfg(test)]
mod tests {
    const WORKER: &str = include_str!("../public/sw.js");

    /// The worker's install fails, taking push and the offline page with it, if one file it
    /// stores up front is missing.
    #[test]
    fn every_file_the_service_worker_stores_exists() {
        let list = WORKER
            .split_once("const PRECACHE_URLS = [")
            .and_then(|(_, rest)| rest.split_once(']'))
            .expect("the list")
            .0;
        let mut urls: Vec<&str> = list.split('\'').skip(1).step_by(2).collect();
        assert!(list.contains("OFFLINE_URL"));
        urls.push("/offline.html");
        assert!(urls.len() > 4, "{urls:?}");
        for url in urls {
            let file = format!("{}/public{url}", env!("CARGO_MANIFEST_DIR"));
            assert!(std::path::Path::new(&file).is_file(), "{url} is not served");
        }
        assert!(
            !WORKER.contains("/unified/"),
            "the app is served at the root"
        );
    }

    #[test]
    fn the_manifest_opens_the_app_at_the_root() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../public/manifest.webmanifest")).unwrap();
        assert_eq!(manifest["start_url"], "/");
        assert_eq!(manifest["scope"], "/");
        for icon in manifest["icons"].as_array().unwrap() {
            let file = format!(
                "{}/public{}",
                env!("CARGO_MANIFEST_DIR"),
                icon["src"].as_str().unwrap()
            );
            assert!(std::path::Path::new(&file).is_file(), "{file}");
        }
    }

    /// The offline page is shown at the address that was asked for, so trying again must reload
    /// it, not go to the dashboard.
    #[test]
    fn trying_again_offline_keeps_the_address() {
        let page = include_str!("../public/offline.html");
        assert!(page.contains("location.reload()"));
        assert!(!page.contains("href="));
    }
}
