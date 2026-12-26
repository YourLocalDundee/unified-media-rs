//! The HLS URL space, and the only way a request turns into a path on disk.
//!
//! Phase 3.3. The conversion plan asks for the path-traversal fix to be the design rather than a
//! patch, and that is what this module is: **[`resolve`] takes no strings.** Every component of the
//! path it builds is a type that can only be made by parsing, each parser is an allowlist, and
//! none of the allowlists admit a separator or a dot. There is no code path that joins a piece of
//! a request onto the cache root, so the traversal is not blocked — it cannot be written.
//!
//! The strict patterns stay as well, and the audit's A19-L6 is closed by construction rather than
//! by a clamp at the call site: the segment branch could pass an unbounded `audioRel` straight to
//! the path builder because the only thing between the two was a regex that checked for digits and
//! not for how many. [`AudioTrack`] cannot hold a number no file has.
//!
//! What the URL space looks like:
//!
//! ```text
//! /hls/{media_id}/master.m3u8         audio track 0, for a client that predates track switching
//! /hls/{media_id}/a{n}/master.m3u8    the manifest for track n
//! /hls/{media_id}/a{n}/seg00001.ts    a segment of track n
//! /hls/{media_id}/a{n}v/...          the same, with the picture as stored (init.mp4, seg00001.m4s)
//! /hls/{media_id}/a{n}h720/...        the same two, re-encoded no taller than 720 lines
//! ```

use std::path::{Path, PathBuf};

use crate::session::SessionKey;
use crate::transcode::variant_dir;

/// The largest audio-track index that can be asked for.
///
/// Nothing has 64 audio tracks. The point of the cap is that the segment branch has no probe to
/// bound the index against — probing to serve a cached segment would cost an ffprobe per segment —
/// so the bound has to come from the type instead of from the file.
pub const MAX_AUDIO_TRACK: usize = 63;

/// The output heights that can be asked for. The height names a cache directory and picks the
/// encoder settings, so it comes from this list and never straight from the URL.
pub const ALLOWED_HEIGHTS: [u32; 4] = [360, 480, 720, 1080];

/// The longest a media id may be.
pub const MAX_MEDIA_ID_LEN: usize = 64;

/// A media item's id, in a form that is safe to use as a directory name.
///
/// The allowlist is letters, digits, `-` and `_`. No dot and no separator, in any encoding, so a
/// `MediaId` cannot name anything but a single directory. The ids in the library are 32 lowercase
/// hex characters, which this accepts; the wider class is deliberate, because a UUID from some
/// later insert path should still resolve rather than 404 on a rule that was tighter than the
/// security property needed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MediaId(String);

impl MediaId {
    /// Parse an id from a request.
    pub fn parse(raw: &str) -> Result<Self, HlsPathError> {
        if raw.is_empty() || raw.len() > MAX_MEDIA_ID_LEN {
            return Err(HlsPathError::MediaId);
        }
        if !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(HlsPathError::MediaId);
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which audio track, as a position among audio streams — the `-map 0:a:N` target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct AudioTrack(usize);

impl AudioTrack {
    /// Track zero, which is what a URL with no `aN` component means.
    pub const ZERO: Self = Self(0);

    /// Parse the `aN` component. Rejects anything that is not `a` followed by digits, and any
    /// index past [`MAX_AUDIO_TRACK`].
    pub fn parse(raw: &str) -> Result<Self, HlsPathError> {
        let digits = raw.strip_prefix('a').ok_or(HlsPathError::AudioTrack)?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HlsPathError::AudioTrack);
        }
        // Parsing can still overflow on a long enough run of digits, which is why this is a parse
        // and not a cast.
        let n: usize = digits.parse().map_err(|_| HlsPathError::AudioTrack)?;
        Self::new(n)
    }

    /// Build from an index that came from somewhere other than a URL, such as a probe.
    pub fn new(index: usize) -> Result<Self, HlsPathError> {
        if index > MAX_AUDIO_TRACK {
            return Err(HlsPathError::AudioTrack);
        }
        Ok(Self(index))
    }

    pub fn index(self) -> usize {
        self.0
    }
}

/// Parse the `aN`, `aNv` or `aNhH` component: the audio track, a ceiling on the output height, and
/// whether the picture is kept as stored.
///
/// Both live in the path because hls.js resolves segment URIs against the manifest, so a query
/// parameter would reach the manifest request and no segment. A height off the ladder means no
/// ceiling, as in the reference.
fn parse_variant(raw: &str) -> Result<(AudioTrack, Option<u32>, bool), HlsPathError> {
    if let Some(track) = raw.strip_suffix('v') {
        return Ok((AudioTrack::parse(track)?, None, true));
    }
    let Some((track, height)) = raw.split_once('h') else {
        return Ok((AudioTrack::parse(raw)?, None, false));
    };
    if height.is_empty() || !height.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HlsPathError::AudioTrack);
    }
    let height = height
        .parse()
        .ok()
        .filter(|h: &u32| ALLOWED_HEIGHTS.contains(h));
    Ok((AudioTrack::parse(track)?, height, false))
}

/// The name of one HLS segment.
///
/// Only `seg%05d.ts` (or `.m4s`, when the picture is kept as stored) — the pattern given to ffmpeg's `-hls_segment_filename`, so it is the only
/// name that can exist in the cache. Five digits is what the muxer writes; more are accepted
/// because ffmpeg widens the field rather than wrapping once a transcode passes 99,999 segments,
/// which a long enough file at four seconds a segment eventually does.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SegmentName(String);

impl SegmentName {
    pub fn parse(raw: &str) -> Result<Self, HlsPathError> {
        let digits = raw
            .strip_prefix("seg")
            .and_then(|rest| {
                rest.strip_suffix(".ts")
                    .or_else(|| rest.strip_suffix(".m4s"))
            })
            .ok_or(HlsPathError::SegmentName)?;
        if digits.len() < 5 || digits.len() > 12 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HlsPathError::SegmentName);
        }
        Ok(Self(raw.to_string()))
    }

    /// Its place in the film, counted from 0.
    pub fn number(&self) -> usize {
        self.0
            .trim_start_matches("seg")
            .trim_end_matches(".ts")
            .trim_end_matches(".m4s")
            .parse()
            .unwrap_or(0)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a request is asking for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HlsResource {
    /// The playlist, which is regenerated as the transcode appends to it.
    Manifest,
    /// What an fMP4 player reads before the first segment.
    Init,
    /// One segment, which is immutable once written.
    Segment(SegmentName),
}

impl HlsResource {
    fn parse(raw: &str) -> Result<Self, HlsPathError> {
        if raw == "master.m3u8" {
            return Ok(Self::Manifest);
        }
        if raw == "init.mp4" {
            return Ok(Self::Init);
        }
        SegmentName::parse(raw).map(Self::Segment)
    }

    /// The MIME type to serve this as.
    pub fn content_type(&self) -> &'static str {
        match self {
            Self::Manifest => "application/x-mpegURL",
            Self::Segment(name) if name.as_str().ends_with(".ts") => "video/mp2t",
            Self::Init | Self::Segment(_) => "video/mp4",
        }
    }

    /// What a cache may do with it.
    ///
    /// The manifest must never be stored. It is written with `-hls_list_size 0` and grows for the
    /// whole transcode, so a cached copy pins the playlist to however far the encode had reached
    /// when it was fetched, and the player stops at that point believing it has the whole file.
    /// Segments are the opposite: once written they never change, so a scrub backwards should not
    /// re-fetch one.
    pub fn cache_control(&self) -> &'static str {
        match self {
            Self::Manifest => "no-cache, no-store",
            Self::Init | Self::Segment(_) => "public, max-age=31536000, immutable",
        }
    }
}

/// A parsed request: everything needed to find the file, and nothing that is not a checked type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsRequest {
    pub media_id: MediaId,
    pub audio_track: AudioTrack,
    /// The tallest the picture may be, or `None` for the file's own height.
    pub max_height: Option<u32>,
    /// The picture as stored, for a player that can show it.
    pub keep_video: bool,
    pub resource: HlsResource,
}

impl HlsRequest {
    /// Parse `{media_id}` plus the path components after it.
    ///
    /// The `aN` component is optional so a client that predates audio-track switching keeps
    /// working, and everything else about the shape is exact: one component after the optional
    /// track, and it has to name a resource. The old app joined whatever was left with `/` and
    /// handed the result to a path builder, which is the shape this is written not to have.
    pub fn parse(media_id: &str, rest: &[&str]) -> Result<Self, HlsPathError> {
        let media_id = MediaId::parse(media_id)?;
        let ((audio_track, max_height, keep_video), resource) = match rest {
            [only] => ((AudioTrack::ZERO, None, false), HlsResource::parse(only)?),
            [variant, only] => (parse_variant(variant)?, HlsResource::parse(only)?),
            [] => return Err(HlsPathError::Shape),
            _ => return Err(HlsPathError::Shape),
        };
        Ok(Self {
            media_id,
            audio_track,
            max_height,
            keep_video,
            resource,
        })
    }

    /// The transcode this request belongs to.
    pub fn session_key(&self) -> SessionKey {
        SessionKey::new(self.media_id.as_str(), self.audio_track.index())
            .capped(self.max_height)
            .keeping_video(self.keep_video)
    }

    /// Whether this is a manifest request, which is the one that may start a transcode.
    pub fn is_manifest(&self) -> bool {
        matches!(self.resource, HlsResource::Manifest)
    }
}

/// Turn a parsed request into the file it names.
///
/// Total: there is no error to return, because every way of getting a value past the parsers has
/// already been closed. The signature is the security property — it takes no strings, so no
/// unchecked fragment of a request can reach a path join.
pub fn resolve(cache_root: &Path, req: &HlsRequest) -> PathBuf {
    let file = match &req.resource {
        HlsResource::Manifest => "master.m3u8",
        HlsResource::Init => "init.mp4",
        HlsResource::Segment(name) => name.as_str(),
    };
    cache_root
        .join(req.media_id.as_str())
        .join(variant_dir(
            req.audio_track.index(),
            req.max_height,
            req.keep_video,
        ))
        .join(file)
}

/// Why a request did not name anything.
///
/// One variant per component rather than one message, so a log can say which part was wrong
/// without echoing the request back into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HlsPathError {
    #[error("not a valid media id")]
    MediaId,
    #[error("not a valid audio track")]
    AudioTrack,
    #[error("not a valid segment name")]
    SegmentName,
    #[error("not a valid HLS path")]
    Shape,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_urls_the_player_actually_asks_for() {
        let req = HlsRequest::parse("002aa79ac574af98c87650d03cc22047", &["master.m3u8"]).unwrap();
        assert_eq!(req.audio_track, AudioTrack::ZERO);
        assert_eq!(req.resource, HlsResource::Manifest);

        let req =
            HlsRequest::parse("002aa79ac574af98c87650d03cc22047", &["a2", "master.m3u8"]).unwrap();
        assert_eq!(req.audio_track.index(), 2);
        assert!(req.is_manifest());

        let req =
            HlsRequest::parse("002aa79ac574af98c87650d03cc22047", &["a2", "seg00001.ts"]).unwrap();
        assert_eq!(req.audio_track.index(), 2);
        assert!(!req.is_manifest());
        assert_eq!(
            req.session_key(),
            SessionKey::new("002aa79ac574af98c87650d03cc22047", 2)
        );
    }

    #[test]
    fn a_height_ceiling_is_part_of_the_variant() {
        let id = "002aa79ac574af98c87650d03cc22047";
        let req = HlsRequest::parse(id, &["a1h720", "seg00001.ts"]).unwrap();
        assert_eq!((req.audio_track.index(), req.max_height), (1, Some(720)));
        assert_eq!(req.session_key(), SessionKey::new(id, 1).capped(Some(720)));
        assert_eq!(
            resolve(Path::new("/c"), &req),
            Path::new("/c").join(id).join("a1h720/seg00001.ts")
        );

        // The picture as stored has its own directory, and an init file besides the segments.
        for file in ["init.mp4", "seg00001.m4s"] {
            let req = HlsRequest::parse(id, &["a1v", file]).unwrap();
            assert_eq!(req.resource.content_type(), "video/mp4");
            assert_eq!(
                resolve(Path::new("/c"), &req),
                Path::new("/c").join(id).join("a1v").join(file)
            );
        }

        // Off the ladder: no ceiling, and the uncapped directory.
        let req = HlsRequest::parse(id, &["a0h999", "master.m3u8"]).unwrap();
        assert_eq!(req.max_height, None);
        assert_eq!(
            resolve(Path::new("/c"), &req),
            Path::new("/c").join(id).join("a0/master.m3u8")
        );

        for bad in [
            "v",
            "a0vv",
            "a0h720v",
            "a0h",
            "h720",
            "a0h7x",
            "a0h-1",
            "a0h720h480",
            "a64h720",
        ] {
            assert!(
                HlsRequest::parse(id, &[bad, "master.m3u8"]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_url_without_an_audio_track_still_works() {
        // hls.js resolves segment URIs relative to the manifest, so a client that fetched
        // /hls/{id}/master.m3u8 asks for /hls/{id}/seg00000.ts. Both have to keep resolving.
        let req = HlsRequest::parse("abc", &["seg00000.ts"]).unwrap();
        assert_eq!(req.audio_track, AudioTrack::ZERO);
        assert_eq!(
            resolve(Path::new("/cache"), &req),
            Path::new("/cache/abc/a0/seg00000.ts")
        );
    }

    #[test]
    fn resolved_paths_land_where_they_should() {
        let req = HlsRequest::parse("abc123", &["a7", "seg01234.ts"]).unwrap();
        assert_eq!(
            resolve(Path::new("/tmp/transcode"), &req),
            Path::new("/tmp/transcode/abc123/a7/seg01234.ts")
        );
        let req = HlsRequest::parse("abc123", &["a7", "master.m3u8"]).unwrap();
        assert_eq!(
            resolve(Path::new("/tmp/transcode"), &req),
            Path::new("/tmp/transcode/abc123/a7/master.m3u8")
        );
    }

    /// Everything here is rejected by a parser, so none of it ever reaches [`resolve`].
    ///
    /// The list is the point rather than any single case: the property being checked is that a
    /// request component cannot carry a separator, a dot, an encoding of either, or a name that is
    /// not one this service writes.
    #[test]
    fn nothing_shaped_like_a_traversal_parses() {
        let hostile = [
            "../../../etc/passwd",
            "..",
            ".",
            "./seg00000.ts",
            "..%2f..%2fetc%2fpasswd",
            "%2e%2e%2f",
            "..\\..\\windows",
            "/etc/passwd",
            "seg00000.ts/../../../etc/passwd",
            "....//",
            "\0",
            "seg00000.ts\0.png",
            "master.m3u8/../../other/a0/master.m3u8",
        ];

        for bad in hostile {
            assert!(
                HlsRequest::parse("abc", &[bad]).is_err(),
                "{bad:?} parsed as a resource"
            );
            assert!(
                HlsRequest::parse(bad, &["master.m3u8"]).is_err(),
                "{bad:?} parsed as a media id"
            );
            assert!(
                HlsRequest::parse("abc", &[bad, "master.m3u8"]).is_err(),
                "{bad:?} parsed as an audio track"
            );
        }
    }

    #[test]
    fn a_media_id_can_only_name_one_directory() {
        for ok in [
            "002aa79ac574af98c87650d03cc22047",
            "a",
            "some-uuid-4f2a_b",
            &"f".repeat(MAX_MEDIA_ID_LEN),
        ] {
            assert!(MediaId::parse(ok).is_ok(), "{ok:?} should parse");
        }
        for bad in [
            "",
            "has/slash",
            "has\\backslash",
            "has.dot",
            "has space",
            "has:colon",
            "café",
            &"f".repeat(MAX_MEDIA_ID_LEN + 1),
        ] {
            assert!(MediaId::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn an_audio_track_cannot_hold_a_number_no_file_has() {
        assert_eq!(AudioTrack::parse("a0").unwrap().index(), 0);
        assert_eq!(AudioTrack::parse("a63").unwrap().index(), 63);

        // A19-L6: the old app's guard was /^a\d+$/, which `a999999999` satisfies. It built a
        // cache path that could not exist and fell through to a 503. Here the bound is the type,
        // so there is nothing to remember to clamp at the call site.
        assert!(AudioTrack::parse("a64").is_err());
        assert!(AudioTrack::parse("a999999999").is_err());
        assert!(AudioTrack::parse("a99999999999999999999999999").is_err());

        for bad in ["a", "a-1", "a 1", "0", "audio0", "a1.5", "a0x10", "A0", ""] {
            assert!(AudioTrack::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn a_segment_name_can_only_be_one_ffmpeg_would_have_written() {
        assert!(SegmentName::parse("seg00000.ts").is_ok());
        assert!(SegmentName::parse("seg99999.ts").is_ok());
        // ffmpeg widens the field rather than wrapping, and a long file at four seconds a segment
        // gets there.
        assert!(SegmentName::parse("seg123456.ts").is_ok());

        for bad in [
            "seg1.ts", // narrower than the muxer's %05d
            "seg00000.mp4",
            "seg00000",
            "master.m3u8.ts",
            "segabcde.ts",
            "seg 0000.ts",
            "SEG00000.TS",
            "seg-0001.ts",
            &format!("seg{}.ts", "9".repeat(13)),
        ] {
            assert!(SegmentName::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn the_shape_is_exact() {
        // The old app joined every remaining component with '/' and passed the result to a path
        // builder. Extra components are rejected outright here instead.
        assert!(HlsRequest::parse("abc", &[]).is_err());
        assert!(HlsRequest::parse("abc", &["a0", "sub", "seg00000.ts"]).is_err());
        assert!(HlsRequest::parse("abc", &["a0", "a1", "master.m3u8"]).is_err());
        assert!(HlsRequest::parse("abc", &["master.m3u8", "seg00000.ts"]).is_err());
    }

    #[test]
    fn a_manifest_is_never_stored_and_a_segment_always_is() {
        let manifest = HlsResource::Manifest;
        assert_eq!(manifest.content_type(), "application/x-mpegURL");
        // Caching the manifest pins the playlist to however far the encode had reached, and the
        // player then stops there believing it has the whole file.
        assert_eq!(manifest.cache_control(), "no-cache, no-store");

        let segment = HlsResource::Segment(SegmentName::parse("seg00003.ts").unwrap());
        assert_eq!(segment.content_type(), "video/mp2t");
        assert!(segment.cache_control().contains("immutable"));
    }

    #[test]
    fn every_resolved_path_stays_under_the_cache_root() {
        // Defence in depth: the parsers are what make this true, and this is the check that says
        // so out loud. Any future component added to the URL space has to keep passing it.
        let root = Path::new("/tmp/transcode");
        for (id, rest) in [
            ("abc", vec!["master.m3u8"]),
            ("abc", vec!["a0", "seg00000.ts"]),
            ("a", vec!["a63", "seg999999.ts"]),
            ("with-dash_and_under", vec!["a1", "master.m3u8"]),
        ] {
            let req = HlsRequest::parse(id, &rest).unwrap();
            let path = resolve(root, &req);
            assert!(path.starts_with(root), "{path:?} escaped {root:?}");
            assert!(
                !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
                "{path:?} contains a parent-directory component"
            );
        }
    }

    #[test]
    fn the_resolved_path_agrees_with_where_the_transcode_writes() {
        // Two ways to name the same file — the URL parser and the registry's own cache layout.
        // They have to agree, or a transcode writes segments nothing will serve.
        let cfg = crate::session::TranscodeConfig {
            cache_root: PathBuf::from("/cache"),
            ..Default::default()
        };
        let reg = crate::session::TranscodeRegistry::new(cfg);
        let req = HlsRequest::parse("abc123", &["a2", "master.m3u8"]).unwrap();
        assert_eq!(
            resolve(Path::new("/cache"), &req),
            reg.manifest_path(&req.session_key())
        );
    }
}
