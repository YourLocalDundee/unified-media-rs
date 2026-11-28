//! Trakt list items.
//!
//! One endpoint: whatever list URL the user configured, which is a watchlist or a custom list. Trakt
//! returns each entry with the ids of every service it knows the title on, so the TMDB id arrives
//! directly and nothing has to be searched for.
//!
//! Authentication is a client id in a header, kept in `app_settings` rather than the environment so
//! it can be set from the admin page.

use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

/// A list nobody is watching should not hold the sync open.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

pub type Result<T> = std::result::Result<T, TraktError>;

#[derive(Debug, Error)]
pub enum TraktError {
    #[error("Trakt HTTP {0}")]
    Http(u16),

    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("Trakt response was not a list")]
    NotAList,

    /// The client id is empty. A distinct error because it is a configuration gap the admin page can
    /// close, not something that will fix itself on retry.
    #[error("Trakt client id not configured (set trakt_client_id in settings)")]
    MissingClientId,
}

/// One title from a list, already resolved to TMDB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListEntry {
    pub tmdb_id: i64,
    /// `movie` or `tv`.
    pub media_type: &'static str,
}

#[derive(Debug, Default, Deserialize)]
struct RawIds {
    tmdb: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct RawTitle {
    ids: Option<RawIds>,
}

/// A list entry. Which of the two fields is filled is what says whether it is a film or a show.
#[derive(Debug, Default, Deserialize)]
struct RawEntry {
    movie: Option<RawTitle>,
    show: Option<RawTitle>,
}

/// Pull the TMDB ids out of a list response.
///
/// An entry with neither a movie nor a show TMDB id is skipped: Trakt lists can hold episodes and
/// people, and a list that mixes them should still contribute the titles it does have.
pub fn parse_list(body: &str) -> Result<Vec<ListEntry>> {
    let entries: Vec<RawEntry> = serde_json::from_str(body).map_err(|_| TraktError::NotAList)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| {
            let tmdb = |title: Option<RawTitle>| title.and_then(|t| t.ids).and_then(|ids| ids.tmdb);
            // Movie first, matching the old app: an entry carrying both is a film.
            if let Some(tmdb_id) = tmdb(entry.movie) {
                Some(ListEntry {
                    tmdb_id,
                    media_type: "movie",
                })
            } else {
                tmdb(entry.show).map(|tmdb_id| ListEntry {
                    tmdb_id,
                    media_type: "tv",
                })
            }
        })
        .collect())
}

/// Reads Trakt lists.
pub struct TraktClient {
    http: reqwest::Client,
    client_id: String,
}

impl TraktClient {
    pub fn new(client_id: impl Into<String>, http: reqwest::Client) -> Self {
        Self {
            http,
            client_id: client_id.into(),
        }
    }

    /// Fetch a list by its items URL.
    pub async fn list(&self, url: &str) -> Result<Vec<ListEntry>> {
        if self.client_id.trim().is_empty() {
            return Err(TraktError::MissingClientId);
        }
        let response = self
            .http
            .get(url)
            .timeout(FETCH_TIMEOUT)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("trakt-api-version", "2")
            .header("trakt-api-key", &self.client_id)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            return Err(TraktError::Http(status.as_u16()));
        }
        parse_list(&response.text().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn films_and_shows_come_back_with_their_tmdb_ids() {
        let body = r#"[
            {"type":"movie","movie":{"ids":{"trakt":1,"tmdb":329865}}},
            {"type":"show","show":{"ids":{"trakt":2,"tmdb":1399}}}
        ]"#;
        assert_eq!(
            parse_list(body).expect("parse"),
            [
                ListEntry {
                    tmdb_id: 329865,
                    media_type: "movie"
                },
                ListEntry {
                    tmdb_id: 1399,
                    media_type: "tv"
                },
            ]
        );
    }

    #[test]
    fn an_entry_with_no_tmdb_id_is_skipped_rather_than_failing_the_list() {
        // Trakt lists can hold episodes and people; a mixed list still contributes its titles.
        let body = r#"[
            {"type":"person","person":{"ids":{"trakt":3}}},
            {"type":"movie","movie":{"ids":{"imdb":"tt0000000"}}},
            {"type":"movie","movie":{"ids":{"tmdb":329865}}}
        ]"#;
        let entries = parse_list(body).expect("parse");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tmdb_id, 329865);
    }

    #[test]
    fn a_response_that_is_not_a_list_is_an_error() {
        assert!(matches!(
            parse_list(r#"{"error":"nope"}"#),
            Err(TraktError::NotAList)
        ));
        assert!(matches!(parse_list("not json"), Err(TraktError::NotAList)));
    }

    #[test]
    fn an_empty_list_is_an_empty_result() {
        assert!(parse_list("[]").expect("parse").is_empty());
    }
}
