//! Open Library: the book catalog the Books page searches, as TMDB is for movies and shows.
//!
//! Free and keyless. Open Library asks automated clients to name themselves in the User-Agent,
//! which is done with the app's name only.

use serde::{Deserialize, Serialize};
use thiserror::Error;

const BASE: &str = "https://openlibrary.org";
const USER_AGENT: &str = "UnifiedMedia/1.0 (self-hosted media server)";

#[derive(Debug, Error)]
pub enum OpenLibraryError {
    #[error("Open Library {0}")]
    Http(u16),
    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),
}

pub type Result<T> = std::result::Result<T, OpenLibraryError>;

/// One work (a book, across all its editions) from a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookHit {
    /// The work id without its `/works/` prefix, e.g. `OL45883W`.
    pub work_key: String,
    pub title: String,
    /// The first credited author, which is what release names carry.
    pub author: Option<String>,
    pub year: Option<i64>,
    pub cover_id: Option<i64>,
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    docs: Vec<Doc>,
}

#[derive(Deserialize)]
struct Doc {
    #[serde(default)]
    key: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    author_name: Vec<String>,
    #[serde(default)]
    first_publish_year: Option<i64>,
    #[serde(default)]
    cover_i: Option<i64>,
}

fn hits(response: SearchResponse) -> Vec<BookHit> {
    response
        .docs
        .into_iter()
        .filter_map(|doc| {
            let work_key = doc.key.strip_prefix("/works/")?.to_string();
            if work_key.is_empty() || doc.title.trim().is_empty() {
                return None;
            }
            Some(BookHit {
                work_key,
                title: doc.title.trim().to_string(),
                author: doc.author_name.into_iter().next(),
                year: doc.first_publish_year,
                cover_id: doc.cover_i,
            })
        })
        .collect()
}

#[derive(Clone)]
pub struct OpenLibraryClient {
    http: reqwest::Client,
    base: String,
}

impl Default for OpenLibraryClient {
    fn default() -> Self {
        Self::new(BASE)
    }
}

impl OpenLibraryClient {
    pub fn new(base: &str) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
        }
    }

    /// Up to 24 works matching `query` (a title, an author, or both).
    pub async fn search(&self, query: &str) -> Result<Vec<BookHit>> {
        let response = self
            .http
            .get(format!("{}/search.json", self.base))
            .query(&[
                ("q", query),
                ("fields", "key,title,author_name,first_publish_year,cover_i"),
                ("limit", "24"),
            ])
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(OpenLibraryError::Http(status.as_u16()));
        }
        Ok(hits(response.json::<SearchResponse>().await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_page_becomes_works() {
        let body = r#"{"numFound":2,"docs":[
            {"key":"/works/OL45883W","title":"The Hobbit","author_name":["J.R.R. Tolkien","Someone Else"],"first_publish_year":1937,"cover_i":6979861},
            {"key":"/works/OL1W","title":"  "},
            {"key":"/books/OL2M","title":"An edition, not a work"},
            {"key":"/works/OL3W","title":"No author"}
        ]}"#;
        let found = hits(serde_json::from_str(body).expect("json"));
        assert_eq!(
            found,
            [
                BookHit {
                    work_key: "OL45883W".into(),
                    title: "The Hobbit".into(),
                    author: Some("J.R.R. Tolkien".into()),
                    year: Some(1937),
                    cover_id: Some(6979861),
                },
                BookHit {
                    work_key: "OL3W".into(),
                    title: "No author".into(),
                    author: None,
                    year: None,
                    cover_id: None,
                },
            ]
        );
    }
}
