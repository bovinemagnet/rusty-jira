//! What the app's requests to Jira are doing, and what Jira last said about its rate limits
//! (#46). Plain data: the Jira adapter fills it in and the status bar shows it.

use chrono::{DateTime, Duration, Utc};

/// How long a reached limit, or a limit Jira said was near without saying until when, counts as
/// near.
const NEAR_LIMIT_MEMORY: Duration = Duration::minutes(5);

/// The requests of one connection to Jira, and what its answers said.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JiraStatus {
    /// Requests sent and not yet answered in full.
    pub in_flight: usize,
    /// Requests waiting for one of the [`Self::max_in_flight`] places.
    pub queued: usize,
    pub max_in_flight: usize,
    pub last_request: Option<LastRequest>,
    /// Why the connection is not working. `None` once Jira answers again.
    pub problem: Option<ConnectionProblem>,
    /// The last time Jira refused a request because of a rate limit.
    pub limit_reached: Option<LimitReached>,
    /// The per-second limit last reported.
    pub burst: Option<BurstReport>,
    /// The quotas last reported, one of each kind.
    pub quotas: Vec<QuotaReport>,
    /// When Jira last said, without naming it, that a limit was near.
    pub near_limit_at: Option<DateTime<Utc>>,
    pub hour: HourCounts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastRequest {
    pub at: DateTime<Utc>,
    pub outcome: RequestOutcome,
}

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOutcome {
    Succeeded,
    RateLimited,
    /// Jira did not accept the sign-in (HTTP 401).
    SignInRejected,
    /// Jira answered with another 3xx or 4xx status.
    Refused(u16),
    /// Jira answered with a 5xx status.
    ServerError(u16),
    /// The answer was not what Jira sends.
    Unreadable,
    /// No answer, or only part of one, arrived.
    NoAnswer,
}

/// Why the connection to Jira is not working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionProblem {
    SignInRejected,
    /// The network failed or timed out, and retrying did not help.
    Unreachable,
    /// A secure (TLS) connection could not be set up.
    NotSecure,
    /// Something answered, but not as Jira does: with a redirect or a page, as a network's
    /// sign-in page or a proxy may (#145).
    NotJira,
    /// Jira, or a gateway before it, answered that it is unavailable (HTTP 502, 503 or 504),
    /// and retrying did not help.
    Unavailable(u16),
}

/// A request Jira refused because of a rate limit (HTTP 429).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitReached {
    pub at: DateTime<Utc>,
    /// Which limit, when Jira said so in a way this app knows.
    pub reason: Option<RateLimitReason>,
    /// When Jira said to ask again.
    pub retry_at: Option<DateTime<Utc>>,
    /// Whether a request sent since has succeeded.
    pub passed: bool,
}

/// The limit behind an HTTP 429, as Jira names it in `RateLimit-Reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitReason {
    /// The app's hourly quota, shared by every site it is used with.
    GlobalQuota,
    /// The app's hourly quota for this site.
    SiteQuota,
    /// Too many requests a second to one part of Jira.
    Burst,
    /// Too many writes to one issue.
    IssueWrites,
}

/// The per-second limit, as `X-RateLimit-Limit` and `X-RateLimit-Remaining` report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BurstReport {
    pub at: DateTime<Utc>,
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
}

/// Whose quota a [`QuotaReport`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaKind {
    Global,
    Site,
    Burst,
}

/// One quota as Jira reported it. A part Jira did not give is `None`, never worked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaReport {
    pub kind: QuotaKind,
    pub at: DateTime<Utc>,
    pub quota: Option<u64>,
    pub window_secs: Option<u64>,
    /// What is left. Jira leaves it out while the app is well within the quota.
    pub remaining: Option<u64>,
    pub resets_at: Option<DateTime<Utc>>,
}

impl QuotaReport {
    /// Whether under a fifth of this quota was left, and it has not been reset since. The
    /// per-second limit never counts: it is full again before anyone could act on it.
    fn near(&self, now: DateTime<Utc>) -> bool {
        // Jira sends what is left only when little is, so without the total that is enough.
        let low = self.remaining.is_some_and(|left| {
            self.quota
                .is_none_or(|quota| left.saturating_mul(5) <= quota)
        });
        let until = self.resets_at.unwrap_or(self.at + NEAR_LIMIT_MEMORY);
        self.kind != QuotaKind::Burst && low && now < until
    }
}

/// What the app itself counted in one clock hour, the period of Jira's quotas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HourCounts {
    /// Hours since 1970, in UTC.
    hour: i64,
    pub requests: u32,
    pub rate_limited: u32,
    pub retries: u32,
}

impl HourCounts {
    /// The counts for the hour `now` is in: these, or none yet if the hour has changed.
    pub fn at(self, now: DateTime<Utc>) -> Self {
        let hour = now.timestamp().div_euclid(3_600);
        if self.hour == hour {
            return self;
        }
        Self {
            hour,
            ..Self::default()
        }
    }
}

impl JiraStatus {
    /// Whether any request is being sent or waiting to be.
    pub fn busy(&self) -> bool {
        self.in_flight + self.queued > 0
    }

    /// Whether Jira refused a request because of a rate limit, and none sent since succeeded.
    pub fn rate_limited(&self) -> bool {
        self.limit_reached.is_some_and(|reached| !reached.passed)
    }

    /// Whether Jira has said a limit is near, or one was reached in the last few minutes.
    pub fn near_limit(&self, now: DateTime<Utc>) -> bool {
        let reached = self.limit_reached.map(|reached| reached.at);
        self.quotas.iter().any(|quota| quota.near(now))
            || [reached, self.near_limit_at]
                .into_iter()
                .flatten()
                .any(|at| now < at + NEAR_LIMIT_MEMORY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("time")
    }

    fn quota(kind: QuotaKind, quota: Option<u64>, remaining: Option<u64>) -> QuotaReport {
        QuotaReport {
            kind,
            at: at(0),
            quota,
            window_secs: None,
            remaining,
            resets_at: Some(at(600)),
        }
    }

    fn with_quota(report: QuotaReport) -> JiraStatus {
        JiraStatus {
            quotas: vec![report],
            ..JiraStatus::default()
        }
    }

    #[test]
    fn a_quota_is_near_when_under_a_fifth_is_left_until_it_resets() {
        for (kind, total, left, near) in [
            (QuotaKind::Global, Some(65_000), Some(11_000), true),
            (QuotaKind::Site, Some(65_000), Some(0), true),
            // Jira sends what is left only when little is, so it is enough by itself.
            (QuotaKind::Global, None, Some(11_000), true),
            (QuotaKind::Global, Some(65_000), Some(40_000), false),
            (QuotaKind::Global, Some(65_000), None, false),
            // What is left this second says nothing a person could act on.
            (QuotaKind::Burst, Some(100), Some(90), false),
            (QuotaKind::Burst, Some(100), Some(1), false),
        ] {
            let status = with_quota(quota(kind, total, left));
            assert_eq!(
                status.near_limit(at(1)),
                near,
                "{kind:?} {total:?} {left:?}"
            );
            assert!(!status.near_limit(at(600)), "{kind:?} after its reset");
        }
        let no_reset = QuotaReport {
            resets_at: None,
            ..quota(QuotaKind::Global, None, Some(1))
        };
        assert!(with_quota(no_reset).near_limit(at(299)));
        assert!(!with_quota(no_reset).near_limit(at(300)));
    }

    #[test]
    fn a_limit_reached_is_near_for_some_minutes_once_passed() {
        let mut status = JiraStatus {
            limit_reached: Some(LimitReached {
                at: at(0),
                reason: None,
                retry_at: None,
                passed: false,
            }),
            ..JiraStatus::default()
        };
        assert!(status.rate_limited());
        status.limit_reached.as_mut().expect("reached").passed = true;
        assert!(!status.rate_limited());
        assert!(status.near_limit(at(299)));
        assert!(!status.near_limit(at(300)));

        let said_near = JiraStatus {
            near_limit_at: Some(at(0)),
            ..JiraStatus::default()
        };
        assert!(said_near.near_limit(at(299)));
        assert!(!said_near.near_limit(at(300)));
        assert!(!JiraStatus::default().near_limit(at(0)));
    }

    #[test]
    fn counts_start_again_each_hour() {
        let mut counts = HourCounts::default().at(at(0));
        counts.requests = 7;
        // 1,800,000,000 is the start of an hour.
        assert_eq!(counts.at(at(3_599)).requests, 7);
        assert_eq!(counts.at(at(3_600)).requests, 0);
        assert_eq!(counts.at(at(-1)).requests, 0);
    }
}
