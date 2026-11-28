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

/// An indexer's daily grab allowance and how much of it is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrabAllowance {
    pub limit_per_day: i64,
    pub used_today: i64,
}

impl GrabAllowance {
    /// A limit of 0 means no limit, which is the default and the common case.
    pub fn has_room(&self) -> bool {
        self.limit_per_day == 0 || self.used_today < self.limit_per_day
    }
}

/// Every indexer's name, id and daily grab allowance, for deciding which results are grabbable.
///
/// Read in one query rather than per candidate: a search returns hundreds of results across a
/// couple of dozen indexers, and the alternative is a query per result.
pub async fn grab_allowances(pool: &SqlitePool) -> Result<Vec<(i64, String, GrabAllowance)>> {
    let rows = sqlx::query!(
        r#"
        SELECT
            id                         AS "id!: i64",
            name                       AS "name!: String",
            rate_limit_grabs_per_day   AS "limit_per_day!: i64",
            daily_grab_count           AS "used_today!: i64"
        FROM indexers
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.id,
                row.name,
                GrabAllowance {
                    limit_per_day: row.limit_per_day,
                    used_today: row.used_today,
                },
            )
        })
        .collect())
}

/// Which indexers have a stale daily-stats date and need their counters rolled over.
pub async fn stale_daily_stats(pool: &SqlitePool, today: &str) -> Result<Vec<i64>> {
    let rows = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM indexers WHERE daily_stats_date <> ?"#,
        today
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// An indexer's id from the name a search result carries.
///
/// Results identify their source by name because that is what the Torznab contract exposes; the
/// counters are keyed by id. `None` for an indexer that has been renamed or deleted since the
/// search, which costs one uncounted grab rather than a failure.
pub async fn id_by_name(pool: &SqlitePool, name: &str) -> Result<Option<i64>> {
    let id = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM indexers WHERE name = ?"#,
        name
    )
    .fetch_optional(pool)
    .await?;
    Ok(id)
}

/// Every indexer, by name: the admin list.
pub async fn all(pool: &SqlitePool) -> Result<Vec<Indexer>> {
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
        ORDER BY name
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
