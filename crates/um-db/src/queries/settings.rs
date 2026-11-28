//! `app_settings` — the runtime-tunable knobs, read fresh on each use rather than cached.
//!
//! The gate thresholds live here, which is why the automation reads them every search: they are
//! meant to be changed without a redeploy.

use sqlx::SqlitePool;

use crate::error::Result;

/// One setting, or `None` when it has never been written.
pub async fn get(pool: &SqlitePool, key: &str) -> Result<Option<String>> {
    let value = sqlx::query_scalar!("SELECT value FROM app_settings WHERE key = ?", key)
        .fetch_optional(pool)
        .await?;
    Ok(value)
}

/// An integer setting, falling back to `default`.
///
/// Zero is allowed through — the size caps use it to mean "no cap". Only a missing, unparseable or
/// negative value falls back, matching `intSetting` on the old app.
pub async fn int(pool: &SqlitePool, key: &str, default: i64) -> Result<i64> {
    let Some(raw) = get(pool, key).await? else {
        return Ok(default);
    };
    Ok(js_parse_int(raw.trim())
        .filter(|n| *n >= 0)
        .unwrap_or(default))
}

/// An integer setting that has to be greater than zero, falling back to `default`.
///
/// Distinct from [`int`] on purpose: for a threshold in minutes or a retry ceiling, 0 is not a
/// meaningful value the way it is for a size cap, and letting it through would make the reaper
/// treat every torrent as older than its threshold. Matches `positiveIntSetting` on the old app.
pub async fn positive_int(pool: &SqlitePool, key: &str, default: i64) -> Result<i64> {
    let Some(raw) = get(pool, key).await? else {
        return Ok(default);
    };
    Ok(js_parse_int(raw.trim())
        .filter(|n| *n > 0)
        .unwrap_or(default))
}

/// `parseInt(value, 10)`: leading digits win, anything else is `None`.
fn js_parse_int(raw: &str) -> Option<i64> {
    let trimmed = raw.trim_start();
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return None;
    }
    digits[..end].parse::<i64>().ok().map(|n| sign * n)
}

/// Every stored setting, for the admin settings page.
///
/// Returns whatever the table holds rather than only the allowlisted keys, as the reference's
/// `getSettings()` does — a key written before it left the allowlist is still visible to the page
/// that has to clear it.
///
/// Ordered by key where the reference leaves SQLite's row order. Nothing depends on the order and
/// a stable one is worth more than reproducing an accident.
pub async fn all(pool: &SqlitePool) -> Result<Vec<(String, String)>> {
    let rows =
        sqlx::query!(r#"SELECT key AS "key!: String", value FROM app_settings ORDER BY key"#)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().map(|row| (row.key, row.value)).collect())
}

/// Whether the database answers a trivial query: the health check.
pub async fn ping(pool: &SqlitePool) -> bool {
    sqlx::query("SELECT 1").execute(pool).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::js_parse_int;

    #[test]
    fn it_parses_leading_digits_the_way_javascript_does() {
        assert_eq!(js_parse_int("100"), Some(100));
        assert_eq!(js_parse_int(" 42abc"), Some(42));
        assert_eq!(js_parse_int("-5"), Some(-5));
        assert_eq!(js_parse_int("abc"), None);
        assert_eq!(js_parse_int(""), None);
    }
}
