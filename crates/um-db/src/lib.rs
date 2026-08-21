//! Database access for the unified-media Rust services.
//!
//! One database, one schema. The TypeScript app is still the writer of record while the
//! conversion runs, so everything here is built to share a file with a live Node process:
//!
//! * WAL journal mode and the same pragmas the TS app sets, so no connection flips a mode
//!   underneath the other process.
//! * `busy_timeout` rather than assuming exclusive access — SQLite still allows only one writer.
//! * Migrations are additive and `IF NOT EXISTS`; the baseline is the production schema verbatim.
//!
//! ```no_run
//! # async fn example() -> Result<(), um_db::DbError> {
//! let pool = um_db::connect(&um_db::DbConfig::from_path("/data/unified.db")).await?;
//! um_db::migrate::assert_up_to_date(&pool).await?;
//! let indexers = um_db::queries::indexers::searchable(&pool, 1_700_000_000_000).await?;
//! # Ok(())
//! # }
//! ```

pub mod error;
pub mod migrate;
pub mod pool;
pub mod queries;
pub mod writes;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests;

pub use error::{DbError, Result};
pub use pool::{connect, connect_from_env, DbConfig};
pub use sqlx::SqlitePool;
