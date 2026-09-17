//! The one write the `app_settings` table takes.

use sqlx::SqlitePool;

use crate::error::Result;

/// Store a setting, replacing whatever was there.
///
/// Values are text, always: the table has one value column and every caller casts on the way out.
/// Whether the key is one the app knows is the route's business, not this function's — the
/// allowlist lives beside the handler that has to report which key was rejected.
pub async fn set(pool: &SqlitePool, key: &str, value: &str) -> Result<()> {
    sqlx::query!(
        "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?, ?)",
        key,
        value
    )
    .execute(pool)
    .await?;
    Ok(())
}
