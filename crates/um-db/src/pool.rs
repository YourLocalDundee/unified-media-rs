use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::error::{DbError, Result};

/// Environment variable holding a full `sqlite://` URL. Takes precedence over [`DB_PATH_ENV`].
pub const DATABASE_URL_ENV: &str = "DATABASE_URL";
/// Environment variable holding a bare filesystem path, which is what the old app uses.
pub const DB_PATH_ENV: &str = "DB_PATH";
/// Same fallback the old app applies when `DB_PATH` is unset.
pub const DEFAULT_DB_PATH: &str = "./unified.db";

/// Orders titles by `um_rank::sort_key`. SQLite's own `NOCASE` knows only ASCII and puts every
/// accented letter after Z. Registered on each connection, so usable in run-time queries only:
/// the checked ones are prepared by a connection that has never heard of it.
pub const TITLE_COLLATION: &str = "TITLE";

/// How um-db opens the database.
///
/// The pragma defaults mirror `app/src/lib/db/index.ts` exactly, because the services share
/// one file with the still-running TS app during every phase of the conversion. In particular the
/// database is already in WAL mode; a connection that set `journal_mode = DELETE` would flip the
/// mode for every other process on the file.
#[derive(Debug, Clone)]
pub struct DbConfig {
    /// `sqlite://relative/path.db`, `sqlite:///absolute/path.db` or `sqlite::memory:`.
    pub url: String,
    pub max_connections: u32,
    pub min_connections: u32,
    /// How long to wait for a free pooled connection.
    pub acquire_timeout: Duration,
    /// How long SQLite waits for the single writer before returning SQLITE_BUSY.
    pub busy_timeout: Duration,
    pub create_if_missing: bool,
    pub read_only: bool,
    /// SQLite leaves foreign keys off per connection; the old app turns them on and so do we.
    pub foreign_keys: bool,
    /// Page cache in KiB, passed through as a negative `cache_size`.
    pub cache_size_kib: u32,
    /// `mmap_size` in bytes.
    pub mmap_size_bytes: u64,
}

impl Default for DbConfig {
    fn default() -> Self {
        Self {
            url: format!("sqlite://{DEFAULT_DB_PATH}"),
            // SQLite serializes writers regardless of pool size; the extra connections buy
            // concurrent reads under WAL, which is the workload the API and indexer services have.
            max_connections: 5,
            min_connections: 1,
            acquire_timeout: Duration::from_secs(10),
            busy_timeout: Duration::from_secs(5),
            create_if_missing: false,
            read_only: false,
            foreign_keys: true,
            cache_size_kib: 16_000,
            mmap_size_bytes: 268_435_456,
        }
    }
}

impl DbConfig {
    /// Point at a database file. Non-URL paths are wrapped, so `/data/unified.db` works.
    pub fn from_path(path: impl AsRef<str>) -> Self {
        Self {
            url: to_sqlite_url(path.as_ref()),
            ..Self::default()
        }
    }

    /// Read the location from the environment: `DATABASE_URL`, else `DB_PATH`, else
    /// [`DEFAULT_DB_PATH`]. Only the location comes from the environment; everything else stays at
    /// the defaults above unless the caller overrides it.
    pub fn from_env() -> Self {
        if let Ok(url) = std::env::var(DATABASE_URL_ENV) {
            if !url.trim().is_empty() {
                return Self {
                    url: to_sqlite_url(&url),
                    ..Self::default()
                };
            }
        }
        match std::env::var(DB_PATH_ENV) {
            Ok(path) if !path.trim().is_empty() => Self::from_path(path),
            _ => Self::default(),
        }
    }

    /// Create the file if it is not there yet. Off by default so a typo in a path cannot silently
    /// produce an empty database next to the real one.
    pub fn create_if_missing(mut self, yes: bool) -> Self {
        self.create_if_missing = yes;
        self
    }

    /// Open read-only. Useful for anything that only reports on the database.
    pub fn read_only(mut self, yes: bool) -> Self {
        self.read_only = yes;
        self
    }

    pub fn max_connections(mut self, n: u32) -> Self {
        self.max_connections = n;
        self
    }

    fn connect_options(&self) -> Result<SqliteConnectOptions> {
        let opts = SqliteConnectOptions::from_str(&self.url).map_err(|source| {
            DbError::InvalidLocation {
                location: self.url.clone(),
                source,
            }
        })?;
        let opts = opts
            .create_if_missing(self.create_if_missing)
            .read_only(self.read_only)
            .foreign_keys(self.foreign_keys)
            // Durable under WAL: a crash can lose the last transaction, never corrupt the file.
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(self.busy_timeout)
            .collation(TITLE_COLLATION, |a, b| {
                um_rank::sort_key(a).cmp(&um_rank::sort_key(b))
            })
            .pragma("cache_size", format!("-{}", self.cache_size_kib))
            .pragma("mmap_size", self.mmap_size_bytes.to_string());

        // Setting the journal mode is itself a write, so a read-only connection cannot do it: the
        // handshake fails with "attempt to write a readonly database" before the first query. A
        // reader takes the mode the owning process already set, which is what it wants anyway —
        // changing the journal mode of a database another process owns is never right.
        Ok(if self.read_only {
            opts
        } else {
            opts.journal_mode(SqliteJournalMode::Wal)
        })
    }
}

/// Turn a bare filesystem path into a `sqlite:` URL, leaving anything that already looks like one
/// alone.
fn to_sqlite_url(location: &str) -> String {
    let trimmed = location.trim();
    if trimmed.starts_with("sqlite:") {
        trimmed.to_string()
    } else {
        format!("sqlite://{trimmed}")
    }
}

/// Open a pool with the given configuration and verify it can actually talk to the database.
///
/// The pool is lazy, so without the probe a bad path surfaces at the first query instead of at
/// startup.
pub async fn connect(config: &DbConfig) -> Result<SqlitePool> {
    let pool = SqlitePoolOptions::new()
        .max_connections(config.max_connections)
        .min_connections(config.min_connections)
        .acquire_timeout(config.acquire_timeout)
        .connect_with(config.connect_options()?)
        .await?;

    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await?;
    tracing::info!(url = %config.url, journal_mode = %journal, "database pool ready");

    Ok(pool)
}

/// Convenience wrapper for `connect(&DbConfig::from_env())`.
pub async fn connect_from_env() -> Result<SqlitePool> {
    connect(&DbConfig::from_env()).await
}
