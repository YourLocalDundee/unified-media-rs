//! Errors from a download client.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, DownloadError>;

#[derive(Debug, Error)]
pub enum DownloadError {
    /// Non-2xx from the client's API. The old app reports
    /// `qBittorrent {method} {path}: {status}`; the same three facts are kept here so a log grep
    /// works against either side.
    #[error("{method} {path}: {status}")]
    Http {
        method: &'static str,
        path: String,
        status: u16,
    },

    /// A JSON-RPC client (Transmission, Deluge) refused a call: a non-2xx status, or a 200 whose body
    /// says it failed. Worded as the old app words it.
    #[error("{client} {method}: {message}")]
    Rpc {
        client: &'static str,
        method: &'static str,
        message: String,
    },

    /// The client has no such operation here.
    #[error("{client} does not support {operation}")]
    Unsupported {
        client: &'static str,
        operation: &'static str,
    },

    /// `DOWNLOAD_CLIENT` names something other than `umt`, `transmission` or `deluge`.
    #[error("Unknown download client type: {0}")]
    UnknownClient(String),

    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),

    /// Credentials were rejected. Distinct from a transport failure because it will not fix itself
    /// on retry and should not feed a backoff.
    #[error("login failed: {0}")]
    Login(String),

    #[error("could not decode the response: {0}")]
    Decode(String),
}

impl DownloadError {
    /// Whether this is a refused RPC whose message contains any of `needles` (lowercase), ignoring
    /// case. The JSON-RPC clients say what went wrong only in words, so this is how a duplicate add
    /// or a lost session is told from a real failure.
    pub(super) fn rpc_mentions(&self, needles: &[&str]) -> bool {
        let Self::Rpc { .. } = self else {
            return false;
        };
        let message = self.to_string().to_lowercase();
        needles.iter().any(|needle| message.contains(needle))
    }
}
