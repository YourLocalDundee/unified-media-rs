use sqlx::SqlitePool;
use um_models::GrabBlocklistEntry;

use crate::error::Result;

/// Whether a release is blocked. Hashes are stored lowercased, so the caller's hash is lowercased
/// here too rather than relying on every call site to remember.
pub async fn is_blocked(pool: &SqlitePool, info_hash: &str) -> Result<bool> {
    let key = info_hash.to_lowercase();
    let hit = sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "count!: i64" FROM grab_blocklist WHERE info_hash = ?"#,
        key
    )
    .fetch_one(pool)
    .await?;
    Ok(hit > 0)
}

/// The whole blocklist, newest block first — what `/admin/automation` renders.
pub async fn all(pool: &SqlitePool) -> Result<Vec<GrabBlocklistEntry>> {
    let rows = sqlx::query_as!(
        GrabBlocklistEntry,
        r#"
        SELECT
            info_hash AS "info_hash!: String",
            title,
            reason,
            blocked_at
        FROM grab_blocklist
        ORDER BY blocked_at DESC
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
