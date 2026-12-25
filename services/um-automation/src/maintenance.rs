//! Hourly housekeeping of tables that only ever grow.

use um_db::{writes, SqlitePool};

/// How long a background job run stays on record.
const JOB_RUNS_KEPT_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Prune the sign-in tables and the job run history, returning how many rows went.
pub async fn run(pool: &SqlitePool, now_ms: i64) -> um_db::Result<u64> {
    let auth = writes::auth::prune_auth_tables(pool, now_ms).await?;
    let runs = writes::job_runs::prune(pool, now_ms - JOB_RUNS_KEPT_MS).await?;
    Ok(auth + runs)
}
