//! The rest of `/api/media` that reads and writes only the database: the library totals, a
//! season's episodes, the next episode for autoplay, matching a release name to a title, the
//! Arcs/Seasons display override, and the subtitle-numbering panel and its override.
//!
//! Ten operations across three auth levels, which is why they are not in [`super::media`] with
//! the public browse reads:
//!
//! * **public, optional session** — `series/{id}/next-episode`. Autoplay runs for anonymous
//!   viewers too; with no session nothing has been watched and the next episode is simply the next.
//!   `series/{id}/seasons` and `series/{id}/episodes`, which the car app browses by, are public
//!   the same way.
//! * **signed in** — `seasons/{seasonId}/episodes` and `match-torrent`, as `RequireUser`.
//! * **admin** — `stats` and the numbering panel as `RequireAdmin`, and the two `PATCH` overrides
//!   through `admin_refusal`, so the origin is refused before the session is considered.
//!
//! `POST /api/media/scan` is here too: it queues the library scan and both enrichment passes
//! (`um_library`) as one job.

use std::sync::{Arc, LazyLock};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireAdmin, RequireUser};
use um_auth::middleware::now_ms;

use crate::routes::account::json_body;
use crate::routes::params::js_parse_int;
use crate::routes::{admin_refusal, error, server_error};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/media/stats", get(stats))
        .route("/api/media/scan", axum::routing::post(scan))
        .route(
            "/api/media/seasons/{season_id}/episodes",
            get(season_episodes),
        )
        .route("/api/media/series/{id}/next-episode", get(next_episode))
        .route("/api/media/series/{id}/seasons", get(series_seasons))
        .route("/api/media/series/{id}/episodes", get(series_episodes))
        .route("/api/media/match-torrent", get(match_torrent))
        .route("/api/media/display-mode/{tmdb_id}", patch(set_display_mode))
        .route("/api/media/series/subtitle-numbering", get(numbering_panel))
        .route(
            "/api/media/series/{id}/subtitle-numbering",
            patch(set_numbering),
        )
}

/// `GET /api/media/stats` — movie, episode and series totals.
async fn stats(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::library::counts(&state.pool).await {
        Ok(counts) => Json(counts).into_response(),
        Err(err) => server_error("counting the library", err),
    }
}

/// `GET /api/media/seasons/{seasonId}/episodes` — a season's episodes with the caller's progress.
///
/// An id that is not a season, or a season with no series, is `200 []` rather than 404.
async fn season_episodes(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
    Path(season_id): Path<String>,
) -> Response {
    let season = match um_db::queries::library::season_locator(&state.pool, &season_id).await {
        Ok(season) => season,
        Err(err) => return server_error("reading a season", err),
    };
    // `!season?.series_id`, which an empty string satisfies as well as a null.
    let Some((series_id, season_number)) = season.and_then(|season| {
        season
            .series_id
            .filter(|id| !id.is_empty())
            .map(|id| (id, season.season_number))
    }) else {
        return Json(json!([])).into_response();
    };

    match um_db::queries::library::season_episodes(
        &state.pool,
        &session.user_id,
        &series_id,
        season_number,
    )
    .await
    {
        Ok(episodes) => Json(episodes).into_response(),
        Err(err) => server_error("listing a season's episodes", err),
    }
}

/// `GET /api/media/series/{id}/seasons` — `[{ season_number, episode_count, poster_path }]`.
async fn series_seasons(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match um_db::queries::library::series_seasons(&state.pool, &id).await {
        Ok(seasons) => Json(seasons).into_response(),
        Err(err) => server_error("listing a series' seasons", err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct SeriesEpisodesQuery {
    season: Option<String>,
}

/// `GET /api/media/series/{id}/episodes?season=N` — one season's episodes, or every episode when
/// `season` is missing or not a number. Progress is the caller's, or zero without a session.
async fn series_episodes(
    State(state): State<Arc<AppState>>,
    session: MaybeSession,
    Path(id): Path<String>,
    Query(query): Query<SeriesEpisodesQuery>,
) -> Response {
    let season = query
        .season
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        // A number too long to hold is a season no show has.
        .map(|s| s.parse().unwrap_or(i64::MAX));
    match um_db::queries::library::series_episodes(&state.pool, session.user_id(), &id, season)
        .await
    {
        Ok(episodes) => Json(episodes).into_response(),
        Err(err) => server_error("listing a series' episodes", err),
    }
}

/// `GET /api/media/series/{id}/next-episode` — the next unwatched episode, or `null`.
///
/// The `{id}` is the episode being watched, not a series, despite the path.
async fn next_episode(
    State(state): State<Arc<AppState>>,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let current = match um_db::queries::media::item_by_id(&state.pool, &id).await {
        Ok(current) => current,
        Err(err) => return server_error("reading the current episode", err),
    };
    let Some(current) = current.filter(|item| item.r#type == "episode") else {
        return Json(Value::Null).into_response();
    };
    let Some(series_id) = current.series_id.filter(|id| !id.is_empty()) else {
        return Json(Value::Null).into_response();
    };

    let next = um_db::queries::library::next_unwatched_episode(
        &state.pool,
        session.user_id(),
        &series_id,
        current.season_number.unwrap_or(0),
        current.episode_number.unwrap_or(0),
    )
    .await;
    match next {
        Ok(Some(next)) => {
            let mut body = json!({ "id": next.id, "title": next.title });
            // Omitted rather than null when either number is missing: the reference sets it to
            // `undefined`, which `JSON.stringify` drops.
            if let (Some(season), Some(episode)) = (next.season_number, next.episode_number) {
                body["seasonEpisode"] = json!(season_episode(season, episode));
            }
            Json(body).into_response()
        }
        Ok(None) => Json(Value::Null).into_response(),
        Err(err) => server_error("finding the next episode", err),
    }
}

/// `S02 E05`: each number zero-padded to two, as `String(n).padStart(2, '0')` does.
fn season_episode(season: i64, episode: i64) -> String {
    format!("S{} E{}", pad_two(season), pad_two(episode))
}

/// `padStart` pads the string, so a sign counts toward the width: `-1` stays `-1`, never `-01`.
fn pad_two(number: i64) -> String {
    format!("{:0>2}", number.to_string())
}

#[derive(Debug, Default, Deserialize)]
pub struct MatchQuery {
    name: Option<String>,
}

/// The longest release name worth matching, in UTF-16 units — `String.length`, which is what the
/// reference measures. A release name is at most a few hundred characters; anything longer is junk
/// and only makes the `LIKE` scan more expensive.
const MAX_NAME_UNITS: usize = 300;

/// Quality, source and codec tokens, and everything after the first of them.
///
/// `\b` is JavaScript's ASCII word boundary here, not the `regex` crate's Unicode one, so a token
/// next to an accented letter is still a token. The group is case-folded on its own because the
/// tokens are all ASCII and the `.*` after it has to stay Unicode, so it eats a non-ASCII tail too.
static QUALITY_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?i:2160p|1080p|720p|480p|4k|uhd|bluray|web-dl|webrip|hdtv|dvdrip|bdrip|hevc|h265|h264|x265|x264|aac|dts|ac3|atmos|hdr|sdr|remux)(?-u:\b).*",
    )
    .expect("quality-tail pattern")
});

static SEPARATORS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[._\-\[\]()]").expect("separator pattern"));

static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("space pattern"));

/// A release name reduced to the title it probably names, the way the reference's `cleanName`
/// does it: cut at the first quality token, turn separators into spaces, collapse the spaces.
fn clean_name(name: &str) -> String {
    let cut = QUALITY_TAIL.replace_all(name, "");
    let spaced = SEPARATORS.replace_all(&cut, " ");
    WHITESPACE.replace_all(&spaced, " ").trim().to_owned()
}

/// `%cleaned%`, with the `LIKE` wildcards and the escape character itself escaped, so a title
/// containing `%` or `_` cannot widen the match to the whole table.
fn contains_pattern(cleaned: &str) -> String {
    let mut pattern = String::with_capacity(cleaned.len() + 2);
    pattern.push('%');
    for c in cleaned.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// `GET /api/media/match-torrent?name=` — the library item a release name is probably of.
///
/// Four different misses — no name, a name too long, a name that cleans to nothing, and no match —
/// are all `200 null`, as in the reference. The Downloads page asks this for every torrent and
/// treats each of them the same.
async fn match_torrent(
    State(state): State<Arc<AppState>>,
    RequireUser(_session): RequireUser,
    Query(query): Query<MatchQuery>,
) -> Response {
    let Some(name) = query.name.filter(|name| !name.is_empty()) else {
        return Json(Value::Null).into_response();
    };
    if name.encode_utf16().count() > MAX_NAME_UNITS {
        return Json(Value::Null).into_response();
    }
    let cleaned = clean_name(&name);
    if cleaned.is_empty() {
        return Json(Value::Null).into_response();
    }

    match um_db::queries::library::first_title_like(&state.pool, &contains_pattern(&cleaned)).await
    {
        Ok(Some(found)) => return Json(found).into_response(),
        Ok(None) => {}
        Err(err) => return server_error("matching a release name", err),
    }

    // Most release names carry a year or an episode number, which no title in the library does.
    let titles = match um_db::queries::library::titles(&state.pool).await {
        Ok(titles) => titles,
        Err(err) => return server_error("matching a release name", err),
    };
    let named = NamedTitle::parse(&cleaned);
    match titles.into_iter().find(|title| named.is(title)) {
        Some(found) => Json(json!({ "id": found.id, "title": found.title })).into_response(),
        None => Json(Value::Null).into_response(),
    }
}

/// A season, episode or whole-season marker in a cleaned release name.
static EPISODE_MARK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i) (?:s\d{1,2}(?: ?e\d{1,3})*|season \d{1,2}|\d{1,2}x\d{2,3})(?: |$)")
        .expect("episode pattern")
});

static YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r" ((?:19|20)\d{2})\b").expect("year pattern"));

/// The title a cleaned release name starts with, and the year after it.
struct NamedTitle {
    whole: String,
    /// The title up to the last year in the name, and that year.
    dated: Option<(String, i64)>,
}

impl NamedTitle {
    fn parse(cleaned: &str) -> Self {
        let head = match EPISODE_MARK.find(cleaned) {
            Some(mark) => &cleaned[..mark.start()],
            None => cleaned,
        };
        let dated = YEAR.captures_iter(head).last().and_then(|found| {
            let title = &head[..found.get(0)?.start()];
            Some((squashed(title), found[1].parse().ok()?))
        });
        Self {
            whole: squashed(head),
            dated,
        }
    }

    /// Whether a library title is the one named: the same letters and digits, and for a film the
    /// same year give or take one, since a remake shares its title.
    fn is(&self, title: &um_db::queries::library::TitleRow) -> bool {
        let name = squashed(&title.title);
        if name.is_empty() {
            return false;
        }
        if name == self.whole {
            return true;
        }
        self.dated.as_ref().is_some_and(|(named, year)| {
            let same_film = |of: i64| (of - year).abs() <= 1;
            name == *named && (title.series || title.year.is_none_or(same_film))
        })
    }
}

/// Only the letters and digits of a title, accents folded, with `&` read as "and".
fn squashed(title: &str) -> String {
    um_rank::sort_key(&title.replace('&', "and"))
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// `PATCH /api/media/display-mode/{tmdbId}` — pin a show to Arcs or Seasons on the discover page.
async fn set_display_mode(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(tmdb_id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }

    // `parseInt`, so `12abc` is show 12. A value past `i64` is not a TMDB id either way.
    let tmdb_id = js_parse_int(&tmdb_id);
    if !tmdb_id.is_finite() || tmdb_id.abs() > i64::MAX as f64 {
        return error(StatusCode::BAD_REQUEST, "Invalid tmdbId");
    }
    let tmdb_id = tmdb_id as i64;

    // `req.json().catch(() => null)` then `body?.mode`: an unreadable body, a non-object and a
    // missing mode all arrive at the same refusal.
    let mode = json_body(&body)
        .and_then(|body| body.get("mode").and_then(Value::as_str).map(str::to_owned));
    let Some(mode) = mode.filter(|mode| mode == "arcs" || mode == "seasons") else {
        return error(StatusCode::BAD_REQUEST, "mode must be 'arcs' or 'seasons'");
    };

    if let Err(err) =
        um_db::writes::media::set_display_mode(&state.pool, tmdb_id, &mode, now_ms()).await
    {
        return server_error("setting a show's display mode", err);
    }
    Json(json!({ "tmdbId": tmdb_id, "mode": mode })).into_response()
}

/// `GET /api/media/series/subtitle-numbering` — the series the numbering panel lists.
async fn numbering_panel(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    match um_db::queries::library::numbering_panel(&state.pool).await {
        Ok(rows) => Json(rows).into_response(),
        Err(err) => server_error("listing the subtitle-numbering panel", err),
    }
}

/// `PATCH /api/media/series/{id}/subtitle-numbering` — override the numbering scheme OpenSubtitles
/// is searched with for a series. `mode: null` clears it back to auto-detect.
async fn set_numbering(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request body");
    };

    // Absent is not null: `{}` is refused, `{"mode": null}` clears. A JSON `null` body is refused
    // too, where the reference reads `.mode` off it and answers 500.
    let mode = match body.get("mode") {
        Some(Value::Null) => None,
        Some(Value::String(mode)) if mode == "season" || mode == "absolute" => Some(mode.as_str()),
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "mode must be 'season', 'absolute', or null",
            )
        }
    };

    match um_db::queries::library::is_series(&state.pool, &id).await {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::NOT_FOUND, "Series not found"),
        Err(err) => return server_error("reading a series", err),
    }
    if let Err(err) = um_db::queries::subtitles::set_numbering_mode(&state.pool, &id, mode).await {
        return server_error("setting a series' subtitle numbering", err);
    }
    Json(json!({ "id": id, "mode": mode })).into_response()
}

/// `POST /api/media/scan` — walk the media roots, add what is new, and match it to TMDB. Queued as
/// a job; `202` with the id to poll. `{ scanned, enriched, failed }` when it finishes, `enriched`
/// and `failed` summing the title and episode passes as the reference does.
async fn scan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
) -> Response {
    let user_id = session.user_id().unwrap_or_default().to_owned();
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }
    let shared = Arc::clone(&state);
    let job = state
        .jobs
        .enqueue("media-scan", &user_id, move || async move {
            let (pool, tmdb) = (&shared.pool, &shared.tmdb);
            let roots = um_library::scanner::roots_from_env();
            let scanned = um_library::scanner::scan_all(
                pool,
                &roots,
                &um_library::scanner::Ffprobe::from_env(),
            )
            .await
            .map_err(|err| err.to_string())?;
            let (mut enriched, mut failed) = (0, 0);
            if let Some(tmdb) = tmdb.as_ref() {
                let titles = um_library::enricher::enrich_all(pool, tmdb)
                    .await
                    .map_err(|err| err.to_string())?;
                let episodes = um_library::enricher::enrich_episode_stills(pool, tmdb)
                    .await
                    .map_err(|err| err.to_string())?;
                enriched = titles.enriched + episodes.enriched;
                failed = titles.failed + episodes.failed;
            }
            Ok(json!({ "scanned": scanned, "enriched": enriched, "failed": failed }))
        });
    (
        StatusCode::ACCEPTED,
        Json(json!({ "jobId": job.id, "status": job.status })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_name_is_cut_at_its_first_quality_token() {
        assert_eq!(
            clean_name("The.Matrix.1999.1080p.BluRay.x264-GRP"),
            "The Matrix 1999"
        );
        assert_eq!(
            clean_name("Dune Part Two 2024 2160p WEB-DL"),
            "Dune Part Two 2024"
        );
        // Case-folded, and the separators left behind become single spaces.
        assert_eq!(clean_name("some.show.[S01].HEVC.aac"), "some show S01");
    }

    /// `_` is a word character, so there is no boundary between it and a token and the token
    /// survives. Odd, and the reference's: its `cleanName` gives exactly this, run in node.
    #[test]
    fn an_underscore_hides_a_token() {
        assert_eq!(
            clean_name("some_show__[S01]_HEVC_aac"),
            "some show S01 HEVC aac"
        );
        assert_eq!(clean_name("  Plain Title  "), "Plain Title");
    }

    #[test]
    fn a_token_has_to_stand_alone_to_count() {
        // `x2645` is not `x264`, and `hdr` inside a word is not a token.
        assert_eq!(clean_name("Show.x2645.Thing"), "Show x2645 Thing");
        assert_eq!(clean_name("Shdrive.1080p"), "Shdrive");
    }

    /// JavaScript's `\b` is ASCII, so an accented letter is a boundary and a token beside it is
    /// still cut. The `regex` crate's Unicode `\b` would see a word character and keep it.
    #[test]
    fn a_word_boundary_is_javascripts_ascii_one() {
        assert_eq!(clean_name("Amélie é1080p rest"), "Amélie é");
    }

    #[test]
    fn a_name_that_is_all_tokens_cleans_to_nothing() {
        assert_eq!(clean_name("1080p.BluRay"), "");
        assert_eq!(clean_name("...___"), "");
    }

    #[test]
    fn wildcards_in_a_title_are_matched_literally() {
        assert_eq!(contains_pattern("100% Wolf"), r"%100\% Wolf%");
        assert_eq!(contains_pattern(r"a_b\c"), r"%a\_b\\c%");
    }

    #[test]
    fn season_and_episode_pad_like_pad_start() {
        assert_eq!(season_episode(2, 5), "S02 E05");
        assert_eq!(season_episode(10, 123), "S10 E123");
        assert_eq!(season_episode(0, 0), "S00 E00");
        assert_eq!(pad_two(-1), "-1");
    }
}
