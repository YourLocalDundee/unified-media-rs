//! A migrated throwaway database, for this crate's tests and for every other lane's.
//!
//! Enable the `testing` feature to get at it:
//!
//! ```toml
//! [dev-dependencies]
//! um-db = { workspace = true, features = ["testing"] }
//! ```
//!
//! It is a real file in a temp directory rather than `sqlite::memory:`, so WAL, `busy_timeout` and
//! multi-connection behaviour match production instead of being silently ignored.

use sqlx::SqlitePool;
use tempfile::TempDir;

use crate::error::Result;
use crate::pool::{connect, DbConfig};

/// A migrated SQLite database that deletes itself when dropped.
pub struct TestDb {
    pool: SqlitePool,
    // Field order matters: the pool must drop before the directory it lives in.
    _dir: TempDir,
}

impl TestDb {
    /// Create an empty database with the baseline schema applied.
    pub async fn new() -> Result<Self> {
        let dir = tempfile::tempdir().expect("failed to create temp dir for test database");
        let path = dir.path().join("unified.db");
        let config = DbConfig::from_path(path.to_string_lossy().as_ref())
            .create_if_missing(true)
            .max_connections(4);
        let pool = connect(&config).await?;
        crate::migrate::run(&pool).await?;
        Ok(Self { pool, _dir: dir })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

impl std::ops::Deref for TestDb {
    type Target = SqlitePool;

    fn deref(&self) -> &Self::Target {
        &self.pool
    }
}
