//! Recording background job runs.
//!
//! Owned here: the old app knows nothing about this table, and the seeder never copies it.

use sqlx::SqlitePool;

use crate::error::Result;

/// One recorded run.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobRunRow {
    pub name: String,
    /// Unix milliseconds.
    pub started_at: i64,
    pub duration_ms: i64,
    /// `ok`, `failed` or `overlapped`.
    pub outcome: String,
    pub item_count: i64,
    pub error: Option<String>,
}

/// Append a run.
pub async fn record(
    pool: &SqlitePool,
    name: &str,
    started_at: i64,
    duration_ms: i64,
    outcome: &str,
    item_count: i64,
    error: Option<&str>,
) -> Result<()> {
    sqlx::query!(
        "INSERT INTO job_runs (name, started_at, duration_ms, outcome, item_count, error)
         VALUES (?, ?, ?, ?, ?, ?)",
        name,
        started_at,
        duration_ms,
        outcome,
        item_count,
        error
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The most recent run of each job, for the health endpoint.
pub async fn latest_per_job(pool: &SqlitePool) -> Result<Vec<JobRunRow>> {
    let rows = sqlx::query_as!(
        JobRunRow,
        r#"
        SELECT name, started_at, duration_ms, outcome, item_count, error
        FROM job_runs
        WHERE id IN (SELECT max(id) FROM job_runs GROUP BY name)
        ORDER BY name
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Drop runs older than `before` (unix ms), returning how many went. The last run of each job is
/// kept whatever its age: it is what the health page shows for a job that runs rarely or stopped.
///
/// Without this the table grows by roughly 800 rows a day from the eight jobs alone, forever — the
/// same slow bloat the old app had to add a prune for on its auth tables.
pub async fn prune(pool: &SqlitePool, before: i64) -> Result<u64> {
    let result = sqlx::query(
        "DELETE FROM job_runs
         WHERE started_at < ? AND id NOT IN (SELECT max(id) FROM job_runs GROUP BY name)",
    )
    .bind(before)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
