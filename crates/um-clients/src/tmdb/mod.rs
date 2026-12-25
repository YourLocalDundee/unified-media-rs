//! TMDB client.
//!
//! Two audiences, kept apart. The automation service matches a title to a TMDB record, reads the
//! details it enriches from, lists a season's episodes and resolves story arcs — that is this
//! module. The web UI browses: paginated search and the trending feeds live in [`browse`], and the
//! curated detail projections its pages render live in [`detail`]. `discover` and the genre lists
//! are still unported.
//!
//! Authentication is a bearer token (`TMDB_ACCESS_TOKEN`), not the older API-key query parameter.

pub mod arcs;
pub mod browse;
mod cache;
pub mod detail;

use std::collections::HashMap;
use std::sync::{Mutex as StdMutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::Mutex;
use tokio::time::Instant;
use tracing::warn;

pub use arcs::{flatten_arc_groups, select_arc_group, ArcEpisode, SeriesArc};
use cache::{ResponseCache, DAY};

pub use browse::{CollectionSearchResult, SearchKind, SearchPage, SearchResult, TrendingCategory};
pub use detail::{EpisodeDetail, MovieDetail, TvDetail};

const BASE: &str = "https://api.themoviedb.org/3";

/// The longest one call may take, body included. A call has a page or a job waiting on it, and
/// TMDB normally answers well inside a second.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub type Result<T> = std::result::Result<T, TmdbError>;

#[derive(Debug, Error)]
pub enum TmdbError {
    /// Same text as the old app, so a log grep written against one works against the other.
    #[error("TMDB {status}: {path}")]
    Http { status: u16, path: String },

    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("could not decode the response: {0}")]
    Decode(String),

    #[error("TMDB_ACCESS_TOKEN not set")]
    MissingToken,
}

/// Text that TMDB may send as `null`, read as empty. `#[serde(default)]` alone covers a field that
/// is missing, and would let one null overview fail the whole page it is on.
fn text_or_null<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// A movie, as both `/search/movie` and `/movie/{id}` return it.
///
/// The two shapes differ, and the optional fields below come **only** from the detail endpoint.
/// Reading `imdb_id`, `runtime` or `genres` off a search result silently wrote three nulls on the
/// TS side before they were made optional; anything needing them has to go through
/// [`TmdbClient::movie`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Movie {
    pub id: i64,
    #[serde(default, deserialize_with = "text_or_null")]
    pub title: String,
    #[serde(default, deserialize_with = "text_or_null")]
    pub original_title: String,
    #[serde(default, deserialize_with = "text_or_null")]
    pub overview: String,
    #[serde(default, deserialize_with = "text_or_null")]
    pub release_date: String,
    #[serde(default)]
    pub popularity: f64,
    #[serde(default)]
    pub vote_average: f64,
    #[serde(default)]
    pub vote_count: i64,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub backdrop_path: Option<String>,
    /// Detail endpoint only.
    #[serde(default)]
    pub runtime: Option<i64>,
    /// Detail endpoint only.
    #[serde(default)]
    pub imdb_id: Option<String>,
    /// Detail endpoint only.
    #[serde(default)]
    pub genres: Option<Vec<Genre>>,
}

/// A TV show. Same split as [`Movie`]: `external_ids`, `genres` and `episode_run_time` come only
/// from `/tv/{id}`, which [`TmdbClient::tv`] appends `external_ids` to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TvShow {
    pub id: i64,
    #[serde(default, deserialize_with = "text_or_null")]
    pub name: String,
    #[serde(default, deserialize_with = "text_or_null")]
    pub original_name: String,
    #[serde(default, deserialize_with = "text_or_null")]
    pub overview: String,
    #[serde(default, deserialize_with = "text_or_null")]
    pub first_air_date: String,
    #[serde(default)]
    pub popularity: f64,
    #[serde(default)]
    pub vote_average: f64,
    #[serde(default)]
    pub vote_count: i64,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub backdrop_path: Option<String>,
    #[serde(default)]
    pub episode_run_time: Option<Vec<i64>>,
    #[serde(default)]
    pub genres: Option<Vec<Genre>>,
    #[serde(default)]
    pub external_ids: Option<ExternalIds>,
}

/// One film in a collection, as `/collection/{id}` lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionPart {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub poster_path: Option<String>,
}

/// A TMDB collection — a franchise, and the films in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub parts: Vec<CollectionPart>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Genre {
    pub id: i64,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternalIds {
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub tvdb_id: Option<i64>,
}

/// One episode of a season, as the season endpoint returns it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SeasonEpisode {
    pub episode_number: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub still_path: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse<T> {
    #[serde(default = "Vec::new")]
    results: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct SeasonResponse {
    #[serde(default)]
    episodes: Vec<SeasonEpisode>,
}

/// Which library a lookup is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Movie,
    Tv,
}

pub struct TmdbClient {
    http: reqwest::Client,
    token: String,
    base: String,
    timeout: Duration,
    /// `None` asks TMDB every time.
    cache: Option<StdMutex<ResponseCache>>,
    /// Arc structure is static per series, so the two-step episode-group resolution runs once per
    /// series per process. Failures are deliberately not cached, so a transient error retries.
    arc_cache: Mutex<HashMap<i64, Vec<SeriesArc>>>,
}

impl TmdbClient {
    pub fn new(token: impl Into<String>, http: reqwest::Client) -> Self {
        Self {
            http,
            token: token.into(),
            base: BASE.to_string(),
            timeout: REQUEST_TIMEOUT,
            cache: Some(StdMutex::new(ResponseCache::new())),
            arc_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Build from `TMDB_ACCESS_TOKEN`, as the old app reads it.
    pub fn from_env(http: reqwest::Client) -> Result<Self> {
        let token = std::env::var("TMDB_ACCESS_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or(TmdbError::MissingToken)?;
        Ok(Self::new(token, http))
    }

    /// Point the client at a different origin. For tests against a mock server.
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into().trim_end_matches('/').to_string();
        self
    }

    /// Give up on a call after `timeout` instead. For tests.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Ask TMDB every time instead of reusing answers.
    ///
    /// For background jobs: they come round to a title hours apart and are looking for what has
    /// changed. The old app's were not cached either, since Next caches only inside a request.
    pub fn without_cache(mut self) -> Self {
        self.cache = None;
        self
    }

    /// `GET` a path, reusing an answer from the last day.
    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.get_kept(path, DAY).await
    }

    /// `GET` a path, reusing an answer younger than the time it was kept for.
    ///
    /// Only an answer that succeeded and could be read is kept, so a failure is asked again.
    async fn get_kept<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        keep: Duration,
    ) -> Result<T> {
        if let Some(cache) = &self.cache {
            let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
            // Read by another type than the one it was stored for, it may not decode: ask then.
            if let Some(answer) = cache
                .get(path, Instant::now())
                .and_then(|body| serde_json::from_str(body).ok())
            {
                return Ok(answer);
            }
        }

        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .timeout(self.timeout)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            return Err(TmdbError::Http {
                status: status.as_u16(),
                path: path.to_string(),
            });
        }
        let body = response.text().await?;
        let answer = serde_json::from_str(&body).map_err(|e| TmdbError::Decode(e.to_string()))?;
        if let Some(cache) = &self.cache {
            cache.lock().unwrap_or_else(PoisonError::into_inner).insert(
                path,
                body,
                keep,
                Instant::now(),
            );
        }
        Ok(answer)
    }

    /// Best match for a movie title, or `None` when there is none.
    ///
    /// A failed lookup is `None` rather than an error, matching the old app: the enricher treats "no
    /// match" and "TMDB was unreachable" the same way, by leaving the item unenriched and trying
    /// again later.
    pub async fn search_movie(&self, title: &str, year: Option<i32>) -> Option<Movie> {
        let mut query = format!(
            "/search/movie?query={}&language=en-US&page=1",
            urlencode(title)
        );
        if let Some(year) = year {
            query.push_str(&format!("&year={year}"));
        }
        match self.get::<SearchResponse<Movie>>(&query).await {
            Ok(response) => response.results.into_iter().next(),
            Err(err) => {
                warn!(error = %err, "tmdb searchMovie failed");
                None
            }
        }
    }

    pub async fn search_tv(&self, title: &str, year: Option<i32>) -> Option<TvShow> {
        let mut query = format!(
            "/search/tv?query={}&language=en-US&page=1",
            urlencode(title)
        );
        if let Some(year) = year {
            query.push_str(&format!("&first_air_date_year={year}"));
        }
        match self.get::<SearchResponse<TvShow>>(&query).await {
            Ok(response) => response.results.into_iter().next(),
            Err(err) => {
                warn!(error = %err, "tmdb searchTV failed");
                None
            }
        }
    }

    /// Full movie details. Unlike the searches this propagates, because a caller asking for a known
    /// id wants to know the call failed.
    pub async fn movie(&self, tmdb_id: i64) -> Result<Movie> {
        self.get(&format!("/movie/{tmdb_id}?language=en-US")).await
    }

    pub async fn tv(&self, tmdb_id: i64) -> Result<TvShow> {
        self.get(&format!(
            "/tv/{tmdb_id}?language=en-US&append_to_response=external_ids"
        ))
        .await
    }

    /// Every film in a collection.
    ///
    /// An error rather than `None` on failure, unlike the old app wrapper: the caller records the reason
    /// on the collection row, and "TMDB was down" and "this collection was deleted" call for
    /// different things being written there.
    pub async fn collection(&self, collection_id: i64) -> Result<Collection> {
        self.get(&format!("/collection/{collection_id}?language=en-US"))
            .await
    }

    /// Episode numbers in a season, specials and malformed entries dropped.
    pub async fn season_episode_numbers(&self, tmdb_id: i64, season: i64) -> Result<Vec<i64>> {
        Ok(self
            .season_episodes(tmdb_id, season)
            .await?
            .into_iter()
            .map(|episode| episode.episode_number)
            .collect())
    }

    /// Every episode of a season in one call — used to backfill stills, titles and overviews for a
    /// whole season instead of one request per episode.
    pub async fn season_episodes(&self, tmdb_id: i64, season: i64) -> Result<Vec<SeasonEpisode>> {
        let response: SeasonResponse = self
            .get(&format!("/tv/{tmdb_id}/season/{season}?language=en-US"))
            .await?;
        Ok(response
            .episodes
            .into_iter()
            .filter(|episode| episode.episode_number > 0)
            .collect())
    }

    /// Every episode of a TMDB episode group, keyed `(season, episode)` in the **group's**
    /// numbering: season is the sub-group's `order`, episode its 1-based position. For a series
    /// whose files follow a group rather than TMDB's own seasons (`media_items.tmdb_episode_group`).
    pub async fn episode_group_episodes(
        &self,
        group_id: &str,
    ) -> Result<std::collections::HashMap<(i64, i64), SeasonEpisode>> {
        #[derive(Deserialize)]
        struct GroupEpisode {
            order: i64,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            still_path: Option<String>,
            #[serde(default)]
            overview: Option<String>,
        }
        #[derive(Deserialize)]
        struct Group {
            order: i64,
            #[serde(default)]
            episodes: Vec<GroupEpisode>,
        }
        #[derive(Deserialize)]
        struct Response {
            #[serde(default)]
            groups: Vec<Group>,
        }
        let response: Response = self
            .get(&format!(
                "/tv/episode_group/{}?language=en-US",
                urlencode(group_id)
            ))
            .await?;
        let mut episodes = std::collections::HashMap::new();
        for group in response.groups {
            for episode in group.episodes {
                let number = episode.order + 1;
                episodes.insert(
                    (group.order, number),
                    SeasonEpisode {
                        episode_number: number,
                        name: episode.name,
                        still_path: episode.still_path,
                        overview: episode.overview,
                    },
                );
            }
        }
        Ok(episodes)
    }

    /// Story arcs for a series, or an empty list when it has no type-5 grouping.
    ///
    /// Two calls: the groupings list, then the chosen group's detail. A failure of either is "no
    /// arcs" rather than an error, so the caller falls back to plain seasons — and is not cached,
    /// so a transient failure retries on the next call.
    pub async fn arcs(&self, tmdb_id: i64) -> Vec<SeriesArc> {
        if let Some(cached) = self.arc_cache.lock().await.get(&tmdb_id) {
            return cached.clone();
        }

        let groups: Value = match self.get(&format!("/tv/{tmdb_id}/episode_groups")).await {
            Ok(groups) => groups,
            Err(err) => {
                warn!(error = %err, tmdb_id, "tmdb episode_groups failed");
                return Vec::new();
            }
        };

        let Some(group_id) = select_arc_group(&groups) else {
            // A series with no arc grouping genuinely has no arcs, so that answer is worth caching.
            self.arc_cache.lock().await.insert(tmdb_id, Vec::new());
            return Vec::new();
        };

        let detail: Value = match self.get(&format!("/tv/episode_group/{group_id}")).await {
            Ok(detail) => detail,
            Err(err) => {
                warn!(error = %err, tmdb_id, "tmdb episode_group detail failed");
                return Vec::new();
            }
        };

        let arcs = flatten_arc_groups(&detail);
        self.arc_cache.lock().await.insert(tmdb_id, arcs.clone());
        arcs
    }

    /// Alternative titles, deduplicated and capped at 20. Empty on any failure.
    ///
    /// The two endpoints disagree on the key holding the list — movies use `titles`, TV uses
    /// `results` — which is the only reason this takes a media kind.
    pub async fn alternative_titles(&self, tmdb_id: i64, kind: MediaKind) -> Vec<String> {
        let (path, key) = match kind {
            MediaKind::Movie => (format!("/movie/{tmdb_id}/alternative_titles"), "titles"),
            MediaKind::Tv => (format!("/tv/{tmdb_id}/alternative_titles"), "results"),
        };
        let payload: Value = match self.get(&path).await {
            Ok(payload) => payload,
            Err(_) => return Vec::new(),
        };

        let mut seen = Vec::new();
        for entry in payload
            .get(key)
            .and_then(Value::as_array)
            .unwrap_or(&vec![])
        {
            let Some(title) = entry.get("title").and_then(Value::as_str) else {
                continue;
            };
            if title.is_empty() || seen.iter().any(|kept| kept == title) {
                continue;
            }
            seen.push(title.to_string());
            if seen.len() == 20 {
                break;
            }
        }
        seen
    }
}

/// A TMDB image URL for a poster path, or `None` when there is no image.
pub fn image_url(path: Option<&str>, size: ImageSize) -> Option<String> {
    let path = path?;
    Some(format!(
        "https://image.tmdb.org/t/p/{}{path}",
        size.as_str()
    ))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageSize {
    #[default]
    W342,
    W780,
    Original,
}

impl ImageSize {
    pub fn as_str(self) -> &'static str {
        match self {
            ImageSize::W342 => "w342",
            ImageSize::W780 => "w780",
            ImageSize::Original => "original",
        }
    }
}

/// Percent-encode a query-string value. TMDB titles carry spaces, ampersands and colons.
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_urls_are_built_only_when_there_is_a_path() {
        assert_eq!(
            image_url(Some("/abc.jpg"), ImageSize::W342).as_deref(),
            Some("https://image.tmdb.org/t/p/w342/abc.jpg")
        );
        assert_eq!(image_url(None, ImageSize::Original), None);
    }

    #[test]
    fn query_values_are_encoded() {
        assert_eq!(urlencode("one piece"), "one%20piece");
        assert_eq!(urlencode("Fate/Zero"), "Fate%2FZero");
        assert_eq!(urlencode("Ne Zha 2"), "Ne%20Zha%202");
    }
}

#[cfg(test)]
mod cache_times {
    use super::cache::{FIVE_MINUTES, HOUR};
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn each_call_is_kept_as_long_as_the_old_app_kept_it() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"id":1,"results":[],"total_results":0,"total_pages":1,"page":1}"#,
            ))
            .mount(&server)
            .await;
        let tmdb =
            TmdbClient::new("secret-token", reqwest::Client::new()).with_base_url(server.uri());
        tmdb.search("dune", SearchKind::Movie, 1).await.unwrap();
        tmdb.trending(TrendingCategory::Trending, 1).await.unwrap();
        tmdb.discover(false, None, "popularity", "desc", None, None, 1)
            .await
            .unwrap();
        tmdb.movie(1).await.unwrap();

        let cache = tmdb.cache.as_ref().unwrap().lock().unwrap();
        for (path, kept) in [
            (
                "/search/movie?query=dune&page=1&include_adult=false",
                FIVE_MINUTES,
            ),
            ("/trending/all/week?language=en-US&page=1", HOUR),
            (
                "/discover/movie?language=en-US&page=1&sort_by=popularity.desc&include_adult=false",
                HOUR,
            ),
            ("/movie/1?language=en-US", DAY),
        ] {
            assert_eq!(cache.kept_for(path), Some(kept), "{path}");
        }
    }
}
