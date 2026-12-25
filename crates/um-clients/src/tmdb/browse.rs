//! The browse feeds: paginated search, the trending/popular/top-rated lists, and collection
//! search.
//!
//! Everything here answers with [`SearchPage`], one normalized shape over endpoints that return
//! three different ones. That normalization is the reference's (`mapMovie`/`mapTV` in
//! `src/lib/media-server/tmdb.ts`) and the field names are the JSON the browse UI already
//! consumes, so they are camelCase on the wire while the detail proxies stay snake_case — a split
//! inherited from the old app, not introduced here.

use serde::{Deserialize, Serialize};

use super::cache::{FIVE_MINUTES, HOUR};
use super::{text_or_null, urlencode, Result, TmdbClient};

/// One row of a browse feed, normalized across `/search/movie`, `/search/tv` and the trending
/// endpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    #[serde(rename = "tmdbId")]
    pub tmdb_id: i64,
    /// `movie` or `tv` — TMDB's vocabulary, not `media_items`', where a show is `series`.
    #[serde(rename = "mediaType")]
    pub media_type: String,
    pub title: String,
    pub year: Option<i64>,
    pub overview: String,
    #[serde(rename = "posterPath")]
    pub poster_path: Option<String>,
    #[serde(rename = "backdropPath")]
    pub backdrop_path: Option<String>,
    pub rating: Option<f64>,
    pub popularity: Option<f64>,
    #[serde(rename = "voteCount")]
    pub vote_count: Option<i64>,
}

/// A page of a browse feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchPage {
    pub results: Vec<SearchResult>,
    #[serde(rename = "totalResults")]
    pub total_results: i64,
    #[serde(rename = "totalPages")]
    pub total_pages: i64,
    pub page: i64,
}

/// A collection as `/search/collection` lists it.
///
/// Snake_case `poster_path`, unlike [`SearchResult`]'s `posterPath`. That is the reference's
/// shape — `searchCollections` passes the TMDB field through untouched — and the UI reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionSearchResult {
    pub id: i64,
    pub name: String,
    pub poster_path: Option<String>,
}

/// Which of the two searches to run, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Movie,
    Tv,
    All,
}

impl SearchKind {
    /// Parse the `type` query parameter. Anything unrecognized is `All`, which is the default the
    /// reference falls back to by casting rather than validating.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "movie" => Self::Movie,
            "tv" => Self::Tv,
            _ => Self::All,
        }
    }
}

/// A trending/popular/top-rated feed.
///
/// Seven variants, of which `/api/tmdb/trending` reaches only five: its own allowlist omits
/// [`TrendingCategory::TrendingMovies`] and [`TrendingCategory::TrendingTv`], so a request for
/// either silently falls back to [`TrendingCategory::Trending`]. That is the reference's
/// behaviour and [`TrendingCategory::parse_route_param`] reproduces it deliberately; the two
/// missing variants stay here because they are reachable from other callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrendingCategory {
    Trending,
    TrendingMovies,
    TrendingTv,
    PopularMovies,
    PopularTv,
    TopRatedMovies,
    TopRatedTv,
}

impl TrendingCategory {
    fn endpoint(self) -> &'static str {
        match self {
            Self::Trending => "/trending/all/week",
            Self::TrendingMovies => "/trending/movie/week",
            Self::TrendingTv => "/trending/tv/week",
            Self::PopularMovies => "/movie/popular",
            Self::PopularTv => "/tv/popular",
            Self::TopRatedMovies => "/movie/top_rated",
            Self::TopRatedTv => "/tv/top_rated",
        }
    }

    /// Whether every row of this feed is a TV show regardless of what `media_type` says.
    ///
    /// The single-type endpoints do not set `media_type` at all, so it is the category that
    /// decides. `/trending/all/week` is the only feed that mixes the two and labels each row.
    fn is_tv(self) -> bool {
        matches!(self, Self::PopularTv | Self::TopRatedTv | Self::TrendingTv)
    }

    /// The `category` query parameter as `/api/tmdb/trending` reads it.
    ///
    /// Deliberately narrower than the enum: `trending-movies` and `trending-tv` are *not*
    /// accepted, and fall back to `trending` along with every other unrecognized value. Widening
    /// this to the full set would be a behaviour change against the reference, not a bug fix —
    /// the two feeds become unreachable through this route, quietly, and callers that ask for
    /// them get the mixed feed instead.
    pub fn parse_route_param(raw: &str) -> Self {
        match raw {
            "popular-movies" => Self::PopularMovies,
            "popular-tv" => Self::PopularTv,
            "top-rated-movies" => Self::TopRatedMovies,
            "top-rated-tv" => Self::TopRatedTv,
            _ => Self::Trending,
        }
    }
}

/// A raw row of any of the list endpoints.
///
/// One permissive struct rather than a movie and a TV variant, because `/trending/all/week`
/// returns both in the same array and the mapping decides which it is from `media_type` plus the
/// category. Every field is optional: a movie row carries `title`/`release_date` and a show row
/// `name`/`first_air_date`, and neither carries the other's.
#[derive(Debug, Default, Deserialize)]
struct ListItem {
    id: i64,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default, deserialize_with = "text_or_null")]
    overview: String,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    vote_count: Option<i64>,
    #[serde(default)]
    popularity: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct ListResponse {
    #[serde(default)]
    results: Vec<ListItem>,
    #[serde(default)]
    total_results: i64,
    #[serde(default)]
    total_pages: i64,
    #[serde(default)]
    page: i64,
}

#[derive(Debug, Default, Deserialize)]
struct CollectionSearchResponse {
    #[serde(default)]
    results: Vec<CollectionSearchResult>,
}

impl ListItem {
    fn into_movie(self) -> SearchResult {
        let year = parse_year(self.release_date.as_deref());
        SearchResult {
            tmdb_id: self.id,
            media_type: "movie".to_string(),
            title: self.title.unwrap_or_default(),
            year,
            overview: self.overview,
            poster_path: self.poster_path,
            backdrop_path: self.backdrop_path,
            rating: self.vote_average,
            popularity: self.popularity,
            vote_count: self.vote_count,
        }
    }

    fn into_tv(self) -> SearchResult {
        let year = parse_year(self.first_air_date.as_deref());
        SearchResult {
            tmdb_id: self.id,
            media_type: "tv".to_string(),
            title: self.name.unwrap_or_default(),
            year,
            overview: self.overview,
            poster_path: self.poster_path,
            backdrop_path: self.backdrop_path,
            rating: self.vote_average,
            popularity: self.popularity,
            vote_count: self.vote_count,
        }
    }
}

/// The year out of a TMDB date, or `None` when there is not one.
///
/// TMDB dates are `YYYY-MM-DD`, but a title with no release date carries `""` rather than null, so
/// this has to answer `None` for a short or non-numeric value rather than assume four digits.
fn parse_year(date: Option<&str>) -> Option<i64> {
    let head: String = date?.chars().take(4).collect();
    // Mirrors `parseInt`, which takes the leading digits and ignores the rest: a stray `1997?`
    // would parse there, and answering None here instead would be a difference nothing needs.
    let digits: String = head.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

impl TmdbClient {
    /// Search movies, shows, or both.
    ///
    /// `All` fetches **both** types at the requested page and interleaves them. Fetching page 1 of
    /// the second type regardless of `page` was a bug on the old app (A2-001): every Next click
    /// re-rendered the same shows under advancing movies. When one type runs out of pages first,
    /// TMDB answers an empty list for it and the merge degrades to the other type's rows.
    pub async fn search(&self, query: &str, kind: SearchKind, page: i64) -> Result<SearchPage> {
        match kind {
            SearchKind::Movie => {
                let response = self.search_page("/search/movie", query, page).await?;
                Ok(SearchPage {
                    results: response
                        .results
                        .into_iter()
                        .map(ListItem::into_movie)
                        .collect(),
                    total_results: response.total_results,
                    total_pages: response.total_pages,
                    page: response.page,
                })
            }
            SearchKind::Tv => {
                let response = self.search_page("/search/tv", query, page).await?;
                Ok(SearchPage {
                    results: response
                        .results
                        .into_iter()
                        .map(ListItem::into_tv)
                        .collect(),
                    total_results: response.total_results,
                    total_pages: response.total_pages,
                    page: response.page,
                })
            }
            SearchKind::All => {
                let (movies, shows) = tokio::try_join!(
                    self.search_page("/search/movie", query, page),
                    self.search_page("/search/tv", query, page),
                )?;

                let movies_total = movies.total_results;
                let shows_total = shows.total_results;
                let movie_pages = movies.total_pages;
                let show_pages = shows.total_pages;

                let mut movie_rows = movies.results.into_iter().map(ListItem::into_movie);
                let mut show_rows = shows.results.into_iter().map(ListItem::into_tv);
                let mut results = Vec::new();
                loop {
                    let movie = movie_rows.next();
                    let show = show_rows.next();
                    if movie.is_none() && show.is_none() {
                        break;
                    }
                    results.extend(movie);
                    results.extend(show);
                }

                Ok(SearchPage {
                    results,
                    total_results: movies_total + shows_total,
                    // The combined feed has rows through whichever type paginates furthest.
                    total_pages: movie_pages.max(show_pages),
                    // The requested page, not either response's: they can disagree once one type
                    // has run out.
                    page,
                })
            }
        }
    }

    async fn search_page(&self, endpoint: &str, query: &str, page: i64) -> Result<ListResponse> {
        self.get_kept(
            &format!(
                "{endpoint}?query={}&page={page}&include_adult=false",
                urlencode(query)
            ),
            FIVE_MINUTES,
        )
        .await
    }

    /// TMDB Discover for one type, the reference's `discoverTMDB`: `sort` is `popularity`,
    /// `rating`, `date`, `title` or `votes`, `dir` is `asc` or `desc`. A rating sort high-first
    /// gets a vote-count floor so a single 10.0 vote cannot top the list.
    #[allow(clippy::too_many_arguments)]
    pub async fn discover(
        &self,
        tv: bool,
        genre: Option<i64>,
        sort: &str,
        dir: &str,
        year: Option<i64>,
        min_rating: Option<i64>,
        page: i64,
    ) -> Result<SearchPage> {
        let date_field = if tv {
            "first_air_date"
        } else {
            "primary_release_date"
        };
        let field = match sort {
            "rating" => "vote_average",
            "date" => date_field,
            "title" => "original_title",
            "votes" => "vote_count",
            _ => "popularity",
        };
        let dir = if dir == "asc" { "asc" } else { "desc" };
        let mut query = format!(
            "/discover/{}?language=en-US&page={page}&sort_by={field}.{dir}&include_adult=false",
            if tv { "tv" } else { "movie" }
        );
        if let Some(genre) = genre {
            query.push_str(&format!("&with_genres={genre}"));
        }
        if let Some(year) = year {
            query.push_str(&format!(
                "&{}={year}",
                if tv {
                    "first_air_date_year"
                } else {
                    "primary_release_year"
                }
            ));
        }
        if sort == "rating" && dir == "desc" {
            query.push_str(if tv {
                "&vote_count.gte=50"
            } else {
                "&vote_count.gte=100"
            });
        }
        if let Some(min) = min_rating.filter(|m| *m > 0) {
            query.push_str(&format!("&vote_average.gte={min}"));
        }
        let response: ListResponse = self.get_kept(&query, HOUR).await?;
        Ok(SearchPage {
            results: response
                .results
                .into_iter()
                .map(|item| {
                    if tv {
                        item.into_tv()
                    } else {
                        item.into_movie()
                    }
                })
                .collect(),
            total_results: response.total_results,
            total_pages: response.total_pages,
            page: response.page,
        })
    }

    /// A type's genres as `(id, name)`; empty when TMDB cannot be reached.
    pub async fn genres(&self, tv: bool) -> Vec<(i64, String)> {
        #[derive(Deserialize)]
        struct Genre {
            id: i64,
            #[serde(default)]
            name: String,
        }
        #[derive(Deserialize)]
        struct Genres {
            #[serde(default)]
            genres: Vec<Genre>,
        }
        match self
            .get::<Genres>(&format!(
                "/genre/{}/list?language=en-US",
                if tv { "tv" } else { "movie" }
            ))
            .await
        {
            Ok(list) => list.genres.into_iter().map(|g| (g.id, g.name)).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// A trending, popular or top-rated feed.
    pub async fn trending(&self, category: TrendingCategory, page: i64) -> Result<SearchPage> {
        let response: ListResponse = self
            .get_kept(
                &format!("{}?language=en-US&page={page}", category.endpoint()),
                HOUR,
            )
            .await?;

        let is_tv = category.is_tv();
        let results = response
            .results
            .into_iter()
            // People come back from `/trending/all/week` and there is nothing to render for them.
            .filter(|item| item.media_type.as_deref() != Some("person"))
            .map(|item| {
                let tv = is_tv || item.media_type.as_deref() == Some("tv");
                if tv {
                    item.into_tv()
                } else {
                    item.into_movie()
                }
            })
            .collect();

        Ok(SearchPage {
            results,
            total_results: response.total_results,
            total_pages: response.total_pages,
            page: response.page,
        })
    }

    /// Collections matching a title.
    ///
    /// An empty list on failure rather than an error, which is the reference's choice: the
    /// collection picker is an optional enrichment on a form that still works without it.
    pub async fn search_collections(&self, query: &str) -> Vec<CollectionSearchResult> {
        let path = format!(
            "/search/collection?query={}&language=en-US",
            urlencode(query)
        );
        match self.get::<CollectionSearchResponse>(&path).await {
            Ok(response) => response.results,
            Err(err) => {
                tracing::warn!(error = %err, "tmdb searchCollections failed");
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn year_comes_off_the_front_of_a_date() {
        assert_eq!(parse_year(Some("1997-06-30")), Some(1997));
        assert_eq!(parse_year(Some("2026")), Some(2026));
    }

    #[test]
    fn a_missing_date_has_no_year() {
        // TMDB sends "" rather than null for an unreleased title, and the field is absent
        // entirely on some rows.
        assert_eq!(parse_year(Some("")), None);
        assert_eq!(parse_year(None), None);
        assert_eq!(parse_year(Some("unknown")), None);
    }

    #[test]
    fn trending_route_param_narrows_to_five_categories() {
        assert_eq!(
            TrendingCategory::parse_route_param("popular-tv"),
            TrendingCategory::PopularTv
        );
        // The quirk: both of these are real categories the client can reach, and neither is
        // reachable through the route.
        assert_eq!(
            TrendingCategory::parse_route_param("trending-movies"),
            TrendingCategory::Trending
        );
        assert_eq!(
            TrendingCategory::parse_route_param("trending-tv"),
            TrendingCategory::Trending
        );
        assert_eq!(
            TrendingCategory::parse_route_param("nonsense"),
            TrendingCategory::Trending
        );
    }
}
