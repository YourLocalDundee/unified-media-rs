//! When a background job runs.
//!
//! The TS scheduler uses cron expressions, but only ever five shapes of them: every N minutes,
//! every N hours on a given minute, hourly on the hour, and daily at a given time. All five are
//! "a period, and an offset into that period", which is what this models — no cron parser, and no
//! expression this cannot express being silently mis-scheduled.
//!
//! Ticks are aligned to the wall clock rather than to process start, so restarting the service does
//! not shift every job's schedule. Two processes started minutes apart still tick together.

use std::time::Duration;

/// A recurring schedule: fire every `period`, `offset` into each period.
///
/// Both are measured from the Unix epoch, which is midnight UTC on a day boundary, so a daily
/// schedule lands at the intended wall-clock time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    period: Duration,
    offset: Duration,
}

impl Schedule {
    /// Every `minutes` minutes, on the boundary. `*/5 * * * *`.
    pub const fn every_minutes(minutes: u64) -> Self {
        Self {
            period: Duration::from_secs(minutes * 60),
            offset: Duration::ZERO,
        }
    }

    /// Every `hours` hours, at `minute` past. `20 */6 * * *`.
    pub const fn every_hours_at(hours: u64, minute: u64) -> Self {
        Self {
            period: Duration::from_secs(hours * 3600),
            offset: Duration::from_secs(minute * 60),
        }
    }

    /// Once a day at `hour:minute` UTC. `40 3 * * *`.
    pub const fn daily_at(hour: u64, minute: u64) -> Self {
        Self {
            period: Duration::from_secs(24 * 3600),
            offset: Duration::from_secs(hour * 3600 + minute * 60),
        }
    }

    pub fn period(&self) -> Duration {
        self.period
    }

    /// How long to wait, from `now_secs` since the epoch, for the next firing.
    ///
    /// Never zero: a job that has just run at exactly its boundary waits a full period rather than
    /// firing twice on the same instant.
    pub fn wait_from(&self, now_secs: u64) -> Duration {
        let period = self.period.as_secs().max(1);
        let offset = self.offset.as_secs() % period;
        let since = now_secs % period;
        let wait = if since < offset {
            offset - since
        } else {
            period - (since - offset)
        };
        Duration::from_secs(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-08-20T00:00:00Z — a day boundary, so the arithmetic below is readable.
    const MIDNIGHT: u64 = 1_787_270_400;

    #[test]
    fn a_minute_schedule_lands_on_the_boundary() {
        let every_five = Schedule::every_minutes(5);
        assert_eq!(
            every_five.wait_from(MIDNIGHT).as_secs(),
            300,
            "a full period, not zero"
        );
        assert_eq!(every_five.wait_from(MIDNIGHT + 60).as_secs(), 240);
        assert_eq!(every_five.wait_from(MIDNIGHT + 299).as_secs(), 1);
    }

    #[test]
    fn an_offset_schedule_fires_at_the_minute_past() {
        // 20 */6 * * * — six-hourly, twenty past.
        let lists = Schedule::every_hours_at(6, 20);
        assert_eq!(lists.wait_from(MIDNIGHT).as_secs(), 20 * 60);
        assert_eq!(lists.wait_from(MIDNIGHT + 20 * 60).as_secs(), 6 * 3600);
        // One second past the firing point waits almost a whole period.
        assert_eq!(
            lists.wait_from(MIDNIGHT + 20 * 60 + 1).as_secs(),
            6 * 3600 - 1
        );
    }

    #[test]
    fn a_daily_schedule_lands_at_the_wall_clock_time() {
        // 40 3 * * * — the collection sync.
        let collections = Schedule::daily_at(3, 40);
        assert_eq!(
            collections.wait_from(MIDNIGHT).as_secs(),
            3 * 3600 + 40 * 60
        );
        // Just after it fires, the next one is a day away.
        let just_after = MIDNIGHT + 3 * 3600 + 40 * 60 + 1;
        assert_eq!(collections.wait_from(just_after).as_secs(), 24 * 3600 - 1);
    }

    #[test]
    fn ticks_are_aligned_to_the_clock_not_to_process_start() {
        // Two processes started 90 seconds apart still tick together, so a restart does not shift
        // the schedule.
        let every_five = Schedule::every_minutes(5);
        let first = MIDNIGHT + 30;
        let second = MIDNIGHT + 120;
        assert_eq!(
            first + every_five.wait_from(first).as_secs(),
            second + every_five.wait_from(second).as_secs()
        );
    }
}
