//! um-media: playback. What a file needs done to it before a browser can play it, and the
//! machinery that does it.
//!
//! Phase 3 territory, and the riskiest of the backend phases because playback is the product.
//! [`codecs`] classifies what a browser can decode and picks the track it will actually play;
//! [`transcode`] turns that into one of four tiers and the ffmpeg command line the tier implies.
//!
//! Both are pure, which is the same split the automation phase used: a decision that can be
//! checked as a table of codec combinations, and the process management wrapped around it.
//! [`session`] is that wrapper — Phase 3.2 — and it owns the ffmpeg children, the cap on how many
//! run at once, and the segment cache they write into.

pub mod codecs;
pub mod cues;
pub mod intros;
pub mod playback;
pub mod probe;
pub mod routes;
pub mod segments;
pub mod session;
pub mod subtitle_jobs;
pub mod subtitles;
pub mod transcode;
pub mod wants;

pub use codecs::{
    is_audio_direct_playable, is_image_subtitle_codec, language_matches, normalize_lang,
    select_audio_track, select_preferred_audio_rel, select_preferred_subtitle_index,
    AudioTrackInfo, ProbeStream, SubTrackInfo,
};
pub use segments::{
    resolve as resolve_hls_path, AudioTrack, HlsPathError, HlsRequest, HlsResource, MediaId,
    SegmentName,
};
pub use session::{
    evict_lru, plan_eviction, CacheEntry, SessionKey, TranscodeConfig, TranscodeError,
    TranscodeRegistry,
};
pub use transcode::{
    build_args, cache_dir, choose_tier, FfmpegConfig, HwAccelMode, TranscodeRequest, TranscodeTier,
};
