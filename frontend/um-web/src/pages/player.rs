//! `/watch/{id}` and `/play/{id}` (the same player; `/play` also takes `?party=<code>` and sends a
//! series id to its page): the full-screen video player.
//!
//! The reference rendered the playback description on the server; here the page asks
//! `/api/media/items/{id}/playback` for it, and the player starts once it arrives. HLS goes
//! through hls.js, served from `/vendor/hls.min.js` and loaded the first time it is needed, with
//! the browser's own HLS as the fallback (Safari). Everything that touches the `<video>` element
//! runs in the browser only: [`V`] wraps it so the server build has nothing to call.
//!
//! Deliberate changes from the reference:
//!
//! * With a quality ceiling set in Settings → Playback, the reference started on the *last*
//!   matching rung (360p, since every rung reports bitrate 0) while its comment said "highest
//!   quality within the ceiling". This starts on the first (best).
//! * Switching to the preferred audio track at start-up carried a "seek back to where we were"
//!   (0:00) into the new stream, which then overrode the resume position, so a show whose
//!   preferred language is not the file's default track never resumed. A switch now carries a
//!   position only once something has played.
//! * Leaving the page before playing anything (reload, close) reported 0:00 and wiped the saved
//!   position. Only a session that played reports where it stopped; and one that leaves inside the
//!   app reports the last position the element gave, since the element is gone by then.

use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::{use_navigate, use_params_map, use_query_map};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{api, icons, prefs::use_prefs};

// ---------------------------------------------------------------------------
// The playback description
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Quality {
    pub label: String,
    pub max_height: i64,
    pub max_width: i64,
    pub bitrate: i64,
    pub is_direct: bool,
    pub stream_url: String,
    pub is_hls: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioStream {
    pub index: i64,
    pub rel_index: i64,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub channels: i64,
    pub is_default: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubStream {
    pub index: i64,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub is_default: bool,
    pub forced: bool,
    pub extractable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DownloadedSub {
    pub language: String,
    pub label: String,
    pub index: i64,
    pub forced: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Chapter {
    pub name: String,
    pub start_position_ticks: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Playback {
    pub stream_url: String,
    pub is_hls: bool,
    pub item_id: String,
    pub subtitle_streams: Vec<SubStream>,
    pub audio_streams: Vec<AudioStream>,
    pub default_audio_index: i64,
    pub item_title: String,
    pub series_title: Option<String>,
    pub series_id: Option<String>,
    pub default_subtitle_lang: Option<String>,
    pub season_episode: Option<String>,
    pub resume_position_ticks: i64,
    pub chapters: Vec<Chapter>,
    pub native_width: i64,
    pub native_height: i64,
    pub available_qualities: Vec<Quality>,
    pub downloaded_subtitles: Option<Vec<DownloadedSub>>,
    pub self_user_id: Option<String>,
}

impl Playback {
    /// "Series · S01 E02 · Episode" for an episode, the title otherwise.
    pub fn display_title(&self) -> String {
        match &self.series_title {
            Some(series) => [
                Some(series.as_str()),
                self.season_episode.as_deref(),
                Some(self.item_title.as_str()),
            ]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
            None => self.item_title.clone(),
        }
    }

    fn server_default_audio_rel(&self) -> i64 {
        self.audio_streams
            .iter()
            .find(|a| a.index == self.default_audio_index)
            .map(|a| a.rel_index)
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NextEpisode {
    id: String,
    title: String,
    #[serde(default)]
    season_episode: Option<String>,
}

/// One `<track>` the player offers, embedded first, then downloaded, then added this session.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub src: String,
    pub label: String,
    pub lang: String,
    pub extractable: bool,
    pub downloaded: bool,
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

/// `mm:ss`, or `h:mm:ss` from an hour.
pub fn fmt_time(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 {
        seconds.floor() as i64
    } else {
        0
    };
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// The resume prompt's "You were at": `hh:mm:ss`, without a leading `00:` hour.
fn resume_label(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as i64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h == 0 {
        format!("{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

/// The nearest named ratio within 0.15, else `auto`.
pub fn detect_aspect(w: i64, h: i64) -> &'static str {
    if w <= 0 || h <= 0 {
        return "auto";
    }
    let ar = w as f64 / h as f64;
    let (mut best, mut diff) = ("auto", f64::INFINITY);
    for (ratio, mode) in [
        (16.0 / 9.0, "16:9"),
        (4.0 / 3.0, "4:3"),
        (21.0 / 9.0, "21:9"),
        (2.35, "2.35:1"),
        (1.0, "1:1"),
        (9.0 / 16.0, "9:16"),
    ] {
        let d = (ar - ratio).abs();
        if d < diff {
            diff = d;
            best = mode;
        }
    }
    if diff <= 0.15 {
        best
    } else {
        "auto"
    }
}

#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
fn with_hw_accel(url: &str, hw: &str) -> String {
    if hw != "software" || !url.contains("/api/media/hls/") {
        return url.to_owned();
    }
    format!(
        "{url}{}hw=software",
        if url.contains('?') { '&' } else { '?' }
    )
}

/// The `h<N>` height cap in an HLS URL (`…/a0h720/master.m3u8` → `h720`), kept when the audio
/// track changes.
fn height_cap(url: &str) -> String {
    let Some(end) = url.find("/master.m3u8") else {
        return String::new();
    };
    let seg = &url[..end];
    let seg = &seg[seg.rfind('/').map(|i| i + 1).unwrap_or(0)..];
    match seg
        .strip_prefix('a')
        .and_then(|rest| rest.find('h').map(|i| &rest[i..]))
    {
        Some(cap) if cap.len() > 1 && cap[1..].bytes().all(|b| b.is_ascii_digit()) => {
            cap.to_owned()
        }
        _ => String::new(),
    }
}

// Language matching: the same table and rules as um-media's `codecs` (the web crate shares no
// crate with it), plus the reference player's preference for a default-flagged full track.
const ISO_639_TO_1: [(&str, &str); 31] = [
    ("eng", "en"),
    ("en", "en"),
    ("jpn", "ja"),
    ("jpn_jp", "ja"),
    ("ja", "ja"),
    ("fre", "fr"),
    ("fra", "fr"),
    ("fr", "fr"),
    ("spa", "es"),
    ("es", "es"),
    ("ger", "de"),
    ("deu", "de"),
    ("de", "de"),
    ("chi", "zh"),
    ("zho", "zh"),
    ("zh", "zh"),
    ("por", "pt"),
    ("pt", "pt"),
    ("ita", "it"),
    ("it", "it"),
    ("rus", "ru"),
    ("ru", "ru"),
    ("kor", "ko"),
    ("ko", "ko"),
    ("ara", "ar"),
    ("ar", "ar"),
    ("hin", "hi"),
    ("hi", "hi"),
    ("dut", "nl"),
    ("nld", "nl"),
    ("nl", "nl"),
];

fn normalize_lang(lang: &str) -> String {
    let k = lang.trim().to_ascii_lowercase();
    ISO_639_TO_1
        .iter()
        .find(|(from, _)| *from == k)
        .map(|(_, to)| (*to).to_owned())
        .unwrap_or_else(|| k.chars().take(2).collect())
}

fn language_matches(stream: &str, pref: &str) -> bool {
    !pref.is_empty() && normalize_lang(stream) == normalize_lang(pref)
}

fn preferred_audio_rel(streams: &[AudioStream], pref: &str, fallback: i64) -> i64 {
    if pref.is_empty() {
        return fallback;
    }
    streams
        .iter()
        .find(|a| language_matches(&a.language, pref))
        .map(|a| a.rel_index)
        .unwrap_or(fallback)
}

/// `(language, title, forced, extractable, is_default)` per track, in menu order.
fn preferred_sub_index(tracks: &[(String, String, bool, bool, bool)], pref: &str) -> i64 {
    if pref.is_empty() {
        return -1;
    }
    let matches: Vec<usize> = (0..tracks.len())
        .filter(|&i| tracks[i].3 && language_matches(&tracks[i].0, pref))
        .collect();
    let Some(&first) = matches.first() else {
        return -1;
    };
    let full: Vec<usize> = matches
        .iter()
        .copied()
        .filter(|&i| {
            let t = tracks[i].1.to_ascii_lowercase();
            !tracks[i].2 && !t.contains("sign") && !t.contains("song") && !t.contains("forced")
        })
        .collect();
    full.iter()
        .copied()
        .find(|&i| tracks[i].4)
        .or_else(|| full.first().copied())
        .unwrap_or(first) as i64
}

// ---------------------------------------------------------------------------
// The browser side: the video element, hls.js, fullscreen
// ---------------------------------------------------------------------------

/// The `<video>` element. Every method is a no-op (or a neutral answer) in the server build.
#[derive(Clone, Copy)]
pub struct V(pub NodeRef<leptos::html::Video>);

#[allow(unused_variables)]
impl V {
    #[cfg(feature = "hydrate")]
    pub fn el(&self) -> Option<web_sys::HtmlVideoElement> {
        self.0.get_untracked()
    }
    /// Whether the element is still on the page.
    pub fn present(&self) -> bool {
        #[cfg(feature = "hydrate")]
        return self.el().is_some();
        #[cfg(not(feature = "hydrate"))]
        false
    }
    pub fn time(&self) -> f64 {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            return v.current_time();
        }
        0.0
    }
    pub fn set_time(&self, t: f64) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            v.set_current_time(t);
        }
    }
    pub fn duration(&self) -> f64 {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            let d = v.duration();
            return if d.is_finite() { d } else { 0.0 };
        }
        0.0
    }
    pub fn paused(&self) -> bool {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            return v.paused();
        }
        true
    }
    /// Start playback; `on_fail` runs when the browser refuses (autoplay policy, no source).
    pub fn play(&self, on_fail: impl FnOnce() + 'static) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            match v.play() {
                Ok(p) => leptos::task::spawn_local(async move {
                    if wasm_bindgen_futures::JsFuture::from(p).await.is_err() {
                        on_fail();
                    }
                }),
                Err(_) => on_fail(),
            }
        }
    }
    pub fn pause(&self) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            let _ = v.pause();
        }
    }
    pub fn volume(&self) -> f64 {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            return v.volume();
        }
        1.0
    }
    pub fn set_volume(&self, vol: f64) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            v.set_volume(vol);
        }
    }
    pub fn set_muted(&self, m: bool) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            v.set_muted(m);
        }
    }
    pub fn size(&self) -> (u32, u32) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            return (v.video_width(), v.video_height());
        }
        (0, 0)
    }
    pub fn buffered_end(&self) -> Option<f64> {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            let b = v.buffered();
            if b.length() > 0 {
                return b.end(b.length() - 1).ok();
            }
        }
        None
    }
    pub fn error_code(&self) -> u16 {
        #[cfg(feature = "hydrate")]
        if let Some(e) = self.el().and_then(|v| v.error()) {
            return e.code();
        }
        0
    }
    pub fn set_src(&self, src: &str) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            v.set_src(src);
        }
    }
    pub fn can_play_native_hls(&self) -> bool {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            return !v.can_play_type("application/vnd.apple.mpegurl").is_empty();
        }
        false
    }
    /// Show text track `i` and hide the rest (`-1` hides all).
    pub fn show_track(&self, i: i64) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            let Some(list) = v.text_tracks() else { return };
            for n in 0..list.length() {
                if let Some(t) = list.get(n) {
                    t.set_mode(if n as i64 == i {
                        web_sys::TextTrackMode::Showing
                    } else {
                        web_sys::TextTrackMode::Hidden
                    });
                }
            }
        }
    }
    pub fn rate(&self) -> f64 {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            return v.playback_rate();
        }
        1.0
    }
    pub fn set_rate(&self, r: f64) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            v.set_playback_rate(r);
        }
    }
}

#[cfg(feature = "hydrate")]
pub(crate) mod js {
    use js_sys::{Array, Function, Reflect};
    use wasm_bindgen::{closure::Closure, JsCast, JsValue};

    pub fn get(obj: &JsValue, key: &str) -> Option<JsValue> {
        Reflect::get(obj, &key.into())
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_null())
    }

    pub fn call(obj: &JsValue, name: &str, args: &[JsValue]) -> Option<JsValue> {
        let f: Function = get(obj, name)?.dyn_into().ok()?;
        f.apply(obj, &args.iter().collect::<Array>()).ok()
    }

    /// Swallow a promise's rejection so it does not surface as an uncaught error.
    pub fn quiet(promise: Option<JsValue>) {
        if let Some(p) = promise.and_then(|p| p.dyn_into::<js_sys::Promise>().ok()) {
            let noop = Closure::<dyn FnMut(JsValue)>::new(|_| {});
            let _ = p.catch(&noop);
            noop.forget();
        }
    }

    pub fn window() -> JsValue {
        web_sys::window()
            .map(JsValue::from)
            .unwrap_or(JsValue::UNDEFINED)
    }
    pub fn document() -> JsValue {
        get(&window(), "document").unwrap_or(JsValue::UNDEFINED)
    }
}

/// hls.js, loaded on first use. One player is on screen at a time, so the live instance (and the
/// callbacks it holds) is kept here rather than in a reactive value.
#[cfg(feature = "hydrate")]
mod hls {
    use std::cell::RefCell;

    use js_sys::{Function, Object, Reflect};
    use wasm_bindgen::{closure::Closure, JsCast, JsValue};

    use super::js::{call, get, window};

    type Cb = Closure<dyn FnMut(JsValue, JsValue)>;
    thread_local! {
        static CURRENT: RefCell<Option<(JsValue, Vec<Cb>)>> = const { RefCell::new(None) };
    }

    pub struct HlsError {
        pub fatal: bool,
        pub details: String,
        pub kind: String,
        pub code: Option<i64>,
    }

    /// The `Hls` constructor, injecting the script the first time.
    pub async fn constructor() -> Option<Function> {
        if let Some(f) = get(&window(), "Hls").and_then(|f| f.dyn_into::<Function>().ok()) {
            return Some(f);
        }
        let doc = web_sys::window()?.document()?;
        let script = doc.create_element("script").ok()?;
        script.set_attribute("src", "/vendor/hls.min.js").ok()?;
        let (tx, rx) = futures_channel::oneshot::channel::<()>();
        let tx = RefCell::new(Some(tx));
        let done = Closure::<dyn FnMut()>::new(move || {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(());
            }
        });
        Reflect::set(&script, &"onload".into(), done.as_ref()).ok()?;
        Reflect::set(&script, &"onerror".into(), done.as_ref()).ok()?;
        doc.head()?.append_child(&script).ok()?;
        let _ = rx.await;
        drop(done);
        get(&window(), "Hls").and_then(|f| f.dyn_into::<Function>().ok())
    }

    pub fn supported(ctor: &Function) -> bool {
        call(ctor, "isSupported", &[])
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub fn destroy() {
        let old = CURRENT.with(|c| c.borrow_mut().take());
        if let Some((h, callbacks)) = old {
            call(&h, "destroy", &[]);
            drop(callbacks);
        }
    }

    pub fn with(f: impl FnOnce(&JsValue)) {
        CURRENT.with(|c| {
            if let Some((h, _)) = c.borrow().as_ref() {
                f(h);
            }
        });
    }

    pub fn start(
        ctor: &Function,
        url: &str,
        video: &web_sys::HtmlVideoElement,
        mut on_parsed: impl FnMut() + 'static,
        mut on_error: impl FnMut(HlsError) + 'static,
    ) {
        destroy();
        let cfg = Object::new();
        for (k, v) in [
            ("enableWorker", JsValue::TRUE),
            ("lowLatencyMode", JsValue::FALSE),
            ("manifestLoadingMaxRetry", 2.into()),
            ("manifestLoadingRetryDelay", 1000.into()),
            ("levelLoadingMaxRetry", 3.into()),
            ("fragLoadingMaxRetry", 12.into()),
            ("fragLoadingRetryDelay", 2000.into()),
            ("fragLoadingMaxRetryTimeout", 16000.into()),
            ("maxBufferLength", 120.into()),
            ("maxMaxBufferLength", 300.into()),
            ("backBufferLength", 30.into()),
            ("startLevel", (-1).into()),
        ] {
            let _ = Reflect::set(&cfg, &k.into(), &v);
        }
        let Ok(hls) = Reflect::construct(ctor, &js_sys::Array::of1(&cfg)) else {
            return;
        };
        let parsed: Cb = Closure::new(move |_e, _d| on_parsed());
        let error: Cb = Closure::new(move |_e, d: JsValue| {
            let text = |k: &str| get(&d, k).and_then(|v| v.as_string()).unwrap_or_default();
            on_error(HlsError {
                fatal: get(&d, "fatal").and_then(|v| v.as_bool()).unwrap_or(false),
                details: text("details"),
                kind: text("type"),
                code: get(&d, "response")
                    .and_then(|r| get(&r, "code"))
                    .and_then(|c| c.as_f64())
                    .map(|c| c as i64),
            });
        });
        call(
            &hls,
            "on",
            &["hlsManifestParsed".into(), parsed.as_ref().clone()],
        );
        call(&hls, "on", &["hlsError".into(), error.as_ref().clone()]);
        call(&hls, "loadSource", &[url.into()]);
        call(&hls, "attachMedia", &[JsValue::from(video.clone())]);
        CURRENT.with(|c| *c.borrow_mut() = Some((hls, vec![parsed, error])));
    }
}

#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
fn is_fullscreen() -> bool {
    #[cfg(feature = "hydrate")]
    {
        let doc = js::document();
        js::get(&doc, "fullscreenElement").is_some()
            || js::get(&doc, "webkitFullscreenElement").is_some()
    }
    #[cfg(not(feature = "hydrate"))]
    false
}

#[allow(unused_variables)]
fn toggle_fullscreen(container: NodeRef<leptos::html::Div>, video: V) {
    #[cfg(feature = "hydrate")]
    {
        let orientation = js::get(&js::window(), "screen").and_then(|s| js::get(&s, "orientation"));
        if !is_fullscreen() {
            let Some(el) = container.get_untracked() else {
                return;
            };
            let el: wasm_bindgen::JsValue = el.into();
            let entered = js::call(&el, "requestFullscreen", &[]);
            match entered {
                Some(p) => js::quiet(Some(p)),
                None => {
                    if let Some(v) = video.el() {
                        js::call(&v.into(), "webkitEnterFullscreen", &[]);
                    }
                }
            }
            if let Some(o) = orientation {
                js::quiet(js::call(&o, "lock", &["landscape".into()]));
            }
        } else {
            if let Some(o) = orientation {
                js::call(&o, "unlock", &[]);
            }
            let doc = js::document();
            if js::get(&doc, "fullscreenElement").is_some() {
                js::quiet(js::call(&doc, "exitFullscreen", &[]));
            } else {
                js::call(&doc, "webkitExitFullscreen", &[]);
            }
        }
    }
}

fn unlock_orientation() {
    #[cfg(feature = "hydrate")]
    if let Some(o) = js::get(&js::window(), "screen").and_then(|s| js::get(&s, "orientation")) {
        js::call(&o, "unlock", &[]);
    }
}

fn history_back() {
    #[cfg(feature = "hydrate")]
    if let Some(h) = js::get(&js::window(), "history") {
        js::call(&h, "back", &[]);
    }
}

/// Physical screen height in device pixels (0 on the server).
fn screen_height() -> f64 {
    #[cfg(feature = "hydrate")]
    {
        let w = js::window();
        let h = js::get(&w, "screen")
            .and_then(|s| js::get(&s, "height"))
            .and_then(|h| h.as_f64())
            .unwrap_or(0.0);
        let dpr = js::get(&w, "devicePixelRatio")
            .and_then(|d| d.as_f64())
            .filter(|d| *d > 0.0)
            .unwrap_or(1.0);
        h * dpr
    }
    #[cfg(not(feature = "hydrate"))]
    0.0
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

#[component]
pub fn Watch() -> impl IntoView {
    view! { <PlayerPage party=false /> }
}

#[component]
pub fn Play() -> impl IntoView {
    view! { <PlayerPage party=true /> }
}

#[component]
fn PlayerPage(party: bool) -> impl IntoView {
    let params = use_params_map();
    let query = use_query_map();
    let data = RwSignal::new(None::<Playback>);
    let missing = RwSignal::new(false);
    let goto = RwSignal::new(None::<String>);
    {
        let navigate = use_navigate();
        Effect::new(move |_| {
            if let Some(url) = goto.get() {
                navigate(&url, Default::default());
            }
        });
    }
    Effect::new(move |_| {
        let id = params.read().get("id").unwrap_or_default();
        data.set(None);
        missing.set(false);
        leptos::task::spawn_local(async move {
            match api::get::<Playback>(&format!(
                "/api/media/items/{}/playback",
                crate::ui::enc(&id)
            ))
            .await
            {
                Ok(d) => {
                    let _ = data.try_set(Some(d));
                }
                Err(_) => {
                    // /play/{series} goes to the series page, as the reference's did.
                    if party {
                        if let Ok(item) =
                            api::get::<Value>(&format!("/api/media/items/{}", crate::ui::enc(&id)))
                                .await
                        {
                            if item["type"].as_str() == Some("series")
                                || item["item"]["type"].as_str() == Some("series")
                            {
                                let _ = goto.try_set(Some(format!("/browse/{id}")));
                                return;
                            }
                        }
                    }
                    let _ = missing.try_set(true);
                }
            }
        });
    });
    let title = move || {
        data.with(|d| {
            d.as_ref()
                .map(|d| format!("{} — minime", d.display_title()))
                .unwrap_or_else(|| "Watch — minime".into())
        })
    };
    view! {
        <Title text=title />
        <div class="fixed inset-0 bg-black">
            {move || {
                if missing.get() {
                    return view! {
                        <div class="flex h-full flex-col items-center justify-center gap-4 text-white">
                            <p class="text-lg font-semibold">"This title could not be found."</p>
                            <a href="/" class="rounded-lg bg-zinc-700 px-4 py-2 text-sm hover:bg-zinc-600">"Go home"</a>
                        </div>
                    }
                        .into_any();
                }
                match data.get() {
                    None => view! {
                        <div class="flex h-full items-center justify-center"><div class="h-12 w-12 rounded-full border-4 border-white/20 border-t-white animate-spin" /></div>
                    }
                        .into_any(),
                    Some(d) => {
                        let join = if party { query.read_untracked().get("party") } else { None };
                        view! { <VideoPlayer data=d join_code=join /> }.into_any()
                    }
                }
            }}
        </div>
    }
}

// ---------------------------------------------------------------------------
// The player
// ---------------------------------------------------------------------------

#[component]
pub fn VideoPlayer(data: Playback, join_code: Option<String>) -> impl IntoView {
    let prefs = use_prefs();
    let video_ref = NodeRef::<leptos::html::Video>::new();
    let container = NodeRef::<leptos::html::Div>::new();
    let v = V(video_ref);
    let item_id = data.item_id.clone();
    let server_audio_rel = data.server_default_audio_rel();
    let qualities = data.available_qualities.clone();
    let resume_seconds = data.resume_position_ticks as f64 / 10_000_000.0;
    let d = StoredValue::new(data.clone());
    let self_user = data.self_user_id.clone().unwrap_or_default();

    // `(url, replace)`: navigation is done by an effect that owns the navigate function.
    let goto_to = RwSignal::new(None::<(String, bool)>);
    {
        let navigate = use_navigate();
        Effect::new(move |_| {
            if let Some((url, replace)) = goto_to.get() {
                navigate(
                    &url,
                    leptos_router::NavigateOptions {
                        replace,
                        ..Default::default()
                    },
                );
            }
        });
    }
    let goto = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        if let Some(url) = goto.get() {
            goto_to.set(Some((url, false)));
        }
    });

    // Watch party: joined from `?party=<code>`, or started from the top bar.
    let party = super::player_party::use_party_sync(
        v,
        self_user.clone(),
        item_id.clone(),
        Callback::new(move |(media, code): (String, String)| {
            if !media.is_empty() {
                let suffix = if code.is_empty() {
                    String::new()
                } else {
                    format!("?party={code}")
                };
                goto.set(Some(format!("/play/{media}{suffix}")));
            }
        }),
    );
    let party_code = RwSignal::new(String::new());
    let party_host = RwSignal::new(None::<String>);
    let party_panel = RwSignal::new(true);
    let teardown_party = move || {
        party.id.set(None);
        party_code.set(String::new());
        party_host.set(None);
    };
    Effect::new(move |_| {
        if party.ended.get() && party.id.get_untracked().is_some() {
            teardown_party();
        }
    });
    {
        let this_item = item_id.clone();
        Effect::new(move |done: Option<()>| {
            if done.is_some() {
                return;
            }
            let Some(code) = join_code.clone() else {
                return;
            };
            let this_item = this_item.clone();
            leptos::task::spawn_local(async move {
                let joined = match api::post::<Value>(
                    "/api/party/join",
                    json!({ "joinCode": code }),
                )
                .await
                {
                    Ok(j) => j,
                    Err(e) => {
                        leptos::logging::warn!("[VideoPlayer] party auto-join failed {e}");
                        return;
                    }
                };
                let media = joined["mediaId"].as_str().unwrap_or_default().to_owned();
                let joined_code = joined["joinCode"].as_str().unwrap_or_default().to_owned();
                if media != this_item {
                    let _ =
                        goto_to.try_set(Some((format!("/play/{media}?party={joined_code}"), true)));
                    return;
                }
                let pid = joined["partyId"].as_str().unwrap_or_default().to_owned();
                let _ = party_code.try_set(joined_code);
                let _ = party.id.try_set(Some(pid.clone()));
                for attempt in 0..3u32 {
                    match api::get::<Value>(&format!("/api/party/{}", crate::ui::enc(&pid))).await {
                        Ok(info) => {
                            let _ =
                                party_host.try_set(info["hostUserId"].as_str().map(str::to_owned));
                            break;
                        }
                        Err(_) if attempt < 2 => crate::browser::sleep(500 * (attempt + 1)).await,
                        Err(e) => leptos::logging::warn!(
                            "[VideoPlayer] getPartyInfo failed after retries {e}"
                        ),
                    }
                }
            });
        });
    }
    let party_leave = move || {
        let id = party.id.get_untracked();
        teardown_party();
        if let Some(id) = id {
            leptos::task::spawn_local(async move {
                let _ = api::post::<Value>(
                    &format!("/api/party/{}/leave", crate::ui::enc(&id)),
                    json!({}),
                )
                .await;
            });
        }
    };
    let party_end = move || {
        let id = party.id.get_untracked();
        teardown_party();
        if let Some(id) = id {
            leptos::task::spawn_local(async move {
                let _ = api::write::<Value>(
                    api::Method::Delete,
                    format!("/api/party/{}", crate::ui::enc(&id)),
                    None,
                )
                .await;
            });
        }
    };

    let alive = StoredValue::new(true);
    let is_alive = move || alive.try_get_value().unwrap_or(false);
    on_cleanup(move || alive.set_value(false));

    // What the screen shows.
    let loading = RwSignal::new(true);
    let error = RwSignal::new(None::<String>);
    let retry = RwSignal::new(0u32);
    let playing = RwSignal::new(false);
    let current = RwSignal::new(0.0f64);
    let duration = RwSignal::new(0.0f64);
    let resolution = RwSignal::new((0u32, 0u32));
    let volume = RwSignal::new(1.0f64);
    let muted = RwSignal::new(false);
    let fullscreen = RwSignal::new(false);
    let controls = RwSignal::new(true);
    let next_ep = RwSignal::new(None::<NextEpisode>);
    let countdown_on = RwSignal::new(false);
    let countdown = RwSignal::new(10i64);
    let resume_prompt = RwSignal::new(None::<f64>);
    let tools_open = RwSignal::new(false);
    let filter = RwSignal::new(String::new());
    let transform = RwSignal::new(String::new());
    let alignment = RwSignal::new("center center".to_owned());
    let aspect = RwSignal::new(detect_aspect(data.native_width, data.native_height).to_owned());
    let quality = RwSignal::new(qualities.first().cloned());
    let active_url = RwSignal::new(data.stream_url.clone());
    let active_hls = RwSignal::new(data.is_hls);
    let active_sub = RwSignal::new(-1i64);
    let sub_menu = RwSignal::new(false);
    let sub_search = RwSignal::new(false);
    let extra = RwSignal::new(Vec::<(i64, String, String)>::new());
    let audio_rel = RwSignal::new(server_audio_rel);
    let audio_menu = RwSignal::new(false);
    let stats = RwSignal::new(false);

    // What only the handlers read.
    let started = StoredValue::new(false);
    let resume_applied = StoredValue::new(false);
    // Where playback should resume, until the video is really there. Some TVs (Samsung) ignore a
    // jump made as the video loads, so it is tried again as it becomes playable, and no position is
    // saved until it lands: saving 0:00 first would overwrite where the viewer left off.
    let resume_target = StoredValue::new(None::<(f64, u8)>);
    let pending_seek = StoredValue::new(None::<f64>);
    let last_ticks = StoredValue::new(-1i64);
    let ended = StoredValue::new(false);
    let scrubbing = StoredValue::new(false);
    let hide_gen = StoredValue::new(0u64);
    let progress_gen = StoredValue::new(0u64);
    let stream_gen = StoredValue::new(0u64);

    // The last position and length the element reported. Leaving the page reports where the viewer
    // stopped after the element is already gone, so it reads these instead.
    let last_pos = StoredValue::new((0.0f64, 0.0f64));
    let now = move || {
        if v.present() {
            (v.time(), v.duration())
        } else {
            last_pos.try_get_value().unwrap_or_default()
        }
    };
    let ticks = move || (now().0 * 10_000_000.0).round() as i64;
    let post_progress = move |body: Value| {
        leptos::task::spawn_local(async move {
            let _ = api::post::<Value>("/api/media/progress", body).await;
        });
    };
    let id_p = item_id.clone();
    let id_progress = StoredValue::new(id_p);
    // True once the resume jump (if any) has landed; otherwise tries it again, up to 20 times.
    let resume_settled = move || -> bool {
        match resume_target.try_get_value().flatten() {
            None => true,
            Some((t, tries)) if v.time() < t - 5.0 && tries < 20 => {
                v.set_time(t);
                resume_target.set_value(Some((t, tries + 1)));
                false
            }
            Some(_) => {
                resume_target.set_value(None);
                true
            }
        }
    };
    let report_start = move || {
        if !resume_settled() {
            return;
        }
        let t = ticks();
        last_ticks.set_value(t);
        post_progress(
            json!({ "mediaId": id_progress.get_value(), "positionTicks": t, "played": false }),
        );
    };
    let report_progress = move |paused: bool| {
        if !resume_settled() {
            return;
        }
        let t = ticks();
        if last_ticks.try_get_value() == Some(t) {
            return;
        }
        last_ticks.try_set_value(t);
        let mut body = json!({ "mediaId": id_progress.try_get_value().unwrap_or_default(), "positionTicks": t });
        if !paused {
            body["played"] = json!(false);
        }
        post_progress(body);
    };
    let report_stop = move || {
        progress_gen.try_update_value(|g| *g += 1);
        if resume_target
            .try_get_value()
            .flatten()
            .is_some_and(|(t, _)| v.time() < t - 5.0)
        {
            return; // left before the resume jump landed: keep the saved spot
        }
        let (time, dur) = now();
        let t = (time * 10_000_000.0).round() as i64;
        let remaining = if dur > 0.0 { (dur - time) / dur } else { 1.0 };
        let id = id_progress.try_get_value().unwrap_or_default();
        post_progress(json!({ "mediaId": id, "positionTicks": t, "played": remaining < 0.05 }));
    };

    let show_controls = move || {
        controls.set(true);
        let gen = hide_gen.try_update_value(|g| {
            *g += 1;
            *g
        });
        crate::browser::after(3000, move || {
            if is_alive() && hide_gen.try_get_value() == gen {
                let _ = controls.try_set(false);
            }
        });
    };

    // Start (or restart) the stream whenever the URL changes or "Try again" is pressed.
    Effect::new(move |_| {
        let url = active_url.get();
        let _ = retry.get();
        let is_hls = active_hls.get_untracked();
        loading.set(true);
        error.set(None);
        ended.set_value(false);
        let gen = stream_gen.try_update_value(|g| {
            *g += 1;
            *g
        });
        let hw = prefs.playback.get_untracked().hw_accel;
        #[cfg(feature = "hydrate")]
        hls::destroy();
        if !is_hls {
            v.set_src(&url);
            loading.set(false);
            v.play(move || {
                let _ = playing.try_set(false);
            });
            return;
        }
        let _ = (&hw, gen);
        #[cfg(feature = "hydrate")]
        leptos::task::spawn_local(async move {
            let ctor = hls::constructor().await;
            if !is_alive() || stream_gen.try_get_value() != gen {
                return;
            }
            let src = with_hw_accel(&url, &hw);
            match (ctor, v.el()) {
                (Some(ctor), Some(el)) if hls::supported(&ctor) => {
                    let on_parsed = move || {
                        if !is_alive() {
                            return;
                        }
                        loading.set(false);
                        let mode = prefs.playback.get_untracked().resume_mode;
                        if resume_seconds > 30.0 && !resume_applied.get_value() && mode == "resume"
                        {
                            resume_applied.set_value(true);
                            v.set_time(resume_seconds);
                            resume_target.set_value(Some((resume_seconds, 0)));
                        }
                        v.play(move || {
                            let _ = playing.try_set(false);
                        });
                    };
                    let on_error = move |e: hls::HlsError| {
                        if !e.fatal || !is_alive() {
                            return;
                        }
                        leptos::logging::error!("[HLS] {} {} {:?}", e.kind, e.details, e.code);
                        loading.set(false);
                        let msg = if e.details == "manifestLoadError" {
                            match e.code {
                                Some(401 | 403) => "Authentication required. Please refresh the page and try again.".to_owned(),
                                Some(404) => "Stream not found. The media server may still be preparing this file.".to_owned(),
                                _ => "Failed to load stream. The media server may be transcoding — try again in a moment.".to_owned(),
                            }
                        } else if e.kind == "networkError" {
                            if e.details == "fragLoadError" {
                                if e.code == Some(503) {
                                    // The transcoder is behind: step back inside what is buffered and keep going.
                                    v.set_time(
                                        v.buffered_end().map(|b| (b - 1.0).max(0.0)).unwrap_or(0.0),
                                    );
                                    hls::with(|h| {
                                        js::call(h, "startLoad", &[]);
                                    });
                                    v.play(|| {});
                                    return;
                                }
                                format!("Network error loading segment: {}", e.details)
                            } else {
                                format!(
                                    "Network error: {}",
                                    if e.details.is_empty() {
                                        "connection failed"
                                    } else {
                                        &e.details
                                    }
                                )
                            }
                        } else if e.kind == "mediaError" {
                            hls::with(|h| {
                                js::call(h, "recoverMediaError", &[]);
                            });
                            return;
                        } else {
                            format!(
                                "Playback error: {}",
                                if e.details.is_empty() {
                                    "unknown error"
                                } else {
                                    &e.details
                                }
                            )
                        };
                        error.set(Some(msg));
                    };
                    hls::start(&ctor, &src, &el, on_parsed, on_error);
                }
                _ if v.can_play_native_hls() => {
                    v.set_src(&src);
                    loading.set(false);
                    v.play(move || {
                        let _ = playing.try_set(false);
                    });
                }
                _ => {
                    loading.set(false);
                    error.set(Some("HLS playback not supported in this browser.".into()));
                }
            }
        });
    });
    on_cleanup(move || {
        #[cfg(feature = "hydrate")]
        {
            hls::destroy();
            super::player_tools::audio::close();
        }
    });

    // Pick a starting quality for the screen, once.
    {
        let qualities = qualities.clone();
        let native_h = data.native_height;
        Effect::new(move |done: Option<()>| {
            if done.is_some() || qualities.is_empty() || native_h <= 0 {
                return;
            }
            let screen_h = screen_height();
            let mut selected = None;
            if screen_h > 0.0 && screen_h < native_h as f64 * 0.75 {
                selected = qualities
                    .iter()
                    .find(|q| !q.is_direct && (q.max_height as f64) <= screen_h)
                    .cloned();
            }
            let ceiling = prefs.playback.get_untracked().quality;
            if selected.is_none() && ceiling != 0 {
                selected = qualities
                    .iter()
                    .find(|q| !q.is_direct && q.bitrate <= ceiling)
                    .or_else(|| qualities.iter().find(|q| !q.is_direct))
                    .cloned();
            }
            if let Some(q) = selected {
                active_hls.set(q.is_hls);
                active_url.set(q.stream_url.clone());
                quality.set(Some(q));
            }
        });
    }

    let change_quality = move |q: Quality| {
        pending_seek.set_value(started.get_value().then(|| v.time()));
        active_hls.set(q.is_hls);
        active_url.set(q.stream_url.clone());
        quality.set(Some(q));
        retry.update(|r| *r += 1);
    };
    let change_audio = move |rel: i64| {
        if rel == audio_rel.get_untracked() {
            audio_menu.set(false);
            return;
        }
        pending_seek.set_value(started.get_value().then(|| v.time()));
        audio_rel.set(rel);
        if rel == server_audio_rel {
            d.with_value(|d| {
                active_hls.set(d.is_hls);
                active_url.set(d.stream_url.clone());
            });
        } else {
            let cap = quality.with_untracked(|q| {
                q.as_ref()
                    .map(|q| height_cap(&q.stream_url))
                    .unwrap_or_default()
            });
            let id = d.with_value(|d| d.item_id.clone());
            active_hls.set(true);
            active_url.set(format!("/api/media/hls/{id}/a{rel}{cap}/master.m3u8"));
        }
        audio_menu.set(false);
        retry.update(|r| *r += 1);
    };

    // The subtitle tracks, in menu order.
    let embedded: Vec<Track> = data
        .subtitle_streams
        .iter()
        .map(|s| Track {
            src: format!("/api/media/subtitles/embedded/{}/{}", data.item_id, s.index),
            label: if !s.title.is_empty() {
                s.title.clone()
            } else if !s.language.is_empty() {
                s.language.clone()
            } else {
                "Track".into()
            },
            lang: s.language.clone(),
            extractable: s.extractable,
            downloaded: false,
        })
        .collect();
    let downloaded: Vec<Track> = data
        .downloaded_subtitles
        .iter()
        .flatten()
        .map(|s| Track {
            src: format!("/api/media/subtitles/{}/{}", data.item_id, s.index),
            label: s.label.clone(),
            lang: s.language.clone(),
            extractable: true,
            downloaded: true,
        })
        .collect();
    let n_embedded = embedded.len() as i64;
    let n_downloaded = downloaded.len() as i64;
    let base_tracks = StoredValue::new([embedded, downloaded].concat());
    let tracks = Memo::new(move |_| {
        let mut all = base_tracks.get_value();
        extra.with(|x| {
            all.extend(x.iter().map(|(want, label, lang)| Track {
                src: format!("/api/media/subtitles/want/{want}"),
                label: label.clone(),
                lang: lang.clone(),
                extractable: true,
                downloaded: true,
            }));
        });
        all
    });

    // Default audio and subtitle tracks from the viewer's preferences, once.
    Effect::new(move |done: Option<()>| {
        if done.is_some() {
            return;
        }
        let p = prefs.playback.get_untracked();
        let preferred = d
            .with_value(|d| preferred_audio_rel(&d.audio_streams, &p.audio_lang, server_audio_rel));
        if preferred != server_audio_rel {
            change_audio(preferred);
        }
        let info: Vec<(String, String, bool, bool, bool)> = d.with_value(|d| {
            d.subtitle_streams
                .iter()
                .map(|s| {
                    (
                        s.language.clone(),
                        s.title.clone(),
                        s.forced,
                        s.extractable,
                        s.is_default,
                    )
                })
                .chain(
                    d.downloaded_subtitles
                        .iter()
                        .flatten()
                        .map(|s| (s.language.clone(), s.label.clone(), s.forced, true, false)),
                )
                .collect()
        });
        let lang = if !p.subtitle_lang.is_empty() {
            p.subtitle_lang.clone()
        } else {
            d.with_value(|d| d.default_subtitle_lang.clone().unwrap_or_default())
        };
        active_sub.set(preferred_sub_index(&info, &lang));
    });
    Effect::new(move |_| {
        let i = active_sub.get();
        tracks.with(|_| ());
        // After the `<track>` elements for a new list are in the DOM.
        crate::browser::after(0, move || {
            if is_alive() {
                v.show_track(i);
            }
        });
    });

    // In a party these send an intent; the room's answer is what moves the video.
    let ticks_of = |t: f64| (t * 10_000_000.0).round() as i64;
    let toggle_play = move || {
        if party.active() {
            party.send_intent(
                if v.paused() { "play" } else { "pause" },
                ticks_of(v.time()),
            );
            return;
        }
        if v.paused() {
            v.play(|| {});
        } else {
            v.pause();
        }
    };
    let seek_to = move |t: f64| {
        let t = t.clamp(0.0, v.duration().max(0.0));
        if party.active() {
            current.set(t);
            party.send_intent("seek", ticks_of(t));
            return;
        }
        v.set_time(t);
        current.set(t);
    };
    let toggle_mute = move || {
        if muted.get_untracked() {
            v.set_muted(false);
            let vol = volume.get_untracked();
            v.set_volume(if vol > 0.0 { vol } else { 1.0 });
            muted.set(false);
        } else {
            v.set_muted(true);
            muted.set(true);
        }
    };
    let play_next = move || {
        if let Some(ep) = next_ep.get_untracked() {
            countdown_on.set(false);
            goto.set(Some(format!("/watch/{}", ep.id)));
        }
    };
    let go_back = move || {
        report_stop();
        unlock_orientation();
        history_back();
    };

    // Keyboard shortcuts (the same keys as Settings → Shortcuts).
    #[cfg(feature = "hydrate")]
    {
        let handle = window_event_listener(leptos::ev::keydown, move |e| {
            use wasm_bindgen::JsCast;
            let tag = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .map(|el| el.tag_name())
                .unwrap_or_default();
            if matches!(tag.as_str(), "INPUT" | "TEXTAREA" | "SELECT") {
                return;
            }
            let key = e.key();
            let handled = match key.as_str() {
                " " | "k" | "K" => {
                    toggle_play();
                    true
                }
                "f" | "F" => {
                    toggle_fullscreen(container, v);
                    true
                }
                "m" | "M" => {
                    toggle_mute();
                    true
                }
                "j" | "J" => {
                    seek_to(v.time() - 10.0);
                    true
                }
                "l" | "L" => {
                    seek_to(v.time() + 10.0);
                    true
                }
                "ArrowLeft" => {
                    seek_to(v.time() - if e.shift_key() { 30.0 } else { 10.0 });
                    true
                }
                "ArrowRight" => {
                    seek_to(v.time() + if e.shift_key() { 30.0 } else { 10.0 });
                    true
                }
                "ArrowUp" => {
                    let vol = (v.volume() + 0.1).min(1.0);
                    v.set_volume(vol);
                    v.set_muted(false);
                    volume.set(vol);
                    muted.set(false);
                    true
                }
                "ArrowDown" => {
                    let vol = (v.volume() - 0.1).max(0.0);
                    v.set_volume(vol);
                    volume.set(vol);
                    if vol == 0.0 {
                        muted.set(true);
                    }
                    true
                }
                "," => {
                    if party.active() {
                        seek_to(v.time() - 1.0 / 24.0);
                    } else if v.paused() {
                        v.set_time((v.time() - 1.0 / 24.0).max(0.0));
                    }
                    true
                }
                "." => {
                    if party.active() {
                        seek_to(v.time() + 1.0 / 24.0);
                    } else {
                        v.pause();
                        v.set_time((v.time() + 1.0 / 24.0).min(v.duration()));
                    }
                    true
                }
                k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => {
                    let dur = v.duration();
                    if dur > 0.0 {
                        seek_to(f64::from(k.as_bytes()[0] - b'0') / 10.0 * dur);
                    }
                    true
                }
                "i" | "I" => {
                    stats.update(|s| *s = !*s);
                    true
                }
                "s" | "S" => {
                    let count = tracks.with_untracked(|t| t.len() as i64);
                    if count > 0 {
                        active_sub
                            .update(|cur| *cur = if *cur >= count - 1 { -1 } else { *cur + 1 });
                    }
                    true
                }
                "n" | "N" => {
                    play_next();
                    true
                }
                _ => false,
            };
            if handled {
                e.prevent_default();
            }
        });
        on_cleanup(move || handle.remove());
        let fs = window_event_listener_untyped("fullscreenchange", move |_| {
            let _ = fullscreen.try_set(is_fullscreen());
        });
        let wfs = window_event_listener_untyped("webkitfullscreenchange", move |_| {
            let _ = fullscreen.try_set(is_fullscreen());
        });
        let unload = window_event_listener(leptos::ev::beforeunload, move |_| {
            if started.get_value() {
                report_stop();
            }
        });
        on_cleanup(move || {
            fs.remove();
            wfs.remove();
            unload.remove();
        });
    }
    // Leaving the page (not unloading it) also reports where the viewer stopped.
    on_cleanup(move || {
        if started.try_get_value().unwrap_or(false) {
            report_stop();
        }
    });

    let on_loaded_metadata = move |_| {
        resolution.set(v.size());
        if let Some(t) = pending_seek.get_value() {
            v.set_time(t);
            pending_seek.set_value(None);
            resume_applied.set_value(true);
            return;
        }
        if resume_seconds > 30.0 && !resume_applied.get_value() {
            match prefs.playback.get_untracked().resume_mode.as_str() {
                "restart" => resume_applied.set_value(true),
                "ask" => resume_prompt.set(Some(resume_seconds)),
                _ => {
                    resume_applied.set_value(true);
                    v.set_time(resume_seconds);
                    resume_target.set_value(Some((resume_seconds, 0)));
                }
            }
        }
    };
    let on_error = move |_| {
        loading.set(false);
        error.set(Some(
            match v.error_code() {
                4 => "This format cannot be played directly. Try selecting a lower quality.",
                3 => "Video decoding failed. The file may use an unsupported codec.",
                2 => "Network error loading video. Check your connection and try again.",
                _ => "Failed to load video. The file may be missing or inaccessible on the server.",
            }
            .into(),
        ));
    };
    let on_play = move |_| {
        playing.set(true);
        if !started.get_value() {
            started.set_value(true);
            report_start();
        }
        let gen = progress_gen.try_update_value(|g| {
            *g += 1;
            *g
        });
        leptos::task::spawn_local(async move {
            loop {
                crate::browser::sleep(10_000).await;
                if !is_alive() || progress_gen.try_get_value() != gen {
                    return;
                }
                if !v.paused()
                    && !(party.active() && party.applying.try_get_value().unwrap_or(false))
                {
                    report_progress(false);
                }
            }
        });
    };
    let on_pause = move |_| {
        playing.set(false);
        progress_gen.try_update_value(|g| *g += 1);
        report_progress(true);
    };
    let series_id = data.series_id.clone();
    let on_ended = move |_| {
        if ended.get_value() {
            return;
        }
        ended.set_value(true);
        report_stop();
        // Nothing to play next (a movie, the last episode, or auto-play off): back to the
        // dashboard rather than a black screen.
        let p = prefs.playback.get_untracked();
        if !p.auto_play_next {
            goto.set(Some("/".to_string()));
            return;
        }
        let Some(sid) = series_id.clone() else {
            goto.set(Some("/".to_string()));
            return;
        };
        leptos::task::spawn_local(async move {
            let Ok(Some(ep)) = api::get::<Option<NextEpisode>>(&format!(
                "/api/media/series/{}/next-episode",
                crate::ui::enc(&sid)
            ))
            .await
            else {
                if is_alive() {
                    goto.set(Some("/".to_string()));
                }
                return;
            };
            if !is_alive() {
                return;
            }
            if p.auto_play_delay == 0 {
                goto.set(Some(format!("/watch/{}", ep.id)));
                return;
            }
            next_ep.set(Some(ep));
            countdown.set(p.auto_play_delay);
            countdown_on.set(true);
            loop {
                crate::browser::sleep(1000).await;
                if !is_alive() || !countdown_on.get_untracked() {
                    return;
                }
                let left = countdown.get_untracked() - 1;
                countdown.set(left.max(0));
                if left <= 0 {
                    play_next();
                    return;
                }
            }
        });
    };

    let cue_style = move || {
        let p = prefs.playback.get();
        let size = match p.subtitle_size.as_str() {
            "small" => "0.85em",
            "large" => "1.35em",
            _ => "1.05em",
        };
        let bg = match p.subtitle_bg.as_str() {
            "none" => "rgba(0,0,0,0)",
            "opaque" => "rgba(0,0,0,0.85)",
            _ => "rgba(0,0,0,0.5)",
        };
        let colour = if p.subtitle_color == "yellow" {
            "#ffe566"
        } else {
            "#ffffff"
        };
        format!("::cue {{ font-size: {size}; color: {colour}; background-color: {bg}; }}")
    };
    let video_class = move || {
        if aspect.get() == "auto" {
            "w-full h-full object-contain"
        } else {
            "object-cover"
        }
    };
    let video_style = move || {
        let mut s = String::new();
        let f = filter.get();
        if !f.is_empty() {
            s.push_str(&format!("filter: {f};"));
        }
        let t = transform.get();
        if !t.is_empty() {
            s.push_str(&format!("transform: {t};"));
        }
        s.push_str(&format!("object-position: {};", alignment.get()));
        let a = aspect.get();
        if a != "auto" {
            s.push_str(&format!(
                "aspect-ratio: {}; object-fit: cover; width: 100%; height: 100%;",
                a.replace(':', "/")
            ));
        }
        s
    };
    let bar = move |top: bool| {
        let base = if top {
            "absolute top-0 left-0 right-0 p-4 bg-gradient-to-b from-black/80 to-transparent z-20 transition-opacity duration-300"
        } else {
            "absolute bottom-0 left-0 right-0 px-2 sm:px-4 pb-4 pt-12 bg-gradient-to-t from-black/80 to-transparent z-20 transition-opacity duration-300"
        };
        format!(
            "{base} {}",
            if controls.get() {
                "opacity-100"
            } else {
                "opacity-0 pointer-events-none"
            }
        )
    };
    let display_title = data.display_title();
    let has_many_audio = data.audio_streams.len() > 1;
    let audio_streams = data.audio_streams.clone();
    let show_quality = qualities.len() > 1;
    let quality_list = StoredValue::new(qualities.clone());
    let item_for_search = item_id.clone();
    let start_user = StoredValue::new(self_user.clone());
    let start_item = StoredValue::new(item_id.clone());
    let tools_item = StoredValue::new(item_id.clone());
    let tools_title = StoredValue::new(data.item_title.clone());
    let tools_chapters = StoredValue::new(data.chapters.clone());
    let check = |on: bool| on.then(|| icons::check("h-3.5 w-3.5 text-white shrink-0"));
    let menu_text = |on: bool| {
        if on {
            "text-white font-medium"
        } else {
            "text-zinc-300 ml-5"
        }
    };

    view! {
        <div node_ref=container class="fixed inset-0 bg-black" on:mousemove=move |_| show_controls() on:touchstart=move |_| show_controls()>
            <div class=move || bar(true)>
                <div class="flex items-center justify-between gap-3">
                    <button on:click=move |_| go_back() class="flex items-center gap-2 text-white hover:text-zinc-300 transition-colors" aria-label="Go back">
                        {icons::arrow_left("h-5 w-5")}
                        <span class="text-sm font-medium truncate max-w-xs sm:max-w-lg">{display_title}</span>
                    </button>
                    {move || {
                        let in_party = party.id.with(Option::is_some);
                        if in_party {
                            view! {
                                <button type="button" on:click=move |_| party_panel.update(|o| *o = !*o) class="rounded-md bg-zinc-800/80 px-3 py-1.5 text-sm text-white transition-colors hover:bg-zinc-700">
                                    {move || if party_panel.get() { "Hide party" } else { "Show party" }}
                                </button>
                            }
                            .into_any()
                        } else if !start_user.get_value().is_empty() {
                            view! {
                                <super::player_party::StartPartyButton
                                    item_id=start_item.get_value()
                                    self_user=start_user.get_value()
                                    on_started=Callback::new(move |(pid, code, host): (String, String, String)| {
                                        party_code.set(code);
                                        party_host.set(Some(host));
                                        party_panel.set(true);
                                        party.id.set(Some(pid));
                                    })
                                />
                            }
                            .into_any()
                        } else {
                            ().into_any()
                        }
                    }}
                </div>
            </div>

            <video
                node_ref=video_ref
                class=video_class
                style=video_style
                playsinline=true
                on:loadedmetadata=on_loaded_metadata
                on:error=on_error
                on:timeupdate=move |_| {
                    last_pos.set_value((v.time(), v.duration()));
                    if !scrubbing.get_value() {
                        current.set(v.time());
                    }
                }
                on:durationchange=move |_| {
                    last_pos.set_value((v.time(), v.duration()));
                    duration.set(v.duration());
                }
                on:play=on_play
                on:pause=on_pause
                on:waiting=move |_| loading.set(true)
                on:canplay=move |_| {
                    loading.set(false);
                    resume_settled();
                }
                on:playing=move |_| {
                    resume_settled();
                }
                on:ended=on_ended
                on:click=move |_| toggle_play()
            >
                <For each=move || tracks.get() key=|t| t.src.clone() let:t>
                    <track kind="subtitles" src=t.src label=t.label srclang=t.lang />
                </For>
            </video>
            <style>{cue_style}</style>

            {move || resume_prompt.get().map(|t| view! {
                <div class="absolute inset-0 z-40 flex items-center justify-center bg-black/60">
                    <div class="rounded-xl bg-zinc-900 border border-zinc-700 p-6 flex flex-col gap-4 max-w-xs w-full mx-4 text-white">
                        <p class="text-base font-semibold">"Resume playback?"</p>
                        <p class="text-sm text-zinc-400">{format!("You were at {}", resume_label(t))}</p>
                        <div class="flex gap-3">
                            <button
                                class="flex-1 rounded-lg bg-primary py-2 text-sm font-medium hover:bg-primary/90 transition-colors"
                                on:click=move |_| {
                                    resume_applied.set_value(true);
                                    v.set_time(t);
                                    resume_target.set_value(Some((t, 0)));
                                    resume_prompt.set(None);
                                }
                            >"Resume"</button>
                            <button
                                class="flex-1 rounded-lg border border-zinc-700 py-2 text-sm font-medium hover:bg-zinc-800 transition-colors"
                                on:click=move |_| {
                                    resume_applied.set_value(true);
                                    resume_prompt.set(None);
                                }
                            >"Restart"</button>
                        </div>
                    </div>
                </div>
            })}

            <Show when=move || loading.get()>
                <div class="absolute inset-0 flex items-center justify-center z-10 pointer-events-none">
                    <div class="h-12 w-12 rounded-full border-4 border-white/20 border-t-white animate-spin" />
                </div>
            </Show>

            <Show when=move || party.id.with(Option::is_some)>
                <super::player_party::ReactionOverlay party=party />
            </Show>
            {move || party.countdown.get().filter(|_| party.id.with(Option::is_some)).map(|ends| view! { <super::player_party::CountdownOverlay ends_at=ends /> })}
            <Show when=move || party.id.with(Option::is_some) && party.waiting_for.with(|w| !w.is_empty())>
                <div class="absolute left-1/2 top-20 z-30 -translate-x-1/2 rounded-lg bg-black/80 px-4 py-2 text-center text-sm text-amber-200">
                    {move || format!("Waiting for {} to buffer…", party.waiting_for.get().join(", "))}
                </div>
            </Show>

            <Show when=move || stats.get() && !loading.get()>
                <div class="absolute top-16 left-4 z-30 bg-black/80 text-white text-xs font-mono p-3 rounded-lg pointer-events-none space-y-1">
                    <div>{move || { let (w, h) = resolution.get(); format!("Resolution: {w}×{h}") }}</div>
                    <div>{move || format!("Quality: {}", quality.with(|q| q.as_ref().map(|q| q.label.clone()).unwrap_or_else(|| "Unknown".into())))}</div>
                    <div>{move || format!("Duration: {}", fmt_time(duration.get()))}</div>
                    <div class="text-zinc-400 text-[10px] mt-1">"Press I to toggle"</div>
                </div>
            </Show>

            <div class=move || bar(false)>
                <input
                    type="range"
                    min="0"
                    max=move || { let d = duration.get(); if d > 0.0 { d } else { 100.0 } }
                    step="0.5"
                    prop:value=move || current.get()
                    on:input=move |ev| {
                        let t: f64 = event_target_value(&ev).parse().unwrap_or(0.0);
                        current.set(t);
                        if party.active() {
                            party.send_intent("seek", ticks_of(t));
                        } else {
                            v.set_time(t);
                        }
                    }
                    on:pointerdown=move |_| scrubbing.set_value(true)
                    on:pointerup=move |_| scrubbing.set_value(false)
                    on:pointercancel=move |_| scrubbing.set_value(false)
                    class="w-full mb-3 h-1.5 accent-white cursor-pointer"
                    aria-label="Seek"
                />
                <div class="flex items-center gap-1 sm:gap-3 min-w-0">
                    <button on:click=move |_| seek_to(v.time() - 10.0) class="text-white p-1.5 shrink-0 hover:text-zinc-300 transition-colors" aria-label="Rewind 10 seconds">{icons::skip_back("h-5 w-5")}</button>
                    <button
                        on:click=move |ev| {
                            #[cfg(feature = "hydrate")]
                            {
                                use wasm_bindgen::JsCast;
                                if let Some(b) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) {
                                    let _ = b.blur();
                                }
                            }
                            let _ = &ev;
                            toggle_play();
                        }
                        class="text-white p-1.5 shrink-0 hover:text-zinc-300 transition-colors"
                        aria-label=move || if playing.get() { "Pause" } else { "Play" }
                    >
                        {move || if playing.get() { icons::pause("h-6 w-6").into_any() } else { icons::play("h-6 w-6").into_any() }}
                    </button>
                    <button on:click=move |_| seek_to(v.time() + 10.0) class="text-white p-1.5 shrink-0 hover:text-zinc-300 transition-colors" aria-label="Skip 10 seconds">{icons::skip_forward("h-5 w-5")}</button>
                    <button on:click=move |_| toggle_mute() class="text-white p-1.5 shrink-0 hover:text-zinc-300 transition-colors" aria-label=move || if muted.get() { "Unmute" } else { "Mute" }>
                        {move || if muted.get() || volume.get() == 0.0 { icons::volume_x("h-5 w-5").into_any() } else { icons::volume2("h-5 w-5").into_any() }}
                    </button>
                    <input
                        type="range"
                        min="0"
                        max="1"
                        step="0.05"
                        prop:value=move || if muted.get() { 0.0 } else { volume.get() }
                        on:input=move |ev| {
                            let vol: f64 = event_target_value(&ev).parse().unwrap_or(1.0);
                            v.set_volume(vol);
                            v.set_muted(vol == 0.0);
                            volume.set(vol);
                            muted.set(vol == 0.0);
                        }
                        class="w-20 h-1 accent-white cursor-pointer hidden sm:block"
                        aria-label="Volume"
                    />
                    <span class="text-white text-xs sm:text-sm tabular-nums ml-0.5 sm:ml-1 select-none whitespace-nowrap shrink-0">
                        {move || format!("{} / {}", fmt_time(current.get()), fmt_time(duration.get()))}
                    </span>
                    <div class="flex-1" />

                    <Show when=move || party.id.with(Option::is_some)>
                        <div class="hidden sm:block"><super::player_party::ReactionBar party=party /></div>
                    </Show>

                    <div class="relative shrink-0">
                        <button
                            on:click=move |_| sub_menu.update(|o| *o = !*o)
                            class=move || format!("p-1.5 shrink-0 transition-colors {}", if active_sub.get() >= 0 { "text-white" } else { "text-zinc-400 hover:text-white" })
                            aria-label="Subtitles"
                        >
                            {icons::captions("h-5 w-5")}
                        </button>
                        <Show when=move || sub_menu.get()>
                            <div class="absolute bottom-9 right-0 bg-zinc-900 border border-zinc-700 rounded-lg py-1 min-w-[10rem] z-40 shadow-xl">
                                <button
                                    on:click=move |_| {
                                        active_sub.set(-1);
                                        sub_menu.set(false);
                                    }
                                    class="flex items-center gap-2 w-full px-3 py-1.5 text-sm text-left hover:bg-zinc-800 transition-colors"
                                >
                                    {move || check(active_sub.get() == -1)}
                                    <span class=move || menu_text(active_sub.get() == -1)>"Off"</span>
                                </button>
                                {move || {
                                    let all = tracks.get();
                                    let later = all.len() as i64 - n_embedded;
                                    all.into_iter().enumerate().map(|(i, t)| {
                                        let i = i as i64;
                                        let heading = if i == 0 && n_embedded > 0 && later > 0 {
                                            Some("Embedded")
                                        } else if i == n_embedded && later > 0 {
                                            Some("Downloaded")
                                        } else {
                                            None
                                        };
                                        let label = if t.label.is_empty() { format!("Track {}", i + 1) } else { t.label.clone() };
                                        let image = !t.extractable;
                                        view! {
                                            {heading.map(|h| view! { <p class="px-3 pt-2 pb-0.5 text-[10px] uppercase tracking-wider text-zinc-500">{h}</p> })}
                                            <button
                                                disabled=image
                                                on:click=move |_| {
                                                    active_sub.set(i);
                                                    sub_menu.set(false);
                                                }
                                                class=format!("flex items-center gap-2 w-full px-3 py-1.5 text-sm text-left transition-colors {}", if image { "opacity-40 cursor-not-allowed" } else { "hover:bg-zinc-800" })
                                            >
                                                {move || check(active_sub.get() == i)}
                                                <span class=move || menu_text(active_sub.get() == i)>{label.clone()}{image.then_some(" (image)")}</span>
                                            </button>
                                        }
                                    }).collect_view()
                                }}
                                <div class="my-1 border-t border-zinc-800" />
                                <button
                                    on:click=move |_| {
                                        sub_search.set(true);
                                        sub_menu.set(false);
                                    }
                                    class="flex items-center gap-2 w-full px-3 py-1.5 text-sm text-left text-zinc-300 hover:bg-zinc-800 transition-colors"
                                >
                                    {icons::search("h-3.5 w-3.5 shrink-0")}"Search online…"
                                </button>
                            </div>
                        </Show>
                    </div>

                    {has_many_audio.then(|| view! {
                        <div class="relative shrink-0">
                            <button on:click=move |_| audio_menu.update(|o| *o = !*o) class="p-1.5 shrink-0 text-zinc-400 hover:text-white transition-colors" aria-label="Audio track">{icons::languages("h-5 w-5")}</button>
                            <Show when=move || audio_menu.get()>
                                <div class="absolute bottom-9 right-0 bg-zinc-900 border border-zinc-700 rounded-lg py-1 min-w-[12rem] z-40 shadow-xl">
                                    {audio_streams.clone().into_iter().map(|a| {
                                        let rel = a.rel_index;
                                        let name = if !a.title.is_empty() { a.title.clone() } else if !a.language.is_empty() { a.language.clone() } else { format!("Track {}", rel + 1) };
                                        let ch = if a.channels >= 6 { " · 5.1" } else if a.channels == 2 { " · 2.0" } else { "" };
                                        view! {
                                            <button on:click=move |_| change_audio(rel) class="flex items-center gap-2 w-full px-3 py-1.5 text-sm text-left hover:bg-zinc-800 transition-colors">
                                                {move || check(audio_rel.get() == rel)}
                                                <span class=move || menu_text(audio_rel.get() == rel)>{format!("{name}{ch}")}</span>
                                            </button>
                                        }
                                    }).collect_view()}
                                </div>
                            </Show>
                        </div>
                    })}

                    {show_quality.then(|| view! { <QualityMenu qualities=quality_list.get_value() current=quality on_change=Callback::new(change_quality) /> })}

                    <button
                        on:click=move |_| tools_open.update(|o| *o = !*o)
                        class=move || format!("p-1 transition-colors {}", if tools_open.get() { "text-white" } else { "text-zinc-400 hover:text-white" })
                        aria-label="Player tools"
                    >
                        {icons::sliders("h-5 w-5")}
                    </button>
                    <button on:click=move |_| toggle_fullscreen(container, v) class="text-white p-1.5 shrink-0 hover:text-zinc-300 transition-colors" aria-label=move || if fullscreen.get() { "Exit fullscreen" } else { "Enter fullscreen" }>
                        {move || if fullscreen.get() { icons::minimize("h-5 w-5").into_any() } else { icons::maximize("h-5 w-5").into_any() }}
                    </button>
                </div>
            </div>

            {move || (countdown_on.get()).then(|| next_ep.get()).flatten().map(|ep| view! {
                <div class="absolute bottom-24 right-6 z-30 bg-black/80 rounded-lg p-4 w-72">
                    <p class="text-xs text-zinc-400 mb-1">"Up Next"</p>
                    <p class="text-sm font-medium text-white mb-3 line-clamp-2">{match &ep.season_episode { Some(se) => format!("{se} · {}", ep.title), None => ep.title.clone() }}</p>
                    <div class="flex items-center gap-2">
                        <button on:click=move |_| play_next() class="flex-1 bg-white text-black text-sm font-medium rounded py-1.5 hover:bg-zinc-200 transition-colors">"Play Now"</button>
                        <button
                            on:click=move |_| {
                                countdown_on.set(false);
                                next_ep.set(None);
                            }
                            class="px-3 text-sm text-zinc-300 hover:text-white transition-colors"
                            aria-label="Cancel autoplay"
                        >
                            {move || format!("{}s", countdown.get())}
                        </button>
                    </div>
                </div>
            })}

            <Show when=move || party.id.with(Option::is_some) && party_panel.get()>
                <div class="absolute right-0 top-0 z-30 flex h-full w-80 max-w-[85vw] flex-col border-l border-zinc-800 bg-zinc-950/95 backdrop-blur">
                    <super::player_party::PartyPanel
                        party=party
                        join_code=Signal::from(party_code)
                        host=Signal::from(party_host)
                        on_leave=Callback::new(move |_| party_leave())
                        on_end=Callback::new(move |_| party_end())
                    />
                    <super::player_party::ChatPanel party=party />
                </div>
            </Show>

            <Show when=move || tools_open.get()>
                <super::player_tools::ToolsPanel
                    v=v
                    current=current
                    duration=duration
                    item_id=tools_item.get_value()
                    item_title=tools_title.get_value()
                    chapters=tools_chapters.get_value()
                    targets=super::player_tools::Targets { aspect, filter, transform, alignment }
                    on_close=Callback::new(move |_| tools_open.set(false))
                />
            </Show>

            <Show when=move || sub_search.get()>
                <SubtitleSearch
                    item_id=item_for_search.clone()
                    default_language=prefs.playback.get_untracked().subtitle_lang
                    on_close=Callback::new(move |_| sub_search.set(false))
                    on_added=Callback::new(move |(want, label, lang): (i64, String, String)| {
                        let existing = extra.with_untracked(|x| x.iter().position(|(w, _, _)| *w == want));
                        match existing {
                            Some(at) => active_sub.set(n_embedded + n_downloaded + at as i64),
                            None => {
                                let at = extra.with_untracked(|x| x.len()) as i64;
                                extra.update(|x| x.push((want, label, lang)));
                                active_sub.set(n_embedded + n_downloaded + at);
                            }
                        }
                        sub_search.set(false);
                        sub_menu.set(false);
                    })
                />
            </Show>

            {move || error.get().map(|msg| view! {
                <div class="absolute inset-0 flex flex-col items-center justify-center z-30 bg-black/90 p-6">
                    <div class="w-full max-w-md bg-zinc-900 rounded-xl border border-zinc-700 p-6 text-center">
                        <div class="mb-4 flex justify-center">{icons::alert_triangle("h-12 w-12 text-red-500")}</div>
                        <h3 class="text-lg font-semibold text-white mb-2">"Unable to play this title"</h3>
                        <p class="text-sm text-zinc-400 mb-6">{msg}</p>
                        <div class="flex flex-col sm:flex-row gap-3 justify-center">
                            <button
                                on:click=move |_| {
                                    error.set(None);
                                    retry.update(|r| *r += 1);
                                }
                                class="px-4 py-2 rounded-lg bg-white text-black text-sm font-medium hover:bg-zinc-200 transition-colors"
                            >"Try Again"</button>
                            <button on:click=move |_| go_back() class="px-4 py-2 rounded-lg bg-zinc-700 text-white text-sm font-medium hover:bg-zinc-600 transition-colors">"Go Back"</button>
                        </div>
                    </div>
                </div>
            })}
        </div>
    }
}

#[component]
fn QualityMenu(
    qualities: Vec<Quality>,
    current: RwSignal<Option<Quality>>,
    on_change: Callback<Quality>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let root = NodeRef::<leptos::html::Div>::new();
    #[cfg(feature = "hydrate")]
    {
        let handle = window_event_listener(leptos::ev::mousedown, move |e| {
            use wasm_bindgen::JsCast;
            if !open.get_untracked() {
                return;
            }
            let target = e.target().and_then(|t| t.dyn_into::<web_sys::Node>().ok());
            if let (Some(r), Some(t)) = (root.get_untracked(), target) {
                if !r.contains(Some(&t)) {
                    open.set(false);
                }
            }
        });
        on_cleanup(move || handle.remove());
    }
    let first = qualities
        .first()
        .map(|q| q.label.clone())
        .unwrap_or_else(|| "—".into());
    let label = move || {
        current
            .with(|c| c.as_ref().map(|q| q.label.clone()))
            .unwrap_or_else(|| first.clone())
    };
    let list = StoredValue::new(qualities);
    view! {
        <div node_ref=root class="relative">
            <button on:click=move |_| open.update(|o| *o = !*o) class="flex items-center gap-1 text-zinc-400 hover:text-white transition-colors p-1" aria-label="Quality settings">
                {icons::settings("h-4 w-4")}
                <span class="text-xs tabular-nums hidden sm:inline">{label}</span>
                {move || if open.get() { icons::chevron_down("h-3 w-3 hidden sm:inline").into_any() } else { icons::chevron_up("h-3 w-3 hidden sm:inline").into_any() }}
            </button>
            <Show when=move || open.get()>
                <div class="absolute bottom-full mb-1 right-0 min-w-[150px] bg-zinc-800 rounded-lg border border-zinc-600 shadow-xl overflow-hidden z-50">
                    {list.get_value().into_iter().map(|q| {
                        let name = q.label.clone();
                        let direct = q.is_direct;
                        let n2 = name.clone();
                        let active = Memo::new(move |_| current.with(|c| c.as_ref().map(|c| c.label == n2).unwrap_or(false)));
                        let active = move || active.get();
                        view! {
                            <button
                                on:click=move |_| {
                                    on_change.run(q.clone());
                                    open.set(false);
                                }
                                class=move || format!("flex items-center gap-2 w-full px-3 py-2 text-sm transition-colors text-left {}", if active() { "text-white font-semibold bg-zinc-700" } else { "text-zinc-300 hover:text-white hover:bg-zinc-700" })
                            >
                                <span class="flex-1">{name.clone()}</span>
                                {direct.then(|| view! { <span class="bg-zinc-600 text-zinc-200 text-xs px-1.5 py-0.5 rounded shrink-0">"Direct"</span> })}
                                {move || (active() && !direct).then(|| icons::check("h-3 w-3 shrink-0"))}
                            </button>
                        }
                    }).collect_view()}
                </div>
            </Show>
        </div>
    }
}

const SUB_LANGUAGES: [(&str, &str); 12] = [
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("nl", "Dutch"),
    ("ru", "Russian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh", "Chinese"),
    ("ar", "Arabic"),
];

/// "Search online…": OpenSubtitles candidates for this title, and adding one as a track.
#[component]
fn SubtitleSearch(
    item_id: String,
    default_language: String,
    on_close: Callback<()>,
    on_added: Callback<(i64, String, String)>,
) -> impl IntoView {
    let initial = if default_language.is_empty() {
        "en".to_owned()
    } else {
        default_language.to_lowercase()
    };
    let language = RwSignal::new(initial.clone());
    let hi = RwSignal::new(false);
    let loading = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let candidates = RwSignal::new(Vec::<Value>::new());
    let searched = RwSignal::new(false);
    let grabbing = RwSignal::new(None::<i64>);
    let added = RwSignal::new(Vec::<i64>::new());
    let notice = RwSignal::new(None::<String>);
    let mut languages: Vec<(String, String)> = SUB_LANGUAGES
        .iter()
        .map(|(c, n)| ((*c).to_owned(), (*n).to_owned()))
        .collect();
    if !SUB_LANGUAGES.iter().any(|(c, _)| *c == initial) {
        languages.insert(0, (initial.clone(), initial.to_uppercase()));
    }
    let id = StoredValue::new(item_id);
    let search = move || {
        loading.set(true);
        error.set(None);
        searched.set(true);
        let url = format!(
            "/api/media/subtitles/search?mediaId={}&language={}&hi={}",
            crate::ui::enc(&id.get_value()),
            crate::ui::enc(&language.get_untracked()),
            if hi.get_untracked() { "1" } else { "0" }
        );
        leptos::task::spawn_local(async move {
            match api::get::<Value>(&url).await {
                Ok(d) => {
                    let list = d["candidates"].as_array().cloned().unwrap_or_default();
                    let none = list.is_empty();
                    let _ = candidates.try_set(list);
                    let _ = notice.try_set(none.then(|| {
                        if d["hasImdb"].as_bool() == Some(true) {
                            "No subtitles found for this language.".into()
                        } else {
                            "No IMDB id for this title — searched by name, no matches.".into()
                        }
                    }));
                }
                Err(e) => {
                    let _ = error.try_set(Some(if e.message.is_empty() {
                        format!("Search failed ({})", e.status)
                    } else {
                        e.message
                    }));
                    let _ = candidates.try_set(Vec::new());
                }
            }
            let _ = loading.try_set(false);
        });
    };
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            search();
        }
    });
    let grab = move |c: Value| {
        let file = c["fileId"].as_i64().unwrap_or(0);
        grabbing.set(Some(file));
        error.set(None);
        let lang = c["language"]
            .as_str()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| language.get_untracked());
        let body = json!({ "mediaId": id.get_value(), "fileId": file, "language": lang, "hi": c["hi"].as_bool().unwrap_or(false), "forced": false });
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/media/subtitles/grab", body).await {
                Ok(d) => {
                    added.update(|a| a.push(file));
                    if let Some(left) = d["remaining"].as_i64().filter(|n| *n >= 0) {
                        notice.set(Some(format!(
                            "Added. {left} OpenSubtitles download(s) left today."
                        )));
                    }
                    on_added.run((
                        d["wantId"].as_i64().unwrap_or(0),
                        d["label"].as_str().unwrap_or_default().to_owned(),
                        d["language"].as_str().unwrap_or_default().to_owned(),
                    ));
                }
                Err(e) => error.set(Some(if e.message.is_empty() {
                    format!("Download failed ({})", e.status)
                } else {
                    e.message
                })),
            }
            let _ = grabbing.try_set(None);
        });
    };
    let select_class =
        "rounded bg-zinc-800 border border-zinc-700 px-2 py-1.5 text-sm text-zinc-100";
    view! {
        <div class="absolute inset-0 z-40 flex items-center justify-center bg-black/70 p-4" on:click=move |_| on_close.run(())>
            <div class="flex max-h-[80vh] w-full max-w-lg flex-col overflow-hidden rounded-xl border border-zinc-700 bg-zinc-900 text-white shadow-2xl" on:click=|e| e.stop_propagation()>
                <div class="flex items-center justify-between border-b border-zinc-800 px-4 py-3">
                    <h2 class="text-sm font-semibold">"Search subtitles"</h2>
                    <button on:click=move |_| on_close.run(()) class="text-zinc-400 hover:text-white transition-colors" aria-label="Close subtitle search">{icons::x("h-5 w-5")}</button>
                </div>
                <div class="flex flex-wrap items-center gap-3 border-b border-zinc-800 px-4 py-3">
                    <label class="flex items-center gap-2 text-sm text-zinc-400">
                        "Language"
                        <select class=select_class on:change=move |ev| language.set(event_target_value(&ev))>
                            {languages.into_iter().map(|(code, name)| { let c2 = code.clone(); view! { <option value=code selected=move || language.get() == c2>{name}</option> } }).collect_view()}
                        </select>
                    </label>
                    <label class="flex items-center gap-2 text-sm text-zinc-300 select-none">
                        <input type="checkbox" bind:checked=hi class="accent-primary" />
                        "Hearing impaired"
                    </label>
                    <button on:click=move |_| search() disabled=move || loading.get() class="ml-auto flex items-center gap-1.5 rounded-lg bg-primary px-3 py-1.5 text-sm font-medium text-white hover:bg-primary/90 disabled:opacity-50 transition-colors">
                        {move || if loading.get() { icons::loader2("h-4 w-4 animate-spin").into_any() } else { icons::search("h-4 w-4").into_any() }}"Search"
                    </button>
                </div>
                <div class="min-h-[8rem] flex-1 overflow-y-auto px-2 py-2">
                    {move || error.get().map(|e| view! { <p class="px-2 py-3 text-sm text-red-400">{e}</p> })}
                    <Show when=move || error.get().is_none() && loading.get() && candidates.with(|c| c.is_empty())>
                        <div class="flex items-center justify-center gap-2 py-10 text-sm text-zinc-400">{icons::loader2("h-4 w-4 animate-spin")}" Searching…"</div>
                    </Show>
                    <Show when=move || error.get().is_none() && !loading.get() && searched.get() && candidates.with(|c| c.is_empty())>
                        <p class="px-2 py-6 text-center text-sm text-zinc-500">{move || notice.get().unwrap_or_else(|| "No results.".into())}</p>
                    </Show>
                    {move || candidates.get().into_iter().map(|c| {
                        let file = c["fileId"].as_i64().unwrap_or(0);
                        let release = c["release"].as_str().unwrap_or_default().to_owned();
                        let uploader = c["uploader"].as_str().unwrap_or_default().to_owned();
                        let downloads = c["downloadCount"].as_i64().unwrap_or(0);
                        let is_added = move || added.with(|a| a.contains(&file));
                        let c2 = c.clone();
                        view! {
                            <div class="flex items-center gap-3 rounded-lg px-2 py-2 hover:bg-zinc-800/60">
                                <div class="min-w-0 flex-1">
                                    <p class="truncate text-sm text-zinc-100" title=release.clone()>{release.clone()}</p>
                                    <p class="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px] text-zinc-500">
                                        <span class="uppercase">{c["language"].as_str().unwrap_or_default().to_owned()}</span>
                                        {(c["hi"].as_bool() == Some(true)).then(|| view! { <span class="text-amber-400">"HI"</span> })}
                                        {(c["fromTrusted"].as_bool() == Some(true)).then(|| view! { <span class="text-emerald-400">"Trusted"</span> })}
                                        <span>{format!("{} dl", crate::pages::library::thousands(downloads))}</span>
                                        {(!uploader.is_empty()).then(|| view! { <span class="truncate">{format!("· {uploader}")}</span> })}
                                    </p>
                                </div>
                                <button
                                    on:click=move |_| grab(c2.clone())
                                    disabled=move || is_added() || grabbing.get().is_some()
                                    class=move || format!("flex shrink-0 items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs font-medium transition-colors {}", if is_added() { "bg-emerald-600/20 text-emerald-400" } else { "bg-zinc-700 text-white hover:bg-zinc-600 disabled:opacity-50" })
                                >
                                    {move || if is_added() {
                                        view! { {icons::check("h-3.5 w-3.5")}" Added" }.into_any()
                                    } else if grabbing.get() == Some(file) {
                                        view! { {icons::loader2("h-3.5 w-3.5 animate-spin")}" Adding" }.into_any()
                                    } else {
                                        view! { {icons::download("h-3.5 w-3.5")}" Add" }.into_any()
                                    }}
                                </button>
                            </div>
                        }
                    }).collect_view()}
                </div>
                {move || notice.get().filter(|_| candidates.with(|c| !c.is_empty())).map(|n| view! { <p class="border-t border-zinc-800 px-4 py-2 text-[11px] text-zinc-500">{n}</p> })}
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(fmt_time(0.0), "00:00");
        assert_eq!(fmt_time(75.9), "01:15");
        assert_eq!(fmt_time(3725.0), "1:02:05");
        assert_eq!(fmt_time(f64::NAN), "00:00");
        assert_eq!(resume_label(95.0), "01:35");
        assert_eq!(resume_label(3725.0), "01:02:05");
    }

    #[test]
    fn aspect_and_urls() {
        assert_eq!(detect_aspect(1920, 1080), "16:9");
        assert_eq!(detect_aspect(1436, 1080), "4:3");
        assert_eq!(detect_aspect(0, 0), "auto");
        assert_eq!(height_cap("/api/media/hls/x/a0h720/master.m3u8"), "h720");
        assert_eq!(height_cap("/api/media/hls/x/a2/master.m3u8"), "");
        assert_eq!(height_cap("/api/media/stream/x"), "");
        assert_eq!(
            with_hw_accel("/api/media/hls/x/a0/master.m3u8", "software"),
            "/api/media/hls/x/a0/master.m3u8?hw=software"
        );
        assert_eq!(
            with_hw_accel("/api/media/stream/x", "software"),
            "/api/media/stream/x"
        );
    }

    #[test]
    fn track_preferences() {
        let audio = vec![
            AudioStream {
                rel_index: 0,
                language: "jpn".into(),
                ..Default::default()
            },
            AudioStream {
                rel_index: 1,
                language: "eng".into(),
                ..Default::default()
            },
        ];
        assert_eq!(preferred_audio_rel(&audio, "en", 0), 1);
        assert_eq!(preferred_audio_rel(&audio, "", 0), 0);
        assert_eq!(preferred_audio_rel(&audio, "fr", 0), 0);
        let t = |l: &str, title: &str, forced: bool, ok: bool, def: bool| {
            (l.to_owned(), title.to_owned(), forced, ok, def)
        };
        let subs = vec![
            t("eng", "Signs & Songs", false, true, false),
            t("eng", "Full", false, false, false),
            t("eng", "Dialogue", false, true, false),
            t("eng", "Dialogue 2", false, true, true),
        ];
        assert_eq!(preferred_sub_index(&subs, "en"), 3);
        assert_eq!(preferred_sub_index(&subs[..3], "en"), 2);
        assert_eq!(preferred_sub_index(&subs[..1], "en"), 0);
        assert_eq!(preferred_sub_index(&subs, ""), -1);
        assert_eq!(preferred_sub_index(&subs, "ja"), -1);
    }

    #[test]
    fn titles() {
        let mut p = Playback {
            item_title: "Ep".into(),
            ..Default::default()
        };
        assert_eq!(p.display_title(), "Ep");
        p.series_title = Some("Show".into());
        p.season_episode = Some("S01 E02".into());
        assert_eq!(p.display_title(), "Show · S01 E02 · Ep");
    }
}
