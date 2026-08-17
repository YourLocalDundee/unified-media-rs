use sqlx::SqlitePool;
use um_models::Indexer;

use crate::error::Result;

/// Indexers that may be searched right now: enabled, and past any exponential-backoff window.
///
/// Ported from `getSearchableIndexers()` in `lib/indexer/config.ts`, including the `ORDER BY name`
/// that fixes fan-out order.
pub async fn searchable(pool: &SqlitePool, now_ms: i64) -> Result<Vec<Indexer>> {
    let rows = sqlx::query_as!(
        Indexer,
        r#"
        SELECT
            id                         AS "id!: i64",
            name,
            torznab_url,
            api_key,
            enabled,
            last_health_check,
            health_status,
            requires_auth,
            requires_flaresolverr,
            search_type,
            description,
            pending_credentials,
            base_url,
            consecutive_failures,
            disabled_until,
            rate_limit_per_min,
            rate_limit_queries_per_day,
            rate_limit_grabs_per_day,
            daily_query_count,
            daily_grab_count,
            daily_stats_date,
            caps_categories,
            caps_checked_at
        FROM indexers
        WHERE enabled = 1 AND (disabled_until IS NULL OR disabled_until <= ?)
        ORDER BY name
        "#,
        now_ms
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One indexer by id.
pub async fn by_id(pool: &SqlitePool, id: i64) -> Result<Option<Indexer>> {
    let row = sqlx::query_as!(
        Indexer,
        r#"
        SELECT
            id                         AS "id!: i64",
            name,
            torznab_url,
            api_key,
            enabled,
            last_health_check,
            health_status,
            requires_auth,
            requires_flaresolverr,
            search_type,
            description,
            pending_credentials,
            base_url,
            consecutive_failures,
            disabled_until,
            rate_limit_per_min,
            rate_limit_queries_per_day,
            rate_limit_grabs_per_day,
            daily_query_count,
            daily_grab_count,
            daily_stats_date,
            caps_categories,
            caps_checked_at
        FROM indexers
        WHERE id = ?
        "#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// How many indexers are enabled, regardless of backoff state.
pub async fn count_enabled(pool: &SqlitePool) -> Result<i64> {
    let n =
        sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: i64" FROM indexers WHERE enabled = 1"#)
            .fetch_one(pool)
            .await?;
    Ok(n)
}
