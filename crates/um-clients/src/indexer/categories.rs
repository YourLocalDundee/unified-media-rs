//! Newznab/Torznab standard category tree and per-indexer category widening.
//!
//! Direct port of `app/src/lib/indexer/categories.ts`, including its test cases
//! (`categories.test.ts`). This is a fixed mapping table, not release-name parsing.

use serde::Deserialize;

use super::types::IndexerCategory;

#[derive(Debug, Clone, Copy)]
pub struct StandardCategory {
    pub id: &'static str,
    pub name: &'static str,
    pub parent: Option<&'static str>,
}

/// The subset of the Newznab standard tree that matters at home-server scale. Every Torznab
/// endpoint normalises its own tracker categories into these IDs, so they are indexer-agnostic.
pub const NEWZNAB_STANDARD_CATEGORIES: &[StandardCategory] = &[
    StandardCategory {
        id: "2000",
        name: "Movies",
        parent: None,
    },
    StandardCategory {
        id: "2040",
        name: "Movies/HD",
        parent: Some("2000"),
    },
    StandardCategory {
        id: "2045",
        name: "Movies/UHD",
        parent: Some("2000"),
    },
    StandardCategory {
        id: "5000",
        name: "TV",
        parent: None,
    },
    StandardCategory {
        id: "5040",
        name: "TV/HD",
        parent: Some("5000"),
    },
    StandardCategory {
        id: "5045",
        name: "TV/UHD",
        parent: Some("5000"),
    },
    StandardCategory {
        id: "5070",
        name: "TV/Anime",
        parent: Some("5000"),
    },
    StandardCategory {
        id: "5080",
        name: "TV/Documentary",
        parent: Some("5000"),
    },
    StandardCategory {
        id: "3000",
        name: "Audio",
        parent: None,
    },
    StandardCategory {
        id: "7000",
        name: "Books",
        parent: None,
    },
];

/// Standard subcategory IDs of a top-level category, in declaration order.
pub fn child_category_ids(parent_id: &str) -> Vec<&'static str> {
    NEWZNAB_STANDARD_CATEGORIES
        .iter()
        .filter(|c| c.parent == Some(parent_id))
        .map(|c| c.id)
        .collect()
}

/// Minimal shape for reading `indexers.caps_categories` JSON. Deliberately more permissive than
/// [`IndexerCategory`] so a caps blob written by an older TS version still parses.
#[derive(Debug, Deserialize)]
struct CapsEntry {
    id: String,
    #[serde(default)]
    subcats: Vec<CapsSubEntry>,
}

#[derive(Debug, Deserialize)]
struct CapsSubEntry {
    id: String,
}

/// Widen (never narrow) a requested category list for one indexer, using its last caps probe.
///
/// Additive by design. The automation grabber's wanted-item searches share this path and caps
/// parsing is best-effort, so a false-negative caps read must never suppress a query that would
/// otherwise have run: the requested IDs are always kept as-is, and a known standard subcat is
/// only appended when the requested parent is missing from caps but the subcat is present.
///
/// `caps_categories_json` is `indexers.caps_categories` verbatim, which may be `None` (never
/// probed) or malformed (older rows) — both pass the request straight through.
pub fn resolve_categories_for_indexer(
    caps_categories_json: Option<&str>,
    requested_cats: &str,
) -> String {
    let Some(json) = caps_categories_json else {
        return requested_cats.to_string();
    };

    let Ok(caps) = serde_json::from_str::<Vec<CapsEntry>>(json) else {
        return requested_cats.to_string();
    };

    let mut caps_ids: Vec<&str> = Vec::new();
    for c in &caps {
        caps_ids.push(&c.id);
        for s in &c.subcats {
            caps_ids.push(&s.id);
        }
    }

    let requested: Vec<&str> = requested_cats
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let mut extra: Vec<&str> = Vec::new();
    for req_id in &requested {
        if caps_ids.contains(req_id) {
            continue;
        }
        for child_id in child_category_ids(req_id) {
            if caps_ids.contains(&child_id)
                && !requested.contains(&child_id)
                && !extra.contains(&child_id)
            {
                extra.push(child_id);
            }
        }
    }

    if extra.is_empty() {
        requested_cats.to_string()
    } else {
        let mut all: Vec<&str> = requested.clone();
        all.extend(extra);
        all.join(",")
    }
}

/// Serialise a caps probe result for storage in `indexers.caps_categories`.
pub fn caps_categories_to_json(categories: &[IndexerCategory]) -> String {
    serde_json::to_string(categories).unwrap_or_else(|_| "[]".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // These mirror categories.test.ts one for one.

    #[test]
    fn passes_through_when_never_probed() {
        assert_eq!(resolve_categories_for_indexer(None, "5000"), "5000");
    }

    #[test]
    fn passes_through_when_caps_json_is_malformed() {
        assert_eq!(
            resolve_categories_for_indexer(Some("not json"), "5000"),
            "5000"
        );
    }

    #[test]
    fn keeps_the_requested_top_level_id_when_advertised() {
        let caps = r#"[{"id":"5000","name":"TV"}]"#;
        assert_eq!(resolve_categories_for_indexer(Some(caps), "5000"), "5000");
    }

    #[test]
    fn never_drops_the_requested_id_when_caps_are_empty() {
        assert_eq!(resolve_categories_for_indexer(Some("[]"), "5000"), "5000");
    }

    #[test]
    fn appends_a_known_subcat_when_the_parent_is_missing() {
        let caps = r#"[{"id":"2000","name":"Movies","subcats":[{"id":"2040","name":"Movies/HD"}]},{"id":"5040","name":"TV/HD"}]"#;
        assert_eq!(
            resolve_categories_for_indexer(Some(caps), "5000"),
            "5000,5040"
        );
    }

    #[test]
    fn leaves_an_advertised_parent_alone_even_with_nested_subcats() {
        let caps =
            r#"[{"id":"2000","name":"Movies","subcats":[{"id":"2040","name":"Movies/HD"}]}]"#;
        assert_eq!(resolve_categories_for_indexer(Some(caps), "2000"), "2000");
    }

    #[test]
    fn is_additive_across_a_multi_category_request() {
        let caps = r#"[{"id":"2000","name":"Movies"},{"id":"5045","name":"TV/UHD"}]"#;
        assert_eq!(
            resolve_categories_for_indexer(Some(caps), "2000,5000"),
            "2000,5000,5045"
        );
    }

    #[test]
    fn does_not_duplicate_an_already_requested_id() {
        let caps = r#"[{"id":"5040","name":"TV/HD"}]"#;
        assert_eq!(
            resolve_categories_for_indexer(Some(caps), "5000,5040"),
            "5000,5040"
        );
    }

    #[test]
    fn child_ids_come_from_the_standard_tree() {
        assert_eq!(child_category_ids("5000"), ["5040", "5045", "5070", "5080"]);
        assert!(child_category_ids("7000").is_empty());
    }
}
