//! The reference's small shared pieces: badge and button styles, the spinner, the modal, and the
//! formatting helpers its pages repeat.

use leptos::prelude::*;

/// `Badge` variants, as class strings.
pub fn badge(variant: &str) -> String {
    let colours = match variant {
        "success" => "bg-green-500/20 text-green-400 light:text-green-700 border-green-500/30",
        "warning" => "bg-yellow-500/20 text-yellow-400 light:text-yellow-800 border-yellow-500/30",
        "error" => "bg-red-500/20 text-red-400 light:text-red-700 border-red-500/30",
        "info" => "bg-blue-500/20 text-blue-400 light:text-blue-700 border-blue-500/30",
        "outline" => "border-border text-foreground",
        _ => "bg-primary/20 text-primary border-primary/30",
    };
    format!(
        "inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium {colours}"
    )
}

/// `buttonVariants({ variant, size })`.
pub fn button(variant: &str, size: &str) -> String {
    let colours = match variant {
        "secondary" => "bg-secondary text-secondary-foreground hover:bg-secondary/80",
        "ghost" => "hover:bg-accent hover:text-accent-foreground",
        "outline" => {
            "border border-border bg-background hover:bg-accent hover:text-accent-foreground"
        }
        "destructive" => "bg-destructive text-destructive-foreground hover:bg-destructive/90",
        "link" => "text-primary underline-offset-4 hover:underline",
        _ => "bg-primary text-primary-foreground hover:bg-primary/90",
    };
    let size = match size {
        "sm" => "h-8 px-3 text-xs rounded-md",
        "lg" => "h-11 px-8 text-base rounded-md",
        "icon" => "h-10 w-10 rounded-md",
        _ => "h-10 px-4 py-2 text-sm rounded-md",
    };
    format!(
        "inline-flex items-center justify-center gap-2 whitespace-nowrap font-medium transition-colors \
         focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring \
         disabled:pointer-events-none disabled:opacity-50 {colours} {size}"
    )
}

/// The input style the reference's forms share.
pub const INPUT: &str =
    "w-full rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground \
     placeholder-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary";

/// The card style the reference's pages share.
pub const CARD: &str = "rounded-xl border border-border bg-card p-5";

#[component]
pub fn Spinner(
    #[prop(optional)] size: &'static str,
    #[prop(optional)] class: &'static str,
) -> impl IntoView {
    let size = match size {
        "sm" => "h-4 w-4",
        "lg" => "h-10 w-10",
        _ => "h-6 w-6",
    };
    view! {
        <div
            class=format!("animate-spin rounded-full border-2 border-current border-t-transparent {size} {class}")
            role="status"
            aria-label="Loading"
        ></div>
    }
}

/// The centred spinner a page shows while its data loads.
#[component]
pub fn Loading() -> impl IntoView {
    view! {
        <div class="flex items-center justify-center py-20 text-muted-foreground">
            <Spinner size="lg" />
        </div>
    }
}

/// A red notice, the reference's inline error box.
#[component]
pub fn ErrorNote(#[prop(into)] message: String) -> impl IntoView {
    view! {
        <p class="rounded-md bg-red-400/10 px-3 py-2 text-sm text-red-400 light:text-red-700">{message}</p>
    }
}

/// "Could not load titles: TMDB is not configured": what failed, and the reason when the server
/// gave one. A request that never got an answer has only the transport's own wording, left out.
pub fn load_failed(what: &str, err: &crate::api::ApiError) -> String {
    if err.status == 0 || err.message.is_empty() {
        format!("Could not load {what}.")
    } else {
        format!("Could not load {what}: {}", err.message)
    }
}

/// "Could not approve the request: not found": the same for something that was asked for.
pub fn action_failed(what: &str, err: &crate::api::ApiError) -> String {
    if err.status == 0 || err.message.is_empty() {
        format!("Could not {what}.")
    } else {
        format!("Could not {what}: {}", err.message)
    }
}

/// A list or page that failed to load, with a way to ask again.
#[component]
pub fn LoadError(#[prop(into)] message: String, on_retry: Callback<()>) -> impl IntoView {
    view! {
        <div class="flex h-40 flex-col items-center justify-center gap-3" role="alert">
            <ErrorNote message=message />
            <button on:click=move |_| on_retry.run(()) class=button("secondary", "sm")>"Try again"</button>
        </div>
    }
}

/// Data a page asks for in the browser only: nothing in the server's page, then the answer.
///
/// Not Leptos's own `LocalResource`. Read inside a gate (`SignedIn`, `AdminOnly`), that one tells
/// the browser the gate's placeholder is still on the page; when the viewer was known before the
/// first render there is no placeholder, and the whole page died on start-up.
pub struct Fetched<T: Send + Sync + 'static> {
    answer: RwSignal<Option<Result<T, crate::api::ApiError>>>,
    asked: RwSignal<u32>,
}

impl<T: Send + Sync + 'static> Clone for Fetched<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Send + Sync + 'static> Copy for Fetched<T> {}

impl<T: Clone + Send + Sync + 'static> Fetched<T> {
    /// The latest answer, once there is one.
    pub fn get(&self) -> Option<Result<T, crate::api::ApiError>> {
        self.answer.get()
    }

    pub fn refetch(&self) {
        self.asked.update(|n| *n += 1);
    }
}

/// Load `path` in the browser, and again whenever a signal it reads changes.
pub fn fetch_in_browser<T>(path: impl Fn() -> String + 'static) -> Fetched<T>
where
    T: serde::de::DeserializeOwned + Send + Sync + 'static,
{
    let answer = RwSignal::new(None);
    let asked = RwSignal::new(0u32);
    let newest = StoredValue::new(0u32);
    Effect::new(move |_| {
        asked.track();
        let path = path();
        newest.update_value(|n| *n += 1);
        let mine = newest.get_value();
        leptos::task::spawn_local(async move {
            let got = crate::api::get::<T>(path).await;
            // The page was left, or something newer was asked for meanwhile.
            if newest.try_get_value() == Some(mine) {
                answer.set(Some(got));
            }
        });
    });
    Fetched { answer, asked }
}

/// The page numbers a pager shows: the first, the last, and two either side of the current one.
fn page_window(current: i64, total: i64) -> Vec<i64> {
    (1..=total)
        .filter(|p| *p == 1 || *p == total || (*p >= current - 2 && *p <= current + 2))
        .collect()
}

/// What stands in an empty table: nothing there, or nothing known because the load failed.
pub fn empty_text(failed: bool, none: &'static str) -> &'static str {
    if failed {
        "Could not be loaded."
    } else {
        none
    }
}

/// A heading with its count, or without one when the list could not be loaded.
pub fn counted(name: &str, failed: bool, count: usize) -> String {
    if failed {
        name.to_owned()
    } else {
        format!("{name} ({count})")
    }
}

/// Tells the second half of a double click from a click. Where a click takes a row away without
/// asking, the next row moves under the pointer and the second half would take that one too.
#[derive(Clone, Copy)]
pub struct DoubleClick(StoredValue<i64>);

impl DoubleClick {
    pub fn new() -> Self {
        Self(StoredValue::new(0))
    }

    /// Whether this click belongs to the last one. If not, it becomes the last one.
    pub fn is_second(&self) -> bool {
        self.second_at(now_ms())
    }

    fn second_at(&self, now: i64) -> bool {
        let second = now - self.0.get_value() < 600;
        if !second {
            self.0.set_value(now);
        }
        second
    }
}

impl Default for DoubleClick {
    fn default() -> Self {
        Self::new()
    }
}

/// Numbered page buttons; nothing for a single page.
#[component]
pub fn Pager(pages: i64, page: RwSignal<i64>) -> impl IntoView {
    move || {
        let current = page.get();
        let shown = page_window(current, pages);
        (pages > 1).then(|| view! {
            <nav class="flex flex-wrap justify-center gap-1" aria-label="Pagination">
                {shown.iter().enumerate().map(|(i, p)| {
                    let p = *p;
                    let gap = i > 0 && p - shown[i - 1] > 1;
                    view! {
                        {gap.then(|| view! { <span class="px-1 py-1 text-sm text-muted-foreground">"…"</span> })}
                        <button on:click=move |_| page.set(p) class=if p == current { "rounded px-3 py-1 text-sm bg-primary text-primary-foreground" } else { "rounded px-3 py-1 text-sm bg-muted text-foreground hover:bg-muted/80" }>{p}</button>
                    }
                }).collect_view()}
            </nav>
        })
    }
}

/// A modal over the page. Clicking the backdrop or the close button calls `on_close`.
#[component]
pub fn Modal(
    #[prop(into)] open: Signal<bool>,
    on_close: Callback<()>,
    #[prop(optional, into)] title: String,
    #[prop(optional)] class: &'static str,
    children: ChildrenFn,
) -> impl IntoView {
    let children = StoredValue::new(children);
    let title = StoredValue::new(title);
    view! {
        <Show when=move || open.get()>
            <div
                class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
                on:click=move |_| on_close.run(())
            >
                <div
                    class=format!("w-full max-w-md rounded-xl border border-border bg-card text-foreground shadow-2xl {class}")
                    on:click=|ev| ev.stop_propagation()
                    role="dialog"
                    aria-modal="true"
                >
                    <div class="flex items-center justify-between border-b border-border px-6 py-4">
                        <h2 class="text-lg font-semibold">{title.get_value()}</h2>
                        <button
                            on:click=move |_| on_close.run(())
                            aria-label="Close"
                            class="ml-auto rounded p-1 hover:bg-accent"
                        >
                            {crate::icons::x("h-4 w-4")}
                        </button>
                    </div>
                    <div class="max-h-[75vh] overflow-y-auto p-6">{children.with_value(|c| c())}</div>
                </div>
            </div>
        </Show>
    }
}

/// `1.4 GB`, the reference's `formatBytes`.
pub fn bytes(n: f64) -> String {
    if !n.is_finite() || n <= 0.0 {
        return "0 B".to_owned();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    // `parseFloat(x.toFixed(1))`: one decimal, and none when it is zero ("1 KB", "1.5 KB").
    let text = format!("{value:.1}");
    format!(
        "{} {}",
        text.strip_suffix(".0").unwrap_or(&text),
        units[unit]
    )
}

/// `1h 23m` from 100-ns ticks, the reference's `formatRuntime`.
pub fn runtime(ticks: i64) -> String {
    let minutes = ticks / 600_000_000;
    let (h, m) = (minutes / 60, minutes % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// `3:07` or `1:02:03` from seconds.
pub fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as i64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// "5 minutes ago" from a millisecond timestamp, against `now_ms`.
pub fn ago(then_ms: i64, now_ms: i64) -> String {
    let secs = (now_ms - then_ms).max(0) / 1000;
    let (n, unit) = match secs {
        0..60 => return "just now".to_owned(),
        60..3600 => (secs / 60, "minute"),
        3600..86_400 => (secs / 3600, "hour"),
        86_400..2_592_000 => (secs / 86_400, "day"),
        2_592_000..31_536_000 => (secs / 2_592_000, "month"),
        _ => (secs / 31_536_000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// A date as `Nov 28, 2026` from a millisecond timestamp (UTC).
pub fn date(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    // Civil-from-days (Howard Hinnant), so no date crate is needed in the wasm build.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(m - 1) as usize];
    format!("{month} {d}, {y}")
}

/// Now, in milliseconds. On the server, the system clock; in the browser, `Date.now()`.
pub fn now_ms() -> i64 {
    #[cfg(feature = "hydrate")]
    {
        js_sys::Date::now() as i64
    }
    #[cfg(not(feature = "hydrate"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

/// A TMDB image URL at a size (`w342`, `w780`, `original`), or `None` for no path.
pub fn tmdb_image(path: Option<&str>, size: &str) -> Option<String> {
    let path = path.filter(|p| !p.is_empty())?;
    if path.starts_with("http") {
        return Some(path.to_owned());
    }
    Some(format!("https://image.tmdb.org/t/p/{size}{path}"))
}

/// Percent-encode a query value.
pub fn enc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A date as `November 28, 2026`, the reference's `formatDate`.
pub fn date_long(ms: i64) -> String {
    let short = date(ms);
    let (month, rest) = short.split_once(' ').unwrap_or((&short, ""));
    let full = match month {
        "Jan" => "January",
        "Feb" => "February",
        "Mar" => "March",
        "Apr" => "April",
        "May" => "May",
        "Jun" => "June",
        "Jul" => "July",
        "Aug" => "August",
        "Sep" => "September",
        "Oct" => "October",
        "Nov" => "November",
        _ => "December",
    };
    format!("{full} {rest}")
}

/// A timestamp as the browser's own locale writes it (`toLocaleString`), for pages that load
/// their rows in the browser. On the server (never shown for those pages) a UTC fallback.
pub fn local_date_time(ms: i64) -> String {
    #[cfg(feature = "hydrate")]
    {
        let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
        String::from(d.to_locale_string("en-US", &wasm_bindgen::JsValue::UNDEFINED))
    }
    #[cfg(not(feature = "hydrate"))]
    {
        let mins = ms.div_euclid(60_000);
        format!(
            "{} {:02}:{:02}",
            date(ms),
            mins.div_euclid(60).rem_euclid(24),
            mins.rem_euclid(60)
        )
    }
}

/// The date half of [`local_date_time`] (`toLocaleDateString`).
pub fn local_date(ms: i64) -> String {
    #[cfg(feature = "hydrate")]
    {
        let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
        String::from(d.to_locale_date_string("en-US", &wasm_bindgen::JsValue::UNDEFINED))
    }
    #[cfg(not(feature = "hydrate"))]
    {
        date(ms)
    }
}

/// The time half, hours and minutes (`toLocaleTimeString([], {hour, minute})`).
pub fn local_time(ms: i64, seconds: bool) -> String {
    #[cfg(feature = "hydrate")]
    {
        let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
        let opts = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&opts, &"hour".into(), &"2-digit".into());
        let _ = js_sys::Reflect::set(&opts, &"minute".into(), &"2-digit".into());
        if seconds {
            let _ = js_sys::Reflect::set(&opts, &"second".into(), &"2-digit".into());
        }
        String::from(d.to_locale_time_string_with_options("en-US", &opts))
    }
    #[cfg(not(feature = "hydrate"))]
    {
        let secs = ms.div_euclid(1000);
        if seconds {
            format!(
                "{:02}:{:02}:{:02}",
                secs.div_euclid(3600).rem_euclid(24),
                secs.div_euclid(60).rem_euclid(60),
                secs.rem_euclid(60)
            )
        } else {
            format!(
                "{:02}:{:02}",
                secs.div_euclid(3600).rem_euclid(24),
                secs.div_euclid(60).rem_euclid(60)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_double_click_counts_once() {
        let _owner = Owner::new_root(None);
        let clicks = DoubleClick::new();
        assert!(!clicks.second_at(10_000));
        assert!(clicks.second_at(10_150));
        assert!(!clicks.second_at(10_700), "a later click is its own");
    }

    #[test]
    fn a_failed_table_is_not_called_empty() {
        assert_eq!(empty_text(false, "None yet."), "None yet.");
        assert_ne!(empty_text(true, "None yet."), "None yet.");
        assert_eq!(counted("Blocklist", false, 0), "Blocklist (0)");
        assert_eq!(counted("Blocklist", true, 0), "Blocklist");
    }

    #[test]
    fn formatting_matches_the_reference() {
        assert_eq!(bytes(1536.0), "1.5 KB");
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(runtime(83 * 600_000_000), "1h 23m");
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(date(1_795_824_000_000), "Nov 28, 2026");
        assert_eq!(ago(0, 7_200_000), "2 hours ago");
        assert_eq!(enc("a b&c"), "a%20b%26c");
    }

    #[test]
    fn a_pager_reaches_every_page() {
        assert_eq!(page_window(1, 3), [1, 2, 3]);
        assert_eq!(page_window(1, 40), [1, 2, 3, 40]);
        assert_eq!(page_window(20, 40), [1, 18, 19, 20, 21, 22, 40]);
        // From any page the next one is always on offer.
        for p in 1..40 {
            assert!(page_window(p, 40).contains(&(p + 1)));
        }
    }

    #[test]
    fn a_failed_action_says_why_when_the_server_did() {
        let err = |status, message: &str| crate::api::ApiError {
            status,
            message: message.to_owned(),
        };
        assert_eq!(
            action_failed("delete it", &err(500, "database is locked")),
            "Could not delete it: database is locked"
        );
        assert_eq!(
            action_failed("delete it", &err(0, "NetworkError")),
            "Could not delete it."
        );
    }
}
