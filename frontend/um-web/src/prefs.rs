//! The viewer's local preferences, the reference's `useSettings`: the same two local-storage keys
//! and the same defaults, so preferences set in the old app carry over.
//!
//! The server renders with the defaults; the browser loads the stored values right after
//! hydrating, so the two first renders agree.

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

const PLAYBACK_KEY: &str = "unified-playback-prefs";
const DISPLAY_KEY: &str = "unified-display-prefs";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlaybackPrefs {
    /// Max bitrate in bits per second; 0 is "auto".
    pub quality: i64,
    pub audio_lang: String,
    pub subtitle_lang: String,
    pub subtitle_size: String,
    pub subtitle_bg: String,
    pub subtitle_color: String,
    pub auto_play_next: bool,
    pub auto_play_delay: i64,
    pub skip_intro: bool,
    pub resume_mode: String,
    pub hw_accel: String,
}

impl Default for PlaybackPrefs {
    fn default() -> Self {
        Self {
            quality: 0,
            audio_lang: "en".into(),
            subtitle_lang: String::new(),
            subtitle_size: "normal".into(),
            subtitle_bg: "semi".into(),
            subtitle_color: "white".into(),
            auto_play_next: true,
            auto_play_delay: 10,
            skip_intro: false,
            resume_mode: "resume".into(),
            hw_accel: "auto".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DisplayPrefs {
    pub show_continue_watching: bool,
    pub show_recently_added: bool,
    /// 0 is "all".
    pub carousel_limit: usize,
    pub default_view: String,
    pub poster_size: String,
    pub show_type_badge: bool,
    pub show_year: bool,
    pub sidebar_collapsed: bool,
    pub sidebar_labels: bool,
}

impl Default for DisplayPrefs {
    fn default() -> Self {
        Self {
            show_continue_watching: true,
            show_recently_added: true,
            carousel_limit: 10,
            default_view: "grid".into(),
            poster_size: "medium".into(),
            show_type_badge: true,
            show_year: true,
            sidebar_collapsed: false,
            sidebar_labels: true,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Prefs {
    pub display: RwSignal<DisplayPrefs>,
    pub playback: RwSignal<PlaybackPrefs>,
}

impl Prefs {
    pub fn set_display(&self, change: impl FnOnce(&mut DisplayPrefs)) {
        self.display.update(change);
        if let Ok(raw) = serde_json::to_string(&self.display.get_untracked()) {
            crate::browser::save(DISPLAY_KEY, &raw);
        }
    }

    pub fn set_playback(&self, change: impl FnOnce(&mut PlaybackPrefs)) {
        self.playback.update(change);
        if let Ok(raw) = serde_json::to_string(&self.playback.get_untracked()) {
            crate::browser::save(PLAYBACK_KEY, &raw);
        }
    }
}

fn stored<T: for<'de> Deserialize<'de>>(key: &str) -> Option<T> {
    crate::browser::load(key).and_then(|raw| serde_json::from_str(&raw).ok())
}

pub fn provide_prefs() {
    let prefs = Prefs {
        display: RwSignal::new(DisplayPrefs::default()),
        playback: RwSignal::new(PlaybackPrefs::default()),
    };
    Effect::new(move |_| {
        if let Some(display) = stored(DISPLAY_KEY) {
            prefs.display.set(display);
        }
        if let Some(playback) = stored(PLAYBACK_KEY) {
            prefs.playback.set(playback);
        }
    });
    // A change made in another tab reaches this one too.
    #[cfg(feature = "hydrate")]
    {
        let handle = window_event_listener_untyped("storage", move |_| {
            let display = stored(DISPLAY_KEY).unwrap_or_default();
            if prefs.display.with_untracked(|now| *now != display) {
                prefs.display.set(display);
            }
            let playback = stored(PLAYBACK_KEY).unwrap_or_default();
            if prefs.playback.with_untracked(|now| *now != playback) {
                prefs.playback.set(playback);
            }
        });
        on_cleanup(move || handle.remove());
    }
    provide_context(prefs);
}

pub fn use_prefs() -> Prefs {
    expect_context::<Prefs>()
}
