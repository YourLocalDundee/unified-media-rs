//! The player's tools panel (the sliders button): Playback (speed, A/B loop, frame step, aspect
//! ratio, jump to time), Video (adjustments, rotate/flip/zoom/alignment), Subtitles (delay and cue
//! style), Audio (equalizer, boost, compressor, pan, normalizer, noise gate, karaoke) and Info
//! (bookmarks, chapters, snapshot).
//!
//! Settings persist under the reference's localStorage keys, so what a viewer set in the old player
//! carries over. The player applies them as it starts ([`restore`], [`Sound`]). The
//! subtitle delay suits one file, so it is kept for the title it was set on ([`saved_delay`]). What
//! has to go on working with the panel shut (the sound tools, the A/B loop) is kept by the player,
//! not by the tab.
//!
//! The Web Audio graph is built the first time an audio tool needs it — `createMediaElementSource`
//! can run once per element and routes all sound through the graph from then on — and is torn
//! down with the player (`audio::close`).

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

use super::player::{Chapter, V};
use crate::{browser, icons};

const RATES: [f64; 10] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0, 4.0];
const EQ_FREQUENCIES: [f64; 10] = [
    60.0, 170.0, 310.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0,
];
const EQ_PRESETS: [(&str, [f64; 10]); 8] = [
    ("Flat", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    (
        "Rock",
        [4.5, 3.0, -2.0, -4.0, -2.0, 2.0, 5.0, 6.0, 6.0, 6.0],
    ),
    (
        "Pop",
        [-1.5, 4.5, 7.0, 8.0, 6.5, 3.0, -1.5, -2.5, -2.5, -3.0],
    ),
    ("Jazz", [4.0, 3.0, 1.0, 2.0, -2.0, -2.0, 0.0, 1.0, 3.0, 4.0]),
    (
        "Classical",
        [5.0, 4.0, 3.0, 2.0, -2.0, -2.0, 0.0, 2.0, 3.0, 4.0],
    ),
    ("Bass", [5.0, 4.0, 3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Treble", [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0]),
    (
        "Vocal",
        [-2.0, 0.0, 3.0, 5.0, 5.0, 5.0, 3.0, 2.0, 0.0, -2.0],
    ),
];

const ON: &str = "bg-white text-black font-semibold";
const OFF: &str = "bg-zinc-700 text-zinc-300 hover:bg-zinc-600";
const LABEL: &str = "text-zinc-400 text-xs uppercase mb-2";
const HEAD: &str = "text-xs font-semibold uppercase tracking-wide text-zinc-500 mb-2 block";

fn stored<T: for<'de> Deserialize<'de>>(key: &str) -> Option<T> {
    browser::load(key).and_then(|raw| serde_json::from_str(&raw).ok())
}

fn store<T: Serialize>(key: &str, value: &T) {
    if let Ok(raw) = serde_json::to_string(value) {
        browser::save(key, &raw);
    }
}

/// `m:ss` (minutes unbounded), as the loop and jump tools show times.
fn short_time(s: f64) -> String {
    let s = s.max(0.0);
    format!("{}:{:02}", (s / 60.0).floor() as i64, s.floor() as i64 % 60)
}

/// `mm:ss`, as bookmarks and chapters show them.
fn mm_ss(s: f64) -> String {
    let s = s.max(0.0);
    format!(
        "{:02}:{:02}",
        (s / 60.0).floor() as i64,
        (s % 60.0).floor() as i64
    )
}

/// `hh:mm:ss.mmm`, as frame step shows the position.
fn detailed_time(s: f64) -> String {
    let s = s.max(0.0);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        (s / 3600.0).floor() as i64,
        ((s % 3600.0) / 60.0).floor() as i64,
        (s % 60.0).floor() as i64,
        ((s % 1.0) * 1000.0).floor() as i64
    )
}

/// `MM:SS` or `HH:MM:SS` to seconds.
fn parse_time(input: &str) -> Option<f64> {
    let parts: Vec<&str> = input.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let nums: Vec<f64> = parts
        .iter()
        .map(|p| p.trim().parse::<f64>().ok())
        .collect::<Option<_>>()?;
    Some(match nums.as_slice() {
        [m, s] => m * 60.0 + s,
        [h, m, s] => h * 3600.0 + m * 60.0 + s,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Effects {
    brightness: f64,
    contrast: f64,
    saturation: f64,
    hue: f64,
    blur: f64,
    grayscale: bool,
    invert: bool,
    sepia: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            brightness: 100.0,
            contrast: 100.0,
            saturation: 100.0,
            hue: 0.0,
            blur: 0.0,
            grayscale: false,
            invert: false,
            sepia: false,
        }
    }
}

impl Effects {
    fn css(&self) -> String {
        let mut parts = vec![
            format!("brightness({}%)", self.brightness),
            format!("contrast({}%)", self.contrast),
            format!("saturate({}%)", self.saturation),
            format!("hue-rotate({}deg)", self.hue),
        ];
        if self.blur > 0.0 {
            parts.push(format!("blur({}px)", self.blur));
        }
        for (on, f) in [
            (self.grayscale, "grayscale(100%)"),
            (self.invert, "invert(100%)"),
            (self.sepia, "sepia(100%)"),
        ] {
            if on {
                parts.push(f.into());
            }
        }
        parts.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Transform {
    rotate: i64,
    flip_h: bool,
    flip_v: bool,
    zoom: f64,
    alignment: String,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            rotate: 0,
            flip_h: false,
            flip_v: false,
            zoom: 1.0,
            alignment: "center center".into(),
        }
    }
}

impl Transform {
    fn css(&self) -> String {
        let mut parts = Vec::new();
        if self.rotate != 0 {
            parts.push(format!("rotate({}deg)", self.rotate));
        }
        if self.flip_h {
            parts.push("scaleX(-1)".into());
        }
        if self.flip_v {
            parts.push("scaleY(-1)".into());
        }
        if self.zoom != 1.0 {
            parts.push(format!("scale({})", self.zoom));
        }
        parts.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SubStyle {
    font_size: String,
    color: String,
    background: String,
    align: String,
    shadow: String,
    opacity: i64,
}

impl Default for SubStyle {
    fn default() -> Self {
        Self {
            font_size: "100%".into(),
            color: "#ffffff".into(),
            background: "transparent".into(),
            align: "center".into(),
            shadow: "outline".into(),
            opacity: 100,
        }
    }
}

impl SubStyle {
    /// `video::cue` rather than `::cue`, so it wins over the player's own rule from Settings →
    /// Playback. Size, colour and background are left to that rule until changed here; otherwise
    /// opening this tab would undo the viewer's settings.
    fn css(&self) -> String {
        let unset = Self::default();
        let mut own = String::new();
        for (property, value, unset) in [
            ("font-size", &self.font_size, &unset.font_size),
            ("color", &self.color, &unset.color),
            ("background-color", &self.background, &unset.background),
        ] {
            if value != unset {
                own.push_str(&format!("{property}: {value}; "));
            }
        }
        let shadow = match self.shadow.as_str() {
            "none" => "none",
            "drop" => "2px 2px 4px rgba(0,0,0,0.9)",
            "glow" => "0 0 8px rgba(0,0,0,1), 0 0 4px rgba(0,0,0,1)",
            _ => "-1px -1px 0 #000, 1px -1px 0 #000, -1px 1px 0 #000, 1px 1px 0 #000",
        };
        format!(
            "video::cue {{ {own}text-align: {}; text-shadow: {shadow}; opacity: {}; }}",
            self.align,
            self.opacity as f64 / 100.0
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct AudioPrefs {
    gain: Option<f64>,
    compressor_on: Option<bool>,
    pan: Option<f64>,
    normalizer: Option<bool>,
    noise_gate: Option<bool>,
    noise_gate_threshold: Option<f64>,
    karaoke: Option<bool>,
}

impl AudioPrefs {
    /// Whether these settings make the sound any different from the file's own.
    #[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
    fn changes_sound(&self) -> bool {
        self.gain.is_some_and(|g| g != 1.0)
            || self.pan.is_some_and(|p| p != 0.0)
            || [
                self.compressor_on,
                self.normalizer,
                self.noise_gate,
                self.karaoke,
            ]
            .contains(&Some(true))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Bookmark {
    id: String,
    label: String,
    time: f64,
}

// ---------------------------------------------------------------------------
// The Web Audio graph and the other browser-only pieces
// ---------------------------------------------------------------------------

#[cfg(feature = "hydrate")]
pub mod audio {
    use std::cell::{Cell, RefCell};

    use js_sys::{Function, Reflect};
    use wasm_bindgen::{closure::Closure, JsCast, JsValue};

    use super::EQ_FREQUENCIES;
    use crate::pages::player::js::{call, get, window};

    pub struct Chain {
        pub ctx: JsValue,
        pub source: JsValue,
        pub eq: Vec<JsValue>,
        pub compressor: JsValue,
        pub gain: JsValue,
        pub panner: JsValue,
        pub analyser: JsValue,
        pub splitter: JsValue,
        pub merger: JsValue,
        pub kl: JsValue,
        pub kr: JsValue,
        pub karaoke: Cell<bool>,
    }

    /// The `timeupdate` listener that follows the loudness, for the normalizer or the noise gate.
    type Watcher = (web_sys::HtmlVideoElement, Closure<dyn FnMut()>);

    thread_local! {
        static CHAIN: RefCell<Option<Chain>> = const { RefCell::new(None) };
        static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
    }

    pub fn set_param(node: &JsValue, param: &str, value: f64) {
        if let Some(p) = get(node, param) {
            let _ = Reflect::set(&p, &"value".into(), &value.into());
        }
    }

    pub fn connect(a: &JsValue, b: &JsValue, extra: &[JsValue]) {
        let mut args = vec![b.clone()];
        args.extend_from_slice(extra);
        call(a, "connect", &args);
    }

    pub fn disconnect(a: &JsValue, args: &[JsValue]) {
        call(a, "disconnect", args);
    }

    /// Build the graph on first use: source → 10-band EQ → compressor → gain → panner →
    /// speakers. The analyser listens before the gain, so what the normalizer and noise gate measure
    /// is the film and not their own adjustment. The karaoke nodes are made but not wired.
    pub fn init(video: &web_sys::HtmlVideoElement) -> bool {
        if CHAIN.with(|c| c.borrow().is_some()) {
            return true;
        }
        let Some(ctor) = get(&window(), "AudioContext").and_then(|f| f.dyn_into::<Function>().ok())
        else {
            return false;
        };
        let Ok(ctx) = Reflect::construct(&ctor, &js_sys::Array::new()) else {
            return false;
        };
        let Some(source) = call(
            &ctx,
            "createMediaElementSource",
            &[JsValue::from(video.clone())],
        ) else {
            return false;
        };
        let make =
            |name: &str, args: &[JsValue]| call(&ctx, name, args).unwrap_or(JsValue::UNDEFINED);
        let eq: Vec<JsValue> = EQ_FREQUENCIES
            .iter()
            .map(|f| {
                let filter = make("createBiquadFilter", &[]);
                let _ = Reflect::set(&filter, &"type".into(), &"peaking".into());
                set_param(&filter, "frequency", *f);
                set_param(&filter, "Q", 1.0);
                set_param(&filter, "gain", 0.0);
                filter
            })
            .collect();
        let compressor = make("createDynamicsCompressor", &[]);
        for (p, v) in [
            ("threshold", -24.0),
            ("knee", 30.0),
            ("ratio", 12.0),
            ("attack", 0.003),
            ("release", 0.25),
        ] {
            set_param(&compressor, p, v);
        }
        let gain = make("createGain", &[]);
        set_param(&gain, "gain", 1.0);
        let panner = make("createStereoPanner", &[]);
        set_param(&panner, "pan", 0.0);
        connect(&source, &eq[0], &[]);
        for pair in eq.windows(2) {
            connect(&pair[0], &pair[1], &[]);
        }
        connect(&eq[eq.len() - 1], &compressor, &[]);
        connect(&compressor, &gain, &[]);
        connect(&gain, &panner, &[]);
        let dest = get(&ctx, "destination").unwrap_or(JsValue::UNDEFINED);
        connect(&panner, &dest, &[]);
        let analyser = make("createAnalyser", &[]);
        let _ = Reflect::set(&analyser, &"fftSize".into(), &256.into());
        let _ = Reflect::set(&analyser, &"smoothingTimeConstant".into(), &0.8.into());
        connect(&compressor, &analyser, &[]);
        let splitter = make("createChannelSplitter", &[2.into()]);
        let merger = make("createChannelMerger", &[2.into()]);
        let kl = make("createGain", &[]);
        set_param(&kl, "gain", 1.0);
        let kr = make("createGain", &[]);
        set_param(&kr, "gain", -1.0);
        CHAIN.with(|c| {
            *c.borrow_mut() = Some(Chain {
                ctx,
                source,
                eq,
                compressor,
                gain,
                panner,
                analyser,
                splitter,
                merger,
                kl,
                kr,
                karaoke: Cell::new(false),
            })
        });
        true
    }

    pub fn with<R>(f: impl FnOnce(&Chain) -> R) -> Option<R> {
        CHAIN.with(|c| c.borrow().as_ref().map(f))
    }

    pub fn destination(c: &Chain) -> JsValue {
        get(&c.ctx, "destination").unwrap_or(JsValue::UNDEFINED)
    }

    /// RMS of the analyser's current time-domain window.
    pub fn rms(c: &Chain) -> f64 {
        let n = get(&c.analyser, "frequencyBinCount")
            .and_then(|v| v.as_f64())
            .unwrap_or(128.0) as u32;
        let buf = js_sys::Uint8Array::new_with_length(n);
        call(&c.analyser, "getByteTimeDomainData", &[buf.clone().into()]);
        let data = buf.to_vec();
        if data.is_empty() {
            return 0.0;
        }
        let sum: f64 = data
            .iter()
            .map(|b| (f64::from(*b) / 128.0 - 1.0).powi(2))
            .sum();
        (sum / data.len() as f64).sqrt()
    }

    /// Run `f` on every `timeupdate` of `video`, in place of whatever ran before.
    pub fn watch(video: &web_sys::HtmlVideoElement, f: impl FnMut() + 'static) {
        unwatch();
        let cb = Closure::<dyn FnMut()>::new(f);
        let _ = video.add_event_listener_with_callback("timeupdate", cb.as_ref().unchecked_ref());
        WATCHER.with(|w| *w.borrow_mut() = Some((video.clone(), cb)));
    }

    pub fn unwatch() {
        if let Some((video, cb)) = WATCHER.with(|w| w.borrow_mut().take()) {
            let _ = video
                .remove_event_listener_with_callback("timeupdate", cb.as_ref().unchecked_ref());
        }
    }

    /// Put the vocal remover between the panner and the speakers, or take it out: left minus right,
    /// on both sides.
    pub fn karaoke(c: &Chain, on: bool) {
        if c.karaoke.replace(on) == on {
            return;
        }
        let dest = destination(c);
        if !on {
            disconnect(&c.panner, std::slice::from_ref(&c.splitter));
            for node in [&c.splitter, &c.kl, &c.kr, &c.merger] {
                disconnect(node, &[]);
            }
            connect(&c.panner, &dest, &[]);
            return;
        }
        disconnect(&c.panner, std::slice::from_ref(&dest));
        connect(&c.panner, &c.splitter, &[]);
        for (from, node) in [(0, &c.kl), (1, &c.kr)] {
            connect(&c.splitter, node, &[from.into()]);
            for side in [0, 1] {
                connect(node, &c.merger, &[0.into(), side.into()]);
            }
        }
        connect(&c.merger, &dest, &[]);
    }

    /// A graph made before the viewer touched the page starts off silent, until told to run.
    pub fn resume() {
        with(|c| {
            if get(&c.ctx, "state").and_then(|s| s.as_string()).as_deref() == Some("suspended") {
                crate::pages::player::js::quiet(call(&c.ctx, "resume", &[]));
            }
        });
    }

    /// Tear the graph down with the player.
    pub fn close() {
        unwatch();
        if let Some(c) = CHAIN.with(|c| c.borrow_mut().take()) {
            for node in [
                &c.source,
                &c.compressor,
                &c.gain,
                &c.panner,
                &c.analyser,
                &c.splitter,
                &c.merger,
                &c.kl,
                &c.kr,
            ]
            .into_iter()
            .chain(c.eq.iter())
            {
                disconnect(node, &[]);
            }
            crate::pages::player::js::quiet(call(&c.ctx, "close", &[]));
        }
    }
}

/// Make sure the audio graph exists; false when there is no element or no Web Audio.
#[allow(unused_variables)]
#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
fn chain(v: V) -> bool {
    #[cfg(feature = "hydrate")]
    if let Some(el) = v.el() {
        return audio::init(&el);
    }
    false
}

/// The sound tools: what the viewer set, and putting it into effect. The player keeps this, so the
/// tools work from the start and go on working with the panel shut.
#[derive(Clone, Copy)]
pub struct Sound {
    #[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
    v: V,
    eq_on: RwSignal<bool>,
    eq: RwSignal<[f64; 10]>,
    preset: RwSignal<String>,
    gain: RwSignal<f64>,
    compressor: RwSignal<bool>,
    pan: RwSignal<f64>,
    normalizer: RwSignal<bool>,
    gate: RwSignal<bool>,
    threshold: RwSignal<f64>,
    karaoke: RwSignal<bool>,
}

impl Sound {
    pub fn new(v: V) -> Self {
        let sound = Self {
            v,
            eq_on: RwSignal::new(false),
            eq: RwSignal::new([0.0; 10]),
            preset: RwSignal::new("Flat".to_owned()),
            gain: RwSignal::new(1.0),
            compressor: RwSignal::new(false),
            pan: RwSignal::new(0.0),
            normalizer: RwSignal::new(false),
            gate: RwSignal::new(false),
            threshold: RwSignal::new(0.05),
            karaoke: RwSignal::new(false),
        };
        #[cfg(feature = "hydrate")]
        {
            let key = window_event_listener(leptos::ev::keydown, |_| audio::resume());
            let press = window_event_listener(leptos::ev::pointerdown, |_| audio::resume());
            on_cleanup(move || {
                key.remove();
                press.remove();
            });
        }
        sound
    }

    /// Read the saved settings. They take effect with the first [`Sound::apply`].
    pub fn load(self) {
        if let Some(saved) = stored::<SavedEq>(EQ_KEY) {
            let (on, bands) = saved.read();
            self.eq_on.set(on);
            self.eq.set(bands);
            self.preset.set(preset_name(&bands).to_owned());
        }
        let s = stored::<AudioPrefs>(AUDIO_KEY).unwrap_or_default();
        self.gain.set(s.gain.unwrap_or(1.0));
        self.compressor.set(s.compressor_on.unwrap_or(false));
        self.pan.set(s.pan.unwrap_or(0.0));
        self.normalizer.set(s.normalizer.unwrap_or(false));
        self.gate.set(s.noise_gate.unwrap_or(false));
        self.threshold.set(s.noise_gate_threshold.unwrap_or(0.05));
        self.karaoke.set(s.karaoke.unwrap_or(false));
    }

    fn prefs(self) -> AudioPrefs {
        AudioPrefs {
            gain: Some(self.gain.get_untracked()),
            compressor_on: Some(self.compressor.get_untracked()),
            pan: Some(self.pan.get_untracked()),
            normalizer: Some(self.normalizer.get_untracked()),
            noise_gate: Some(self.gate.get_untracked()),
            noise_gate_threshold: Some(self.threshold.get_untracked()),
            karaoke: Some(self.karaoke.get_untracked()),
        }
    }

    fn changed(self) {
        store(AUDIO_KEY, &self.prefs());
        self.apply();
    }

    fn eq_changed(self) {
        let (on, bands) = (self.eq_on.get_untracked(), self.eq.get_untracked());
        store(EQ_KEY, &SavedEq::Now { on, bands });
        self.apply();
    }

    /// Make the sound match the settings. The graph is only built for one that changes something.
    pub fn apply(self) {
        #[cfg(feature = "hydrate")]
        {
            let p = self.prefs();
            let eq_on = self.eq_on.get_untracked();
            tell_app(&p, eq_on.then(|| self.eq.get_untracked()));
            let needed = eq_on || p.changes_sound();
            if audio::with(|_| ()).is_none() && !(needed && chain(self.v)) {
                return;
            }
            let bands = if eq_on {
                self.eq.get_untracked()
            } else {
                [0.0; 10]
            };
            let gain = p.gain.unwrap_or(1.0);
            audio::with(|c| {
                for (f, g) in c.eq.iter().zip(bands) {
                    audio::set_param(f, "gain", g);
                }
                // A ratio of 1 is no compression.
                let on = p.compressor_on == Some(true);
                audio::set_param(&c.compressor, "ratio", if on { 12.0 } else { 1.0 });
                audio::set_param(&c.panner, "pan", p.pan.unwrap_or(0.0));
                audio::karaoke(c, p.karaoke == Some(true));
                audio::set_param(&c.gain, "gain", gain);
            });
            audio::unwatch();
            if let Some(el) = self.v.el() {
                if p.normalizer == Some(true) {
                    audio::watch(&el, || {
                        audio::with(|c| {
                            let rms = audio::rms(c);
                            if rms > 0.0 {
                                audio::set_param(&c.gain, "gain", (0.2 / rms).clamp(0.5, 3.0));
                            }
                        });
                    });
                } else if p.noise_gate == Some(true) {
                    let limit = p.noise_gate_threshold.unwrap_or(0.05);
                    audio::watch(&el, move || {
                        audio::with(|c| {
                            let open = audio::rms(c) >= limit;
                            audio::set_param(&c.gain, "gain", if open { gain } else { 0.01 });
                        });
                    });
                }
            }
            audio::resume();
        }
    }
}

/// The same settings for the Android app's own player, which plays without the page's audio graph.
/// Does nothing where there is none (`native.js`).
#[cfg(feature = "hydrate")]
fn tell_app(p: &AudioPrefs, bands: Option<[f64; 10]>) {
    let settings = serde_json::json!({
        "eq": bands.unwrap_or_default(),
        "gain": p.gain.unwrap_or(1.0),
        "pan": p.pan.unwrap_or(0.0),
        "compressor": p.compressor_on == Some(true),
        "normalizer": p.normalizer == Some(true),
        "gate": if p.noise_gate == Some(true) { p.noise_gate_threshold.unwrap_or(0.05) } else { 0.0 },
        "karaoke": p.karaoke == Some(true),
    });
    super::player::js::call(
        &super::player::js::window(),
        "umNativeSound",
        &[settings.to_string().into()],
    );
}

/// The saved equalizer. The old player saved only the bands.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum SavedEq {
    Now { on: bool, bands: [f64; 10] },
    Bands([f64; 10]),
}

impl SavedEq {
    fn read(self) -> (bool, [f64; 10]) {
        match self {
            Self::Now { on, bands } => (on, bands),
            Self::Bands(bands) => (false, bands),
        }
    }
}

fn preset_name(bands: &[f64; 10]) -> &'static str {
    EQ_PRESETS
        .iter()
        .find(|(_, values)| values == bands)
        .map_or("Custom", |(name, _)| name)
}

/// Two points the player goes round between.
#[derive(Clone, Copy)]
pub struct AbLoopState {
    a: RwSignal<Option<f64>>,
    b: RwSignal<Option<f64>>,
    active: RwSignal<bool>,
}

impl AbLoopState {
    pub fn new(v: V, current: RwSignal<f64>) -> Self {
        let (a, b) = (RwSignal::new(None::<f64>), RwSignal::new(None::<f64>));
        let active = RwSignal::new(false);
        // The check runs on the player's position, which updates with every `timeupdate`.
        Effect::new(move |_| {
            let t = current.get();
            if !active.get_untracked() {
                return;
            }
            if let (Some(x), Some(y)) = (a.get_untracked(), b.get_untracked()) {
                if t >= x.max(y) {
                    v.set_time(x.min(y));
                }
            }
        });
        Self { a, b, active }
    }
}

/// Put the saved speed, picture and subtitle look into effect as the player starts.
pub fn restore(
    v: V,
    rate: RwSignal<f64>,
    filter: RwSignal<String>,
    transform: RwSignal<String>,
    alignment: RwSignal<String>,
) {
    if let Some(r) = browser::load(SPEED_KEY)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|r| RATES.contains(r))
    {
        v.set_rate(r);
        rate.set(r);
    }
    if let Some(saved) = stored::<Effects>(EFFECTS_KEY) {
        filter.set(saved.css());
    }
    if let Some(saved) = stored::<Transform>(TRANSFORM_KEY) {
        transform.set(saved.css());
        alignment.set(saved.alignment);
    }
    if let Some(saved) = stored::<SubStyle>(SUBTITLES_KEY) {
        inject_cue_style(&saved.css());
    }
}

// ---------------------------------------------------------------------------
// The panel
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Playback,
    Video,
    Subtitles,
    Audio,
    Info,
}

/// Everything the tools change on the player.
#[derive(Clone, Copy)]
pub struct Targets {
    pub aspect: RwSignal<String>,
    pub filter: RwSignal<String>,
    pub transform: RwSignal<String>,
    pub alignment: RwSignal<String>,
    /// The speed the video is really playing at.
    pub rate: RwSignal<f64>,
    /// How late (or early) subtitles are shown, in milliseconds.
    pub sub_delay: RwSignal<i64>,
    pub ab_loop: AbLoopState,
    pub sound: Sound,
}

#[component]
pub fn ToolsPanel(
    v: V,
    current: RwSignal<f64>,
    duration: RwSignal<f64>,
    item_id: String,
    item_title: String,
    chapters: Vec<Chapter>,
    targets: Targets,
    on_close: Callback<()>,
) -> impl IntoView {
    let tab = RwSignal::new(Tab::Playback);
    let item_id = StoredValue::new(item_id);
    let item_title = StoredValue::new(item_title);
    let chapters = StoredValue::new(chapters);
    let hr = || view! { <hr class="border-zinc-700" /> };
    view! {
        // The attribute tells tv.js to keep the remote inside while this is open.
        <div data-tv-box="" class="fixed bottom-0 left-0 right-0 z-40 bg-zinc-900 border-t border-zinc-700 flex flex-col" style="max-height: 60vh">
            <div class="flex items-center bg-zinc-800 shrink-0">
                {[(Tab::Playback, "Playback"), (Tab::Video, "Video"), (Tab::Subtitles, "Subtitles"), (Tab::Audio, "Audio"), (Tab::Info, "Info")].into_iter().map(|(t, label)| view! {
                    <button
                        on:click=move |_| tab.set(t)
                        class=move || format!("px-4 py-3 text-sm font-medium transition-colors {}", if tab.get() == t { "border-b-2 border-white text-white" } else { "text-zinc-400 hover:text-zinc-200" })
                    >{label}</button>
                }).collect_view()}
                <div class="flex-1" />
                <button on:click=move |_| on_close.run(()) class="p-3 text-zinc-400 hover:text-white transition-colors" aria-label="Close tools panel">{icons::x("h-4 w-4")}</button>
            </div>
            <div class="overflow-y-auto flex-1">
                {move || match tab.get() {
                    Tab::Playback => view! {
                        <div class="flex flex-col gap-6 p-4">
                            <Speed v=v rate=targets.rate />{hr()}<AbLoop v=v state=targets.ab_loop />{hr()}<FrameStep v=v current=current />{hr()}<Aspect mode=targets.aspect />{hr()}<JumpTo v=v current=current duration=duration />
                        </div>
                    }.into_any(),
                    Tab::Video => view! {
                        <div class="p-4 flex flex-col gap-4"><VideoEffects filter=targets.filter />{hr()}<TransformTool transform=targets.transform alignment=targets.alignment /></div>
                    }.into_any(),
                    Tab::Subtitles => view! { <div class="p-4"><SubtitleTools v=v delay=targets.sub_delay item_id=item_id.get_value() /></div> }.into_any(),
                    Tab::Audio => view! { <div class="flex flex-col gap-6 p-4"><Equalizer sound=targets.sound />{hr()}<AudioTools sound=targets.sound /></div> }.into_any(),
                    Tab::Info => view! {
                        <div class="flex flex-col gap-6 p-4">
                            <Bookmarks v=v current=current storage_key=format!("bookmarks-{}", item_id.get_value()) />{hr()}
                            <Chapters v=v current=current chapters=chapters.get_value() />{hr()}
                            <Snapshot v=v title=item_title.get_value() />
                        </div>
                    }.into_any(),
                }}
            </div>
        </div>
    }
}

const SPEED_KEY: &str = "unified-player-speed";

#[component]
fn Speed(v: V, rate: RwSignal<f64>) -> impl IntoView {
    view! {
        <div>
            <p class=LABEL>"Playback Speed"</p>
            <div class="flex flex-wrap gap-2">
                {RATES.into_iter().map(|r| view! {
                    <button
                        on:click=move |_| {
                            v.set_rate(r);
                            rate.set(r);
                            browser::save(SPEED_KEY, &r.to_string());
                        }
                        class=move || format!("rounded px-3 py-1.5 text-sm {}", if rate.get() == r { ON } else { OFF })
                    >{if r == 1.0 { "Normal".to_owned() } else { format!("{r}×") }}</button>
                }).collect_view()}
            </div>
        </div>
    }
}

#[component]
fn AbLoop(v: V, state: AbLoopState) -> impl IntoView {
    let AbLoopState { a, b, active } = state;
    let usable = move || matches!((a.get(), b.get()), (Some(x), Some(y)) if (x - y).abs() >= 0.1);
    let show = |p: Option<f64>| p.map(short_time).unwrap_or_else(|| "--:--".into());
    let btn = "bg-zinc-700 text-zinc-300 hover:bg-zinc-600 rounded px-3 py-1.5 text-sm";
    view! {
        <div>
            <p class=LABEL>"A/B Loop"</p>
            <div class="flex items-center gap-3 mb-2">
                <span class="text-zinc-300 text-sm">{move || format!("A: {}", show(a.get()))}</span>
                <button on:click=move |_| a.set(Some(v.time())) class=btn>"Set A"</button>
                <span class="text-zinc-300 text-sm">{move || format!("B: {}", show(b.get()))}</span>
                <button on:click=move |_| b.set(Some(v.time())) class=btn>"Set B"</button>
            </div>
            <div class="flex gap-2">
                <button
                    on:click=move |_| {
                        if usable() {
                            active.update(|x| *x = !*x);
                        }
                    }
                    disabled=move || !usable()
                    class=move || format!("rounded px-3 py-1.5 text-sm disabled:opacity-40 disabled:cursor-not-allowed {}", if active.get() { "bg-green-600 text-white" } else { OFF })
                >"Loop"</button>
                <button
                    on:click=move |_| {
                        a.set(None);
                        b.set(None);
                        active.set(false);
                    }
                    class=btn
                >"Clear"</button>
            </div>
        </div>
    }
}

#[component]
fn FrameStep(v: V, current: RwSignal<f64>) -> impl IntoView {
    let fps = RwSignal::new(24.0f64);
    // Measure the frame rate from presented frames where the browser can say (Chrome, Safari).
    #[cfg(feature = "hydrate")]
    if let Some(el) = v.el() {
        use std::{
            cell::{Cell, RefCell},
            rc::Rc,
        };
        use wasm_bindgen::{closure::Closure, JsCast, JsValue};

        use crate::pages::player::js::{call, get};
        let video: JsValue = el.into();
        if get(&video, "requestVideoFrameCallback").is_some() {
            let first: Rc<RefCell<Option<(f64, f64)>>> = Rc::new(RefCell::new(None));
            type FrameCallback = Rc<RefCell<Option<Closure<dyn FnMut(JsValue, JsValue)>>>>;
            let slot: FrameCallback = Rc::new(RefCell::new(None));
            let slot2 = slot.clone();
            // The request to take back if the panel shuts before the rate is known.
            let asked = Rc::new(Cell::new(None::<JsValue>));
            let asked2 = asked.clone();
            let v2 = video.clone();
            *slot.borrow_mut() = Some(Closure::new(move |_now: JsValue, md: JsValue| {
                let media = get(&md, "mediaTime")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0);
                let frames = get(&md, "presentedFrames")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0);
                let start = *first.borrow();
                match start {
                    None => *first.borrow_mut() = Some((media, frames)),
                    Some((t0, f0)) => {
                        let (dt, df) = (media - t0, frames - f0);
                        if dt > 0.25 && df > 0.0 {
                            let measured = df / dt;
                            if (10.0..=121.0).contains(&measured) {
                                let _ = fps.try_set(measured.round());
                            }
                            return;
                        }
                    }
                }
                if let Some(cb) = slot2.borrow().as_ref() {
                    asked2.set(call(
                        &v2,
                        "requestVideoFrameCallback",
                        &[cb.as_ref().unchecked_ref::<JsValue>().clone()],
                    ));
                }
            }));
            if let Some(cb) = slot.borrow().as_ref() {
                asked.set(call(
                    &video,
                    "requestVideoFrameCallback",
                    &[cb.as_ref().unchecked_ref::<JsValue>().clone()],
                ));
            }
            // The callback holds the video, so it goes with the panel.
            let held = send_wrapper::SendWrapper::new((video, slot, asked));
            on_cleanup(move || {
                let (video, slot, asked) = held.take();
                if let Some(id) = asked.take() {
                    call(&video, "cancelVideoFrameCallback", &[id]);
                }
                slot.borrow_mut().take();
            });
        }
    }
    let step = move |dir: f64| {
        v.pause();
        v.set_time((v.time() + dir / fps.get_untracked()).max(0.0));
    };
    let btn = "bg-zinc-700 text-zinc-300 hover:bg-zinc-600 rounded p-1.5";
    view! {
        <div>
            <p class=LABEL>"Frame Step"</p>
            <div class="flex items-center gap-3 mb-2">
                <button on:click=move |_| step(-1.0) class=btn aria-label="Previous frame">{icons::chevron_left("h-[18px] w-[18px]")}</button>
                <button on:click=move |_| step(1.0) class=btn aria-label="Next frame">{icons::chevron_right("h-[18px] w-[18px]")}</button>
                <span class="text-zinc-300 text-sm">{move || format!("Frame {}", (current.get() * fps.get()).floor() as i64)}</span>
            </div>
            <p class="text-zinc-400 text-xs">{move || format!("{} · {} fps", detailed_time(current.get()), fps.get())}</p>
        </div>
    }
}

#[component]
fn Aspect(mode: RwSignal<String>) -> impl IntoView {
    view! {
        <div>
            <p class=LABEL>"Aspect Ratio"</p>
            <div class="grid grid-cols-4 gap-2">
                {[("auto", "Auto"), ("16:9", "16:9"), ("4:3", "4:3"), ("21:9", "21:9"), ("2.35:1", "2.35:1"), ("1:1", "1:1"), ("9:16", "9:16")].into_iter().map(|(value, label)| view! {
                    <button on:click=move |_| mode.set(value.into()) class=move || format!("rounded px-2 py-1.5 text-sm {}", if mode.get() == value { ON } else { "bg-zinc-700 text-zinc-300" })>{label}</button>
                }).collect_view()}
            </div>
        </div>
    }
}

#[component]
fn JumpTo(v: V, current: RwSignal<f64>, duration: RwSignal<f64>) -> impl IntoView {
    let input = RwSignal::new(String::new());
    let error = RwSignal::new(String::new());
    let submit = move || {
        let Some(t) = parse_time(&input.get_untracked()) else {
            error.set("Invalid format. Use MM:SS or HH:MM:SS.".into());
            return;
        };
        if t < 0.0 {
            error.set("Time is out of range.".into());
            return;
        }
        let d = duration.get_untracked();
        v.set_time(if d > 0.0 { t.min(d) } else { t });
        error.set(String::new());
        input.set(String::new());
    };
    view! {
        <div>
            <p class=LABEL>"Jump to Time"</p>
            <p class="text-zinc-400 text-xs mb-2">{move || format!("Current: {} / {}", short_time(current.get()), short_time(duration.get()))}</p>
            <form class="flex gap-2" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                <input type="text" bind:value=input placeholder="MM:SS or HH:MM:SS" class="bg-zinc-700 text-white rounded px-3 py-2 text-sm w-full outline-none focus:ring-1 ring-white" />
                <button type="submit" class="bg-white text-black px-4 py-2 rounded text-sm font-medium">"Go"</button>
            </form>
            {move || (!error.get().is_empty()).then(|| view! { <p class="text-red-400 text-xs mt-1">{error.get()}</p> })}
        </div>
    }
}

const EFFECTS_KEY: &str = "unified-player-video-effects";

#[component]
fn VideoEffects(filter: RwSignal<String>) -> impl IntoView {
    let fx = RwSignal::new(Effects::default());
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            if let Some(saved) = stored::<Effects>(EFFECTS_KEY) {
                fx.set(saved);
                filter.set(saved.css());
            }
        }
    });
    let apply = move |next: Effects| {
        fx.set(next);
        filter.set(next.css());
        store(EFFECTS_KEY, &next);
    };
    let range = move |label: &'static str,
                      min: f64,
                      max: f64,
                      step: f64,
                      unit: &'static str,
                      get: fn(&Effects) -> f64,
                      set: fn(&mut Effects, f64)| {
        view! {
            <div class="flex items-center gap-3">
                <span class="w-24 text-sm text-zinc-300">{label}</span>
                <input
                    type="range" min=min max=max step=step
                    prop:value=move || fx.with(get)
                    on:input=move |ev| {
                        let mut next = fx.get_untracked();
                        set(&mut next, event_target_value(&ev).parse().unwrap_or(0.0));
                        apply(next);
                    }
                    class="flex-1 accent-white"
                />
                <span class="w-12 text-right text-sm text-zinc-400 tabular-nums">{move || format!("{}{unit}", fx.with(get))}</span>
            </div>
        }
    };
    view! {
        <div class="flex flex-col gap-2 p-3">
            <span class="text-xs font-semibold uppercase tracking-wide text-zinc-500 mb-2">"Video Adjustments"</span>
            {range("Brightness", 0.0, 200.0, 1.0, "%", |f| f.brightness, |f, x| f.brightness = x)}
            {range("Contrast", 0.0, 200.0, 1.0, "%", |f| f.contrast, |f, x| f.contrast = x)}
            {range("Saturation", 0.0, 200.0, 1.0, "%", |f| f.saturation, |f, x| f.saturation = x)}
            {range("Hue", -180.0, 180.0, 1.0, "°", |f| f.hue, |f, x| f.hue = x)}
            {range("Blur", 0.0, 10.0, 0.5, "px", |f| f.blur, |f, x| f.blur = x)}
            <div class="flex items-center gap-2 mt-2 flex-wrap">
                {[("grayscale", (|f: &Effects| f.grayscale) as fn(&Effects) -> bool, (|f: &mut Effects| f.grayscale = !f.grayscale) as fn(&mut Effects)),
                  ("invert", |f: &Effects| f.invert, |f: &mut Effects| f.invert = !f.invert),
                  ("sepia", |f: &Effects| f.sepia, |f: &mut Effects| f.sepia = !f.sepia)]
                    .into_iter()
                    .map(|(name, get, flip)| view! {
                        <button
                            type="button"
                            on:click=move |_| {
                                let mut next = fx.get_untracked();
                                flip(&mut next);
                                apply(next);
                            }
                            class=move || format!("px-3 py-1 rounded text-sm font-medium transition-colors capitalize {}", if fx.with(get) { "bg-white text-black" } else { OFF })
                        >{name}</button>
                    })
                    .collect_view()}
            </div>
            <button
                type="button"
                on:click=move |_| {
                    fx.set(Effects::default());
                    filter.set(String::new());
                    browser::remove(EFFECTS_KEY);
                }
                class="flex items-center gap-1 text-sm text-zinc-400 hover:text-white transition-colors mt-3 self-start"
            >{icons::rotate_ccw("h-3.5 w-3.5")}"Reset"</button>
        </div>
    }
}

const TRANSFORM_KEY: &str = "unified-player-transform";

#[component]
fn TransformTool(transform: RwSignal<String>, alignment: RwSignal<String>) -> impl IntoView {
    let state = RwSignal::new(Transform::default());
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            if let Some(saved) = stored::<Transform>(TRANSFORM_KEY) {
                transform.set(saved.css());
                alignment.set(saved.alignment.clone());
                state.set(saved);
            }
        }
    });
    let apply = move |next: Transform| {
        transform.set(next.css());
        alignment.set(next.alignment.clone());
        store(TRANSFORM_KEY, &next);
        state.set(next);
    };
    let edit = move |f: Box<dyn Fn(&mut Transform)>| {
        let mut next = state.get_untracked();
        f(&mut next);
        apply(next);
    };
    let chip = move |on: bool| {
        format!(
            "px-3 py-1 rounded text-sm font-medium transition-colors {}",
            if on { "bg-white text-black" } else { OFF }
        )
    };
    let grid = [
        [("↖", "top left"), ("↑", "top center"), ("↗", "top right")],
        [
            ("←", "center left"),
            ("·", "center center"),
            ("→", "center right"),
        ],
        [
            ("↙", "bottom left"),
            ("↓", "bottom center"),
            ("↘", "bottom right"),
        ],
    ];
    view! {
        <div class="flex flex-col gap-4 p-3">
            <div>
                <span class=HEAD>"Rotate"</span>
                <div class="flex gap-2">
                    {[0i64, 90, 180, 270].into_iter().map(|deg| view! {
                        <button type="button" on:click=move |_| edit(Box::new(move |t| t.rotate = deg)) class=move || chip(state.with(|s| s.rotate == deg))>{format!("{deg}°")}</button>
                    }).collect_view()}
                </div>
            </div>
            <div>
                <span class=HEAD>"Flip"</span>
                <div class="flex gap-2">
                    <button type="button" on:click=move |_| edit(Box::new(|t| t.flip_h = !t.flip_h)) class=move || chip(state.with(|s| s.flip_h))>"Flip H"</button>
                    <button type="button" on:click=move |_| edit(Box::new(|t| t.flip_v = !t.flip_v)) class=move || chip(state.with(|s| s.flip_v))>"Flip V"</button>
                </div>
            </div>
            <div>
                <span class=HEAD>"Zoom"</span>
                <div class="flex gap-2 flex-wrap">
                    {[("50%", 0.5), ("75%", 0.75), ("100%", 1.0), ("125%", 1.25), ("150%", 1.5), ("200%", 2.0)].into_iter().map(|(label, z)| view! {
                        <button type="button" on:click=move |_| edit(Box::new(move |t| t.zoom = z)) class=move || chip(state.with(|s| s.zoom == z))>{label}</button>
                    }).collect_view()}
                </div>
            </div>
            <div>
                <span class=HEAD>"Video Alignment"</span>
                <div class="inline-grid grid-cols-3 gap-1">
                    {grid.into_iter().flatten().map(|(label, pos)| view! {
                        <button
                            type="button"
                            on:click=move |_| edit(Box::new(move |t| t.alignment = pos.into()))
                            class=move || format!("w-9 h-9 rounded text-sm font-medium transition-colors {}", if state.with(|s| s.alignment == pos) { "bg-white text-black" } else { OFF })
                            aria-label=pos
                        >{label}</button>
                    }).collect_view()}
                </div>
            </div>
            <button
                type="button"
                on:click=move |_| {
                    state.set(Transform::default());
                    transform.set(String::new());
                    alignment.set("center center".into());
                    browser::remove(TRANSFORM_KEY);
                }
                class="flex items-center gap-1 text-sm text-zinc-400 hover:text-white transition-colors self-start"
            >"Reset"</button>
        </div>
    }
}

const SUBTITLES_KEY: &str = "unified-player-subtitles";
const DELAYS_KEY: &str = "unified-player-subtitle-delays";

/// The subtitle delay set on this title, in milliseconds; 0 for any other.
pub fn saved_delay(item_id: &str) -> i64 {
    stored::<Vec<(String, i64)>>(DELAYS_KEY)
        .unwrap_or_default()
        .into_iter()
        .find_map(|(id, ms)| (id == item_id).then_some(ms))
        .unwrap_or(0)
}

/// `all` with this title's delay changed, the latest last. The oldest go beyond 200 titles.
fn with_delay(mut all: Vec<(String, i64)>, item_id: &str, ms: i64) -> Vec<(String, i64)> {
    all.retain(|(id, _)| id != item_id);
    if ms != 0 {
        all.push((item_id.to_owned(), ms));
    }
    let extra = all.len().saturating_sub(200);
    all.split_off(extra)
}

/// Shift every cue on every track by `ms`, from each cue's original time.
#[allow(unused_variables)]
pub fn shift_cues(v: V, ms: i64) {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::JsValue;

        use crate::pages::player::js::{call, get, window};
        thread_local! {
            static ORIGINAL: js_sys::WeakMap = js_sys::WeakMap::new();
        }
        let Some(el) = v.el() else { return };
        let _ = window();
        let tracks = get(&JsValue::from(el), "textTracks");
        let Some(tracks) = tracks else { return };
        let n = get(&tracks, "length")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0) as u32;
        let shift = ms as f64 / 1000.0;
        for i in 0..n {
            let Some(track) = js_sys::Reflect::get_u32(&tracks, i).ok() else {
                continue;
            };
            let Some(cues) = get(&track, "cues") else {
                continue;
            };
            let count = get(&cues, "length").and_then(|x| x.as_f64()).unwrap_or(0.0) as u32;
            for c in 0..count {
                let Ok(cue) = js_sys::Reflect::get_u32(&cues, c) else {
                    continue;
                };
                let Some(cue_obj) = wasm_bindgen::JsCast::dyn_ref::<js_sys::Object>(&cue) else {
                    continue;
                };
                let orig = ORIGINAL.with(|m| {
                    let have = m.get(cue_obj);
                    if have.is_undefined() {
                        let pair = js_sys::Array::of2(
                            &get(&cue, "startTime").unwrap_or(0.into()),
                            &get(&cue, "endTime").unwrap_or(0.into()),
                        );
                        m.set(cue_obj, &pair);
                        pair.into()
                    } else {
                        have
                    }
                });
                let start = js_sys::Reflect::get_u32(&orig, 0)
                    .ok()
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0);
                let end = js_sys::Reflect::get_u32(&orig, 1)
                    .ok()
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0);
                let _ = js_sys::Reflect::set(
                    &cue,
                    &"startTime".into(),
                    &(start + shift).max(0.0).into(),
                );
                let _ =
                    js_sys::Reflect::set(&cue, &"endTime".into(), &(end + shift).max(0.0).into());
            }
        }
        let _ = call;
    }
}

/// The cue style element in `<head>`, created on first use.
#[allow(unused_variables)]
fn inject_cue_style(css: &str) {
    #[cfg(feature = "hydrate")]
    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        let el = match doc.get_element_by_id("unified-subtitle-cue") {
            Some(el) => el,
            None => {
                let Ok(el) = doc.create_element("style") else {
                    return;
                };
                el.set_id("unified-subtitle-cue");
                if let Some(head) = doc.head() {
                    let _ = head.append_child(&el);
                }
                el
            }
        };
        el.set_text_content(Some(css));
    }
}

#[component]
fn SubtitleTools(v: V, delay: RwSignal<i64>, item_id: String) -> impl IntoView {
    let style = RwSignal::new(SubStyle::default());
    let loaded = RwSignal::new(false);
    Effect::new(move |done: Option<()>| {
        if done.is_none() {
            if let Some(saved) = stored::<SubStyle>(SUBTITLES_KEY) {
                style.set(saved);
            }
            loaded.set(true);
        }
    });
    Effect::new(move |_| {
        if !loaded.get() {
            return;
        }
        let s = style.get();
        inject_cue_style(&s.css());
        store(SUBTITLES_KEY, &s);
    });
    let item_id = StoredValue::new(item_id);
    let set_delay = move |ms: i64| {
        delay.set(ms);
        shift_cues(v, ms);
        let all = stored(DELAYS_KEY).unwrap_or_default();
        store(
            DELAYS_KEY,
            &item_id.with_value(|id| with_delay(all, id, ms)),
        );
    };
    let adjust = move |d: i64| set_delay((delay.get_untracked() + d).clamp(-5000, 5000));
    let select_class = "rounded bg-zinc-700 border border-zinc-600 px-2 py-1 text-sm text-zinc-100";
    let btn = "px-2 py-1 rounded bg-zinc-700 hover:bg-zinc-600 text-zinc-100 text-sm";
    let select = move |title: &'static str,
                       options: &'static [(&'static str, &'static str)],
                       get: fn(&SubStyle) -> String,
                       set: fn(&mut SubStyle, String)| {
        view! {
            <div>
                <p class=HEAD>{title}</p>
                <select class=select_class on:change=move |ev| { let v = event_target_value(&ev); style.update(|s| set(s, v)); }>
                    {options.iter().map(|(value, label)| view! { <option value=*value selected=move || style.with(get) == *value>{*label}</option> }).collect_view()}
                </select>
            </div>
        }
    };
    view! {
        <div class="flex flex-col gap-5">
            <div>
                <p class=HEAD>"Subtitle Delay"</p>
                <div class="flex items-center gap-3">
                    <button class=btn on:click=move |_| adjust(-100)>"-100ms"</button>
                    <span class="text-sm text-zinc-300 w-20 text-center tabular-nums">{move || { let d = delay.get(); if d >= 0 { format!("+{d}ms") } else { format!("{d}ms") } }}</span>
                    <button class=btn on:click=move |_| adjust(100)>"+100ms"</button>
                    <Show when=move || delay.get() != 0>
                        <button class="text-xs text-zinc-500 hover:text-zinc-300 transition-colors" on:click=move |_| set_delay(0)>"Reset"</button>
                    </Show>
                </div>
            </div>
            {select("Font Size", &[("80%", "Small (80%)"), ("100%", "Normal (100%)"), ("130%", "Large (130%)"), ("160%", "X-Large (160%)")], |s| s.font_size.clone(), |s, v| s.font_size = v)}
            {select("Font Color", &[("#ffffff", "White"), ("#ffff00", "Yellow"), ("#00ffff", "Cyan")], |s| s.color.clone(), |s, v| s.color = v)}
            {select("Background", &[("transparent", "None"), ("rgba(0,0,0,0.5)", "Dim"), ("rgba(0,0,0,0.8)", "Dark")], |s| s.background.clone(), |s, v| s.background = v)}
            {select("Text Alignment", &[("left", "Left"), ("center", "Center"), ("right", "Right")], |s| s.align.clone(), |s, v| s.align = v)}
            {select("Text Shadow", &[("none", "None"), ("outline", "Outline"), ("drop", "Drop Shadow"), ("glow", "Glow")], |s| s.shadow.clone(), |s, v| s.shadow = v)}
            <div>
                <p class=HEAD>{move || format!("Opacity — {}%", style.with(|s| s.opacity))}</p>
                <input type="range" min="20" max="100" step="5" prop:value=move || style.with(|s| s.opacity) on:input=move |ev| { let o = event_target_value(&ev).parse().unwrap_or(100); style.update(|s| s.opacity = o); } class="w-full accent-zinc-400" />
            </div>
        </div>
    }
}

const EQ_KEY: &str = "unified-player-eq";

#[component]
fn Equalizer(sound: Sound) -> impl IntoView {
    let (enabled, preset, gains) = (sound.eq_on, sound.preset, sound.eq);
    let set = move |values: [f64; 10]| {
        gains.set(values);
        preset.set(preset_name(&values).to_owned());
        sound.eq_changed();
    };
    let toggle = move || {
        enabled.update(|on| *on = !*on);
        sound.eq_changed();
    };
    let band = move |i: usize, value: f64| {
        let mut values = gains.get_untracked();
        values[i] = value;
        set(values);
    };
    view! {
        <div class="flex flex-col gap-3 p-3">
            <span class="text-zinc-400 text-xs uppercase tracking-wide">"Equalizer"</span>
            <button
                type="button"
                on:click=move |_| toggle()
                class=move || format!("self-start rounded px-3 py-1.5 text-sm font-medium transition-colors {}", if enabled.get() { "bg-green-600 text-white hover:bg-green-500" } else { OFF })
            >{move || if enabled.get() { "EQ On" } else { "Enable EQ" }}</button>
            <div class="flex flex-wrap gap-1">
                {EQ_PRESETS.into_iter().map(|(name, values)| view! {
                    <button type="button" on:click=move |_| set(values) class=move || format!("rounded px-2 py-1 text-xs transition-colors {}", if preset.get() == name { ON } else { OFF })>{name}</button>
                }).collect_view()}
            </div>
            <div class="flex flex-col gap-2">
                {EQ_FREQUENCIES.into_iter().enumerate().map(|(i, f)| view! {
                    <div class="flex items-center gap-3">
                        <span class="w-12 text-xs text-zinc-400 text-right">{if f < 1000.0 { format!("{f}Hz") } else { format!("{}k", f / 1000.0) }}</span>
                        <input type="range" min="-12" max="12" step="0.5" prop:value=move || gains.with(|g| g[i]) on:input=move |ev| band(i, event_target_value(&ev).parse().unwrap_or(0.0)) class="flex-1 accent-white" />
                        <span class="w-10 text-right text-xs text-zinc-400 tabular-nums">{move || { let g = gains.with(|g| g[i]); format!("{}{g:.1}", if g > 0.0 { "+" } else { "" }) }}</span>
                    </div>
                }).collect_view()}
            </div>
        </div>
    }
}

const AUDIO_KEY: &str = "unified-player-audio";

#[component]
fn AudioTools(sound: Sound) -> impl IntoView {
    let Sound {
        gain,
        compressor,
        pan,
        normalizer,
        gate,
        threshold,
        karaoke,
        ..
    } = sound;
    let flip = move |sig: RwSignal<bool>| {
        sig.update(|on| *on = !*on);
        sound.changed();
    };

    let toggle = move |sig: RwSignal<bool>, active_class: &'static str| {
        move || {
            format!(
                "rounded px-3 py-1.5 text-sm font-medium transition-colors {}",
                if sig.get() { active_class } else { OFF }
            )
        }
    };
    let label = move |sig: RwSignal<bool>| move || if sig.get() { "Active" } else { "Off" };
    let head = "text-zinc-400 text-xs uppercase tracking-wide";
    view! {
        <div class="flex flex-col gap-4 p-3">
            <div class="flex flex-col gap-2">
                <span class=head>"Volume Boost"</span>
                <div class="flex items-center gap-3">
                    <input
                        type="range" min="0" max="2" step="0.05"
                        prop:value=move || gain.get()
                        on:input=move |ev| {
                            let x: f64 = event_target_value(&ev).parse().unwrap_or(1.0);
                            gain.set(x);
                            sound.changed();
                        }
                        class="flex-1 accent-white"
                    />
                    <span class="w-12 text-right text-sm text-zinc-400 tabular-nums">{move || format!("{}%", (gain.get() * 100.0).round())}</span>
                </div>
            </div>
            <div class="flex flex-col gap-2">
                <span class=head>"Compressor"</span>
                <div class="flex items-center gap-3">
                    <button
                        type="button"
                        on:click=move |_| flip(compressor)
                        class=toggle(compressor, "bg-green-600 text-white hover:bg-green-500")
                    >{label(compressor)}</button>
                    <span class="text-sm text-zinc-400">{move || format!("Compressor: {}", if compressor.get() { "Active" } else { "Off" })}</span>
                </div>
            </div>
            <div class="flex flex-col gap-2">
                <span class=head>"Stereo Pan"</span>
                <div class="flex items-center gap-3">
                    <span class="text-xs text-zinc-400 w-4">"L"</span>
                    <input
                        type="range" min="-1" max="1" step="0.05"
                        prop:value=move || pan.get()
                        on:input=move |ev| {
                            let x: f64 = event_target_value(&ev).parse().unwrap_or(0.0);
                            pan.set(x);
                            sound.changed();
                        }
                        class="flex-1 accent-white"
                    />
                    <span class="text-xs text-zinc-400 w-4 text-right">"R"</span>
                </div>
                <div class="flex items-center gap-2">
                    <span class="text-xs text-zinc-500 tabular-nums">{move || { let p = pan.get(); if p == 0.0 { "Center".to_owned() } else if p < 0.0 { format!("L {}%", (p.abs() * 100.0).round()) } else { format!("R {}%", (p * 100.0).round()) } }}</span>
                    <button
                        type="button"
                        on:click=move |_| {
                            pan.set(0.0);
                            sound.changed();
                        }
                        class="flex items-center gap-1 text-xs text-zinc-400 hover:text-white transition-colors"
                    >{icons::rotate_ccw("h-3 w-3")}"Center"</button>
                </div>
            </div>
            <div class="flex flex-col gap-2">
                <span class=head>"Volume Normalizer"</span>
                <div class="flex items-center gap-3">
                    <button
                        type="button"
                        on:click=move |_| flip(normalizer)
                        class=toggle(normalizer, "bg-blue-600 text-white hover:bg-blue-500")
                    >{label(normalizer)}</button>
                    <span class="text-xs text-zinc-500">"Auto-adjusts gain to target consistent loudness"</span>
                </div>
                <Show when=move || normalizer.get() && gate.get()>
                    <span class="text-xs text-amber-400">"Normalizer takes priority over Noise Gate when both are on"</span>
                </Show>
            </div>
            <div class="flex flex-col gap-2">
                <span class=head>"Noise Gate"</span>
                <div class="flex items-center gap-3">
                    <button
                        type="button"
                        on:click=move |_| flip(gate)
                        class=toggle(gate, "bg-orange-600 text-white hover:bg-orange-500")
                    >{label(gate)}</button>
                    <span class="text-xs text-zinc-500">"Mute below threshold"</span>
                </div>
                <div class="flex items-center gap-3">
                    <span class="text-xs text-zinc-400 w-16">"Threshold"</span>
                    <input
                        type="range" min="0.01" max="0.3" step="0.01"
                        prop:value=move || threshold.get()
                        on:input=move |ev| {
                            let x: f64 = event_target_value(&ev).parse().unwrap_or(0.05);
                            threshold.set(x);
                            sound.changed();
                        }
                        class="flex-1 accent-white"
                    />
                    <span class="w-10 text-right text-xs text-zinc-400 tabular-nums">{move || format!("{:.2}", threshold.get())}</span>
                </div>
                <Show when=move || normalizer.get() && gate.get()>
                    <span class="text-xs text-amber-400">"Noise Gate inactive while Normalizer is on"</span>
                </Show>
            </div>
            <div class="flex flex-col gap-2">
                <span class=head>"Karaoke / Vocal Remover"</span>
                <div class="flex items-center gap-3">
                    <button
                        type="button"
                        on:click=move |_| flip(karaoke)
                        class=toggle(karaoke, "bg-purple-600 text-white hover:bg-purple-500")
                    >{label(karaoke)}</button>
                    <span class="text-xs text-zinc-500">"Phase-cancels center-panned audio (vocals)"</span>
                </div>
            </div>
        </div>
    }
}

fn new_id() -> String {
    #[cfg(feature = "hydrate")]
    {
        use crate::pages::player::js::{call, get, window};
        if let Some(id) = get(&window(), "crypto")
            .and_then(|c| call(&c, "randomUUID", &[]))
            .and_then(|v| v.as_string())
        {
            return id;
        }
    }
    format!("{:x}", crate::ui::now_ms())
}

#[component]
fn Bookmarks(v: V, current: RwSignal<f64>, storage_key: String) -> impl IntoView {
    let key = StoredValue::new(storage_key);
    let marks = RwSignal::new(stored::<Vec<Bookmark>>(&key.get_value()).unwrap_or_default());
    let editing = RwSignal::new(None::<String>);
    let text = RwSignal::new(String::new());
    let input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |done: Option<()>| {
        // Read again in the browser: the first value above is the server's (empty).
        if done.is_none() {
            marks.set(stored::<Vec<Bookmark>>(&key.get_value()).unwrap_or_default());
        }
    });
    let save = move || store(&key.get_value(), &marks.get_untracked());
    Effect::new(move |_| {
        if editing.get().is_some() {
            browser::after(0, move || {
                #[cfg(feature = "hydrate")]
                if let Some(el) = input.get_untracked() {
                    let _ = el.focus();
                }
            });
        }
    });
    let commit = move || {
        if let Some(id) = editing.get_untracked() {
            let label = text.get_untracked();
            marks.update(|m| {
                if let Some(b) = m.iter_mut().find(|b| b.id == id) {
                    b.label = label;
                }
            });
            save();
        }
        editing.set(None);
        text.set(String::new());
    };
    view! {
        <div>
            <p class=LABEL>"Bookmarks"</p>
            <button
                on:click=move |_| {
                    let time = if v.present() { v.time() } else { current.get_untracked() };
                    marks.update(|m| {
                        m.push(Bookmark { id: new_id(), label: mm_ss(time), time });
                        m.sort_by(|a, b| a.time.total_cmp(&b.time));
                    });
                    save();
                }
                class="bg-zinc-700 hover:bg-zinc-600 text-sm rounded px-3 py-1.5 text-white mb-3"
            >"Add Bookmark"</button>
            {move || {
                let list = marks.get();
                if list.is_empty() {
                    return view! { <p class="text-zinc-500 text-sm">"No bookmarks yet"</p> }.into_any();
                }
                view! {
                    <ul class="flex flex-col gap-1">
                        {list.into_iter().map(|b| {
                            let id = b.id.clone();
                            let (id2, id3) = (id.clone(), id.clone());
                            let label = b.label.clone();
                            let time = b.time;
                            view! {
                                <li class="flex items-center gap-2 bg-zinc-800 rounded px-2 py-1.5">
                                    <span class="text-zinc-400 text-xs font-mono w-10 shrink-0">{mm_ss(time)}</span>
                                    {move || if editing.get().as_deref() == Some(id.as_str()) {
                                        view! {
                                            <input
                                                node_ref=input
                                                type="text"
                                                bind:value=text
                                                on:blur=move |_| commit()
                                                on:keydown=move |e| match e.key().as_str() {
                                                    "Enter" => commit(),
                                                    "Escape" => {
                                                        editing.set(None);
                                                        text.set(String::new());
                                                    }
                                                    _ => {}
                                                }
                                                class="flex-1 bg-zinc-700 text-white text-sm rounded px-2 py-0.5 outline-none focus:ring-1 ring-white"
                                            />
                                        }.into_any()
                                    } else {
                                        let (l, id) = (label.clone(), id.clone());
                                        view! {
                                            <span
                                                on:click=move |_| {
                                                    text.set(l.clone());
                                                    editing.set(Some(id.clone()));
                                                }
                                                class="flex-1 text-white text-sm cursor-text truncate"
                                            >{label.clone()}</span>
                                        }.into_any()
                                    }}
                                    <button on:click=move |_| v.set_time(time) class="bg-zinc-700 hover:bg-zinc-600 text-xs text-white rounded px-2 py-0.5 shrink-0">"Go"</button>
                                    <button
                                        on:click=move |_| {
                                            let id = id2.clone();
                                            marks.update(|m| m.retain(|b| b.id != id));
                                            save();
                                        }
                                        class="text-zinc-500 hover:text-red-400 shrink-0"
                                        aria-label=format!("Delete bookmark {id3}")
                                    >{icons::x("h-3.5 w-3.5")}</button>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                }.into_any()
            }}
        </div>
    }
}

#[component]
fn Chapters(v: V, current: RwSignal<f64>, chapters: Vec<Chapter>) -> impl IntoView {
    if chapters.is_empty() {
        return view! { <div><p class=LABEL>"Chapters"</p><p class="text-zinc-500 text-sm">"No chapters available"</p></div> }.into_any();
    }
    let times: Vec<f64> = chapters
        .iter()
        .map(|c| c.start_position_ticks as f64 / 10_000_000.0)
        .collect();
    let times = StoredValue::new(times);
    let count = chapters.len() as i64;
    let index = Memo::new(move |_| {
        let t = current.get();
        times.with_value(|ts| {
            ts.iter()
                .rposition(|s| *s <= t)
                .map(|i| i as i64)
                .unwrap_or(-1)
        })
    });
    let go = move |i: i64| {
        times.with_value(|ts| {
            if let Some(t) = ts.get(i as usize) {
                v.set_time(*t)
            }
        })
    };
    let btn = "flex items-center gap-1 bg-zinc-700 hover:bg-zinc-600 text-white text-sm rounded px-2 py-1 disabled:opacity-40 disabled:cursor-not-allowed";
    view! {
        <div>
            <p class=LABEL>"Chapters"</p>
            <div class="flex gap-2 mb-3">
                <button on:click=move |_| { let i = index.get_untracked(); if i > 0 { go(i - 1) } } disabled=move || index.get() <= 0 class=btn>{icons::chevron_left("h-3.5 w-3.5")}"Prev"</button>
                <button on:click=move |_| { let i = index.get_untracked(); if i < count - 1 { go(i + 1) } } disabled=move || index.get() >= count - 1 class=btn>"Next"{icons::chevron_right("h-3.5 w-3.5")}</button>
            </div>
            <ul class="flex flex-col gap-0.5">
                {chapters.into_iter().enumerate().map(|(i, c)| {
                    let i = i as i64;
                    let start = c.start_position_ticks as f64 / 10_000_000.0;
                    view! {
                        <li on:click=move |_| v.set_time(start) class=move || format!("py-2 px-3 rounded cursor-pointer flex justify-between {}", if index.get() == i { "bg-zinc-700 text-white" } else { "text-zinc-300 hover:bg-zinc-800" })>
                            <span class="text-sm truncate">{c.name.clone()}</span>
                            <span class="text-xs text-zinc-400 shrink-0 ml-2 font-mono">{mm_ss(start)}</span>
                        </li>
                    }
                }).collect_view()}
            </ul>
        </div>
    }
    .into_any()
}

/// Save the current frame as a PNG; false when there is no frame to save.
#[allow(unused_variables)]
fn snapshot(v: V, title: &str) -> bool {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::{closure::Closure, JsCast, JsValue};

        use crate::pages::player::js::{call, get};
        let Some(el) = v.el() else { return false };
        let (w, h) = (el.video_width(), el.video_height());
        if w == 0 || h == 0 {
            return false;
        }
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return false;
        };
        let Ok(canvas) = doc.create_element("canvas") else {
            return false;
        };
        let canvas: JsValue = canvas.into();
        let _ = js_sys::Reflect::set(&canvas, &"width".into(), &w.into());
        let _ = js_sys::Reflect::set(&canvas, &"height".into(), &h.into());
        let Some(ctx) = call(&canvas, "getContext", &["2d".into()]) else {
            return false;
        };
        if js_sys::Reflect::get(&ctx, &"drawImage".into()).is_err() {
            return false;
        }
        if call(&ctx, "drawImage", &[JsValue::from(el), 0.into(), 0.into()]).is_none() {
            return false;
        }
        let name = format!("{title}-{}.png", crate::ui::now_ms());
        let done = Closure::once_into_js(move |blob: JsValue| {
            if blob.is_null() || blob.is_undefined() {
                return;
            }
            let Some(url_ns) = get(&crate::pages::player::js::window(), "URL") else {
                return;
            };
            let Some(url) = call(&url_ns, "createObjectURL", &[blob]) else {
                return;
            };
            if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                if let Ok(a) = doc.create_element("a") {
                    let _ = a.set_attribute("href", &url.as_string().unwrap_or_default());
                    let _ = a.set_attribute("download", &name);
                    if let Some(a) = a.dyn_ref::<web_sys::HtmlElement>() {
                        a.click();
                    }
                }
            }
            crate::browser::after(10_000, move || {
                call(&url_ns, "revokeObjectURL", &[url]);
            });
        });
        call(&canvas, "toBlob", &[done, "image/png".into()]).is_some()
    }
    #[cfg(not(feature = "hydrate"))]
    false
}

#[component]
fn Snapshot(v: V, title: String) -> impl IntoView {
    let feedback = RwSignal::new("");
    let title = StoredValue::new(title);
    view! {
        <div>
            <p class=LABEL>"Snapshot"</p>
            <button
                on:click=move |_| {
                    feedback.set(if snapshot(v, &title.get_value()) { "saved" } else { "error" });
                    browser::after(2000, move || {
                        let _ = feedback.try_set("");
                    });
                }
                class="flex items-center gap-2 bg-zinc-700 hover:bg-zinc-600 px-4 py-2 rounded text-sm text-white"
            >{icons::camera("h-4 w-4")}"Take Snapshot"</button>
            {move || match feedback.get() {
                "saved" => Some(view! { <p class="text-green-400 text-sm mt-2">"Saved!"</p> }.into_any()),
                "error" => Some(view! { <p class="text-red-400 text-sm mt-2">"No video loaded"</p> }.into_any()),
                _ => None,
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_formats() {
        assert_eq!(short_time(75.0), "1:15");
        assert_eq!(short_time(3725.0), "62:05");
        assert_eq!(mm_ss(75.0), "01:15");
        assert_eq!(detailed_time(3725.25), "01:02:05.250");
        assert_eq!(parse_time("1:15"), Some(75.0));
        assert_eq!(parse_time("1:02:05"), Some(3725.0));
        assert_eq!(parse_time("75"), None);
        assert_eq!(parse_time("a:b"), None);
    }

    #[test]
    fn sound_tools_are_only_used_when_one_is_set() {
        let read = |raw: &str| serde_json::from_str::<AudioPrefs>(raw).unwrap();
        assert!(!read("{}").changes_sound());
        assert!(
            !read(r#"{"gain":1,"pan":0,"karaoke":false,"noiseGateThreshold":0.1}"#).changes_sound()
        );
        assert!(read(r#"{"gain":1.5}"#).changes_sound());
        assert!(read(r#"{"pan":-0.5}"#).changes_sound());
        assert!(read(r#"{"normalizer":true}"#).changes_sound());
        assert_eq!(preset_name(&[0.0; 10]), "Flat");
        assert_eq!(preset_name(&EQ_PRESETS[1].1), "Rock");
        assert_eq!(preset_name(&[1.0; 10]), "Custom");
    }

    #[test]
    fn the_equalizer_switch_is_saved_with_its_bands() {
        let bands = EQ_PRESETS[1].1;
        let raw = serde_json::to_string(&SavedEq::Now { on: true, bands }).unwrap();
        let read = |raw: &str| serde_json::from_str::<SavedEq>(raw).unwrap().read();
        assert_eq!(read(&raw), (true, bands));
        // As the old player saved it.
        let old = serde_json::to_string(&bands).unwrap();
        assert_eq!(read(&old), (false, bands));
    }

    #[test]
    fn a_subtitle_delay_belongs_to_one_title() {
        let all = with_delay(Vec::new(), "a", 300);
        let all = with_delay(all, "b", -100);
        assert_eq!(all, [("a".to_owned(), 300), ("b".to_owned(), -100)]);
        assert_eq!(with_delay(all, "a", 0), [("b".to_owned(), -100)]);
        let many = (0..200).map(|i| (i.to_string(), 100)).collect();
        let many = with_delay(many, "new", 100);
        assert_eq!((many.len(), many[0].0.as_str()), (200, "1"));
    }

    #[test]
    fn css_builders() {
        assert_eq!(
            Effects::default().css(),
            "brightness(100%) contrast(100%) saturate(100%) hue-rotate(0deg)"
        );
        let fx = Effects {
            blur: 1.5,
            sepia: true,
            ..Default::default()
        };
        assert!(fx.css().ends_with("blur(1.5px) sepia(100%)"));
        assert_eq!(Transform::default().css(), "");
        let t = Transform {
            rotate: 90,
            flip_h: true,
            zoom: 1.5,
            ..Default::default()
        };
        assert_eq!(t.css(), "rotate(90deg) scaleX(-1) scale(1.5)");
        let s: SubStyle = serde_json::from_str(r#"{"delay":200,"fontSize":"130%"}"#).unwrap();
        assert!(s.css().contains("font-size: 130%") && s.css().contains("opacity: 1"));
        // Stronger than the player's `::cue` rule, and silent about what was not changed.
        assert!(s.css().starts_with("video::cue {"));
        assert!(!s.css().contains("color"), "{}", s.css());
    }
}
