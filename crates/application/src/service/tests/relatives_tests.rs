//! The issues in other projects a hierarchy refers to (#124), against a mock Jira and the
//! demo.

use super::*;
use std::collections::BTreeMap;
use wiremock::{Request, Respond};

/// An issue of the mock site, as Jira's search returns it.
fn site_issue(key: &str, project: &str, type_name: &str, parent: Option<&str>) -> Value {
    let id: u64 = key
        .bytes()
        .fold(7u64, |n, b| n.wrapping_mul(31).wrapping_add(u64::from(b)))
        % 1_000_000_000;
    let level = if type_name == "Epic" { 1 } else { 0 };
    let mut issue = json!({
        "id": format!("{id}"),
        "key": key,
        "fields": {
            "summary": format!("Synthetic {key}"),
            "project": { "id": format!("p-{project}"), "key": project },
            "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
            "issuetype": {
                "id": "10",
                "name": type_name,
                "subtask": false,
                "hierarchyLevel": level
            },
            "labels": []
        }
    });
    if let Some(parent) = parent {
        issue["fields"]["parent"] = json!({ "key": parent });
    }
    issue
}

/// The quoted values of the list after `prefix` in `jql`, as `"PLAT-5", "OPS-2"`.
fn listed(jql: &str, prefix: &str) -> Option<Vec<String>> {
    let rest = &jql[jql.find(prefix)? + prefix.len()..];
    let list = &rest[..rest.find(')')?];
    Some(
        list.split(',')
            .map(|v| v.trim().trim_matches('"').to_owned())
            .collect(),
    )
}

/// A mock Jira search: the issues of `project` for its project search, and those of `others`
/// that a `key in` or `parent in` search names, `page` at a time. A `key in` search naming a
/// key in `refused` is refused, as Jira refuses a search for a key it does not have.
struct FakeSearch {
    project: Vec<Value>,
    others: Vec<Value>,
    refused: Vec<&'static str>,
    page: usize,
    /// How long the searches for relatives (`key in` and `parent in`) take to answer; the
    /// project's own search answers at once.
    relatives_delay: Duration,
}

impl FakeSearch {
    fn new(project: Vec<Value>, others: Vec<Value>) -> Self {
        Self {
            project,
            others,
            refused: Vec::new(),
            page: 100,
            relatives_delay: Duration::ZERO,
        }
    }
}

impl Respond for FakeSearch {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let jql = body["jql"].as_str().unwrap_or_default().to_owned();
        let delay = if jql.contains("project = \"ARCH\"") {
            Duration::ZERO
        } else {
            self.relatives_delay
        };
        let matching: Vec<Value> = if jql.contains("project = \"ARCH\"") {
            self.project.clone()
        } else if let Some(keys) = listed(&jql, "key in (") {
            if keys.iter().any(|k| self.refused.contains(&k.as_str())) {
                return ResponseTemplate::new(400).set_body_json(json!({
                    "errorMessages": ["An issue with key 'X' does not exist for field 'key'."]
                }));
            }
            self.others
                .iter()
                .filter(|i| keys.iter().any(|k| i["key"] == k.as_str()))
                .cloned()
                .collect()
        } else if let Some(parents) = listed(&jql, "parent in (") {
            self.others
                .iter()
                .filter(|i| {
                    parents
                        .iter()
                        .any(|p| i["fields"]["parent"]["key"] == p.as_str())
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let start: usize = body["nextPageToken"]
            .as_str()
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let end = (start + self.page).min(matching.len());
        let mut answer = json!({
            "issues": matching.get(start..end).unwrap_or_default(),
            "isLast": end >= matching.len()
        });
        if end < matching.len() {
            answer["nextPageToken"] = json!(end.to_string());
        }
        ResponseTemplate::new(200)
            .set_body_json(answer)
            .set_delay(delay)
    }
}

/// Connects to `server`, answering searches with `fake`, under `policy`.
async fn connect_with_search(
    server: &MockServer,
    fake: FakeSearch,
    policy: CachePolicy,
) -> (WorkspaceService, SqliteStorage, TenantKey) {
    mount_live_handshake(server).await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(fake)
        .with_priority(1)
        .mount(server)
        .await;
    let (svc, storage, _, tenant) = connect_live_with(server, policy).await;
    (svc, storage, tenant)
}

/// The bodies of the searches made with a `key in` or `parent in` list.
async fn relative_searches(server: &MockServer, prefix: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path().ends_with("/search/jql"))
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .filter(|b| b["jql"].as_str().is_some_and(|j| j.starts_with(prefix)))
        .collect()
}

fn key_list(issues: &[Issue]) -> Vec<&str> {
    issues.iter().map(|i| i.key.as_str()).collect()
}

fn arch() -> ProjectKey {
    ProjectKey::new("ARCH")
}

#[tokio::test]
async fn only_missing_parents_in_other_projects_are_looked_up_with_the_needed_fields() {
    let server = MockServer::start().await;
    let project = vec![
        site_issue("ARCH-1", "ARCH", "Epic", None),
        site_issue("ARCH-2", "ARCH", "Story", Some("ARCH-1")),
        site_issue("ARCH-3", "ARCH", "Story", Some("PLAT-5")),
        site_issue("ARCH-4", "ARCH", "Story", Some("OPS-2")),
        // A parent in this project that was not loaded, the same parent again, and an epic's
        // parent: none is looked up again.
        site_issue("ARCH-5", "ARCH", "Story", Some("ARCH-99")),
        site_issue("ARCH-6", "ARCH", "Story", Some("PLAT-5")),
        site_issue("ARCH-7", "ARCH", "Epic", Some("INIT-1")),
    ];
    let others = vec![
        site_issue("PLAT-5", "PLAT", "Epic", None),
        site_issue("INIT-1", "INIT", "Initiative", None),
    ];
    let (svc, _, _) = connect_with_search(
        &server,
        FakeSearch::new(project, others),
        CachePolicy::default(),
    )
    .await;

    let hierarchy = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("hierarchy");

    assert_eq!(hierarchy.project.issues.len(), 7);
    let lookups = relative_searches(&server, "key in").await;
    assert_eq!(lookups.len(), 1, "one search for the parents");
    assert_eq!(
        lookups[0]["jql"],
        "key in (\"PLAT-5\", \"OPS-2\") ORDER BY updated DESC, key ASC"
    );
    assert_eq!(lookups[0]["fields"], json!(RELATIVE_FIELDS));
    let relatives = hierarchy.relatives;
    assert_eq!(key_list(&relatives.issues), vec!["PLAT-5"]);
    assert_eq!(
        relatives.missing_parents,
        BTreeMap::from([(IssueKey::new("OPS-2"), MissingParent::NotFound)])
    );
    assert!(matches!(relatives.parents, RelativesLookup::Complete));
    assert!(!relatives.from_cache);

    let children = relative_searches(&server, "parent in").await;
    assert_eq!(children.len(), 1, "one search for the epics' children");
    assert_eq!(
        children[0]["jql"],
        "parent in (\"ARCH-1\", \"ARCH-7\") AND project != \"ARCH\" ORDER BY key ASC"
    );
    assert_eq!(children[0]["fields"], json!(RELATIVE_FIELDS));
    assert!(matches!(relatives.children, RelativesLookup::Complete));
}

#[tokio::test]
async fn parent_lookups_are_chunked_capped_and_paginated() {
    let server = MockServer::start().await;
    let wanted = MAX_OTHER_PROJECT_PARENTS + 20;
    let project: Vec<Value> = (1..=wanted)
        .map(|n| {
            site_issue(
                &format!("ARCH-{n}"),
                "ARCH",
                "Story",
                Some(&format!("PLAT-{n}")),
            )
        })
        .collect();
    let others: Vec<Value> = (1..=wanted)
        .map(|n| site_issue(&format!("PLAT-{n}"), "PLAT", "Epic", None))
        .collect();
    let mut fake = FakeSearch::new(project, others);
    fake.page = 30;
    let (svc, _, _) = connect_with_search(&server, fake, CachePolicy::default()).await;

    let relatives = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("hierarchy")
        .relatives;

    let lookups = relative_searches(&server, "key in").await;
    for lookup in &lookups {
        let named = listed(lookup["jql"].as_str().unwrap_or_default(), "key in (")
            .map_or(0, |keys| keys.len());
        assert!(named <= KEYS_PER_SEARCH, "{named} keys in one search");
    }
    assert_eq!(lookups.len(), 4, "two lists of 50, each read in two pages");
    assert_eq!(
        lookups
            .iter()
            .filter(|l| l["nextPageToken"].is_string())
            .count(),
        2,
        "each list's second page follows Jira's token"
    );
    assert!(lookups.len() <= MAX_RELATIVE_SEARCHES);
    assert_eq!(relatives.issues.len(), MAX_OTHER_PROJECT_PARENTS);
    assert!(matches!(relatives.parents, RelativesLookup::Capped));
    assert_eq!(relatives.missing_parents.len(), 20);
    assert!(
        relatives
            .missing_parents
            .values()
            .all(|why| *why == MissingParent::OverLimit)
    );
    assert_eq!(
        relatives.missing_parents.get(&IssueKey::new("PLAT-120")),
        Some(&MissingParent::OverLimit)
    );
}

#[tokio::test]
async fn a_refused_key_does_not_hide_the_other_parents() {
    let server = MockServer::start().await;
    let project = vec![
        site_issue("ARCH-1", "ARCH", "Story", Some("PLAT-5")),
        site_issue("ARCH-2", "ARCH", "Story", Some("PLAT-6")),
        site_issue("ARCH-3", "ARCH", "Story", Some("OPS-2")),
    ];
    let others = vec![
        site_issue("PLAT-5", "PLAT", "Epic", None),
        site_issue("OPS-2", "OPS", "Epic", None),
    ];
    let mut fake = FakeSearch::new(project, others);
    // Jira may refuse a whole `key in` search over one key it does not have.
    fake.refused = vec!["PLAT-6"];
    let (svc, _, _) = connect_with_search(&server, fake, CachePolicy::default()).await;

    let relatives = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("hierarchy")
        .relatives;

    assert_eq!(key_list(&relatives.issues), vec!["PLAT-5", "OPS-2"]);
    assert_eq!(
        relatives.missing_parents,
        BTreeMap::from([(IssueKey::new("PLAT-6"), MissingParent::Refused)])
    );
    assert!(matches!(relatives.parents, RelativesLookup::Complete));
    assert!(relative_searches(&server, "key in").await.len() <= MAX_RELATIVE_SEARCHES);
}

#[tokio::test]
async fn children_in_other_projects_are_bounded_and_only_those_asked_for_are_kept() {
    let server = MockServer::start().await;
    let project = vec![
        site_issue("ARCH-1", "ARCH", "Epic", None),
        site_issue("ARCH-2", "ARCH", "Story", Some("ARCH-1")),
    ];
    let mut others: Vec<Value> = (1..=MAX_OTHER_PROJECT_CHILDREN + 50)
        .map(|n| site_issue(&format!("PLAT-{n}"), "PLAT", "Task", Some("ARCH-1")))
        .collect();
    // An answer that does not keep to the query: this project's own issue again.
    others.insert(0, site_issue("ARCH-2", "ARCH", "Story", Some("ARCH-1")));
    let (svc, _, _) = connect_with_search(
        &server,
        FakeSearch::new(project, others),
        CachePolicy::default(),
    )
    .await;

    let relatives = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("hierarchy")
        .relatives;

    assert_eq!(relatives.issues.len(), MAX_OTHER_PROJECT_CHILDREN);
    assert!(
        relatives
            .issues
            .iter()
            .all(|i| i.project_key.as_str() == "PLAT"),
        "only children in other projects"
    );
    assert!(matches!(relatives.children, RelativesLookup::Capped));
    assert!(matches!(relatives.parents, RelativesLookup::NotNeeded));
    let searches = relative_searches(&server, "parent in").await;
    assert!(
        searches.len() <= MAX_RELATIVE_SEARCHES,
        "{}",
        searches.len()
    );
    assert!(
        searches
            .iter()
            .all(|s| s["maxResults"].as_u64().is_some_and(|n| n <= 100)),
        "pages are bounded"
    );
}

#[tokio::test]
async fn a_failed_lookup_still_returns_the_projects_hierarchy() {
    let failures = [
        (403, None, "forbidden"),
        (401, None, "unauthorised"),
        // Longer than the client waits, so it is not retried.
        (429, Some("120"), "rate limited"),
    ];
    for (status, retry_after, label) in failures {
        let server = MockServer::start().await;
        let mut refusal =
            ResponseTemplate::new(status).set_body_json(json!({ "errorMessages": ["refused"] }));
        if let Some(secs) = retry_after {
            refusal = refusal.insert_header("Retry-After", secs);
        }
        for list in ["key in", "parent in"] {
            Mock::given(method("POST"))
                .and(path("/rest/api/3/search/jql"))
                .and(wiremock::matchers::body_string_contains(list))
                .respond_with(refusal.clone())
                .with_priority(1)
                .mount(&server)
                .await;
        }
        let project = vec![
            site_issue("ARCH-1", "ARCH", "Epic", None),
            site_issue("ARCH-2", "ARCH", "Story", Some("PLAT-5")),
        ];
        let (svc, _, _) = connect_with_search(
            &server,
            FakeSearch::new(project, Vec::new()),
            CachePolicy::default(),
        )
        .await;

        let hierarchy = svc
            .load_project_hierarchy_with_relatives(&arch())
            .await
            .unwrap_or_else(|e| panic!("{label}: the hierarchy failed: {e}"));

        assert_eq!(
            key_list(&hierarchy.project.issues),
            vec!["ARCH-1", "ARCH-2"],
            "{label}"
        );
        let relatives = hierarchy.relatives;
        assert!(relatives.issues.is_empty(), "{label}");
        let failed = |lookup: &RelativesLookup| {
            matches!(
                (lookup, status),
                (RelativesLookup::Failed(JiraError::Forbidden(_)), 403)
                    | (RelativesLookup::Failed(JiraError::Unauthorized(_)), 401)
                    | (
                        RelativesLookup::Failed(JiraError::RateLimited {
                            retry_after_secs: Some(120),
                        }),
                        429,
                    )
            )
        };
        assert!(
            failed(&relatives.parents),
            "{label}: {:?}",
            relatives.parents
        );
        assert!(
            failed(&relatives.children),
            "{label}: {:?}",
            relatives.children
        );
        assert_eq!(
            relatives.missing_parents,
            BTreeMap::from([(IssueKey::new("PLAT-5"), MissingParent::LookupFailed)]),
            "{label}"
        );
    }
}

#[tokio::test]
async fn relatives_not_found_in_time_leave_the_projects_hierarchy() {
    let server = MockServer::start().await;
    let project = vec![
        site_issue("ARCH-1", "ARCH", "Epic", None),
        site_issue("ARCH-2", "ARCH", "Story", Some("PLAT-5")),
    ];
    let others = vec![site_issue("PLAT-5", "PLAT", "Epic", None)];
    // Jira answers the relatives' searches long after the limit, however busy the machine
    // (#142), but well within the client's own 20 s request timeout, so they would be found
    // if the limit were not applied. A zero limit raced a mock that answered at once: the
    // timeout polls the search before it checks the deadline.
    let fake = FakeSearch {
        relatives_delay: Duration::from_secs(3),
        ..FakeSearch::new(project, others)
    };
    let (svc, _, _) = connect_with_search(&server, fake, CachePolicy::default()).await;

    let hierarchy = svc
        .load_project_hierarchy_with_relatives_within(&arch(), Duration::from_millis(100))
        .await
        .expect("hierarchy");

    assert_eq!(hierarchy.project.issues.len(), 2);
    let relatives = hierarchy.relatives;
    assert!(relatives.issues.is_empty());
    assert!(matches!(
        relatives.parents,
        RelativesLookup::Failed(JiraError::Transient { .. })
    ));
    assert!(matches!(
        relatives.children,
        RelativesLookup::Failed(JiraError::Transient { .. })
    ));
    assert_eq!(
        relatives.missing_parents.get(&IssueKey::new("PLAT-5")),
        Some(&MissingParent::LookupFailed)
    );
}

#[tokio::test]
async fn relatives_are_not_cached_so_a_fully_cached_copy_is_kept() {
    let server = MockServer::start().await;
    let project = vec![site_issue("ARCH-2", "ARCH", "Story", Some("PLAT-5"))];
    let others = vec![site_issue("PLAT-5", "PLAT", "Epic", None)];
    let (svc, storage, tenant) = connect_with_search(
        &server,
        FakeSearch::new(project, others),
        CachePolicy::FullSelectedProjects,
    )
    .await;
    // PLAT-5 as a full read of its own project cached it, description and all.
    let mut cached = svc
        .load_project_hierarchy(&arch())
        .await
        .expect("hierarchy")
        .issues
        .remove(0);
    cached.key = IssueKey::new("PLAT-5");
    cached.id = IssueId::new(
        site_issue("PLAT-5", "PLAT", "Epic", None)["id"]
            .as_str()
            .unwrap_or_default(),
    );
    cached.project_key = ProjectKey::new("PLAT");
    cached.parent_key = None;
    cached.description_adf = Some(AdfDocument::from_plain_text("Kept description").into_value());
    cached.labels = vec!["kept".into()];
    storage
        .upsert_issues(
            tenant.clone(),
            CachePolicy::FullSelectedProjects,
            vec![cached],
        )
        .await
        .expect("cache PLAT-5");

    let relatives = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("hierarchy")
        .relatives;
    assert_eq!(key_list(&relatives.issues), vec!["PLAT-5"]);

    let kept = storage
        .get_issue_by_key(tenant, IssueKey::new("PLAT-5"))
        .await
        .expect("read")
        .expect("still cached");
    assert!(kept.description_adf.is_some(), "the description is kept");
    assert_eq!(kept.labels, vec!["kept".to_owned()]);
}

#[tokio::test]
async fn the_demo_hierarchy_has_a_parent_and_a_child_in_another_project() {
    let (svc, _, _) = demo_service().await;

    let hierarchy = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("hierarchy");

    let relatives = hierarchy.relatives;
    assert_eq!(key_list(&relatives.issues), vec!["PLAT-5", "PLAT-12"]);
    assert!(relatives.missing_parents.is_empty());
    assert!(matches!(relatives.parents, RelativesLookup::Complete));
    assert!(matches!(relatives.children, RelativesLookup::Complete));
}

#[tokio::test]
async fn offline_relatives_come_only_from_the_cache() {
    let (svc, storage, _) = demo_service().await;
    let tenant = svc.active_tenant().await;
    // The demo caches its seeded issues, PLAT-5 and PLAT-12 among them. ARCH-160's parent,
    // OPS-77, is cached by nothing.
    let mut stray = DemoJiraGateway::seeded()
        .issue("ARCH-150")
        .await
        .expect("demo issue");
    stray.key = IssueKey::new("ARCH-160");
    stray.id = IssueId::new("10160");
    stray.parent_key = Some(IssueKey::new("OPS-77"));
    storage
        .upsert_issues(tenant, CachePolicy::MetadataOnly, vec![stray])
        .await
        .expect("cache ARCH-160");
    svc.set_offline(true).await;

    let offline = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("offline hierarchy")
        .relatives;

    assert!(offline.from_cache);
    assert_eq!(key_list(&offline.issues), vec!["PLAT-5", "PLAT-12"]);
    assert_eq!(
        offline.missing_parents,
        BTreeMap::from([(IssueKey::new("OPS-77"), MissingParent::NotCached)]),
        "the parent is named, not fetched"
    );
    let oldest = offline
        .issues
        .iter()
        .map(|i| i.fetched_at)
        .min()
        .expect("cached issues");
    assert_eq!(offline.cached_as_of, Some(oldest));
}

/// A sub-task whose parent is a story in another project sits under that story's epic there:
/// the epic is looked up too, once, so the sub-task can be placed under it. Nothing above an
/// epic is looked up.
#[tokio::test]
async fn the_epic_of_a_parent_in_another_project_is_looked_up_too() {
    let server = MockServer::start().await;
    let project = vec![
        site_issue("ARCH-1", "ARCH", "Epic", None),
        site_issue("ARCH-50", "ARCH", "Sub-task", Some("PLAT-7")),
        site_issue("ARCH-51", "ARCH", "Story", Some("PLAT-5")),
    ];
    let others = vec![
        site_issue("PLAT-7", "PLAT", "Story", Some("PLAT-1")),
        site_issue("PLAT-1", "PLAT", "Epic", Some("INIT-1")),
        site_issue("PLAT-5", "PLAT", "Epic", None),
        site_issue("INIT-1", "INIT", "Initiative", None),
    ];
    let (svc, _, _) = connect_with_search(
        &server,
        FakeSearch::new(project, others),
        CachePolicy::default(),
    )
    .await;

    let relatives = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("hierarchy")
        .relatives;

    let asked: Vec<Vec<String>> = relative_searches(&server, "key in")
        .await
        .iter()
        .map(|b| listed(b["jql"].as_str().unwrap_or_default(), "key in (").unwrap_or_default())
        .collect();
    assert_eq!(
        asked,
        vec![vec!["PLAT-7", "PLAT-5"], vec!["PLAT-1"]],
        "the parents, then the epic above the one that is not an epic"
    );
    assert_eq!(
        key_list(&relatives.issues),
        vec!["PLAT-7", "PLAT-5", "PLAT-1"]
    );
    assert!(relatives.missing_parents.is_empty());
    assert!(matches!(relatives.parents, RelativesLookup::Complete));
}

/// Offline, the epic above a cached parent in another project comes from the cache too.
#[tokio::test]
async fn offline_the_epic_of_a_cached_parent_comes_from_the_cache_too() {
    let (svc, storage, _) = demo_service().await;
    let tenant = svc.active_tenant().await;
    let demo = DemoJiraGateway::seeded();
    let story = demo.issue("ARCH-150").await.expect("demo story");
    let epic = demo.issue("PLAT-5").await.expect("demo epic");
    let made = |from: &Issue, key: &str, id: &str, project: &str, parent: &str| {
        let mut issue = from.clone();
        issue.key = IssueKey::new(key);
        issue.id = IssueId::new(id);
        issue.project_key = ProjectKey::new(project);
        issue.parent_key = Some(IssueKey::new(parent));
        issue
    };
    let mut plat_9 = epic.clone();
    plat_9.key = IssueKey::new("PLAT-9");
    plat_9.id = IssueId::new("20009");
    storage
        .upsert_issues(
            tenant,
            CachePolicy::MetadataOnly,
            vec![
                made(&story, "ARCH-162", "10162", "ARCH", "PLAT-8"),
                made(&story, "PLAT-8", "20008", "PLAT", "PLAT-9"),
                plat_9,
            ],
        )
        .await
        .expect("cache");
    svc.set_offline(true).await;

    let offline = svc
        .load_project_hierarchy_with_relatives(&arch())
        .await
        .expect("offline hierarchy")
        .relatives;

    let keys = key_list(&offline.issues);
    assert!(
        keys.contains(&"PLAT-8") && keys.contains(&"PLAT-9"),
        "{keys:?}"
    );
    assert!(
        offline.missing_parents.is_empty(),
        "{:?}",
        offline.missing_parents
    );
}
