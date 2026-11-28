use sqlx::migrate::Migrator;
use sqlx::SqlitePool;

use crate::error::{DbError, Result};

/// The workspace migration set, compiled in from `migrations/` at the repository root.
///
/// There is exactly one migration today: the baseline, which is the production schema verbatim.
/// Every statement in it is `IF NOT EXISTS`, so applying it to the existing production database
/// records the baseline as applied without touching a single table.
pub static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// Apply any migrations the database has not seen yet.
pub async fn run(pool: &SqlitePool) -> Result<()> {
    MIGRATOR.run(pool).await?;
    tracing::info!(count = MIGRATOR.migrations.len(), "migrations applied");
    Ok(())
}

/// Fail if the database is behind the migration set, without changing anything.
///
/// This is the check a service should run at startup while the old app still owns schema changes:
/// it refuses to serve against an unexpected schema instead of migrating a database another
/// process is using.
pub async fn assert_up_to_date(pool: &SqlitePool) -> Result<()> {
    // A database that has never been migrated has no _sqlx_migrations table at all, which is the
    // state the production database is in right now. Treat that as "nothing applied".
    let applied: Vec<i64> = sqlx::query_scalar(
        "SELECT version FROM _sqlx_migrations WHERE success = 1 ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let pending: Vec<i64> = MIGRATOR
        .migrations
        .iter()
        .map(|m| m.version)
        .filter(|v| !applied.contains(v))
        .collect();

    if pending.is_empty() {
        Ok(())
    } else {
        Err(DbError::PendingMigrations { versions: pending })
    }
}
