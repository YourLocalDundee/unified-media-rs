//! Fake-upscale detection, ported from `app/src/lib/automation/fake-upscale.ts`.
//!
//! Some releases claim 2160p but are an upscaled re-label of a lower-resolution source with no
//! added detail. A genuine 2160p file, even an efficiently encoded anime release, still carries
//! four times the pixel data of 1080p and clears a conservative size floor; a relabel does not.
//!
//! This is a soft, informational signal — the caller applies a ranking penalty, never a hard gate.
//!
//! Scoped to the 2160p claim on purpose. Legitimate 720p/1080p bitrates vary by three to five
//! times between anime and live action, so no universal floor exists at those resolutions that
//! would not false-positive on small anime encodes — exactly the content this must not break. The
//! floor is permissive for the same reason (calibrated to ~24-minute episodes, with a flat
//! movie floor because an indexer result never carries a runtime), so it only catches releases
//! dramatically undersized for any real 4K source. That trades missing sophisticated fakes for
//! near-zero false positives.

use std::sync::LazyLock;

use regex::Regex;

use crate::js::{captures_asserted, char_at, char_before, re};
use crate::MediaType;

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
const MOVIE_2160P_FLOOR_BYTES: f64 = 2.5 * GB;
const EPISODE_2160P_FLOOR_BYTES: f64 = 0.6 * GB;

/// Mirrors the grabber's pack-range shape: a real multi-episode pack scales the per-episode floor
/// by however many episodes its title's numeric range covers.
static PACK_RANGE_RE: LazyLock<Regex> =
    LazyLock::new(|| re("([0-9]{2,4})\\s*[-–~]\\s*([0-9]{2,4})"));

/// How many episodes a pack title claims, or 1 when it is not a range.
fn estimate_pack_episode_count(title: &str) -> u32 {
    // The old app pattern brackets the range with `(?<![0-9])` / `(?![0-9])` so a longer digit run is
    // not misread as a range.
    let caps = captures_asserted(&PACK_RANGE_RE, title, |c| {
        let m = c.get(0).expect("group 0");
        !char_before(title, m.start()).is_some_and(|c| c.is_ascii_digit())
            && !char_at(title, m.end()).is_some_and(|c| c.is_ascii_digit())
    });
    let Some(caps) = caps else { return 1 };

    let (Ok(a), Ok(b)) = (caps[1].parse::<u32>(), caps[2].parse::<u32>()) else {
        return 1;
    };
    if b <= a {
        return 1;
    }
    let count = b - a + 1;
    // Sanity cap: a nonsensical range (a resolution or CRC digit pair misread as one) must not
    // inflate the floor to something absurd.
    if count < 2000 {
        count
    } else {
        1
    }
}

/// Outcome of the check, carrying the reason so the UI can explain a de-prioritised release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpscaleCheck {
    pub suspicious: bool,
    pub reason: Option<&'static str>,
}

const UPSCALE_REASON: &str =
    "Claims 2160p but is far smaller than a real 4K source — likely an upscaled re-label";

/// Fires only for a release whose parsed resolution is 2160p; everything else — including an
/// unparseable resolution — comes back not suspicious. This is a targeted fake-4K check, not a
/// general quality gate.
///
/// The size is a float because the episode floor is one (0.6 GB is not a whole number of bytes)
/// and the comparison against it is exact — the corpus probes the floor at equality. Callers pass
/// `result.size as f64`.
pub fn detect_suspicious_upscale(
    resolution: Option<&str>,
    media_type: MediaType,
    size_bytes: f64,
    title: &str,
) -> UpscaleCheck {
    let clean = UpscaleCheck {
        suspicious: false,
        reason: None,
    };
    // NaN is rejected alongside a zero or negative size, as the old app's truthiness check does.
    if !resolution.unwrap_or("").eq_ignore_ascii_case("2160p")
        || size_bytes.is_nan()
        || size_bytes <= 0.0
    {
        return clean;
    }

    let floor = match media_type {
        MediaType::Movie => MOVIE_2160P_FLOOR_BYTES,
        MediaType::Tv => EPISODE_2160P_FLOOR_BYTES * f64::from(estimate_pack_episode_count(title)),
    };

    if size_bytes < floor {
        UpscaleCheck {
            suspicious: true,
            reason: Some(UPSCALE_REASON),
        }
    } else {
        clean
    }
}
