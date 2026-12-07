//! When the next notification check runs (#32): every interval while checks succeed, later
//! after a rate limit or failure, and whether checks are running late. Kept free of GPUI and
//! clocks so it can be tested on its own.

use std::time::Duration;

/// The longest a failing check waits before trying again.
pub const MAX_BACKOFF: Duration = Duration::from_secs(15 * 60);

/// How a check ended, as far as the schedule cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    /// It ran, or had nothing to do (offline, the demo workspace).
    Done,
    /// Jira's rate limit stopped it, asking for `retry_after_secs` when it said.
    RateLimited { retry_after_secs: Option<u64> },
    /// Anything else stopped it.
    Failed,
}

/// The delays between notification checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckSchedule {
    /// Checks that have failed in a row.
    failures: u32,
}

impl CheckSchedule {
    /// How long to wait after a check that ended with `outcome`, with checks normally every
    /// `interval`. After a failure the wait doubles each time, up to [`MAX_BACKOFF`], and is
    /// never shorter than a rate limit's `Retry-After`.
    pub fn next_delay(&mut self, outcome: CheckOutcome, interval: Duration) -> Duration {
        if outcome == CheckOutcome::Done {
            self.failures = 0;
            return interval;
        }
        self.failures = self.failures.saturating_add(1);
        let factor = 2u32.saturating_pow(self.failures.min(16));
        let backoff = interval.saturating_mul(factor).min(MAX_BACKOFF);
        match outcome {
            CheckOutcome::RateLimited {
                retry_after_secs: Some(secs),
            } => backoff.max(Duration::from_secs(secs)),
            _ => backoff,
        }
    }

    /// Whether checks are running late because the last ones failed.
    pub fn delayed(&self) -> bool {
        self.failures > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    /// Checks that succeed, or have nothing to do, run every interval.
    #[test]
    fn checks_run_every_interval_while_they_succeed() {
        let mut schedule = CheckSchedule::default();
        assert_eq!(schedule.next_delay(CheckOutcome::Done, MINUTE), MINUTE);
        assert!(!schedule.delayed());
    }

    /// Each failure in a row doubles the wait, up to fifteen minutes, and the first success
    /// returns to the interval.
    #[test]
    fn failures_back_off_until_a_check_succeeds() {
        let mut schedule = CheckSchedule::default();
        assert_eq!(
            schedule.next_delay(CheckOutcome::Failed, MINUTE),
            2 * MINUTE
        );
        assert_eq!(
            schedule.next_delay(CheckOutcome::Failed, MINUTE),
            4 * MINUTE
        );
        assert!(schedule.delayed());
        for _ in 0..40 {
            schedule.next_delay(CheckOutcome::Failed, MINUTE);
        }
        assert_eq!(
            schedule.next_delay(CheckOutcome::Failed, MINUTE),
            MAX_BACKOFF
        );
        assert_eq!(schedule.next_delay(CheckOutcome::Done, MINUTE), MINUTE);
        assert!(!schedule.delayed());
    }

    /// A rate limit backs off too, and never retries before Jira's `Retry-After`.
    #[test]
    fn a_rate_limit_waits_at_least_as_long_as_jira_asks() {
        let mut schedule = CheckSchedule::default();
        let limited = |secs| CheckOutcome::RateLimited {
            retry_after_secs: secs,
        };
        assert_eq!(schedule.next_delay(limited(Some(600)), MINUTE), 10 * MINUTE);
        assert_eq!(schedule.next_delay(limited(Some(5)), MINUTE), 4 * MINUTE);
        assert_eq!(schedule.next_delay(limited(None), MINUTE), 8 * MINUTE);
    }
}
