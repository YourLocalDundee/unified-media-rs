//! One release per item, decided before anything is placed.
//!
//! Ported from `app/src/lib/automation/dedupe.ts`, which exists because of a real incident: one
//! request produced two completed downloads of the same film, and since the importer places the
//! latest grab, the release the user had not chosen is the one that landed. This runs at the top of
//! the import job, so an item with more than one finished download keeps exactly one and the rest go
//! with their data.
//!
//! **Ranking, in order.** An explicit user pick wins outright. Then the profile's conditions, then
//! whichever set language and audio preferences a release satisfies, then how much of the item's
//! title and year the release name carries, then custom-format score, then seeders, and finally the
//! earliest grab so the same input always resolves the same way. A profile with no conditions —
//! "Any", which is what was in play during the incident — scores every candidate zero at the second
//! key and falls through to the later ones rather than treating the two as equal.
//!
//! **Two rules that cannot be relaxed.** A torrent whose data already sits inside a media root is
//! never a candidate: the importer's primary path moves the torrent into the library, so the
//! torrent's data *is* the library file once placed, and deleting it with data would take the
//! library copy. And an item with a pending upgrade is skipped entirely, because two releases in
//! flight is exactly what an upgrade is.
//!
//! Losers are not blocklisted. They are healthy releases that lost a ranking, and blocklisting them
//! would gate them out of a future upgrade scan.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use tracing::{info, warn};
use um_clients::download::DetailedTorrent;
use um_db::{queries, writes, SqlitePool};
use um_rank::{
    parse_audio_mode, parse_language, parse_release_name, score_release_soft, score_with_profile,
    AudioMode, QualityCondition,
};

use crate::client::TorrentPurger;
use crate::import::is_complete;
use um_grab::context::ProfileContext;
use um_jobs::sanitize;
use um_storage::MediaRoots;

/// One finished download competing to be the release that gets placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub info_hash: String,
    pub release_title: String,
    pub seeders: i64,
    /// Unix milliseconds.
    pub grabbed_at: i64,
    /// What the item's profile scores this release, size included so `size` formats can match.
    pub format_score: i64,
}

/// What the ranking judges a candidate against.
pub struct Context<'a> {
    pub title: &'a str,
    pub year: Option<i64>,
    /// The profile's parsed conditions. Empty for an "Any" profile, which then falls through.
    pub conditions: &'a [QualityCondition],
    /// ISO 639-1 code, or `any`.
    pub language: &'a str,
    /// `any`, `dub` or `sub`.
    pub audio_mode: &'a str,
    /// The hash of the release the user picked, when this item came from such a request.
    pub picked_hash: Option<&'a str>,
    /// That pick's release title — the only shared identity when the pick carried no hash.
    pub picked_title: Option<&'a str>,
}

/// Lowercase, punctuation to spaces, runs collapsed. Shared by the pick match and name proximity.
fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '.' | '_' | '-' | '[' | ']' | '(' | ')' => out.push(' '),
            c if c.is_ascii_alphanumeric() => out.extend(c.to_lowercase()),
            c if c.is_ascii_whitespace() => out.push(' '),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_user_pick(candidate: &Candidate, context: &Context<'_>) -> bool {
    if let Some(picked) = context.picked_hash.filter(|hash| !hash.is_empty()) {
        if !candidate.info_hash.is_empty() && picked.eq_ignore_ascii_case(&candidate.info_hash) {
            return true;
        }
    }
    // A magnet add can reach grab_history without ever surfacing a hash, and then the title the
    // user picked is the only identity both sides share.
    context
        .picked_title
        .filter(|title| !title.is_empty())
        .is_some_and(|title| normalise(title) == normalise(&candidate.release_title))
}

/// How much of the item's title and year the release name carries, from 0 to 1.
///
/// Tokens shorter than two characters are noise. An item with no usable title scores every
/// candidate 0, which makes this key non-discriminating rather than arbitrary.
pub fn name_proximity(release_title: &str, title: &str, year: Option<i64>) -> f64 {
    let subject = match year {
        Some(year) => format!("{title} {year}"),
        None => title.to_string(),
    };
    let normalised = normalise(&subject);
    let tokens: Vec<&str> = normalised
        .split(' ')
        .filter(|token| token.len() >= 2)
        .collect();
    if tokens.is_empty() {
        return 0.0;
    }
    let haystack = normalise(release_title);
    let hits = tokens
        .iter()
        .filter(|token| haystack.contains(**token))
        .count();
    hits as f64 / tokens.len() as f64
}

/// How many of the *set* preferences a release satisfies. `any` counts for nobody, so it ties out.
fn preference_matches(candidate: &Candidate, context: &Context<'_>) -> i64 {
    let mut matched = 0;
    if context.language != "any"
        && parse_language(&candidate.release_title) == Some(context.language)
    {
        matched += 1;
    }
    if context.audio_mode != "any" {
        let wanted = match context.audio_mode {
            "dub" => Some(AudioMode::Dub),
            "sub" => Some(AudioMode::Sub),
            _ => None,
        };
        // Untagged is not a mismatch — plenty of legitimate dubs ship with no tag — but it is not a
        // match either, which mirrors how the grabber treats the same preference.
        if wanted.is_some() && parse_audio_mode(&candidate.release_title) == wanted {
            matched += 1;
        }
    }
    matched
}

/// The ranking keys, most significant first. Higher wins on the first key that differs.
fn rank_keys(candidate: &Candidate, context: &Context<'_>) -> [f64; 6] {
    let meta = parse_release_name(&candidate.release_title);
    // An empty condition list scores 0 for everyone: the deliberate fall-through for "Any".
    let condition_score = if context.conditions.is_empty() {
        0
    } else {
        score_release_soft(&meta, context.conditions)
    };
    [
        if is_user_pick(candidate, context) {
            1.0
        } else {
            0.0
        },
        condition_score as f64,
        preference_matches(candidate, context) as f64,
        name_proximity(&candidate.release_title, context.title, context.year),
        candidate.format_score as f64,
        candidate.seeders as f64,
    ]
}

/// The one release to keep. Pure.
///
/// Ties fall through to the earliest grab and then to the hash, so the same input always resolves
/// the same way — a guard that picked differently on a retry would be worse than none.
pub fn pick_winner<'a>(
    candidates: &'a [Candidate],
    context: &Context<'_>,
) -> Option<&'a Candidate> {
    candidates.iter().reduce(|best, candidate| {
        let (best_keys, keys) = (rank_keys(best, context), rank_keys(candidate, context));
        for (a, b) in best_keys.iter().zip(keys.iter()) {
            if a != b {
                return if b > a { candidate } else { best };
            }
        }
        if candidate.grabbed_at != best.grabbed_at {
            return if candidate.grabbed_at < best.grabbed_at {
                candidate
            } else {
                best
            };
        }
        if candidate.info_hash < best.info_hash {
            candidate
        } else {
            best
        }
    })
}

/// Whether a torrent's data already sits inside a configured library root.
pub fn is_in_library(torrent: &DetailedTorrent, roots: &MediaRoots) -> bool {
    [torrent.content_path.as_str(), torrent.save_path.as_str()]
        .into_iter()
        .filter(|path| !path.is_empty())
        .any(|path| roots.contains(Path::new(path)))
}

/// Resolve every item holding more than one finished download, returning how many were resolved.
///
/// Without configured media roots there is no way to tell a download apart from a library copy, and
/// the rule above depends entirely on that comparison. The importer cannot place anything in that
/// state either, so resolving nothing costs nothing.
pub async fn resolve(
    pool: &SqlitePool,
    client: &dyn TorrentPurger,
    roots: &MediaRoots,
    now_ms: i64,
) -> anyhow::Result<u64> {
    if roots.is_empty() {
        return Ok(0);
    }

    let mut by_item: HashMap<i64, Vec<um_models::GrabHistory>> = HashMap::new();
    for row in queries::grab_history::live_for_grabbed_items(pool).await? {
        by_item.entry(row.item_id).or_default().push(row);
    }

    // Only items with more than one distinct release recorded, and no upgrade in flight — two
    // releases in flight is what an upgrade is, and the completion pass owns removing the old one.
    let mut contested: Vec<(i64, Vec<um_models::GrabHistory>)> = Vec::new();
    for (item_id, rows) in by_item {
        let distinct: HashSet<String> = rows
            .iter()
            .map(|row| row.info_hash.to_lowercase())
            .collect();
        if distinct.len() < 2 {
            continue;
        }
        if queries::pending_upgrades::is_in_flight(pool, item_id).await? {
            continue;
        }
        contested.push((item_id, rows));
    }
    if contested.is_empty() {
        return Ok(0);
    }

    let torrents = match client.list_torrents().await {
        Ok(torrents) => torrents,
        Err(err) => {
            // The importer's own call is about to fail the same way, so nothing is placed either.
            warn!(error = %err, "download client unavailable; resolving no duplicates this tick");
            return Ok(0);
        }
    };
    let by_hash: HashMap<String, &DetailedTorrent> = torrents
        .iter()
        .map(|torrent| (torrent.hash.to_lowercase(), torrent))
        .collect();

    // Deterministic order, so a log read after the fact matches what happened.
    contested.sort_by_key(|(item_id, _)| *item_id);
    let mut resolved = 0;
    for (item_id, rows) in contested {
        match resolve_one(pool, client, roots, item_id, &rows, &by_hash, now_ms).await {
            Ok(true) => resolved += 1,
            Ok(false) => {}
            Err(err) => warn!(item_id, error = %err, "could not resolve this item's duplicates"),
        }
    }
    Ok(resolved)
}

#[allow(clippy::too_many_arguments)]
async fn resolve_one(
    pool: &SqlitePool,
    client: &dyn TorrentPurger,
    roots: &MediaRoots,
    item_id: i64,
    rows: &[um_models::GrabHistory],
    by_hash: &HashMap<String, &DetailedTorrent>,
    now_ms: i64,
) -> anyhow::Result<bool> {
    let Some(item) = queries::monitored_items::by_id(pool, item_id).await? else {
        return Ok(false);
    };
    let profile = ProfileContext::load(pool, item.quality_profile_id).await?;

    // One row per hash — the earliest grab of it — keeping only finished downloads that are still
    // in the download tree.
    let mut earliest: HashMap<String, &um_models::GrabHistory> = HashMap::new();
    for row in rows {
        let key = row.info_hash.to_lowercase();
        let Some(torrent) = by_hash.get(&key) else {
            // Departed from the client: nothing to keep and nothing to delete.
            continue;
        };
        if !is_complete(&torrent.state, torrent.progress) {
            continue;
        }
        if is_in_library(torrent, roots) {
            // Already placed. Deleting its data would take the library copy with it.
            continue;
        }
        earliest
            .entry(key)
            .and_modify(|existing| {
                if row.grabbed_at < existing.grabbed_at {
                    *existing = row;
                }
            })
            .or_insert(row);
    }
    // Only one release finished, which is the normal case.
    if earliest.len() < 2 {
        return Ok(false);
    }

    // Season one and season two of a show are not two copies of one thing.
    let covered: HashSet<Vec<String>> = earliest
        .values()
        .map(|row| crate::import::episode_marks(&row.release_title))
        .collect();
    if item.r#type != "movie" && covered.len() > 1 {
        return Ok(false);
    }

    let (picked_hash, picked_title) = user_pick(pool, &item).await?;
    let conditions = um_rank::grabber::parse_conditions(&profile.conditions);
    let tiers = um_grab::context::tier_table(pool).await?;

    let mut candidates: Vec<Candidate> = earliest
        .values()
        .map(|row| {
            let torrent = by_hash[&row.info_hash.to_lowercase()];
            Candidate {
                info_hash: row.info_hash.clone(),
                release_title: row.release_title.clone(),
                // The swarm's seed count where the client reports one, and the connected peers
                // otherwise.
                seeders: if torrent.num_complete > 0 {
                    torrent.num_complete
                } else {
                    torrent.num_seeds
                },
                grabbed_at: row.grabbed_at,
                format_score: score_with_profile(
                    &row.release_title,
                    &profile.formats,
                    &tiers,
                    Some(torrent.size.max(0) as u64),
                )
                .total_score,
            }
        })
        .collect();
    candidates.sort_by(|a, b| a.info_hash.cmp(&b.info_hash));

    let context = Context {
        title: &item.title,
        year: item.year,
        conditions: &conditions,
        language: &item.language,
        audio_mode: &item.audio_mode,
        picked_hash: picked_hash.as_deref(),
        picked_title: picked_title.as_deref(),
    };
    let Some(winner) = pick_winner(&candidates, &context) else {
        return Ok(false);
    };
    let winner_hash = winner.info_hash.clone();

    for loser in candidates.iter().filter(|c| c.info_hash != winner_hash) {
        // Supersede first: the importer then has one unambiguous winner even if the delete fails.
        writes::grab_history::supersede(pool, item_id, &loser.info_hash, now_ms).await?;
        if queries::grab_history::held_by_another(pool, item_id, &loser.info_hash).await? {
            info!(item_id, hash = %loser.info_hash, "kept a duplicate another item is waiting for");
            continue;
        }
        if let Err(err) = client.delete_torrent_and_files(&loser.info_hash).await {
            warn!(
                item_id,
                hash = %loser.info_hash,
                release = %sanitize(&loser.release_title),
                error = %err,
                "could not delete the duplicate; it is no longer tracked and needs removing by hand"
            );
        }
    }

    info!(
        item_id,
        title = %sanitize(&item.title),
        finished = candidates.len(),
        kept = %sanitize(&winner.release_title),
        "resolved duplicate downloads"
    );
    Ok(true)
}

/// The release a user picked for this title, as `(hash, title)`.
async fn user_pick(
    pool: &SqlitePool,
    item: &um_models::MonitoredItem,
) -> anyhow::Result<(Option<String>, Option<String>)> {
    let Some(tmdb_id) = item.tmdb_id else {
        return Ok((None, None));
    };
    let Some(raw) = queries::media_requests::preferred_release(pool, tmdb_id, &item.r#type).await?
    else {
        return Ok((None, None));
    };
    // A malformed column ranks without a pick rather than failing: the other keys still decide.
    let Ok(picked) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok((None, None));
    };
    let field = |key: &str| {
        picked
            .get(key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Ok((field("infoHash"), field("releaseTitle")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(hash: &str, title: &str) -> Candidate {
        Candidate {
            info_hash: hash.to_string(),
            release_title: title.to_string(),
            seeders: 10,
            grabbed_at: 1_000,
            format_score: 0,
        }
    }

    fn context<'a>(conditions: &'a [QualityCondition]) -> Context<'a> {
        Context {
            title: "Arrival",
            year: Some(2016),
            conditions,
            language: "any",
            audio_mode: "any",
            picked_hash: None,
            picked_title: None,
        }
    }

    #[test]
    fn a_user_pick_wins_outright() {
        let candidates = [
            candidate("aa", "Arrival.2016.2160p.BluRay.x265"),
            candidate("bb", "Arrival.2016.1080p.WEB-DL.x264"),
        ];
        let mut context = context(&[]);
        context.picked_hash = Some("BB");

        // A worse release, chosen by a person, beats a better one chosen by nobody.
        assert_eq!(pick_winner(&candidates, &context).unwrap().info_hash, "bb");
    }

    #[test]
    fn a_pick_that_carried_no_hash_is_matched_on_its_title() {
        let candidates = [
            candidate("aa", "Arrival.2016.2160p.BluRay.x265"),
            candidate("bb", "Arrival 2016 1080p WEB-DL x264"),
        ];
        let mut context = context(&[]);
        context.picked_title = Some("Arrival.2016.1080p.WEB-DL.x264");

        assert_eq!(pick_winner(&candidates, &context).unwrap().info_hash, "bb");
    }

    #[test]
    fn with_no_conditions_the_later_keys_decide() {
        // The "Any" profile that made the original duplicate invisible: both score 0 on conditions,
        // and the ranking has to fall through rather than call them equal.
        let mut better = candidate("aa", "Arrival.2016.1080p.BluRay.x264");
        better.format_score = 50;
        let candidates = [candidate("bb", "Arrival.2016.1080p.WEB-DL.x264"), better];

        assert_eq!(
            pick_winner(&candidates, &context(&[])).unwrap().info_hash,
            "aa"
        );
    }

    #[test]
    fn seeders_break_a_tie_that_nothing_else_does() {
        let mut healthier = candidate("aa", "Arrival.2016.1080p.BluRay.x264");
        healthier.seeders = 200;
        let candidates = [candidate("bb", "Arrival.2016.1080p.BluRay.x264"), healthier];

        assert_eq!(
            pick_winner(&candidates, &context(&[])).unwrap().info_hash,
            "aa"
        );
    }

    #[test]
    fn a_complete_tie_resolves_to_the_earliest_grab_every_time() {
        let mut later = candidate("aa", "Arrival.2016.1080p.BluRay.x264");
        later.grabbed_at = 2_000;
        let earlier = candidate("bb", "Arrival.2016.1080p.BluRay.x264");
        let candidates = [later, earlier];

        // Deterministic: a guard that picked differently on a retry would be worse than none.
        assert_eq!(
            pick_winner(&candidates, &context(&[])).unwrap().info_hash,
            "bb"
        );
    }

    #[test]
    fn name_proximity_prefers_the_release_that_is_actually_this_film() {
        let candidates = [
            candidate("aa", "Some.Other.Film.2019.1080p.BluRay"),
            candidate("bb", "Arrival.2016.1080p.BluRay.x264"),
        ];
        assert_eq!(
            pick_winner(&candidates, &context(&[])).unwrap().info_hash,
            "bb"
        );
    }

    #[test]
    fn proximity_counts_the_tokens_that_are_there() {
        assert_eq!(
            name_proximity("Arrival.2016.1080p.BluRay", "Arrival", Some(2016)),
            1.0
        );
        assert_eq!(
            name_proximity("Arrival.2020.1080p.BluRay", "Arrival", Some(2016)),
            0.5
        );
        assert_eq!(name_proximity("Something.Else", "Arrival", Some(2016)), 0.0);
        // No usable title scores everything the same rather than arbitrarily.
        assert_eq!(name_proximity("Arrival.2016", "", None), 0.0);
    }

    #[test]
    fn a_set_language_preference_outranks_a_format_score() {
        let mut scored = candidate("aa", "Arrival.2016.1080p.BluRay.x264");
        scored.format_score = 500;
        let candidates = [scored, candidate("bb", "Arrival.2016.1080p.BluRay.FRENCH")];
        let mut context = context(&[]);
        context.language = "fr";

        assert_eq!(pick_winner(&candidates, &context).unwrap().info_hash, "bb");
    }

    #[test]
    fn an_empty_field_is_not_a_pick() {
        let candidates = [candidate("aa", "Arrival.2016.2160p.BluRay.x265")];
        let mut context = context(&[]);
        context.picked_hash = Some("");
        context.picked_title = Some("");
        assert!(!is_user_pick(&candidates[0], &context));
    }

    #[test]
    fn nothing_to_choose_between_is_no_winner() {
        assert!(pick_winner(&[], &context(&[])).is_none());
    }
}
