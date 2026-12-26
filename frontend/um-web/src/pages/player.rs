//! `/watch/{id}` and `/play/{id}` (the same player; `/play` also sends a series id to its page):
//! the full-screen video player.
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
use leptos_router::hooks::{use_navigate, use_params_map};
use serde::Deserialize;
use serde_json::{json, Value};

use super::native_play::{self, ways, Way};

use crate::{
    api,
    dialog::{close_outside, focus_trap},
    icons,
    prefs::use_prefs,
};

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
    /// Where the opening is, in seconds, when the server knows.
    pub intro_start: Option<f64>,
    pub intro_end: Option<f64>,
    pub video_codec: Option<String>,
    pub native_width: i64,
    pub native_height: i64,
    pub available_qualities: Vec<Quality>,
    pub downloaded_subtitles: Option<Vec<DownloadedSub>>,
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

/// The picture's box for an Aspect Ratio button: the largest of that shape the screen holds, in the
/// middle, filled by the picture (what does not fit the shape is cut off). `auto` shows all of the
/// picture. Written without `min()` or `aspect-ratio`, which older TVs do not have.
fn aspect_css(mode: &str) -> String {
    let ratio = mode.split_once(':').and_then(|(w, h)| {
        let (w, h) = (w.parse::<f64>().ok()?, h.parse::<f64>().ok()?);
        (w > 0.0 && h > 0.0).then_some(w / h)
    });
    let Some(r) = ratio else {
        return "width: 100%; height: 100%; object-fit: contain;".into();
    };
    // `dvh` where it is known: on a phone `vh` counts the part under the address bar.
    let wide = 100.0 * r;
    let high = 100.0 / r;
    format!(
        "position: absolute; top: 0; right: 0; bottom: 0; left: 0; margin: auto; \
         object-fit: cover; width: 100vw; height: {high:.3}vw; \
         max-width: {wide:.3}vh; max-width: {wide:.3}dvh; max-height: 100vh; max-height: 100dvh;"
    )
}

/// Whether `t` is in the opening, with enough of it left to be worth a button.
fn in_intro(t: f64, start: f64, end: f64) -> bool {
    t >= start && t < end - 2.0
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

/// The address for one of the installed apps' ways of playing, and whether it is HLS. `None` for
/// the server's own choice.
fn way_address(id: &str, way: Way, rel: i64) -> Option<(String, bool)> {
    match way {
        Way::Stored | Way::Native => Some((format!("/api/media/stream/{id}"), false)),
        Way::KeepPicture => Some((format!("/api/media/hls/{id}/a{rel}v/master.m3u8"), true)),
        Way::Convert => None,
    }
}

/// The address of audio track `rel` at the chosen quality, and whether it is HLS. The addresses
/// the server gives are all for its default audio track, so any other is asked for by number, at
/// the same height limit.
fn stream_for(d: &Playback, quality: Option<&Quality>, rel: i64) -> (String, bool) {
    if rel != d.server_default_audio_rel() {
        let cap = quality
            .map(|q| height_cap(&q.stream_url))
            .unwrap_or_default();
        return (
            format!("/api/media/hls/{}/a{rel}{cap}/master.m3u8", d.item_id),
            true,
        );
    }
    match quality {
        Some(q) => (q.stream_url.clone(), q.is_hls),
        None => (d.stream_url.clone(), d.is_hls),
    }
}

/// Part of every subtitle address, so a browser asks again rather than use a copy kept from before
/// the cues changed. Raise it with um-media's `CUES_VERSION`.
const CUES_VERSION: u32 = 4;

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
    // The file's default track first, when it is in that language: it needs no conversion, and an
    // earlier one is often a commentary.
    streams
        .iter()
        .filter(|a| language_matches(&a.language, pref))
        .min_by_key(|a| a.rel_index != fallback)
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

/// The subtitle track after `cur` (`-1` is off) that can be shown, going round through off.
#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
fn next_sub(usable: &[bool], cur: i64) -> i64 {
    ((cur + 1).max(0)..usable.len() as i64)
        .find(|i| usable[*i as usize])
        .unwrap_or(-1)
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
        self.0.try_get_untracked().flatten()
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
    /// Show text track `i` and turn the rest off (`-1` for all). Off rather than hidden: the browser
    /// fetches the text of a hidden track, and each embedded one is a separate job for the server.
    pub fn show_track(&self, i: i64) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            let Some(list) = v.text_tracks() else { return };
            for n in 0..list.length() {
                if let Some(t) = list.get(n) {
                    t.set_mode(if n as i64 == i {
                        web_sys::TextTrackMode::Showing
                    } else {
                        web_sys::TextTrackMode::Disabled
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
    /// Set the speed, for this stream and any the element is given after it: loading a stream puts
    /// the speed back to the element's default one.
    pub fn set_rate(&self, r: f64) {
        #[cfg(feature = "hydrate")]
        if let Some(v) = self.el() {
            v.set_default_playback_rate(r);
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

    /// Whether hls.js is feeding the video.
    pub fn live() -> bool {
        CURRENT.with(|c| c.borrow().is_some())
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

/// Take the keyboard's focus off a control, so the next key is the player's.
#[allow(unused_variables)]
fn blur(target: Option<leptos::web_sys::EventTarget>) {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::JsCast;
        if let Some(el) = target.and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = el.blur();
        }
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
fn toggle_fullscreen(video: V) {
    #[cfg(feature = "hydrate")]
    {
        let orientation = js::get(&js::window(), "screen").and_then(|s| js::get(&s, "orientation"));
        if !is_fullscreen() {
            // The whole page rather than the player's own box, which is gone when the next episode
            // starts and would take full screen with it.
            let Some(el) = js::get(&js::document(), "documentElement") else {
                return;
            };
            let entered = js::call(&el, "requestFullscreen", &[]);
            leptos::task::spawn_local(async move {
                use wasm_bindgen::JsCast;
                let entered = match entered.map(|p| p.dyn_into::<js_sys::Promise>()) {
                    Some(Ok(p)) => wasm_bindgen_futures::JsFuture::from(p).await.is_ok(),
                    Some(Err(_)) => true, // an older browser: no promise, but it was asked
                    None => false,
                };
                if !entered {
                    // An iPhone lets only the video itself fill the screen.
                    if let Some(v) = video.el() {
                        js::call(&v.into(), "webkitEnterFullscreen", &[]);
                    }
                }
                // Refused unless the page is already full screen, so not before the wait.
                if let Some(o) = orientation {
                    js::quiet(js::call(&o, "lock", &["landscape".into()]));
                }
            });
        } else {
            exit_fullscreen();
        }
    }
}

/// Full screen inside the Android app only fills its window, under the clock and signal icons, so
/// the app (`MainActivity.kt`) is told to hide them. Anywhere else there is nobody to tell.
#[cfg(feature = "hydrate")]
pub fn tell_shell() {
    if let Some(shell) = js::get(&js::window(), "UnifiedShell") {
        js::call(&shell, "setFullscreen", &[is_fullscreen().into()]);
    }
}

fn exit_fullscreen() {
    unlock_orientation();
    #[cfg(feature = "hydrate")]
    {
        let doc = js::document();
        if js::get(&doc, "fullscreenElement").is_some() {
            js::quiet(js::call(&doc, "exitFullscreen", &[]));
        } else if js::get(&doc, "webkitFullscreenElement").is_some() {
            js::call(&doc, "webkitExitFullscreen", &[]);
        }
    }
}

thread_local! {
    /// How many player pages are on screen: 0 or 1, and 2 for a moment between two of them.
    static PLAYERS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The volume and mute of the last player, for the next episode's.
    static VOLUME: std::cell::Cell<(f64, bool)> = const { std::cell::Cell::new((1.0, false)) };
}

fn unlock_orientation() {
    #[cfg(feature = "hydrate")]
    if let Some(o) = js::get(&js::window(), "screen").and_then(|s| js::get(&s, "orientation")) {
        js::call(&o, "unlock", &[]);
    }
}

/// Go back a page; false when this is the first one (a link opened in a new window).
fn history_back() -> bool {
    #[cfg(feature = "hydrate")]
    if let Some(h) = js::get(&js::window(), "history") {
        if js::get(&h, "length").and_then(|n| n.as_f64()) > Some(1.0) {
            js::call(&h, "back", &[]);
            return true;
        }
    }
    false
}

/// Send a JSON body as the page goes away, when an ordinary request would be dropped.
#[cfg(feature = "hydrate")]
fn send_beacon(url: &str, body: &Value) {
    if let Some(n) = js::get(&js::window(), "navigator") {
        js::call(
            &n,
            "sendBeacon",
            &[url.into(), body.to_string().as_str().into()],
        );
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
    view! { <PlayerPage series_redirect=false /> }
}

#[component]
pub fn Play() -> impl IntoView {
    view! { <PlayerPage series_redirect=true /> }
}

#[component]
fn PlayerPage(series_redirect: bool) -> impl IntoView {
    let params = use_params_map();
    let data = RwSignal::new(None::<Playback>);
    // Why there is nothing to play, once that is known.
    let failed = RwSignal::new(None::<u16>);
    let again = RwSignal::new(0u32);
    // Leaving the player leaves full screen; going on to another title does not.
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            PLAYERS.with(|n| n.set(n.get() + 1));
        }
    });
    on_cleanup(move || {
        PLAYERS.with(|n| n.set(n.get().saturating_sub(1)));
        crate::browser::after(300, || {
            if PLAYERS.with(|n| n.get()) == 0 {
                exit_fullscreen();
            }
        });
    });
    let goto = RwSignal::new(None::<String>);
    {
        let navigate = use_navigate();
        Effect::new(move |_| {
            if let Some(url) = goto.get() {
                navigate(&url, Default::default());
            }
        });
    }
    let asked = StoredValue::new(0u64);
    Effect::new(move |_| {
        let id = params.read().get("id").unwrap_or_default();
        let _ = again.get();
        data.set(None);
        failed.set(None);
        let turn = asked.try_update_value(|n| {
            *n += 1;
            *n
        });
        // An answer for a title that has since been left must not replace the one on screen.
        let current = move || asked.try_get_value() == turn;
        leptos::task::spawn_local(async move {
            let answer = api::get::<Playback>(&format!(
                "/api/media/items/{}/playback",
                crate::ui::enc(&id)
            ))
            .await;
            if !current() {
                return;
            }
            match answer {
                Ok(d) => {
                    let _ = data.try_set(Some(d));
                }
                Err(e) => {
                    // /play/{series} goes to the series page, as the reference's did.
                    if series_redirect && e.status == 404 {
                        if let Ok(item) =
                            api::get::<Value>(&format!("/api/media/items/{}", crate::ui::enc(&id)))
                                .await
                        {
                            if current()
                                && (item["type"].as_str() == Some("series")
                                    || item["item"]["type"].as_str() == Some("series"))
                            {
                                let _ = goto.try_set(Some(format!("/browse/{id}")));
                                return;
                            }
                        }
                    }
                    if current() {
                        let _ = failed.try_set(Some(e.status));
                    }
                }
            }
        });
    });
    let title = move || {
        data.with(|d| {
            d.as_ref()
                .map(|d| format!("{} — Unified Media", d.display_title()))
                .unwrap_or_else(|| "Watch — Unified Media".into())
        })
    };
    view! {
        <Title text=title />
        <div class="fixed inset-0 bg-black">
            {move || {
                if let Some(status) = failed.get() {
                    let message = match status {
                        404 => "This title could not be found.",
                        401 | 403 => "You need to sign in to watch this.",
                        _ => "This title could not be loaded. Check your connection and try again.",
                    };
                    return view! {
                        <div class="flex h-full flex-col items-center justify-center gap-4 p-6 text-center text-white">
                            <p class="text-lg font-semibold">{message}</p>
                            {(status != 404).then(|| view! {
                                <button on:click=move |_| again.update(|n| *n += 1) class="rounded-lg bg-white px-4 py-2 text-sm font-medium text-black hover:bg-zinc-200">"Try Again"</button>
                            })}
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
                    Some(d) => view! { <VideoPlayer data=d /> }.into_any(),
                }
            }}
        </div>
    }
}

// ---------------------------------------------------------------------------
// The player
// ---------------------------------------------------------------------------

#[component]
pub fn VideoPlayer(data: Playback) -> impl IntoView {
    let prefs = use_prefs();
    let video_ref = NodeRef::<leptos::html::Video>::new();
    let v = V(video_ref);
    let item_id = data.item_id.clone();
    let server_audio_rel = data.server_default_audio_rel();
    let qualities = data.available_qualities.clone();
    let resume_seconds = data.resume_position_ticks as f64 / 10_000_000.0;
    let d = StoredValue::new(data.clone());

    // Navigation is done by an effect that owns the navigate function.
    let goto = RwSignal::new(None::<String>);
    {
        let navigate = use_navigate();
        Effect::new(move |_| {
            if let Some(url) = goto.get() {
                // In place of this page, so Back from the next episode (or the dashboard at the
                // end) does not start the one that just finished again.
                navigate(
                    &url,
                    leptos_router::NavigateOptions {
                        replace: true,
                        ..Default::default()
                    },
                );
            }
        });
    }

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
    let rate = RwSignal::new(1.0f64);
    let sub_delay = RwSignal::new(0i64);
    let tools_item = StoredValue::new(item_id.clone());
    // Counts the times the subtitle tracks were emptied. hls.js does that to every track when it
    // takes hold of the video and again when it lets go, the first stream included, so each time
    // the player gets new `<track>` elements, which load their text again.
    let track_set = RwSignal::new(0u32);
    let aspect = RwSignal::new("auto".to_owned());
    // In the installed apps: the ways this device can play the file, best first, and the one in use.
    // Everywhere else the only one is the server's choice.
    let ways_for = move |rel: i64| {
        d.with_value(|d| {
            let sound = d.audio_streams.iter().find(|a| a.rel_index == rel);
            ways(
                native_play::device(
                    d.video_codec.as_deref().unwrap_or_default(),
                    sound.map(|a| a.codec.as_str()).unwrap_or_default(),
                ),
                rel,
            )
        })
    };
    let way = StoredValue::new(ways_for(server_audio_rel));
    // Counts the times a way of playing turned out not to work.
    let way_failed = RwSignal::new(0u32);
    // The file as stored comes first in the menu when the app can play it.
    let mut qualities = qualities;
    if way.with_value(|w| w[0] != Way::Convert) {
        qualities.sort_by_key(|q| !q.is_direct);
    }
    let converted = StoredValue::new(qualities.iter().find(|q| !q.is_direct).cloned());
    let quality = RwSignal::new(qualities.first().cloned());
    // How the chosen quality is played: only the stored file has more than one way.
    let way_now = move || {
        let stored = quality.with_untracked(|q| q.as_ref().is_some_and(|q| q.is_direct));
        way.with_value(|w| w.first().copied().filter(|_| stored))
            .unwrap_or(Way::Convert)
    };
    let (first_url, first_hls) = d.with_value(|d| {
        way_address(&d.item_id, way_now(), server_audio_rel)
            .unwrap_or_else(|| (d.stream_url.clone(), d.is_hls))
    });
    let active_url = RwSignal::new(first_url);
    let active_hls = RwSignal::new(first_hls);
    let active_sub = RwSignal::new(-1i64);
    let sub_menu = RwSignal::new(false);
    let sub_search = RwSignal::new(false);
    // Added this session: want id, label, language, and when, which makes a second pick for the same
    // want a new address, not the text the browser already has.
    let extra = RwSignal::new(Vec::<(i64, String, String, i64)>::new());
    // The addresses of subtitle tracks that would not load.
    let failed_subs = RwSignal::new(Vec::<String>::new());
    let quality_menu = RwSignal::new(false);
    let ab_loop = super::player_tools::AbLoopState::new(v, current);
    let sound = super::player_tools::Sound::new(v);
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
    // Where the last "stopped" report was, so one stop is not counted as two plays.
    let last_stop = StoredValue::new(None::<i64>);
    // When picture or sound decoding was last recovered, and how many times running.
    let recovered = StoredValue::new((0.0f64, 0u8));
    // This touch only brings the controls back.
    let waking_tap = StoredValue::new(false);
    let ended = StoredValue::new(false);
    let scrubbing = StoredValue::new(false);
    let hide_gen = StoredValue::new(0u64);
    let progress_gen = StoredValue::new(0u64);
    let stream_gen = StoredValue::new(0u64);

    // The last position and length the element reported. Leaving the page reports where the viewer
    // stopped after the element is already gone, so it reads these instead.
    let last_pos = StoredValue::new((0.0f64, 0.0f64));
    let now = move || {
        let last = last_pos.try_get_value().unwrap_or_default();
        // Between two streams the element is at 0:00; the viewer is where the next one will start.
        if let Some(t) = pending_seek.try_get_value().flatten() {
            return (t, last.1);
        }
        if v.present() {
            (v.time(), v.duration())
        } else {
            last
        }
    };
    let moved = move || {
        if !is_alive() {
            return;
        }
        let dur = v.duration();
        last_pos.update_value(|p| *p = (v.time(), if dur > 0.0 { dur } else { p.1 }));
    };
    // There is a saved spot and playback has not been sent to it (or away from it) yet. The element
    // says it is playing, at 0:00, before the jump can be made.
    let unplaced = move || resume_seconds > 30.0 && !resume_applied.try_get_value().unwrap_or(true);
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
        if unplaced() || pending_seek.try_get_value().flatten().is_some() {
            return false;
        }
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
    // The "stopped" report, or `None` when there is nothing to say.
    let stop_body = move || -> Option<Value> {
        progress_gen.try_update_value(|g| *g += 1);
        let (time, dur) = now();
        if unplaced()
            || resume_target
                .try_get_value()
                .flatten()
                .is_some_and(|(t, _)| time < t - 5.0)
        {
            return None; // left before the resume jump landed: keep the saved spot
        }
        let t = (time * 10_000_000.0).round() as i64;
        if last_stop.try_get_value().flatten() == Some(t) {
            return None;
        }
        last_stop.try_set_value(Some(t));
        let remaining = if dur > 0.0 { (dur - time) / dur } else { 1.0 };
        let id = id_progress.try_get_value().unwrap_or_default();
        Some(json!({ "mediaId": id, "positionTicks": t, "played": remaining < 0.05 }))
    };
    let report_stop = move || {
        if let Some(body) = stop_body() {
            post_progress(body);
        }
    };
    // Leaving the page (not unloading it) also reports where the viewer stopped. This has to come
    // before the clean-up that takes the stream away, which puts the element back at 0:00.
    on_cleanup(move || {
        if started.try_get_value().unwrap_or(false) {
            report_stop();
        }
    });
    // Hold the viewer's place for the next stream to start at.
    let keep_place = move || {
        if unplaced() || pending_seek.get_value().is_some() {
            return;
        }
        let place = resume_target.get_value().map(|(t, _)| t).or_else(|| {
            let t = v.time();
            let t = if t > 0.0 { t } else { last_pos.get_value().0 };
            (started.get_value() || t > 0.0).then_some(t)
        });
        pending_seek.set_value(place);
    };

    let show_controls = move || {
        controls.set(true);
        let gen = hide_gen.try_update_value(|g| {
            *g += 1;
            *g
        });
        leptos::task::spawn_local(async move {
            loop {
                crate::browser::sleep(3000).await;
                if !is_alive() || hide_gen.try_get_value() != gen {
                    return;
                }
                // Not while paused, or out from under an open menu.
                let held = v.paused()
                    || sub_menu.get_untracked()
                    || audio_menu.get_untracked()
                    || quality_menu.get_untracked();
                if !held {
                    controls.set(false);
                    return;
                }
            }
        });
    };

    // Decoding failed: start the decoder again where it was, unless that is not helping.
    #[cfg_attr(not(feature = "hydrate"), allow(unused_variables))]
    let recover = move |details: &str| {
        let (at, times) = recovered.get_value();
        let clock = crate::ui::now_ms() as f64;
        if clock - at < 500.0 && times > 0 {
            return; // the element and hls.js both reported the same failure
        }
        let times = if clock - at < 30_000.0 { times + 1 } else { 1 };
        recovered.set_value((clock, times));
        if times > 2 || details == "manifestIncompatibleCodecsError" {
            loading.set(false);
            error.set(Some(
                "Video decoding failed. The file may use an unsupported codec.".into(),
            ));
            return;
        }
        #[cfg(feature = "hydrate")]
        {
            let paused = v.paused();
            keep_place();
            hls::with(|h| {
                js::call(h, "recoverMediaError", &[]);
            });
            track_set.update(|n| *n += 1);
            if !paused {
                v.play(|| {});
            }
        }
    };

    // Saved settings and the last player's volume, before the first stream.
    Effect::new(move |done: Option<()>| {
        if done.is_some() {
            return;
        }
        let (vol, mute) = VOLUME.with(|x| x.get());
        v.set_volume(vol);
        v.set_muted(mute);
        volume.set(vol);
        muted.set(mute);
        super::player_tools::restore(v, rate, filter, transform, alignment);
        sub_delay.set(super::player_tools::saved_delay(&tools_item.get_value()));
        sound.load();
    });
    Effect::new(move |before: Option<()>| {
        let now = (volume.get(), muted.get());
        if before.is_some() {
            VOLUME.with(|x| x.set(now));
        }
    });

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
            if gen > Some(1) {
                track_set.update(|n| *n += 1);
            }
            native_play::mark(v, way_now(), audio_rel.get_untracked());
            v.set_src(&url);
            loading.set(false);
            v.play(move || {
                let _ = playing.try_set(!v.paused());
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
                            let _ = playing.try_set(!v.paused());
                        });
                    };
                    let on_error = move |e: hls::HlsError| {
                        if !e.fatal || !is_alive() {
                            return;
                        }
                        leptos::logging::error!("[HLS] {} {} {:?}", e.kind, e.details, e.code);
                        if e.kind != "networkError" && way_now() == Way::KeepPicture {
                            way_failed.update(|n| *n += 1);
                            return;
                        }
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
                            recover(&e.details);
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
                    track_set.update(|n| *n += 1);
                }
                _ if v.can_play_native_hls() => {
                    v.set_src(&src);
                    track_set.update(|n| *n += 1);
                    loading.set(false);
                    v.play(move || {
                        let _ = playing.try_set(!v.paused());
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
    // Let go of a file the browser is still downloading (and, on a TV, of its one decoder) rather
    // than leave that to the garbage collector.
    #[cfg(feature = "hydrate")]
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            if let Some(el) = v.el() {
                let el = send_wrapper::SendWrapper::new(el);
                on_cleanup(move || {
                    let el = el.take();
                    crate::browser::after(0, move || {
                        let _ = el.pause();
                        let _ = el.remove_attribute("src");
                        el.load();
                    });
                });
            }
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
            // Not in an app that can play the file as it is: a smaller one means converting it.
            if way_now() == Way::Convert && screen_h > 0.0 && screen_h < native_h as f64 * 0.75 {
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

    // Start the stream for the chosen quality and audio track where the viewer is now. Before
    // anything has played that is nowhere, unless the resume jump has already landed.
    let switch_stream = move || {
        keep_place();
        let (url, is_hls) = d.with_value(|d| {
            let rel = audio_rel.get_untracked();
            way_address(&d.item_id, way_now(), rel)
                .unwrap_or_else(|| quality.with_untracked(|q| stream_for(d, q.as_ref(), rel)))
        });
        active_hls.set(is_hls);
        active_url.set(url);
        retry.update(|r| *r += 1);
    };
    // The device could not play it that way after all: the next one, from the same place.
    Effect::new(move |seen: Option<u32>| {
        let n = way_failed.get();
        if seen.is_some_and(|seen| seen != n) && way.with_value(|w| w.len() > 1) {
            way.update_value(|w| {
                w.remove(0);
            });
            if way_now() == Way::Convert {
                // The menu says what is on.
                quality.set(converted.get_value());
            }
            loading.set(true);
            switch_stream();
        }
        n
    });
    let change_quality = move |q: Quality| {
        if quality.with_untracked(|now| now.as_ref() == Some(&q)) {
            return;
        }
        quality.set(Some(q));
        switch_stream();
    };
    let change_audio = move |rel: i64| {
        if rel == audio_rel.get_untracked() {
            audio_menu.set(false);
            return;
        }
        audio_rel.set(rel);
        audio_menu.set(false);
        let was = way_now();
        way.set_value(ways_for(rel));
        // The TV switches the sound of the file it is playing, without starting it again.
        if was == Way::Stored
            && way_now() == Way::Stored
            && native_play::pick_sound(v, rel, d.with_value(|d| d.audio_streams.len()))
        {
            return;
        }
        switch_stream();
    };

    // The subtitle tracks, in menu order.
    let embedded: Vec<Track> = data
        .subtitle_streams
        .iter()
        .map(|s| Track {
            src: format!(
                "/api/media/subtitles/embedded/{}/{}?v={CUES_VERSION}",
                data.item_id, s.index
            ),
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
            src: format!(
                "/api/media/subtitles/{}/{}?v={CUES_VERSION}",
                data.item_id, s.index
            ),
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
            all.extend(x.iter().map(|(want, label, lang, at)| Track {
                src: format!("/api/media/subtitles/want/{want}?v={at}-{CUES_VERSION}"),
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
        track_set.with(|_| ());
        // After the `<track>` elements for a new list are in the DOM.
        crate::browser::after(0, move || {
            if is_alive() {
                v.show_track(i);
                // The delay may have changed while this track was off.
                super::player_tools::shift_cues(v, sub_delay.get_untracked());
            }
        });
    });

    let choose_sub = move |i: i64| {
        // One that would not load gets another go.
        let src = tracks.with_untracked(|t| t.get(i as usize).map(|t| t.src.clone()));
        if src.is_some_and(|s| failed_subs.with_untracked(|f| f.contains(&s))) {
            failed_subs.set(Vec::new());
            track_set.update(|n| *n += 1);
        }
        active_sub.set(i);
    };
    let sub_failed = move |set: u32, src: &str| {
        if !is_alive() || set != track_set.get_untracked() {
            return;
        }
        failed_subs.update(|f| f.push(src.to_owned()));
        let shown = active_sub.get_untracked();
        if tracks.with_untracked(|t| t.get(shown as usize).is_some_and(|t| t.src == src)) {
            active_sub.set(-1);
        }
    };

    let toggle_play = move || {
        if v.paused() {
            v.play(|| {});
        } else {
            v.pause();
        }
    };
    let seek_to = move |t: f64| {
        if pending_seek.get_value().is_some() {
            return; // between two streams there is nothing to move
        }
        resume_target.set_value(None);
        let t = t.clamp(0.0, v.duration().max(0.0));
        v.set_time(t);
        current.set(t);
    };
    // The Skip Intro button, up for as long as the opening plays.
    let intro = data.intro_start.zip(data.intro_end);
    let intro_on = Memo::new(move |_| {
        let t = current.get();
        intro.is_some_and(|(start, end)| in_intro(t, start, end))
    });
    let intro_skipping = RwSignal::new(false);
    // A stream still being converted is only as long as what is ready, so a press can come before
    // the end of the opening does. It is kept, and the jump is made once there is somewhere to land.
    let skip_when_ready = move || {
        if !intro_skipping.get_untracked() {
            return;
        }
        let Some((_, end)) = intro.filter(|_| intro_on.get_untracked()) else {
            intro_skipping.set(false); // played or moved out of it meanwhile
            return;
        };
        if pending_seek.get_value().is_none() && v.duration() > end {
            intro_skipping.set(false);
            seek_to(end);
        }
    };
    let press_skip_intro = move || {
        intro_skipping.set(true);
        skip_when_ready();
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
    let next_url = StoredValue::new(data.series_id.as_ref().map(|_| {
        // Asked for by the episode, whatever the address says.
        format!(
            "/api/media/series/{}/next-episode",
            crate::ui::enc(&item_id)
        )
    }));
    // The N key: the next episode now, wherever this one is.
    #[cfg_attr(not(feature = "hydrate"), allow(unused_variables))]
    let skip_to_next = move || {
        if next_ep.with_untracked(Option::is_some) {
            play_next();
            return;
        }
        let Some(url) = next_url.get_value() else {
            return;
        };
        leptos::task::spawn_local(async move {
            if let Ok(Some(ep)) = api::get::<Option<NextEpisode>>(&url).await {
                let _ = goto.try_set(Some(format!("/watch/{}", ep.id)));
            }
        });
    };
    let resume_at = move |t: f64| {
        resume_applied.set_value(true);
        v.set_time(t);
        resume_target.set_value(Some((t, 0)));
        resume_prompt.set(None);
        v.play(|| {});
    };
    // Leaving reports where the viewer stopped as the player is taken down, below.
    let go_back = move || {
        if !history_back() {
            goto.set(Some("/".to_string()));
        }
    };

    // Keyboard shortcuts (the same keys as Settings → Shortcuts).
    #[cfg(feature = "hydrate")]
    {
        let handle = window_event_listener(leptos::ev::keydown, move |e| {
            use wasm_bindgen::JsCast;
            let target = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok());
            let key = e.key();
            // The browser's own shortcuts: find in page, the address bar, back.
            if e.ctrl_key() || e.meta_key() || e.alt_key() {
                return;
            }
            // Typing, or working a box over the video (Space presses its button). A slider only
            // takes the keys that move it.
            if target.is_some_and(|el| {
                let slider = el.get_attribute("type").as_deref() == Some("range");
                match el.tag_name().as_str() {
                    "INPUT" if slider => key.starts_with("Arrow"),
                    "INPUT" | "TEXTAREA" | "SELECT" => true,
                    _ => matches!(el.closest("[role=dialog]"), Ok(Some(_))),
                }
            }) {
                return;
            }
            let handled = match key.as_str() {
                " " | "k" | "K" => {
                    toggle_play();
                    true
                }
                "f" | "F" => {
                    toggle_fullscreen(v);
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
                    if v.paused() {
                        v.set_time((v.time() - 1.0 / 24.0).max(0.0));
                    }
                    true
                }
                "." => {
                    v.pause();
                    v.set_time((v.time() + 1.0 / 24.0).min(v.duration()));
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
                    let usable: Vec<bool> = failed_subs.with_untracked(|f| {
                        tracks.with_untracked(|t| {
                            t.iter()
                                .map(|t| t.extractable && !f.contains(&t.src))
                                .collect()
                        })
                    });
                    active_sub.set(next_sub(&usable, active_sub.get_untracked()));
                    true
                }
                "n" | "N" => {
                    skip_to_next();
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
        // `pagehide` rather than `beforeunload`, which phones do not send.
        let unload = window_event_listener_untyped("pagehide", move |_| {
            if started.get_value() {
                if let Some(body) = stop_body() {
                    send_beacon("/api/media/progress", &body);
                }
            }
        });
        on_cleanup(move || {
            fs.remove();
            wfs.remove();
            unload.remove();
        });
    }
    // The element still sends events after the player is gone (it is paused as it leaves the page),
    // so every handler below checks first.
    let on_loaded_metadata = move |_| {
        if !is_alive() {
            return;
        }
        resolution.set(v.size());
        rate.set(v.rate());
        if way_now() == Way::Stored
            && !native_play::pick_sound(
                v,
                audio_rel.get_untracked(),
                d.with_value(|d| d.audio_streams.len()),
            )
        {
            way_failed.update(|n| *n += 1);
            return;
        }
        if way_now() == Way::Stored {
            // Some devices say they have a Dolby decoder and then play the picture in silence.
            let gen = stream_gen.get_value();
            leptos::task::spawn_local(async move {
                let mut heard_from = None::<f64>;
                loop {
                    crate::browser::sleep(1000).await;
                    if !is_alive() || stream_gen.try_get_value() != Some(gen) {
                        return;
                    }
                    if v.paused() || v.time() <= 0.0 {
                        continue;
                    }
                    if native_play::has_sound(v) {
                        return;
                    }
                    let from = *heard_from.get_or_insert(v.time());
                    if v.time() - from > 3.0 {
                        way_failed.update(|n| *n += 1);
                        return;
                    }
                    if v.time() < from {
                        heard_from = None; // jumped back
                    }
                }
            });
        }
        if let Some(t) = pending_seek.get_value() {
            v.set_time(t);
            pending_seek.set_value(None);
            resume_target.set_value(Some((t, 0)));
            resume_applied.set_value(true);
            return;
        }
        if resume_seconds > 30.0 && !resume_applied.get_value() {
            match prefs.playback.get_untracked().resume_mode.as_str() {
                "restart" => resume_applied.set_value(true),
                "ask" => {
                    v.pause();
                    resume_prompt.set(Some(resume_seconds));
                }
                _ => {
                    resume_applied.set_value(true);
                    v.set_time(resume_seconds);
                    resume_target.set_value(Some((resume_seconds, 0)));
                }
            }
        }
    };
    let on_error = move |_| {
        if !is_alive() {
            return;
        }
        #[cfg(feature = "hydrate")]
        if v.error_code() == 3 && hls::live() {
            recover("");
            return;
        }
        if way_now() != Way::Convert && v.error_code() != 2 {
            way_failed.update(|n| *n += 1);
            return;
        }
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
        if !is_alive() {
            return;
        }
        playing.set(true);
        show_controls();
        sound.apply();
        last_stop.set_value(None);
        // Watching again after the end: call off the next episode, and let the end count again.
        ended.set_value(false);
        countdown_on.set(false);
        next_ep.set(None);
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
                if !v.paused() {
                    report_progress(false);
                }
            }
        });
    };
    let on_pause = move |_| {
        if !is_alive() {
            return;
        }
        playing.set(false);
        progress_gen.try_update_value(|g| *g += 1);
        report_progress(true);
    };
    let on_ended = move |_| {
        if !is_alive() || ended.get_value() {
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
        let Some(url) = next_url.get_value() else {
            goto.set(Some("/".to_string()));
            return;
        };
        leptos::task::spawn_local(async move {
            let answer = api::get::<Option<NextEpisode>>(&url).await;
            // Gone, or watching again since.
            if !is_alive() || !ended.get_value() {
                return;
            }
            let Ok(Some(ep)) = answer else {
                goto.set(Some("/".to_string()));
                return;
            };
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
            "small" => "0.92em",
            "large" => "1.47em",
            _ => "1.14em",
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
        // The text is drawn a little smaller towards the middle, which keeps it off the edges: a TV
        // may cut those off. The sizes above make up for it.
        format!(
            "::cue {{ font-size: {size}; color: {colour}; background-color: {bg}; }} \
             video::-webkit-media-text-track-container {{ transform: scale(0.92); }}"
        )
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
        s.push_str(&aspect_css(&aspect.get()));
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

    // Made here and not in the search box, which may be closed before the download is done.
    let on_added = Callback::new(move |(want, label, lang): (i64, String, String)| {
        let entry = (want, label, lang, crate::ui::now_ms());
        let at = extra.try_update(|x| match x.iter().position(|e| e.0 == want) {
            Some(at) => {
                x[at] = entry;
                at
            }
            None => {
                x.push(entry);
                x.len() - 1
            }
        });
        if let Some(at) = at {
            active_sub.set(n_embedded + n_downloaded + at as i64);
            sub_search.set(false);
            sub_menu.set(false);
        }
    });

    view! {
        <div class="fixed inset-0 bg-black" on:mousemove=move |_| show_controls() on:touchstart=move |_| show_controls()>
            <div class=move || bar(true)>
                <div class="flex items-center">
                    <button on:click=move |_| go_back() class="flex items-center gap-2 text-white hover:text-zinc-300 transition-colors" aria-label="Go back">
                        {icons::arrow_left("h-5 w-5")}
                        <span class="text-sm font-medium truncate max-w-xs sm:max-w-lg">{display_title}</span>
                    </button>
                </div>
            </div>

            <video
                node_ref=video_ref
                style=video_style
                playsinline=true
                on:loadedmetadata=on_loaded_metadata
                on:error=on_error
                on:timeupdate=move |_| {
                    moved();
                    if is_alive() && !scrubbing.get_value() {
                        current.set(v.time());
                        skip_when_ready();
                    }
                }
                on:durationchange=move |_| {
                    moved();
                    duration.set(v.duration());
                    if is_alive() {
                        skip_when_ready();
                    }
                }
                on:play=on_play
                on:pause=on_pause
                on:ratechange=move |_| rate.set(v.rate())
                on:waiting=move |_| loading.set(true)
                on:canplay=move |_| {
                    loading.set(false);
                    resume_settled();
                }
                on:playing=move |_| {
                    resume_settled();
                }
                on:ended=on_ended
                on:pointerdown=move |ev| {
                    waking_tap.set_value(ev.pointer_type() == "touch" && !controls.get_untracked())
                }
                on:click=move |_| {
                    // On a phone the first tap only shows the controls.
                    if waking_tap.get_value() {
                        waking_tap.set_value(false);
                    } else {
                        toggle_play();
                    }
                }
            >
                <For
                    each=move || {
                        let set = track_set.get();
                        // hls.js empties them as it takes the video, so none before that: the
                        // text would be fetched twice and arrive twice as late.
                        if set == 0 && active_hls.get_untracked() {
                            return Vec::new();
                        }
                        tracks.get().into_iter().map(move |t| (set, t)).collect::<Vec<_>>()
                    }
                    key=|(set, t)| (*set, t.src.clone())
                    let((set, t))
                >
                    <track
                        kind="subtitles"
                        // A picture-based one is only here to keep the others' places: hls.js has
                        // the browser ask for every track, and the server cannot send that one.
                        src=t.extractable.then(|| t.src.clone())
                        label=t.label
                        srclang=t.lang
                        // A track that arrives after a delay was set gets it too.
                        on:load=move |_| super::player_tools::shift_cues(v, sub_delay.try_get_untracked().unwrap_or(0))
                        on:error=move |_| sub_failed(set, &t.src)
                    />
                </For>
            </video>
            <style>{cue_style}</style>

            {move || resume_prompt.get().map(|t| view! {
                <div class="absolute inset-0 z-40 flex items-center justify-center bg-black/60">
                    <div role="dialog" aria-modal="true" aria-labelledby="resume-title" use:focus_trap=Callback::new(move |()| resume_at(t)) class="rounded-xl bg-zinc-900 border border-zinc-700 p-6 flex flex-col gap-4 max-w-xs w-full mx-4 text-white">
                        <p id="resume-title" class="text-base font-semibold">"Resume playback?"</p>
                        <p class="text-sm text-zinc-400">{format!("You were at {}", resume_label(t))}</p>
                        <div class="flex gap-3">
                            <button
                                class="flex-1 rounded-lg bg-primary py-2 text-sm font-medium hover:bg-primary/90 transition-colors"
                                on:click=move |_| resume_at(t)
                            >"Resume"</button>
                            <button
                                class="flex-1 rounded-lg border border-zinc-700 py-2 text-sm font-medium hover:bg-zinc-800 transition-colors"
                                on:click=move |_| {
                                    resume_applied.set_value(true);
                                    resume_prompt.set(None);
                                    v.play(|| {});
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
                        resume_target.set_value(None);
                        current.set(t);
                        v.set_time(t);
                    }
                    on:pointerdown=move |_| scrubbing.set_value(true)
                    on:pointerup=move |ev| {
                        scrubbing.set_value(false);
                        // Give the keyboard back to the shortcuts.
                        blur(ev.current_target());
                    }
                    on:pointercancel=move |_| scrubbing.set_value(false)
                    class="w-full mb-3 h-1.5 accent-white cursor-pointer"
                    aria-label="Seek"
                />
                // On a phone the time has its own line: beside it the last buttons (tools, full
                // screen) were pushed off the edge.
                <div class="flex flex-wrap sm:flex-nowrap items-center gap-1 sm:gap-3 min-w-0">
                    <button on:click=move |_| seek_to(v.time() - 10.0) class="text-white p-1.5 shrink-0 hover:text-zinc-300 transition-colors" aria-label="Rewind 10 seconds">{icons::skip_back("h-5 w-5")}</button>
                    <button
                        on:click=move |ev| {
                            blur(ev.current_target());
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
                        on:pointerup=move |ev| blur(ev.current_target())
                        class="w-20 h-1 accent-white cursor-pointer hidden sm:block"
                        aria-label="Volume"
                    />
                    <span class="text-white text-xs sm:text-sm tabular-nums ml-0.5 sm:ml-1 select-none whitespace-nowrap shrink-0 order-first basis-full sm:order-none sm:basis-auto">
                        {move || format!("{} / {}", fmt_time(current.get()), fmt_time(duration.get()))}
                    </span>
                    <div class="flex-1" />

                    <div class="relative shrink-0" use:close_outside=Callback::new(move |()| sub_menu.set(false))>
                        <button
                            on:click=move |_| sub_menu.update(|o| *o = !*o)
                            class=move || format!("p-1.5 shrink-0 transition-colors {}", if active_sub.get() >= 0 { "text-white" } else { "text-zinc-400 hover:text-white" })
                            aria-label="Subtitles"
                        >
                            {icons::captions("h-5 w-5")}
                        </button>
                        <Show when=move || sub_menu.get()>
                            <div class="absolute bottom-9 right-0 bg-zinc-900 border border-zinc-700 rounded-lg py-1 min-w-[10rem] max-w-[60vw] sm:max-w-none max-h-[60vh] overflow-y-auto z-40 shadow-xl">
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
                                        let src = t.src.clone();
                                        let broken = move || failed_subs.with(|f| f.contains(&src));
                                        view! {
                                            {heading.map(|h| view! { <p class="px-3 pt-2 pb-0.5 text-[10px] uppercase tracking-wider text-zinc-500">{h}</p> })}
                                            <button
                                                disabled=image
                                                on:click=move |_| {
                                                    choose_sub(i);
                                                    sub_menu.set(false);
                                                }
                                                class=format!("flex items-center gap-2 w-full px-3 py-1.5 text-sm text-left transition-colors {}", if image { "opacity-40 cursor-not-allowed" } else { "hover:bg-zinc-800" })
                                            >
                                                {move || check(active_sub.get() == i)}
                                                <span class=move || menu_text(active_sub.get() == i)>{label.clone()}{image.then_some(" (image)")}{move || broken().then_some(" (would not load)")}</span>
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
                        <div class="relative shrink-0" use:close_outside=Callback::new(move |()| audio_menu.set(false))>
                            <button on:click=move |_| audio_menu.update(|o| *o = !*o) class="p-1.5 shrink-0 text-zinc-400 hover:text-white transition-colors" aria-label="Audio track">{icons::languages("h-5 w-5")}</button>
                            <Show when=move || audio_menu.get()>
                                <div class="absolute bottom-9 right-0 bg-zinc-900 border border-zinc-700 rounded-lg py-1 min-w-[12rem] max-w-[60vw] sm:max-w-none max-h-[60vh] overflow-y-auto z-40 shadow-xl">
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

                    {show_quality.then(|| view! { <QualityMenu qualities=quality_list.get_value() current=quality open=quality_menu on_change=Callback::new(change_quality) /> })}

                    <button
                        on:click=move |_| tools_open.update(|o| *o = !*o)
                        class=move || format!("p-1 transition-colors {}", if tools_open.get() { "text-white" } else { "text-zinc-400 hover:text-white" })
                        aria-label="Player tools"
                    >
                        {icons::sliders("h-5 w-5")}
                    </button>
                    <button on:click=move |_| toggle_fullscreen(v) class="text-white p-1.5 shrink-0 hover:text-zinc-300 transition-colors" aria-label=move || if fullscreen.get() { "Exit fullscreen" } else { "Enter fullscreen" }>
                        {move || if fullscreen.get() { icons::minimize("h-5 w-5").into_any() } else { icons::maximize("h-5 w-5").into_any() }}
                    </button>
                </div>
            </div>

            // Above the control bar, not in it: it stays when the bar fades, and the bar's menus open over it.
            <Show when=move || intro_on.get() && resume_prompt.with(Option::is_none) && error.with(Option::is_none)>
                <button
                    data-skip-intro=""
                    on:click=move |_| press_skip_intro()
                    class="absolute bottom-40 sm:bottom-36 right-4 sm:right-6 z-10 rounded-lg bg-white px-5 py-2.5 text-sm font-semibold text-black shadow-lg hover:bg-zinc-200 transition-colors"
                >
                    {move || if intro_skipping.get() { "Skipping…" } else { "Skip Intro" }}
                </button>
            </Show>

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

            <Show when=move || tools_open.get()>
                <super::player_tools::ToolsPanel
                    v=v
                    current=current
                    duration=duration
                    item_id=tools_item.get_value()
                    item_title=tools_title.get_value()
                    chapters=tools_chapters.get_value()
                    targets=super::player_tools::Targets { aspect, filter, transform, alignment, rate, sub_delay, ab_loop, sound }
                    on_close=Callback::new(move |_| tools_open.set(false))
                />
            </Show>

            <Show when=move || sub_search.get()>
                <SubtitleSearch
                    item_id=item_for_search.clone()
                    default_language=prefs.playback.get_untracked().subtitle_lang
                    on_close=Callback::new(move |_| sub_search.set(false))
                    on_added=on_added
                />
            </Show>

            {move || error.get().map(|msg| view! {
                <div class="absolute inset-0 flex flex-col items-center justify-center z-30 bg-black/90 p-6">
                    <div role="dialog" aria-modal="true" aria-labelledby="play-error-title" use:focus_trap=Callback::new(move |()| go_back()) class="w-full max-w-md bg-zinc-900 rounded-xl border border-zinc-700 p-6 text-center">
                        <div class="mb-4 flex justify-center">{icons::alert_triangle("h-12 w-12 text-red-500")}</div>
                        <h3 id="play-error-title" class="text-lg font-semibold text-white mb-2">"Unable to play this title"</h3>
                        <p class="text-sm text-zinc-400 mb-6">{msg}</p>
                        <div class="flex flex-col sm:flex-row gap-3 justify-center">
                            <button
                                on:click=move |_| {
                                    error.set(None);
                                    recovered.set_value((0.0, 0));
                                    keep_place();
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
    open: RwSignal<bool>,
    on_change: Callback<Quality>,
) -> impl IntoView {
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
                    let _ = added.try_update(|a| a.push(file));
                    if let Some(left) = d["remaining"].as_i64().filter(|n| *n >= 0) {
                        let _ = notice.try_set(Some(format!(
                            "Added. {left} OpenSubtitles download(s) left today."
                        )));
                    }
                    let _ = on_added.try_run((
                        d["wantId"].as_i64().unwrap_or(0),
                        d["label"].as_str().unwrap_or_default().to_owned(),
                        d["language"].as_str().unwrap_or_default().to_owned(),
                    ));
                }
                Err(e) => {
                    let _ = error.try_set(Some(if e.message.is_empty() {
                        format!("Download failed ({})", e.status)
                    } else {
                        e.message
                    }));
                }
            }
            let _ = grabbing.try_set(None);
        });
    };
    let select_class =
        "rounded bg-zinc-800 border border-zinc-700 px-2 py-1.5 text-sm text-zinc-100";
    view! {
        <div class="absolute inset-0 z-40 flex items-center justify-center bg-black/70 p-4" on:click=move |_| on_close.run(())>
            <div role="dialog" aria-modal="true" aria-labelledby="subtitle-search-title" use:focus_trap=on_close class="flex max-h-[80vh] w-full max-w-lg flex-col overflow-hidden rounded-xl border border-zinc-700 bg-zinc-900 text-white shadow-2xl" on:click=|e| e.stop_propagation()>
                <div class="flex items-center justify-between border-b border-zinc-800 px-4 py-3">
                    <h2 id="subtitle-search-title" class="text-sm font-semibold">"Search subtitles"</h2>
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
    fn the_skip_button_is_up_only_inside_the_opening() {
        assert!(!in_intro(43.0, 44.0, 120.0));
        assert!(in_intro(44.0, 44.0, 120.0));
        assert!(in_intro(100.0, 44.0, 120.0));
        assert!(!in_intro(119.0, 44.0, 120.0));
        assert!(!in_intro(130.0, 44.0, 120.0));
    }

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
        assert!(aspect_css("auto").contains("object-fit: contain"));
        let wide = aspect_css("2.35:1");
        assert!(wide.contains("height: 42.553vw") && wide.contains("max-width: 235.000vh"));
        let tall = aspect_css("9:16");
        assert!(tall.contains("height: 177.778vw") && tall.contains("max-width: 56.250vh"));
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
    fn quality_and_audio_choices_keep_each_other() {
        let quality = |url: &str, is_hls: bool| Quality {
            stream_url: url.into(),
            is_hls,
            ..Default::default()
        };
        let d = Playback {
            item_id: "x".into(),
            stream_url: "/api/media/stream/x".into(),
            default_audio_index: 1,
            audio_streams: vec![
                AudioStream {
                    index: 1,
                    rel_index: 0,
                    ..Default::default()
                },
                AudioStream {
                    index: 2,
                    rel_index: 1,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let direct = quality("/api/media/stream/x", false);
        let p720 = quality("/api/media/hls/x/a0h720/master.m3u8", true);
        let url = |q, rel| stream_for(&d, Some(q), rel);
        // A smaller size keeps the second audio track…
        assert_eq!(
            url(&p720, 1),
            ("/api/media/hls/x/a1h720/master.m3u8".into(), true)
        );
        assert_eq!(
            url(&direct, 1),
            ("/api/media/hls/x/a1/master.m3u8".into(), true)
        );
        // …and going back to the first track keeps the smaller size.
        assert_eq!(
            url(&p720, 0),
            ("/api/media/hls/x/a0h720/master.m3u8".into(), true)
        );
        assert_eq!(url(&direct, 0), ("/api/media/stream/x".into(), false));
        assert_eq!(
            stream_for(&d, None, 0),
            ("/api/media/stream/x".into(), false)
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
        // The file's default track wins over an earlier one in the same language.
        let two = [0, 1].map(|rel_index| AudioStream {
            rel_index,
            language: "eng".into(),
            ..Default::default()
        });
        assert_eq!(preferred_audio_rel(&two, "en", 1), 1);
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
    fn the_subtitle_key_skips_tracks_that_cannot_be_shown() {
        let usable = [false, true, false, true];
        assert_eq!(next_sub(&usable, -1), 1);
        assert_eq!(next_sub(&usable, 1), 3);
        assert_eq!(next_sub(&usable, 3), -1);
        assert_eq!(next_sub(&[false], -1), -1);
        assert_eq!(next_sub(&[], -1), -1);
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
