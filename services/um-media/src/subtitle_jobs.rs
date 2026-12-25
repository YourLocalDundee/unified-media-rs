//! The two background passes over subtitles: work out what is wanted, then go and get it.
//!
//! Ported from `app/src/lib/subtitle/{scanner,downloader}.ts`. The decisions all live in
//! [`crate::wants`]; this is the I/O around them — the database, the OpenSubtitles client, and the
//! file written beside the media.

use std::path::PathBuf;
use std::time::Duration;

use tracing::{debug, info, warn};
use um_clients::opensubtitles::{
    pick_best, HearingImpaired, MediaType, OpenSubtitlesClient, SearchParams, Subtitle,
};
use um_db::queries::subtitles as q;

use crate::wants::{
    classify_download, normalize_lang, subtitle_output_path, DownloadStep, EpisodePlan,
    NumberingMode, RejectedWrite, RunSummary, WantOutcome,
};

/// How long to wait between downloads.
///
/// Not a throughput knob. OpenSubtitles rate-limits bursts, and a backfill of a few hundred wants
/// is exactly the shape that trips it — the pause is what keeps a large first run from getting the
/// account throttled part-way through.
const PAUSE_BETWEEN_DOWNLOADS: Duration = Duration::from_secs(1);

/// What a scan did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanSummary {
    /// Playable files looked at.
    pub scanned: u32,
    pub created: u32,
    pub pruned: u64,
    pub series_renumbered: u32,
}

/// What the admin's subtitle list calls a file: `Show S01E02 - Title`, or `Film (1999)`.
fn want_title(item: &q::ScannableItem) -> String {
    if item.media_type == "episode" {
        format!(
            "{} S{:02}E{:02} - {}",
            item.series_title.as_deref().unwrap_or("Unknown Series"),
            item.season_number.unwrap_or(0),
            item.episode_number.unwrap_or(0),
            item.title
        )
    } else {
        let year = item.year.map_or_else(|| "?".to_owned(), |y| y.to_string());
        format!("{} ({year})", item.title)
    }
}

/// The subtitle pipeline.
pub struct SubtitleService {
    pool: sqlx::SqlitePool,
    client: OpenSubtitlesClient,
    http: reqwest::Client,
    /// Which languages to want. Empty means the pipeline does nothing.
    languages: Vec<String>,
    /// Whether downloaded files may be written beside the media.
    ///
    /// The old app gates this on `SUBTITLE_MEDIA_ROOT` being set but never uses its value — the
    /// path comes from the want's own `media_path`. It is kept as the same on/off switch rather
    /// than quietly given a new meaning, because a deployment that has it unset is one that has
    /// decided not to write into the library yet.
    write_enabled: bool,
    pause: Duration,
}

impl SubtitleService {
    pub fn new(
        pool: sqlx::SqlitePool,
        client: OpenSubtitlesClient,
        http: reqwest::Client,
        languages: Vec<String>,
        write_enabled: bool,
    ) -> Self {
        Self {
            pool,
            client,
            http,
            languages,
            write_enabled,
            pause: PAUSE_BETWEEN_DOWNLOADS,
        }
    }

    /// Search OpenSubtitles for what `want` describes, the way the download pass does: an
    /// episode by its series' id and numbering (probing season against absolute numbering once
    /// per series), a movie by its own id, else by title. For the player's manual picker, which
    /// builds a want that is never stored.
    pub async fn search_for(
        &self,
        want: &q::SubtitleWant,
    ) -> Result<Vec<Subtitle>, um_clients::opensubtitles::OpenSubtitlesError> {
        self.search(want).await
    }

    /// The OpenSubtitles client, for the manual grab's download link.
    pub fn client(&self) -> &OpenSubtitlesClient {
        &self.client
    }

    /// Shorten the pause between downloads. For tests; production has no reason to.
    pub fn with_pause(mut self, pause: Duration) -> Self {
        self.pause = pause;
        self
    }

    // -----------------------------------------------------------------------
    // Scan
    // -----------------------------------------------------------------------

    /// Walk the library and make sure every playable file wants subtitles in every configured
    /// language.
    ///
    /// Safe to run as often as anyone likes: creating a want is `INSERT OR IGNORE` against the
    /// unique index, so a repeat pass adds nothing. That is also why it cannot un-fail anything —
    /// a row that ended `failed` already exists and is never replaced.
    pub async fn scan(&self, now_ms: i64) -> Result<ScanSummary, um_db::DbError> {
        let mut summary = ScanSummary::default();
        if self.languages.is_empty() {
            warn!("no valid SUBTITLE_LANGUAGES configured; the subtitle scan has nothing to want");
            return Ok(summary);
        }

        // Absolute numbering first: the downloader reads it, and a series that gained episodes
        // since the last pass has stale numbers until this runs.
        for series_id in q::series_with_episodes(&self.pool).await? {
            q::recompute_absolute_numbers(&self.pool, &series_id).await?;
            summary.series_renumbered += 1;
        }

        // Prune before creating, so a want whose media row has gone does not survive the pass that
        // was meant to notice.
        summary.pruned = q::prune_orphaned(&self.pool).await?;

        for item in q::scannable_items(&self.pool).await? {
            // The `subtitle_wants` vocabulary is capitalised where `media_items`' is not.
            let want_type = if item.media_type == "movie" {
                "Movie"
            } else {
                "Episode"
            };
            let title = want_title(&item);
            // OpenSubtitles wants the number alone.
            let imdb_id = item.imdb_id.as_deref().map(|id| match id.get(..2) {
                Some(prefix) if prefix.eq_ignore_ascii_case("tt") => &id[2..],
                _ => id,
            });
            for language in &self.languages {
                // One picked by hand in the player counts, whichever kind it was: looking for
                // another would spend the day's allowance on a file that has its subtitles.
                if q::has_live_want(&self.pool, &item.id, language).await? {
                    continue;
                }
                let created = q::upsert_want(
                    &self.pool,
                    &item.id,
                    want_type,
                    &title,
                    imdb_id.filter(|id| !id.is_empty()),
                    Some(&item.file_path),
                    language,
                    false,
                    false,
                    now_ms,
                )
                .await?;
                if created {
                    summary.created += 1;
                }
            }
            summary.scanned += 1;
        }

        info!(
            scanned = summary.scanned,
            created = summary.created,
            pruned = summary.pruned,
            series = summary.series_renumbered,
            "subtitle scan finished"
        );
        Ok(summary)
    }

    /// Give every `skipped` want another look.
    ///
    /// `skipped` means "nothing matched when we last looked", not "nothing ever will": the
    /// catalogue grows as people upload. Run before a scan and a download pass so the reset rows
    /// are searched again the same night.
    pub async fn recheck_skipped(&self, now_ms: i64) -> Result<u64, um_db::DbError> {
        let reset = q::reset_skipped_to_wanted(&self.pool, now_ms).await?;
        info!(reset, "skipped subtitles put back for another look");
        Ok(reset)
    }

    // -----------------------------------------------------------------------
    // Download
    // -----------------------------------------------------------------------

    /// Work through everything still wanted.
    ///
    /// The day's allowance is read up front, from the API rather than from a local count. A
    /// backfill that cannot finish today then stops before spending anything instead of
    /// discovering the ceiling mid-run — which would mark that row `failed`, and a `failed` row is
    /// never retried or recreated.
    pub async fn download_pending(&self, now_ms: i64) -> Result<RunSummary, um_db::DbError> {
        let mut summary = RunSummary::default();

        let mut remaining = match self.client.user_info().await {
            Ok(Some(info)) => info.remaining_downloads,
            // No credentials, so no account to ask about. The anonymous bucket's ceiling is not
            // reported anywhere, so this runs and lets the API say no.
            Ok(None) => i64::MAX,
            Err(err) => {
                warn!(error = %err, "could not read the OpenSubtitles quota; continuing without it");
                i64::MAX
            }
        };

        let wants = q::wanted(&self.pool).await?;
        info!(
            wants = wants.len(),
            remaining, "starting the subtitle download pass"
        );

        for want in wants {
            if remaining <= 0 {
                summary.quota_exhausted = true;
                break;
            }

            let Some((outcome, spent)) = self.process(&want, now_ms).await? else {
                summary.quota_exhausted = true;
                break;
            };
            summary.record(outcome);
            if let Some(left) = spent {
                remaining = left;
            }

            tokio::time::sleep(self.pause).await;
        }

        if summary.quota_exhausted {
            warn!("the daily OpenSubtitles quota is spent; the rest stay wanted for tomorrow");
        }
        info!(
            downloaded = summary.downloaded,
            skipped = summary.skipped,
            failed = summary.failed,
            "subtitle download pass finished"
        );
        Ok(summary)
    }

    /// One want. Returns what happened, and the quota left if this spent any; `None` when
    /// the day's downloads turned out to be used up, which leaves the want as it was.
    async fn process(
        &self,
        want: &q::SubtitleWant,
        now_ms: i64,
    ) -> Result<Option<(WantOutcome, Option<i64>)>, um_db::DbError> {
        // Costs nothing and catches the common orphan: a moved file gets a fresh media row on the
        // next scan, leaving this want pointing at a path that is gone. Without the check the
        // title-query fallback can still "find" something and spend a real download on content
        // that can never be written anywhere.
        if let Some(path) = want.media_path.as_deref() {
            if !tokio::fs::try_exists(path).await.unwrap_or(false) {
                debug!(
                    path,
                    "the media file is gone; skipping without spending quota"
                );
                return self
                    .finish(want, DownloadStep::MediaGone, None, None, None, now_ms)
                    .await;
            }
        }

        let candidates = match self.search(want).await {
            Ok(found) => found,
            Err(err) => {
                // A search failing is not the same as finding nothing, but it is also not a
                // permanent failure, and marking it `failed` would retire the want for good. It
                // stays skippable so the next run tries again.
                warn!(want = want.id, error = %err, "the subtitle search failed");
                return self
                    .finish(want, DownloadStep::NoCandidates, None, None, None, now_ms)
                    .await;
            }
        };

        let Some(best) = pick_best(&candidates, want.hi) else {
            return self
                .finish(want, DownloadStep::NoCandidates, None, None, None, now_ms)
                .await;
        };
        let Some(file_id) = best.file_id() else {
            return self
                .finish(want, DownloadStep::NoCandidates, None, None, None, now_ms)
                .await;
        };

        let link = match self.client.download_link(file_id).await {
            Ok(link) if !link.link.is_empty() => link,
            Ok(_) => {
                return self
                    .finish(want, DownloadStep::NoLink, None, None, None, now_ms)
                    .await
            }
            // Nothing is wrong with this want: it stays wanted, and the run stops.
            Err(err) if err.is_quota_spent() => return Ok(None),
            Err(err) => {
                warn!(want = want.id, error = %err, "could not get a download link");
                return self
                    .finish(want, DownloadStep::NoLink, None, None, None, now_ms)
                    .await;
            }
        };
        let spent = Some(link.remaining);

        let body = match self.http.get(&link.link).send().await {
            Ok(response) if response.status().is_success() => response.text().await.ok(),
            Ok(response) => {
                warn!(want = want.id, status = %response.status(), "the download link would not serve the file");
                None
            }
            Err(err) => {
                warn!(want = want.id, error = %err, "fetching the subtitle failed");
                None
            }
        };
        let Some(body) = body else {
            return self
                .finish(
                    want,
                    DownloadStep::FetchFailed,
                    Some(file_id),
                    None,
                    spent,
                    now_ms,
                )
                .await;
        };

        let written = self.write(want, &body).await;
        self.finish(
            want,
            DownloadStep::Fetched,
            Some(file_id),
            written,
            spent,
            now_ms,
        )
        .await
    }

    /// Write the subtitle beside its media file, or say why not.
    ///
    /// A refusal is not a failure. The download is already spent and the row still records what
    /// was fetched, so marking it failed would only cause the quota to be spent again tomorrow on
    /// the same file it still could not write.
    async fn write(&self, want: &q::SubtitleWant, body: &str) -> Option<PathBuf> {
        if !self.write_enabled {
            warn!("SUBTITLE_MEDIA_ROOT is not set; the subtitle was fetched but not written");
            return None;
        }

        let out = match subtitle_output_path(want.media_path.as_deref(), &want.language, body) {
            Ok(path) => path,
            Err(RejectedWrite::NoMediaPath) => return None,
            Err(RejectedWrite::NotSubrip) => {
                warn!(
                    want = want.id,
                    "the downloaded body is not SubRip; discarding it"
                );
                return None;
            }
            Err(RejectedWrite::UnsafeLanguage) => {
                // Rows are validated on insert, so reaching this means a legacy or hand-edited
                // one. It is the last guard before the tag becomes part of a filename.
                warn!(
                    want = want.id,
                    "refusing to write a subtitle with an invalid language tag"
                );
                return None;
            }
        };

        // Written to a temporary name and renamed into place, so a crash part-way cannot leave a
        // half-written file where a complete one used to be.
        let tmp = out.with_extension(format!("srt.{}.tmp", std::process::id()));
        if let Err(err) = tokio::fs::write(&tmp, body).await {
            warn!(path = %tmp.display(), error = %err, "could not write the subtitle");
            return None;
        }
        if let Err(err) = tokio::fs::rename(&tmp, &out).await {
            warn!(path = %out.display(), error = %err, "could not move the subtitle into place");
            let _ = tokio::fs::remove_file(&tmp).await;
            return None;
        }
        Some(out)
    }

    /// Record the outcome against the want.
    ///
    /// `spent` is what the API said was left after this download, which is the figure the run's
    /// budget is carried on: it is the account's real allowance rather than a local count, so
    /// anything else spending the quota is accounted for too.
    async fn finish(
        &self,
        want: &q::SubtitleWant,
        step: DownloadStep,
        file_id: Option<i64>,
        path: Option<PathBuf>,
        spent: Option<i64>,
        now_ms: i64,
    ) -> Result<Option<(WantOutcome, Option<i64>)>, um_db::DbError> {
        let outcome = classify_download(step);
        q::set_status(
            &self.pool,
            want.id,
            outcome.as_str(),
            file_id,
            path.as_deref().and_then(|p| p.to_str()),
            now_ms,
        )
        .await?;
        Ok(Some((outcome, spent)))
    }

    // -----------------------------------------------------------------------
    // Searching
    // -----------------------------------------------------------------------

    /// Find candidates for a want.
    ///
    /// The identity to search on is chosen the way OpenSubtitles actually resolves things:
    /// `imdb_id` first, then `tmdb_id` (with season and episode for an episode), then the title as
    /// a last resort. Sending only `imdb_id` was the original bug — it is null on every item this
    /// library holds, so every search came back 400, was swallowed as "no results", and every want
    /// landed on `skipped`.
    async fn search(
        &self,
        want: &q::SubtitleWant,
    ) -> Result<Vec<Subtitle>, um_clients::opensubtitles::OpenSubtitlesError> {
        let hi = if want.hi {
            HearingImpaired::Only
        } else {
            HearingImpaired::Include
        };
        let meta = q::media_meta(&self.pool, &want.media_item_id)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();

        if want.media_item_type == "Episode" {
            return self.search_episode(want, &meta, hi).await;
        }

        let mut params = SearchParams {
            imdb_id: None,
            parent_imdb_id: None,
            tmdb_id: None,
            parent_tmdb_id: None,
            query: None,
            season_number: None,
            episode_number: None,
            languages: want.language.clone(),
            media_type: MediaType::Movie,
            hearing_impaired: Some(hi),
        };
        match (&want.imdb_id, meta.tmdb_id) {
            (Some(imdb), _) => params.imdb_id = Some(imdb.clone()),
            (None, Some(tmdb)) => params.tmdb_id = Some(tmdb),
            (None, None) => {
                params.query = Some(if meta.title.is_empty() {
                    want.title.clone()
                } else {
                    meta.title.clone()
                })
            }
        }
        self.client.search(&params).await
    }

    async fn search_episode(
        &self,
        want: &q::SubtitleWant,
        meta: &q::MediaMeta,
        hi: HearingImpaired,
    ) -> Result<Vec<Subtitle>, um_clients::opensubtitles::OpenSubtitlesError> {
        let series = match meta.series_id.as_deref() {
            Some(id) => um_db::queries::media::item_by_id(&self.pool, id)
                .await
                .ok()
                .flatten(),
            None => None,
        };

        let mut base = SearchParams {
            imdb_id: None,
            parent_imdb_id: None,
            tmdb_id: None,
            parent_tmdb_id: None,
            query: None,
            season_number: None,
            episode_number: None,
            languages: want.language.clone(),
            media_type: MediaType::Episode,
            hearing_impaired: Some(hi),
        };
        // The series IMDB id before the episode's own: per-episode ids are usually absent, and the
        // series id plus the numbering is what actually finds anything. The two are different
        // parameters, and an episode's id sent as its parent's names some other show, or none.
        let parent = series
            .as_ref()
            .and_then(|s| s.imdb_id.clone())
            .filter(|id| !id.is_empty());
        let own = want.imdb_id.clone().filter(|id| !id.is_empty());
        match (parent, own, series.as_ref().and_then(|s| s.tmdb_id)) {
            (Some(imdb), _, _) => base.parent_imdb_id = Some(imdb),
            (None, Some(imdb), _) => base.imdb_id = Some(imdb),
            (None, None, Some(tmdb)) => base.parent_tmdb_id = Some(tmdb),
            (None, None, None) => {
                base.query = Some(
                    series
                        .as_ref()
                        .map(|s| s.title.clone())
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| want.title.clone()),
                )
            }
        }

        let cached = match meta.series_id.as_deref() {
            Some(id) => q::numbering_mode(&self.pool, id)
                .await
                .ok()
                .flatten()
                .and_then(|m| NumberingMode::parse(&m)),
            None => None,
        };

        let plan = crate::wants::plan_episode_search(
            crate::wants::EpisodeNumbering {
                season_number: meta.season_number,
                episode_number: meta.episode_number,
                absolute_episode_number: meta.absolute_episode_number,
            },
            cached,
        );

        match plan {
            EpisodePlan::IdentityOnly => self.client.search(&base).await,
            EpisodePlan::Fixed { season, episode } => {
                let mut params = base;
                params.season_number = Some(season);
                params.episode_number = Some(episode);
                self.client.search(&params).await
            }
            EpisodePlan::Probe { season, absolute } => {
                let mut with_season = base.clone();
                with_season.season_number = Some(season.0);
                with_season.episode_number = Some(season.1);

                let found = self.client.search(&with_season).await?;
                if !found.is_empty() {
                    self.remember(meta, NumberingMode::Season).await;
                    return Ok(found);
                }

                let mut with_absolute = base;
                with_absolute.season_number = Some(absolute.0);
                with_absolute.episode_number = Some(absolute.1);

                let found = self.client.search(&with_absolute).await?;
                if !found.is_empty() {
                    self.remember(meta, NumberingMode::Absolute).await;
                }
                // Nothing either way teaches nothing, so no mode is cached and the next episode
                // of this series probes again.
                Ok(found)
            }
        }
    }

    /// Cache which numbering scheme worked, so only one episode per series pays for two searches.
    async fn remember(&self, meta: &q::MediaMeta, mode: NumberingMode) {
        let Some(series_id) = meta.series_id.as_deref() else {
            return;
        };
        if let Err(err) = q::set_numbering_mode(&self.pool, series_id, Some(mode.as_str())).await {
            warn!(series_id, error = %err, "could not cache the subtitle numbering mode");
        } else {
            info!(
                series_id,
                mode = mode.as_str(),
                "cached the subtitle numbering mode"
            );
        }
    }
}

/// The languages to want, from the environment.
pub fn languages_from_env() -> Vec<String> {
    crate::wants::target_languages(std::env::var("SUBTITLE_LANGUAGES").ok().as_deref())
}

/// Whether downloaded subtitles may be written into the library.
pub fn writes_enabled_from_env() -> bool {
    std::env::var("SUBTITLE_MEDIA_ROOT").is_ok_and(|v| !v.trim().is_empty())
}

/// Whether a language tag would be accepted, for callers validating input before it becomes a row.
pub fn is_valid_language(raw: &str) -> bool {
    normalize_lang(raw).is_some()
}
