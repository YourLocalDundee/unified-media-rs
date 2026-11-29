//! Unified Media's Android app (phones and TVs): a window onto the live site.
//!
//! The site is the app. This shell opens `https://minijoe.dev/` (see `tauri.conf.json`) in the
//! system WebView, so its cookies and origin are the browser's and signing in, playback and the
//! watch-party socket work as they do there; a web deploy reaches every installed copy at once.
//! What the shell adds is the launcher entry: on a TV it is a leanback app with a banner, and the
//! remote's D-pad moves focus through the page (`gen/android` manifest, and the site's own
//! focus styles).

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("error while running Unified Media");
}
