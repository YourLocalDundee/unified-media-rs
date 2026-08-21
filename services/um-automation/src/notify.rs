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
