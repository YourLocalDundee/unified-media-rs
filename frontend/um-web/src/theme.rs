//! Themes: the five built in, and the viewer's own, kept in local storage as the reference keeps
//! them (`unified-theme`, `unified-custom-themes`) so a theme chosen in the old app carries over.

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

use crate::dialog::{close_outside, focus_trap};
use crate::icons;

pub const BUILTIN_THEMES: [(&str, &str, [&str; 3]); 5] = [
    ("dark", "Dark", ["#0f1117", "#1c2128", "#2f81f7"]),
    ("midnight", "Midnight", ["#000000", "#111111", "#6e40c9"]),
    ("light", "Light", ["#ffffff", "#f6f8fa", "#0969da"]),
    ("dim", "Dim", ["#1b1f23", "#2d333b", "#539bf5"]),
    ("cinema", "Cinema", ["#080808", "#161414", "#e5383b"]),
];

const CUSTOM_KEY: &str = "unified-custom-themes";
const THEME_KEY: &str = "unified-theme";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeColors {
    pub bg: String,
    pub surface: String,
    pub accent: String,
    pub text_primary: String,
    pub text_secondary: String,
    pub border: String,
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self {
            bg: "#0f1117".into(),
            surface: "#1c2128".into(),
            accent: "#2f81f7".into(),
            text_primary: "#e6edf3".into(),
            text_secondary: "#8b949e".into(),
            border: "#30363d".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomTheme {
    pub id: String,
    pub name: String,
    pub colors: ThemeColors,
}

fn is_hex(value: &str) -> bool {
    value.len() >= 4
        && value.len() <= 9
        && value.starts_with('#')
        && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

impl ThemeColors {
    /// Every colour a hex value, else its default, so a stored theme cannot inject CSS.
    pub fn sanitized(&self) -> Self {
        let d = Self::default();
        let pick = |v: &String, f: String| if is_hex(v) { v.clone() } else { f };
        Self {
            bg: pick(&self.bg, d.bg),
            surface: pick(&self.surface, d.surface),
            accent: pick(&self.accent, d.accent),
            text_primary: pick(&self.text_primary, d.text_primary),
            text_secondary: pick(&self.text_secondary, d.text_secondary),
            border: pick(&self.border, d.border),
        }
    }
}

fn rgb(hex: &str) -> (f64, f64, f64) {
    let at = |i: usize| {
        f64::from(u8::from_str_radix(hex.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0))
    };
    (at(1), at(3), at(5))
}

fn hsl(hex: &str) -> String {
    let (r, g, b) = rgb(hex);
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let (mut h, mut s) = (0.0, 0.0);
    if max != min {
        let d = max - min;
        s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        h = if max == r {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        } / 6.0;
    }
    format!(
        "{} {}% {}%",
        (h * 360.0).round(),
        (s * 100.0).round(),
        (l * 100.0).round()
    )
}

fn lighten(hex: &str, amount: f64) -> String {
    let (r, g, b) = rgb(hex);
    let mix = |c: f64| (c + (255.0 - c) * amount).round() as u8;
    format!("#{:02x}{:02x}{:02x}", mix(r), mix(g), mix(b))
}

pub fn slugify(name: &str) -> String {
    name.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        .collect()
}

/// The CSS block that defines a custom theme, the reference's `buildCustomThemeCSS`.
pub fn custom_css(slug: &str, colors: &ThemeColors) -> String {
    let c = colors.sanitized();
    format!(
        "[data-theme=\"{slug}\"] {{ --theme-bg: {bg}; --theme-bg2: {surface}; --theme-card: {surface}; \
         --theme-hover: {hover}; --theme-text: {tp}; --theme-text2: {ts}; --theme-muted: {ts}; \
         --theme-accent: {accent}; --theme-accent-h: {accent}; --theme-border: {border}; \
         --background: {h_bg}; --foreground: {h_tp}; --card: {h_s}; --card-foreground: {h_tp}; \
         --primary: {h_a}; --primary-foreground: {h_bg}; --secondary: {h_s}; --secondary-foreground: {h_tp}; \
         --muted: {h_s}; --muted-foreground: {h_ts}; --accent: {h_a}; --accent-foreground: {h_bg}; \
         --destructive: 0 63% 51%; --destructive-foreground: {h_tp}; --border: {h_b}; --ring: {h_a}; }}",
        bg = c.bg,
        surface = c.surface,
        hover = lighten(&c.surface, 0.1),
        tp = c.text_primary,
        ts = c.text_secondary,
        accent = c.accent,
        border = c.border,
        h_bg = hsl(&c.bg),
        h_tp = hsl(&c.text_primary),
        h_s = hsl(&c.surface),
        h_ts = hsl(&c.text_secondary),
        h_a = hsl(&c.accent),
        h_b = hsl(&c.border),
    )
}

pub fn load_custom() -> Vec<CustomTheme> {
    crate::browser::load(CUSTOM_KEY)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_custom(themes: &[CustomTheme]) {
    if let Ok(raw) = serde_json::to_string(themes) {
        crate::browser::save(CUSTOM_KEY, &raw);
    }
}

/// Put (or replace) a custom theme's `<style>` in the head.
pub fn inject(slug: &str, css: &str) {
    #[cfg(feature = "hydrate")]
    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        let id = format!("custom-theme-{slug}");
        if let Some(old) = doc.get_element_by_id(&id) {
            old.remove();
        }
        if let (Ok(style), Some(head)) = (doc.create_element("style"), doc.head()) {
            style.set_id(&id);
            style.set_text_content(Some(css));
            let _ = head.append_child(&style);
        }
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = (slug, css);
}

pub fn remove_style(slug: &str) {
    #[cfg(feature = "hydrate")]
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(&format!("custom-theme-{slug}")))
    {
        el.remove();
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = slug;
}

/// Whether a background is light enough to need dark text on it.
fn is_light(hex: &str) -> bool {
    let (r, g, b) = rgb(hex);
    0.299 * r + 0.587 * g + 0.114 * b > 140.0
}

pub fn apply(id: &str) {
    let light = id == "light"
        || load_custom()
            .iter()
            .any(|t| t.id == id && is_light(&t.colors.sanitized().bg));
    crate::browser::set_theme(id, light);
    crate::browser::save(THEME_KEY, id);
}

/// The stored theme, else light or dark by the system preference.
pub fn initial() -> String {
    if let Some(stored) = crate::browser::load(THEME_KEY) {
        return stored;
    }
    #[cfg(feature = "hydrate")]
    if let Some(Ok(Some(query))) =
        web_sys::window().map(|w| w.match_media("(prefers-color-scheme: light)"))
    {
        if query.matches() {
            return "light".into();
        }
    }
    "dark".into()
}

fn swatch(colour: String) -> impl IntoView {
    view! {
        <span
            class="inline-block h-3 w-3 rounded-full border border-white/10"
            style=format!("background-color: {colour}")
        ></span>
    }
}

/// The palette button in the header.
#[component]
pub fn ThemeToggle() -> impl IntoView {
    let open = RwSignal::new(false);
    let active = RwSignal::new("dark".to_owned());
    let custom = RwSignal::new(Vec::<CustomTheme>::new());
    let creating = RwSignal::new(false);
    let clicks = crate::ui::DoubleClick::new();
    Effect::new(move |_| {
        let saved = load_custom();
        for theme in &saved {
            inject(&theme.id, &custom_css(&theme.id, &theme.colors));
        }
        let start = initial();
        apply(&start);
        custom.set(saved);
        active.set(start);
    });
    let select = move |id: String| {
        apply(&id);
        active.set(id);
        open.set(false);
    };
    view! {
        <div class="relative" use:close_outside=Callback::new(move |()| open.set(false))>
            <button
                on:click=move |_| open.update(|o| *o = !*o)
                class="rounded-md p-2 hover:bg-accent text-muted-foreground hover:text-foreground transition-colors"
                aria-label="Change theme"
                title="Change theme"
            >
                {icons::palette("h-5 w-5")}
            </button>
            <Show when=move || open.get()>
                <div class="absolute right-0 top-10 z-50 w-52 rounded-lg border border-border bg-card shadow-xl py-1">
                    {BUILTIN_THEMES
                        .iter()
                        .map(|(id, label, colours)| {
                            let id = *id;
                            view! {
                                <button
                                    on:click=move |_| select(id.to_owned())
                                    class="w-full flex items-center gap-3 px-3 py-2 text-sm hover:bg-accent text-left transition-colors"
                                >
                                    <span class="flex gap-0.5 flex-shrink-0">
                                        {colours.iter().map(|c| swatch((*c).to_owned())).collect_view()}
                                    </span>
                                    <span class="flex-1">{*label}</span>
                                    <Show when=move || active.get() == id>
                                        <span class="text-primary text-xs">"✓"</span>
                                    </Show>
                                </button>
                            }
                        })
                        .collect_view()}
                    <Show when=move || !custom.get().is_empty()>
                        <div class="my-1 border-t border-border"></div>
                    </Show>
                    <For each=move || custom.get() key=|t| t.id.clone() let:theme>
                        {
                            let id = theme.id.clone();
                            let id_select = id.clone();
                            let id_active = id.clone();
                            let name = theme.name.clone();
                            let c = theme.colors.clone();
                            view! {
                                <div class="flex items-center group">
                                    <button
                                        on:click=move |_| select(id_select.clone())
                                        class="flex-1 flex items-center gap-3 px-3 py-2 text-sm hover:bg-accent text-left transition-colors"
                                    >
                                        <span class="flex gap-0.5 flex-shrink-0">
                                            {swatch(c.bg.clone())} {swatch(c.surface.clone())} {swatch(c.accent.clone())}
                                        </span>
                                        <span class="flex-1">{name.clone()}</span>
                                        <Show when=move || active.get() == id_active>
                                            <span class="text-primary text-xs">"✓"</span>
                                        </Show>
                                    </button>
                                    <button
                                        on:click=move |ev| {
                                            ev.stop_propagation();
                                            if clicks.is_second() {
                                                return;
                                            }
                                            remove_style(&id);
                                            custom.update(|list| list.retain(|t| t.id != id));
                                            save_custom(&custom.get_untracked());
                                            if active.get_untracked() == id {
                                                apply("dark");
                                                active.set("dark".into());
                                            }
                                        }
                                        class="pr-3 text-muted-foreground hover:text-destructive opacity-0 group-hover:opacity-100 transition-opacity"
                                        aria-label=format!("Delete {name} theme")
                                        title="Delete theme"
                                    >
                                        {icons::x("h-3.5 w-3.5")}
                                    </button>
                                </div>
                            }
                        }
                    </For>
                    <div class="my-1 border-t border-border"></div>
                    <button
                        on:click=move |_| {
                            open.set(false);
                            creating.set(true);
                        }
                        class="w-full flex items-center gap-3 px-3 py-2 text-sm hover:bg-accent text-muted-foreground hover:text-foreground text-left transition-colors"
                    >
                        <span class="inline-flex h-9 w-9 items-center justify-center rounded-full border border-dashed border-border">
                            {icons::plus("h-3.5 w-3.5")}
                        </span>
                        <span class="flex-1">"Create theme"</span>
                    </button>
                </div>
            </Show>
            <Show when=move || creating.get()>
                <CreateTheme
                    on_close=Callback::new(move |_| creating.set(false))
                    on_save=Callback::new(move |theme: CustomTheme| {
                        let id = theme.id.clone();
                        custom.update(|list| {
                            list.retain(|t| t.id != theme.id);
                            list.push(theme);
                        });
                        save_custom(&custom.get_untracked());
                        active.set(id);
                    })
                />
            </Show>
        </div>
    }
}

/// The reference's `CreateThemeModal`: name, six colours, a live preview.
#[component]
pub fn CreateTheme(on_close: Callback<()>, on_save: Callback<CustomTheme>) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let colors = RwSignal::new(ThemeColors::default());
    type Field = (&'static str, fn(&mut ThemeColors) -> &mut String);
    let fields: [Field; 6] = [
        ("Background", |c| &mut c.bg),
        ("Surface (card)", |c| &mut c.surface),
        ("Accent", |c| &mut c.accent),
        ("Text primary", |c| &mut c.text_primary),
        ("Text secondary", |c| &mut c.text_secondary),
        ("Border", |c| &mut c.border),
    ];
    let save = move |_| {
        let trimmed = name.get_untracked().trim().to_owned();
        let slug = slugify(&trimmed);
        if slug.is_empty() {
            return;
        }
        let theme = CustomTheme {
            id: slug.clone(),
            name: trimmed,
            colors: colors.get_untracked(),
        };
        inject(&slug, &custom_css(&slug, &theme.colors));
        // Saved first: applying it looks up its colours.
        on_save.run(theme);
        apply(&slug);
        on_close.run(());
    };
    view! {
        <div class="fixed inset-0 z-[100] flex items-center justify-center bg-black/60">
            <div role="dialog" aria-modal="true" aria-labelledby="create-theme-title" use:focus_trap=on_close class="bg-card border border-border rounded-xl p-6 w-full max-w-md shadow-2xl">
                <div class="flex items-center justify-between mb-4">
                    <h2 id="create-theme-title" class="text-base font-semibold text-foreground">"Create theme"</h2>
                    <button on:click=move |_| on_close.run(()) class="rounded-md p-1 text-muted-foreground hover:text-foreground hover:bg-accent transition-colors" aria-label="Close">
                        {icons::x("h-4 w-4")}
                    </button>
                </div>
                <div class="mb-4">
                    <label class="block text-xs text-muted-foreground mb-1">"Theme name"</label>
                    <input
                        type="text"
                        bind:value=name
                        placeholder="My Theme"
                        class="w-full rounded-md border border-border bg-background px-3 py-1.5 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-1 focus:ring-ring"
                    />
                </div>
                <div class="grid grid-cols-2 gap-x-4 gap-y-3 mb-4">
                    {fields
                        .into_iter()
                        .map(|(label, field)| {
                            view! {
                                <div class="flex items-center gap-2">
                                    <input
                                        type="color"
                                        prop:value=move || colors.with(|c| { let mut c = c.clone(); field(&mut c).clone() })
                                        on:input=move |ev| { let v = event_target_value(&ev); colors.update(|c| *field(c) = v) }
                                        class="h-7 w-7 cursor-pointer rounded border border-border bg-transparent"
                                        title=label
                                    />
                                    <span class="text-xs text-muted-foreground">{label}</span>
                                </div>
                            }
                        })
                        .collect_view()}
                </div>
                {move || {
                    let c = colors.get();
                    view! {
                        <div class="mb-5 rounded-lg border overflow-hidden" style=format!("border-color: {}", c.border)>
                            <div class="p-3" style=format!("background-color: {}", c.surface)>
                                <p class="text-xs font-semibold mb-0.5" style=format!("color: {}", c.text_primary)>"Preview Card"</p>
                                <p class="text-xs mb-2" style=format!("color: {}", c.text_secondary)>"Secondary text"</p>
                                <span class="inline-block px-3 py-1 rounded text-xs font-medium" style=format!("background-color: {}; color: {}", c.accent, c.bg)>"Button"</span>
                            </div>
                            <div class="px-3 py-2 text-xs" style=format!("background-color: {}; color: {}; border-top: 1px solid {}", c.bg, c.text_secondary, c.border)>
                                "Background surface"
                            </div>
                        </div>
                    }
                }}
                <div class="flex justify-end gap-2">
                    <button on:click=move |_| on_close.run(()) class="px-3 py-1.5 rounded-md text-sm text-muted-foreground hover:text-foreground hover:bg-accent transition-colors">"Cancel"</button>
                    <button
                        on:click=save
                        disabled=move || slugify(name.get().trim()).is_empty()
                        class="px-3 py-1.5 rounded-md text-sm bg-primary text-primary-foreground hover:opacity-90 transition-opacity disabled:opacity-40 disabled:cursor-not-allowed"
                    >
                        "Save theme"
                    </button>
                </div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_theme_with_a_light_background_counts_as_light() {
        for (id, _, colours) in BUILTIN_THEMES {
            assert_eq!(is_light(colours[0]), id == "light", "{id}");
        }
        assert!(is_light("#f5e9d0"));
    }

    /// `.dark` is always on `<html>`, so `dark:` has to ask the theme.
    #[test]
    fn dark_styles_do_not_apply_in_a_light_theme() {
        let css = include_str!("../style/main.css");
        let dark = css
            .lines()
            .find(|l| l.starts_with("@custom-variant dark"))
            .expect("the dark variant");
        assert!(dark.contains(r#":not([data-theme="light"], [data-light])"#));
    }

    #[test]
    fn colours_convert_as_the_reference_does() {
        assert_eq!(hsl("#2f81f7"), "215 93% 58%");
        assert_eq!(lighten("#000000", 0.1), "#1a1a1a");
        assert_eq!(slugify("My  Theme!"), "my-theme");
        let bad = ThemeColors {
            bg: "red;}body{".into(),
            ..ThemeColors::default()
        };
        assert_eq!(bad.sanitized().bg, "#0f1117");
    }
}
