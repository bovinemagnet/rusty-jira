//! Synchronisation lifecycle tests driven by a scripted `JiraGateway` double.

use super::*;
use async_trait::async_trait;
use chrono::DateTime;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

const FULL: CachePolicy = CachePolicy::FullSelectedProjects;
const COMPLETE: SyncOptions = SyncOptions {
    sync_comments: true,
    full_reconcile: false,
};

fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("valid timestamp")
        .with_timezone(&Utc)
}

fn issue(id: &str, key: &str, summary: &str) -> Issue {
    let at = ts("2026-02-01T10:00:00Z");
    Issue {
        site_id: SiteId::new("site"),
        id: IssueId::new(id),
        key: IssueKey::new(key),
        project_id: ProjectId::new("p-ARCH"),
        project_key: ProjectKey::new("ARCH"),
        summary: summary.into(),
        description_adf: None,
        status: Status {
            id: StatusId::new("1"),
            name: "Open".into(),
            category: StatusCategory::ToDo,
        },
        issue_type: IssueType {
            id: "1".into(),
            name: "Task".into(),
            subtask: false,
        },
        priority: None,
        assignee: None,
        reporter: None,
        labels: Vec::new(),
        fix_versions: Vec::new(),
        parent_key: None,
        due_date: None,
        created_at: at,
        updated_at: at,
        fetched_at: at,
        custom_fields: BTreeMap::new(),
        links: Vec::new(),
        comment_count: 0,
        capabilities: IssueCapabilities::default(),
    }
}

fn comment(id: &str, issue_id: &str, text: &str) -> Comment {
    let at = ts("2026-02-02T10:00:00Z");
    Comment {
        id: CommentId::new(id),
        issue_id: IssueId::new(issue_id),
        author: UserRef {
            account_id: UserAccountId::new("u-1"),
            display_name: "Alice".into(),
            email_address: None,
            avatar_url: None,
        },
        body_adf: json!({"type": "doc", "version": 1, "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": text}]}
        ]}),
        created_at: at,
        updated_at: at,
        fetched_at: at,
    }
}

fn project(n: usize) -> Project {
    Project {
        id: ProjectId::new(format!("p-{n}")),
        key: ProjectKey::new(format!("P{n}")),
        name: format!("Project {n}"),
        project_type_key: None,
        style: None,
        avatar_url: None,
        is_favourite: false,
    }
}

/// Scripted Jira double: serves explicit issue pages and paginated comments, and can
/// fail or cancel at a chosen page to simulate interrupted traversals.
#[derive(Default)]
struct FakeJira {
    projects: Vec<Project>,
    project_page_size: usize,
    issue_pages: Vec<Vec<Issue>>,
    fail_issue_page: Option<usize>,
    cancel_at_issue_page: Option<(usize, CancellationToken)>,
    comments: HashMap<String, Vec<Comment>>,
    comment_page_size: usize,
    fail_comment_page: HashMap<String, usize>,
    searches: Mutex<Vec<IssueQuery>>,
    project_requests: Mutex<Vec<u32>>,
    comment_requests: Mutex<Vec<(String, u32)>>,
}

impl FakeJira {
    fn with_pages(pages: Vec<Vec<Issue>>) -> Self {
        Self {
            issue_pages: pages,
            comment_page_size: 50,
            project_page_size: 50,
            ..Self::default()
        }
    }

    fn jqls(&self) -> Vec<String> {
        self.searches
            .lock()
            .expect("lock")
            .iter()
            .map(|q| q.jql.clone())
            .collect()
    }

    fn tokens(&self) -> Vec<Option<String>> {
        self.searches
            .lock()
            .expect("lock")
            .iter()
            .map(|q| q.next_page_token.clone())
            .collect()
    }
}

fn unused<T>() -> Result<T, JiraError> {
    Err(JiraError::Internal("not used by sync tests".into()))
}

fn transient() -> JiraError {
    JiraError::Transient {
        status: Some(503),
        message: "synthetic outage".into(),
    }
}

#[async_trait]
impl JiraGateway for FakeJira {
    async fn myself(&self) -> Result<UserIdentity, JiraError> {
        unused()
    }
    async fn projects(&self, page: PageRequest) -> Result<ProjectPage, JiraError> {
        self.project_requests
            .lock()
            .expect("lock")
            .push(page.start_at);
        let start = page.start_at as usize;
        let end = (start + self.project_page_size).min(self.projects.len());
        Ok(ProjectPage {
            projects: self.projects.get(start..end).unwrap_or_default().to_vec(),
            start_at: page.start_at,
            total: Some(self.projects.len() as u32),
            is_last: end >= self.projects.len(),
        })
    }
    async fn versions(&self, _key: &ProjectKey) -> Result<Vec<ProjectVersion>, JiraError> {
        unused()
    }
    async fn search(&self, query: IssueQuery) -> Result<IssuePage, JiraError> {
        let index = query
            .next_page_token
            .as_deref()
            .map_or(0, |t| t.parse::<usize>().expect("token is a page index"));
        self.searches.lock().expect("lock").push(query);
        if let Some((at, token)) = &self.cancel_at_issue_page
            && *at == index
        {
            token.cancel();
        }
        if self.fail_issue_page == Some(index) {
            return Err(transient());
        }
        let has_more = index + 1 < self.issue_pages.len();
        Ok(IssuePage {
            issues: self.issue_pages.get(index).cloned().unwrap_or_default(),
            next_page_token: has_more.then(|| (index + 1).to_string()),
            is_last: !has_more,
            total_approx: None,
            source: DataSource::LiveServer,
        })
    }
    async fn issue(&self, _id: &str) -> Result<Issue, JiraError> {
        unused()
    }
    async fn edit_meta(&self, _id: &str) -> Result<EditMeta, JiraError> {
        unused()
    }
    async fn update(&self, _id: &str, _patch: IssuePatch) -> Result<(), JiraError> {
        unused()
    }
    async fn assign(&self, _id: &str, _acc: Option<&UserAccountId>) -> Result<(), JiraError> {
        unused()
    }
    async fn transitions(&self, _id: &str) -> Result<Vec<Transition>, JiraError> {
        unused()
    }
    async fn transition(&self, _id: &str, _req: TransitionRequest) -> Result<(), JiraError> {
        unused()
    }
    async fn comments(&self, id_or_key: &str, page: PageRequest) -> Result<CommentPage, JiraError> {
        self.comment_requests
            .lock()
            .expect("lock")
            .push((id_or_key.to_owned(), page.start_at));
        let all = self.comments.get(id_or_key).cloned().unwrap_or_default();
        let start = page.start_at as usize;
        if self.fail_comment_page.get(id_or_key) == Some(&(start / self.comment_page_size)) {
            return Err(transient());
        }
        let end = (start + self.comment_page_size).min(all.len());
        Ok(CommentPage {
            comments: all.get(start..end).unwrap_or_default().to_vec(),
            start_at: page.start_at,
            total: all.len() as u32,
            is_last: end >= all.len(),
        })
    }
    async fn add_comment(&self, _id: &str, _body: serde_json::Value) -> Result<Comment, JiraError> {
        unused()
    }
    async fn changelog(&self, _id: &str) -> Result<Vec<HistoryEntry>, JiraError> {
        unused()
    }
    async fn assignable_users(
        &self,
        _key: &ProjectKey,
        _query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError> {
        unused()
    }
    async fn parse_jql(&self, _jql: &str) -> Result<JqlParseResult, JiraError> {
        unused()
    }
    async fn create_issue(&self, _req: CreateIssueRequest) -> Result<Issue, JiraError> {
        unused()
    }
}

struct Harness {
    storage: SqliteStorage,
    coordinator: SyncCoordinator,
    tenant: TenantKey,
    project: ProjectKey,
}

fn harness() -> Harness {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let site = AccountSite {
        account_id: AccountId::new("acc"),
        site_id: SiteId::new("site"),
        display_name: "Example".into(),
        base_url: "https://example.atlassian.net".into(),
        cloud_id: None,
        auth_mode: AuthMode::Demo,
        cache_config: CacheConfig::default(),
        created_at: ts("2026-01-01T00:00:00Z"),
    };
    storage.upsert_account_site(&site).expect("site");
    Harness {
        coordinator: SyncCoordinator::new(storage.clone()),
        storage,
        tenant: site.tenant_key(),
        project: ProjectKey::new("ARCH"),
    }
}

impl Harness {
    async fn sync(
        &self,
        fake: &Arc<FakeJira>,
        options: SyncOptions,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, JiraError> {
        let port: Arc<dyn JiraGateway> = fake.clone();
        self.coordinator
            .sync_project(&self.tenant, FULL, &self.project, &port, options, cancel)
            .await
    }

    fn state(&self) -> Option<SyncState> {
        self.storage
            .get_sync_state(&self.tenant, "project:ARCH")
            .expect("state")
    }

    fn cached_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .storage
            .list_issues(&self.tenant, None, None, 1000, 0)
            .expect("list")
            .into_iter()
            .map(|i| i.key.as_str().to_owned())
            .collect();
        keys.sort();
        keys
    }

    fn seed(&self, issues: &[Issue]) {
        self.storage
            .upsert_issues(&self.tenant, FULL, issues)
            .expect("seed");
    }

    fn seed_checkpoint(&self, watermark: DateTime<Utc>) -> SyncState {
        let state = SyncState {
            scope: "project:ARCH".into(),
            watermark: Some(watermark),
            last_completed_at: Some(watermark),
            indexed_issues: 0,
            indexed_comments: 0,
            comments_complete: true,
            last_error: None,
        };
        self.storage
            .upsert_sync_state(&self.tenant, &state)
            .expect("checkpoint");
        state
    }
}

// -----------------------------------------------------------------------------
// Projects
// -----------------------------------------------------------------------------

#[tokio::test]
async fn project_sync_paginates_until_last_page() {
    let h = harness();
    let fake = Arc::new(FakeJira {
        projects: (1..=5).map(project).collect(),
        project_page_size: 2,
        ..FakeJira::with_pages(Vec::new())
    });
    let port: Arc<dyn JiraGateway> = fake.clone();
    let projects = h
        .coordinator
        .sync_projects(&h.tenant, FULL, &port, &CancellationToken::new())
        .await
        .expect("sync projects");
    assert_eq!(projects.len(), 5);
    assert_eq!(*fake.project_requests.lock().expect("lock"), vec![0, 2, 4]);
    assert_eq!(h.storage.list_projects(&h.tenant).expect("list").len(), 5);
}

#[tokio::test]
async fn cancelled_project_sync_stores_nothing() {
    let h = harness();
    let fake = Arc::new(FakeJira {
        projects: vec![project(1)],
        ..FakeJira::with_pages(Vec::new())
    });
    let port: Arc<dyn JiraGateway> = fake.clone();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = h
        .coordinator
        .sync_projects(&h.tenant, FULL, &port, &cancel)
        .await;
    assert!(matches!(result, Err(JiraError::Cancelled)));
    assert!(fake.project_requests.lock().expect("lock").is_empty());
    assert!(h.storage.list_projects(&h.tenant).expect("list").is_empty());
}

// -----------------------------------------------------------------------------
// Initial and incremental traversal
// -----------------------------------------------------------------------------

#[tokio::test]
async fn initial_sync_follows_cursor_pages_and_advances_checkpoint() {
    let h = harness();
    let fake = Arc::new(FakeJira::with_pages(vec![
        vec![issue("1", "ARCH-1", "one"), issue("2", "ARCH-2", "two")],
        vec![issue("3", "ARCH-3", "three"), issue("4", "ARCH-4", "four")],
        vec![issue("5", "ARCH-5", "five")],
    ]));
    let before = Utc::now();
    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("sync");

    assert_eq!(report.scope, "project:ARCH");
    assert_eq!(report.issues_synced, 5);
    assert_eq!(report.issues_evicted, 0);
    assert_eq!(
        fake.tokens(),
        vec![None, Some("1".to_owned()), Some("2".to_owned())]
    );
    for jql in fake.jqls() {
        assert!(jql.starts_with("project = \"ARCH\""), "{jql}");
        assert!(
            !jql.contains("updated >="),
            "initial sync is unbounded: {jql}"
        );
    }
    assert_eq!(
        h.cached_keys(),
        vec!["ARCH-1", "ARCH-2", "ARCH-3", "ARCH-4", "ARCH-5"]
    );

    let state = h.state().expect("checkpoint");
    let watermark = state.watermark.expect("watermark");
    assert!(watermark >= before && watermark <= report.completed_at);
    assert_eq!(state.last_completed_at, Some(report.completed_at));
    assert_eq!(state.indexed_issues, 5);
    assert!(state.last_error.is_none());
    assert!(state.comments_complete);
}

#[tokio::test]
async fn incremental_sync_queries_overlapping_window_and_never_evicts() {
    let h = harness();
    h.seed(&[
        issue("1", "ARCH-1", "unchanged"),
        issue("2", "ARCH-2", "edited"),
    ]);
    let watermark = ts("2026-03-10T12:03:30Z");
    h.seed_checkpoint(watermark);
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue(
        "2",
        "ARCH-2",
        "edited again",
    )]]));

    let before = Utc::now();
    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("sync");
    let after = Utc::now();

    let jqls = fake.jqls();
    assert_eq!(jqls.len(), 1);
    // The window is relative to the sync's own clock reading: whole minutes since the
    // watermark, rounded up, plus the five-minute overlap.
    let minutes_since = |now: DateTime<Utc>| {
        (now - watermark).num_milliseconds().saturating_add(59_999) / 60_000 + 5
    };
    let window: i64 = jqls[0]
        .split("updated >= \"-")
        .nth(1)
        .and_then(|rest| rest.split("m\"").next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("expected a relative updated window: {}", jqls[0]));
    assert!(
        (minutes_since(before)..=minutes_since(after)).contains(&window),
        "expected a five-minute overlap: {}",
        jqls[0]
    );
    assert_eq!(report.issues_synced, 1);
    assert_eq!(
        report.issues_evicted, 0,
        "absence from a delta window is not deletion"
    );
    assert_eq!(h.cached_keys(), vec!["ARCH-1", "ARCH-2"]);
    let edited = h
        .storage
        .get_issue_by_key(&h.tenant, &IssueKey::new("ARCH-2"))
        .expect("read")
        .expect("present");
    assert_eq!(edited.summary, "edited again");
    assert!(h.state().expect("state").watermark.expect("wm") > watermark);
}

#[tokio::test]
async fn full_reconcile_ignores_watermark_and_evicts_missing_issues() {
    let h = harness();
    h.seed(&[
        issue("1", "ARCH-1", "kept"),
        issue("2", "ARCH-2", "deleted on server"),
    ]);
    h.seed_checkpoint(ts("2026-03-10T12:00:00Z"));
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue(
        "1", "ARCH-1", "kept",
    )]]));

    let report = h
        .sync(
            &fake,
            SyncOptions {
                sync_comments: false,
                full_reconcile: true,
            },
            &CancellationToken::new(),
        )
        .await
        .expect("sync");

    assert!(!fake.jqls()[0].contains("updated >="));
    assert_eq!(report.issues_evicted, 1);
    assert_eq!(h.cached_keys(), vec!["ARCH-1"]);
    let search = h
        .storage
        .search_fts(&h.tenant, "\"deleted\"", &SearchFilter::default(), 10)
        .expect("fts");
    assert!(search.is_empty(), "evicted issue must leave the index");
}

#[tokio::test]
async fn duplicate_issue_across_pages_is_counted_once() {
    let h = harness();
    let fake = Arc::new(FakeJira::with_pages(vec![
        vec![issue("1", "ARCH-1", "a"), issue("2", "ARCH-2", "b")],
        vec![issue("2", "ARCH-2", "b"), issue("3", "ARCH-3", "c")],
    ]));
    let report = h
        .sync(
            &fake,
            SyncOptions {
                sync_comments: false,
                full_reconcile: false,
            },
            &CancellationToken::new(),
        )
        .await
        .expect("sync");
    assert_eq!(report.issues_synced, 3);
    assert_eq!(h.cached_keys(), vec!["ARCH-1", "ARCH-2", "ARCH-3"]);
}

// -----------------------------------------------------------------------------
// Failed, cancelled and restarted traversals
// -----------------------------------------------------------------------------

#[tokio::test]
async fn failed_traversal_keeps_checkpoint_and_evicts_nothing() {
    let h = harness();
    h.seed(&[issue("9", "ARCH-9", "only on a later page")]);
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z"));
    let fake = Arc::new(FakeJira {
        fail_issue_page: Some(1),
        ..FakeJira::with_pages(vec![
            vec![issue("1", "ARCH-1", "first page")],
            vec![issue("9", "ARCH-9", "only on a later page")],
        ])
    });

    let result = h
        .sync(
            &fake,
            SyncOptions {
                sync_comments: true,
                full_reconcile: true,
            },
            &CancellationToken::new(),
        )
        .await;

    assert!(matches!(result, Err(JiraError::Transient { .. })));
    assert_eq!(
        h.cached_keys(),
        vec!["ARCH-1", "ARCH-9"],
        "partial scan is inconclusive: nothing evicted, fetched pages kept"
    );
    let state = h.state().expect("state");
    assert_eq!(state.watermark, prior.watermark);
    assert_eq!(state.last_completed_at, prior.last_completed_at);
    assert!(state.last_error.is_some());
    assert!(fake.comment_requests.lock().expect("lock").is_empty());
    let coverage = h.storage.index_coverage(&h.tenant, FULL).expect("coverage");
    assert_eq!(
        coverage.project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::SyncFailed)]
    );
}

#[tokio::test]
async fn cancellation_mid_traversal_is_inconclusive() {
    let h = harness();
    h.seed(&[issue("9", "ARCH-9", "not yet seen")]);
    let cancel = CancellationToken::new();
    let fake = Arc::new(FakeJira {
        cancel_at_issue_page: Some((0, cancel.clone())),
        ..FakeJira::with_pages(vec![
            vec![issue("1", "ARCH-1", "first")],
            vec![issue("9", "ARCH-9", "not yet seen")],
        ])
    });

    let result = h
        .sync(
            &fake,
            SyncOptions {
                sync_comments: true,
                full_reconcile: true,
            },
            &cancel,
        )
        .await;

    assert!(matches!(result, Err(JiraError::Cancelled)));
    assert_eq!(fake.jqls().len(), 1);
    assert_eq!(h.cached_keys(), vec!["ARCH-1", "ARCH-9"]);
    assert!(
        h.state().is_none(),
        "cancellation is not a failure and must not record a checkpoint or error"
    );
}

#[tokio::test]
async fn cancellation_keeps_prior_checkpoint_and_is_not_reported_as_failure() {
    let h = harness();
    h.seed(&[issue("9", "ARCH-9", "not yet seen")]);
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z"));
    let cancel = CancellationToken::new();
    let fake = Arc::new(FakeJira {
        cancel_at_issue_page: Some((0, cancel.clone())),
        ..FakeJira::with_pages(vec![
            vec![issue("1", "ARCH-1", "first")],
            vec![issue("9", "ARCH-9", "not yet seen")],
        ])
    });

    let result = h.sync(&fake, COMPLETE, &cancel).await;

    assert!(matches!(result, Err(JiraError::Cancelled)));
    let state = h.state().expect("state");
    assert_eq!(state.watermark, prior.watermark);
    assert_eq!(state.last_completed_at, prior.last_completed_at);
    assert!(state.last_error.is_none(), "{:?}", state.last_error);
    let coverage = h.storage.index_coverage(&h.tenant, FULL).expect("coverage");
    assert_eq!(
        coverage.project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::Complete)]
    );
}

fn one_issue_pages(count: usize) -> Vec<Vec<Issue>> {
    (1..=count)
        .map(|n| vec![issue(&n.to_string(), &format!("ARCH-{n}"), "paged")])
        .collect()
}

const RECONCILE: SyncOptions = SyncOptions {
    sync_comments: true,
    full_reconcile: true,
};

#[tokio::test]
async fn truncated_traversal_keeps_checkpoint_and_reports_incomplete_coverage() {
    let h = harness();
    h.seed(&[issue("999", "ARCH-999", "beyond the page cap")]);
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z"));
    let fake = Arc::new(FakeJira::with_pages(one_issue_pages(201)));

    let report = h
        .sync(&fake, RECONCILE, &CancellationToken::new())
        .await
        .expect("fetched pages are still kept");

    assert_eq!(fake.jqls().len(), 200, "traversal is bounded per cycle");
    assert_eq!(report.issues_synced, 200);
    assert_eq!(
        report.issues_evicted, 0,
        "a truncated scan is not deletion proof"
    );
    assert!(h.cached_keys().contains(&"ARCH-999".to_owned()));
    let state = h.state().expect("state");
    assert_eq!(
        state.watermark, prior.watermark,
        "unfetched pages must be picked up by the next run"
    );
    assert_eq!(state.last_completed_at, prior.last_completed_at);
    assert!(!state.comments_complete);
    assert!(state.last_error.is_some());
    let coverage = h.storage.index_coverage(&h.tenant, FULL).expect("coverage");
    assert!(!coverage.comments_complete);
    assert_eq!(
        coverage.project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::SyncFailed)]
    );
}

#[tokio::test]
async fn traversal_ending_exactly_at_the_page_cap_is_complete() {
    let h = harness();
    h.seed(&[issue("999", "ARCH-999", "deleted on server")]);
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z"));
    let fake = Arc::new(FakeJira::with_pages(one_issue_pages(200)));

    let report = h
        .sync(&fake, RECONCILE, &CancellationToken::new())
        .await
        .expect("sync");

    assert_eq!(fake.jqls().len(), 200);
    assert_eq!(report.issues_evicted, 1);
    assert!(!h.cached_keys().contains(&"ARCH-999".to_owned()));
    let state = h.state().expect("state");
    assert!(state.watermark.expect("watermark") > prior.watermark.expect("prior"));
    assert!(state.last_error.is_none());
    assert!(state.comments_complete);
}

#[tokio::test]
async fn restart_after_failed_initial_sync_runs_a_full_traversal() {
    let h = harness();
    h.seed(&[issue("8", "ARCH-8", "stale cache entry")]);
    let failing = Arc::new(FakeJira {
        fail_issue_page: Some(0),
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "live")]])
    });
    assert!(
        h.sync(&failing, COMPLETE, &CancellationToken::new())
            .await
            .is_err()
    );
    let failed = h.state().expect("state recorded on failure");
    assert!(failed.watermark.is_none());
    assert!(failed.last_error.is_some());

    let healthy = Arc::new(FakeJira::with_pages(vec![vec![issue(
        "1", "ARCH-1", "live",
    )]]));
    let report = h
        .sync(&healthy, COMPLETE, &CancellationToken::new())
        .await
        .expect("restart");
    assert!(!healthy.jqls()[0].contains("updated >="));
    assert_eq!(report.issues_evicted, 1);
    assert_eq!(h.cached_keys(), vec!["ARCH-1"]);
    let state = h.state().expect("state");
    assert!(state.watermark.is_some());
    assert!(state.last_error.is_none());
}

// -----------------------------------------------------------------------------
// Comments
// -----------------------------------------------------------------------------

#[tokio::test]
async fn comments_are_backfilled_across_pages() {
    let h = harness();
    let mut comments = HashMap::new();
    comments.insert(
        "ARCH-1".to_owned(),
        (1..=5)
            .map(|n| comment(&format!("c-{n}"), "1", &format!("note {n}")))
            .collect(),
    );
    let fake = Arc::new(FakeJira {
        comments,
        comment_page_size: 2,
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "with comments")]])
    });

    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("sync");

    assert_eq!(report.comments_synced, 5);
    assert_eq!(
        *fake.comment_requests.lock().expect("lock"),
        vec![
            ("ARCH-1".to_owned(), 0),
            ("ARCH-1".to_owned(), 2),
            ("ARCH-1".to_owned(), 4)
        ]
    );
    assert_eq!(
        h.storage
            .list_comments(&h.tenant, &IssueId::new("1"))
            .expect("comments")
            .len(),
        5
    );
    let state = h.state().expect("state");
    assert!(state.comments_complete);
    assert_eq!(state.indexed_comments, 5);
}

#[tokio::test]
async fn comment_failure_marks_coverage_partial_without_failing_issue_sync() {
    let h = harness();
    let mut comments = HashMap::new();
    comments.insert("ARCH-1".to_owned(), vec![comment("c-1", "1", "fine")]);
    comments.insert(
        "ARCH-2".to_owned(),
        vec![comment("c-2", "2", "unreachable")],
    );
    let mut fail_comment_page = HashMap::new();
    fail_comment_page.insert("ARCH-2".to_owned(), 0);
    let fake = Arc::new(FakeJira {
        comments,
        fail_comment_page,
        ..FakeJira::with_pages(vec![vec![
            issue("1", "ARCH-1", "a"),
            issue("2", "ARCH-2", "b"),
        ]])
    });

    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("issue sync still succeeds");
    assert_eq!(report.issues_synced, 2);
    assert_eq!(report.comments_synced, 1);
    let state = h.state().expect("state");
    assert!(!state.comments_complete);
    assert!(state.watermark.is_some());
    let coverage = h.storage.index_coverage(&h.tenant, FULL).expect("coverage");
    assert!(!coverage.comments_complete);
    assert_eq!(
        coverage.project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::CommentsPartial)]
    );
}

/// First run: ARCH-2's comments fail, so comment coverage is partial.
async fn sync_with_failing_arch2_comments(h: &Harness) {
    let mut comments = HashMap::new();
    comments.insert("ARCH-1".to_owned(), vec![comment("c-1", "1", "fine")]);
    comments.insert("ARCH-2".to_owned(), vec![comment("c-2", "2", "late")]);
    let mut fail_comment_page = HashMap::new();
    fail_comment_page.insert("ARCH-2".to_owned(), 0);
    let fake = Arc::new(FakeJira {
        comments,
        fail_comment_page,
        ..FakeJira::with_pages(vec![vec![
            issue("1", "ARCH-1", "a"),
            issue("2", "ARCH-2", "b"),
        ]])
    });
    h.sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("first sync");
    assert!(!h.state().expect("state").comments_complete);
}

#[tokio::test]
async fn partial_comment_coverage_is_not_reset_by_an_incremental_run() {
    let h = harness();
    sync_with_failing_arch2_comments(&h).await;

    // Only ARCH-1 changed; ARCH-2's comments are still unreachable.
    let mut comments = HashMap::new();
    comments.insert("ARCH-1".to_owned(), vec![comment("c-1", "1", "fine")]);
    comments.insert("ARCH-2".to_owned(), vec![comment("c-2", "2", "late")]);
    let mut fail_comment_page = HashMap::new();
    fail_comment_page.insert("ARCH-2".to_owned(), 0);
    let fake = Arc::new(FakeJira {
        comments,
        fail_comment_page,
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a edited")]])
    });
    h.sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("incremental sync");

    assert!(fake.jqls()[0].contains("updated >="));
    assert!(
        !h.state().expect("state").comments_complete,
        "missing comments are still missing"
    );
    assert_eq!(
        h.storage
            .index_coverage(&h.tenant, FULL)
            .expect("coverage")
            .project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::CommentsPartial)]
    );
}

#[tokio::test]
async fn incremental_run_backfills_comments_for_every_cached_issue_after_partial_coverage() {
    let h = harness();
    sync_with_failing_arch2_comments(&h).await;

    // ARCH-2 has not changed, but its comments are reachable again.
    let mut comments = HashMap::new();
    comments.insert("ARCH-1".to_owned(), vec![comment("c-1", "1", "fine")]);
    comments.insert("ARCH-2".to_owned(), vec![comment("c-2", "2", "late")]);
    let fake = Arc::new(FakeJira {
        comments,
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a edited")]])
    });
    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("incremental sync");

    assert!(fake.jqls()[0].contains("updated >="));
    let mut requested: Vec<String> = fake
        .comment_requests
        .lock()
        .expect("lock")
        .iter()
        .map(|(key, _)| key.clone())
        .collect();
    requested.sort();
    assert_eq!(requested, vec!["ARCH-1", "ARCH-2"]);
    assert_eq!(report.comments_synced, 2);
    assert_eq!(
        h.storage
            .list_comments(&h.tenant, &IssueId::new("2"))
            .expect("comments")
            .len(),
        1
    );
    assert!(h.state().expect("state").comments_complete);
}

#[tokio::test]
async fn incremental_run_with_complete_coverage_only_refreshes_updated_issues() {
    let h = harness();
    h.seed(&[issue("1", "ARCH-1", "a"), issue("2", "ARCH-2", "b")]);
    h.seed_checkpoint(ts("2026-03-10T12:00:00Z"));
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue(
        "1", "ARCH-1", "a edited",
    )]]));

    h.sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("incremental sync");

    assert_eq!(
        *fake.comment_requests.lock().expect("lock"),
        vec![("ARCH-1".to_owned(), 0)]
    );
    assert!(h.state().expect("state").comments_complete);
}

#[tokio::test]
async fn interrupted_comment_scan_leaves_cached_comments_untouched() {
    let h = harness();
    let target = issue("1", "ARCH-1", "a");
    h.seed(std::slice::from_ref(&target));
    h.storage
        .replace_issue_comments(
            &h.tenant,
            FULL,
            &target.id,
            &target.key,
            &target.project_key,
            &[comment("c-old", "1", "cached")],
        )
        .expect("seed comments");
    let mut comments = HashMap::new();
    comments.insert(
        "ARCH-1".to_owned(),
        vec![comment("c-1", "1", "x"), comment("c-2", "1", "y")],
    );
    let mut fail_comment_page = HashMap::new();
    fail_comment_page.insert("ARCH-1".to_owned(), 1);
    let fake = Arc::new(FakeJira {
        comments,
        comment_page_size: 1,
        fail_comment_page,
        ..FakeJira::with_pages(Vec::new())
    });
    let port: Arc<dyn JiraGateway> = fake.clone();

    let result = h
        .coordinator
        .sync_issue_comments(&h.tenant, FULL, &target, &port, &CancellationToken::new())
        .await;
    assert!(result.is_err());
    let cached: Vec<String> = h
        .storage
        .list_comments(&h.tenant, &target.id)
        .expect("comments")
        .into_iter()
        .map(|c| c.id.as_str().to_owned())
        .collect();
    assert_eq!(cached, vec!["c-old"]);
}

#[tokio::test]
async fn independent_comment_refresh_replaces_deleted_comments_and_pins_issue_id() {
    let h = harness();
    let target = issue("1", "ARCH-1", "a");
    h.seed(std::slice::from_ref(&target));
    h.storage
        .replace_issue_comments(
            &h.tenant,
            FULL,
            &target.id,
            &target.key,
            &target.project_key,
            &[comment("c-old", "1", "removedremark")],
        )
        .expect("seed comments");
    let mut comments = HashMap::new();
    // The server payload carries an unrelated issue id; the coordinator must pin it.
    comments.insert(
        "ARCH-1".to_owned(),
        vec![comment("c-new", "bogus", "freshremark")],
    );
    let fake = Arc::new(FakeJira {
        comments,
        ..FakeJira::with_pages(Vec::new())
    });
    let port: Arc<dyn JiraGateway> = fake.clone();

    let count = h
        .coordinator
        .sync_issue_comments(&h.tenant, FULL, &target, &port, &CancellationToken::new())
        .await
        .expect("refresh");
    assert_eq!(count, 1);
    let cached = h
        .storage
        .list_comments(&h.tenant, &target.id)
        .expect("comments");
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].id.as_str(), "c-new");
    assert_eq!(cached[0].issue_id, target.id);
    let fts = |term: &str| {
        h.storage
            .search_fts(&h.tenant, term, &SearchFilter::default(), 10)
            .expect("fts")
    };
    assert!(fts("\"removedremark\"").is_empty());
    assert_eq!(fts("\"freshremark\"").len(), 1);
}

#[tokio::test]
async fn skipping_comments_reports_partial_coverage() {
    let h = harness();
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a")]]));
    let report = h
        .sync(
            &fake,
            SyncOptions {
                sync_comments: false,
                full_reconcile: false,
            },
            &CancellationToken::new(),
        )
        .await
        .expect("sync");
    assert_eq!(report.comments_synced, 0);
    assert!(fake.comment_requests.lock().expect("lock").is_empty());
    assert!(!h.state().expect("state").comments_complete);
}

#[tokio::test]
async fn metadata_only_policy_never_fetches_comments() {
    let h = harness();
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a")]]));
    let port: Arc<dyn JiraGateway> = fake.clone();
    h.coordinator
        .sync_project(
            &h.tenant,
            CachePolicy::MetadataOnly,
            &h.project,
            &port,
            COMPLETE,
            &CancellationToken::new(),
        )
        .await
        .expect("sync");
    assert!(fake.comment_requests.lock().expect("lock").is_empty());
    assert!(!h.state().expect("state").comments_complete);
}

#[tokio::test]
async fn disabled_policy_sync_records_no_checkpoint() {
    let h = harness();
    let port_for = |fake: &Arc<FakeJira>| -> Arc<dyn JiraGateway> { fake.clone() };

    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a")]]));
    h.coordinator
        .sync_project(
            &h.tenant,
            CachePolicy::Disabled,
            &h.project,
            &port_for(&fake),
            COMPLETE,
            &CancellationToken::new(),
        )
        .await
        .expect("sync");
    assert_eq!(
        h.state(),
        None,
        "nothing is cached under Disabled, so a watermark would skip data later (#18)"
    );

    let failing = Arc::new(FakeJira {
        fail_issue_page: Some(0),
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a")]])
    });
    let result = h
        .coordinator
        .sync_project(
            &h.tenant,
            CachePolicy::Disabled,
            &h.project,
            &port_for(&failing),
            COMPLETE,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(result, Err(JiraError::Transient { .. })));
    assert_eq!(h.state(), None);
}

#[tokio::test]
async fn checkpoint_counts_only_the_synced_project() {
    let h = harness();
    let mut other = issue("90", "OPS-1", "another project");
    other.project_key = ProjectKey::new("OPS");
    other.project_id = ProjectId::new("p-OPS");
    h.seed(std::slice::from_ref(&other));
    h.storage
        .replace_issue_comments(
            &h.tenant,
            FULL,
            &other.id,
            &other.key,
            &other.project_key,
            &[comment("c-ops", "90", "elsewhere")],
        )
        .expect("other comments");
    let mut comments = HashMap::new();
    comments.insert("ARCH-1".to_owned(), vec![comment("c-1", "1", "note")]);
    let fake = Arc::new(FakeJira {
        comments,
        ..FakeJira::with_pages(vec![vec![
            issue("1", "ARCH-1", "a"),
            issue("2", "ARCH-2", "b"),
        ]])
    });

    h.sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("sync");

    let state = h.state().expect("state");
    assert_eq!(state.indexed_issues, 2, "ARCH issues only");
    assert_eq!(state.indexed_comments, 1, "ARCH comments only");
}
