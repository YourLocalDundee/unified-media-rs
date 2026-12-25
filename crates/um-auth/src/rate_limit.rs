//! A sliding-window rate limiter that survives a restart.
//!
//! Decisions are made from memory, so a check never waits on the database. With
//! [`RateLimiter::load`] every change is also written, in order and in the background, to the
//! `rate_limits` table, and read back at the next start: without that a deploy forgave every
//! limit in force. The table holds what the reference keeps there, a count and a reset time per
//! key, so a restored key opens up all at once at its reset time instead of one attempt at a time.
//!
//! Keyed by caller-supplied string so the same limiter serves `login:<ip>` and
//! `change-password:<user>` without knowing what either means.

use std::collections::HashMap;
use std::sync::Mutex;

use sqlx::SqlitePool;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// What a check decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    /// Attempts left in the current window.
    pub remaining: u32,
    /// How long until the window has room again. Zero when allowed.
    pub retry_after_ms: i64,
}

impl Decision {
    /// The `Retry-After` value: whole seconds, rounded up so a caller that waits exactly that
    /// long is let in, and never 0, which would read as "retry immediately".
    pub fn retry_after_secs(&self) -> i64 {
        ((self.retry_after_ms + 999) / 1000).max(1)
    }
}

/// How often finished rows are cleared from the table.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// A change to one key, for the table.
#[derive(Debug)]
enum Change {
    Set {
        key: String,
        count: i64,
        reset_at: i64,
    },
    Clear {
        key: String,
    },
}

#[derive(Default)]
pub struct RateLimiter {
    // When each counted attempt stops counting, oldest first. A list per key rather than a
    // counter: a fixed window lets an attacker spend the whole allowance at the end of one window
    // and again at the start of the next. Expiry rather than attempt times, because windows differ
    // per key: a sweep by the current call's window would drop another key's longer-lived attempts.
    hits: Mutex<HashMap<String, Vec<i64>>>,
    store: Option<UnboundedSender<Change>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// A limiter that starts from what the `rate_limits` table holds and keeps it up to date.
    ///
    /// Needs a Tokio runtime. A table that cannot be read is logged and the limiter starts empty:
    /// refusing to serve over it would be worse.
    pub async fn load(pool: SqlitePool, now: i64) -> Self {
        if let Err(err) = um_db::writes::rate_limits::sweep(&pool, now).await {
            tracing::warn!(error = %err, "could not sweep the saved rate limits");
        }
        let hits = match um_db::queries::rate_limits::live(&pool, now).await {
            Ok(rows) => rows
                .into_iter()
                .map(|row| {
                    let count = usize::try_from(row.count).unwrap_or(0);
                    (row.key, vec![row.reset_at; count])
                })
                .collect(),
            Err(err) => {
                tracing::error!(error = %err, "could not read the saved rate limits");
                HashMap::new()
            }
        };
        let (store, changes) = unbounded_channel();
        tokio::spawn(save(pool, changes));
        Self {
            hits: Mutex::new(hits),
            store: Some(store),
        }
    }

    /// Queue a change. Called with the lock held, so changes are saved in the order they happened.
    fn record(&self, change: Change) {
        if let Some(store) = &self.store {
            // Fails only when the runtime is shutting down and the writer is gone.
            let _ = store.send(change);
        }
    }

    /// Record an attempt against `key` and say whether it is allowed.
    pub fn check(&self, key: &str, limit: u32, window_ms: i64, now: i64) -> Decision {
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());

        // Opportunistic sweep: without it, a key touched once and never again is held forever,
        // and on a public endpoint the key is an IP address.
        hits.retain(|_, times| {
            times.retain(|expires| *expires > now);
            !times.is_empty()
        });

        let times = hits.entry(key.to_string()).or_default();
        if times.len() as u32 >= limit {
            let oldest = times.first().copied().unwrap_or(now + window_ms);
            return Decision {
                allowed: false,
                remaining: 0,
                retry_after_ms: (oldest - now).max(0),
            };
        }
        times.push(now + window_ms);
        let remaining = limit.saturating_sub(times.len() as u32);
        self.record(Change::Set {
            key: key.to_string(),
            count: times.len() as i64,
            reset_at: times[0],
        });
        Decision {
            allowed: true,
            remaining,
            retry_after_ms: 0,
        }
    }

    /// Forget a key.
    ///
    /// Called after a successful sign-in. Without it the limiter counts every attempt, so ten
    /// legitimate sign-ins in the window — several devices, or an app re-authenticating — trip
    /// the same lockout as ten wrong guesses.
    pub fn clear(&self, key: &str) {
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        hits.remove(key);
        self.record(Change::Clear {
            key: key.to_string(),
        });
    }
}

/// Apply changes to the table until the limiter is dropped. Best effort: a write that fails costs
/// that key its memory across a restart, nothing more.
///
/// Finished rows are dropped now and then on the way, or an address seen once would keep its row
/// until the next start.
async fn save(pool: SqlitePool, mut changes: UnboundedReceiver<Change>) {
    let mut swept = std::time::Instant::now();
    while let Some(change) = changes.recv().await {
        if swept.elapsed() > SWEEP_EVERY {
            swept = std::time::Instant::now();
            if let Err(err) =
                um_db::writes::rate_limits::sweep(&pool, crate::middleware::now_ms()).await
            {
                tracing::warn!(error = %err, "could not sweep the saved rate limits");
            }
        }
        let saved = match &change {
            Change::Set {
                key,
                count,
                reset_at,
            } => um_db::writes::rate_limits::set(&pool, key, *count, *reset_at).await,
            Change::Clear { key } => um_db::writes::rate_limits::clear(&pool, key).await,
        };
        if let Err(err) = saved {
            tracing::warn!(error = %err, "could not save a rate limit");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;

    #[test]
    fn attempts_are_allowed_up_to_the_limit_then_refused() {
        let limiter = RateLimiter::new();
        for i in 0..3 {
            let d = limiter.check("k", 3, MINUTE, 1000 + i);
            assert!(d.allowed, "attempt {i} should be allowed");
        }
        let d = limiter.check("k", 3, MINUTE, 1004);
        assert!(!d.allowed);
        assert_eq!(d.remaining, 0);
    }

    #[test]
    fn the_window_slides_rather_than_resetting_in_steps() {
        let limiter = RateLimiter::new();
        for i in 0..3 {
            assert!(limiter.check("k", 3, MINUTE, 1000 + i).allowed);
        }
        // All three still inside the window: refused.
        assert!(!limiter.check("k", 3, MINUTE, 1000 + MINUTE - 1).allowed);
        // The window is half-open — an attempt exactly `window_ms` old has aged out, matching
        // the reference's `created_at > now - window` — so the earliest of the three frees a
        // slot here, and exactly one.
        assert!(limiter.check("k", 3, MINUTE, 1000 + MINUTE).allowed);
        assert!(!limiter.check("k", 3, MINUTE, 1000 + MINUTE).allowed);
    }

    #[test]
    fn retry_after_counts_down_to_when_the_oldest_attempt_expires() {
        let limiter = RateLimiter::new();
        limiter.check("k", 1, MINUTE, 1000);
        let d = limiter.check("k", 1, MINUTE, 1000 + 20_000);
        assert!(!d.allowed);
        assert_eq!(d.retry_after_ms, MINUTE - 20_000);
    }

    #[test]
    fn keys_do_not_interfere() {
        let limiter = RateLimiter::new();
        assert!(limiter.check("a", 1, MINUTE, 1000).allowed);
        assert!(!limiter.check("a", 1, MINUTE, 1001).allowed);
        assert!(limiter.check("b", 1, MINUTE, 1002).allowed);
    }

    #[test]
    fn clearing_a_key_restores_the_full_allowance() {
        let limiter = RateLimiter::new();
        for _ in 0..3 {
            limiter.check("k", 3, MINUTE, 1000);
        }
        assert!(!limiter.check("k", 3, MINUTE, 1000).allowed);
        limiter.clear("k");
        assert!(limiter.check("k", 3, MINUTE, 1000).allowed);
    }

    #[test]
    fn expired_keys_do_not_accumulate() {
        let limiter = RateLimiter::new();
        limiter.check("gone", 5, MINUTE, 1000);
        // A later check on any key sweeps everything older than the window.
        limiter.check("other", 5, MINUTE, 1000 + 2 * MINUTE);
        let hits = limiter.hits.lock().unwrap();
        assert!(!hits.contains_key("gone"), "stale key was retained");
    }

    #[test]
    fn a_short_window_on_one_key_does_not_forgive_a_long_one_on_another() {
        let limiter = RateLimiter::new();
        assert!(limiter.check("login", 1, 15 * MINUTE, 0).allowed);
        assert!(limiter.check("other", 5, MINUTE, 5 * MINUTE).allowed);
        assert!(!limiter.check("login", 1, 15 * MINUTE, 5 * MINUTE).allowed);
    }

    #[test]
    fn retry_after_rounds_up_and_is_never_zero() {
        let secs = |retry_after_ms| {
            Decision {
                allowed: false,
                remaining: 0,
                retry_after_ms,
            }
            .retry_after_secs()
        };
        assert_eq!(secs(0), 1);
        assert_eq!(secs(1), 1);
        assert_eq!(secs(1000), 1);
        assert_eq!(secs(1001), 2);
        assert_eq!(secs(59_999), 60);
    }

    /// Wait for the background writer to bring the table to `want` rows.
    async fn saved(pool: &SqlitePool, want: &[(&str, i64, i64)]) {
        let mut rows: Vec<(String, i64, i64)> = Vec::new();
        for _ in 0..200 {
            rows = sqlx::query_as("SELECT key, count, reset_at FROM rate_limits ORDER BY key")
                .fetch_all(pool)
                .await
                .unwrap();
            let got: Vec<_> = rows.iter().map(|(k, c, r)| (k.as_str(), *c, *r)).collect();
            if got == want {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("rate_limits holds {rows:?}, wanted {want:?}");
    }

    #[tokio::test]
    async fn a_limit_in_force_is_still_in_force_after_a_restart() {
        let db = um_db::testing::TestDb::new().await.unwrap();
        let pool = db.pool();
        let first = RateLimiter::load(pool.clone(), 0).await;
        first.check("login", 2, MINUTE, 1000);
        first.check("login", 2, MINUTE, 2000);
        first.check("cleared", 2, MINUTE, 2000);
        first.clear("cleared");
        saved(pool, &[("login", 2, 1000 + MINUTE)]).await;
        drop(first);

        let second = RateLimiter::load(pool.clone(), 3000).await;
        let refused = second.check("login", 2, MINUTE, 3000);
        assert!(!refused.allowed);
        assert_eq!(refused.retry_after_ms, MINUTE - 2000);
        assert!(second.check("cleared", 1, MINUTE, 3000).allowed);
        drop(second);

        // Past the reset time the row counts for nothing, and is swept at the next start.
        let third = RateLimiter::load(pool.clone(), 1000 + MINUTE).await;
        assert!(third.check("login", 1, MINUTE, 1000 + MINUTE).allowed);
    }
}
