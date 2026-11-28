//! When a background job runs.
//!
//! The old app schedulers use cron expressions, but only ever a handful of shapes: every N minutes,
//! every N hours on a given minute, hourly on the hour, daily at a given time, and weekly on a
//! given day. All of them are "a period, and an offset into that period", which is what this
//! models — no cron parser, and no expression this cannot express being silently mis-scheduled.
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

    /// Once a week, on `day` at `hour:minute` UTC. `30 2 * * 0`.
    ///
    /// The offset is measured from the epoch like every other one here, and **the epoch was a
    /// Thursday** — 1970-01-01 — so a seven-day period does not start on a Sunday or a Monday.
    /// [`Weekday::days_after_epoch`] is what carries that; getting it wrong shifts a weekly job by
    /// days, which is the sort of thing that runs for months before anyone notices.
    pub const fn weekly_at(day: Weekday, hour: u64, minute: u64) -> Self {
        Self {
            period: Duration::from_secs(7 * 24 * 3600),
            offset: Duration::from_secs(
                day.days_after_epoch() * 24 * 3600 + hour * 3600 + minute * 60,
            ),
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

/// A day of the week, for [`Schedule::weekly_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// How many days into a seven-day period from the epoch this day falls.
    ///
    /// 1970-01-01 was a Thursday, so Thursday is day zero of every such period. This is the one
    /// piece of calendar knowledge in the module, and it is here rather than spread across the
    /// callers for exactly that reason.
    pub const fn days_after_epoch(self) -> u64 {
        match self {
            Self::Thursday => 0,
            Self::Friday => 1,
            Self::Saturday => 2,
            Self::Sunday => 3,
            Self::Monday => 4,
            Self::Tuesday => 5,
            Self::Wednesday => 6,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-08-21T00:00:00Z — a Friday, and a day boundary, so the arithmetic below is readable.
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
    fn a_weekly_schedule_lands_on_the_right_day() {
        // 30 2 * * 0 — the subtitle recheck, Sunday at half past two.
        let recheck = Schedule::weekly_at(Weekday::Sunday, 2, 30);

        // MIDNIGHT is Friday 2026-08-21. The next Sunday 02:30 UTC is 2026-08-23T02:30:00Z,
        // which is two days and two and a half hours later.
        assert_eq!(
            recheck.wait_from(MIDNIGHT).as_secs(),
            2 * 24 * 3600 + 2 * 3600 + 30 * 60
        );

        // Landing exactly on it waits a full week rather than firing twice.
        let sunday_0230 = MIDNIGHT + 2 * 24 * 3600 + 2 * 3600 + 30 * 60;
        assert_eq!(recheck.wait_from(sunday_0230).as_secs(), 7 * 24 * 3600);
        assert_eq!(recheck.wait_from(sunday_0230 - 1).as_secs(), 1);
    }

    #[test]
    fn the_epoch_was_a_thursday_and_the_weekday_table_says_so() {
        // The whole weekly calculation rests on this. An off-by-one here shifts a weekly job by a
        // day and nothing else fails.
        assert_eq!(Weekday::Thursday.days_after_epoch(), 0);
        assert_eq!(Weekday::Sunday.days_after_epoch(), 3);
        assert_eq!(Weekday::Wednesday.days_after_epoch(), 6);

        // Midnight on the epoch itself is a Thursday, so a Thursday-midnight weekly schedule
        // waits a whole period from there rather than any part of one.
        let thursday_midnight = Schedule::weekly_at(Weekday::Thursday, 0, 0);
        assert_eq!(thursday_midnight.wait_from(0).as_secs(), 7 * 24 * 3600);
    }

    #[test]
    fn every_weekday_is_a_distinct_day_of_the_same_week() {
        // Every day fires within one week of MIDNIGHT, exactly once, on its own day.
        let days = [
            Weekday::Monday,
            Weekday::Tuesday,
            Weekday::Wednesday,
            Weekday::Thursday,
            Weekday::Friday,
            Weekday::Saturday,
            Weekday::Sunday,
        ];
        let mut fire_days: Vec<u64> = days
            .iter()
            .map(|&day| {
                let wait = Schedule::weekly_at(day, 12, 0)
                    .wait_from(MIDNIGHT)
                    .as_secs();
                assert!(wait <= 7 * 24 * 3600, "{day:?} fires more than a week out");
                (MIDNIGHT + wait) / 86400
            })
            .collect();
        fire_days.sort_unstable();
        fire_days.dedup();
        assert_eq!(fire_days.len(), 7, "two weekdays landed on the same day");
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
