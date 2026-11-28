//! Where the pipeline's notifications go.
//!
//! A seam, so the job bodies do not depend on there being a webhook at the other end. In production
//! it is [`um_clients::notify::Notifier`]; in a test it is [`Collected`], which records what would
//! have been sent; on an install with nothing configured it is [`Discard`].

use async_trait::async_trait;
use tokio::sync::Mutex;
use um_clients::notify::{MediaAvailable, Notifier};

/// Somewhere for "this is available now" to be sent.
#[async_trait]
pub trait NotifySink: Send + Sync {
    /// Best-effort by contract: a sink that cannot deliver logs it and returns, because the
    /// pipeline has already done the part that matters.
    async fn send_all(&self, payloads: &[MediaAvailable]);
}

#[async_trait]
impl NotifySink for Notifier {
    async fn send_all(&self, payloads: &[MediaAvailable]) {
        Notifier::send_all(self, payloads).await;
    }
}

/// The production sink: reads the channel settings on every send.
///
/// Reading per send rather than holding a configured client is what makes a webhook changed on the
/// admin page take effect on the next notification instead of on the next restart. It also honours
/// the master toggle, so turning notifications off stops them without unregistering anything.
pub struct Configured {
    pool: um_db::SqlitePool,
    http: reqwest::Client,
}

impl Configured {
    pub fn new(pool: um_db::SqlitePool, http: reqwest::Client) -> Self {
        Self { pool, http }
    }
}

#[async_trait]
impl NotifySink for Configured {
    async fn send_all(&self, payloads: &[MediaAvailable]) {
        if payloads.is_empty() {
            return;
        }
        match crate::config::notifications_enabled(&self.pool).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => {
                // A settings read that fails is not a reason to notify anyone unasked.
                tracing::warn!(error = %err, "could not read the notification settings");
                return;
            }
        }
        match crate::config::notifier(&self.pool, self.http.clone()).await {
            Ok(notifier) => notifier.send_all(payloads).await,
            Err(err) => tracing::warn!(error = %err, "could not read the notification channels"),
        }
        // Web Push to whoever asked, beside the channels. The keys are read per send, like the
        // channel settings, so configuring them takes effect without a restart.
        let vapid = um_clients::webpush::Vapid::from_env();
        for payload in payloads {
            let Some(user_id) = payload.user_id.as_deref() else {
                continue;
            };
            let link =
                um_db::queries::push::deep_link(&self.pool, payload.tmdb_id, &payload.media_type)
                    .await;
            let notification = um_clients::webpush::Notification::new(
                format!("Now available: {}", payload.title_line()),
                payload.body_line(),
                Some(link),
            );
            push_to_user(&self.pool, vapid.as_ref(), user_id, &notification).await;
        }
    }
}

/// Push a notification to every browser a user subscribed. Best effort: a failure is logged and
/// never returned, and a subscription the push service calls gone (404/410) is deleted so it is
/// not tried again. With no VAPID keys it logs and does nothing, as the reference does.
pub async fn push_to_user(
    pool: &um_db::SqlitePool,
    vapid: Option<&um_clients::webpush::Vapid>,
    user_id: &str,
    notification: &um_clients::webpush::Notification,
) {
    let Some(vapid) = vapid else {
        tracing::info!(user_id, title = %notification.title, "push is not configured; not sent");
        return;
    };
    let subscriptions = match um_db::queries::push::for_user(pool, user_id).await {
        Ok(subscriptions) => subscriptions,
        Err(err) => {
            tracing::warn!(error = %err, "could not read push subscriptions");
            return;
        }
    };
    let http = reqwest::Client::new();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    for sub in subscriptions {
        let target = um_clients::webpush::Subscription {
            endpoint: sub.endpoint.clone(),
            p256dh: sub.p256dh.clone(),
            auth: sub.auth.clone(),
        };
        match um_clients::webpush::send(&http, vapid, &target, notification, now_secs).await {
            Ok(404 | 410) => {
                if let Err(err) = um_db::queries::push::delete(pool, sub.id).await {
                    tracing::warn!(error = %err, "could not prune a dead push subscription");
                }
            }
            Ok(status) if (200..300).contains(&status) => {}
            Ok(status) => tracing::warn!(user_id, sub = sub.id, status, "push service refused"),
            Err(err) => tracing::warn!(user_id, sub = sub.id, error = %err, "push failed"),
        }
    }
}

/// Sends nothing. What an install with no channels configured gets.
#[derive(Debug, Default, Clone, Copy)]
pub struct Discard;

#[async_trait]
impl NotifySink for Discard {
    async fn send_all(&self, _payloads: &[MediaAvailable]) {}
}

/// Keeps what it was given, for tests that assert on who would have been told.
#[derive(Debug, Default)]
pub struct Collected(Mutex<Vec<MediaAvailable>>);

impl Collected {
    pub async fn sent(&self) -> Vec<MediaAvailable> {
        self.0.lock().await.clone()
    }
}

#[async_trait]
impl NotifySink for Collected {
    async fn send_all(&self, payloads: &[MediaAvailable]) {
        self.0.lock().await.extend_from_slice(payloads);
    }
}
