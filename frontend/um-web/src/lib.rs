//! um-web: the web app, the reference's Next.js pages rebuilt in Leptos.
//!
//! One crate, built twice by cargo-leptos: with `ssr` it is the server that renders each page's
//! first paint (asking um-api for the data as the viewer), with `hydrate` it is the WebAssembly the
//! browser runs to take that page over. Every page talks to um-api through [`api`], the same
//! `/api/...` routes the reference's pages called.
// Release builds check the whole nested view type of each page; the default limit is too low for
// the larger pages (the player, downloads, the grab dialogs).
#![recursion_limit = "1024"]

pub mod api;
pub mod app;
pub mod auth;
pub mod browser;
pub mod dialog;
pub mod discover;
pub mod grab;
pub mod icons;
pub mod layout;
pub mod media;
pub mod models;
pub mod pages;
pub mod prefs;
pub mod push;
pub mod request;
pub mod season;
pub mod theme;
pub mod ui;

/// The browser's entry point: take over the server-rendered page.
#[cfg(feature = "hydrate")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn hydrate() {
    console_error_panic_hook::set_once();
    leptos::mount::hydrate_body(app::App);
}
