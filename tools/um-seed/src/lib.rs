//! Build the Rust services' database from the running TypeScript app's.
//!
//! The conversion runs two databases rather than one. The TS app keeps its own and never stops
//! writing to it; the Rust services get their own, seeded from it. That is what lets the Rust side
//! have the schema it needs — a seeded quality ladder, a uniqueness constraint on grabs, a job-run
//! table — without a single migration touching a database a live app depends on. The cost is that
//! the copy is a snapshot, not a replica, and this is what refreshes it.
//!
//! Three rules it holds to:
//!
//! * **The source is opened read-only** and is never written, not even to set a pragma. It belongs
//!   to a running application.
//! * **Only tables the TS owns are copied.** Anything the Rust side owns — `job_runs`, and
//!   `_sqlx_migrations` — is left alone, so a refresh never discards Rust-side state.
//! * **Columns are matched by name**, not by position, so a column added on either side does not
//!   silently shift every value in a row one place to the left.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result};
use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection, Row, SqlitePool};
use tracing::{info, warn};

/// Tables the Rust side owns. Never read from the source, never cleared on a refresh.
///
/// `quality_tiers` is here for a subtler reason than the others. It is reference data the TS app
/// writes at runtime rather than schema, so a source that has not written it yet has an empty
/// ladder — and copying that over would leave the Rust side unable to score a release at all.
/// A migration seeds it instead, and migrations only run once, so a copy would win permanently.
/// Nothing edits the ladder, so there is nothing to carry across.
const RUST_OWNED: [&str; 3] = ["job_runs", "_sqlx_migrations", "quality_tiers"];

/// What a seed run did to one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableReport {
    pub name: String,
    pub rows: i64,
    /// Columns present in the target but not in the source, which keep their defaults.
    pub missing_in_source: Vec<String>,
    /// Columns present in the source but not in the target, which are dropped.
    pub missing_in_target: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedReport {
    pub tables: Vec<TableReport>,
    /// Tables the target has that the source does not — Rust-owned ones, and anything new.
    pub skipped: Vec<String>,
}

impl SeedReport {
    pub fn total_rows(&self) -> i64 {
        self.tables.iter().map(|table| table.rows).sum()
    }
}

async fn table_names(conn: &mut SqliteConnection, schema: &str) -> Result<Vec<String>> {
    let sql = format!(
        "SELECT name FROM {schema}.sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
    );
    let rows = sqlx::query(&sql).fetch_all(&mut *conn).await?;
    Ok(rows.iter().map(|row| row.get::<String, _>(0)).collect())
}

async fn column_names(
    conn: &mut SqliteConnection,
    schema: &str,
    table: &str,
) -> Result<Vec<String>> {
    // The schema is the pragma function's *second argument*. Writing it as a prefix —
    // `src.pragma_table_info(...)` — parses fine and quietly returns `main`'s columns, which makes
    // every schema difference between the two databases invisible.
    let rows = sqlx::query("SELECT name FROM pragma_table_info(?1, ?2)")
        .bind(table)
        .bind(schema)
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows.iter().map(|row| row.get::<String, _>(0)).collect())
}

/// Whether the automation service has already written to this database.
///
/// `job_runs` is Rust-owned and is appended to by every tick of every job, so a non-empty table
/// means this database is live rather than a fresh copy. It is a proxy, and a deliberately cheap
/// one: the tables that would actually be lost are TS-owned, so their contents cannot distinguish a
/// Rust write from a copied row.
pub async fn has_rust_writes(target: &SqlitePool) -> Result<bool> {
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM job_runs")
        .fetch_one(target)
        .await
        .context("checking whether the automation has run against this database")?;
    Ok(runs > 0)
}

/// Copy every TS-owned table from `source_path` into `target`, replacing what is there.
///
/// The target must already be migrated. Runs inside one transaction, so a failure part-way leaves
/// the target as it was rather than half-copied.
///
/// **A refresh replaces TS-owned tables wholesale**, and the automation now writes to several of
/// them — grabs, blocklist entries, item statuses, the collection and import-list ledgers. Once
/// this service has run, a refresh discards all of that: re-grabbing what was already downloading,
/// re-adding titles a ledger had marked done, and losing the blocklist that keeps the reaper from
/// picking the same dead release again. [`has_rust_writes`] is how a caller checks before asking
/// for one; `seed` itself does not refuse, because rebuilding deliberately is a real thing to want.
pub async fn seed(target: &SqlitePool, source_path: &Path) -> Result<SeedReport> {
    let source = source_path
        .canonicalize()
        .with_context(|| format!("source database {source_path:?} not found"))?;
    let source_uri = format!("file:{}?mode=ro", source.display());

    // One connection for the whole operation, not the pool: ATTACH is per connection, so a pooled
    // query would run against a connection that had never seen the source.
    let mut conn = target.acquire().await?;

    // ATTACH rather than a second pool: the copy is then a plain INSERT ... SELECT inside one
    // transaction, with no row ever crossing into Rust and back.
    sqlx::query(&format!("ATTACH DATABASE '{source_uri}' AS src"))
        .execute(&mut *conn)
        .await
        .with_context(|| format!("attaching {source_uri}"))?;

    let result = copy_all(&mut conn).await;

    // Detach whatever happened, so a failed run does not leave the source attached to a connection
    // that goes back into the pool.
    let _ = sqlx::query("DETACH DATABASE src").execute(&mut *conn).await;
    result
}

async fn copy_all(conn: &mut SqliteConnection) -> Result<SeedReport> {
    let source_tables: HashSet<String> = table_names(conn, "src").await?.into_iter().collect();
    let target_tables = table_names(conn, "main").await?;

    let mut report = SeedReport::default();
    let mut tx = conn.begin().await?;

    // Foreign keys are enforced per connection; copying table by table would trip them on the
    // first child row whose parent has not been copied yet.
    sqlx::query("PRAGMA defer_foreign_keys = ON")
        .execute(&mut *tx)
        .await?;

    for table in target_tables {
        if RUST_OWNED.contains(&table.as_str()) || !source_tables.contains(&table) {
            report.skipped.push(table);
            continue;
        }

        let target_columns = column_names(&mut tx, "main", &table).await?;
        let source_columns: HashSet<String> = column_names(&mut tx, "src", &table)
            .await?
            .into_iter()
            .collect();

        let shared: Vec<String> = target_columns
            .iter()
            .filter(|column| source_columns.contains(*column))
            .cloned()
            .collect();
        let missing_in_source: Vec<String> = target_columns
            .iter()
            .filter(|column| !source_columns.contains(*column))
            .cloned()
            .collect();
        let missing_in_target: Vec<String> = source_columns
            .iter()
            .filter(|column| !target_columns.contains(column))
            .cloned()
            .collect();

        if shared.is_empty() {
            warn!(table = %table, "no columns in common; skipping");
            report.skipped.push(table);
            continue;
        }
        for column in &missing_in_source {
            warn!(table = %table, column = %column, "column absent from the source; left at its default");
        }
        for column in &missing_in_target {
            warn!(table = %table, column = %column, "column absent from the target; dropped");
        }

        let list = shared
            .iter()
            .map(|column| format!("\"{column}\""))
            .collect::<Vec<_>>()
            .join(", ");

        // A refresh replaces rather than merges: the source is the truth for the tables it owns,
        // and a merge would keep rows it had deleted.
        sqlx::query(&format!("DELETE FROM main.\"{table}\""))
            .execute(&mut *tx)
            .await
            .with_context(|| format!("clearing {table}"))?;
        let copied = sqlx::query(&format!(
            "INSERT INTO main.\"{table}\" ({list}) SELECT {list} FROM src.\"{table}\""
        ))
        .execute(&mut *tx)
        .await
        .with_context(|| format!("copying {table}"))?;

        report.tables.push(TableReport {
            name: table,
            rows: copied.rows_affected() as i64,
            missing_in_source,
            missing_in_target,
        });
    }

    tx.commit().await?;
    info!(
        tables = report.tables.len(),
        rows = report.total_rows(),
        skipped = report.skipped.len(),
        "seed complete"
    );
    Ok(report)
}
