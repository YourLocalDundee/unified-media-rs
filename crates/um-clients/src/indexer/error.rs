//! Error type for indexer clients.
//!
//! Convention for the whole workspace (Phase 1 sets it, later phases copy it): libraries return a
//! concrete `thiserror` enum, binaries use `anyhow` at the edges. Every variant here is something a
//! caller may want to count separately, which is why [`IndexerError::kind`] exists — metric labels
//! must be a small fixed set, never a formatted message.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum IndexerError {
    /// Non-2xx response. The old app reports exactly `HTTP {status}`; keep the same text so log
    /// greps written against either side line up.
    #[error("HTTP {0}")]
    Http(u16),

    #[error("request failed: {0}")]
    Transport(#[source] reqwest::Error),

    #[error("{label} timed out after {timeout_ms}ms")]
    Timeout { label: String, timeout_ms: u64 },

    #[error("invalid indexer url {url:?}: {source}")]
    InvalidUrl {
        url: String,
        #[source]
        source: url::ParseError,
    },

    /// The indexer row has no `torznab_url`, so there is nothing to query.
    #[error("indexer {0:?} has no torznab_url configured")]
    MissingUrl(String),

    #[error("XML parse error: {0}")]
    Xml(String),

    #[error("JSON parse error: {0}")]
    Json(String),

    /// Payload above the 5 MB cap — see `MAX_XML_BYTES` in the Torznab client.
    #[error("response too large: {0} bytes")]
    ResponseTooLarge(usize),

    #[error("FlareSolverr: {0}")]
    FlareSolverr(String),

    /// A `search_type` with no client yet. The registry returns this instead of silently
    /// falling through to Torznab for a search type that is known to be a native adapter.
    #[error("no client implementation for search_type {0:?}")]
    UnsupportedSearchType(String),
}

impl IndexerError {
    /// Stable, low-cardinality label for metrics.
    pub fn kind(&self) -> &'static str {
        match self {
            IndexerError::Http(_) => "http",
            IndexerError::Transport(_) => "transport",
            IndexerError::Timeout { .. } => "timeout",
            IndexerError::InvalidUrl { .. } => "invalid_url",
            IndexerError::MissingUrl(_) => "missing_url",
            IndexerError::Xml(_) => "xml",
            IndexerError::Json(_) => "json",
            IndexerError::ResponseTooLarge(_) => "too_large",
            IndexerError::FlareSolverr(_) => "flaresolverr",
            IndexerError::UnsupportedSearchType(_) => "unsupported",
        }
    }

    pub fn is_timeout(&self) -> bool {
        match self {
            IndexerError::Timeout { .. } => true,
            IndexerError::Transport(e) => e.is_timeout(),
            _ => false,
        }
    }
}

impl From<reqwest::Error> for IndexerError {
    fn from(e: reqwest::Error) -> Self {
        IndexerError::Transport(e)
    }
}

pub type Result<T> = std::result::Result<T, IndexerError>;
