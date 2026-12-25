//! Where an episode's opening is, so the player can skip it.
//!
//! Two ways to know. Many files mark it as a chapter. For the rest, the opening is the stretch of
//! sound an episode shares with the ones next to it: each episode's first minutes are turned into
//! a chromaprint fingerprint (ffmpeg makes it) and the longest stretch two of them have in common
//! is a candidate. One pair can agree on something else, a recap or a sting, so an episode is
//! compared with several and the answer most of them give is the one kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use sqlx::{sqlite::SqliteRow, Row, SqlitePool};
use tracing::{debug, info};

/// Only the start of a file is listened to.
const LISTEN_SECONDS: f64 = 600.0;
/// Seconds between two values of a fingerprint: chromaprint steps 1,365 samples at 11,025 Hz.
const STEP: f64 = 1365.0 / 11025.0;
/// Two values are the same sound when at most this many of their 32 bits differ.
const MOST_BITS: u32 = 6;
/// A stretch goes on over a gap this long: dialogue over the music, or a different dub.
const MOST_GAP: usize = (3.5 / STEP) as usize;
/// The share of a stretch that has to be the same sound.
const LEAST_ALIKE: f64 = 0.6;
/// How many values are looked at to say whether a stretch has really started.
const EDGE: usize = 12;
/// What chromaprint gives for silence, which every file has.
const SILENCE: u32 = 627_964_279;
/// An opening is this long, in seconds.
const SHORTEST: f64 = 15.0;
const LONGEST: f64 = 120.0;
/// A chapter longer than an opening ever is runs on into the episode.
const CHAPTER_IS_EXACT: f64 = 92.0;
/// How many episodes one is compared with.
const NEIGHBOURS: usize = 4;
/// Two answers this close, in seconds, are the same answer.
const CLOSE: f64 = 4.0;

/// The start and end of an opening, in seconds.
pub type Span = (f64, f64);

#[derive(Debug, Clone, Deserialize)]
pub struct Chapter {
    start_time: String,
    end_time: String,
    #[serde(default)]
    tags: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct Chapters {
    #[serde(default)]
    chapters: Vec<Chapter>,
}

/// The opening, when a chapter is named as one.
pub fn from_chapters(json: &str) -> Option<Span> {
    let parsed: Chapters = serde_json::from_str(json).ok()?;
    parsed.chapters.iter().find_map(|chapter| {
        let name = chapter
            .tags
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("title"))?
            .1
            .trim()
            .to_lowercase();
        let named = matches!(
            name.as_str(),
            "opening"
                | "intro"
                | "op"
                | "introduction"
                | "opening credits"
                | "opening theme"
                | "opening song"
                | "theme song"
                | "title sequence"
        );
        let start: f64 = chapter.start_time.parse().ok()?;
        let end: f64 = chapter.end_time.parse().ok()?;
        (named && (10.0..=180.0).contains(&(end - start))).then_some((start, end))
    })
}

fn alike(x: u32, y: u32) -> bool {
    (x ^ y).count_ones() <= MOST_BITS && x != SILENCE
}

/// The longest stretch of `a` that is also somewhere in `b`, as a place in `a`.
pub fn shared(a: &[u32], b: &[u32]) -> Option<Span> {
    let (least, most) = ((SHORTEST / STEP) as usize, (LONGEST / STEP) as usize);
    let mut best: Option<(usize, usize, isize)> = None;
    let mut keep = |first: usize, last: usize, alike: usize, shift: isize| {
        let len = last - first + 1;
        if (least..=most).contains(&len)
            && alike as f64 >= len as f64 * LEAST_ALIKE
            && best.is_none_or(|(s, e, _)| len > e - s + 1)
        {
            best = Some((first, last, shift));
        }
    };
    // Every way of laying one over the other.
    for shift in -(b.len() as isize - 1)..a.len() as isize {
        let from = shift.max(0) as usize;
        let to = a.len().min((b.len() as isize + shift).max(0) as usize);
        if to.saturating_sub(from) < least {
            continue;
        }
        let there = (from as isize - shift) as usize;
        let mut run: Option<(usize, usize, usize)> = None;
        for (i, (x, y)) in a[from..to].iter().zip(&b[there..]).enumerate() {
            if !alike(*x, *y) {
                continue;
            }
            let at = from + i;
            run = match run {
                Some((first, last, alike)) if at - last <= MOST_GAP => Some((first, at, alike + 1)),
                old => {
                    if let Some((first, last, alike)) = old {
                        keep(first, last, alike, shift);
                    }
                    Some((at, at, 1))
                }
            };
        }
        if let Some((first, last, alike)) = run {
            keep(first, last, alike, shift);
        }
    }
    let (mut first, mut last, shift) = best?;
    // A value that is alike by chance, just before or after, is not where it starts or ends.
    let solid = |from: usize| {
        let alike = (from..from + EDGE).filter(|i| {
            let there = *i as isize - shift;
            alike(a[*i], b[there as usize])
        });
        alike.count() * 2 > EDGE
    };
    while last - first > EDGE && !solid(first) {
        first += 1;
    }
    while last - first > EDGE && !solid(last + 1 - EDGE) {
        last -= 1;
    }
    (last - first + 1 >= least).then_some((first as f64 * STEP, (last + 1) as f64 * STEP))
}

/// The answer most comparisons gave. `compared` is how many were made: with three or more, one
/// alone is not enough.
pub fn agreed(found: &[Span], compared: usize) -> Option<Span> {
    let same = |a: &Span, b: &Span| (a.0 - b.0).abs() <= CLOSE && (a.1 - b.1).abs() <= CLOSE;
    let votes = |span: &Span| found.iter().filter(|other| same(span, other)).count();
    let best = found.iter().max_by(|a, b| {
        votes(a)
            .cmp(&votes(b))
            .then((a.1 - a.0).total_cmp(&(b.1 - b.0)))
    })?;
    (votes(best) >= if compared >= 3 { 2 } else { 1 }).then_some(*best)
}

/// The places nearest `at` in a season of `len` files, nearest first.
fn nearest(at: usize, len: usize) -> Vec<usize> {
    let mut others: Vec<usize> = (0..len).filter(|i| *i != at).collect();
    others.sort_by_key(|i| i.abs_diff(at));
    others.truncate(NEIGHBOURS);
    others
}

/// Runs ffprobe and ffmpeg on the files.
#[derive(Debug, Clone)]
pub struct Listener {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Listener {
    pub async fn chapters(&self, file: &Path) -> Option<Span> {
        let out = tokio::process::Command::new(&self.ffprobe)
            .args(["-v", "quiet", "-print_format", "json", "-show_chapters"])
            .arg(file)
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        from_chapters(&String::from_utf8_lossy(&out.stdout))
    }

    /// The fingerprint of the first minutes of a file's first audio track; empty when it has none.
    /// At the lowest priority: somebody may be watching.
    pub async fn fingerprint(&self, file: &Path) -> Vec<u32> {
        let out = tokio::process::Command::new("nice")
            .args(["-n", "19"])
            .arg(&self.ffmpeg)
            .args(["-v", "error", "-nostdin", "-threads", "1", "-t"])
            .arg(LISTEN_SECONDS.to_string())
            .arg("-i")
            .arg(file)
            .args([
                "-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "1", "-ar", "11025",
            ])
            .args(["-f", "chromaprint", "-fp_format", "raw", "-"])
            .kill_on_drop(true)
            .output()
            .await;
        match out {
            Ok(out) if out.status.success() => out
                .stdout
                .as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| u32::from_le_bytes(*bytes))
                .collect(),
            Ok(out) => {
                let why = String::from_utf8_lossy(&out.stderr);
                debug!(file = %file.display(), error = %why.trim(), "no fingerprint");
                Vec::new()
            }
            Err(err) => {
                debug!(file = %file.display(), error = %err, "no fingerprint");
                Vec::new()
            }
        }
    }

    /// The opening of the file at `at`: its chapter when that can be all opening, else what is
    /// heard, inside the chapter if there is one.
    pub async fn find(
        &self,
        files: &[PathBuf],
        at: usize,
        heard: &mut HashMap<usize, Arc<Vec<u32>>>,
    ) -> Option<Span> {
        match self.chapters(&files[at]).await {
            Some(span) if span.1 - span.0 <= CHAPTER_IS_EXACT => Some(span),
            chapter => self.hear(files, at, heard, chapter).await,
        }
    }

    /// The opening of the file at `at`, heard by comparing it (or the part of it `within`) with
    /// the ones nearest to it.
    pub async fn hear(
        &self,
        files: &[PathBuf],
        at: usize,
        heard: &mut HashMap<usize, Arc<Vec<u32>>>,
        within: Option<Span>,
    ) -> Option<Span> {
        let own = self.heard(files, at, heard).await;
        let (from, to) = within.map_or((0, own.len()), |(start, end)| {
            let place = |s: f64| ((s / STEP) as usize).min(own.len());
            (place(start), place(end))
        });
        if from >= to {
            return None;
        }
        let before = from as f64 * STEP;
        let (mut found, mut compared) = (Vec::new(), 0);
        for other in nearest(at, files.len()) {
            let theirs = self.heard(files, other, heard).await;
            if theirs.is_empty() {
                continue;
            }
            compared += 1;
            let own = Arc::clone(&own);
            let span = tokio::task::spawn_blocking(move || shared(&own[from..to], &theirs)).await;
            found.extend(
                span.ok()
                    .flatten()
                    .map(|(start, end)| (start + before, end + before)),
            );
        }
        agreed(&found, compared)
    }

    async fn heard(
        &self,
        files: &[PathBuf],
        at: usize,
        heard: &mut HashMap<usize, Arc<Vec<u32>>>,
    ) -> Arc<Vec<u32>> {
        if let Some(known) = heard.get(&at) {
            return Arc::clone(known);
        }
        let new = Arc::new(self.fingerprint(&files[at]).await);
        heard.insert(at, Arc::clone(&new));
        new
    }
}

/// A series and one of its seasons.
type Season = (String, Option<i64>);

struct Episode {
    id: String,
    file: PathBuf,
    size: i64,
    known: bool,
}

/// Look at every episode that has not been looked at, or whose file is another one now. Returns how
/// many openings were found.
pub async fn scan(pool: &SqlitePool, listener: &Listener, now_ms: i64) -> anyhow::Result<u64> {
    sqlx::query("DELETE FROM media_intros WHERE media_id NOT IN (SELECT id FROM media_items)")
        .execute(pool)
        .await?;
    let rows = sqlx::query(
        "SELECT m.id, m.series_id, m.season_number, m.file_path, i.file_path AS seen_path, \
                i.file_size AS seen_size, i.start_ms, i.season_size \
         FROM media_items m LEFT JOIN media_intros i ON i.media_id = m.id \
         WHERE m.type = 'episode' AND m.series_id IS NOT NULL AND m.file_path <> '' \
         ORDER BY m.series_id, m.season_number, m.episode_number, m.file_path",
    )
    .fetch_all(pool)
    .await?;

    let mut seasons: Vec<(Season, Vec<SqliteRow>)> = Vec::new();
    for row in rows {
        let key: Season = (row.try_get("series_id")?, row.try_get("season_number")?);
        match seasons.last_mut() {
            Some((last, episodes)) if *last == key => episodes.push(row),
            _ => seasons.push((key, vec![row])),
        }
    }

    let mut total = 0;
    for (_, rows) in seasons {
        let mut episodes = Vec::new();
        for row in &rows {
            let file: String = row.try_get("file_path")?;
            // Not there now (a drive that is not mounted): leave it for another time.
            let Ok(meta) = tokio::fs::metadata(&file).await else {
                continue;
            };
            let size = meta.len() as i64;
            let same_file = row.try_get::<Option<String>, _>("seen_path")?.as_deref()
                == Some(file.as_str())
                && row.try_get::<Option<i64>, _>("seen_size")? == Some(size);
            let settled = row.try_get::<Option<i64>, _>("start_ms")?.is_some()
                || row.try_get::<Option<i64>, _>("season_size")? == Some(rows.len() as i64);
            episodes.push(Episode {
                id: row.try_get("id")?,
                file: file.into(),
                size,
                known: same_file && settled,
            });
        }
        if episodes.iter().all(|e| e.known) {
            continue;
        }

        let files: Vec<PathBuf> = episodes.iter().map(|e| e.file.clone()).collect();
        let mut heard = HashMap::new();
        for (at, episode) in episodes.iter().enumerate().filter(|(_, e)| !e.known) {
            let span = listener.find(&files, at, &mut heard).await;
            let ms = |s: f64| (s * 1000.0).round() as i64;
            sqlx::query(
                "INSERT OR REPLACE INTO media_intros \
                 (media_id, file_path, file_size, start_ms, end_ms, season_size, checked_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&episode.id)
            .bind(episode.file.to_string_lossy().as_ref())
            .bind(episode.size)
            .bind(span.map(|s| ms(s.0)))
            .bind(span.map(|s| ms(s.1)))
            .bind(rows.len() as i64)
            .bind(now_ms)
            .execute(pool)
            .await?;
            total += u64::from(span.is_some());
        }
    }
    if total > 0 {
        info!(found = total, "openings found");
    }
    Ok(total)
}

/// Where the opening of this file is, in seconds. `None` when it is not known, which includes a
/// database without the table.
pub async fn known(pool: &SqlitePool, media_id: &str, file: &str, size: u64) -> Option<Span> {
    let row = sqlx::query(
        "SELECT start_ms, end_ms FROM media_intros \
         WHERE media_id = ? AND file_path = ? AND file_size = ? AND start_ms IS NOT NULL",
    )
    .bind(media_id)
    .bind(file)
    .bind(size as i64)
    .fetch_optional(pool)
    .await
    .ok()??;
    let seconds = |column| {
        row.try_get::<i64, _>(column)
            .ok()
            .map(|ms| ms as f64 / 1000.0)
    };
    Some((seconds("start_ms")?, seconds("end_ms")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values that are nothing like each other, the same every time for one seed.
    fn noise(seed: u32, seconds: f64) -> Vec<u32> {
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        (0..(seconds / STEP) as usize)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x
            })
            .collect()
    }

    fn near(span: Option<Span>, start: f64, end: f64) {
        let span = span.expect("a span");
        assert!(
            (span.0 - start).abs() < 1.0,
            "{span:?} is not {start}-{end}"
        );
        assert!((span.1 - end).abs() < 1.0, "{span:?} is not {start}-{end}");
    }

    #[test]
    fn a_chapter_named_as_the_opening_is_the_opening() {
        let json = r#"{"chapters":[
          {"start_time":"0.000000","end_time":"60.5","tags":{"title":"Prologue"}},
          {"start_time":"60.5","end_time":"150.5","tags":{"title":"Opening"}},
          {"start_time":"150.5","end_time":"700.0","tags":{"title":"Part A"}}]}"#;
        assert_eq!(from_chapters(json), Some((60.5, 150.5)));
        let numbered =
            r#"{"chapters":[{"start_time":"0","end_time":"90","tags":{"title":"Chapter 1"}}]}"#;
        assert_eq!(from_chapters(numbered), None);
        // Far too long to be one.
        let long = r#"{"chapters":[{"start_time":"0","end_time":"900","tags":{"title":"Intro"}}]}"#;
        assert_eq!(from_chapters(long), None);
        assert_eq!(from_chapters("{}"), None);
    }

    #[test]
    fn the_shared_stretch_is_found_wherever_it_is() {
        let theme = noise(1, 90.0);
        let a = [noise(2, 40.0), theme.clone(), noise(3, 200.0)].concat();
        let mut b = [noise(4, 125.0), theme, noise(5, 150.0)].concat();
        near(shared(&a, &b), 40.0, 130.0);
        near(shared(&b, &a), 125.0, 215.0);
        // Two seconds of talking over it do not cut it in half.
        let at = (170.0 / STEP) as usize;
        b[at..at + 16].copy_from_slice(&noise(6, 2.0)[..16]);
        near(shared(&a, &b), 40.0, 130.0);
    }

    #[test]
    fn silence_and_short_stings_are_not_an_opening() {
        let a = [noise(1, 30.0), vec![SILENCE; 400], noise(2, 60.0)].concat();
        let b = [noise(3, 50.0), vec![SILENCE; 400], noise(4, 60.0)].concat();
        assert_eq!(shared(&a, &b), None);
        let sting = noise(9, 8.0);
        let a = [noise(1, 30.0), sting.clone(), noise(2, 60.0)].concat();
        let b = [noise(3, 50.0), sting, noise(4, 60.0)].concat();
        assert_eq!(shared(&a, &b), None);
        assert_eq!(shared(&[], &b), None);
    }

    #[test]
    fn the_answer_most_give_wins() {
        let found = [(0.0, 118.0), (60.0, 150.0), (61.0, 149.0)];
        assert_eq!(agreed(&found, 4), Some((60.0, 150.0)));
        assert_eq!(agreed(&found[..1], 4), None);
        assert_eq!(agreed(&found[..1], 1), Some((0.0, 118.0)));
        assert_eq!(agreed(&[], 0), None);
    }

    #[test]
    fn the_nearest_are_the_ones_on_both_sides() {
        let mut middle = nearest(5, 10);
        middle.sort_unstable();
        assert_eq!(middle, [3, 4, 6, 7]);
        assert_eq!(nearest(0, 3), [1, 2]);
        assert!(nearest(0, 1).is_empty());
    }
}
