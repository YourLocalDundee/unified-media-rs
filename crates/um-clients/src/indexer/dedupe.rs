//! Cross-indexer deduplication and ordering.
//!
//! Identity-based only: infohash, GUID, download URL. Collapsing two differently-named releases of
//! the same content needs parsed release names and belongs to Phase 1.3 (see
//! [`super::seam`]).

use std::collections::HashMap;

use super::types::SearchResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DedupeMode {
    /// Exactly what `searchAllIndexers` does today: dedupe on infohash, keep every hash-less
    /// result untouched. Use this for shadow-mode diffing against the TS implementation.
    InfoHashOnly,
    /// Infohash, falling back to GUID and then download URL when the indexer exposes no hash.
    /// Catches the duplicate rows that download-URL-only trackers (BT.etree, Shana Project) and
    /// two configured rows for the same tracker produce, which `InfoHashOnly` lets through.
    #[allow(clippy::doc_markdown)]
    InfoHashGuidOrUrl,
}

impl Default for DedupeMode {
    fn default() -> Self {
        DedupeMode::InfoHashGuidOrUrl
    }
}

fn dedupe_key(result: &SearchResult, mode: DedupeMode) -> Option<&str> {
    if !result.info_hash.is_empty() {
        return Some(&result.info_hash);
    }
    match mode {
        DedupeMode::InfoHashOnly => None,
        DedupeMode::InfoHashGuidOrUrl => {
            if !result.guid.is_empty() {
                Some(&result.guid)
            } else if !result.download_url.is_empty() {
                Some(&result.download_url)
            } else {
                None
            }
        }
    }
}

/// Deduplicate merged results and order them.
///
/// Duplicates collapse to the entry with the higher seeder count (first one seen wins a tie, as on
/// the TS side). Keyless results are kept as-is. The final order is keyed results in first-seen
/// order, then keyless ones, then a stable sort by seeders descending — the same sequence
/// `searchAllIndexers` produces, so equal-seeder ordering matches too.
pub fn dedupe_and_sort(results: Vec<SearchResult>, mode: DedupeMode) -> Vec<SearchResult> {
    let mut keyed: Vec<SearchResult> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut keyless: Vec<SearchResult> = Vec::new();

    for result in results {
        let Some(key) = dedupe_key(&result, mode).map(str::to_string) else {
            keyless.push(result);
            continue;
        };
        match index.get(&key) {
            Some(&pos) => {
                if result.seeders > keyed[pos].seeders {
                    keyed[pos] = result;
                }
            }
            None => {
                index.insert(key, keyed.len());
                keyed.push(result);
            }
        }
    }

    let mut merged = keyed;
    merged.append(&mut keyless);
    merged.sort_by(|a, b| b.seeders.cmp(&a.seeders));
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(hash: &str, seeders: u32, title: &str) -> SearchResult {
        SearchResult {
            title: title.to_string(),
            info_hash: hash.to_string(),
            seeders,
            ..SearchResult::default()
        }
    }

    #[test]
    fn keeps_the_higher_seeded_copy_of_a_duplicate_hash() {
        let merged = dedupe_and_sort(
            vec![
                result("aa", 5, "from indexer A"),
                result("aa", 50, "from indexer B"),
            ],
            DedupeMode::InfoHashOnly,
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title, "from indexer B");
    }

    #[test]
    fn a_tie_keeps_the_first_seen_copy() {
        let merged = dedupe_and_sort(
            vec![result("aa", 5, "first"), result("aa", 5, "second")],
            DedupeMode::InfoHashOnly,
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title, "first");
    }

    #[test]
    fn hashless_results_survive_in_infohash_only_mode() {
        let merged = dedupe_and_sort(
            vec![result("", 1, "a"), result("", 1, "b")],
            DedupeMode::InfoHashOnly,
        );
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn guid_then_download_url_dedupe_hashless_results() {
        let mut a = result("", 1, "by guid");
        a.guid = "guid-1".to_string();
        let mut b = result("", 9, "by guid, more seeders");
        b.guid = "guid-1".to_string();
        let mut c = result("", 1, "by url");
        c.download_url = "https://x/torrent/1".to_string();
        let mut d = result("", 2, "by url, more seeders");
        d.download_url = "https://x/torrent/1".to_string();

        let merged = dedupe_and_sort(vec![a, b, c, d], DedupeMode::InfoHashGuidOrUrl);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].title, "by guid, more seeders");
        assert_eq!(merged[1].title, "by url, more seeders");
    }

    #[test]
    fn sorts_by_seeders_descending() {
        let merged = dedupe_and_sort(
            vec![result("a", 1, "low"), result("b", 100, "high"), result("c", 7, "mid")],
            DedupeMode::InfoHashOnly,
        );
        let titles: Vec<&str> = merged.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["high", "mid", "low"]);
    }

    #[test]
    fn keyed_results_precede_keyless_ones_at_equal_seeders() {
        let merged = dedupe_and_sort(
            vec![result("", 5, "keyless"), result("aa", 5, "keyed")],
            DedupeMode::InfoHashOnly,
        );
        let titles: Vec<&str> = merged.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["keyed", "keyless"]);
    }
}
