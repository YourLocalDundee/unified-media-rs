//! Which monitored item a request is actually about.
//!
//! Ported from `resolveMonitoredItemForRequest` in `app/src/lib/automation/grab-results.ts`.
//!
//! A request names a title; a title can have several monitored items. A TV series fans out — a
//! leftover `full`-scope container row, often left `imported` by an earlier whole-series grab, plus
//! one row per episode of an arc grab. Picking the oldest row, which an `ORDER BY id LIMIT 1`
//! would, almost always picks that stale container and shows the user grab results for something
//! they did not ask for.
//!
//! So the rows are ranked: by how live the item is first, then by how specific its scope is, then
//! oldest-first to break a tie deterministically. The ranking is a pure function over rows, so the
//! ordering is testable without a database.

use um_models::MonitoredItem;

/// How live an item is. Lower wins, and anything unrecognised sorts last.
///
/// `wanted` beats `imported` because a request is about the thing still being worked on. The
/// reference's table has no entry for `failed`, which therefore falls to the default — kept, since
/// a failed row is exactly the one least worth showing.
fn status_rank(status: &str) -> u8 {
    match status {
        "wanted" => 0,
        "grabbing" => 1,
        "grabbed" => 2,
        "imported" => 3,
        "ignored" => 4,
        _ => 9,
    }
}

/// How specific a scope is. Lower wins.
///
/// `full` and `movie` deliberately tie at 2: a movie has one scope and there is nothing to be more
/// specific than.
fn scope_rank(scope_type: Option<&str>) -> u8 {
    match scope_type.unwrap_or("full") {
        "episodes" => 0,
        "seasons" => 1,
        "full" | "movie" => 2,
        _ => 9,
    }
}

/// The one item a request is about, or `None` when the title has none.
///
/// Takes the rows rather than reading them, so the ordering can be tested directly.
pub fn pick_for_request(items: Vec<MonitoredItem>) -> Option<MonitoredItem> {
    items.into_iter().min_by(|a, b| {
        status_rank(&a.status)
            .cmp(&status_rank(&b.status))
            .then_with(|| {
                scope_rank(a.scope_type.as_deref()).cmp(&scope_rank(b.scope_type.as_deref()))
            })
            // Oldest of the equally-ranked rows, so the same input always resolves the same way.
            .then_with(|| a.id.cmp(&b.id))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: i64, status: &str, scope_type: Option<&str>) -> MonitoredItem {
        MonitoredItem {
            id,
            status: status.to_string(),
            scope_type: scope_type.map(str::to_owned),
            ..sample()
        }
    }

    fn sample() -> MonitoredItem {
        MonitoredItem {
            id: 0,
            tmdb_id: Some(1),
            tvdb_id: None,
            r#type: "tv".to_string(),
            title: "A Show".to_string(),
            year: None,
            quality_profile_id: 1,
            root_path: String::new(),
            monitored: 1,
            status: "wanted".to_string(),
            created_at: 0,
            updated_at: 0,
            download_completed_at: None,
            scope_type: None,
            scope_seasons: None,
            scope_episodes: None,
            monitor_future: None,
            language: "any".to_string(),
            scope_label: None,
            scope_key: String::new(),
            audio_mode: "any".to_string(),
            last_upgrade_scan_at: None,
            alternative_titles: None,
        }
    }

    #[test]
    fn nothing_resolves_to_nothing() {
        assert!(pick_for_request(Vec::new()).is_none());
    }

    #[test]
    fn a_live_item_beats_a_stale_container() {
        // The bug this ordering exists for: the `full` container is older, so picking by id would
        // return it and show results for the whole series rather than the arc.
        let picked = pick_for_request(vec![
            item(1, "imported", Some("full")),
            item(9, "wanted", Some("episodes")),
        ])
        .expect("an item");
        assert_eq!(picked.id, 9);
    }

    #[test]
    fn scope_breaks_a_tie_on_status() {
        let picked = pick_for_request(vec![
            item(1, "wanted", Some("full")),
            item(2, "wanted", Some("seasons")),
            item(3, "wanted", Some("episodes")),
        ])
        .expect("an item");
        assert_eq!(picked.id, 3, "the most specific scope wins");
    }

    #[test]
    fn the_oldest_row_breaks_a_full_tie() {
        let picked = pick_for_request(vec![
            item(7, "wanted", Some("seasons")),
            item(3, "wanted", Some("seasons")),
        ])
        .expect("an item");
        assert_eq!(picked.id, 3);
    }

    #[test]
    fn a_movie_scope_ties_with_full() {
        assert_eq!(scope_rank(Some("movie")), scope_rank(Some("full")));
    }

    #[test]
    fn an_unrecognised_status_sorts_last() {
        // `failed` has no entry in the reference's table either, and a failed row is the one least
        // worth showing.
        let picked = pick_for_request(vec![
            item(1, "failed", Some("episodes")),
            item(2, "ignored", Some("full")),
        ])
        .expect("an item");
        assert_eq!(picked.id, 2);
    }
}
