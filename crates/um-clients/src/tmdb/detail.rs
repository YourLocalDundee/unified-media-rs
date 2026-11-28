//! The detail proxies behind `/api/tmdb/movie/{id}`, `/api/tmdb/tv/{id}` and
//! `/api/tmdb/tv/{id}/season/{n}`.
//!
//! These exist so a bearer token never reaches a browser: the page asks this server, this server
//! asks TMDB. What comes back is a **projection**, not TMDB's response — a curated subset with
//! camelCase names, which is what the UI binds to.
//!
//! Kept apart from the [`super::Movie`] and [`super::TvShow`] types the matcher uses. Those model
//! what the enricher reads; these model what a page renders, and folding the two together would
//! mean every field either side wants is carried by both. The reference draws the same line, with
//! its own `tmdbFetch` in each route file rather than a call into `lib/media-server/tmdb.ts`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Result, TmdbClient};

/// `/movie/{id}` as the movie page consumes it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MovieDetail {
    pub title: String,
    pub tagline: Option<String>,
    pub overview: Option<String>,
    #[serde(rename = "posterPath")]
    pub poster_path: Option<String>,
    #[serde(rename = "backdropPath")]
    pub backdrop_path: Option<String>,
    #[serde(rename = "releaseDate")]
    pub release_date: Option<String>,
    pub runtime: Option<i64>,
    /// TMDB's `{ id, name }` objects, passed through untouched.
    pub genres: Vec<Value>,
    #[serde(rename = "productionCompanies")]
    pub production_companies: Vec<Value>,
    pub budget: i64,
    pub revenue: i64,
    pub homepage: Option<String>,
    #[serde(rename = "originalLanguage")]
    pub original_language: Option<String>,
    #[serde(rename = "voteAverage")]
    pub vote_average: Option<f64>,
    #[serde(rename = "belongsToCollection")]
    pub belongs_to_collection: Option<Value>,
    #[serde(rename = "externalIds")]
    pub external_ids: MovieExternalIds,
    pub credits: Credits,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MovieExternalIds {
    pub imdb_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Credits {
    pub cast: Vec<CastMember>,
    pub crew: Vec<CrewMember>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CastMember {
    pub id: Option<i64>,
    pub name: Option<String>,
    pub character: Option<String>,
    #[serde(rename = "profilePath")]
    pub profile_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CrewMember {
    pub id: Option<i64>,
    pub name: Option<String>,
    pub job: Option<String>,
    pub department: Option<String>,
    #[serde(rename = "profilePath")]
    pub profile_path: Option<String>,
}

/// `/tv/{id}` as the show page consumes it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TvDetail {
    pub name: String,
    pub overview: Option<String>,
    #[serde(rename = "posterPath")]
    pub poster_path: Option<String>,
    #[serde(rename = "backdropPath")]
    pub backdrop_path: Option<String>,
    #[serde(rename = "firstAirDate")]
    pub first_air_date: Option<String>,
    pub status: Option<String>,
    pub networks: Vec<Value>,
    #[serde(rename = "numberOfSeasons")]
    pub number_of_seasons: Option<i64>,
    #[serde(rename = "numberOfEpisodes")]
    pub number_of_episodes: Option<i64>,
    pub genres: Vec<Value>,
    #[serde(rename = "episodeRunTime")]
    pub episode_run_time: Vec<i64>,
    pub homepage: Option<String>,
    #[serde(rename = "originalLanguage")]
    pub original_language: Option<String>,
    #[serde(rename = "voteAverage")]
    pub vote_average: Option<f64>,
    #[serde(rename = "externalIds")]
    pub external_ids: TvExternalIds,
    pub seasons: Vec<SeasonSummary>,
}

/// `tvdb_id` is a **number**, not a string — verified against the running reference, which answers
/// `121361` for Game of Thrones. Both keys keep TMDB's snake_case, because the route passes
/// `external_ids` through by key rather than renaming it the way it renames everything else.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TvExternalIds {
    pub tvdb_id: Option<i64>,
    pub imdb_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeasonSummary {
    pub id: Option<i64>,
    #[serde(rename = "seasonNumber")]
    pub season_number: Option<i64>,
    #[serde(rename = "episodeCount")]
    pub episode_count: Option<i64>,
    #[serde(rename = "airDate")]
    pub air_date: Option<String>,
    pub overview: Option<String>,
    pub name: Option<String>,
}

/// One episode as the season accordion renders it.
///
/// Richer than [`super::SeasonEpisode`], which the enricher uses: `id` is the React key, and
/// without the still, overview, runtime and rating every row renders blank.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EpisodeDetail {
    pub id: Option<i64>,
    #[serde(rename = "episodeNumber")]
    pub episode_number: i64,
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

// --- What TMDB actually sends -------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct RawMovie {
    #[serde(default)]
    title: String,
    #[serde(default)]
    tagline: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    runtime: Option<i64>,
    #[serde(default)]
    genres: Vec<Value>,
    #[serde(default)]
    production_companies: Vec<Value>,
    #[serde(default)]
    budget: i64,
    #[serde(default)]
    revenue: i64,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    belongs_to_collection: Option<Value>,
    #[serde(default)]
    external_ids: Option<RawExternalIds>,
    #[serde(default)]
    credits: Option<RawCredits>,
}

#[derive(Debug, Default, Deserialize)]
struct RawExternalIds {
    #[serde(default)]
    imdb_id: Option<String>,
    #[serde(default)]
    tvdb_id: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct RawCredits {
    #[serde(default)]
    cast: Vec<RawPerson>,
    #[serde(default)]
    crew: Vec<RawPerson>,
}

#[derive(Debug, Default, Deserialize)]
struct RawPerson {
    #[serde(default)]
    id: Option<i64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    character: Option<String>,
    #[serde(default)]
    job: Option<String>,
    #[serde(default)]
    department: Option<String>,
    #[serde(default)]
    profile_path: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawTv {
    #[serde(default)]
    name: String,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    networks: Vec<Value>,
    #[serde(default)]
    number_of_seasons: Option<i64>,
    #[serde(default)]
    number_of_episodes: Option<i64>,
    #[serde(default)]
    genres: Vec<Value>,
    #[serde(default)]
    episode_run_time: Vec<i64>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    external_ids: Option<RawExternalIds>,
    #[serde(default)]
    seasons: Vec<RawSeason>,
}

#[derive(Debug, Default, Deserialize)]
struct RawSeason {
    #[serde(default)]
    id: Option<i64>,
    #[serde(default)]
    season_number: Option<i64>,
    #[serde(default)]
    episode_count: Option<i64>,
    #[serde(default)]
    air_date: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawSeasonDetail {
    #[serde(default)]
    episodes: Vec<RawEpisode>,
}

#[derive(Debug, Default, Deserialize)]
struct RawEpisode {
    #[serde(default)]
    id: Option<i64>,
    #[serde(default)]
    episode_number: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
    #[serde(default)]
    still_path: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    runtime: Option<i64>,
    #[serde(default)]
    vote_average: Option<f64>,
}

impl TmdbClient {
    /// Movie details for the detail page, credits and IMDb id included.
    pub async fn movie_detail(&self, tmdb_id: i64) -> Result<MovieDetail> {
        let raw: RawMovie = self
            .get(&format!(
                "/movie/{tmdb_id}?append_to_response=credits,external_ids&language=en-US"
            ))
            .await?;
        let credits = raw.credits.unwrap_or_default();
        Ok(MovieDetail {
            title: raw.title,
            tagline: raw.tagline,
            overview: raw.overview,
            poster_path: raw.poster_path,
            backdrop_path: raw.backdrop_path,
            release_date: raw.release_date,
            runtime: raw.runtime,
            genres: raw.genres,
            production_companies: raw.production_companies,
            budget: raw.budget,
            revenue: raw.revenue,
            homepage: raw.homepage,
            original_language: raw.original_language,
            vote_average: raw.vote_average,
            belongs_to_collection: raw.belongs_to_collection,
            external_ids: MovieExternalIds {
                imdb_id: raw.external_ids.unwrap_or_default().imdb_id,
            },
            credits: Credits {
                cast: credits
                    .cast
                    .into_iter()
                    .map(|person| CastMember {
                        id: person.id,
                        name: person.name,
                        character: person.character,
                        profile_path: person.profile_path,
                    })
                    .collect(),
                crew: credits
                    .crew
                    .into_iter()
                    .map(|person| CrewMember {
                        id: person.id,
                        name: person.name,
                        job: person.job,
                        department: person.department,
                        profile_path: person.profile_path,
                    })
                    .collect(),
            },
        })
    }

    /// Show details for the detail page, with the season list the accordion is built from.
    pub async fn tv_detail(&self, tmdb_id: i64) -> Result<TvDetail> {
        let raw: RawTv = self
            .get(&format!(
                "/tv/{tmdb_id}?append_to_response=external_ids&language=en-US"
            ))
            .await?;
        let external = raw.external_ids.unwrap_or_default();
        Ok(TvDetail {
            name: raw.name,
            overview: raw.overview,
            poster_path: raw.poster_path,
            backdrop_path: raw.backdrop_path,
            first_air_date: raw.first_air_date,
            status: raw.status,
            networks: raw.networks,
            number_of_seasons: raw.number_of_seasons,
            number_of_episodes: raw.number_of_episodes,
            genres: raw.genres,
            episode_run_time: raw.episode_run_time,
            homepage: raw.homepage,
            original_language: raw.original_language,
            vote_average: raw.vote_average,
            external_ids: TvExternalIds {
                tvdb_id: external.tvdb_id,
                imdb_id: external.imdb_id,
            },
            seasons: raw
                .seasons
                .into_iter()
                .map(|season| SeasonSummary {
                    id: season.id,
                    season_number: season.season_number,
                    episode_count: season.episode_count,
                    air_date: season.air_date,
                    overview: season.overview,
                    name: season.name,
                })
                .collect(),
        })
    }

    /// Every episode of a season, with the fields the accordion renders.
    ///
    /// Episodes numbered 0 are dropped, which is the specials entry TMDB includes in some season
    /// listings and which has nothing to link to.
    pub async fn season_detail(&self, tmdb_id: i64, season: i64) -> Result<Vec<EpisodeDetail>> {
        let raw: RawSeasonDetail = self
            .get(&format!("/tv/{tmdb_id}/season/{season}?language=en-US"))
            .await?;
        Ok(raw
            .episodes
            .into_iter()
            .filter(|episode| episode.episode_number != 0)
            .map(|episode| EpisodeDetail {
                id: episode.id,
                episode_number: episode.episode_number,
                name: episode.name,
                air_date: episode.air_date,
                still_path: episode.still_path,
                overview: episode.overview,
                runtime: episode.runtime,
                vote_average: episode.vote_average,
            })
            .collect())
    }
}

impl TmdbClient {
    /// A title as the reference's TMDB detail *page* read it (`getMovieDetail` / `getTVDetail`,
    /// not the `/api/tmdb/*` routes): credits appended, the first 24 cast, the crew filtered to
    /// the jobs the page shows, and a show's seasons past season 0 in release order (by air date,
    /// undated last, then by number).
    pub async fn detail_page(&self, tv: bool, tmdb_id: i64) -> Result<Value> {
        let raw: Value = self
            .get(&format!(
                "/{}/{tmdb_id}?append_to_response=credits&language=en-US",
                if tv { "tv" } else { "movie" }
            ))
            .await?;
        let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let cast: Vec<Value> = raw["credits"]["cast"]
            .as_array()
            .map(|l| {
                l.iter()
                    .take(24)
                    .map(|c| serde_json::json!({ "id": c["id"], "name": c["name"], "character": c["character"], "profilePath": c["profile_path"] }))
                    .collect()
            })
            .unwrap_or_default();
        let jobs: &[&str] = if tv {
            &["Executive Producer", "Producer", "Creator"]
        } else {
            &["Director", "Producer", "Screenplay", "Writer"]
        };
        let crew: Vec<Value> = raw["credits"]["crew"]
            .as_array()
            .map(|l| {
                l.iter()
                    .filter(|c| c["job"].as_str().is_some_and(|j| jobs.contains(&j)))
                    .map(|c| serde_json::json!({ "id": c["id"], "name": c["name"], "job": c["job"], "department": c["department"] }))
                    .collect()
            })
            .unwrap_or_default();
        let mut out = serde_json::json!({
            "title": text(&raw, if tv { "name" } else { "title" }),
            "tagline": text(&raw, "tagline").filter(|t| !t.is_empty()),
            "overview": text(&raw, "overview").filter(|t| !t.is_empty()),
            "posterPath": raw["poster_path"],
            "backdropPath": raw["backdrop_path"],
            "genres": raw["genres"],
            "voteAverage": raw["vote_average"],
            "date": text(&raw, if tv { "first_air_date" } else { "release_date" }),
            "cast": cast,
            "crew": crew,
        });
        if tv {
            let mut seasons: Vec<Value> = raw["seasons"]
                .as_array()
                .map(|l| {
                    l.iter()
                        .filter(|s| s["season_number"].as_i64().unwrap_or(0) > 0)
                        .map(|s| serde_json::json!({
                            "id": s["id"], "seasonNumber": s["season_number"], "name": s["name"],
                            "episodeCount": s["episode_count"], "airDate": s["air_date"], "posterPath": s["poster_path"],
                        }))
                        .collect()
                })
                .unwrap_or_default();
            seasons.sort_by(|a, b| {
                let (x, y) = (
                    a["airDate"].as_str().filter(|d| !d.is_empty()),
                    b["airDate"].as_str().filter(|d| !d.is_empty()),
                );
                match (x, y) {
                    (Some(x), Some(y)) => x.cmp(y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => a["seasonNumber"].as_i64().cmp(&b["seasonNumber"].as_i64()),
                }
            });
            out["seasons"] = Value::Array(seasons);
            out["numberOfSeasons"] = raw["number_of_seasons"].clone();
            out["status"] = raw["status"].clone();
            out["networks"] = raw["networks"].clone();
        } else {
            out["runtime"] = raw["runtime"].clone();
        }
        Ok(out)
    }
}
