//! Reads what Jira's answers say about its rate limits (#46).
//!
//! <https://developer.atlassian.com/cloud/jira/platform/rate-limiting/>. Quotas arrive in
//! `RateLimit-Policy` and `RateLimit`, with `Beta-` before the name while Jira does not enforce
//! them. Other `Beta-` and `X-Beta-` headers describe limits that were not applied, so they are
//! not read: only an HTTP 429 means a limit was reached.

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::header::HeaderMap;
use rusty_jira_domain::{BurstReport, QuotaKind, QuotaReport, RateLimitReason};

/// What one answer said. A part it did not mention, or that could not be read, is empty.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ReportedLimits {
    pub(crate) near_limit: bool,
    pub(crate) burst: Option<BurstReport>,
    pub(crate) quotas: Vec<QuotaReport>,
    /// Why a request was refused, sent with HTTP 429.
    pub(crate) reason: Option<RateLimitReason>,
    /// When the limit reached resets, sent with HTTP 429.
    pub(crate) resets_at: Option<DateTime<Utc>>,
}

pub(crate) fn read(headers: &HeaderMap, now: DateTime<Utc>) -> ReportedLimits {
    let text = |name: &str| headers.get(name)?.to_str().ok().map(str::trim);
    let number = |name: &str| text(name)?.parse::<u64>().ok();
    let (limit, remaining) = (number("x-ratelimit-limit"), number("x-ratelimit-remaining"));
    ReportedLimits {
        near_limit: text("x-ratelimit-nearlimit").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        burst: (limit.is_some() || remaining.is_some()).then_some(BurstReport {
            at: now,
            limit,
            remaining,
        }),
        quotas: read_quotas(headers, now),
        reason: text("ratelimit-reason").and_then(|reason| match reason {
            "jira-quota-global-based" => Some(RateLimitReason::GlobalQuota),
            "jira-quota-tenant-based" => Some(RateLimitReason::SiteQuota),
            "jira-burst-based" => Some(RateLimitReason::Burst),
            "jira-per-issue-on-write" => Some(RateLimitReason::IssueWrites),
            _ => None,
        }),
        resets_at: text("x-ratelimit-reset")
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&Utc)),
    }
}

/// Reads entries such as `"global-app-quota";q=65000;w=3600`, separated by commas. There may be
/// any number, in any order, and of kinds this app does not know, which are left out.
fn read_quotas(headers: &HeaderMap, now: DateTime<Utc>) -> Vec<QuotaReport> {
    let mut quotas: Vec<QuotaReport> = Vec::new();
    for name in [
        "ratelimit-policy",
        "ratelimit",
        "beta-ratelimit-policy",
        "beta-ratelimit",
    ] {
        let lines = headers.get_all(name).iter();
        for entry in lines
            .filter_map(|line| line.to_str().ok())
            .flat_map(entries)
        {
            let mut parts = entry.into_iter();
            let kind = match parts.next().map(str::trim) {
                Some(r#""global-app-quota""#) => QuotaKind::Global,
                Some(r#""tenant-app-quota""#) => QuotaKind::Site,
                Some(r#""jira-burst-based""#) => QuotaKind::Burst,
                _ => continue,
            };
            let at = quotas.iter().position(|quota| quota.kind == kind);
            let at = at.unwrap_or_else(|| {
                quotas.push(QuotaReport {
                    kind,
                    at: now,
                    quota: None,
                    window_secs: None,
                    remaining: None,
                    resets_at: None,
                });
                quotas.len() - 1
            });
            let quota = &mut quotas[at];
            for (key, value) in parts.filter_map(|part| part.split_once('=')) {
                let Ok(value) = value.trim().parse::<u64>() else {
                    continue;
                };
                match key.trim() {
                    "q" => quota.quota = Some(value),
                    "w" => quota.window_secs = Some(value),
                    "r" => quota.remaining = Some(value),
                    "t" => quota.resets_at = seconds_after(now, value),
                    _ => {}
                }
            }
        }
    }
    quotas
}

/// The comma-separated entries of `line`, each split at its semicolons, leaving alone any comma
/// or semicolon inside double quotes.
fn entries(line: &str) -> Vec<Vec<&str>> {
    let mut entries = vec![Vec::new()];
    let (mut quoted, mut start) = (false, 0);
    for (at, character) in line.char_indices() {
        match character {
            '"' => quoted = !quoted,
            ',' | ';' if !quoted => {
                if let Some(entry) = entries.last_mut() {
                    entry.push(&line[start..at]);
                }
                start = at + 1;
                if character == ',' {
                    entries.push(Vec::new());
                }
            }
            _ => {}
        }
    }
    if let Some(entry) = entries.last_mut() {
        entry.push(&line[start..]);
    }
    entries
}

/// `seconds` after `now`, or `None` for a time too far ahead to be real.
pub(crate) fn seconds_after(now: DateTime<Utc>, seconds: u64) -> Option<DateTime<Utc>> {
    let wait = TimeDelta::try_seconds(i64::try_from(seconds).ok()?)?;
    now.checked_add_signed(wait)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderName, HeaderValue};

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).expect("time")
    }

    fn read_all(lines: &[(&'static str, &'static str)]) -> ReportedLimits {
        let mut headers = HeaderMap::new();
        for (name, value) in lines {
            headers.append(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        read(&headers, now())
    }

    fn quota(
        kind: QuotaKind,
        quota: Option<(u64, u64)>,
        remaining: Option<u64>,
        resets_in: Option<i64>,
    ) -> QuotaReport {
        QuotaReport {
            kind,
            at: now(),
            quota: quota.map(|(total, _)| total),
            window_secs: quota.map(|(_, window)| window),
            remaining,
            resets_at: resets_in.map(|secs| now() + TimeDelta::seconds(secs)),
        }
    }

    /// The examples on Atlassian's page.
    #[test]
    fn quotas_are_read_as_atlassian_documents_them() {
        let global = Some((65_000, 3_600));
        assert_eq!(
            read_all(&[
                (
                    "beta-ratelimit-policy",
                    r#""global-app-quota";q=65000;w=3600"#
                ),
                ("beta-ratelimit", r#""global-app-quota";t=3200"#),
            ])
            .quotas,
            [quota(QuotaKind::Global, global, None, Some(3_200))]
        );
        assert_eq!(
            read_all(&[("beta-ratelimit", r#""global-app-quota";r=0;t=50"#)]).quotas,
            [quota(QuotaKind::Global, None, Some(0), Some(50))]
        );
        let both = [
            quota(QuotaKind::Global, global, None, Some(200)),
            quota(QuotaKind::Burst, Some((100, 1)), Some(90), Some(1)),
        ];
        assert_eq!(
            read_all(&[
                (
                    "beta-ratelimit-policy",
                    r#""global-app-quota";q=65000;w=3600,"jira-burst-based";q=100;w=1"#,
                ),
                (
                    "beta-ratelimit",
                    r#""global-app-quota";t=200,"jira-burst-based";r=90;t=1"#,
                ),
            ])
            .quotas,
            both
        );
        // One limit enforced, the other not yet.
        assert_eq!(
            read_all(&[
                ("ratelimit-policy", r#""global-app-quota";q=65000;w=3600"#),
                ("ratelimit", r#""global-app-quota";t=200"#),
                ("beta-ratelimit-policy", r#""jira-burst-based";q=100;w=1"#),
                ("beta-ratelimit", r#""jira-burst-based";r=90;t=1"#),
            ])
            .quotas,
            both
        );
    }

    #[test]
    fn unexpected_quota_text_is_left_out() {
        assert_eq!(
            read_all(&[(
                "ratelimit",
                r#" "new,kind;of=limit";r=1;t=1 , "tenant-app-quota" ; t=9 ; x=? ; r=12 , ,;,"#,
            )])
            .quotas,
            [quota(QuotaKind::Site, None, Some(12), Some(9))]
        );
        assert_eq!(
            read_all(&[(
                "ratelimit",
                r#""global-app-quota";r=-4;t=99999999999999999999,"#
            )])
            .quotas,
            [quota(QuotaKind::Global, None, None, None)]
        );
        assert_eq!(
            read_all(&[("ratelimit", r#""global-app-quota";t=18446744073709551615"#)]).quotas,
            [quota(QuotaKind::Global, None, None, None)]
        );
        // A separator inside quotes separates nothing.
        assert_eq!(
            read_all(&[("ratelimit", r#""global-app-quota";note="a,b;r=1";r=9"#)]).quotas,
            [quota(QuotaKind::Global, None, Some(9), None)]
        );
        for text in ["", r#"""#, "global-app-quota;r=1", r#""global-app-quota"#] {
            assert_eq!(
                read_all(&[("ratelimit", text)]),
                ReportedLimits::default(),
                "{text}"
            );
        }
    }

    #[test]
    fn a_refusal_names_its_limit_and_when_it_resets() {
        let refused = read_all(&[
            ("x-ratelimit-limit", "350"),
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "2027-01-15T08:00:09Z"),
            ("ratelimit-reason", "jira-burst-based"),
        ]);
        assert_eq!(
            refused.burst,
            Some(BurstReport {
                at: now(),
                limit: Some(350),
                remaining: Some(0),
            })
        );
        assert_eq!(refused.reason, Some(RateLimitReason::Burst));
        assert_eq!(refused.resets_at, Some(now() + TimeDelta::seconds(9)));
        assert!(!refused.near_limit);
        for (text, reason) in [
            (
                "jira-quota-global-based",
                Some(RateLimitReason::GlobalQuota),
            ),
            ("jira-quota-tenant-based", Some(RateLimitReason::SiteQuota)),
            (
                "jira-per-issue-on-write",
                Some(RateLimitReason::IssueWrites),
            ),
            ("jira-something-new", None),
        ] {
            assert_eq!(read_all(&[("ratelimit-reason", text)]).reason, reason);
        }
    }

    #[test]
    fn only_what_jira_enforces_is_read_outside_the_quotas() {
        assert!(read_all(&[("x-ratelimit-nearlimit", "true")]).near_limit);
        assert!(!read_all(&[("x-ratelimit-nearlimit", "false")]).near_limit);
        assert_eq!(
            read_all(&[
                ("x-ratelimit-limit", "many"),
                ("x-ratelimit-reset", "soon"),
                ("x-beta-ratelimit-nearlimit", "true"),
                ("x-beta-ratelimit-limit", "350"),
                ("x-beta-ratelimit-reason", "jira-burst-based"),
                ("beta-retry-after", "50"),
            ]),
            ReportedLimits::default()
        );
    }
}
