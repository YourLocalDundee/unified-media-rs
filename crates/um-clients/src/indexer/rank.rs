//! Quality ranking and title-similarity dedup — the [`super::seam`] stage that needs to understand
//! a release name rather than just its identity.
//!
//! Ordering by seeders alone answers "what will download fastest", not "what should we grab": a
//! heavily-seeded 480p CAM out-ranks a lightly-seeded 2160p remux. [`QualityRanker`] reads what the
//! title says — resolution and source — and orders on that, with seeders breaking ties.
//!
//! What it deliberately does **not** do is evaluate a quality profile. Custom formats, the hard
//! gates, and the language/audio preferences are the decision engine's, and plan step 1.4 leaves
//! those in the automation layer, which calls this service. So nothing here takes a profile, and
//! the ordering is the same for every caller.
//!
//! Both behaviours are off unless a caller asks for them. The TS `searchAllIndexers` returns
//! infohash-deduped results in seeder order, the cutover happens behind that contract, and the
//! Phase 1.5 shadow diff is only meaningful while the default matches byte for byte.

use std::collections::HashMap;

use um_rank::{parse_release_name, score_release_soft, ReleaseMeta};

use super::seam::ReleaseRanker;
use super::types::{SearchParams, SearchResult};

/// Orders results by what their titles claim, and optionally collapses the same release listed
/// under slightly different names on different trackers.
#[derive(Debug, Clone, Copy, Default)]
pub struct QualityRanker {
    collapse_similar_titles: bool,
}

impl QualityRanker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Collapse results that parse to the same release, keeping the best-seeded copy.
    ///
    /// This *drops* results, so it is off by default: identity dedup can prove two rows are the
    /// same torrent, while this can only infer it from a parsed name.
    pub fn collapsing_similar_titles(mut self, collapse: bool) -> Self {
        self.collapse_similar_titles = collapse;
        self
    }
}

/// Quality as far as a title can tell: the resolution and source bonuses, with no profile
/// conditions applied. Ranges from 5 (nothing recognisable) to 55 (2160p remux).
fn title_quality(meta: &ReleaseMeta) -> i64 {
    score_release_soft(meta, &[])
}

/// Everything that has to match for two differently-named rows to be the same release.
///
/// Resolution, source, codec and group are all in the key on purpose: a 1080p WEB-DL and a 2160p
/// remux of one film are two releases a caller may legitimately want both of, and collapsing them
/// would silently hide the better one. Only a genuine re-listing — same content, same encode,
/// different tracker's naming — collapses.
///
/// A result whose title yields no parsed title is never collapsed: there is nothing to compare.
fn similarity_key(meta: &ReleaseMeta) -> Option<String> {
    let title = meta.parsed_title.as_deref()?;
    let normalised: String = title
        .chars()
        .filter_map(|c| {
            if c.is_alphanumeric() {
                Some(c.to_ascii_lowercase())
            } else {
                None
            }
        })
        .collect();
    if normalised.is_empty() {
        return None;
    }
    Some(format!(
        "{normalised}|{}|{}|{}|{}|{}|{}|{}",
        meta.year.unwrap_or_default(),
        meta.season.unwrap_or_default(),
        meta.episode.unwrap_or_default(),
        meta.resolution.as_deref().unwrap_or(""),
        meta.source.as_deref().unwrap_or(""),
        meta.codec.as_deref().unwrap_or(""),
        meta.group.as_deref().unwrap_or(""),
    ))
}

/// One result and everything the ranker worked out about it.
struct Scored {
    result: SearchResult,
    quality: i64,
    key: Option<String>,
}

impl ReleaseRanker for QualityRanker {
    fn rank(&self, _params: &SearchParams, results: Vec<SearchResult>) -> Vec<SearchResult> {
        // Parse once per result. Every stage below reads the same meta, so a title is never parsed
        // twice in a search.
        let mut scored: Vec<Scored> = results
            .into_iter()
            .map(|result| {
                let meta = parse_release_name(&result.title);
                Scored {
                    quality: title_quality(&meta),
                    key: self
                        .collapse_similar_titles
                        .then(|| similarity_key(&meta))
                        .flatten(),
                    result,
                }
            })
            .collect();

        if self.collapse_similar_titles {
            let mut kept: Vec<Scored> = Vec::with_capacity(scored.len());
            let mut seen: HashMap<String, usize> = HashMap::new();
            for entry in scored {
                let Some(key) = entry.key.clone() else {
                    kept.push(entry);
                    continue;
                };
                match seen.get(&key) {
                    // A tie keeps the copy already held, matching how identity dedup breaks ties.
                    Some(&pos) if entry.result.seeders > kept[pos].result.seeders => {
                        kept[pos] = entry;
                    }
                    Some(_) => {}
                    None => {
                        seen.insert(key, kept.len());
                        kept.push(entry);
                    }
                }
            }
            scored = kept;
        }

        // Stable, so results the parser cannot tell apart keep the seeder order they arrived in.
        scored.sort_by(|a, b| {
            b.quality
                .cmp(&a.quality)
                .then_with(|| b.result.seeders.cmp(&a.result.seeders))
        });
        scored.into_iter().map(|entry| entry.result).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(title: &str, seeders: u32) -> SearchResult {
        SearchResult {
            title: title.to_string(),
            seeders,
            ..SearchResult::default()
        }
    }

    fn titles(results: &[SearchResult]) -> Vec<&str> {
        results.iter().map(|r| r.title.as_str()).collect()
    }

    #[test]
    fn quality_beats_seeders() {
        let ranked = QualityRanker::new().rank(
            &SearchParams::default(),
            vec![
                result("A.Film.2019.480p.CAM.x264-JUNK", 5000),
                result("A.Film.2019.2160p.BluRay.REMUX.x265-GRP", 3),
            ],
        );
        assert_eq!(
            titles(&ranked),
            [
                "A.Film.2019.2160p.BluRay.REMUX.x265-GRP",
                "A.Film.2019.480p.CAM.x264-JUNK"
            ]
        );
    }

    #[test]
    fn seeders_break_a_quality_tie() {
        let ranked = QualityRanker::new().rank(
            &SearchParams::default(),
            vec![
                result("A.Film.2019.1080p.WEB-DL.x264-AAA", 10),
                result("A.Film.2019.1080p.WEB-DL.x264-BBB", 99),
            ],
        );
        assert_eq!(
            titles(&ranked),
            [
                "A.Film.2019.1080p.WEB-DL.x264-BBB",
                "A.Film.2019.1080p.WEB-DL.x264-AAA"
            ]
        );
    }

    #[test]
    fn collapsing_is_off_unless_asked_for() {
        let pool = vec![
            result("A.Film.2019.1080p.WEB-DL.x264-GRP", 10),
            result("A Film 2019 1080p WEB-DL x264-GRP", 40),
        ];
        assert_eq!(
            QualityRanker::new()
                .rank(&SearchParams::default(), pool.clone())
                .len(),
            2
        );
        let collapsed = QualityRanker::new()
            .collapsing_similar_titles(true)
            .rank(&SearchParams::default(), pool);
        assert_eq!(titles(&collapsed), ["A Film 2019 1080p WEB-DL x264-GRP"]);
    }

    #[test]
    fn a_better_encode_of_the_same_film_is_not_a_duplicate() {
        let ranked = QualityRanker::new().collapsing_similar_titles(true).rank(
            &SearchParams::default(),
            vec![
                result("A.Film.2019.1080p.WEB-DL.x264-GRP", 10),
                result("A.Film.2019.2160p.BluRay.REMUX.x265-GRP", 10),
            ],
        );
        assert_eq!(ranked.len(), 2);
    }

    #[test]
    fn an_unparseable_title_is_never_collapsed() {
        let ranked = QualityRanker::new().collapsing_similar_titles(true).rank(
            &SearchParams::default(),
            vec![result("!!!", 1), result("???", 2)],
        );
        assert_eq!(ranked.len(), 2);
    }
}
