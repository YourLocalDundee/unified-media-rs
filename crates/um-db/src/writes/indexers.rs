//! The per-indexer daily counters.
//!
//! Trackers cap what an account may grab in a day, and exceeding it costs the account rather than
//! the download. The counters live on the indexer row so both sides of the conversion read the same
//! numbers.

use sqlx::SqlitePool;

use crate::error::Result;

/// Roll the daily counters over when the stored date is not today.
///
/// Called before any read of a limit, which is what makes the reset lazy: nothing has to run at
/// midnight, and a service that was down over the boundary still starts the new day at zero.
/// `today` is a UTC `YYYY-MM-DD` string, as the old app writes it.
pub async fn reset_daily_stats_if_stale(pool: &SqlitePool, id: i64, today: &str) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE indexers
         SET daily_query_count = 0, daily_grab_count = 0, daily_stats_date = ?
         WHERE id = ? AND daily_stats_date <> ?",
        today,
        id,
        today
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Count a grab against an indexer's daily allowance.
pub async fn increment_daily_grab_count(pool: &SqlitePool, id: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE indexers SET daily_grab_count = daily_grab_count + 1 WHERE id = ?",
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Count one search against an indexer's daily allowance, rolling the counters over first when
/// the stored date is not today. `false`, with nothing counted, when the allowance is used up.
///
/// One statement rather than a check and then an increment, so two searches at the same moment
/// cannot both take the last one.
pub async fn take_daily_query(pool: &SqlitePool, id: i64, now_ms: i64) -> Result<bool> {
    let result = sqlx::query!(
        r#"
        UPDATE indexers SET
            daily_query_count =
                CASE WHEN daily_stats_date = date(?1 / 1000, 'unixepoch')
                    THEN daily_query_count ELSE 0 END + 1,
            daily_grab_count =
                CASE WHEN daily_stats_date = date(?1 / 1000, 'unixepoch')
                    THEN daily_grab_count ELSE 0 END,
            daily_stats_date = date(?1 / 1000, 'unixepoch')
        WHERE id = ?2
          AND (rate_limit_queries_per_day = 0
               OR daily_query_count < rate_limit_queries_per_day
               OR daily_stats_date <> date(?1 / 1000, 'unixepoch'))
        "#,
        now_ms,
        id
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Record how a search against an indexer went: the failure count, how long it is left alone for,
/// and the status and time the admin list shows.
pub async fn record_search_health(
    pool: &SqlitePool,
    id: i64,
    consecutive_failures: i64,
    disabled_until: Option<i64>,
    status: &str,
    now_ms: i64,
) -> Result<()> {
    sqlx::query!(
        r#"
        UPDATE indexers
        SET consecutive_failures = ?, disabled_until = ?, health_status = ?, last_health_check = ?
        WHERE id = ?
        "#,
        consecutive_failures,
        disabled_until,
        status,
        now_ms,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Add a hand-entered Torznab indexer. Every other column takes its schema default. Returns the
/// new id.
pub async fn create(
    pool: &SqlitePool,
    name: &str,
    torznab_url: &str,
    api_key: &str,
) -> Result<i64> {
    let result = sqlx::query!(
        "INSERT INTO indexers (name, torznab_url, api_key) VALUES (?, ?, ?)",
        name,
        torznab_url,
        api_key
    )
    .execute(pool)
    .await?;
    Ok(result.last_insert_rowid())
}

/// The columns an admin edit may set, and nothing else: the `SET` clause is built from this list,
/// never from the request's keys, so a body cannot name a column of its own.
pub const EDITABLE: [&str; 13] = [
    "name",
    "torznab_url",
    "api_key",
    "enabled",
    "description",
    "base_url",
    "requires_auth",
    "requires_flaresolverr",
    "search_type",
    "pending_credentials",
    "rate_limit_per_min",
    "rate_limit_queries_per_day",
    "rate_limit_grabs_per_day",
];

/// A value for one edited column, as the request carried it.
#[derive(Debug, Clone, PartialEq)]
pub enum EditValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}

/// Apply an admin edit. Columns outside [`EDITABLE`] are ignored; an edit with none left changes
/// nothing. The caller reads the row back to learn whether it exists.
pub async fn update(pool: &SqlitePool, id: i64, edits: &[(&str, EditValue)]) -> Result<()> {
    let edits: Vec<_> = edits
        .iter()
        .filter(|(column, _)| EDITABLE.contains(column))
        .collect();
    if edits.is_empty() {
        return Ok(());
    }
    // Runtime-built, because the column set varies; every name in it comes from `EDITABLE`.
    let mut builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new("UPDATE indexers SET ");
    let mut set = builder.separated(", ");
    for (column, value) in &edits {
        set.push(format!("{column} = "));
        match value {
            EditValue::Null => set.push_bind_unseparated(None::<String>),
            EditValue::Integer(n) => set.push_bind_unseparated(*n),
            EditValue::Real(n) => set.push_bind_unseparated(*n),
            EditValue::Text(text) => set.push_bind_unseparated(text.clone()),
        };
    }
    builder.push(" WHERE id = ");
    builder.push_bind(id);
    builder.build().execute(pool).await?;
    Ok(())
}

/// Delete an indexer. `true` when there was one.
pub async fn delete(pool: &SqlitePool, id: i64) -> Result<bool> {
    let result = sqlx::query!("DELETE FROM indexers WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Record the result of an admin test: when, and `ok` or `error`.
pub async fn record_health(pool: &SqlitePool, id: i64, status: &str, now_ms: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE indexers SET last_health_check = ?, health_status = ? WHERE id = ?",
        now_ms,
        status,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Keep a successful caps probe. Only called with at least one category, so a transient error
/// leaves the last good list in place.
pub async fn record_caps(
    pool: &SqlitePool,
    id: i64,
    categories_json: &str,
    now_ms: i64,
) -> Result<()> {
    sqlx::query!(
        "UPDATE indexers SET caps_categories = ?, caps_checked_at = ? WHERE id = ?",
        categories_json,
        now_ms,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Save tested credentials and switch the indexer on.
pub async fn activate(pool: &SqlitePool, id: i64, torznab_url: &str, api_key: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE indexers SET torznab_url = ?, api_key = ?, enabled = 1 WHERE id = ?",
        torznab_url,
        api_key,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}
