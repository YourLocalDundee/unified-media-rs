//! TMDB types and the pure transformations over its responses.
//!
//! Phase 2.2 brings the HTTP client. What lands here first is the part with real logic and real
//! parity risk: resolving a series' story arcs out of the two `episode_groups` payloads, ported
//! from `getArcs` in `app/src/lib/media-server/tmdb.ts`.
//!
//! `getArcs` is two fetches with a transformation on either side, so it arrives here as the two
//! transformations — [`select_arc_group`] picks which grouping to fetch, [`flatten_arc_groups`]
//! turns its detail payload into arcs. The client that joins them (and swallows a failed second
//! fetch into "no arcs", so the caller falls back to plain seasons) lands with the rest of the
//! TMDB client.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One story arc: a sub-group of a TMDB episode group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesArc {
    /// Episode-group sub-group id, stable per arc.
    pub id: String,
    /// 0-based position within the grouping. This *is* the arc's release/story order — TMDB's
    /// official arc set is already ordered, so callers need no further sort.
    pub order: i64,
    /// e.g. "Impel Down".
    pub name: String,
    #[serde(rename = "episodeCount")]
    pub episode_count: usize,
    pub episodes: Vec<ArcEpisode>,
}

/// One episode inside an arc. `e` is the (absolute) episode number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArcEpisode {
    pub s: i64,
    pub e: i64,
    pub name: Option<String>,
    #[serde(rename = "airDate")]
    pub air_date: Option<String>,
    #[serde(rename = "stillPath")]
    pub still_path: Option<String>,
    pub overview: Option<String>,
    pub runtime: Option<i64>,
    #[serde(rename = "voteAverage")]
    pub vote_average: Option<f64>,
}

/// Pick the episode group to read arcs from: type 5 is the story-arc/saga grouping, and the
/// canonical "Arcs (Official)" set is preferred over any other type-5 group.
///
/// Returns the group's id, or `None` for a series with no such grouping — most non-anime — so the
/// caller falls back to plain season behaviour.
pub fn select_arc_group(episode_groups: &Value) -> Option<&str> {
    let list = episode_groups.get("results")?.as_array()?;
    let type_5: Vec<&Value> = list
        .iter()
        .filter(|g| g.get("type").and_then(Value::as_i64) == Some(5))
        .collect();

    let by_name = |predicate: fn(&str) -> bool| {
        type_5
            .iter()
            .find(move |g| g.get("name").and_then(Value::as_str).is_some_and(predicate))
    };

    let chosen = by_name(is_official_arcs)
        .or_else(|| by_name(has_arc_word))
        .or_else(|| type_5.first())?;

    chosen.get("id").and_then(Value::as_str)
}

/// Whether a group name matches the TS `/arcs?\s*\(official\)/i` — "arc" or "arcs", optional
/// whitespace, then a literal "(official)".
fn is_official_arcs(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.match_indices("arc").any(|(index, _)| {
        let mut rest = &lower[index + 3..];
        rest = rest.strip_prefix('s').unwrap_or(rest);
        rest.trim_start_matches(char::is_whitespace)
            .starts_with("(official)")
    })
}

/// Whether a group name contains "arc" as a whole word, matching the TS `\barc\b` fallback.
fn has_arc_word(name: &str) -> bool {
    let bytes = name.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    name.to_lowercase().match_indices("arc").any(|(index, _)| {
        let before_ok = index == 0 || !is_word(bytes[index - 1]);
        let after = index + 3;
        let after_ok = after >= bytes.len() || !is_word(bytes[after]);
        before_ok && after_ok
    })
}

/// Flatten an episode-group detail payload into arcs.
///
/// Season-0 episodes are dropped, mirroring the `season_number > 0` filter the plain seasons list
/// applies — so a specials-only arc disappears the same way a Season 0 card does, instead of
/// surfacing inconsistently here. Arcs left with no episodes are dropped, and the rest are ordered
/// by TMDB's `order`.
///
/// The payload embeds full episode metadata per grouped episode, so no per-season fetch is needed
/// for an arc that spans many seasons.
pub fn flatten_arc_groups(group_detail: &Value) -> Vec<SeriesArc> {
    let Some(groups) = group_detail.get("groups").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut arcs: Vec<SeriesArc> = groups
        .iter()
        .map(|group| {
            let episodes: Vec<ArcEpisode> = group
                .get("episodes")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter(|e| {
                            let episode = e.get("episode_number").and_then(Value::as_i64);
                            let season = e.get("season_number").and_then(Value::as_i64);
                            episode.is_some_and(|n| n > 0) && season.is_some_and(|n| n > 0)
                        })
                        .map(|e| ArcEpisode {
                            s: e["season_number"].as_i64().unwrap_or_default(),
                            e: e["episode_number"].as_i64().unwrap_or_default(),
                            name: string_field(e, "name"),
                            air_date: string_field(e, "air_date"),
                            still_path: string_field(e, "still_path"),
                            overview: string_field(e, "overview"),
                            runtime: e.get("runtime").and_then(Value::as_i64),
                            vote_average: e.get("vote_average").and_then(Value::as_f64),
                        })
                        .collect()
                })
                .unwrap_or_default();

            SeriesArc {
                id: group
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                order: group.get("order").and_then(Value::as_i64).unwrap_or(0),
                name: group
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                episode_count: episodes.len(),
                episodes,
            }
        })
        .filter(|arc| arc.episode_count > 0)
        .collect();

    arcs.sort_by_key(|arc| arc.order);
    arcs
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}
