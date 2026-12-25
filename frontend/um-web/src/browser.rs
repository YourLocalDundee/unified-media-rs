//! The few browser things pages need: local storage and the document's theme attribute.
//!
//! Every function is a no-op on the server, where there is no browser, so a page can call them
//! from an effect without a `cfg` of its own.

/// A value saved in `localStorage`, or `None` (always `None` on the server).
pub fn load(key: &str) -> Option<String> {
    #[cfg(feature = "hydrate")]
    {
        web_sys::window()?
            .local_storage()
            .ok()??
            .get_item(key)
            .ok()?
    }
    #[cfg(not(feature = "hydrate"))]
    {
        let _ = key;
        None
    }
}

/// Save a value in `localStorage`. Silently does nothing where storage is unavailable.
pub fn save(key: &str, value: &str) {
    #[cfg(feature = "hydrate")]
    if let Some(Ok(Some(storage))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = storage.set_item(key, value);
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = (key, value);
}

/// Set `data-theme` on `<html>`, which is what every theme's colours key off.
pub fn set_theme(theme: &str, light: bool) {
    #[cfg(feature = "hydrate")]
    if let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    {
        let _ = root.set_attribute("data-theme", theme);
        let _ = root.toggle_attribute_with_force("data-light", light);
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = (theme, light);
}

/// Go to a URL with a full page load (used after sign-in and sign-out, so every page's data is
/// fetched again as the new viewer).
pub fn reload_to(url: &str) {
    #[cfg(feature = "hydrate")]
    if let Some(window) = web_sys::window() {
        let _ = window.location().set_href(url);
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = url;
}

/// The browser's confirm box, as the reference's pages use before a destructive action. `false`
/// on the server.
pub fn confirm(message: &str) -> bool {
    #[cfg(feature = "hydrate")]
    {
        web_sys::window()
            .and_then(|w| w.confirm_with_message(message).ok())
            .unwrap_or(false)
    }
    #[cfg(not(feature = "hydrate"))]
    {
        let _ = message;
        false
    }
}

/// Run `f` after `ms` milliseconds, in the browser; never on the server.
pub fn after(ms: u32, f: impl FnOnce() + 'static) {
    #[cfg(feature = "hydrate")]
    leptos::prelude::set_timeout(f, std::time::Duration::from_millis(u64::from(ms)));
    #[cfg(not(feature = "hydrate"))]
    let _ = (ms, f);
}

/// The browse page's sort-direction button: flip the form's hidden `dir` and submit the form, as
/// the reference's `SortDirButton` did.
pub fn flip_dir_and_submit(ev: &leptos::ev::MouseEvent) {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::JsCast;
        let Some(form) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|b| b.closest("form").ok().flatten())
        else {
            return;
        };
        if let Some(input) = form
            .query_selector("input[name=dir]")
            .ok()
            .flatten()
            .and_then(|i| i.dyn_into::<web_sys::HtmlInputElement>().ok())
        {
            input.set_value(if input.value() == "desc" {
                "asc"
            } else {
                "desc"
            });
        }
        if let Ok(form) = form.dyn_into::<web_sys::HtmlFormElement>() {
            let _ = form.request_submit();
        }
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = ev;
}

/// Wait in the browser; returns at once on the server, where nothing polls.
pub async fn sleep(ms: u32) {
    #[cfg(feature = "hydrate")]
    {
        let (tx, rx) = futures_channel::oneshot::channel::<()>();
        after(ms, move || {
            let _ = tx.send(());
        });
        let _ = rx.await;
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = ms;
}

/// Remove a `localStorage` entry.
pub fn remove(key: &str) {
    #[cfg(feature = "hydrate")]
    if let Some(Ok(Some(storage))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = storage.remove_item(key);
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = key;
}

/// Reload the page.
pub fn reload() {
    #[cfg(feature = "hydrate")]
    if let Some(window) = web_sys::window() {
        let _ = window.location().reload();
    }
}

/// Copy text to the clipboard; `false` when the browser refused (or on the server).
pub async fn copy_text(text: &str) -> bool {
    #[cfg(feature = "hydrate")]
    {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let promise = window.navigator().clipboard().write_text(text);
        wasm_bindgen_futures::JsFuture::from(promise).await.is_ok()
    }
    #[cfg(not(feature = "hydrate"))]
    {
        let _ = text;
        false
    }
}
