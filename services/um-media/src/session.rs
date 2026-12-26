//! Running the transcodes: one ffmpeg child per (media, audio track), and the rules about how
//! many may run, how long a caller waits, and what happens to a child nobody is waiting for.
//!
//! Ported from the process-management half of `app/src/lib/media-server/transcode.ts`, which is
//! Phase 3.2. The decision about *what* to run is [`crate::transcode`] and stays pure; this module
//! is the I/O wrapper around it.
//!
//! Three things here are deliberately not what the old app does.
//!
//! **A child cannot outlive the session that started it.** The old app registers the process in
//! a map and never kills it, so an ffmpeg started for a player that closed a second later keeps
//! encoding to the end of the file — on an N100 that is one of two encode slots held for however
//! long a feature film takes. Here the child is owned by a task that is aborted when the job is
//! dropped, and the child is spawned with `kill_on_drop`, so dropping the registry (shutdown) or
//! calling [`TranscodeRegistry::stop`] ends the encode. What it costs is the half-built cache: the
//! TypeScript's runaway transcode does at least leave a complete set of segments behind.
//!
//! **Claiming a key is one locked operation.** The old app checks two collections and then
//! awaits before inserting into either, so two requests for the same track that arrive together
//! can both pass the check and spawn. Here the map is consulted and claimed under one lock, and
//! the state is an enum rather than two collections that can disagree.
//!
//! **The concurrency slot is held until the process exits, not until it spawns.** That part the
//! TypeScript already gets right, and it is worth restating because it is the whole point: a
//! transcode runs linearly to the end of the file, so bounding spawns would bound nothing.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::{Mutex, Semaphore};

use crate::transcode::{
    build_args, cache_dir, capped_tier, choose_tier, keep_video_tier, FfmpegConfig, HwAccelMode,
    TranscodeRequest, TranscodeTier,
};

/// Everything the runner needs that does not come from the file being played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscodeConfig {
    /// The ffmpeg binary.
    pub ffmpeg_bin: PathBuf,
    /// Root of the segment cache. Each (media, audio track) pair gets a directory under it.
    pub cache_root: PathBuf,
    /// The parts of the command line that come from configuration.
    pub ffmpeg: FfmpegConfig,
    /// How many ffmpeg processes may run at once.
    pub max_concurrent: usize,
    /// How long a caller waits for the first manifest before giving up.
    pub manifest_wait: Duration,
    /// How long a caller waits for a segment that is ahead of the transcode position.
    pub segment_wait: Duration,
    /// How often those two waits look at the filesystem.
    pub poll_interval: Duration,
    /// How many segments to have on disk before a player is given the manifest. Handed over at the
    /// first one, the player stays a few seconds behind the encoder and stalls at every top-up;
    /// after this many the encoder, which is far faster than realtime, stays ahead. Zero is no wait.
    pub head_start_segments: usize,
    /// The longest the head start may hold a player up.
    pub head_start_wait: Duration,
    /// Size the segment cache is trimmed back under before a new transcode starts.
    pub max_cache_bytes: u64,
    /// How long a viewer may go without asking for a segment before the transcode can be stopped,
    /// if somebody else needs its slot.
    ///
    /// The player fetches segments until it holds two minutes (five for a small stream) and then
    /// one more every few seconds as it plays, so somebody watching is never silent this long. A
    /// paused player is: it only reloads the playlist. See [`TranscodeRegistry::make_room`].
    pub idle_limit: Duration,
}

impl Default for TranscodeConfig {
    fn default() -> Self {
        Self {
            ffmpeg_bin: PathBuf::from("ffmpeg"),
            cache_root: PathBuf::from("/tmp/transcode"),
            ffmpeg: FfmpegConfig::default(),
            // Two: one active stream, plus an audio-track switch or a second viewer. A genuine
            // third waits. This is the number that decides whether the box stays responsive.
            max_concurrent: 2,
            manifest_wait: Duration::from_secs(60),
            segment_wait: Duration::from_secs(10),
            poll_interval: Duration::from_millis(250),
            head_start_segments: 8,
            head_start_wait: Duration::from_secs(20),
            max_cache_bytes: 4096 * 1024 * 1024,
            idle_limit: Duration::from_secs(150),
        }
    }
}

impl TranscodeConfig {
    /// Read the configuration from the environment.
    pub fn from_env() -> Self {
        Self::from_vars(&|key| std::env::var(key).ok())
    }

    /// The same, against any source of variables, so the parsing is testable without touching the
    /// process environment — which the test runner shares across every test in the binary.
    ///
    /// A value that is present but unparseable falls back to the default rather than failing the
    /// service: a typo in `TRANSCODE_MAX_CONCURRENT` should not stop playback, and the default is
    /// the number that was going to be used anyway.
    pub fn from_vars(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let defaults = Self::default();
        let number = |key: &str| get(key).and_then(|v| v.trim().parse::<u64>().ok());

        Self {
            ffmpeg_bin: get("FFMPEG_PATH")
                .map(PathBuf::from)
                .unwrap_or(defaults.ffmpeg_bin),
            cache_root: get("TRANSCODE_CACHE")
                .map(PathBuf::from)
                .unwrap_or(defaults.cache_root),
            ffmpeg: FfmpegConfig {
                vaapi_device: get("VAAPI_DEVICE")
                    .map(PathBuf::from)
                    .unwrap_or(defaults.ffmpeg.vaapi_device),
                hls_time: defaults.ffmpeg.hls_time,
            },
            // At least one, or nothing would ever be transcoded.
            max_concurrent: number("TRANSCODE_MAX_CONCURRENT")
                .map(|n| (n as usize).max(1))
                .unwrap_or(defaults.max_concurrent),
            head_start_segments: number("HLS_HEAD_START_SEGMENTS")
                .map(|n| n as usize)
                .unwrap_or(defaults.head_start_segments),
            max_cache_bytes: number("TRANSCODE_CACHE_MAX_MB")
                .map(|mb| mb.saturating_mul(1024 * 1024))
                .unwrap_or(defaults.max_cache_bytes),
            ..defaults
        }
    }
}

/// One transcode, identified by what it is transcoding rather than by a handle.
///
/// Audio track is part of the identity because switching track starts a genuinely different
/// encode — a different `-map 0:a:N` — and its segments go in a different directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionKey {
    pub media_id: String,
    pub audio_idx: usize,
    /// The height ceiling, which is a different encode again.
    pub max_height: Option<u32>,
    /// The picture as stored, which is not the encode the other variants make.
    pub keep_video: bool,
}

impl SessionKey {
    pub fn new(media_id: impl Into<String>, audio_idx: usize) -> Self {
        Self {
            media_id: media_id.into(),
            audio_idx,
            max_height: None,
            keep_video: false,
        }
    }

    /// The same track with a height ceiling.
    pub fn capped(mut self, max_height: Option<u32>) -> Self {
        self.max_height = max_height;
        self
    }

    /// The same track with the picture as stored.
    pub fn keeping_video(mut self, keep: bool) -> Self {
        self.keep_video = keep;
        self
    }
}

/// A running ffmpeg, owned by the registry.
///
/// The child lives inside the task, which is what lets `kill_on_drop` reach it: aborting the task
/// drops the child at its next await point, and dropping a `kill_on_drop` child sends the kill.
/// Dropping this struct aborts the task, so shutdown, [`TranscodeRegistry::stop`] and evicting a
/// single entry are all the same code path.
///
/// The task signals its own exit through `finished` rather than removing itself from the
/// registry. Removing itself would drop this struct — and so abort the very task doing the
/// removing — which happens to be harmless today only because nothing awaits after it. Reaping
/// from the outside costs one flag and does not depend on that staying true.
#[derive(Debug)]
struct Job {
    abort: tokio::task::AbortHandle,
    /// Set once it has a slot; until then it is waiting for one.
    running: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

/// Marks a job reapable when the task holding it ends, however it ends.
struct FinishedOnDrop(Arc<AtomicBool>);

impl Drop for FinishedOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Job {
    /// Whether this entry is done with and should be reaped.
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

/// The last sign of somebody watching a track.
#[derive(Debug, Clone, Copy)]
struct Asked {
    at: tokio::time::Instant,
    /// The number of the last segment asked for.
    segment: usize,
}

/// How long [`Asked`] is remembered for a track with nothing encoding it.
const FORGET_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Why a caller did not get a manifest.
#[derive(Debug, thiserror::Error)]
pub enum TranscodeError {
    /// ffmpeg exited before writing a manifest. The message names the render node when the tier
    /// that failed was the one that needs it, because that is nearly always what is wrong.
    #[error("transcode for {media_id} a{audio_idx} exited before producing a manifest.{detail}")]
    ExitedEarly {
        media_id: String,
        audio_idx: usize,
        detail: String,
    },
    /// ffmpeg is still running but has not written a manifest inside the wait.
    #[error("transcode for {media_id} a{audio_idx} timed out after {}s", .waited.as_secs())]
    TimedOut {
        media_id: String,
        audio_idx: usize,
        waited: Duration,
    },
    /// The cache directory could not be created, or the binary could not be spawned.
    #[error("could not start ffmpeg for {media_id} a{audio_idx}: {source}")]
    Spawn {
        media_id: String,
        audio_idx: usize,
        source: std::io::Error,
    },
}

/// The set of transcodes this process is running.
#[derive(Debug)]
pub struct TranscodeRegistry {
    cfg: TranscodeConfig,
    slots: Arc<Semaphore>,
    /// Encodes of the sound alone wait here instead: they take a small part of one core, so they
    /// need not wait for a picture to be done, nor hold one up.
    sound_slots: Arc<Semaphore>,
    jobs: Arc<Mutex<HashMap<SessionKey, Job>>>,
    /// Encodes begun again because an earlier one was cut short. Once each: a file ffmpeg gives up
    /// on part-way plays as far as it got, and must not be encoded afresh at every playlist reload.
    restarted: std::sync::Mutex<HashSet<SessionKey>>,
    asked: std::sync::Mutex<HashMap<SessionKey, Asked>>,
}

/// How many encodes of the sound alone may run at once, whatever else is running.
const SOUND_SLOTS: usize = 3;

impl TranscodeRegistry {
    pub fn new(cfg: TranscodeConfig) -> Self {
        let slots = Arc::new(Semaphore::new(cfg.max_concurrent.max(1)));
        Self {
            cfg,
            slots,
            sound_slots: Arc::new(Semaphore::new(SOUND_SLOTS)),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            restarted: std::sync::Mutex::default(),
            asked: std::sync::Mutex::default(),
        }
    }

    pub fn config(&self) -> &TranscodeConfig {
        &self.cfg
    }

    /// How many transcodes are claimed or running.
    pub async fn active_count(&self) -> usize {
        let mut jobs = self.jobs.lock().await;
        reap(&mut jobs);
        jobs.len()
    }

    /// Whether this track has a transcode claimed or running.
    pub async fn is_active(&self, key: &SessionKey) -> bool {
        let mut jobs = self.jobs.lock().await;
        reap(&mut jobs);
        jobs.contains_key(key)
    }

    /// End a transcode now. Returns whether there was one to end.
    ///
    /// The segments already written stay: a client that comes back gets the part of the file that
    /// was finished and a fresh transcode for the rest.
    pub async fn stop(&self, key: &SessionKey) -> bool {
        self.jobs.lock().await.remove(key).is_some()
    }

    /// A viewer asked for this segment, so somebody is watching.
    pub fn segment_asked(&self, key: &SessionKey, segment: usize) {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                key.clone(),
                Asked {
                    at: tokio::time::Instant::now(),
                    segment,
                },
            );
    }

    /// A viewer is waiting for this track to get further, so it counts as watched.
    fn waited_for(&self, key: &SessionKey) {
        let now = tokio::time::Instant::now();
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.clone())
            .and_modify(|asked| asked.at = now)
            .or_insert(Asked {
                at: now,
                segment: 0,
            });
    }

    /// A playlist is about to be handed over. A reload alone does not count as watching, because a
    /// paused player does it too, unless the player has had every segment there is.
    async fn playlist_asked(&self, key: &SessionKey, manifest: &Path) {
        let last = self
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .map(|asked| asked.segment);
        let at_the_end = match last {
            None => true,
            Some(last) => tokio::fs::read_to_string(manifest)
                .await
                .is_ok_and(|text| last + 2 >= listed_segments(&text)),
        };
        if at_the_end {
            self.waited_for(key);
        }
    }

    /// When this track is waiting for a slot and there is none, stop the transcode nobody has
    /// asked a segment of for the longest, if that is longer than [`TranscodeConfig::idle_limit`].
    ///
    /// Its viewer can come back: the playlist and the segments stay, and the next playlist reload
    /// queues it again ([`Self::ensure_hls`]).
    async fn make_room(&self, key: &SessionKey) {
        let mut jobs = self.jobs.lock().await;
        reap(&mut jobs);
        if jobs.get(key).is_none_or(Job::is_running) {
            return;
        }
        let idle: HashMap<SessionKey, Duration> = {
            let asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            jobs.keys()
                // Those of the other kind have slots of their own.
                .filter(|k| k.keep_video == key.keep_video)
                .filter_map(|k| Some((k.clone(), asked.get(k)?.at.elapsed())))
                .filter(|(_, idle)| *idle >= self.cfg.idle_limit)
                .collect()
        };
        // Only for somebody who is watching.
        if idle.contains_key(key) {
            return;
        }
        // Those still in the queue would be given the slot first.
        jobs.retain(|k, job| job.is_running() || !idle.contains_key(k));
        let slots = if key.keep_video {
            SOUND_SLOTS
        } else {
            self.cfg.max_concurrent.max(1)
        };
        let running = jobs
            .iter()
            .filter(|(k, job)| k.keep_video == key.keep_video && job.is_running())
            .count();
        if running < slots {
            return;
        }
        let Some((longest, idle)) = idle
            .into_iter()
            .filter(|(k, _)| jobs.contains_key(k))
            .max_by_key(|(_, idle)| *idle)
        else {
            return;
        };
        tracing::info!(
            media_id = %longest.media_id,
            audio_idx = longest.audio_idx,
            idle_secs = idle.as_secs(),
            "stopping a transcode nobody is watching; another viewer needs the slot"
        );
        jobs.remove(&longest);
        self.restarted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&longest);
    }

    /// End every transcode.
    pub async fn stop_all(&self) {
        self.jobs.lock().await.clear();
    }

    /// The directory this track's segments go in.
    pub fn cache_dir_for(&self, key: &SessionKey) -> PathBuf {
        cache_dir(
            &self.cfg.cache_root,
            &key.media_id,
            key.audio_idx,
            key.max_height,
            key.keep_video,
        )
    }

    /// The path of this track's HLS manifest.
    pub fn manifest_path(&self, key: &SessionKey) -> PathBuf {
        self.cache_dir_for(key).join("master.m3u8")
    }

    /// Make sure an HLS manifest exists for this track, and return its path.
    ///
    /// A cached manifest comes back immediately, unless the encode that wrote it was killed before
    /// the end of the film: that one stops there for good, so it is encoded again, once. Until the
    /// new encode has got as far, players are given the old playlist, whose segments are all still
    /// there: one that shrank would throw out a viewer in the middle of the film.
    ///
    /// Otherwise a transcode starts if one is not
    /// already running, and this waits for ffmpeg to write the manifest, which it does after the
    /// first segment. Either way the player is given a head start first
    /// ([`TranscodeConfig::head_start_segments`]) while the transcode is still running.
    ///
    /// `hw_accel` applies only to a transcode this call actually starts. The cache is keyed by
    /// track and not by tier, so an encode already in progress is reused whatever the caller would
    /// have preferred — both video tiers emit equivalent h264, and a per-tier cache would double
    /// the disk for no visible difference.
    pub async fn ensure_hls(
        &self,
        key: &SessionKey,
        file_path: &Path,
        video_codec: Option<&str>,
        audio_codec: Option<&str>,
        hw_accel: HwAccelMode,
    ) -> Result<PathBuf, TranscodeError> {
        let manifest = self.manifest_path(key);
        if tokio::fs::try_exists(&manifest).await.unwrap_or(false)
            && !self.was_cut_short(key, &manifest).await
        {
            if let Some(earlier) = self.earlier_if_longer(key).await {
                self.playlist_asked(key, &earlier).await;
                return Ok(earlier);
            }
            // Cached, but it may belong to a transcode that has only just begun.
            self.wait_for_head_start(key).await;
            self.playlist_asked(key, &manifest).await;
            return Ok(manifest);
        }

        let tier = match key.max_height {
            _ if key.keep_video => keep_video_tier(video_codec, audio_codec),
            Some(_) => capped_tier(hw_accel),
            None => choose_tier(video_codec, audio_codec, hw_accel),
        };

        // Claim and spawn under one lock. Two requests for the same track arriving together is the
        // normal case, not the rare one — a player asks for the manifest and the first segment at
        // once — so the check and the claim cannot be separated.
        //
        // The entry goes in only once there is a job to put in it. This future is dropped at
        // whichever await it has reached when the viewer goes away, and an entry made ahead of the
        // spawn would then stay for good, with every later request waiting on a transcode that was
        // never started.
        {
            let mut jobs = self.jobs.lock().await;
            reap(&mut jobs);
            if !jobs.contains_key(key) {
                // Trimming the cache is the caller's cost, before its own transcode adds to it.
                let mut in_use: Vec<String> = jobs.keys().map(|k| k.media_id.clone()).collect();
                in_use.push(key.media_id.clone());
                // The leftover of a cut-short encode, which the new one would otherwise be taken
                // for until it writes its own.
                let again = self.set_aside(key, &manifest).await;
                if again {
                    self.restarted
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(key.clone());
                }
                evict_lru(&self.cfg.cache_root, self.cfg.max_cache_bytes, &in_use).await;
                let job = self
                    .spawn(key, file_path, tier, again)
                    .await
                    .map_err(|source| TranscodeError::Spawn {
                        media_id: key.media_id.clone(),
                        audio_idx: key.audio_idx,
                        source,
                    })?;
                jobs.insert(key.clone(), job);
                self.asked
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .retain(|k, asked| jobs.contains_key(k) || asked.at.elapsed() < FORGET_AFTER);
            }
        }

        if let Some(earlier) = self.earlier_if_longer(key).await {
            self.playlist_asked(key, &earlier).await;
            self.make_room(key).await;
            return Ok(earlier);
        }
        let manifest = self.wait_for_manifest(key, &manifest, tier).await?;
        self.wait_for_head_start(key).await;
        Ok(manifest)
    }

    /// Whether a manifest was left behind by an encode that never finished, and has not been begun
    /// again since. ffmpeg ends a manifest with `#EXT-X-ENDLIST`; one with no transcode running
    /// and no ending is as long as it will ever be.
    async fn was_cut_short(&self, key: &SessionKey, manifest: &Path) -> bool {
        // Asked first: a transcode that finishes in between has written the ending by then.
        if self.is_active(key).await {
            return false;
        }
        let retried = self
            .restarted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key);
        !retried
            && tokio::fs::read_to_string(manifest)
                .await
                .is_ok_and(|text| !text.contains("#EXT-X-ENDLIST"))
    }

    /// Where the playlist of a cut-short encode is kept while the film is encoded again.
    fn earlier_path(&self, key: &SessionKey) -> PathBuf {
        self.cache_dir_for(key).join("earlier.m3u8")
    }

    /// Move a cut-short playlist out of the new encode's way. Whether there was one.
    async fn set_aside(&self, key: &SessionKey, manifest: &Path) -> bool {
        let Ok(text) = tokio::fs::read_to_string(manifest).await else {
            return false;
        };
        let earlier = self.earlier_path(key);
        let kept = tokio::fs::read_to_string(&earlier)
            .await
            .map_or(0, |text| listed_segments(&text));
        // The encode that is cut short twice may have got less far the second time.
        let moved = if listed_segments(&text) > kept {
            tokio::fs::rename(manifest, &earlier).await
        } else {
            tokio::fs::remove_file(manifest).await
        };
        moved.is_ok()
    }

    /// The set-aside playlist, while it lists more than the new encode's does.
    async fn earlier_if_longer(&self, key: &SessionKey) -> Option<PathBuf> {
        let path = self.earlier_path(key);
        let earlier = tokio::fs::read_to_string(&path).await.ok()?;
        let new = tokio::fs::read_to_string(self.manifest_path(key))
            .await
            .unwrap_or_default();
        (!new.contains("#EXT-X-ENDLIST") && listed_segments(&new) < listed_segments(&earlier))
            .then_some(path)
    }

    /// Hold a player back until the transcode has [`TranscodeConfig::head_start_segments`] on disk.
    ///
    /// Never an error: when the transcode ends first (a short file, or everything already cached)
    /// nothing more is coming, and when the wait runs out the player starts with what there is.
    async fn wait_for_head_start(&self, key: &SessionKey) {
        if self.cfg.head_start_segments == 0 {
            return;
        }
        let dir = self.cache_dir_for(key);
        let deadline = tokio::time::Instant::now() + self.cfg.head_start_wait;
        while tokio::time::Instant::now() < deadline {
            if count_segments(&dir).await >= self.cfg.head_start_segments
                || !self.is_active(key).await
            {
                return;
            }
            tokio::time::sleep(self.cfg.poll_interval).await;
        }
    }

    /// Poll for the manifest until it appears, ffmpeg gives up, or the wait runs out.
    async fn wait_for_manifest(
        &self,
        key: &SessionKey,
        manifest: &Path,
        tier: TranscodeTier,
    ) -> Result<PathBuf, TranscodeError> {
        let deadline = tokio::time::Instant::now() + self.cfg.manifest_wait;
        loop {
            if tokio::fs::try_exists(manifest).await.unwrap_or(false) {
                return Ok(manifest.to_path_buf());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(TranscodeError::TimedOut {
                    media_id: key.media_id.clone(),
                    audio_idx: key.audio_idx,
                    waited: self.cfg.manifest_wait,
                });
            }
            self.waited_for(key);
            self.make_room(key).await;
            tokio::time::sleep(self.cfg.poll_interval).await;

            // ffmpeg exiting without a manifest is a failure that will not fix itself, so say so
            // now rather than holding the caller for the rest of the minute.
            if !self.is_active(key).await {
                if tokio::fs::try_exists(manifest).await.unwrap_or(false) {
                    return Ok(manifest.to_path_buf());
                }
                return Err(TranscodeError::ExitedEarly {
                    media_id: key.media_id.clone(),
                    audio_idx: key.audio_idx,
                    detail: vaapi_hint(tier, &self.cfg.ffmpeg.vaapi_device),
                });
            }
        }
    }

    /// Wait for one segment to be written.
    ///
    /// `false` means it did not arrive in time, which normally means it is ahead of the linear
    /// transcode position rather than that anything failed — a client that seeks past where the
    /// encode has reached asks for a segment that does not exist yet.
    pub async fn wait_for_segment(&self, seg_path: &Path) -> bool {
        if tokio::fs::try_exists(seg_path).await.unwrap_or(false) {
            return true;
        }
        let deadline = tokio::time::Instant::now() + self.cfg.segment_wait;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(self.cfg.poll_interval).await;
            if tokio::fs::try_exists(seg_path).await.unwrap_or(false) {
                return true;
            }
        }
        false
    }

    /// Create the cache directory, spawn ffmpeg, and hand the child to a task that waits on it.
    async fn spawn(
        &self,
        key: &SessionKey,
        file_path: &Path,
        tier: TranscodeTier,
        again: bool,
    ) -> std::io::Result<Job> {
        let dir = self.cache_dir_for(key);
        tokio::fs::create_dir_all(&dir).await?;

        let mut args = build_args(
            &TranscodeRequest {
                input_path: file_path,
                cache_dir: &dir,
                tier,
                start_num: 0,
                audio_idx: key.audio_idx,
                max_height: key.max_height,
                seek_sec: None,
            },
            &self.cfg.ffmpeg,
        );
        if again {
            // The same segments are written over ones a player may be fetching, so each is put in
            // place whole.
            let at = args.len() - 1;
            args.splice(at..at, ["-hls_flags".into(), "temp_file".into()]);
        }

        tracing::info!(
            tier = tier.as_str(),
            media_id = %key.media_id,
            audio_idx = key.audio_idx,
            max_height = key.max_height,
            "starting transcode"
        );

        // The permit is taken before the spawn and released only when the process has exited, so
        // the cap bounds concurrent *encoding* rather than concurrent spawning. Acquiring it
        // inside the task means a queued transcode is claimed in the registry straight away, which
        // is what stops a second request for the same track starting a duplicate while it waits.
        let slots = Arc::clone(if key.keep_video {
            &self.sound_slots
        } else {
            &self.slots
        });
        let bin = self.cfg.ffmpeg_bin.clone();
        let key_owned = key.clone();
        let vaapi_device = self.cfg.ffmpeg.vaapi_device.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_task = Arc::clone(&finished);
        let running = Arc::new(AtomicBool::new(false));
        let running_task = Arc::clone(&running);

        let task = tokio::spawn(async move {
            // Marks the job reapable however this task leaves, including the spawn failing.
            let _guard = FinishedOnDrop(finished_task);

            let _permit = match slots.acquire_owned().await {
                Ok(p) => p,
                Err(_) => return,
            };
            running_task.store(true, Ordering::SeqCst);

            let mut cmd = tokio::process::Command::new(&bin);
            cmd.args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                // The reason a child cannot outlive its session: aborting this task drops the
                // child, and dropping it here kills it.
                .kill_on_drop(true);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => {
                    tracing::error!(
                        media_id = %key_owned.media_id,
                        audio_idx = key_owned.audio_idx,
                        error = %err,
                        "could not spawn ffmpeg"
                    );
                    return;
                }
            };

            let stderr = child.stderr.take();
            let tail = tokio::spawn(async move { read_stderr_tail(stderr).await });

            let status = child.wait().await;
            let stderr_tail = tail.await.unwrap_or_default();

            match status {
                Ok(s) if s.success() => {
                    tracing::info!(
                        media_id = %key_owned.media_id,
                        audio_idx = key_owned.audio_idx,
                        "transcode finished"
                    );
                }
                Ok(s) => {
                    // A VAAPI failure is nearly always the render node rather than the file, and
                    // it is not something a retry fixes, so it is logged at error with what to
                    // check rather than as one more non-zero exit.
                    if tier == TranscodeTier::FullVaapi {
                        tracing::error!(
                            media_id = %key_owned.media_id,
                            code = s.code().unwrap_or(-1),
                            device = %vaapi_device.display(),
                            stderr = %stderr_tail,
                            "VAAPI encode failed; check the render node is mounted and the \
                             process is in the render group"
                        );
                    } else {
                        tracing::error!(
                            media_id = %key_owned.media_id,
                            code = s.code().unwrap_or(-1),
                            stderr = %stderr_tail,
                            "ffmpeg exited non-zero"
                        );
                    }
                }
                Err(err) => {
                    tracing::error!(
                        media_id = %key_owned.media_id,
                        error = %err,
                        "waiting on ffmpeg failed"
                    );
                }
            }

            // Nothing deregisters here: `_guard` marks the job reapable as this task unwinds,
            // and the next caller to look at the registry removes it. Until that happens a caller
            // polling for the manifest still sees the job as active, which is what keeps it
            // waiting rather than declaring an early exit one poll too soon.
        });

        Ok(Job {
            abort: task.abort_handle(),
            running,
            finished,
        })
    }
}

impl Drop for TranscodeRegistry {
    fn drop(&mut self) {
        // Best effort: if the lock is free, dropping the map drops every Job, and each Job's Drop
        // aborts its task and kills its child. If it is held, the map is dropped with the Arc's
        // last reference and the same thing happens a moment later.
        if let Ok(mut jobs) = self.jobs.try_lock() {
            jobs.clear();
        }
    }
}

/// Drop every job whose ffmpeg has exited.
///
/// Called on the paths that ask what is running, which the manifest poll already walks every
/// interval, so a finished job is reaped within one poll of exiting rather than on a timer.
fn reap(jobs: &mut HashMap<SessionKey, Job>) {
    jobs.retain(|_, job| !job.is_finished());
}

/// How many segments a playlist lists.
fn listed_segments(playlist: &str) -> usize {
    playlist.matches("#EXTINF").count()
}

/// How many segments are in a track's cache directory. None when it cannot be read.
async fn count_segments(dir: &Path) -> usize {
    let Ok(mut read) = tokio::fs::read_dir(dir).await else {
        return 0;
    };
    let mut count = 0;
    while let Ok(Some(item)) = read.next_entry().await {
        if item
            .path()
            .extension()
            .is_some_and(|ext| ext == "ts" || ext == "m4s")
        {
            count += 1;
        }
    }
    count
}

/// What to add to an early-exit message. Empty unless the tier that failed is the one whose
/// failures are almost always the render node.
fn vaapi_hint(tier: TranscodeTier, device: &Path) -> String {
    if tier == TranscodeTier::FullVaapi {
        format!(
            " Verify {} is bind-mounted and the container process is in the render group; \
             ffmpeg's stderr is in the container logs.",
            device.display()
        )
    } else {
        String::new()
    }
}

/// Keep the last 1200 bytes of ffmpeg's stderr.
///
/// Bounded because ffmpeg reports progress on stderr and will happily produce megabytes over a
/// feature film, and because the useful part of a failure is at the end.
async fn read_stderr_tail(stderr: Option<tokio::process::ChildStderr>) -> String {
    use tokio::io::AsyncReadExt;
    const KEEP: usize = 1200;

    let Some(mut stderr) = stderr else {
        return String::new();
    };
    let mut tail: Vec<u8> = Vec::with_capacity(KEEP * 2);
    let mut buf = [0u8; 8192];
    while let Ok(n) = stderr.read(&mut buf).await {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&buf[..n]);
        if tail.len() > KEEP * 2 {
            tail.drain(..tail.len() - KEEP);
        }
    }
    if tail.len() > KEEP {
        tail.drain(..tail.len() - KEEP);
    }
    String::from_utf8_lossy(&tail).into_owned()
}

// ---------------------------------------------------------------------------
// Cache eviction
// ---------------------------------------------------------------------------

/// One media item's worth of cached segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub media_id: String,
    pub dir: PathBuf,
    pub size_bytes: u64,
    /// Most recent access time anywhere under the directory.
    pub atime: SystemTime,
}

/// Choose which cached items to delete to get back under `max_bytes`.
///
/// Pure, so the policy can be checked without a filesystem. Least recently used first, and an item
/// with a transcode running is never chosen however old it looks — deleting the directory an
/// ffmpeg is writing into is how you turn a slow transcode into a broken one.
pub fn plan_eviction(
    entries: &[CacheEntry],
    max_bytes: u64,
    active_media_ids: &[String],
) -> Vec<PathBuf> {
    let total: u64 = entries.iter().map(|e| e.size_bytes).sum();
    if total <= max_bytes {
        return Vec::new();
    }

    let mut ordered: Vec<&CacheEntry> = entries.iter().collect();
    // Tie-break on media id so the same cache always evicts in the same order. Segment
    // directories written in the same second are common enough for this to matter.
    ordered.sort_by(|a, b| {
        a.atime
            .cmp(&b.atime)
            .then_with(|| a.media_id.cmp(&b.media_id))
    });

    let mut remaining = total;
    let mut doomed = Vec::new();
    for entry in ordered {
        if remaining <= max_bytes {
            break;
        }
        if active_media_ids.contains(&entry.media_id) {
            continue;
        }
        remaining = remaining.saturating_sub(entry.size_bytes);
        doomed.push(entry.dir.clone());
    }
    doomed
}

/// Read the cache directory and delete least-recently-used items until it fits in `max_bytes`.
///
/// Failures are logged and swallowed: a cache that cannot be trimmed is a disk problem to notice,
/// not a reason to refuse to play something.
pub async fn evict_lru(cache_root: &Path, max_bytes: u64, active_media_ids: &[String]) {
    let entries = match read_cache_entries(cache_root).await {
        Ok(e) => e,
        Err(err) => {
            tracing::warn!(root = %cache_root.display(), error = %err, "could not read the transcode cache");
            return;
        }
    };

    for dir in plan_eviction(&entries, max_bytes, active_media_ids) {
        match tokio::fs::remove_dir_all(&dir).await {
            Ok(()) => tracing::info!(dir = %dir.display(), "evicted from the transcode cache"),
            Err(err) => {
                tracing::warn!(dir = %dir.display(), error = %err, "could not evict from the transcode cache")
            }
        }
    }
}

/// Measure every media item in the cache.
///
/// Dot-directories are skipped. The extracted-subtitle cache lives at `.subs` and is tiny, cheap
/// to regenerate and not worth the churn of evicting.
async fn read_cache_entries(cache_root: &Path) -> std::io::Result<Vec<CacheEntry>> {
    let mut out = Vec::new();
    let mut read = match tokio::fs::read_dir(cache_root).await {
        Ok(r) => r,
        // No cache directory yet is not an error; nothing has been transcoded.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(err) => return Err(err),
    };

    while let Some(item) = read.next_entry().await? {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let dir = item.path();
        let Ok(meta) = tokio::fs::metadata(&dir).await else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let (size_bytes, atime) = measure_tree(&dir).await;
        out.push(CacheEntry {
            media_id: name,
            dir,
            size_bytes,
            atime: atime.max(meta.accessed().unwrap_or(SystemTime::UNIX_EPOCH)),
        });
    }
    Ok(out)
}

/// Total size and newest access time under a directory.
///
/// Iterative rather than recursive because an async fn that calls itself has to box its future,
/// and an explicit stack is clearer than the boxing would be. Unreadable entries are skipped:
/// a permission problem on one segment should not stop the cache being measured.
///
/// Access time is what the eviction order is built on, which assumes the filesystem records it.
/// Under `relatime` — the usual default — a read only bumps atime when it was already older than
/// mtime or than a day, so a directory being actively served can look a few hours stale. The
/// active-transcode check is what keeps that from mattering for anything currently playing.
async fn measure_tree(root: &Path) -> (u64, SystemTime) {
    let mut size = 0u64;
    let mut newest = SystemTime::UNIX_EPOCH;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(mut read) = tokio::fs::read_dir(&dir).await else {
            continue;
        };
        while let Ok(Some(item)) = read.next_entry().await {
            let path = item.path();
            let Ok(meta) = tokio::fs::metadata(&path).await else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else {
                size += meta.len();
            }
            if let Ok(atime) = meta.accessed() {
                newest = newest.max(atime);
            }
        }
    }
    (size, newest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // -----------------------------------------------------------------------
    // Eviction policy — pure, so it is a table
    // -----------------------------------------------------------------------

    fn entry(id: &str, size_mb: u64, age_secs: u64) -> CacheEntry {
        CacheEntry {
            media_id: id.into(),
            dir: PathBuf::from(format!("/cache/{id}")),
            size_bytes: size_mb * 1024 * 1024,
            atime: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 - age_secs),
        }
    }

    const MB: u64 = 1024 * 1024;

    #[test]
    fn a_cache_under_budget_is_left_alone() {
        let entries = vec![entry("a", 100, 10), entry("b", 100, 20)];
        assert!(plan_eviction(&entries, 500 * MB, &[]).is_empty());
        // Exactly at the budget is under it: evicting here would churn the cache for no gain.
        assert!(plan_eviction(&entries, 200 * MB, &[]).is_empty());
    }

    #[test]
    fn the_least_recently_used_goes_first_and_only_as_far_as_needed() {
        let entries = vec![
            entry("recent", 100, 10),
            entry("oldest", 100, 900),
            entry("middle", 100, 100),
        ];
        // 300 MB against a 250 MB budget: dropping the oldest alone gets under it, so the other
        // two stay. Evicting more than the budget needs throws away work for nothing.
        let doomed = plan_eviction(&entries, 250 * MB, &[]);
        assert_eq!(doomed, vec![PathBuf::from("/cache/oldest")]);

        let doomed = plan_eviction(&entries, 150 * MB, &[]);
        assert_eq!(
            doomed,
            vec![
                PathBuf::from("/cache/oldest"),
                PathBuf::from("/cache/middle")
            ]
        );
    }

    #[test]
    fn a_transcode_in_progress_is_never_evicted_however_old_it_looks() {
        let entries = vec![entry("playing", 100, 900), entry("idle", 100, 10)];
        // The oldest by access time is the one being written to. Deleting the directory an ffmpeg
        // is writing into turns a slow transcode into a broken one, so it is skipped and the
        // newer one goes instead.
        let doomed = plan_eviction(&entries, 150 * MB, &["playing".to_string()]);
        assert_eq!(doomed, vec![PathBuf::from("/cache/idle")]);
    }

    #[test]
    fn the_cache_can_stay_over_budget_when_everything_in_it_is_playing() {
        let entries = vec![entry("one", 100, 900), entry("two", 100, 10)];
        let active = vec!["one".to_string(), "two".to_string()];
        // Nothing is evictable. Being over budget is the better failure: the alternative is
        // breaking a stream that is running.
        assert!(plan_eviction(&entries, 50 * MB, &active).is_empty());
    }

    #[test]
    fn entries_with_the_same_access_time_evict_in_a_stable_order() {
        let entries = vec![entry("zzz", 100, 500), entry("aaa", 100, 500)];
        // Segment directories written in the same second are common, and an unstable order would
        // make which one survives depend on directory-read order.
        assert_eq!(
            plan_eviction(&entries, 150 * MB, &[]),
            vec![PathBuf::from("/cache/aaa")]
        );
    }

    // -----------------------------------------------------------------------
    // Configuration
    // -----------------------------------------------------------------------

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key: &str| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn an_empty_environment_is_the_defaults() {
        assert_eq!(
            TranscodeConfig::from_vars(&vars(&[])),
            TranscodeConfig::default()
        );
    }

    #[test]
    fn the_environment_overrides_what_it_names_and_nothing_else() {
        let cfg = TranscodeConfig::from_vars(&vars(&[
            ("FFMPEG_PATH", "/usr/local/bin/ffmpeg"),
            ("TRANSCODE_CACHE", "/var/cache/transcode"),
            ("VAAPI_DEVICE", "/dev/dri/renderD129"),
            ("TRANSCODE_MAX_CONCURRENT", "4"),
            ("TRANSCODE_CACHE_MAX_MB", "8192"),
            ("HLS_HEAD_START_SEGMENTS", "3"),
        ]));
        assert_eq!(cfg.head_start_segments, 3);
        assert_eq!(cfg.ffmpeg_bin, PathBuf::from("/usr/local/bin/ffmpeg"));
        assert_eq!(cfg.cache_root, PathBuf::from("/var/cache/transcode"));
        assert_eq!(
            cfg.ffmpeg.vaapi_device,
            PathBuf::from("/dev/dri/renderD129")
        );
        assert_eq!(cfg.max_concurrent, 4);
        assert_eq!(cfg.max_cache_bytes, 8192 * 1024 * 1024);
        // Untouched by any of the above.
        assert_eq!(cfg.manifest_wait, TranscodeConfig::default().manifest_wait);
    }

    #[test]
    fn a_typo_in_the_environment_does_not_stop_playback() {
        let cfg = TranscodeConfig::from_vars(&vars(&[
            ("TRANSCODE_MAX_CONCURRENT", "two"),
            ("TRANSCODE_CACHE_MAX_MB", ""),
        ]));
        assert_eq!(
            cfg.max_concurrent,
            TranscodeConfig::default().max_concurrent
        );
        assert_eq!(
            cfg.max_cache_bytes,
            TranscodeConfig::default().max_cache_bytes
        );
    }

    #[test]
    fn a_concurrency_of_zero_would_transcode_nothing_so_it_is_raised_to_one() {
        assert_eq!(
            TranscodeConfig::from_vars(&vars(&[("TRANSCODE_MAX_CONCURRENT", "0")])).max_concurrent,
            1
        );
    }

    // -----------------------------------------------------------------------
    // The runner, against a stand-in for ffmpeg
    // -----------------------------------------------------------------------

    /// Write an executable shell script that stands in for ffmpeg.
    ///
    /// It is handed the real argument vector, and the manifest path is its last argument — which
    /// [`build_args`] guarantees — so the fixture exercises the arguments the real thing would
    /// get rather than a simplified stand-in for them.
    ///
    /// The retry is for ETXTBSY. Another test thread forking while this file was still open for
    /// writing leaves that child holding the descriptor until its own exec completes, and our
    /// exec meanwhile sees a writer. Purely a fixture race — the real ffmpeg is an installed
    /// binary that nothing here writes — so it is waited out rather than worked around in the
    /// code under test.
    fn fake_ffmpeg(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"$1\" = --warmup ] && exit 0\nfor manifest; do :; done\n{body}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..200 {
            match std::process::Command::new(&path).arg("--warmup").status() {
                Ok(_) => return path,
                // ETXTBSY
                Err(err) if err.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(err) => panic!("fixture script {name}: {err}"),
            }
        }
        panic!("fixture script {name} never became executable");
    }

    fn config(cache_root: &Path, bin: PathBuf) -> TranscodeConfig {
        TranscodeConfig {
            ffmpeg_bin: bin,
            cache_root: cache_root.to_path_buf(),
            manifest_wait: Duration::from_secs(5),
            segment_wait: Duration::from_millis(400),
            poll_interval: Duration::from_millis(25),
            // The fixtures write a manifest and no segments; the head start has its own tests.
            head_start_segments: 0,
            ..TranscodeConfig::default()
        }
    }

    #[tokio::test]
    async fn a_transcode_that_writes_a_manifest_is_returned_to_the_caller() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "ok", r#"echo '#EXTM3U' > "$manifest""#);
        let reg = TranscodeRegistry::new(config(&tmp.path().join("cache"), bin));
        let key = SessionKey::new("film1", 0);

        let got = reg
            .ensure_hls(
                &key,
                Path::new("/media/film.mkv"),
                Some("h264"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
            .expect("manifest");

        assert_eq!(got, reg.manifest_path(&key));
        assert_eq!(
            tokio::fs::read_to_string(&got).await.unwrap().trim(),
            "#EXTM3U"
        );
    }

    #[tokio::test]
    async fn an_already_cached_manifest_starts_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        // A binary that would fail if it ran at all, so reaching it is the test failing.
        let bin = fake_ffmpeg(tmp.path(), "boom", "exit 1");
        let cache = tmp.path().join("cache");
        let reg = TranscodeRegistry::new(config(&cache, bin));
        let key = SessionKey::new("film1", 0);

        tokio::fs::create_dir_all(reg.cache_dir_for(&key))
            .await
            .unwrap();
        tokio::fs::write(reg.manifest_path(&key), "#EXTM3U\n#EXT-X-ENDLIST\n")
            .await
            .unwrap();

        let got = reg
            .ensure_hls(
                &key,
                Path::new("/media/film.mkv"),
                Some("h264"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
            .expect("cached manifest");
        assert_eq!(got, reg.manifest_path(&key));
        assert_eq!(reg.active_count().await, 0);
    }

    /// What a restart of the service in the middle of a film leaves in the cache.
    #[tokio::test]
    async fn an_encode_cut_short_is_done_again_but_only_once() {
        let tmp = tempfile::tempdir().unwrap();
        // Cut short itself, every time, so a second repair would show.
        let bin = fake_ffmpeg(
            tmp.path(),
            "short",
            r#"echo run >> "$0.runs"; echo '#EXTM3U new' > "$manifest""#,
        );
        let runs = tmp.path().join("short.runs");
        let reg = TranscodeRegistry::new(config(&tmp.path().join("cache"), bin));
        let key = SessionKey::new("film1", 0);
        tokio::fs::create_dir_all(reg.cache_dir_for(&key))
            .await
            .unwrap();
        tokio::fs::write(reg.manifest_path(&key), "#EXTM3U old\n")
            .await
            .unwrap();

        for _ in 0..3 {
            let got = reg
                .ensure_hls(
                    &key,
                    Path::new("/media/film.mkv"),
                    Some("h264"),
                    Some("aac"),
                    HwAccelMode::Auto,
                )
                .await
                .expect("manifest");
            assert_eq!(
                tokio::fs::read_to_string(&got).await.unwrap().trim(),
                "#EXTM3U new"
            );
            while reg.is_active(&key).await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\n");
    }

    /// Two segments, then it hangs: an encode still going.
    const ENDLESS: &str = r#"echo x >> "$0.runs"
printf '#EXTM3U\n#EXTINF:4,\nseg00000.ts\n#EXTINF:4,\nseg00001.ts\n' > "$manifest"
exec sleep 60"#;

    async fn ask(reg: &TranscodeRegistry, key: &SessionKey) -> Result<PathBuf, TranscodeError> {
        reg.ensure_hls(
            key,
            Path::new("/media/film.mkv"),
            Some("h264"),
            Some("aac"),
            HwAccelMode::Auto,
        )
        .await
    }

    fn one_slot(tmp: &Path, body: &str) -> TranscodeRegistry {
        let mut cfg = config(&tmp.join("cache"), fake_ffmpeg(tmp, "enc", body));
        cfg.max_concurrent = 1;
        cfg.idle_limit = Duration::from_millis(400);
        cfg.manifest_wait = Duration::from_secs(3);
        TranscodeRegistry::new(cfg)
    }

    #[tokio::test]
    async fn a_new_viewer_gets_the_slot_of_one_who_left() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = one_slot(tmp.path(), ENDLESS);
        let (left, new) = (SessionKey::new("left", 0), SessionKey::new("new", 0));
        ask(&reg, &left).await.expect("the first viewer");
        reg.segment_asked(&left, 0);

        ask(&reg, &new).await.expect("the second viewer");
        assert!(reg.is_active(&new).await);
        assert!(!reg.is_active(&left).await);
    }

    #[tokio::test]
    async fn sound_alone_does_not_wait_for_a_picture() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = one_slot(tmp.path(), ENDLESS);
        let (film, mut sound) = (SessionKey::new("film", 0), SessionKey::new("sound", 0));
        sound.keep_video = true;
        ask(&reg, &film).await.expect("the film");
        reg.segment_asked(&film, 0);
        ask(&reg, &sound).await.expect("the sound");
        assert!(reg.is_active(&film).await, "and the film goes on");
        assert!(reg.is_active(&sound).await);
    }

    #[tokio::test]
    async fn a_viewer_who_is_watching_keeps_the_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = one_slot(tmp.path(), ENDLESS);
        let (watched, new) = (SessionKey::new("watched", 0), SessionKey::new("new", 0));
        ask(&reg, &watched).await.expect("the first viewer");
        let watching = async {
            loop {
                reg.segment_asked(&watched, 0);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::select! {
            got = ask(&reg, &new) => {
                assert!(matches!(got, Err(TranscodeError::TimedOut { .. })), "{got:?}");
            }
            () = watching => {}
        }
        assert!(reg.is_active(&watched).await);
    }

    /// Nobody else wants the slot, so an encode goes on however long the viewer is away.
    #[tokio::test]
    async fn an_idle_encode_is_left_alone_while_nobody_needs_its_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = one_slot(tmp.path(), ENDLESS);
        let key = SessionKey::new("film", 0);
        ask(&reg, &key).await.expect("manifest");
        tokio::time::sleep(Duration::from_millis(600)).await;
        ask(&reg, &key).await.expect("manifest");
        assert!(reg.is_active(&key).await);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("enc.runs")).unwrap(),
            "x\n"
        );
    }

    /// A paused player reloads the playlist: it must not get a shorter one than it had, it must
    /// not take the slot back while paused, and once it plays on the film is encoded again.
    #[tokio::test]
    async fn a_paused_viewer_can_play_on_after_losing_the_slot() {
        let tmp = tempfile::tempdir().unwrap();
        // The first run lists five segments, every later one two.
        let reg = one_slot(
            tmp.path(),
            r#"echo x >> "$0.runs"
n=2; [ "$(wc -l < "$0.runs")" -eq 1 ] && n=5
{ echo '#EXTM3U'; while [ $n -gt 0 ]; do echo '#EXTINF:4,'; n=$((n-1)); done; } > "$manifest"
exec sleep 60"#,
        );
        let (paused, new) = (SessionKey::new("paused", 0), SessionKey::new("new", 0));
        ask(&reg, &paused).await.expect("the first viewer");
        reg.segment_asked(&paused, 1);
        ask(&reg, &new).await.expect("the second viewer");
        assert!(!reg.is_active(&paused).await, "stopped");

        // Reloads while paused, with the other viewer watching.
        for _ in 0..4 {
            reg.segment_asked(&new, 0);
            let playlist = ask(&reg, &paused).await.expect("the playlist it had");
            let text = std::fs::read_to_string(playlist).unwrap();
            assert_eq!(listed_segments(&text), 5);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(reg.is_active(&new).await, "the slot was not taken back");

        // It plays on, and the other one has gone.
        reg.stop(&new).await;
        reg.segment_asked(&paused, 2);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let playlist = ask(&reg, &paused).await.expect("the playlist it had");
        assert_eq!(
            listed_segments(&std::fs::read_to_string(playlist).unwrap()),
            5,
            "until the new encode has got as far"
        );
        assert_eq!(
            listed_segments(&std::fs::read_to_string(reg.manifest_path(&paused)).unwrap()),
            2,
            "it is being encoded again"
        );
    }

    #[tokio::test]
    async fn an_ffmpeg_that_exits_without_a_manifest_fails_the_caller_early() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "fail", "echo 'no render node' >&2\nexit 1");
        let mut cfg = config(&tmp.path().join("cache"), bin);
        cfg.manifest_wait = Duration::from_secs(30);
        let reg = TranscodeRegistry::new(cfg);
        let key = SessionKey::new("film1", 0);

        let started = std::time::Instant::now();
        let err = reg
            .ensure_hls(
                &key,
                Path::new("/media/film.mkv"),
                Some("h264"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
            .expect_err("should fail");

        assert!(
            matches!(err, TranscodeError::ExitedEarly { .. }),
            "got {err:?}"
        );
        // The point of noticing the exit is not having to wait out the full window.
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_vaapi_failure_says_what_to_check_and_others_do_not() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "fail", "exit 1");
        let reg = TranscodeRegistry::new(config(&tmp.path().join("cache"), bin));

        // hevc forces the VAAPI tier, and its failures are nearly always the render node.
        let err = reg
            .ensure_hls(
                &SessionKey::new("film1", 0),
                Path::new("/media/film.mkv"),
                Some("hevc"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
            .expect_err("should fail");
        assert!(err.to_string().contains("renderD128"), "got {err}");

        // A remux failure is not, so pointing at the render node would be a red herring.
        let err = reg
            .ensure_hls(
                &SessionKey::new("film2", 0),
                Path::new("/media/film.mkv"),
                Some("h264"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
            .expect_err("should fail");
        assert!(!err.to_string().contains("renderD128"), "got {err}");
    }

    #[tokio::test]
    async fn a_timeout_is_reported_as_a_timeout_while_ffmpeg_is_still_running() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "slow", "sleep 30");
        let mut cfg = config(&tmp.path().join("cache"), bin);
        cfg.manifest_wait = Duration::from_millis(300);
        let reg = TranscodeRegistry::new(cfg);
        let key = SessionKey::new("film1", 0);

        let err = reg
            .ensure_hls(
                &key,
                Path::new("/media/film.mkv"),
                Some("h264"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
            .expect_err("should time out");
        assert!(
            matches!(err, TranscodeError::TimedOut { .. }),
            "got {err:?}"
        );
        // Still running, and still claimed: a timed-out wait does not abandon the transcode, so a
        // client that asks again finds the encode already under way.
        assert!(reg.is_active(&key).await);
    }

    #[tokio::test]
    async fn two_requests_for_the_same_track_start_one_transcode() {
        let tmp = tempfile::tempdir().unwrap();
        let counter = tmp.path().join("spawns");
        let bin = fake_ffmpeg(
            tmp.path(),
            "count",
            &format!(
                "echo x >> {c}\nsleep 0.2\necho '#EXTM3U' > \"$manifest\"\nsleep 2",
                c = counter.display()
            ),
        );
        let reg = Arc::new(TranscodeRegistry::new(config(
            &tmp.path().join("cache"),
            bin,
        )));
        let key = SessionKey::new("film1", 0);

        // A player asks for the manifest and the first segment at once, so this is the normal
        // case rather than a rare race.
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let reg = Arc::clone(&reg);
            let key = key.clone();
            set.spawn(async move {
                reg.ensure_hls(
                    &key,
                    Path::new("/m/f.mkv"),
                    Some("h264"),
                    Some("aac"),
                    HwAccelMode::Auto,
                )
                .await
                .map(|_| ())
            });
        }
        while let Some(res) = set.join_next().await {
            res.unwrap().expect("all four callers get the manifest");
        }

        let spawns = tokio::fs::read_to_string(&counter)
            .await
            .unwrap_or_default();
        assert_eq!(
            spawns.lines().count(),
            1,
            "spawned more than once: {spawns:?}"
        );
    }

    #[tokio::test]
    async fn stopping_a_session_kills_its_ffmpeg() {
        let tmp = tempfile::tempdir().unwrap();
        // Writes the manifest immediately so the caller returns, then keeps "encoding". If the
        // kill does not land, the marker appears and the assertion below fails.
        let marker = tmp.path().join("still-running");
        let bin = fake_ffmpeg(
            tmp.path(),
            "longrun",
            &format!(
                "echo '#EXTM3U' > \"$manifest\"\nsleep 3\ntouch {m}",
                m = marker.display()
            ),
        );
        let reg = TranscodeRegistry::new(config(&tmp.path().join("cache"), bin));
        let key = SessionKey::new("film1", 0);

        reg.ensure_hls(
            &key,
            Path::new("/m/f.mkv"),
            Some("h264"),
            Some("aac"),
            HwAccelMode::Auto,
        )
        .await
        .expect("manifest");
        assert!(reg.is_active(&key).await);

        assert!(reg.stop(&key).await, "there was a session to stop");
        assert!(!reg.is_active(&key).await);

        // Well past where the marker would have been written had the process survived.
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            !marker.exists(),
            "ffmpeg outlived the session that started it"
        );
    }

    #[tokio::test]
    async fn stopping_something_that_is_not_running_is_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "noop", "true");
        let reg = TranscodeRegistry::new(config(&tmp.path().join("cache"), bin));
        assert!(!reg.stop(&SessionKey::new("never-started", 0)).await);
    }

    #[tokio::test]
    async fn the_concurrency_cap_bounds_encoding_not_spawning() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("log");
        // Each run records when it starts and when it ends, with its manifest in between. The
        // sleep after the manifest is the point of the fixture: a real transcode goes on long after
        // the manifest appears, and the slot has to stay held for all of it.
        let bin = fake_ffmpeg(
            tmp.path(),
            "slot",
            &format!(
                "echo start >> {l}\necho '#EXTM3U' > \"$manifest\"\nsleep 1\necho end >> {l}",
                l = log.display()
            ),
        );
        let mut cfg = config(&tmp.path().join("cache"), bin);
        cfg.max_concurrent = 1;
        let reg = Arc::new(TranscodeRegistry::new(cfg));

        // The first has its manifest, and so the only slot, before the second is asked for. Asking
        // for both at once would leave it to the scheduler which of them got the slot.
        reg.ensure_hls(
            &SessionKey::new("film1", 0),
            Path::new("/m/f.mkv"),
            Some("h264"),
            Some("aac"),
            HwAccelMode::Auto,
        )
        .await
        .expect("first manifest");

        // The second gets its manifest too, once it has a slot. A cap that only bounded the spawn
        // moment would start it while the first is still encoding: a transcode runs linearly to the
        // end of the file, so the slot has to be held for its whole life to bound anything.
        reg.ensure_hls(
            &SessionKey::new("film2", 0),
            Path::new("/m/g.mkv"),
            Some("h264"),
            Some("aac"),
            HwAccelMode::Auto,
        )
        .await
        .expect("second manifest, once a slot frees");

        let log = tokio::fs::read_to_string(&log).await.unwrap_or_default();
        assert_eq!(
            log.lines().take(3).collect::<Vec<_>>(),
            ["start", "end", "start"],
            "the second started while the first was still encoding"
        );
    }

    /// Writes its manifest with the first segment, then a segment every 50 ms up to `total`.
    fn segment_writer(dir: &Path, total: u32) -> PathBuf {
        fake_ffmpeg(
            dir,
            "segments",
            &format!(
                "dir=$(dirname \"$manifest\")\ni=0\nwhile [ $i -lt {total} ]; do\n\
                 echo x > \"$dir/seg$i.ts\"\necho '#EXTM3U' > \"$manifest\"\n\
                 i=$((i+1))\nsleep 0.05\ndone"
            ),
        )
    }

    #[tokio::test]
    async fn a_player_is_given_a_head_start_before_it_gets_the_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = config(&tmp.path().join("cache"), segment_writer(tmp.path(), 60));
        cfg.head_start_segments = 5;
        let reg = TranscodeRegistry::new(cfg);
        let key = SessionKey::new("film1", 0);

        // The second time the manifest is already there, and the transcode still running.
        for wanted in [5, 5] {
            reg.ensure_hls(
                &key,
                Path::new("/m/f.mkv"),
                Some("h264"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
            .expect("manifest");
            assert!(count_segments(&reg.cache_dir_for(&key)).await >= wanted);
        }
    }

    #[tokio::test]
    async fn a_manifest_found_just_after_the_encode_began_waits_for_the_head_start_too() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = config(&tmp.path().join("cache"), segment_writer(tmp.path(), 60));
        cfg.head_start_segments = 5;
        let reg = Arc::new(TranscodeRegistry::new(cfg));
        let key = SessionKey::new("film1", 0);
        let ask = |reg: Arc<TranscodeRegistry>, key: SessionKey| async move {
            reg.ensure_hls(
                &key,
                Path::new("/m/f.mkv"),
                Some("h264"),
                Some("aac"),
                HwAccelMode::Auto,
            )
            .await
        };

        let first = tokio::spawn(ask(Arc::clone(&reg), key.clone()));
        while !reg.manifest_path(&key).exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ask(Arc::clone(&reg), key.clone()).await.expect("manifest");
        assert!(count_segments(&reg.cache_dir_for(&key)).await >= 5);
        first.await.unwrap().expect("manifest");
    }

    #[tokio::test]
    async fn the_head_start_does_not_wait_for_segments_that_are_not_coming() {
        let tmp = tempfile::tempdir().unwrap();
        // A file shorter than the head start: the transcode is over after two segments.
        let mut cfg = config(&tmp.path().join("cache"), segment_writer(tmp.path(), 2));
        cfg.head_start_segments = 100;
        let reg = TranscodeRegistry::new(cfg);

        let started = std::time::Instant::now();
        reg.ensure_hls(
            &SessionKey::new("short", 0),
            Path::new("/m/f.mkv"),
            Some("h264"),
            Some("aac"),
            HwAccelMode::Auto,
        )
        .await
        .expect("manifest");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn the_head_start_gives_up_when_the_encode_is_slow() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(
            tmp.path(),
            "slow",
            "echo '#EXTM3U' > \"$manifest\"\nsleep 30",
        );
        let mut cfg = config(&tmp.path().join("cache"), bin);
        cfg.head_start_segments = 8;
        cfg.head_start_wait = Duration::from_millis(300);
        let reg = TranscodeRegistry::new(cfg);

        let started = std::time::Instant::now();
        reg.ensure_hls(
            &SessionKey::new("film1", 0),
            Path::new("/m/f.mkv"),
            Some("h264"),
            Some("aac"),
            HwAccelMode::Auto,
        )
        .await
        .expect("the manifest is there, just with less behind it");
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// Run `fut` for `steps` polls, then drop it wherever it has got to.
    async fn abandon_after<F: std::future::Future>(fut: F, steps: usize) {
        let mut fut = Box::pin(fut);
        let mut left = steps;
        std::future::poll_fn(|cx| {
            if left == 0 {
                return std::task::Poll::Ready(());
            }
            left -= 1;
            fut.as_mut().poll(cx).map(|_| ())
        })
        .await
    }

    #[tokio::test]
    async fn a_viewer_leaving_while_a_transcode_starts_does_not_block_the_next_one() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "ok", r#"echo '#EXTM3U' > "$manifest""#);
        let mut cfg = config(&tmp.path().join("cache"), bin);
        cfg.manifest_wait = Duration::from_secs(2);
        let reg = TranscodeRegistry::new(cfg);

        // Whichever await the request is dropped at, the next request for the track must work.
        for steps in 1..=12 {
            let key = SessionKey::new(format!("film{steps}"), 0);
            let ask = || {
                reg.ensure_hls(
                    &key,
                    Path::new("/m/f.mkv"),
                    Some("h264"),
                    Some("aac"),
                    HwAccelMode::Auto,
                )
            };
            abandon_after(ask(), steps).await;
            let again = ask().await;
            assert!(again.is_ok(), "left after {steps} polls: {again:?}");
        }
    }

    #[tokio::test]
    async fn each_audio_track_is_a_separate_session() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "ok", r#"echo '#EXTM3U' > "$manifest""#);
        let reg = TranscodeRegistry::new(config(&tmp.path().join("cache"), bin));

        for idx in [0usize, 2] {
            reg.ensure_hls(
                &SessionKey::new("film1", idx),
                Path::new("/m/f.mkv"),
                Some("h264"),
                Some("ac3"),
                HwAccelMode::Auto,
            )
            .await
            .expect("manifest");
        }

        // Switching audio track is a different encode with a different -map, so its segments
        // cannot share a directory with the other track's.
        let a0 = reg.manifest_path(&SessionKey::new("film1", 0));
        let a2 = reg.manifest_path(&SessionKey::new("film1", 2));
        assert_ne!(a0, a2);
        assert!(a0.exists() && a2.exists());
    }

    #[tokio::test]
    async fn waiting_for_a_segment_gives_up_rather_than_hanging() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "noop", "true");
        let reg = TranscodeRegistry::new(config(&tmp.path().join("cache"), bin));

        let present = tmp.path().join("seg00000.ts");
        tokio::fs::write(&present, b"x").await.unwrap();
        assert!(reg.wait_for_segment(&present).await);

        // A segment ahead of the transcode position is the normal reason for this, not a failure.
        assert!(!reg.wait_for_segment(&tmp.path().join("seg99999.ts")).await);
    }

    #[tokio::test]
    async fn a_segment_that_arrives_during_the_wait_is_picked_up() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_ffmpeg(tmp.path(), "noop", "true");
        let mut cfg = config(&tmp.path().join("cache"), bin);
        cfg.segment_wait = Duration::from_secs(3);
        let reg = TranscodeRegistry::new(cfg);

        let seg = tmp.path().join("seg00007.ts");
        let writer = {
            let seg = seg.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                tokio::fs::write(&seg, b"x").await.unwrap();
            })
        };
        assert!(reg.wait_for_segment(&seg).await);
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn eviction_reads_the_cache_and_skips_the_subtitle_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        for id in ["old", "new"] {
            let dir = root.join(id).join("a0");
            tokio::fs::create_dir_all(&dir).await.unwrap();
            tokio::fs::write(dir.join("seg00000.ts"), vec![0u8; 2 * MB as usize])
                .await
                .unwrap();
        }
        // The extracted-subtitle cache is a dot-dir, tiny and cheap to regenerate, so eviction
        // leaves it alone rather than churning it.
        let subs = root.join(".subs");
        tokio::fs::create_dir_all(&subs).await.unwrap();
        tokio::fs::write(subs.join("5.vtt"), b"WEBVTT")
            .await
            .unwrap();

        evict_lru(root, MB, &[]).await;

        assert!(
            subs.join("5.vtt").exists(),
            "the subtitle cache was evicted"
        );
        let survivors = ["old", "new"]
            .iter()
            .filter(|id| root.join(id).exists())
            .count();
        assert!(
            survivors < 2,
            "nothing was evicted from a cache over budget"
        );
    }

    #[tokio::test]
    async fn eviction_on_a_cache_that_does_not_exist_yet_is_quiet() {
        let tmp = tempfile::tempdir().unwrap();
        evict_lru(&tmp.path().join("never-created"), MB, &[]).await;
    }
}
