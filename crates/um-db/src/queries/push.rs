//! `push_subscriptions` — the browsers a user asked to be notified on.

use sqlx::SqlitePool;

use crate::error::Result;

/// One stored subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushSubscription {
    pub id: i64,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// Save a subscription for a user. An endpoint is unique: subscribing it again (a browser that
/// re-subscribed, or a different user on the same browser) moves it to this user with these keys.
pub async fn subscribe(
    pool: &SqlitePool,
    user_id: &str,
    endpoint: &str,
    p256dh: &str,
    auth: &str,
    now_ms: i64,
) -> Result<()> {
    sqlx::query!(
        "INSERT INTO push_subscriptions (user_id, endpoint, p256dh, auth, created_at)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(endpoint) DO UPDATE SET
             user_id = excluded.user_id,
             p256dh  = excluded.p256dh,
             auth    = excluded.auth",
        user_id,
        endpoint,
        p256dh,
        auth,
        now_ms
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Forget a subscription, only if it is this user's.
pub async fn unsubscribe(pool: &SqlitePool, user_id: &str, endpoint: &str) -> Result<()> {
    sqlx::query!(
        "DELETE FROM push_subscriptions WHERE endpoint = ? AND user_id = ?",
        endpoint,
        user_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Every subscription a user has.
pub async fn for_user(pool: &SqlitePool, user_id: &str) -> Result<Vec<PushSubscription>> {
    let rows = sqlx::query_as!(
        PushSubscription,
        r#"SELECT id AS "id!: i64", endpoint, p256dh, auth
           FROM push_subscriptions WHERE user_id = ?"#,
        user_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Delete one subscription by id: the push service said it is gone.
pub async fn delete(pool: &SqlitePool, id: i64) -> Result<()> {
    sqlx::query!("DELETE FROM push_subscriptions WHERE id = ?", id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The library page a notification should open: `/library/<id>` for the title's row (a show is
/// `series` in `media_items`), else `/requests`.
pub async fn deep_link(pool: &SqlitePool, tmdb_id: i64, media_type: &str) -> String {
    let kind = if media_type == "movie" {
        "movie"
    } else {
        "series"
    };
    let id = sqlx::query_scalar!(
        r#"SELECT id AS "id!: String" FROM media_items WHERE tmdb_id = ? AND type = ? LIMIT 1"#,
        tmdb_id,
        kind
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    match id {
        Some(id) => format!("/library/{id}"),
        None => "/requests".to_owned(),
    }
}
