//! um-media: playback. What a file needs done to it before a browser can play it, and the
//! machinery that does it.
//!
//! Phase 3 territory, and the riskiest of the backend phases because playback is the product.
//! [`codecs`] classifies what a browser can decode and picks the track it will actually play;
//! [`transcode`] turns that into one of four tiers and the ffmpeg command line the tier implies.
//!
//! Both are pure, which is the same split the automation phase used: a decision that can be
//! checked as a table of codec combinations, and process management wrapped around it. The
//! process management is Phase 3.2 and is not here yet.

pub mod codecs;
pub mod transcode;

pub use codecs::{
    is_audio_direct_playable, is_image_subtitle_codec, language_matches, normalize_lang,
    select_audio_track, select_preferred_audio_rel, select_preferred_subtitle_index,
    AudioTrackInfo, ProbeStream, SubTrackInfo,
};
pub use transcode::{
    build_args, cache_dir, choose_tier, segment_path, FfmpegConfig, HwAccelMode, TranscodeRequest,
    TranscodeTier,
};
