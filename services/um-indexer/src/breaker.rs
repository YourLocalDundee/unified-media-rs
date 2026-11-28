//! Per-indexer circuit breaker and request-rate limiter.
//!
//! Both are ports of `app/src/lib/indexer/config.ts`. One flaky tracker must not degrade every
//! search, which is the whole point of Phase 1.2, so an indexer that fails
//! [`FAILURE_THRESHOLD`] searches in a row is dropped from the fan-out until its backoff expires.
//! Any success clears it immediately.
//!
//! Time is passed in as unix-ms rather than read from the clock inside, so the behaviour is
//! testable without sleeping.
//!
//! ## Persistence seam
//!
//! On the old app this state lives in the `indexers` row (`consecutive_failures`,
//! `disabled_until`, `health_status`, `last_health_check`) and `getSearchableIndexers()` filters
//! on it in SQL. Here it is process-local, seeded from the row on first sight
//! ([`CircuitBreaker::seed`]) so a restart inherits whatever the old app last wrote, and readable
//! back out with [`CircuitBreaker::snapshot`]. Writing it back needs an `um-db` update query that
//! does not exist yet; until it does, the service does not write to the database at all and
//! backoff resets on restart.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use um_models::Indexer;

/// Failures in a row before backoff starts.
pub const FAILURE_THRESHOLD: i64 = 3;
/// First backoff window, doubling per additional failure.
pub const BASE_BACKOFF_MS: i64 = 10 * 60 * 1000;
/// Ceiling on the backoff window.
pub const MAX_BACKOFF_MS: i64 = 6 * 60 * 60 * 1000;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BreakerState {
    pub consecutive_failures: i64,
    /// Unix-ms. In backoff while this is in the future.
    pub disabled_until: Option<i64>,
}

impl BreakerState {
    pub fn is_open_at(&self, now_ms: i64) -> bool {
        self.disabled_until.is_some_and(|until| until > now_ms)
    }
}

/// Backoff window for a given failure count. Below the threshold there is none.
pub fn backoff_ms(consecutive_failures: i64) -> Option<i64> {
    if consecutive_failures < FAILURE_THRESHOLD {
        return None;
    }
    let steps = (consecutive_failures - FAILURE_THRESHOLD).min(32) as u32;
    let window = BASE_BACKOFF_MS
        .checked_mul(1i64 << steps)
        .unwrap_or(MAX_BACKOFF_MS)
        .min(MAX_BACKOFF_MS);
    Some(window)
}

#[derive(Default)]
pub struct CircuitBreaker {
    states: Mutex<HashMap<i64, BreakerState>>,
}

impl CircuitBreaker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adopt the failure state persisted on the row, the first time this indexer is seen. Later
    /// calls are ignored, so an in-process breaker is never overwritten by a stale row.
    pub fn seed(&self, indexer: &Indexer) {
        let mut states = self.states.lock().expect("breaker mutex");
        states.entry(indexer.id).or_insert(BreakerState {
            consecutive_failures: indexer.consecutive_failures,
            disabled_until: indexer.disabled_until,
        });
    }

    pub fn state(&self, id: i64) -> BreakerState {
        self.states
            .lock()
            .expect("breaker mutex")
            .get(&id)
            .copied()
            .unwrap_or_default()
    }

    pub fn is_open(&self, id: i64, now_ms: i64) -> bool {
        self.state(id).is_open_at(now_ms)
    }

    /// A completed search, however few results it returned. Clears the failure count and any
    /// backoff — an empty result set from a 200 is a healthy "no matches", not a failure.
    pub fn record_success(&self, id: i64) -> BreakerState {
        let state = BreakerState::default();
        self.states.lock().expect("breaker mutex").insert(id, state);
        state
    }

    /// A non-2xx response, transport error, or timeout. Returns the new state and whether this
    /// failure is the one that opened the circuit.
    pub fn record_failure(&self, id: i64, now_ms: i64) -> (BreakerState, bool) {
        let mut states = self.states.lock().expect("breaker mutex");
        let entry = states.entry(id).or_default();
        let was_open = entry.is_open_at(now_ms);
        entry.consecutive_failures += 1;
        entry.disabled_until = backoff_ms(entry.consecutive_failures).map(|ms| now_ms + ms);
        let state = *entry;
        (state, !was_open && state.is_open_at(now_ms))
    }

    /// Every breaker this process is tracking, for the persistence seam and for `/health` output.
    pub fn snapshot(&self) -> Vec<(i64, BreakerState)> {
        let states = self.states.lock().expect("breaker mutex");
        let mut out: Vec<(i64, BreakerState)> = states.iter().map(|(k, v)| (*k, *v)).collect();
        out.sort_by_key(|(id, _)| *id);
        out
    }
}

/// In-memory token bucket per indexer, refilled at `rate_limit_per_min` tokens a minute with a
/// burst of one minute's worth. `0` means unlimited.
///
/// This is a soft local cap for account safety on private trackers, not a correctness mechanism —
/// a throttled indexer is skipped for that search, which is explicitly *not* a failure and does
/// not touch the breaker. Per-process and lost on restart, same as the old app's version.
#[derive(Default)]
pub struct RateLimiter {
    buckets: Mutex<HashMap<i64, Bucket>>,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    last_refill_ms: i64,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn try_consume(&self, id: i64, per_min: i64, now_ms: i64) -> bool {
        if per_min <= 0 {
            return true;
        }
        let per_min_f = per_min as f64;
        let mut buckets = self.buckets.lock().expect("rate limiter mutex");
        let bucket = buckets.entry(id).or_insert(Bucket {
            tokens: per_min_f,
            last_refill_ms: now_ms,
        });

        let refill = ((now_ms - bucket.last_refill_ms) as f64 / 60_000.0) * per_min_f;
        if refill > 0.0 {
            bucket.tokens = (bucket.tokens + refill).min(per_min_f);
            bucket.last_refill_ms = now_ms;
        }

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use um_clients::indexer::blank_indexer;

    const T0: i64 = 1_786_000_000_000;

    #[test]
    fn two_failures_do_not_open_the_circuit() {
        let breaker = CircuitBreaker::new();
        for _ in 0..2 {
            breaker.record_failure(1, T0);
        }
        assert!(!breaker.is_open(1, T0));
        assert_eq!(breaker.state(1).consecutive_failures, 2);
    }

    #[test]
    fn the_third_failure_opens_it_for_ten_minutes() {
        let breaker = CircuitBreaker::new();
        breaker.record_failure(1, T0);
        breaker.record_failure(1, T0);
        let (state, just_opened) = breaker.record_failure(1, T0);

        assert!(just_opened);
        assert!(breaker.is_open(1, T0));
        assert_eq!(state.disabled_until, Some(T0 + BASE_BACKOFF_MS));
        assert!(!breaker.is_open(1, T0 + BASE_BACKOFF_MS + 1));
    }

    #[test]
    fn further_failures_double_the_window_up_to_the_cap() {
        assert_eq!(backoff_ms(2), None);
        assert_eq!(backoff_ms(3), Some(BASE_BACKOFF_MS));
        assert_eq!(backoff_ms(4), Some(BASE_BACKOFF_MS * 2));
        assert_eq!(backoff_ms(5), Some(BASE_BACKOFF_MS * 4));
        // 10 min doubled five times is 5 h 20 m, still under the cap; one more failure hits it.
        assert_eq!(backoff_ms(8), Some(BASE_BACKOFF_MS * 32));
        assert_eq!(backoff_ms(9), Some(MAX_BACKOFF_MS));
        assert_eq!(backoff_ms(500), Some(MAX_BACKOFF_MS));
    }

    #[test]
    fn only_the_transition_reports_as_just_opened() {
        let breaker = CircuitBreaker::new();
        breaker.record_failure(1, T0);
        breaker.record_failure(1, T0);
        assert!(breaker.record_failure(1, T0).1);
        assert!(!breaker.record_failure(1, T0).1, "already open");
    }

    #[test]
    fn any_success_clears_failures_and_backoff() {
        let breaker = CircuitBreaker::new();
        for _ in 0..4 {
            breaker.record_failure(1, T0);
        }
        assert!(breaker.is_open(1, T0));

        breaker.record_success(1);
        assert!(!breaker.is_open(1, T0));
        assert_eq!(breaker.state(1), BreakerState::default());
    }

    #[test]
    fn state_is_seeded_from_the_row_once() {
        let breaker = CircuitBreaker::new();
        let row = Indexer {
            id: 5,
            consecutive_failures: 3,
            disabled_until: Some(T0 + 60_000),
            ..blank_indexer()
        };
        breaker.seed(&row);
        assert!(breaker.is_open(5, T0));

        breaker.record_success(5);
        breaker.seed(&row);
        assert!(!breaker.is_open(5, T0), "a stale row must not reopen it");
    }

    #[test]
    fn breakers_are_independent_per_indexer() {
        let breaker = CircuitBreaker::new();
        for _ in 0..3 {
            breaker.record_failure(1, T0);
        }
        assert!(breaker.is_open(1, T0));
        assert!(!breaker.is_open(2, T0));
        assert_eq!(breaker.snapshot().len(), 1);
    }

    #[test]
    fn a_zero_rate_limit_is_unlimited() {
        let limiter = RateLimiter::new();
        for _ in 0..100 {
            assert!(limiter.try_consume(1, 0, T0));
        }
    }

    #[test]
    fn a_bucket_holds_one_minute_of_burst_then_blocks() {
        let limiter = RateLimiter::new();
        for _ in 0..3 {
            assert!(limiter.try_consume(1, 3, T0));
        }
        assert!(!limiter.try_consume(1, 3, T0));
    }

    #[test]
    fn tokens_refill_over_time() {
        let limiter = RateLimiter::new();
        for _ in 0..3 {
            limiter.try_consume(1, 3, T0);
        }
        assert!(!limiter.try_consume(1, 3, T0));
        // A third of a minute at 3/min is one token.
        assert!(limiter.try_consume(1, 3, T0 + 20_000));
        assert!(!limiter.try_consume(1, 3, T0 + 20_000));
    }
}
