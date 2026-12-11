//! Which opened issues others have changed since (#33): what Jira is asked about, what is made
//! of its answer, and where that is kept.

use super::*;
use chrono::{DateTime, Duration as Days};
use rusty_jira_domain::{Highlight, HighlightSettings, MAX_ACTIVITY_ISSUES};

const LIST: &str = "project:ARCH";
const BULK: &str = "/issue/bulkfetch";

/// `days` after the issues' creation, which is long past.
fn day(days: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-03-01T00:00:00Z")
        .expect("time")
        .with_timezone(&Utc)
        + Days::days(days)
}

/// Issue `n` of ARCH, last changed on `updated`.
async fn issue(demo: &WorkspaceService, n: usize, updated: i64) -> Issue {
    let detail = demo.load_issue_detail(&IssueKey::new("ARCH-124")).await;
    let mut issue = detail.expect("demo issue").issue;
    issue.id = IssueId::new((1000 + n).to_string());
    issue.key = IssueKey::new(format!("ARCH-{}", 1000 + n));
    issue.created_at = day(0);
    issue.updated_at = day(updated);
    issue
}

/// A live site on which ARCH's list was first viewed on day 1.
struct Site {
    svc: WorkspaceService,
    storage: SqliteStorage,
    tenant: TenantKey,
    policy: CachePolicy,
    demo: WorkspaceService,
}

impl Site {
    async fn connect(server: &MockServer, policy: CachePolicy) -> Self {
        mount_live_handshake(server).await;
        let (svc, storage, _, tenant) = connect_live_with(server, policy).await;
        let site = Self {
            svc,
            storage,
            tenant,
            policy,
            demo: demo_service().await.0,
        };
        site.svc
            .mark_list_seen(session(&site.svc).await, LIST, day(1))
            .await
            .expect("viewed");
        site
    }

    /// Issues 0 to `count`, opened on day 10 and last changed on `updated`.
    async fn opened(&self, count: usize, updated: i64) -> Vec<Issue> {
        let mut issues = Vec::new();
        for n in 0..count {
            issues.push(issue(&self.demo, n, updated).await);
        }
        self.storage
            .upsert_issues(self.tenant.clone(), self.policy, issues.clone())
            .await
            .expect("cached");
        for issue in &issues {
            self.open(issue, 10).await;
        }
        issues
    }

    async fn open(&self, issue: &Issue, through: i64) {
        self.svc
            .mark_issue_seen(session(&self.svc).await, issue.id.clone(), day(through))
            .await
            .expect("open");
    }

    async fn find(
        &self,
        issues: &[Issue],
    ) -> Result<HashMap<IssueId, rusty_jira_domain::OpenedIssue>, JiraError> {
        self.svc
            .find_updates(session(&self.svc).await, issues)
            .await
    }

    /// The numbers of those of `issues` that the list highlights as updated.
    async fn updated(&self, issues: &[Issue]) -> Vec<String> {
        let seen = self
            .svc
            .view_list(session(&self.svc).await, LIST, issues)
            .await
            .expect("view");
        issues
            .iter()
            .filter(|issue| {
                seen.highlight(issue, &HighlightSettings::default(), Utc::now())
                    == Some(Highlight::Updated)
            })
            .map(|issue| issue.id.as_str().to_owned())
            .collect()
    }
}

/// Issue `id` last changed on `updated`, as a bulk fetch returns it, with one change: `by`
/// changed `field` on `changed`.
fn changed_json(id: &str, updated: i64, by: &str, field: &str, changed: i64) -> Value {
    json!({
        "id": id,
        "key": format!("ARCH-{id}"),
        "fields": {
            "updated": jira_time(day(updated)),
            "comment": { "comments": [], "total": 0 }
        },
        "changelog": {
            "total": 1,
            "histories": [{
                "id": "1",
                "author": { "accountId": by, "displayName": "Someone" },
                "created": jira_time(day(changed)),
                "items": [{ "field": field, "fieldId": field, "toString": "x" }]
            }]
        }
    })
}

async fn mount_bulk(server: &MockServer, issues: Vec<Value>) {
    mount_bulk_answer(
        server,
        ResponseTemplate::new(200).set_body_json(json!({ "issues": issues })),
    )
    .await;
}

/// Answers later bulk fetches with `answer`, whatever answered before.
async fn mount_bulk_answer(server: &MockServer, answer: ResponseTemplate) {
    server.reset().await;
    mount_live_handshake(server).await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/issue/bulkfetch"))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// The issues each bulk fetch since the last answer was mounted asked about.
async fn asked(server: &MockServer) -> Vec<Vec<String>> {
    let requests = server.received_requests().await.expect("recorded");
    requests
        .iter()
        .filter(|r| r.url.path().ends_with(BULK))
        .map(|r| {
            let body: Value = serde_json::from_slice(&r.body).expect("JSON");
            let ids = body["issueIdsOrKeys"].as_array().expect("ids");
            ids.iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect()
        })
        .collect()
}

#[tokio::test]
async fn jira_is_asked_once_about_opened_issues_that_moved_and_no_others() {
    let server = MockServer::start().await;
    let site = Site::connect(&server, CachePolicy::default()).await;
    let mut issues = site.opened(3, 10).await;
    issues[1].updated_at = day(12);
    issues[2].updated_at = rusty_jira_domain::UNKNOWN_TIME;
    issues.push(issue(&site.demo, 3, 12).await);
    mount_bulk(&server, vec![changed_json("1001", 12, "bo", "labels", 12)]).await;

    let found = site.find(&issues).await.expect("found");
    assert_eq!(asked(&server).await, [["1001"]]);
    assert_eq!(found.len(), 1);
    assert!(
        site.updated(&issues).await.is_empty(),
        "labels do not count"
    );
    for _ in 0..2 {
        assert!(site.find(&issues).await.expect("nothing").is_empty());
    }
    assert_eq!(asked(&server).await.len(), 1, "nothing moved since");

    issues[1].updated_at = day(13);
    mount_bulk(&server, vec![changed_json("1001", 13, "bo", "status", 13)]).await;
    site.find(&issues).await.expect("found");
    assert_eq!(asked(&server).await, [["1001"]]);
    assert_eq!(site.updated(&issues).await, ["1001"]);
}

#[tokio::test]
async fn an_issue_someone_else_changed_is_updated_until_it_is_opened_again() {
    for policy in [CachePolicy::default(), CachePolicy::Disabled] {
        let server = MockServer::start().await;
        let site = Site::connect(&server, policy).await;
        let issues = site.opened(3, 12).await;
        mount_bulk(
            &server,
            vec![
                changed_json("1000", 12, "bo", "status", 12),
                changed_json("1001", 12, LIVE_ACCOUNT, "status", 12),
                changed_json("1002", 12, "bo", "status", 9),
            ],
        )
        .await;
        assert!(site.updated(&issues).await.is_empty(), "not looked at yet");
        let found = site.find(&issues).await.expect("found");
        assert_eq!(found[&issues[0].id].changed_at, Some(day(12)));
        assert_eq!(site.updated(&issues).await, ["1000"], "{policy:?}");

        site.open(&issues[0], 12).await;
        assert!(site.updated(&issues).await.is_empty(), "{policy:?}");
        let stored = site
            .storage
            .opened_issues(site.tenant.clone(), vec![issues[0].id.clone()])
            .await
            .expect("stored");
        assert_eq!(stored.is_empty(), policy == CachePolicy::Disabled);
    }
}

/// The most recently changed go first; the rest are asked about the next time.
#[tokio::test]
async fn one_look_asks_about_a_bounded_number_of_issues() {
    let server = MockServer::start().await;
    let site = Site::connect(&server, CachePolicy::default()).await;
    let mut issues = site.opened(MAX_ACTIVITY_ISSUES + 2, 12).await;
    for issue in &mut issues[2..] {
        issue.updated_at = day(13);
    }
    let answer = issues
        .iter()
        .map(|issue| changed_json(issue.id.as_str(), 13, "bo", "labels", 13))
        .collect();
    mount_bulk(&server, answer).await;
    site.find(&issues).await.expect("first");
    let first = asked(&server).await.remove(0);
    assert_eq!(first.len(), MAX_ACTIVITY_ISSUES);
    assert!(!first.contains(&"1000".to_owned()) && !first.contains(&"1001".to_owned()));
}

/// Until what changed is known, nothing is guessed: not when Jira's answer is older than the
/// list, lacks the issue or may lack the change, nor when it fails. It is asked again.
#[tokio::test]
async fn an_answer_that_settles_nothing_marks_nothing_and_is_asked_for_again() {
    let server = MockServer::start().await;
    let site = Site::connect(&server, CachePolicy::default()).await;
    let issues = site.opened(1, 12).await;
    let older = changed_json("1000", 11, "bo", "labels", 11);
    let mut cut = changed_json("1000", 12, "bo", "labels", 12);
    cut["changelog"]["total"] = json!(90);
    for answer in [vec![older], vec![], vec![cut]] {
        mount_bulk(&server, answer.clone()).await;
        site.find(&issues).await.expect("answered");
        assert_eq!(asked(&server).await.len(), 1, "{answer:?}");
        assert!(site.updated(&issues).await.is_empty(), "{answer:?}");
    }
    mount_bulk_answer(&server, ResponseTemplate::new(403)).await;
    site.find(&issues).await.expect_err("refused");
    assert_eq!(asked(&server).await.len(), 1);
    assert!(site.updated(&issues).await.is_empty());
}

#[tokio::test]
async fn offline_nothing_is_asked_and_what_was_found_is_still_shown() {
    let server = MockServer::start().await;
    let site = Site::connect(&server, CachePolicy::default()).await;
    let mut issues = site.opened(2, 12).await;
    issues[1].updated_at = day(9);
    mount_bulk(&server, vec![changed_json("1000", 12, "bo", "status", 12)]).await;
    site.find(&issues).await.expect("online");
    site.svc.set_offline(true).await;
    issues[1].updated_at = day(13);
    assert!(site.find(&issues).await.expect("offline").is_empty());
    assert_eq!(asked(&server).await.len(), 1);
    assert_eq!(site.updated(&issues).await, ["1000"]);
}

/// Leaving the site stops the read, so the token signed out of is not used again (#169), and a
/// list of the site left is not looked into on the next one.
#[tokio::test]
async fn leaving_the_site_stops_looking_for_updates() {
    let server = MockServer::start().await;
    let site = Site::connect(&server, CachePolicy::default()).await;
    let issues = site.opened(1, 12).await;
    let slow = json!({ "issues": [changed_json("1000", 12, "bo", "status", 12)] });
    mount_bulk_answer(
        &server,
        ResponseTemplate::new(200)
            .set_body_json(slow)
            .set_delay(Duration::from_secs(30)),
    )
    .await;
    let before = session(&site.svc).await;
    let (svc, listed) = (site.svc.clone(), issues.clone());
    let looking = tokio::spawn(async move { svc.find_updates(before, &listed).await });
    wait_for_requests(&server, BULK, 1).await;

    site.svc.switch_to_demo().await.expect("demo");

    let result = tokio::time::timeout(HANG_GUARD, looking)
        .await
        .expect("stops")
        .expect("join");
    assert!(matches!(result, Err(JiraError::Cancelled)), "{result:?}");
    let late = site.svc.find_updates(before, &issues).await;
    assert!(matches!(late, Err(JiraError::Cancelled)), "{late:?}");
    assert_eq!(asked(&server).await.len(), 1);
}

/// What a notification check read about an opened issue is not read again for its list (#33).
#[tokio::test]
async fn a_notification_check_finds_updates_for_the_lists_too() {
    let server = MockServer::start().await;
    let site = Site::connect(&server, CachePolicy::default()).await;
    // To the millisecond, as Jira writes times.
    let now = DateTime::from_timestamp_millis(Utc::now().timestamp_millis()).expect("time");
    let mut issues = site.opened(3, 10).await;
    for issue in &mut issues {
        issue.updated_at = now;
    }
    site.svc.check_notifications().await.result.expect("first");
    let watched = issues
        .iter()
        .map(|issue| {
            let mut json = watched_issue_json(issue.key.as_str(), now);
            json["id"] = json!(issue.id.as_str());
            json
        })
        .collect::<Vec<_>>();
    mount_bulk(&server, vec![]).await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "issues": watched, "isLast": true })),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    mount_activity(&server, "ARCH-1000", "bo", now).await;
    mount_activity(&server, "ARCH-1001", LIVE_ACCOUNT, now).await;
    // The last one's changelog goes back to before it was opened, but its newest comments, all
    // the user's own, may hide an older one by someone else.
    let old = changed_json("1002", 10, "bo", "status", 9);
    let own: Vec<Value> = (0..20)
        .map(|id| {
            json!({
                "id": id.to_string(),
                "author": { "accountId": LIVE_ACCOUNT, "displayName": "Live Developer" },
                "body": { "version": 1, "type": "doc", "content": [] },
                "created": jira_time(now)
            })
        })
        .collect();
    for (read, answer) in [
        (
            "changelog",
            json!({ "values": old["changelog"]["histories"], "total": 1, "isLast": true }),
        ),
        ("comment", json!({ "comments": own, "total": 21 })),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/ARCH-1002/{read}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .mount(&server)
            .await;
    }

    let check = site.svc.check_notifications().await;
    check.result.expect("second");
    assert_eq!(check.activity.len(), 1);
    assert_eq!(site.updated(&issues).await, ["1000"]);
    // Nothing by anyone else was found on the others, but there might be more.
    site.find(&issues).await.expect("the rest");
    assert_eq!(asked(&server).await, [["1001", "1002"]]);
}

/// An issue has been seen as far as what its panel shows, by Jira's clock.
#[tokio::test]
async fn an_opened_issue_is_seen_through_the_last_change_shown() {
    let (svc, _, _) = demo_service().await;
    let detail = svc.load_issue_detail(&IssueKey::new("ARCH-124")).await;
    let mut detail = detail.expect("demo issue");
    detail.issue.updated_at = day(5);
    for entry in &mut detail.history {
        entry.created_at = day(3);
    }
    for comment in &mut detail.comments {
        comment.created_at = day(4);
    }
    assert!(!detail.history.is_empty() && !detail.comments.is_empty());
    assert_eq!(detail.seen_through(), day(5));
    detail.history[0].created_at = day(6);
    assert_eq!(detail.seen_through(), day(6));
    detail.comments[0].created_at = day(7);
    assert_eq!(detail.seen_through(), day(7));

    // Without any time Jira gave, it is as of now.
    detail.issue.updated_at = rusty_jira_domain::UNKNOWN_TIME;
    detail.history.clear();
    detail.comments.clear();
    let before = Utc::now();
    assert!(detail.seen_through() >= before);
}

/// The demo's comments and changes are made again at every start, so they must not look later
/// each time than an issue opened in an earlier session.
#[tokio::test]
async fn the_demos_issues_do_not_become_updated_as_time_passes() {
    let (svc, _, _) = demo_service().await;
    let page = svc
        .load_my_work((SortField::Updated, SortDirection::Desc), None)
        .await
        .expect("my work");
    let now = session(&svc).await;
    let earlier = Utc::now() - Days::days(10);
    for issue in &page.issues {
        svc.mark_issue_seen(now, issue.id.clone(), earlier)
            .await
            .expect("opened in an earlier session");
    }
    let found = svc.find_updates(now, &page.issues).await.expect("found");
    assert!(!found.is_empty(), "issues that moved");
    let updated: Vec<_> = found
        .values()
        .filter_map(|known| known.changed_at)
        .collect();
    assert!(updated.is_empty(), "{updated:?}");
}
