//! What every dialog and pop-up menu does besides being drawn: the reference's `useFocusTrap` and
//! the click-outside listeners its menus had. Used as `use:focus_trap` and `use:close_outside`.

use leptos::prelude::*;
use leptos::tachys::renderer::types::Element;

/// Where Tab goes when it must not follow the browser's own order: `Some(index)` among the
/// dialog's `count` focusable elements, `None` to let the browser move. `at` is the focused one's
/// index; `stray` is when focus is on the dialog itself or outside it.
#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
fn tab_target(at: Option<usize>, stray: bool, count: usize, back: bool) -> Option<usize> {
    let last = count.checked_sub(1)?;
    let (edge, wrapped) = if back { (0, last) } else { (last, 0) };
    (stray || at == Some(edge)).then_some(wrapped)
}

/// On a dialog's own element: focus moves into it when it opens, Tab stays inside, Escape calls
/// `on_close`, and focus returns to whatever opened it once it is gone.
pub fn focus_trap(el: Element, on_close: Callback<()>) {
    #[cfg(feature = "hydrate")]
    {
        use send_wrapper::SendWrapper;
        use wasm_bindgen::JsCast;

        let opener = document()
            .active_element()
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
        let dialog = SendWrapper::new(el.clone());
        // An effect runs once the dialog is on the page; before that nothing in it can take focus.
        Effect::new(move |_| {
            if dialog.contains(document().active_element().as_deref()) {
                return;
            }
            let wanted = dialog
                .query_selector("[autofocus]")
                .ok()
                .flatten()
                .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
            if let Some(target) = wanted.or_else(|| focusable(&dialog).into_iter().next()) {
                let _ = target.focus();
            }
        });
        listen("keydown", move |ev| {
            let Some(ev) = ev.dyn_ref::<web_sys::KeyboardEvent>() else {
                return;
            };
            if ev.key() == "Escape" {
                ev.prevent_default();
                on_close.run(());
                return;
            }
            if ev.key() != "Tab" {
                return;
            }
            let list = focusable(&el);
            let active = document().active_element();
            let at = list
                .iter()
                .position(|e| active.as_ref().is_some_and(|a| e.is_same_node(Some(a))));
            let stray = !el.contains(active.as_deref())
                || active.as_ref().is_some_and(|a| el.is_same_node(Some(a)));
            if list.is_empty() {
                ev.prevent_default();
            } else if let Some(i) = tab_target(at, stray, list.len(), ev.shift_key()) {
                ev.prevent_default();
                let _ = list[i].focus();
            }
        });
        let opener = SendWrapper::new(opener);
        on_cleanup(move || {
            if let Some(opener) = opener.take().filter(|o| o.is_connected()) {
                let _ = opener.focus();
            }
        });
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = (el, on_close);
}

/// On a menu's wrapper (its button included): pressing the mouse anywhere else calls `on_close`.
pub fn close_outside(el: Element, on_close: Callback<()>) {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::JsCast;
        listen("mousedown", move |ev| {
            let target = ev.target().and_then(|t| t.dyn_into::<web_sys::Node>().ok());
            if !el.contains(target.as_ref()) {
                on_close.run(());
            }
        });
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = (el, on_close);
}

/// The elements of a dialog Tab can reach, in order, leaving out hidden ones.
#[cfg(feature = "hydrate")]
fn focusable(el: &Element) -> Vec<web_sys::HtmlElement> {
    use wasm_bindgen::JsCast;
    let Ok(found) = el.query_selector_all(
        "a[href],button:not([disabled]),textarea:not([disabled]),input:not([disabled]),\
         select:not([disabled]),[tabindex]:not([tabindex=\"-1\"])",
    ) else {
        return Vec::new();
    };
    (0..found.length())
        .filter_map(|i| found.get(i)?.dyn_into::<web_sys::HtmlElement>().ok())
        .filter(|e| e.offset_parent().is_some())
        .collect()
}

/// Listen on the document, before the page's own handlers, until the current owner is cleaned up.
#[cfg(feature = "hydrate")]
fn listen(name: &'static str, f: impl FnMut(web_sys::Event) + 'static) {
    use wasm_bindgen::{closure::Closure, JsCast};
    let callback = Closure::<dyn FnMut(web_sys::Event)>::new(f);
    let document = document();
    let _ = document.add_event_listener_with_callback_and_bool(
        name,
        callback.as_ref().unchecked_ref(),
        true,
    );
    let held = send_wrapper::SendWrapper::new((document, callback));
    on_cleanup(move || {
        let (document, callback) = held.take();
        let _ = document.remove_event_listener_with_callback_and_bool(
            name,
            callback.as_ref().unchecked_ref(),
            true,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_wraps_at_the_ends_and_comes_back_in() {
        // In the middle the browser moves focus itself.
        assert_eq!(tab_target(Some(1), false, 3, false), None);
        assert_eq!(tab_target(Some(1), false, 3, true), None);
        assert_eq!(tab_target(Some(2), false, 3, false), Some(0));
        assert_eq!(tab_target(Some(0), false, 3, true), Some(2));
        // Focus on the dialog itself, or outside it.
        assert_eq!(tab_target(None, true, 3, false), Some(0));
        assert_eq!(tab_target(None, true, 3, true), Some(2));
        assert_eq!(tab_target(None, true, 0, false), None);
    }

    /// The dialogs of the pages in this list trap focus and are named, and the ones opened from
    /// inside a card or a transformed box are drawn in `<body>`, where `fixed` means the window.
    #[test]
    fn every_page_dialog_traps_focus_and_is_named() {
        for (file, text, in_body) in [
            ("grab.rs", include_str!("grab.rs"), true),
            ("request.rs", include_str!("request.rs"), true),
            ("season.rs", include_str!("season.rs"), true),
            ("library.rs", include_str!("pages/library.rs"), true),
            ("theme.rs", include_str!("theme.rs"), false),
            ("player.rs", include_str!("pages/player.rs"), false),
            ("downloads.rs", include_str!("pages/downloads.rs"), false),
            (
                "admin_automation.rs",
                include_str!("pages/admin_automation.rs"),
                false,
            ),
            (
                "admin_indexers.rs",
                include_str!("pages/admin_indexers.rs"),
                false,
            ),
            (
                "admin_quality.rs",
                include_str!("pages/admin_quality.rs"),
                false,
            ),
            (
                "admin_users.rs",
                include_str!("pages/admin_users.rs"),
                false,
            ),
        ] {
            let dialogs = text.matches("role=\"dialog\"").count();
            assert!(dialogs > 0, "{file} has no dialog");
            assert_eq!(text.matches("use:focus_trap=").count(), dialogs, "{file}");
            assert_eq!(text.matches("aria-labelledby=").count(), dialogs, "{file}");
            for id in text.split("aria-labelledby=\"").skip(1) {
                let id = id.split('"').next().unwrap_or_default();
                assert!(text.contains(&format!(" id=\"{id}\"")), "{file}: no #{id}");
            }
            if in_body {
                assert_eq!(text.matches("<Portal>").count(), dialogs, "{file}");
                // Outside the shell, so the greys of a light theme have to be asked for.
                assert_eq!(
                    text.matches("class=\"site-pages ").count(),
                    dialogs,
                    "{file}"
                );
            }
        }
    }

    /// The admin gear and the speed limit close when the mouse is pressed elsewhere, and the
    /// speed limit is not inside the part of the downloads header each poll draws again.
    #[test]
    fn pop_up_menus_close_outside_and_stay_open_between_polls() {
        let downloads = include_str!("pages/downloads.rs");
        assert!(include_str!("pages/library.rs").contains("use:close_outside="));
        assert!(include_str!("theme.rs").contains("use:close_outside="));
        // The account menu and the sign-in box.
        let layout = include_str!("layout.rs");
        assert_eq!(layout.matches("use:close_outside=").count(), 2);
        assert!(downloads.contains("use:close_outside="));
        assert!(downloads
            .contains("<Show when=move || transfer.with(Option::is_some)><SpeedLimit /></Show>"));
    }
}
