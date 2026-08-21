//! Errors from a download client.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, DownloadError>;

#[derive(Debug, Error)]
pub enum DownloadError {
    /// Non-2xx from the client's API. The TS side reports
    /// `qBittorrent {method} {path}: {status}`; the same three facts are kept here so a log grep
    /// still works after cutover.
    #[error("{method} {path}: {status}")]
    Http {
        method: &'static str,
        path: String,
        status: u16,
    },

    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),

    /// Credentials were rejected. Distinct from a transport failure because it will not fix itself
    /// on retry and should not feed a backoff.
    #[error("login failed: {0}")]
    Login(String),

    #[error("could not decode the response: {0}")]
    Decode(String),
}
