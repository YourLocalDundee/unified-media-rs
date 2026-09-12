//! Reading back what a search found.
//!
//! `grab_results` is the record of every candidate a search offered, written whether or not
//! anything was grabbed — the row someone reads when they want to know why a title did not arrive.
//! The writes are in [`crate::writes::grab_results`]; this is the other half.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::error::Result;

/// One recorded search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrabResultRow {
    pub id: i64,
    pub monitored_item_id: i64,
    pub searched_at: i64,
    /// The candidates as recorded JSON text. Parsed by the caller that renders them, because the
    /// shape belongs to whoever wrote it and this layer does not need to know it.
    pub candidates: String,
    pub selected_hash: Option<String>,
    pub total_found: i64,
    pub skip_reason: Option<String>,
}

/// The most recent search for an item, if there has been one.
///
/// Ordered by `searched_at` rather than `id`: the two agree in practice, and the timestamp is what
/// the reference orders by.
pub async fn latest(pool: &SqlitePool, monitored_item_id: i64) -> Result<Option<GrabResultRow>> {
    let row = sqlx::query_as!(
        GrabResultRow,
        r#"
        SELECT
            id                  AS "id!: i64",
            monitored_item_id   AS "monitored_item_id!: i64",
            searched_at         AS "searched_at!: i64",
            candidates          AS "candidates!: String",
            selected_hash       AS "selected_hash?: String",
            total_found         AS "total_found!: i64",
            skip_reason         AS "skip_reason?: String"
        FROM grab_results
        WHERE monitored_item_id = ?
        ORDER BY searched_at DESC
        LIMIT 1
        "#,
        monitored_item_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}
