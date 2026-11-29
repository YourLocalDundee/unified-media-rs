//! Which search a monitored item gets, and how a pack pool is scored.
//!
//! Ported from `searchCandidatesForItem`, `findSeasonPackCandidates`, `findArcPackCandidates` and
//! `scorePackPool` in `app/src/lib/automation/grabber.ts`.
//!
//! ### Three search shapes, not one
//!
//! A TV item does not always get the same search. The reference dispatches on the item's scope and
//! the three paths differ in what they ask the indexers *and* in how they narrow the answer:
//!
//! * **Arc pack** — a `scope_label` with `scope_episodes`. Two queries (the episode range, then the
//!   start episode), unioned and de-duplicated, then narrowed to releases naming an overlapping
//!   numeric range, falling back to ones naming any of the arc's episode numbers.
//! * **Season pack** — `scope_type: "seasons"` naming exactly one season. One query, then narrowed
//!   to releases that name the season and are *not* a single episode.
//! * **Everything else** — one scope-derived query through [`crate::decide::decide`], which
//!   applies the scope filter, the blocklist, the delay gate and the indexer cap.
//!
//! The narrowing lives in `um-rank` beside `filter_by_scope`, because it is release-name matching
//! and carries the same JavaScript-regex parity constraints. This module is the dispatch and the
//! I/O around it.
//!
//! ### The pack paths gate less, and that is the reference's shape
//!
//! `score_pack_pool` runs the hard gates and scores, and that is all. No scope filter — the pool
//! was already narrowed by title. No blocklist, no delay gate, no per-indexer daily cap: the
//! reference's `scorePackPool` takes none of those inputs. So a pack candidate can be offered that
//! the general path would have held back, and the caller's own gate check is what decides whether
//! it may be committed. Reproduced rather than tightened — the confirmation flow reads
//! `gates` per candidate and asks for an explicit override, which is where that decision belongs.

use crate::search::keep_named;
use serde_json::Value;
use um_clients::indexer::{IndexerService, SearchParams, SearchResult};
use um_db::SqlitePool;
use um_jobs::sanitize;
use um_rank::{
    arc_pack_dedupe_key, arc_pack_queries, auto_pick_score, detect_suspicious_upscale,
    evaluate_gates, filter_arc_packs, filter_season_packs, find_best_release,
    grabber::parse_conditions, grabber::ProfileScoring, parse_release_name, season_pack_query,
    Candidate, MediaType, TierTable,
};

use crate::context::{gate_config, ProfileContext};
use crate::decide::{Decision, ScoredCandidate};
use crate::search::SearchedCandidates;

/// The category every TV search uses.
const TV_CATS: &str = "5000";

/// The search shape an item's scope calls for.
///
/// Worked out from the row alone, so the choice is testable without an indexer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchShape {
    /// Absolute-numbered arc pack, for the arc's episode numbers.
    ArcPack(Vec<i64>),
    /// One season's pack.
    SeasonPack(i64),
    /// The scope-derived query and the general decision chain.
    General,
}

/// Which shape this item gets.
///
/// The order of the checks is the reference's and matters: an item carrying both a `scope_label`
/// with episodes *and* a season scope takes the arc path.
///
/// A malformed scope column falls through to the next shape rather than failing, matching the
/// reference's `try { JSON.parse } catch { /* fall through */ }`.
pub fn search_shape(
    media_type: &str,
    scope_label: Option<&str>,
    scope_type: Option<&str>,
    scope_seasons: Option<&str>,
    scope_episodes: Option<&str>,
) -> SearchShape {
    if media_type != "tv" {
        return SearchShape::General;
    }

    // An arc needs a label as well as episodes: the label is what says these episodes are a named
    // run rather than an arbitrary selection.
    if scope_label.is_some_and(|label| !label.is_empty()) {
        if let Some(raw) = scope_episodes {
            let episodes = parse_episode_numbers(raw);
            if !episodes.is_empty() {
                return SearchShape::ArcPack(episodes);
            }
        }
    }

    // Exactly one season. Two or more is a general search, because one query cannot name both and
    // the reference does not try.
    if scope_type == Some("seasons") {
        if let Some(raw) = scope_seasons {
            if let Ok(Value::Array(seasons)) = serde_json::from_str::<Value>(raw) {
                if seasons.len() == 1 {
                    if let Some(season) = seasons[0].as_i64() {
                        return SearchShape::SeasonPack(season);
                    }
                }
            }
        }
    }

    SearchShape::General
}

/// The absolute episode numbers in a `scope_episodes` column.
///
/// `[{ "s": 13, "e": 422 }, …]` — only `e` matters to a pack search, and a malformed entry is
/// skipped rather than failing the parse.
fn parse_episode_numbers(raw: &str) -> Vec<i64> {
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| entry.get("e").and_then(Value::as_i64))
        .filter(|episode| *episode > 0)
        .collect()
}

/// Search for an item and score what comes back, by whichever shape its scope calls for.
///
/// The read-only half of a grab: nothing is claimed, recorded or committed here. Both the grab job
/// and the confirmation routes call this, which is the point — the ranking a user is shown in the
/// modal is the ranking the job would act on.
#[allow(clippy::too_many_arguments)]
pub async fn search_candidates_for_item(
    pool: &SqlitePool,
    indexer: &IndexerService,
    item: &um_models::MonitoredItem,
    tiers: &TierTable,
    blocked: &std::collections::HashSet<String>,
    capped: &std::collections::HashSet<String>,
    now_ms: i64,
) -> anyhow::Result<SearchedCandidates> {
    let shape = search_shape(
        &item.r#type,
        item.scope_label.as_deref(),
        item.scope_type.as_deref(),
        item.scope_seasons.as_deref(),
        item.scope_episodes.as_deref(),
    );

    match shape {
        SearchShape::ArcPack(episodes) => {
            let results = keep_named(
                arc_pack_search(indexer, &item.title, &episodes).await,
                &item.title,
                item.alternative_titles.as_deref(),
            );
            let titles: Vec<&str> = results.iter().map(|r| r.title.as_str()).collect();
            let kept = filter_arc_packs(&titles, &episodes);
            let decision = score_pack_pool(pool, item, &results, &kept, tiers).await?;
            Ok(SearchedCandidates { results, decision })
        }
        SearchShape::SeasonPack(season) => {
            let query = season_pack_query(&item.title, season);
            let results = keep_named(
                search_once(indexer, &query, TV_CATS).await,
                &item.title,
                item.alternative_titles.as_deref(),
            );
            let titles: Vec<&str> = results.iter().map(|r| r.title.as_str()).collect();
            let kept = filter_season_packs(&titles, season);
            let decision = score_pack_pool(pool, item, &results, &kept, tiers).await?;
            Ok(SearchedCandidates { results, decision })
        }
        SearchShape::General => {
            crate::search::general_search_and_score(
                pool, indexer, item, tiers, blocked, capped, now_ms,
            )
            .await
        }
    }
}

/// One indexer search, treating a failure as no results.
///
/// A pack search that cannot reach the indexers is an empty pool, which the caller reports as
/// "nothing found" — the same answer it gives when the indexers simply had nothing.
async fn search_once(indexer: &IndexerService, query: &str, cats: &str) -> Vec<SearchResult> {
    match indexer
        .search(&SearchParams {
            q: Some(query.to_string()),
            cats: Some(cats.to_string()),
            ..SearchParams::default()
        })
        .await
    {
        Ok(results) => results,
        Err(err) => {
            tracing::warn!(query = %sanitize(query), error = %err, "pack search failed");
            Vec::new()
        }
    }
}

/// The arc's two queries, unioned and de-duplicated in order.
///
/// The range query runs first and its results keep their place, so a release found by both queries
/// is ranked from the range search — which is the order the reference builds the union in.
async fn arc_pack_search(
    indexer: &IndexerService,
    title: &str,
    episodes: &[i64],
) -> Vec<SearchResult> {
    let mut seen = std::collections::HashSet::new();
    let mut union: Vec<SearchResult> = Vec::new();
    for query in arc_pack_queries(title, episodes) {
        for result in search_once(indexer, &query, TV_CATS).await {
            let key = arc_pack_dedupe_key(&result.info_hash, &result.title).to_string();
            if seen.insert(key) {
                union.push(result);
            }
        }
    }
    union
}

/// Score an already-narrowed pack pool: hard gates and rank, nothing else.
///
/// `kept` indexes into `results`; everything outside it was filtered out by title and is not
/// reported, matching the reference, which scores only the narrowed pool.
///
/// See the module note for why the blocklist, the delay gate and the indexer cap are absent.
async fn score_pack_pool(
    pool: &SqlitePool,
    item: &um_models::MonitoredItem,
    results: &[SearchResult],
    kept: &[usize],
    tiers: &TierTable,
) -> anyhow::Result<Decision> {
    if kept.is_empty() {
        return Ok(Decision {
            scored: Vec::new(),
            best: None,
            skip_reason: Some(crate::decide::SkipReason::NoResults),
        });
    }

    let profile = ProfileContext::load(pool, item.quality_profile_id).await?;
    // A pack is always TV; the movie paths never reach here.
    let gates = gate_config(pool, MediaType::Tv).await?;
    let conditions = parse_conditions(&profile.conditions);
    let scoring = ProfileScoring {
        formats: &profile.formats,
        tiers,
    };

    let candidates: Vec<Candidate<'_>> = kept
        .iter()
        .map(|&index| {
            let result = &results[index];
            Candidate {
                title: &result.title,
                info_hash: &result.info_hash,
                size: result.size,
                seeders: result.seeders,
            }
        })
        .collect();

    // No blocklist here: `scorePackPool` takes none, so a blocked hash is still offered and the
    // caller's gate check is what stops it being committed.
    let empty = std::collections::HashSet::new();
    let mut scored: Vec<ScoredCandidate> = candidates
        .iter()
        .zip(kept.iter().copied())
        .map(|(candidate, index)| {
            let meta = parse_release_name(candidate.title);
            ScoredCandidate {
                index,
                score: auto_pick_score(
                    candidate,
                    &conditions,
                    scoring,
                    &profile.language,
                    &profile.audio_mode,
                    Some(MediaType::Tv),
                ),
                selected: false,
                gates: evaluate_gates(candidate, gates, &empty),
                upscale_warning: detect_suspicious_upscale(
                    meta.resolution.as_deref(),
                    MediaType::Tv,
                    candidate.size as f64,
                    candidate.title,
                )
                .reason
                .map(str::to_string),
            }
        })
        .collect();

    let best_local = find_best_release(
        &candidates,
        &conditions,
        scoring,
        &profile.language,
        None,
        &profile.audio_mode,
        Some(MediaType::Tv),
    );
    let best = best_local.map(|local| kept[local]);
    if let Some(winner) = best {
        if let Some(entry) = scored.iter_mut().find(|c| c.index == winner) {
            entry.selected = true;
        }
    }

    let skip_reason = if best.is_none() {
        Some(crate::decide::SkipReason::Gated)
    } else {
        None
    };

    Ok(Decision {
        scored,
        best,
        skip_reason,
    })
}

/// The packs worth grabbing to cover a run of episodes, and which episodes they cover.
///
/// Ported from `findCoveringPacks`. The search is the arc search — the same two queries and the
/// same de-duplication — but what happens to the results is different, and the difference matters:
///
/// * **Hard gates are applied first.** A covering pack is committed without anyone confirming it,
///   so a sample, an oversized release, a dead one or a blocklisted hash must never be chosen.
///   That is the opposite of `score_pack_pool`, which keeps gated candidates so the
///   confirmation modal can offer them behind an override.
/// * **The pool is not narrowed by title.** `select_covering_packs` reads the range out of each
///   title itself, so pre-filtering would only hide packs from it.
///
/// Returns the chosen packs and the episode numbers they cover between them; the caller fans out
/// per-episode singles for whatever is left.
#[allow(clippy::too_many_arguments)]
pub async fn find_covering_packs(
    pool: &SqlitePool,
    indexer: &IndexerService,
    title: &str,
    episodes: &[i64],
    quality_profile_id: i64,
    language: &str,
    audio_mode: &str,
    tiers: &TierTable,
) -> anyhow::Result<(Vec<um_rank::ChosenPack<SearchResult>>, Vec<i64>)> {
    let mut wanted: Vec<i64> = episodes.iter().copied().filter(|n| *n > 0).collect();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let results = keep_named(arc_pack_search(indexer, title, &wanted).await, title, None);
    if results.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let profile = ProfileContext::load(pool, quality_profile_id).await?;
    let gates = gate_config(pool, MediaType::Tv).await?;
    let conditions = parse_conditions(&profile.conditions);
    let scoring = ProfileScoring {
        formats: &profile.formats,
        tiers,
    };
    // The blocklist is consulted here, unlike the preview path: nothing confirms these.
    let blocked = crate::context::blocklist(pool).await?;

    let candidates: Vec<um_rank::PackCandidate<'_, SearchResult>> = results
        .iter()
        .filter_map(|result| {
            let candidate = Candidate {
                title: &result.title,
                info_hash: &result.info_hash,
                size: result.size,
                seeders: result.seeders,
            };
            if !evaluate_gates(&candidate, gates, &blocked).is_empty() {
                return None;
            }
            Some(um_rank::PackCandidate {
                title: &result.title,
                seeders: result.seeders,
                score: auto_pick_score(
                    &candidate,
                    &conditions,
                    scoring,
                    language,
                    audio_mode,
                    Some(MediaType::Tv),
                ),
                release: result.clone(),
            })
        })
        .collect();

    Ok(um_rank::select_covering_packs(&wanted, candidates))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_movie_always_takes_the_general_path() {
        assert_eq!(
            search_shape("movie", Some("Arc"), Some("seasons"), Some("[1]"), None),
            SearchShape::General
        );
    }

    #[test]
    fn an_arc_needs_both_a_label_and_episodes() {
        let episodes = r#"[{"s":13,"e":422},{"s":13,"e":456}]"#;
        assert_eq!(
            search_shape("tv", Some("Impel Down"), None, None, Some(episodes)),
            SearchShape::ArcPack(vec![422, 456])
        );
        // A label with no episodes, and episodes with no label, are both general.
        assert_eq!(
            search_shape("tv", Some("Impel Down"), None, None, None),
            SearchShape::General
        );
        assert_eq!(
            search_shape("tv", None, None, None, Some(episodes)),
            SearchShape::General
        );
        assert_eq!(
            search_shape("tv", Some(""), None, None, Some(episodes)),
            SearchShape::General
        );
    }

    #[test]
    fn an_arc_wins_over_a_season_scope() {
        let episodes = r#"[{"s":13,"e":422}]"#;
        assert_eq!(
            search_shape(
                "tv",
                Some("Impel Down"),
                Some("seasons"),
                Some("[13]"),
                Some(episodes)
            ),
            SearchShape::ArcPack(vec![422])
        );
    }

    #[test]
    fn only_a_single_season_takes_the_pack_path() {
        assert_eq!(
            search_shape("tv", None, Some("seasons"), Some("[2]"), None),
            SearchShape::SeasonPack(2)
        );
        // Two seasons cannot be one query, and the reference does not try.
        assert_eq!(
            search_shape("tv", None, Some("seasons"), Some("[2,3]"), None),
            SearchShape::General
        );
        // A full-series scope is general.
        assert_eq!(
            search_shape("tv", None, Some("full"), None, None),
            SearchShape::General
        );
    }

    #[test]
    fn a_malformed_scope_column_falls_through() {
        assert_eq!(
            search_shape("tv", Some("Arc"), None, None, Some("not json")),
            SearchShape::General
        );
        assert_eq!(
            search_shape("tv", None, Some("seasons"), Some("{}"), None),
            SearchShape::General
        );
        // Episodes present but none usable.
        assert_eq!(
            search_shape("tv", Some("Arc"), None, None, Some(r#"[{"s":1}]"#)),
            SearchShape::General
        );
    }

    #[test]
    fn episode_numbers_skip_malformed_entries() {
        assert_eq!(
            parse_episode_numbers(r#"[{"s":1,"e":5},{"s":1},{"e":0},{"e":7}]"#),
            vec![5, 7]
        );
        assert!(parse_episode_numbers("nonsense").is_empty());
    }
}
