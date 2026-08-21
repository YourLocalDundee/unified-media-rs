//! Seeding a Rust database from a TypeScript-owned one.
//!
//! The properties worth proving are the ones that would be quietly destructive: that the source is
//! never written, that Rust-owned tables survive a refresh, and that a schema difference between
//! the two sides does not shift a row's values along by one column.

use sqlx::Row;
use tempfile::TempDir;
use um_db::{connect, DbConfig, SqlitePool};

/// A stand-in for the TS app's database.
///
/// Built from the baseline alone, not from the Rust migration set: the TS app's schema is the
/// baseline, and a source that already had the Rust-side tables would not exercise anything.
async fn source_db(dir: &TempDir) -> (SqlitePool, String) {
    let path = dir.path().join("ts.db");
    let pool =
        connect(&DbConfig::from_path(path.to_string_lossy().as_ref()).create_if_missing(true))
            .await
            .expect("source");
    let baseline = include_str!("../../../migrations/20260816000000_baseline.sql");
    for statement in baseline.split(";\n") {
        if statement.trim().is_empty() {
            continue;
        }
        sqlx::query(statement)
            .execute(&pool)
            .await
            .expect("baseline statement");
    }

    sqlx::query(
        "INSERT INTO indexers (id, name, torznab_url, api_key, enabled, search_type)
         VALUES (1, 'YTS', '', '', 1, 'yts'), (2, 'Nyaa', '', '', 0, 'nyaa')",
    )
    .execute(&pool)
    .await
    .expect("indexers");
    sqlx::query("INSERT INTO app_settings (key, value) VALUES ('gate_min_seeders', '3')")
        .execute(&pool)
        .await
        .expect("settings");

    (pool, path.to_string_lossy().into_owned())
}

async fn target_db(dir: &TempDir) -> SqlitePool {
    let path = dir.path().join("rust.db");
    let pool =
        connect(&DbConfig::from_path(path.to_string_lossy().as_ref()).create_if_missing(true))
            .await
            .expect("target");
    um_db::migrate::run(&pool).await.expect("migrate target");
    pool
}

#[tokio::test]
async fn it_copies_the_typescript_tables_and_leaves_the_source_alone() {
    let dir = TempDir::new().expect("tmp");
    let (source, source_path) = source_db(&dir).await;
    let target = target_db(&dir).await;

    let report = um_seed::seed(&target, std::path::Path::new(&source_path))
        .await
        .expect("seed");

    let indexers: i64 = sqlx::query_scalar("SELECT count(*) FROM indexers")
        .fetch_one(&target)
        .await
        .expect("count");
    assert_eq!(indexers, 2);

    let setting: String = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
        .bind("gate_min_seeders")
        .fetch_one(&target)
        .await
        .expect("setting");
    assert_eq!(setting, "3");

    // The source belongs to a running application and must come back exactly as it went in.
    let source_indexers: i64 = sqlx::query_scalar("SELECT count(*) FROM indexers")
        .fetch_one(&source)
        .await
        .expect("count");
    assert_eq!(source_indexers, 2);
    let source_has_job_runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name = 'job_runs'")
            .fetch_one(&source)
            .await
            .expect("count");
    assert_eq!(
        source_has_job_runs, 0,
        "the source must not gain Rust tables"
    );

    assert!(report.total_rows() >= 2);
    assert!(report.skipped.iter().any(|name| name == "job_runs"));
}

#[tokio::test]
async fn the_quality_ladder_survives_a_source_that_never_had_one() {
    let dir = TempDir::new().expect("tmp");
    let (source, source_path) = source_db(&dir).await;
    // The TS app writes the ladder at runtime, so a database built from the schema alone has an
    // empty one. Copying that over would leave the Rust side unable to score a release at all, and
    // the migration that seeds it only runs once, so the copy would win permanently.
    let source_tiers: i64 = sqlx::query_scalar("SELECT count(*) FROM quality_tiers")
        .fetch_one(&source)
        .await
        .expect("count");
    assert_eq!(
        source_tiers, 0,
        "the baseline creates the table but does not fill it"
    );

    let target = target_db(&dir).await;
    let report = um_seed::seed(&target, std::path::Path::new(&source_path))
        .await
        .expect("seed");

    assert!(report.skipped.iter().any(|name| name == "quality_tiers"));
    let tiers: i64 = sqlx::query_scalar("SELECT count(*) FROM quality_tiers")
        .fetch_one(&target)
        .await
        .expect("count");
    assert_eq!(
        tiers, 19,
        "a Rust database always has a ladder to score against"
    );
}

#[tokio::test]
async fn a_refresh_replaces_typescript_rows_but_keeps_rust_owned_ones() {
    let dir = TempDir::new().expect("tmp");
    let (source, source_path) = source_db(&dir).await;
    let target = target_db(&dir).await;
    um_seed::seed(&target, std::path::Path::new(&source_path))
        .await
        .expect("first seed");

    // Something the Rust side wrote, which a refresh must not discard.
    sqlx::query(
        "INSERT INTO job_runs (name, started_at, duration_ms, outcome) VALUES ('grab', 1, 2, 'ok')",
    )
    .execute(&target)
    .await
    .expect("job run");

    // The TS deletes a row; a refresh has to reflect that rather than merge around it.
    sqlx::query("DELETE FROM indexers WHERE id = 2")
        .execute(&source)
        .await
        .expect("delete");

    um_seed::seed(&target, std::path::Path::new(&source_path))
        .await
        .expect("refresh");

    let names: Vec<String> = sqlx::query("SELECT name FROM indexers ORDER BY id")
        .fetch_all(&target)
        .await
        .expect("indexers")
        .iter()
        .map(|row| row.get::<String, _>(0))
        .collect();
    assert_eq!(
        names,
        ["YTS"],
        "a refresh mirrors the source, deletions included"
    );

    let job_runs: i64 = sqlx::query_scalar("SELECT count(*) FROM job_runs")
        .fetch_one(&target)
        .await
        .expect("count");
    assert_eq!(job_runs, 1, "Rust-owned state survives a refresh");
}

#[tokio::test]
async fn a_column_the_source_lacks_is_reported_and_left_at_its_default() {
    let dir = TempDir::new().expect("tmp");
    let (source, source_path) = source_db(&dir).await;
    // Matching columns by position rather than by name would shift every value in the row along by
    // one as soon as the two schemas differed at all.
    sqlx::query("ALTER TABLE indexers DROP COLUMN description")
        .execute(&source)
        .await
        .expect("drop a column from the source");

    let target = target_db(&dir).await;
    let report = um_seed::seed(&target, std::path::Path::new(&source_path))
        .await
        .expect("seed");

    let indexers = report
        .tables
        .iter()
        .find(|table| table.name == "indexers")
        .expect("indexers report");
    assert_eq!(indexers.missing_in_source, ["description"]);
    assert_eq!(indexers.rows, 2);

    // The values that do exist on both sides still line up with their own columns.
    let row = sqlx::query("SELECT name, search_type, enabled FROM indexers WHERE id = 1")
        .fetch_one(&target)
        .await
        .expect("row");
    assert_eq!(row.get::<String, _>(0), "YTS");
    assert_eq!(row.get::<String, _>(1), "yts");
    assert_eq!(row.get::<i64, _>(2), 1);
}

#[tokio::test]
async fn a_database_the_automation_has_never_touched_is_free_to_refresh() {
    let dir = tempfile::tempdir().expect("dir");
    let target = target_db(&dir).await;

    assert!(!um_seed::has_rust_writes(&target).await.expect("check"));
}

#[tokio::test]
async fn a_database_the_automation_has_run_against_is_flagged() {
    let dir = tempfile::tempdir().expect("dir");
    let target = target_db(&dir).await;

    // One recorded job run is enough: every tick of every job appends one, so the table is empty
    // only on a database the service has never started against.
    um_db::writes::job_runs::record(&target, "reaper", 1_787_400_000_000, 12, "ok", 0, None)
        .await
        .expect("record");

    assert!(
        um_seed::has_rust_writes(&target).await.expect("check"),
        "a refresh here would discard grabs, the blocklist and the ledgers"
    );
}
