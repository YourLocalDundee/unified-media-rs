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
pub fn set_theme(theme: &str) {
    #[cfg(feature = "hydrate")]
    if let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    {
        let _ = root.set_attribute("data-theme", theme);
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = theme;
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
