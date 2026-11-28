-- Background job runs, for the deep-health endpoint.
--
-- The scheduler kept these in memory because the schema was frozen while the old app owned the database.
-- With the services on their own database that no longer applies, and in-memory history has
-- the flaw that it is emptiest exactly when it is most wanted: after a restart, which is usually
-- what you are investigating.
--
-- Owned here. The old app knows nothing about this table and the seeder never touches it.
CREATE TABLE IF NOT EXISTS job_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT    NOT NULL,
    started_at  INTEGER NOT NULL,          -- unix ms
    duration_ms INTEGER NOT NULL,
    -- 'ok' | 'failed' | 'overlapped'
    outcome     TEXT    NOT NULL CHECK(outcome IN ('ok','failed','overlapped')),
    -- Whatever the job counts as its unit of work; 0 for a job with nothing to do.
    item_count  INTEGER NOT NULL DEFAULT 0,
    -- Set only for a failure, already stripped of newlines.
    error       TEXT
);

-- The health endpoint asks for the latest run of each job, and the retention sweep asks for old
-- rows; both are served by this.
CREATE INDEX IF NOT EXISTS idx_job_runs_name_started ON job_runs(name, started_at DESC);
