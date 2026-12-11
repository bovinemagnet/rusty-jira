//! What the status bar's two lights show (#46): whether the app is talking to Jira and how near
//! its rate limits it is, and whether the connection works. Free of GPUI, so the rules are
//! tested by themselves.

use crate::workspace::format_wait;
use chrono::{DateTime, Utc};
use rusty_jira_domain::{
    ConnectionProblem, JiraStatus, LimitReached, QuotaKind, QuotaReport, RateLimitReason,
    RequestOutcome,
};

/// The activity light.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityLight {
    Idle,
    Fetching,
    /// Jira said a limit is near, or one was reached in the last few minutes.
    NearLimit,
    /// Jira refused a request because of a limit, and none sent since has succeeded.
    RateLimited,
}

impl ActivityLight {
    pub fn of(status: &JiraStatus, now: DateTime<Utc>) -> Self {
        if status.rate_limited() {
            Self::RateLimited
        } else if status.near_limit(now) {
            Self::NearLimit
        } else if status.busy() {
            Self::Fetching
        } else {
            Self::Idle
        }
    }

    /// The text beside the light, so its colour is never the only sign.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Fetching => "Fetching",
            Self::NearLimit => "Near limit",
            Self::RateLimited => "Rate limited",
        }
    }
}

/// The connection light.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionLight {
    /// The workspace has not loaded, or is connecting.
    Off,
    /// Connected, or showing the demo.
    Connected,
    /// The site is open offline.
    Offline,
    Problem(ConnectionProblem),
}

impl ConnectionLight {
    /// `offline` is whether the workspace shown is offline, or `None` before one is.
    pub fn of(offline: Option<bool>, problem: Option<ConnectionProblem>) -> Self {
        match (offline, problem) {
            (None, _) => Self::Off,
            (Some(true), _) => Self::Offline,
            (Some(false), Some(problem)) => Self::Problem(problem),
            (Some(false), None) => Self::Connected,
        }
    }
}

/// What a connection problem is called beside its light.
pub fn problem_label(problem: ConnectionProblem) -> &'static str {
    match problem {
        ConnectionProblem::SignInRejected => "Sign in again",
        ConnectionProblem::Unreachable => "Can't reach Jira",
        ConnectionProblem::NotSecure => "Can't connect to Jira securely",
        ConnectionProblem::NotJira => "Something other than Jira is answering",
        ConnectionProblem::Unavailable(_) => "Jira is unavailable",
    }
}

/// The lines shown on hovering over the activity light. Limits are only ever what Jira
/// reported, and the app's own counts are called that. `clock` writes a time of day.
pub fn activity_details(
    status: &JiraStatus,
    now: DateTime<Utc>,
    clock: impl Fn(DateTime<Utc>) -> String,
) -> Vec<String> {
    let mut lines = vec![
        match (status.in_flight, status.queued) {
            (0, 0) => "No requests in flight".to_owned(),
            (sent, waiting) => format!(
                "{} in flight and {waiting} waiting, at most {} at a time",
                count(sent, "request", "requests"),
                status.max_in_flight
            ),
        },
        match status.last_request {
            None => "No request sent yet".to_owned(),
            Some(last) => format!(
                "Last request: {}, {}",
                clock(last.at),
                outcome_text(last.outcome)
            ),
        },
    ];
    let counted_only = lines.len();
    if let Some(reached) = status.limit_reached {
        lines.push(limit_reached_text(&reached, now, &clock));
    }
    if status.near_limit_at.is_some() && status.near_limit(now) {
        lines.push("Jira says a rate limit is near".to_owned());
    }
    if let Some(burst) = status.burst {
        lines.push(format!(
            "Per-second limit at {}: {} left for the part of Jira asked",
            clock(burst.at),
            left_of(burst.remaining, burst.limit)
        ));
    }
    for quota in &status.quotas {
        lines.push(quota_text(quota, &clock));
    }
    if lines.len() == counted_only {
        lines.push("Jira has not reported any rate limits".to_owned());
    }
    let hour = status.hour.at(now);
    lines.push(format!(
        "Counted by this app this hour: {}, {} rate limited, {}",
        count(hour.requests as usize, "request", "requests"),
        hour.rate_limited,
        count(hour.retries as usize, "retry", "retries")
    ));
    lines
}

fn count(n: usize, one: &str, many: &str) -> String {
    let name = if n == 1 { one } else { many };
    format!("{n} {name}")
}

/// What is left of a limit, as far as Jira said.
fn left_of(left: Option<u64>, limit: Option<u64>) -> String {
    let say =
        |n: Option<u64>| n.map_or_else(|| "an unreported number".to_owned(), |n| n.to_string());
    format!("{} of {}", say(left), say(limit))
}

fn outcome_text(outcome: RequestOutcome) -> String {
    match outcome {
        RequestOutcome::Succeeded => "succeeded".to_owned(),
        RequestOutcome::RateLimited => "rate limited".to_owned(),
        RequestOutcome::SignInRejected => "sign-in rejected".to_owned(),
        RequestOutcome::Refused(code) => format!("refused (HTTP {code})"),
        RequestOutcome::ServerError(code) => format!("Jira failed (HTTP {code})"),
        RequestOutcome::Unreadable => "not an answer from Jira".to_owned(),
        RequestOutcome::NoAnswer => "no answer".to_owned(),
    }
}

fn limit_reached_text(
    reached: &LimitReached,
    now: DateTime<Utc>,
    clock: &impl Fn(DateTime<Utc>) -> String,
) -> String {
    let reason = match reached.reason {
        Some(RateLimitReason::GlobalQuota) => "the hourly quota for this app is used up",
        Some(RateLimitReason::SiteQuota) => "the hourly quota for this site is used up",
        Some(RateLimitReason::Burst) => "too many requests a second",
        Some(RateLimitReason::IssueWrites) => "too many changes to one issue",
        None => "Jira did not say which limit",
    };
    let next = match reached.retry_at {
        _ if reached.passed => "Requests have succeeded since".to_owned(),
        None => "Jira did not say how long to wait".to_owned(),
        Some(at) => match (at - now).to_std() {
            Ok(wait) if !wait.is_zero() => format!(
                "Jira said to try again at {}, in {}",
                clock(at),
                format_wait(wait)
            ),
            _ => "It can be tried again now".to_owned(),
        },
    };
    format!("Rate limited at {}: {reason}. {next}", clock(reached.at))
}

fn quota_text(quota: &QuotaReport, clock: &impl Fn(DateTime<Utc>) -> String) -> String {
    let at = clock(quota.at);
    let whose = match quota.kind {
        QuotaKind::Global => "this app",
        QuotaKind::Site => "this site",
        QuotaKind::Burst => {
            let left = match (quota.remaining, quota.quota) {
                (None, Some(limit)) => format!("{limit} requests"),
                (left, limit) => format!("{} left", left_of(left, limit)),
            };
            return format!("Per-second limit at {at}: {left} for the part of Jira asked");
        }
    };
    let left = match (quota.remaining, quota.quota) {
        (None, total) => format!(
            "{}Jira reports what is left only when it runs low",
            total.map_or_else(String::new, |total| format!("{total} points. "))
        ),
        (left, total) => {
            let resets = quota
                .resets_at
                .map(|at| format!(", resets at {}", clock(at)));
            format!(
                "{} points left{}",
                left_of(left, total),
                resets.unwrap_or_default()
            )
        }
    };
    format!("Hourly quota for {whose} at {at}: {left}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use rusty_jira_domain::{BurstReport, LastRequest};

    fn now() -> DateTime<Utc> {
        // 08:00:00 in UTC.
        DateTime::from_timestamp(1_800_000_000, 0).expect("time")
    }

    fn after(seconds: i64) -> DateTime<Utc> {
        now() + TimeDelta::seconds(seconds)
    }

    fn reached(passed: bool) -> Option<LimitReached> {
        Some(LimitReached {
            at: now(),
            reason: Some(RateLimitReason::Burst),
            retry_at: Some(after(9)),
            passed,
        })
    }

    fn busy() -> JiraStatus {
        JiraStatus {
            in_flight: 2,
            queued: 1,
            max_in_flight: 6,
            ..JiraStatus::default()
        }
    }

    fn lines(status: &JiraStatus, at: DateTime<Utc>) -> Vec<String> {
        activity_details(status, at, |at| at.format("%H:%M:%S").to_string())
    }

    #[test]
    fn the_activity_light_shows_the_most_pressing_state() {
        use ActivityLight::*;
        let near = JiraStatus {
            limit_reached: reached(true),
            ..busy()
        };
        let limited = JiraStatus {
            limit_reached: reached(false),
            ..busy()
        };
        let queued = JiraStatus {
            in_flight: 0,
            ..busy()
        };
        for (status, light) in [
            (JiraStatus::default(), Idle),
            (busy(), Fetching),
            (queued, Fetching),
            (near.clone(), NearLimit),
            (limited.clone(), RateLimited),
        ] {
            assert_eq!(ActivityLight::of(&status, now()), light, "{status:?}");
        }
        let later = after(3_600);
        assert_eq!(ActivityLight::of(&near, later), Fetching);
        assert_eq!(ActivityLight::of(&limited, later), RateLimited);
    }

    #[test]
    fn the_connection_light_shows_a_problem_unless_offline() {
        use ConnectionLight::*;
        let problem = ConnectionProblem::Unreachable;
        for (offline, found, light) in [
            (None, None, Off),
            (None, Some(problem), Off),
            (Some(false), None, Connected),
            (Some(false), Some(problem), Problem(problem)),
            (Some(true), None, Offline),
            (Some(true), Some(problem), Offline),
        ] {
            assert_eq!(ConnectionLight::of(offline, found), light, "{offline:?}");
        }
    }

    #[test]
    fn the_details_say_so_when_jira_has_reported_no_limits() {
        assert_eq!(
            lines(&JiraStatus::default(), now()),
            [
                "No requests in flight",
                "No request sent yet",
                "Jira has not reported any rate limits",
                "Counted by this app this hour: 0 requests, 0 rate limited, 0 retries",
            ]
        );
    }

    #[test]
    fn the_details_show_what_jira_reported_and_what_the_app_counted() {
        let mut status = JiraStatus {
            last_request: Some(LastRequest {
                at: now(),
                outcome: RequestOutcome::Refused(404),
            }),
            burst: Some(BurstReport {
                at: now(),
                limit: Some(350),
                remaining: Some(20),
            }),
            quotas: vec![
                QuotaReport {
                    kind: QuotaKind::Global,
                    at: now(),
                    quota: Some(65_000),
                    window_secs: Some(3_600),
                    remaining: Some(9_000),
                    resets_at: Some(after(600)),
                },
                QuotaReport {
                    kind: QuotaKind::Site,
                    at: now(),
                    quota: Some(100_000),
                    window_secs: Some(3_600),
                    remaining: None,
                    resets_at: Some(after(600)),
                },
            ],
            near_limit_at: Some(now()),
            ..busy()
        };
        status.hour = status.hour.at(now());
        status.hour.requests = 12;
        status.hour.rate_limited = 1;
        status.hour.retries = 1;
        assert_eq!(
            lines(&status, after(1)),
            [
                "2 requests in flight and 1 waiting, at most 6 at a time",
                "Last request: 08:00:00, refused (HTTP 404)",
                "Jira says a rate limit is near",
                "Per-second limit at 08:00:00: 20 of 350 left for the part of Jira asked",
                "Hourly quota for this app at 08:00:00: 9000 of 65000 points left, resets at \
                 08:10:00",
                "Hourly quota for this site at 08:00:00: 100000 points. Jira reports what is \
                 left only when it runs low",
                "Counted by this app this hour: 12 requests, 1 rate limited, 1 retry",
            ]
        );
        assert!(!lines(&status, after(600)).contains(&"Jira says a rate limit is near".to_owned()));
        let next_hour = lines(&status, after(3_600));
        assert_eq!(
            next_hour.last().map(String::as_str),
            Some("Counted by this app this hour: 0 requests, 0 rate limited, 0 retries")
        );
    }

    #[test]
    fn the_details_say_which_limit_was_reached_and_how_long_to_wait() {
        let limited = JiraStatus {
            limit_reached: reached(false),
            ..JiraStatus::default()
        };
        assert_eq!(
            lines(&limited, after(2))[2],
            "Rate limited at 08:00:00: too many requests a second. Jira said to try again at \
             08:00:09, in 7 s"
        );
        for over in [9, 10] {
            assert_eq!(
                lines(&limited, after(over))[2],
                "Rate limited at 08:00:00: too many requests a second. It can be tried again now"
            );
        }
        let passed = JiraStatus {
            limit_reached: reached(true),
            ..JiraStatus::default()
        };
        assert_eq!(
            lines(&passed, after(2))[2],
            "Rate limited at 08:00:00: too many requests a second. Requests have succeeded since"
        );
        for (reason, text) in [
            (
                Some(RateLimitReason::GlobalQuota),
                "the hourly quota for this app is used up",
            ),
            (
                Some(RateLimitReason::SiteQuota),
                "the hourly quota for this site is used up",
            ),
            (
                Some(RateLimitReason::IssueWrites),
                "too many changes to one issue",
            ),
            (None, "Jira did not say which limit"),
        ] {
            let status = JiraStatus {
                limit_reached: Some(LimitReached {
                    at: now(),
                    reason,
                    retry_at: None,
                    passed: false,
                }),
                ..JiraStatus::default()
            };
            assert_eq!(
                lines(&status, now())[2],
                format!("Rate limited at 08:00:00: {text}. Jira did not say how long to wait")
            );
        }
    }
}
