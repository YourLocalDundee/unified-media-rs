//! A sliding-window rate limiter, in memory.
//!
//! In memory because that is what the reference does, and because the thing it protects — sign-in
//! attempts — is already bounded by a much slower bcrypt verify. A process restart forgets the
//! counters, which is a real weakness and the reason this is a speed bump on credential stuffing
//! rather than a lockout.
//!
//! Keyed by caller-supplied string so the same limiter serves `login:<ip>` and
//! `change-password:<user>` without knowing what either means.

use std::collections::HashMap;
use std::sync::Mutex;

/// What a check decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    /// Attempts left in the current window.
    pub remaining: u32,
    /// How long until the window has room again. Zero when allowed.
    pub retry_after_ms: i64,
}

#[derive(Default)]
pub struct RateLimiter {
    // A Vec per key rather than a counter: a fixed window lets an attacker spend the whole
    // allowance at the end of one window and again at the start of the next.
    hits: Mutex<HashMap<String, Vec<i64>>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an attempt against `key` and say whether it is allowed.
    pub fn check(&self, key: &str, limit: u32, window_ms: i64, now: i64) -> Decision {
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        let cutoff = now - window_ms;

        // Opportunistic sweep: without it, a key touched once and never again is held forever,
        // and on a public endpoint the key is an IP address.
        hits.retain(|_, times| {
            times.retain(|t| *t > cutoff);
            !times.is_empty()
        });

        let times = hits.entry(key.to_string()).or_default();
        if times.len() as u32 >= limit {
            let oldest = times.first().copied().unwrap_or(now);
            return Decision {
                allowed: false,
                remaining: 0,
                retry_after_ms: (oldest + window_ms - now).max(0),
            };
        }
        times.push(now);
        Decision {
            allowed: true,
            remaining: limit.saturating_sub(times.len() as u32),
            retry_after_ms: 0,
        }
    }

    /// Forget a key.
    ///
    /// Called after a successful sign-in. Without it the limiter counts every attempt, so ten
    /// legitimate sign-ins in the window — several devices, or an app re-authenticating — trip
    /// the same lockout as ten wrong guesses.
    pub fn clear(&self, key: &str) {
        self.hits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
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
}
