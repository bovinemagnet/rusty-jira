//! Keeps count of the client's requests and of what Jira's answers say (#46).

use crate::rate_limits::{self, ReportedLimits, seconds_after};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use rusty_jira_domain::{
    ConnectionProblem, JiraStatus, LastRequest, LimitReached, QuotaReport, RequestOutcome,
};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

/// Publishes a client's [`JiraStatus`] as it changes.
pub(crate) struct StatusTracker {
    status: watch::Sender<JiraStatus>,
    /// How many requests have been sent.
    sent: AtomicU64,
    /// How many had been sent when Jira last refused one because of a rate limit. Only a
    /// success of a later one shows that the limit has passed.
    sent_at_limit: AtomicU64,
}

impl StatusTracker {
    pub(crate) fn new(max_in_flight: usize) -> Self {
        Self {
            status: watch::Sender::new(JiraStatus {
                max_in_flight,
                ..JiraStatus::default()
            }),
            sent: AtomicU64::new(0),
            sent_at_limit: AtomicU64::new(0),
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<JiraStatus> {
        self.status.subscribe()
    }

    /// Counts a request as waiting to be sent, until it is sent or dropped.
    pub(crate) fn queue(&self) -> TrackedRequest<'_> {
        self.status.send_modify(|status| status.queued += 1);
        TrackedRequest {
            tracker: self,
            number: None,
        }
    }

    /// Records that the answer just counted as a success was not what Jira sends (#145).
    pub(crate) fn not_jira(&self) {
        self.status.send_modify(|status| {
            status.last_request = Some(LastRequest {
                at: Utc::now(),
                outcome: RequestOutcome::Unreadable,
            });
            status.problem = Some(ConnectionProblem::NotJira);
        });
    }

    /// Counts a read about to be sent again.
    pub(crate) fn retrying(&self) {
        self.status.send_modify(|status| {
            status.hour = status.hour.at(Utc::now());
            status.hour.retries += 1;
        });
    }
}

/// A request from when it starts waiting to be sent until its answer has been read. It is
/// counted for exactly as long as this is held, as a request can be given up at any point.
pub(crate) struct TrackedRequest<'a> {
    tracker: &'a StatusTracker,
    /// Its place among the requests sent, or `None` while it waits.
    number: Option<u64>,
}

impl TrackedRequest<'_> {
    /// Counts the request as sent.
    pub(crate) fn sent(&mut self) {
        self.number = Some(self.tracker.sent.fetch_add(1, Ordering::SeqCst));
        self.tracker.status.send_modify(|status| {
            status.queued -= 1;
            status.in_flight += 1;
            status.hour = status.hour.at(Utc::now());
            status.hour.requests += 1;
        });
    }

    /// Records Jira's answer. `retry_after` is when it said to ask again, and `last` says
    /// whether the request will not be sent again if it failed.
    pub(crate) fn answered(
        &self,
        code: StatusCode,
        headers: &HeaderMap,
        retry_after: Option<u64>,
        last: bool,
    ) {
        let now = Utc::now();
        let said = rate_limits::read(headers, now);
        let after_limit = self.number >= Some(self.tracker.sent_at_limit.load(Ordering::SeqCst));
        if code == StatusCode::TOO_MANY_REQUESTS {
            let sent = self.tracker.sent.load(Ordering::SeqCst);
            self.tracker.sent_at_limit.store(sent, Ordering::SeqCst);
        }
        self.tracker.status.send_modify(|status| {
            let outcome = match code.as_u16() {
                200..=299 => RequestOutcome::Succeeded,
                401 => RequestOutcome::SignInRejected,
                429 => RequestOutcome::RateLimited,
                refused @ ..=499 => RequestOutcome::Refused(refused),
                failed => RequestOutcome::ServerError(failed),
            };
            status.last_request = Some(LastRequest { at: now, outcome });
            match outcome {
                RequestOutcome::Succeeded => {
                    status.problem = None;
                    if after_limit && let Some(reached) = &mut status.limit_reached {
                        reached.passed = true;
                    }
                }
                RequestOutcome::RateLimited => {
                    status.limit_reached = Some(LimitReached {
                        at: now,
                        reason: said.reason,
                        retry_at: retry_after
                            .and_then(|seconds| seconds_after(now, seconds))
                            .or(said.resets_at),
                        passed: false,
                    });
                    status.hour = status.hour.at(now);
                    status.hour.rate_limited += 1;
                    jira_is_there(status);
                }
                RequestOutcome::SignInRejected => {
                    status.problem = Some(ConnectionProblem::SignInRejected);
                }
                RequestOutcome::ServerError(code @ 502..=504) => {
                    if last {
                        status.problem = Some(ConnectionProblem::Unavailable(code));
                    }
                }
                RequestOutcome::Refused(300..=399) => {
                    status.problem = Some(ConnectionProblem::NotJira);
                }
                RequestOutcome::Refused(_)
                | RequestOutcome::ServerError(_)
                | RequestOutcome::Unreadable
                | RequestOutcome::NoAnswer => jira_is_there(status),
            }
            take_limits(status, said, now);
        });
    }

    /// Records that no answer, or only part of one, arrived. `problem` is why, if the request
    /// will not be sent again.
    pub(crate) fn unanswered(&self, problem: Option<ConnectionProblem>) {
        self.tracker.status.send_modify(|status| {
            status.last_request = Some(LastRequest {
                at: Utc::now(),
                outcome: RequestOutcome::NoAnswer,
            });
            status.problem = problem.or(status.problem);
        });
    }
}

impl Drop for TrackedRequest<'_> {
    fn drop(&mut self) {
        self.tracker.status.send_modify(|status| {
            if self.number.is_some() {
                status.in_flight -= 1;
            } else {
                status.queued -= 1;
            }
        });
    }
}

/// Forgets a problem that any answer from Jira disproves. One may not show that Jira accepts
/// the sign-in.
fn jira_is_there(status: &mut JiraStatus) {
    if status.problem != Some(ConnectionProblem::SignInRejected) {
        status.problem = None;
    }
}

/// Takes in what an answer said about the limits. What it did not mention stays as last
/// reported, except that a limit is near only while Jira's latest answer says so.
fn take_limits(status: &mut JiraStatus, said: ReportedLimits, now: DateTime<Utc>) {
    status.near_limit_at = said.near_limit.then_some(now);
    status.burst = said.burst.or(status.burst);
    for quota in said.quotas {
        match status.quotas.iter_mut().find(|q| q.kind == quota.kind) {
            Some(held) => {
                *held = QuotaReport {
                    quota: quota.quota.or(held.quota),
                    window_secs: quota.window_secs.or(held.window_secs),
                    ..quota
                }
            }
            None => status.quotas.push(quota),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::JiraCloudClient;
    use crate::tests::{client_with, start_plaintext_listener};
    use chrono::{TimeDelta, Utc};
    use reqwest::Method;
    use rusty_jira_domain::*;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::watch;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const LONG: Duration = Duration::from_secs(10);

    fn status(client: &JiraCloudClient) -> JiraStatus {
        client.status().expect("a live client").borrow().clone()
    }

    async fn until(client: &JiraCloudClient, what: &str, holds: impl Fn(&JiraStatus) -> bool) {
        let mut changes = client.status().expect("a live client");
        let waited = tokio::time::timeout(LONG, changes.wait_for(|status| holds(status))).await;
        assert!(matches!(waited, Ok(Ok(_))), "{what}: {:?}", status(client));
    }

    /// Answers each read of `rest/api/3/<name>` with `answer`.
    async fn answer(server: &MockServer, name: &str, answer: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/{name}")))
            .respond_with(answer)
            .mount(server)
            .await;
    }

    async fn read(client: &JiraCloudClient, name: &str) -> Result<Value, JiraError> {
        client
            .send_read::<(), _>(Method::GET, name, &[], None)
            .await
    }

    async fn write(client: &JiraCloudClient, name: &str) -> Result<(), JiraError> {
        let sent = client.send_mutation(Method::POST, name, &json!({})).await;
        sent.map(|_| ())
    }

    fn ok() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({}))
    }

    fn limited(retry_after: &str) -> ResponseTemplate {
        ResponseTemplate::new(429)
            .insert_header("Retry-After", retry_after)
            .insert_header("RateLimit-Reason", "jira-burst-based")
    }

    fn outcome(client: &JiraCloudClient) -> Option<RequestOutcome> {
        status(client).last_request.map(|last| last.outcome)
    }

    #[tokio::test]
    async fn requests_are_counted_while_waiting_and_in_flight() {
        let server = MockServer::start().await;
        answer(&server, "slow", ok().set_delay(LONG)).await;
        answer(&server, "quick", ok()).await;
        let client = Arc::new(client_with(&server.uri(), |cfg| cfg.max_concurrency = 1));
        assert_eq!(
            status(&client),
            JiraStatus {
                max_in_flight: 1,
                ..JiraStatus::default()
            }
        );
        let requests: Vec<_> = (0..2)
            .map(|_| {
                let client = client.clone();
                tokio::spawn(async move { read(&client, "slow").await })
            })
            .collect();
        until(&client, "one sent and one waiting", |status| {
            (status.in_flight, status.queued) == (1, 1)
        })
        .await;

        // A superseded read is dropped wherever it has got to.
        for request in &requests {
            request.abort();
        }
        until(&client, "both given up", |status| !status.busy()).await;
        assert_eq!(status(&client).last_request, None, "neither was answered");

        read(&client, "quick").await.expect("answered");
        let after = status(&client);
        assert!(!after.busy());
        assert_eq!(outcome(&client), Some(RequestOutcome::Succeeded));
        let counted = after.hour.at(Utc::now());
        assert!((1..=3).contains(&counted.requests), "{counted:?}");
        assert_eq!((counted.rate_limited, counted.retries), (0, 0));
    }

    #[tokio::test]
    async fn a_rate_limit_lasts_until_a_request_sent_after_it_succeeds() {
        let server = MockServer::start().await;
        answer(&server, "limited", limited("3600")).await;
        answer(&server, "slow", ok().set_delay(Duration::from_millis(600))).await;
        answer(&server, "missing", ResponseTemplate::new(404)).await;
        answer(&server, "quick", ok()).await;
        let client = Arc::new(client_with(&server.uri(), |_| {}));
        // Sent before the limit was reached, so its success says nothing about it.
        let earlier = tokio::spawn({
            let client = client.clone();
            async move { read(&client, "slow").await }
        });
        until(&client, "the slow read sent", |status| {
            status.in_flight == 1
        })
        .await;
        read(&client, "limited").await.expect_err("limited");

        let reached = status(&client).limit_reached.expect("reached");
        assert_eq!(reached.reason, Some(RateLimitReason::Burst));
        assert_eq!(reached.retry_at, Some(reached.at + TimeDelta::hours(1)));
        assert_eq!(status(&client).problem, None, "Jira did answer");

        earlier.await.expect("joined").expect("answered");
        assert!(status(&client).rate_limited(), "an earlier request");
        read(&client, "missing").await.expect_err("not there");
        assert_eq!(outcome(&client), Some(RequestOutcome::Refused(404)));
        assert!(status(&client).rate_limited(), "a refusal is no success");
        read(&client, "quick").await.expect("answered");
        assert!(!status(&client).rate_limited());
        assert!(status(&client).near_limit(Utc::now()));
    }

    #[tokio::test]
    async fn a_read_waiting_to_retry_shows_the_limit_and_is_not_in_flight() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(limited("1"))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        answer(&server, "limited", ok()).await;
        let client = Arc::new(client_with(&server.uri(), |_| {}));
        let retried = tokio::spawn({
            let client = client.clone();
            async move { read(&client, "limited").await }
        });
        until(&client, "waiting to retry", |status| {
            status.rate_limited() && !status.busy() && status.hour.retries == 1
        })
        .await;
        retried.await.expect("joined").expect("the retry");
        let after = status(&client);
        assert!(!after.rate_limited());
        assert_eq!(after.hour.rate_limited, 1);
        assert_eq!(after.hour.requests, 2);
    }

    /// Without `Retry-After`, the time the limit resets stands in for it.
    #[tokio::test]
    async fn a_refused_write_shows_the_limit_too() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("X-RateLimit-Reset", "2030-01-01T01:01:01Z")
                    .insert_header("RateLimit-Reason", "jira-per-issue-on-write"),
            )
            .mount(&server)
            .await;
        let client = client_with(&server.uri(), |_| {});
        write(&client, "issue").await.expect_err("limited");
        let reached = status(&client).limit_reached.expect("reached");
        assert_eq!(reached.reason, Some(RateLimitReason::IssueWrites));
        assert_eq!(outcome(&client), Some(RequestOutcome::RateLimited));
        assert_eq!(
            reached.retry_at.map(|at| at.to_rfc3339()),
            Some("2030-01-01T01:01:01+00:00".to_owned())
        );
    }

    #[tokio::test]
    async fn what_successful_answers_say_about_limits_is_kept() {
        let server = MockServer::start().await;
        let near = ok()
            .insert_header("X-RateLimit-NearLimit", "true")
            .insert_header("X-RateLimit-Limit", "350")
            .insert_header("X-RateLimit-Remaining", "20")
            .insert_header(
                "Beta-RateLimit-Policy",
                r#""global-app-quota";q=65000;w=3600"#,
            )
            .insert_header("Beta-RateLimit", r#""global-app-quota";r=9000;t=600"#);
        answer(&server, "near", near).await;
        let later = ok().insert_header("Beta-RateLimit", r#""global-app-quota";r=8000;t=590"#);
        answer(&server, "later", later).await;
        answer(&server, "quick", ok()).await;
        let client = client_with(&server.uri(), |_| {});

        read(&client, "near").await.expect("answered");
        let said = status(&client);
        assert!(said.near_limit_at.is_some());
        let burst = said.burst.expect("reported");
        assert_eq!((burst.limit, burst.remaining), (Some(350), Some(20)));

        read(&client, "later").await.expect("answered");
        let said = status(&client);
        assert_eq!(said.near_limit_at, None, "no longer said");
        assert_eq!(said.burst, Some(burst), "as last reported");
        let [quota] = said.quotas[..] else {
            panic!("one quota: {:?}", said.quotas);
        };
        assert_eq!((quota.quota, quota.remaining), (Some(65_000), Some(8_000)));
        assert!(said.near_limit(Utc::now()));

        read(&client, "quick").await.expect("answered");
        assert_eq!(status(&client).quotas, [quota], "as last reported");
    }

    #[tokio::test]
    async fn a_rejected_sign_in_is_a_problem_until_a_request_succeeds() {
        let server = MockServer::start().await;
        answer(&server, "rejected", ResponseTemplate::new(401)).await;
        answer(&server, "missing", ResponseTemplate::new(404)).await;
        answer(&server, "quick", ok()).await;
        let client = client_with(&server.uri(), |_| {});
        read(&client, "rejected").await.expect_err("rejected");
        let rejected = Some(ConnectionProblem::SignInRejected);
        assert_eq!(status(&client).problem, rejected);
        assert_eq!(outcome(&client), Some(RequestOutcome::SignInRejected));
        // Jira answers 404 to someone not signed in too.
        read(&client, "missing").await.expect_err("not there");
        assert_eq!(status(&client).problem, rejected);
        read(&client, "quick").await.expect("answered");
        assert_eq!(status(&client).problem, None);
    }

    #[tokio::test]
    async fn jira_being_unavailable_is_a_problem_once_retrying_has_not_helped() {
        let server = MockServer::start().await;
        answer(&server, "down", ResponseTemplate::new(503)).await;
        answer(&server, "broken", ResponseTemplate::new(500)).await;
        answer(&server, "missing", ResponseTemplate::new(404)).await;
        let client = Arc::new(client_with(&server.uri(), |cfg| cfg.max_read_retries = 1));
        let given_up = tokio::spawn({
            let client = client.clone();
            async move { read(&client, "down").await }
        });
        until(&client, "a retry", |status| {
            assert_eq!(status.problem, None, "still trying");
            status.hour.retries == 1
        })
        .await;
        given_up.await.expect("joined").expect_err("down");
        assert_eq!(
            status(&client).problem,
            Some(ConnectionProblem::Unavailable(503))
        );
        assert_eq!(outcome(&client), Some(RequestOutcome::ServerError(503)));
        // Any other answer shows that Jira is there.
        read(&client, "missing").await.expect_err("not there");
        assert_eq!(status(&client).problem, None);
        read(&client, "broken").await.expect_err("broken");
        assert_eq!(status(&client).problem, None, "only that request failed");

        // A write is never retried, so its first failure is the last.
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(502))
            .mount(&server)
            .await;
        write(&client, "issue").await.expect_err("down");
        assert_eq!(
            status(&client).problem,
            Some(ConnectionProblem::Unavailable(502))
        );
    }

    #[tokio::test]
    async fn no_answer_is_a_problem_once_retrying_has_not_helped() {
        let server = MockServer::start().await;
        answer(&server, "slow", ok().set_delay(LONG)).await;
        answer(&server, "missing", ResponseTemplate::new(404)).await;
        // Long enough for the answers that do come, on a busy machine.
        let client = Arc::new(client_with(&server.uri(), |cfg| {
            cfg.max_read_retries = 1;
            cfg.request_timeout = Duration::from_secs(1);
        }));
        let unreachable = Some(ConnectionProblem::Unreachable);
        let given_up = tokio::spawn({
            let client = client.clone();
            async move { read(&client, "slow").await }
        });
        until(&client, "a retry", |status| {
            assert_eq!(status.problem, None, "still trying");
            status.hour.retries == 1
        })
        .await;
        given_up.await.expect("joined").expect_err("timed out");
        assert_eq!(status(&client).problem, unreachable);
        assert_eq!(outcome(&client), Some(RequestOutcome::NoAnswer));
        assert_eq!(status(&client).hour.retries, 1);
        assert!(!status(&client).busy());
        read(&client, "missing").await.expect_err("not there");
        assert_eq!(status(&client).problem, None);

        Mock::given(method("POST"))
            .respond_with(ok().set_delay(LONG))
            .mount(&server)
            .await;
        write(&client, "issue").await.expect_err("timed out");
        assert_eq!(status(&client).problem, unreachable);
    }

    /// As from a network's sign-in page: the read fails, so the connection is not shown to work.
    #[tokio::test]
    async fn an_answer_not_from_jira_is_a_problem() {
        let server = MockServer::start().await;
        let page = ResponseTemplate::new(200).set_body_string("<html>Sign in</html>");
        answer(&server, "page", page).await;
        let moved = ResponseTemplate::new(302).insert_header("Location", "https://example.com/");
        answer(&server, "moved", moved).await;
        answer(&server, "quick", ok()).await;
        let client = client_with(&server.uri(), |_| {});
        for (name, ended) in [
            ("page", RequestOutcome::Unreadable),
            ("moved", RequestOutcome::Refused(302)),
        ] {
            read(&client, name).await.expect_err("not Jira");
            let problem = status(&client).problem;
            assert_eq!(problem, Some(ConnectionProblem::NotJira), "{name}");
            assert_eq!(outcome(&client), Some(ended));
            read(&client, "quick").await.expect("answered");
            assert_eq!(status(&client).problem, None);
        }
        // JSON of an unexpected shape is a fault in one answer, not in the connection.
        let wrong = client.send_read::<(), Vec<u8>>(Method::GET, "quick", &[], None);
        wrong.await.expect_err("not a list");
        assert_eq!(status(&client).problem, None);
    }

    #[tokio::test]
    async fn an_insecure_connection_is_a_problem_at_once() {
        let (origin, _) = start_plaintext_listener();
        let client = client_with(&origin, |_| {});
        read(&client, "quick").await.expect_err("no handshake");
        let after = status(&client);
        assert_eq!(after.problem, Some(ConnectionProblem::NotSecure));
        assert_eq!(outcome(&client), Some(RequestOutcome::NoAnswer));
        assert_eq!((after.busy(), after.hour.retries), (false, 0));
    }

    /// An answer cut short is not asked for again, though retries were left.
    #[tokio::test]
    async fn an_answer_cut_short_is_a_problem_at_once() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let origin = format!("http://{}", listener.local_addr().expect("address"));
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().expect("a connection");
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{");
        });
        let client = client_with(&origin, |_| {});
        read(&client, "quick").await.expect_err("cut short");
        assert_eq!(
            status(&client).problem,
            Some(ConnectionProblem::Unreachable)
        );
        assert_eq!(outcome(&client), Some(RequestOutcome::NoAnswer));
        assert_eq!(status(&client).hour.retries, 0);
    }

    /// Receivers are handed out before the client is shared, and outlive its requests.
    #[tokio::test]
    async fn a_client_dropped_ends_its_status() {
        let client = client_with("http://127.0.0.1:9", |_| {});
        let mut changes: watch::Receiver<JiraStatus> = client.status().expect("a live client");
        drop(client);
        changes.changed().await.expect_err("ended");
    }
}
