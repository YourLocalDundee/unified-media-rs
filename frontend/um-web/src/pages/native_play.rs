//! How the installed apps play a file without the server converting it.
//!
//! In a browser the server decides, for what every browser can play. The TV app and the Android
//! app can play far more, so there the player asks the device and goes through [`ways`] in order:
//! the file as stored, the Android app's own player, the stored picture with only the sound
//! converted, and last the full conversion. When one fails on a device after all, the next is used.

use super::player::V;

/// One way of playing a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// The file as stored, in the page's own `<video>`.
    Stored,
    /// The file as stored, in the Android app's player.
    Native,
    /// The picture as stored; only the sound is converted.
    KeepPicture,
    /// Everything converted, as for a browser.
    Convert,
}

/// What this device can do. All false in a browser, which keeps the server's choice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Device {
    /// One of the installed apps.
    pub app: bool,
    /// The Android app, in a version that has its own player.
    pub native: bool,
    /// Can play this file's picture and sound as stored.
    pub picture: bool,
    pub sound: bool,
    /// Can take this file's picture in pieces, with other sound.
    pub pieces: bool,
    /// Can switch between a stored file's sound tracks.
    pub switches: bool,
}

/// The type to ask a device about, for a picture codec as ffprobe names it. Ten-bit, because
/// nearly all of the library's HEVC and AV1 is.
#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
fn picture_type(codec: &str) -> Option<&'static str> {
    match codec.to_ascii_lowercase().as_str() {
        "h264" | "avc" => Some("avc1.640028"),
        "hevc" | "h265" => Some("hvc1.2.4.L120.B0"),
        "av1" => Some("av01.0.08M.10"),
        _ => None,
    }
}

/// The same for sound. `None` for what no web page plays, DTS above all.
#[cfg_attr(not(feature = "hydrate"), allow(dead_code))]
fn sound_type(codec: &str) -> Option<&'static str> {
    match codec.to_ascii_lowercase().as_str() {
        "aac" => Some("mp4a.40.2"),
        "mp3" => Some("mp3"),
        "ac3" => Some("ac-3"),
        "eac3" => Some("ec-3"),
        "opus" => Some("opus"),
        "flac" => Some("flac"),
        _ => None,
    }
}

/// The ways to play sound track `rel` of a file on this device, best first, never empty.
pub fn ways(device: Device, rel: i64) -> Vec<Way> {
    if !device.app {
        return vec![Way::Convert];
    }
    let mut out = Vec::new();
    // A page that cannot switch plays the first sound track whatever was asked for.
    if device.picture && device.sound && (device.switches || rel == 0) {
        out.push(Way::Stored);
    }
    if device.native {
        out.push(Way::Native);
    }
    if device.pieces {
        out.push(Way::KeepPicture);
    }
    out.push(Way::Convert);
    out
}

/// Ask the device about a file with this picture and sound.
#[allow(unused_variables)]
pub fn device(video_codec: &str, audio_codec: &str) -> Device {
    #[cfg(feature = "hydrate")]
    {
        use super::player::js::{call, document, get, window};
        use wasm_bindgen::JsValue;

        let w = window();
        let native = get(&w, "umNativeMark").is_some();
        let tv = get(&document(), "documentElement")
            .and_then(|e| get(&e, "classList"))
            .and_then(|c| call(&c, "contains", &["tv-mode".into()]))
            .is_some_and(|on| on.is_truthy());
        if !native && !tv {
            return Device::default();
        }
        let probe = call(&document(), "createElement", &["video".into()]).unwrap_or(JsValue::NULL);
        let plays = |codec: Option<&str>| {
            codec.is_some_and(|c| {
                call(
                    &probe,
                    "canPlayType",
                    &[format!("video/mp4; codecs=\"{c}\"").into()],
                )
                .and_then(|a| a.as_string())
                .is_some_and(|a| !a.is_empty())
            })
        };
        let picture = picture_type(video_codec);
        let pieces = picture.is_some_and(|p| {
            get(&w, "MediaSource")
                .and_then(|m| {
                    call(
                        &m,
                        "isTypeSupported",
                        &[format!("video/mp4; codecs=\"{p},mp4a.40.2\"").into()],
                    )
                })
                .is_some_and(|a| a.is_truthy())
        });
        return Device {
            app: true,
            native,
            picture: plays(picture),
            sound: plays(sound_type(audio_codec)),
            pieces,
            switches: get(&probe, "audioTracks").is_some(),
        };
    }
    #[cfg(not(feature = "hydrate"))]
    Device::default()
}

/// Tell the app's player whether the next address is for it, and with which sound track.
#[allow(unused_variables)]
pub fn mark(v: V, way: Way, rel: i64) {
    #[cfg(feature = "hydrate")]
    if let Some(el) = v.el() {
        let track = if way == Way::Native { rel } else { -1 };
        super::player::js::call(
            &super::player::js::window(),
            "umNativeMark",
            &[el.into(), (track as f64).into()],
        );
    }
}

/// Whether any sound of the stored file has been decoded. True where the page cannot tell.
#[allow(unused_variables)]
pub fn has_sound(v: V) -> bool {
    #[cfg(feature = "hydrate")]
    if let Some(el) = v.el() {
        let el = el.into();
        let decoded = |what| super::player::js::get(&el, what).and_then(|n| n.as_f64());
        // Samsung TVs have the counters and leave both at zero, whatever is playing.
        return decoded("webkitAudioDecodedByteCount").is_none_or(|n| n > 0.0)
            || decoded("webkitVideoDecodedByteCount").is_none_or(|n| n <= 0.0);
    }
    true
}

/// Turn on sound track `rel` of the stored file and the others off. False when the device does not
/// list the file's tracks after all.
#[allow(unused_variables)]
pub fn pick_sound(v: V, rel: i64, count: usize) -> bool {
    #[cfg(feature = "hydrate")]
    if let Some(el) = v.el() {
        use super::player::js::get;
        use wasm_bindgen::JsValue;

        let Some(list) = get(&JsValue::from(el), "audioTracks") else {
            return rel == 0;
        };
        let n = get(&list, "length").and_then(|n| n.as_f64()).unwrap_or(0.0) as usize;
        if n != count {
            return rel == 0;
        }
        // On before off, so the sound never stops in between.
        for on in [true, false] {
            for i in 0..n {
                if (i as i64 == rel) != on {
                    continue;
                }
                if let Ok(t) = js_sys::Reflect::get_u32(&list, i as u32) {
                    let is = get(&t, "enabled").is_some_and(|e| e.is_truthy());
                    if is != on {
                        let _ = js_sys::Reflect::set(&t, &"enabled".into(), &on.into());
                    }
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const TV: Device = Device {
        app: true,
        native: false,
        picture: true,
        sound: true,
        pieces: true,
        switches: true,
    };
    const PHONE: Device = Device {
        native: true,
        switches: false,
        ..TV
    };

    #[test]
    fn a_browser_keeps_the_servers_choice() {
        assert_eq!(ways(Device::default(), 0), [Way::Convert]);
    }

    #[test]
    fn the_tv_plays_the_file_and_switches_its_sound() {
        assert_eq!(ways(TV, 0)[0], Way::Stored);
        assert_eq!(ways(TV, 1)[0], Way::Stored);
        // DTS, which it has no decoder for: the picture is still not converted.
        let dts = Device { sound: false, ..TV };
        assert_eq!(ways(dts, 0), [Way::KeepPicture, Way::Convert]);
    }

    #[test]
    fn the_phone_app_plays_the_rest_itself() {
        assert_eq!(ways(PHONE, 0)[0], Way::Stored);
        assert_eq!(ways(PHONE, 1)[0], Way::Native);
        let dolby = Device {
            sound: false,
            ..PHONE
        };
        assert_eq!(
            ways(dolby, 0),
            [Way::Native, Way::KeepPicture, Way::Convert]
        );
        // An app from before it had a player of its own.
        let old = Device {
            app: false,
            ..PHONE
        };
        assert_eq!(ways(old, 0), [Way::Convert]);
    }

    #[test]
    fn dts_is_asked_of_no_web_page() {
        assert_eq!(sound_type("dts"), None);
        assert_eq!(sound_type("EAC3"), Some("ec-3"));
        assert_eq!(picture_type("mpeg4"), None);
    }
}
