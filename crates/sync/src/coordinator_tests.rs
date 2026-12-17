//! Synchronisation lifecycle tests driven by a scripted `JiraGateway` double.

use super::*;
use async_trait::async_trait;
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
            hierarchy_level: None,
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
        starred_in_jira: false,
    }
}

/// The requests a [`FakeJira`] can leave unanswered.
#[derive(PartialEq)]
enum Unanswered {
    Comments,
    MembershipScan,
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
    /// Cancels the token when the first page of this issue's comments is requested.
    cancel_at_comments_of: Option<(String, CancellationToken)>,
    /// Cancels the token when the first request of this kind arrives, and never answers it.
    unanswered: Option<(Unanswered, CancellationToken)>,
    comments: HashMap<String, Vec<Comment>>,
    comment_page_size: usize,
    fail_comment_page: HashMap<String, usize>,
    /// Pages served to key-only membership scans; `None` serves `issue_pages` to them too.
    membership_pages: Option<Vec<Vec<Issue>>>,
    fail_membership_page: Option<usize>,
    /// The project listing fails at this `startAt`.
    fail_project_start: Option<u32>,
    /// The project listing never says which page is its last, and reports no total.
    unterminated_project_listing: bool,
    /// The project listing reports this total instead of the true one.
    reported_project_total: Option<u32>,
    /// When set, searches are answered from these issues instead of `issue_pages`: filtered by
    /// the JQL's relative `updated >=` window, ordered by `updated` as the JQL asks, one issue
    /// per page.
    timeline: Option<Vec<Issue>>,
    searches: Mutex<Vec<IssueQuery>>,
    project_requests: Mutex<Vec<u32>>,
    comment_requests: Mutex<Vec<(String, u32)>>,
}

impl FakeJira {
    /// Cancels the sync and never returns, if `kind` is to be left unanswered.
    async fn leave_unanswered(&self, kind: Unanswered) {
        if let Some((unanswered, token)) = &self.unanswered
            && *unanswered == kind
        {
            token.cancel();
            std::future::pending::<()>().await;
        }
    }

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

    /// The key-only membership scans, told apart by requesting nothing but the issue ID.
    fn membership_scans(&self) -> Vec<IssueQuery> {
        self.searches
            .lock()
            .expect("lock")
            .iter()
            .filter(|q| is_membership_scan(q))
            .cloned()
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

/// One page of a timeline search: the issue at `index` among those `jql` selects.
fn timeline_page(timeline: &[Issue], jql: &str, index: usize) -> IssuePage {
    // `JqlBuilder::updated_since` writes `updated >= "-<minutes>m"`.
    let since = jql.split("updated >= \"-").nth(1).map(|rest| {
        let minutes: i64 = rest
            .split('m')
            .next()
            .and_then(|m| m.parse().ok())
            .expect("relative minutes");
        Utc::now() - Duration::minutes(minutes)
    });
    let mut selected: Vec<&Issue> = timeline
        .iter()
        .filter(|i| since.is_none_or(|since| i.updated_at >= since))
        .collect();
    selected.sort_by_key(|i| i.updated_at);
    if jql.contains("ORDER BY updated DESC") {
        selected.reverse();
    }
    let has_more = index + 1 < selected.len();
    IssuePage {
        issues: selected
            .get(index)
            .map(|i| (*i).clone())
            .into_iter()
            .collect(),
        next_page_token: has_more.then(|| (index + 1).to_string()),
        is_last: !has_more,
        total_approx: None,
        source: DataSource::LiveServer,
    }
}

/// `count` issues ARCH-1..ARCH-<count>, each updated an hour after the one before, the last
/// an hour ago.
fn hourly_timeline(count: usize) -> Vec<Issue> {
    let now = Utc::now();
    (1..=count)
        .map(|n| {
            let mut i = issue(&n.to_string(), &format!("ARCH-{n}"), "timeline");
            i.updated_at = now - Duration::hours((count + 1 - n) as i64);
            i
        })
        .collect()
}

fn is_membership_scan(query: &IssueQuery) -> bool {
    query.fields == ["id"]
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
        if self.fail_project_start == Some(page.start_at) {
            return Err(transient());
        }
        let start = page.start_at as usize;
        let end = (start + self.project_page_size).min(self.projects.len());
        let true_total = self.projects.len() as u32;
        Ok(ProjectPage {
            projects: self.projects.get(start..end).unwrap_or_default().to_vec(),
            start_at: page.start_at,
            total: if self.unterminated_project_listing {
                None
            } else {
                Some(self.reported_project_total.unwrap_or(true_total))
            },
            is_last: !self.unterminated_project_listing && end >= self.projects.len(),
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
        let membership = is_membership_scan(&query);
        if let Some(timeline) = &self.timeline {
            let page = timeline_page(timeline, &query.jql, index);
            self.searches.lock().expect("lock").push(query);
            return Ok(page);
        }
        self.searches.lock().expect("lock").push(query);
        if membership {
            self.leave_unanswered(Unanswered::MembershipScan).await;
        }
        let (pages, fail_at) = match (&self.membership_pages, membership) {
            (Some(pages), true) => (pages, self.fail_membership_page),
            _ => (&self.issue_pages, self.fail_issue_page),
        };
        if let Some((at, token)) = &self.cancel_at_issue_page
            && *at == index
        {
            token.cancel();
        }
        if fail_at == Some(index) {
            return Err(transient());
        }
        let has_more = index + 1 < pages.len();
        Ok(IssuePage {
            issues: pages.get(index).cloned().unwrap_or_default(),
            next_page_token: has_more.then(|| (index + 1).to_string()),
            is_last: !has_more,
            total_approx: None,
            source: DataSource::LiveServer,
        })
    }
    async fn issues_by_keys(&self, _keys: &[IssueKey]) -> Result<KeyedIssues, JiraError> {
        unused()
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
        self.leave_unanswered(Unanswered::Comments).await;
        if let Some((key, token)) = &self.cancel_at_comments_of
            && key == id_or_key
            && page.start_at == 0
        {
            token.cancel();
        }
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
    async fn changelog(&self, _id: &str) -> Result<IssueHistory, JiraError> {
        unused()
    }
    async fn assignable_users(
        &self,
        _key: &ProjectKey,
        _query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError> {
        unused()
    }
    async fn search_assignable_users(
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
    async fn create_issue_types(&self, _: &ProjectKey) -> Result<Vec<CreateIssueType>, JiraError> {
        unused()
    }
    async fn create_fields(&self, _: &ProjectKey, _: &str) -> Result<Vec<FieldMeta>, JiraError> {
        unused()
    }
    async fn can_create_issues(&self, _: &ProjectKey) -> Result<bool, JiraError> {
        unused()
    }
    async fn link_types(&self) -> Result<Vec<IssueLinkType>, JiraError> {
        unused()
    }
    async fn link_issues(&self, _: &NewIssueLink) -> Result<(), JiraError> {
        unused()
    }
    async fn can_link_issues(&self, _: &ProjectKey) -> Result<bool, JiraError> {
        unused()
    }
    async fn boards(&self, _: &ProjectKey) -> Result<Vec<Board>, JiraError> {
        unused()
    }
}

struct Harness {
    storage: SqliteStorage,
    coordinator: SyncCoordinator,
    tenant: TenantKey,
    project: ProjectKey,
}

async fn harness() -> Harness {
    harness_on(SqliteStorage::open_in_memory().expect("open")).await
}

/// A harness on a temporary-file database, whose reads and writes can overlap (ADR-011).
async fn file_harness(dir: &tempfile::TempDir) -> Harness {
    harness_on(
        SqliteStorage::open_file(
            dir.path().join("cache.db"),
            &rusty_jira_storage::test_database_key(),
        )
        .expect("open"),
    )
    .await
}

async fn harness_on(storage: SqliteStorage) -> Harness {
    let site = AccountSite {
        account_id: AccountId::new("acc"),
        site_id: SiteId::new("site"),
        display_name: "Example".into(),
        base_url: "https://example.atlassian.net".into(),
        cloud_id: None,
        auth_mode: AuthMode::Demo,
        // Writes keep to the site's stored policy; each test passes the policy it syncs under.
        cache_config: CacheConfig {
            policy: CachePolicy::FullSelectedProjects,
            ..CacheConfig::default()
        },
        created_at: ts("2026-01-01T00:00:00Z"),
    };
    let tenant = site.tenant_key();
    storage.upsert_account_site(site).await.expect("site");
    Harness {
        coordinator: SyncCoordinator::new(storage.clone()),
        storage,
        tenant,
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

    async fn state(&self) -> Option<SyncState> {
        self.storage
            .get_sync_state(self.tenant.clone(), "project:ARCH".to_owned())
            .await
            .expect("state")
    }

    async fn cached_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .storage
            .list_issues(self.tenant.clone(), None, None, 1000, 0)
            .await
            .expect("list")
            .into_iter()
            .map(|i| i.key.as_str().to_owned())
            .collect();
        keys.sort();
        keys
    }

    async fn seed(&self, issues: &[Issue]) {
        self.storage
            .upsert_issues(self.tenant.clone(), FULL, issues.to_vec())
            .await
            .expect("seed");
    }

    async fn seed_checkpoint(&self, watermark: DateTime<Utc>) -> SyncState {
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
            .upsert_sync_state(self.tenant.clone(), state.clone())
            .await
            .expect("checkpoint");
        // A recent complete membership scan, so no reconcile is due yet.
        self.seed_reconciled_at(Utc::now()).await;
        state
    }

    async fn seed_reconciled_at(&self, at: DateTime<Utc>) {
        self.storage
            .record_reconciled_at(self.tenant.clone(), "project:ARCH".to_owned(), at)
            .await
            .expect("reconcile time");
    }

    async fn reconciled_at(&self) -> Option<DateTime<Utc>> {
        self.storage
            .last_reconciled_at(self.tenant.clone(), "project:ARCH".to_owned())
            .await
            .expect("reconcile time")
    }

    /// The cached search documents that match the FTS5 expression `expr`, from up to ten
    /// issues.
    async fn fts_hits(&self, expr: &str) -> Vec<rusty_jira_storage::RawSearchMatch> {
        self.storage
            .search_page(
                self.tenant.clone(),
                rusty_jira_storage::TextMatch::Fts(expr.to_owned()),
                String::new(),
                SearchFilter::default(),
                true,
                10,
            )
            .await
            .expect("fts")
            .matches
    }

    async fn cached_project_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .storage
            .list_projects(self.tenant.clone())
            .await
            .expect("projects")
            .into_iter()
            .map(|p| p.key.as_str().to_owned())
            .collect();
        keys.sort();
        keys
    }

    async fn sync_projects(&self, fake: &Arc<FakeJira>) -> Result<Vec<Project>, JiraError> {
        let port: Arc<dyn JiraGateway> = fake.clone();
        self.coordinator
            .sync_projects(&self.tenant, FULL, &port, &CancellationToken::new())
            .await
    }
}

// -----------------------------------------------------------------------------
// Projects
// -----------------------------------------------------------------------------

#[tokio::test]
async fn project_sync_paginates_until_last_page() {
    let h = harness().await;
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
    assert_eq!(
        h.storage
            .list_projects(h.tenant.clone())
            .await
            .expect("list")
            .len(),
        5
    );
}

#[tokio::test]
async fn cancelled_project_sync_stores_nothing() {
    let h = harness().await;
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
    assert!(
        h.storage
            .list_projects(h.tenant.clone())
            .await
            .expect("list")
            .is_empty()
    );
}

// -----------------------------------------------------------------------------
// Initial and incremental traversal
// -----------------------------------------------------------------------------

#[tokio::test]
async fn initial_sync_follows_cursor_pages_and_advances_checkpoint() {
    let h = harness().await;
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
        h.cached_keys().await,
        vec!["ARCH-1", "ARCH-2", "ARCH-3", "ARCH-4", "ARCH-5"]
    );

    let state = h.state().await.expect("checkpoint");
    let watermark = state.watermark.expect("watermark");
    assert!(watermark >= before && watermark <= report.completed_at);
    assert_eq!(state.last_completed_at, Some(report.completed_at));
    assert_eq!(state.indexed_issues, 5);
    assert!(state.last_error.is_none());
    assert!(state.comments_complete);
}

#[tokio::test]
async fn incremental_sync_queries_overlapping_window_and_never_evicts() {
    let h = harness().await;
    h.seed(&[
        issue("1", "ARCH-1", "unchanged"),
        issue("2", "ARCH-2", "edited"),
    ])
    .await;
    let watermark = ts("2026-03-10T12:03:30Z");
    h.seed_checkpoint(watermark).await;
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
    assert_eq!(h.cached_keys().await, vec!["ARCH-1", "ARCH-2"]);
    let edited = h
        .storage
        .get_issue_by_key(h.tenant.clone(), IssueKey::new("ARCH-2"))
        .await
        .expect("read")
        .expect("present");
    assert_eq!(edited.summary, "edited again");
    assert!(h.state().await.expect("state").watermark.expect("wm") > watermark);
}

#[tokio::test]
async fn full_reconcile_ignores_watermark_and_evicts_missing_issues() {
    let h = harness().await;
    h.seed(&[
        issue("1", "ARCH-1", "kept"),
        issue("2", "ARCH-2", "deleted on server"),
    ])
    .await;
    h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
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
    assert_eq!(h.cached_keys().await, vec!["ARCH-1"]);
    let search = h.fts_hits("\"deleted\"").await;
    assert!(search.is_empty(), "evicted issue must leave the index");
}

#[tokio::test]
async fn duplicate_issue_across_pages_is_counted_once() {
    let h = harness().await;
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
    assert_eq!(h.cached_keys().await, vec!["ARCH-1", "ARCH-2", "ARCH-3"]);
}

// -----------------------------------------------------------------------------
// Failed, cancelled and restarted traversals
// -----------------------------------------------------------------------------

#[tokio::test]
async fn failed_traversal_keeps_checkpoint_and_evicts_nothing() {
    let h = harness().await;
    h.seed(&[issue("9", "ARCH-9", "only on a later page")])
        .await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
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
        h.cached_keys().await,
        vec!["ARCH-1", "ARCH-9"],
        "partial scan is inconclusive: nothing evicted, fetched pages kept"
    );
    let state = h.state().await.expect("state");
    assert_eq!(state.watermark, prior.watermark);
    assert_eq!(state.last_completed_at, prior.last_completed_at);
    assert!(state.last_error.is_some());
    assert!(fake.comment_requests.lock().expect("lock").is_empty());
    let coverage = h
        .storage
        .index_coverage(h.tenant.clone(), FULL)
        .await
        .expect("coverage");
    assert_eq!(
        coverage.project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::SyncFailed)]
    );
}

#[tokio::test]
async fn cancellation_mid_traversal_is_inconclusive() {
    let h = harness().await;
    h.seed(&[issue("9", "ARCH-9", "not yet seen")]).await;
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
    assert_eq!(h.cached_keys().await, vec!["ARCH-1", "ARCH-9"]);
    assert!(
        h.state().await.is_none(),
        "cancellation is not a failure and must not record a checkpoint or error"
    );
}

#[tokio::test]
async fn cancellation_keeps_prior_checkpoint_and_is_not_reported_as_failure() {
    let h = harness().await;
    h.seed(&[issue("9", "ARCH-9", "not yet seen")]).await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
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
    let state = h.state().await.expect("state");
    assert_eq!(state.watermark, prior.watermark);
    assert_eq!(state.last_completed_at, prior.last_completed_at);
    assert!(state.last_error.is_none(), "{:?}", state.last_error);
    let coverage = h
        .storage
        .index_coverage(h.tenant.clone(), FULL)
        .await
        .expect("coverage");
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
    let h = harness().await;
    h.seed(&[issue("999", "ARCH-999", "beyond the page cap")])
        .await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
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
    assert!(h.cached_keys().await.contains(&"ARCH-999".to_owned()));
    let state = h.state().await.expect("state");
    assert_eq!(
        state.watermark, prior.watermark,
        "unfetched pages must be picked up by the next run"
    );
    assert_eq!(state.last_completed_at, prior.last_completed_at);
    assert!(!state.comments_complete);
    assert!(state.last_error.is_some());
    let coverage = h
        .storage
        .index_coverage(h.tenant.clone(), FULL)
        .await
        .expect("coverage");
    assert!(!coverage.comments_complete);
    assert_eq!(
        coverage.project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::SyncFailed)]
    );
}

#[tokio::test]
async fn truncated_sync_is_reported_as_partial() {
    let h = harness().await;
    let fake = Arc::new(FakeJira::with_pages(one_issue_pages(201)));

    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("fetched pages are still kept");

    assert!(
        report.truncated,
        "a sync cut off at the page cap is partial"
    );

    let complete = Arc::new(FakeJira::with_pages(one_issue_pages(2)));
    let report = h
        .sync(&complete, RECONCILE, &CancellationToken::new())
        .await
        .expect("sync");
    assert!(!report.truncated);
}

#[tokio::test]
async fn truncated_sync_fetches_comments_only_for_issues_it_visited() {
    let h = harness().await;
    // Comment coverage was left partial, which would otherwise backfill every cached issue.
    h.seed(&[issue("999", "ARCH-999", "cached, beyond the page cap")])
        .await;
    let mut prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
    prior.comments_complete = false;
    h.storage
        .upsert_sync_state(h.tenant.clone(), prior.clone())
        .await
        .expect("partial comment coverage");
    let fake = Arc::new(FakeJira::with_pages(one_issue_pages(201)));

    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("sync");

    assert!(report.truncated);
    let requested: HashSet<String> = fake
        .comment_requests
        .lock()
        .expect("lock")
        .iter()
        .map(|(key, _)| key.clone())
        .collect();
    assert!(
        !requested.contains("ARCH-999"),
        "no comments for an issue this run did not reach"
    );
    assert_eq!(
        requested.len(),
        200,
        "comments for every issue it did reach"
    );
    assert!(!h.state().await.expect("state").comments_complete);
}

#[tokio::test]
async fn truncated_sync_never_moves_the_watermark_to_the_clock() {
    let h = harness().await;
    let mut pages = one_issue_pages(201);
    // The mapping falls back to the current time when Jira's `updated` cannot be read.
    pages[0][0].updated_at = Utc::now() + Duration::minutes(1);
    let fake = Arc::new(FakeJira::with_pages(pages));

    let report = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("sync");

    assert!(report.truncated);
    assert_eq!(
        h.state().await.expect("state").watermark,
        Some(ts("2026-02-01T10:00:00Z")),
        "a time at or after the sync started proves nothing about what was reached"
    );
}

#[tokio::test]
async fn truncated_sync_resumes_where_it_stopped_on_the_next_run() {
    let h = harness().await;
    let timeline = hourly_timeline(201);
    let fake = Arc::new(FakeJira {
        timeline: Some(timeline.clone()),
        ..FakeJira::with_pages(Vec::new())
    });

    let first = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("first sync");
    assert!(first.truncated);
    let state = h.state().await.expect("state");
    let committed: Vec<Issue> = h
        .storage
        .list_issues(h.tenant.clone(), None, None, 1000, 0)
        .await
        .expect("cached");
    let newest_committed = committed.iter().map(|i| i.updated_at).max();
    assert_eq!(
        state.watermark, newest_committed,
        "the checkpoint advances only as far as the issues committed"
    );
    assert_eq!(state.last_completed_at, None, "not a completed sync");
    assert!(state.last_error.is_some());

    let second = h
        .sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("second sync");
    assert!(!second.truncated, "the rest fits in one run");
    let expected: Vec<String> = {
        let mut keys: Vec<String> = timeline.iter().map(|i| i.key.as_str().to_owned()).collect();
        keys.sort();
        keys
    };
    assert_eq!(
        h.cached_keys().await,
        expected,
        "the second run reaches the rest"
    );
    let state = h.state().await.expect("state");
    assert!(state.last_error.is_none());
    assert!(state.last_completed_at.is_some());
}

#[tokio::test]
async fn traversal_ending_exactly_at_the_page_cap_is_complete() {
    let h = harness().await;
    h.seed(&[issue("999", "ARCH-999", "deleted on server")])
        .await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
    let fake = Arc::new(FakeJira::with_pages(one_issue_pages(200)));

    let report = h
        .sync(&fake, RECONCILE, &CancellationToken::new())
        .await
        .expect("sync");

    assert_eq!(fake.jqls().len(), 200);
    assert_eq!(report.issues_evicted, 1);
    assert!(!h.cached_keys().await.contains(&"ARCH-999".to_owned()));
    let state = h.state().await.expect("state");
    assert!(state.watermark.expect("watermark") > prior.watermark.expect("prior"));
    assert!(state.last_error.is_none());
    assert!(state.comments_complete);
}

#[tokio::test]
async fn restart_after_failed_initial_sync_runs_a_full_traversal() {
    let h = harness().await;
    h.seed(&[issue("8", "ARCH-8", "stale cache entry")]).await;
    let failing = Arc::new(FakeJira {
        fail_issue_page: Some(0),
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "live")]])
    });
    assert!(
        h.sync(&failing, COMPLETE, &CancellationToken::new())
            .await
            .is_err()
    );
    let failed = h.state().await.expect("state recorded on failure");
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
    assert_eq!(h.cached_keys().await, vec!["ARCH-1"]);
    let state = h.state().await.expect("state");
    assert!(state.watermark.is_some());
    assert!(state.last_error.is_none());
}

// -----------------------------------------------------------------------------
// Comments
// -----------------------------------------------------------------------------

#[tokio::test]
async fn comments_are_backfilled_across_pages() {
    let h = harness().await;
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
            .list_comments(h.tenant.clone(), IssueId::new("1"))
            .await
            .expect("comments")
            .len(),
        5
    );
    let state = h.state().await.expect("state");
    assert!(state.comments_complete);
    assert_eq!(state.indexed_comments, 5);
}

#[tokio::test]
async fn comment_failure_marks_coverage_partial_without_failing_issue_sync() {
    let h = harness().await;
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
    let state = h.state().await.expect("state");
    assert!(!state.comments_complete);
    assert!(state.watermark.is_some());
    let coverage = h
        .storage
        .index_coverage(h.tenant.clone(), FULL)
        .await
        .expect("coverage");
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
    assert!(!h.state().await.expect("state").comments_complete);
}

#[tokio::test]
async fn partial_comment_coverage_is_not_reset_by_an_incremental_run() {
    let h = harness().await;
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
        !h.state().await.expect("state").comments_complete,
        "missing comments are still missing"
    );
    assert_eq!(
        h.storage
            .index_coverage(h.tenant.clone(), FULL)
            .await
            .expect("coverage")
            .project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::CommentsPartial)]
    );
}

#[tokio::test]
async fn incremental_run_backfills_comments_for_every_cached_issue_after_partial_coverage() {
    let h = harness().await;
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
            .list_comments(h.tenant.clone(), IssueId::new("2"))
            .await
            .expect("comments")
            .len(),
        1
    );
    assert!(h.state().await.expect("state").comments_complete);
}

#[tokio::test]
async fn incremental_run_with_complete_coverage_only_refreshes_updated_issues() {
    let h = harness().await;
    h.seed(&[issue("1", "ARCH-1", "a"), issue("2", "ARCH-2", "b")])
        .await;
    h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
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
    assert!(h.state().await.expect("state").comments_complete);
}

#[tokio::test]
async fn interrupted_comment_scan_leaves_cached_comments_untouched() {
    let h = harness().await;
    let target = issue("1", "ARCH-1", "a");
    h.seed(std::slice::from_ref(&target)).await;
    h.storage
        .replace_issue_comments(
            h.tenant.clone(),
            FULL,
            target.id.clone(),
            target.key.clone(),
            target.project_key.clone(),
            vec![comment("c-old", "1", "cached")],
        )
        .await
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
        .list_comments(h.tenant.clone(), target.id.clone())
        .await
        .expect("comments")
        .into_iter()
        .map(|c| c.id.as_str().to_owned())
        .collect();
    assert_eq!(cached, vec!["c-old"]);
}

#[tokio::test]
async fn independent_comment_refresh_replaces_deleted_comments_and_pins_issue_id() {
    let h = harness().await;
    let target = issue("1", "ARCH-1", "a");
    h.seed(std::slice::from_ref(&target)).await;
    h.storage
        .replace_issue_comments(
            h.tenant.clone(),
            FULL,
            target.id.clone(),
            target.key.clone(),
            target.project_key.clone(),
            vec![comment("c-old", "1", "removedremark")],
        )
        .await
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
        .list_comments(h.tenant.clone(), target.id.clone())
        .await
        .expect("comments");
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].id.as_str(), "c-new");
    assert_eq!(cached[0].issue_id, target.id);
    assert!(h.fts_hits("\"removedremark\"").await.is_empty());
    assert_eq!(h.fts_hits("\"freshremark\"").await.len(), 1);
}

#[tokio::test]
async fn skipping_comments_reports_partial_coverage() {
    let h = harness().await;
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
    assert!(!h.state().await.expect("state").comments_complete);
}

#[tokio::test]
async fn metadata_only_policy_never_fetches_comments() {
    let h = harness().await;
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
    assert!(!h.state().await.expect("state").comments_complete);
}

#[tokio::test]
async fn disabled_policy_sync_records_no_checkpoint() {
    let h = harness().await;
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
        h.state().await,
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
    assert_eq!(h.state().await, None);
}

#[tokio::test]
async fn checkpoint_counts_only_the_synced_project() {
    let h = harness().await;
    let mut other = issue("90", "OPS-1", "another project");
    other.project_key = ProjectKey::new("OPS");
    other.project_id = ProjectId::new("p-OPS");
    h.seed(std::slice::from_ref(&other)).await;
    h.storage
        .replace_issue_comments(
            h.tenant.clone(),
            FULL,
            other.id.clone(),
            other.key.clone(),
            other.project_key.clone(),
            vec![comment("c-ops", "90", "elsewhere")],
        )
        .await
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

    let state = h.state().await.expect("state");
    assert_eq!(state.indexed_issues, 2, "ARCH issues only");
    assert_eq!(state.indexed_comments, 1, "ARCH comments only");
}

// -----------------------------------------------------------------------------
// Eviction of projects and issues gone from Jira (#22)
// -----------------------------------------------------------------------------

/// Caches projects P1 to P3 and an issue, sync record, recent and favourite in P3.
async fn seed_three_projects(h: &Harness) -> Issue {
    h.storage
        .upsert_projects(
            h.tenant.clone(),
            FULL,
            (1..=3).map(project).collect::<Vec<_>>(),
        )
        .await
        .expect("projects");
    let mut in_p3 = issue("30", "P3-1", "project three issue");
    in_p3.project_id = ProjectId::new("p-3");
    in_p3.project_key = ProjectKey::new("P3");
    h.seed(std::slice::from_ref(&in_p3)).await;
    h.storage
        .upsert_sync_state(
            h.tenant.clone(),
            SyncState {
                scope: "project:P3".into(),
                watermark: Some(ts("2026-03-10T12:00:00Z")),
                last_completed_at: Some(ts("2026-03-10T12:00:00Z")),
                indexed_issues: 1,
                indexed_comments: 0,
                comments_complete: false,
                last_error: None,
            },
        )
        .await
        .expect("sync record");
    h.storage
        .record_recent_issue(h.tenant.clone(), FULL, in_p3.clone())
        .await
        .expect("recent");
    h.storage
        .toggle_favourite_issue(h.tenant.clone(), in_p3.key.clone())
        .await
        .expect("favourite");
    in_p3
}

#[tokio::test]
async fn complete_project_listing_evicts_projects_no_longer_listed() {
    let h = harness().await;
    let gone = seed_three_projects(&h).await;
    let fake = Arc::new(FakeJira {
        projects: (1..=2).map(project).collect(),
        project_page_size: 1,
        ..FakeJira::with_pages(Vec::new())
    });

    let listed = h.sync_projects(&fake).await.expect("sync projects");

    assert_eq!(listed.len(), 2);
    assert_eq!(h.cached_project_keys().await, vec!["P1", "P2"]);
    assert!(h.cached_keys().await.is_empty(), "P3's issue goes with it");
    assert!(h.fts_hits("\"three\"").await.is_empty());
    assert!(
        h.storage
            .get_sync_state(h.tenant.clone(), "project:P3".to_owned())
            .await
            .expect("state")
            .is_none()
    );
    assert!(
        h.storage
            .list_recent_issues(h.tenant.clone(), 10)
            .await
            .expect("recents")
            .is_empty()
    );
    assert!(
        !h.storage
            .list_favourite_issues(h.tenant.clone())
            .await
            .expect("favourites")
            .contains(&gone.key)
    );
}

/// A refresh of the project list, as Refresh makes, stores what Jira lists, new projects
/// and stars included, but removes nothing, even when the listing is complete: only a full
/// resync or start-up removes projects (#3).
#[tokio::test]
async fn a_project_refresh_stores_the_listing_without_removing_projects() {
    let h = harness().await;
    seed_three_projects(&h).await;
    let mut starred = project(2);
    starred.starred_in_jira = true;
    let fake = Arc::new(FakeJira {
        projects: vec![project(1), starred, project(4)],
        project_page_size: 1,
        ..FakeJira::with_pages(Vec::new())
    });
    let port: Arc<dyn JiraGateway> = fake.clone();

    let listed = h
        .coordinator
        .refresh_projects(&h.tenant, FULL, &port, &CancellationToken::new())
        .await
        .expect("refresh projects");

    assert_eq!(listed.len(), 3);
    assert_eq!(h.cached_project_keys().await, vec!["P1", "P2", "P3", "P4"]);
    let stored = h
        .storage
        .list_projects(h.tenant.clone())
        .await
        .expect("projects");
    assert!(
        stored
            .iter()
            .any(|p| p.key.as_str() == "P2" && p.starred_in_jira)
    );
    assert!(!h.cached_keys().await.is_empty(), "P3's issue stays");
}

#[tokio::test]
async fn failed_or_partial_project_listing_evicts_nothing() {
    let failing = FakeJira {
        projects: (1..=2).map(project).collect(),
        project_page_size: 1,
        fail_project_start: Some(1),
        ..FakeJira::with_pages(Vec::new())
    };
    let unterminated = FakeJira {
        projects: (1..=2).map(project).collect(),
        project_page_size: 1,
        unterminated_project_listing: true,
        ..FakeJira::with_pages(Vec::new())
    };
    let short_of_its_total = FakeJira {
        projects: (1..=2).map(project).collect(),
        project_page_size: 1,
        reported_project_total: Some(3),
        ..FakeJira::with_pages(Vec::new())
    };

    for (case, fake) in [
        ("error on page 2", failing),
        ("no last page", unterminated),
        ("fewer than its total", short_of_its_total),
    ] {
        let h = harness().await;
        seed_three_projects(&h).await;
        let fake = Arc::new(fake);

        let _ = h.sync_projects(&fake).await;

        assert_eq!(
            h.cached_project_keys().await,
            vec!["P1", "P2", "P3"],
            "{case}"
        );
        assert_eq!(h.cached_keys().await, vec!["P3-1"], "{case}");
        assert!(
            h.storage
                .get_sync_state(h.tenant.clone(), "project:P3".to_owned())
                .await
                .expect("state")
                .is_some(),
            "{case}"
        );
    }
}

/// ARCH-1 and ARCH-2 were cached by an earlier scan, last reconciled at `reconciled_at`;
/// ARCH-2 was since deleted on the server, so the delta returns ARCH-1 and a membership
/// scan lists only ARCH-1.
async fn deleted_on_server(h: &Harness, reconciled_at: Option<DateTime<Utc>>) -> Arc<FakeJira> {
    h.seed(&[
        issue("1", "ARCH-1", "kept"),
        issue("2", "ARCH-2", "deleted upstream"),
    ])
    .await;
    let at = ts("2026-03-10T12:00:00Z");
    h.storage
        .upsert_sync_state(
            h.tenant.clone(),
            SyncState {
                scope: "project:ARCH".into(),
                watermark: Some(at),
                last_completed_at: Some(at),
                indexed_issues: 2,
                indexed_comments: 0,
                comments_complete: false,
                last_error: None,
            },
        )
        .await
        .expect("checkpoint");
    if let Some(reconciled_at) = reconciled_at {
        h.seed_reconciled_at(reconciled_at).await;
    }
    Arc::new(FakeJira {
        membership_pages: Some(vec![vec![issue("1", "ARCH-1", "sparse id-only result")]]),
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "edited")]])
    })
}

const INCREMENTAL: SyncOptions = SyncOptions {
    sync_comments: false,
    full_reconcile: false,
};

fn days_ago(days: i64) -> DateTime<Utc> {
    Utc::now() - Duration::days(days)
}

#[tokio::test]
async fn incremental_sync_keeps_a_deleted_issue_until_a_reconcile_is_due() {
    let h = harness().await;
    let reconciled = days_ago(RECONCILE_INTERVAL_DAYS - 1);
    let fake = deleted_on_server(&h, Some(reconciled)).await;

    let report = h
        .sync(&fake, INCREMENTAL, &CancellationToken::new())
        .await
        .expect("sync");

    assert!(fake.membership_scans().is_empty());
    assert_eq!(report.issues_evicted, 0);
    assert_eq!(h.cached_keys().await, vec!["ARCH-1", "ARCH-2"]);
    assert_eq!(h.reconciled_at().await, Some(reconciled));
}

#[tokio::test]
async fn due_reconcile_evicts_an_issue_deleted_on_the_server() {
    // Never reconciled (a checkpoint from before reconcile times were kept), or too long ago.
    for last in [None, Some(days_ago(RECONCILE_INTERVAL_DAYS + 1))] {
        let h = harness().await;
        let fake = deleted_on_server(&h, last).await;
        let before = Utc::now();

        let report = h
            .sync(&fake, INCREMENTAL, &CancellationToken::new())
            .await
            .expect("sync");

        let scans = fake.membership_scans();
        assert_eq!(scans.len(), 1, "last reconcile {last:?}");
        assert!(!scans[0].jql.contains("updated >="), "{}", scans[0].jql);
        assert!(
            scans[0].jql.starts_with("project = \"ARCH\""),
            "{}",
            scans[0].jql
        );
        assert_eq!(report.issues_evicted, 1);
        assert_eq!(h.cached_keys().await, vec!["ARCH-1"]);
        assert!(
            h.fts_hits("\"upstream\"").await.is_empty(),
            "the evicted issue leaves the index"
        );
        let kept = h
            .storage
            .get_issue_by_key(h.tenant.clone(), IssueKey::new("ARCH-1"))
            .await
            .expect("read")
            .expect("present");
        assert_eq!(kept.summary, "edited", "id-only results are never stored");
        assert!(h.reconciled_at().await.expect("reconciled") >= before);
    }
}

#[tokio::test]
async fn failed_reconcile_scan_evicts_nothing_and_keeps_the_reconcile_time() {
    let h = harness().await;
    let stale = days_ago(RECONCILE_INTERVAL_DAYS + 1);
    deleted_on_server(&h, Some(stale)).await;
    let fake = Arc::new(FakeJira {
        membership_pages: Some(vec![
            vec![issue("1", "ARCH-1", "first page")],
            vec![issue("3", "ARCH-3", "second page")],
        ]),
        fail_membership_page: Some(1),
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "edited")]])
    });
    let prior = h.state().await.expect("state");

    let report = h
        .sync(&fake, INCREMENTAL, &CancellationToken::new())
        .await
        .expect("the incremental sync itself completed");

    assert_eq!(fake.membership_scans().len(), 2);
    assert_eq!(report.issues_evicted, 0);
    assert_eq!(h.cached_keys().await, vec!["ARCH-1", "ARCH-2"]);
    assert_eq!(
        h.reconciled_at().await,
        Some(stale),
        "retried on the next sync"
    );
    let state = h.state().await.expect("state");
    assert!(state.watermark > prior.watermark, "the delta was committed");
    assert!(state.last_error.is_none());
}

#[tokio::test]
async fn truncated_reconcile_scan_evicts_nothing() {
    let h = harness().await;
    let stale = days_ago(RECONCILE_INTERVAL_DAYS + 1);
    deleted_on_server(&h, Some(stale)).await;
    let fake = Arc::new(FakeJira {
        membership_pages: Some(one_issue_pages(201)),
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "edited")]])
    });

    let report = h
        .sync(&fake, INCREMENTAL, &CancellationToken::new())
        .await
        .expect("sync");

    assert_eq!(fake.membership_scans().len(), 200);
    assert_eq!(report.issues_evicted, 0);
    assert!(h.cached_keys().await.contains(&"ARCH-2".to_owned()));
    assert_eq!(h.reconciled_at().await, Some(stale));
}

#[tokio::test]
async fn a_complete_full_scan_records_the_reconcile_time() {
    let h = harness().await;
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a")]]));
    let before = Utc::now();

    h.sync(&fake, INCREMENTAL, &CancellationToken::new())
        .await
        .expect("first sync is a full scan");
    assert!(h.reconciled_at().await.expect("reconciled") >= before);

    // So the next incremental sync does not scan the membership again.
    h.sync(&fake, INCREMENTAL, &CancellationToken::new())
        .await
        .expect("incremental sync");
    assert!(fake.membership_scans().is_empty());
}

#[tokio::test]
async fn disabled_policy_never_runs_a_separate_membership_scan() {
    let h = harness().await;
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "a")]]));
    let port: Arc<dyn JiraGateway> = fake.clone();
    for _ in 0..2 {
        h.coordinator
            .sync_project(
                &h.tenant,
                CachePolicy::Disabled,
                &h.project,
                &port,
                INCREMENTAL,
                &CancellationToken::new(),
            )
            .await
            .expect("sync");
    }
    assert!(fake.membership_scans().is_empty());
    assert_eq!(fake.jqls().len(), 2, "one full scan per sync");
    assert_eq!(h.state().await, None);
    assert_eq!(h.reconciled_at().await, None);
}

// -----------------------------------------------------------------------------
// Clock steps and cancelled comment backfills (#75)
// -----------------------------------------------------------------------------

#[tokio::test]
async fn a_clock_stepped_back_ten_minutes_still_queries_the_overlap_window() {
    let h = harness().await;
    // The watermark was recorded before the clock stepped back by ten minutes, so it now
    // lies ahead of the clock.
    h.seed_checkpoint(Utc::now() + Duration::minutes(10)).await;
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue(
        "1", "ARCH-1", "edited",
    )]]));

    h.sync(&fake, COMPLETE, &CancellationToken::new())
        .await
        .expect("sync");

    let jqls = fake.jqls();
    assert_eq!(jqls.len(), 1);
    assert!(
        jqls[0].contains(&format!(" updated >= \"-{WATERMARK_OVERLAP_MINS}m\" ")),
        "the window keeps the overlap rather than collapsing to nothing: {}",
        jqls[0]
    );
}

#[test]
fn the_incremental_window_never_starts_after_now_less_the_overlap() {
    let now = ts("2026-03-10T12:00:00Z");
    let overlap = Duration::minutes(WATERMARK_OVERLAP_MINS);
    assert_eq!(
        incremental_window_start(now + Duration::minutes(10), now),
        now - overlap
    );
    assert_eq!(
        incremental_window_start(now - Duration::hours(1), now),
        now - Duration::hours(1) - overlap
    );
}

/// Runs an incremental sync of ARCH-1 and ARCH-2 that is cancelled while ARCH-1's comments
/// are fetched, and checks the checkpoint is left exactly as it was.
async fn assert_cancelled_backfill_keeps_the_checkpoint(arch1_comments: usize) {
    let h = harness().await;
    h.seed(&[issue("1", "ARCH-1", "a"), issue("2", "ARCH-2", "b")])
        .await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
    let cancel = CancellationToken::new();
    let mut comments = HashMap::new();
    comments.insert(
        "ARCH-1".to_owned(),
        (1..=arch1_comments)
            .map(|n| comment(&format!("c-{n}"), "1", &format!("note {n}")))
            .collect(),
    );
    comments.insert("ARCH-2".to_owned(), vec![comment("c-9", "2", "later")]);
    let fake = Arc::new(FakeJira {
        comments,
        comment_page_size: 1,
        cancel_at_comments_of: Some(("ARCH-1".to_owned(), cancel.clone())),
        ..FakeJira::with_pages(vec![vec![
            issue("1", "ARCH-1", "a edited"),
            issue("2", "ARCH-2", "b edited"),
        ]])
    });

    let result = h.sync(&fake, COMPLETE, &cancel).await;

    assert!(
        matches!(result, Err(JiraError::Cancelled)),
        "a cancelled backfill is reported as cancelled: {result:?}"
    );
    assert_eq!(
        h.state().await,
        Some(prior),
        "the checkpoint is left where it was"
    );
}

#[tokio::test]
async fn a_backfill_cancelled_between_issues_leaves_the_watermark_where_it_was() {
    // ARCH-1's single page completes; the cancellation is seen before ARCH-2.
    assert_cancelled_backfill_keeps_the_checkpoint(1).await;
}

#[tokio::test]
async fn a_backfill_cancelled_within_an_issue_leaves_the_watermark_where_it_was() {
    // ARCH-1 has a second page, so its own fetch stops with `Cancelled`.
    assert_cancelled_backfill_keeps_the_checkpoint(2).await;
}

/// A cancelled sync stops waiting for a request already sent, whichever part of the sync sent
/// it, and leaves the checkpoint as it was (#169).
#[tokio::test]
async fn a_sync_cancelled_while_jira_has_not_answered_stops_at_once() {
    for (kind, options) in [
        (Unanswered::Comments, COMPLETE),
        (Unanswered::MembershipScan, INCREMENTAL),
    ] {
        let h = harness().await;
        let cancel = CancellationToken::new();
        let mut fake = Arc::into_inner(deleted_on_server(&h, None).await).expect("one handle");
        fake.unanswered = Some((kind, cancel.clone()));
        let prior = h.state().await;

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            h.sync(&Arc::new(fake), options, &cancel),
        )
        .await
        .expect("the sync does not wait for an answer");

        assert!(matches!(result, Err(JiraError::Cancelled)), "{result:?}");
        assert_eq!(h.state().await, prior);
    }
}

// -----------------------------------------------------------------------------
// Sync waits for storage without holding a thread (ADR-011)
//
// `#[tokio::test]` runs each test on a runtime with one thread, so a storage call that
// blocked it would stop every other task, the test's included, until the held storage gave
// up waiting. The scripted Jira answers at once, and the sync is driven only by the test's
// polls, so it goes straight from one storage call to the next, and each is held in turn.
// -----------------------------------------------------------------------------

/// How long held storage waits for the test to release it before giving up, so a call that
/// blocks the runtime's only thread fails the test rather than hanging it.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(10);

/// How many read connections a storage has (ADR-011).
const READERS: usize = 4;

/// The kind of storage call a sync makes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Read,
    Write,
}

use Call::{Read, Write};

/// A point that held storage calls wait at until the test opens it.
struct StorageGate {
    open: Mutex<bool>,
    opened: std::sync::Condvar,
    arrived: tokio::sync::watch::Sender<usize>,
    gave_up: std::sync::atomic::AtomicBool,
}

impl StorageGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            opened: std::sync::Condvar::new(),
            arrived: tokio::sync::watch::Sender::new(0),
            gave_up: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Arrives, then waits until the gate opens or the hang guard runs out.
    fn pass(&self) {
        self.arrived.send_modify(|n| *n += 1);
        let open = self.open.lock().expect("gate");
        let (_open, waited) = self
            .opened
            .wait_timeout_while(open, HANG_GUARD, |open| !*open)
            .expect("gate");
        if waited.timed_out() {
            self.gave_up
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn open(&self) {
        *self.open.lock().expect("gate") = true;
        self.opened.notify_all();
    }
}

/// Storage work held at a gate, through the storage's public async entry points.
struct HeldStorage {
    kind: Call,
    gate: Arc<StorageGate>,
    held: Vec<tokio::task::JoinHandle<Result<(), JiraError>>>,
}

impl HeldStorage {
    async fn hold(storage: &SqliteStorage, kind: Call) -> Self {
        match kind {
            Read => Self::readers(storage).await,
            Write => Self::writer(storage).await,
        }
    }

    /// Holds every read connection of `storage`.
    async fn readers(storage: &SqliteStorage) -> Self {
        Self::readers_but_one(storage).await.all_held().await
    }

    /// Starts holding every read connection of `storage`, and returns once all but one are
    /// held. The last waits in line for a reader, so it takes the next one given back, ahead
    /// of any read that asks later.
    async fn readers_but_one(storage: &SqliteStorage) -> Self {
        let gate = StorageGate::new();
        let held = (0..READERS)
            .map(|_| {
                let storage = storage.clone();
                let gate = Arc::clone(&gate);
                tokio::spawn(async move {
                    storage
                        .read(move |_| {
                            gate.pass();
                            Ok(())
                        })
                        .await
                })
            })
            .collect();
        let held = Self {
            kind: Read,
            gate,
            held,
        };
        held.arrived(READERS - 1).await;
        held
    }

    /// Waits until all the work `self` started is held.
    async fn all_held(self) -> Self {
        self.arrived(self.held.len()).await;
        self
    }

    /// Holds the writer of `storage`.
    async fn writer(storage: &SqliteStorage) -> Self {
        let gate = StorageGate::new();
        let held = tokio::spawn({
            let storage = storage.clone();
            let gate = Arc::clone(&gate);
            async move {
                storage
                    .write(move |_| {
                        gate.pass();
                        Ok(())
                    })
                    .await
            }
        });
        let held = Self {
            kind: Write,
            gate,
            held: vec![held],
        };
        held.arrived(1).await;
        held
    }

    /// Waits until `count` of the pieces of work have reached the gate.
    async fn arrived(&self, count: usize) {
        let mut arrived = self.gate.arrived.subscribe();
        tokio::time::timeout(HANG_GUARD, arrived.wait_for(|n| *n >= count))
            .await
            .expect("the storage is held")
            .expect("gate");
    }

    /// Opens the gate and waits for the held work to end. Fails if it gave up waiting, which
    /// means something held the runtime's only thread until then.
    async fn release(self) {
        self.gate.open();
        for held in self.held {
            held.await.expect("held task").expect("held storage call");
        }
        assert!(
            !self.gate.gave_up.load(std::sync::atomic::Ordering::SeqCst),
            "a storage call held the runtime's only thread until the held storage gave up"
        );
    }
}

/// Polls `future` once.
async fn poll_once<F: std::future::Future + Unpin>(future: &mut F) -> std::task::Poll<F::Output> {
    std::future::poll_fn(|cx| std::task::Poll::Ready(std::pin::Pin::new(&mut *future).poll(cx)))
        .await
}

/// Asserts that another task runs to its end within the hang guard.
async fn assert_other_tasks_run() {
    let other = tokio::time::timeout(HANG_GUARD, tokio::spawn(async { 8 }))
        .await
        .expect("another task runs while the call waits for storage");
    assert_eq!(other.expect("other task"), 8);
}

/// Waits until every write queued so far has run, as writes run in the order queued.
async fn queued_writes_done(storage: &SqliteStorage) {
    tokio::time::timeout(HANG_GUARD, storage.write(|_| Ok(())))
        .await
        .expect("the queued writes run")
        .expect("barrier write");
}

/// Asserts that `call` waits for the storage `held` holds without holding the runtime's only
/// thread, then holds what its `next` storage call needs before letting it go on, so that
/// it waits in turn. A write has run once a write queued after it is held, or a later write
/// has run. A read is let run only once all but one reader is held again, and the writer
/// too if a write comes next, so the call cannot reach its next storage call unheld.
async fn hand_on<F: std::future::Future + Unpin>(
    storage: &SqliteStorage,
    call: &mut F,
    held: HeldStorage,
    next: Call,
) -> HeldStorage {
    assert!(
        poll_once(call).await.is_pending(),
        "the call waits for the held storage ({:?})",
        held.kind
    );
    assert_other_tasks_run().await;
    let kind = held.kind;
    held.release().await;
    match (kind, next) {
        (Write, Write) => HeldStorage::writer(storage).await,
        (Write, Read) => {
            queued_writes_done(storage).await;
            HeldStorage::readers(storage).await
        }
        (Read, _) => {
            let writer = match next {
                Write => Some(HeldStorage::writer(storage).await),
                Read => None,
            };
            let readers = HeldStorage::readers_but_one(storage).await;
            assert!(
                poll_once(call).await.is_pending(),
                "the call's read runs off the runtime's thread"
            );
            let readers = readers.all_held().await;
            match writer {
                Some(writer) => {
                    readers.release().await;
                    writer
                }
                None => readers,
            }
        }
    }
}

/// Holds the storage calls `call` makes, in the order `calls` lists them, asserting at each
/// that it waits without holding the runtime's only thread, and returns what it holds for the
/// last of them, which `call` is then waiting for.
async fn held_through<F: std::future::Future + Unpin>(
    storage: &SqliteStorage,
    call: &mut F,
    calls: &[Call],
) -> HeldStorage {
    let (first, rest) = calls.split_first().expect("at least one storage call");
    let mut held = HeldStorage::hold(storage, *first).await;
    for next in rest {
        held = hand_on(storage, call, held, *next).await;
    }
    assert!(
        poll_once(call).await.is_pending(),
        "the call waits for the held storage ({:?})",
        held.kind
    );
    held
}

/// Holds each of `calls` in turn, in the order `call` makes them, asserting at each that it
/// waits without holding the runtime's only thread, then lets `call` finish.
async fn steps_through_held_storage<F: std::future::Future + Unpin>(
    storage: &SqliteStorage,
    mut call: F,
    calls: &[Call],
) -> F::Output {
    let held = held_through(storage, &mut call, calls).await;
    assert_other_tasks_run().await;
    held.release().await;
    tokio::time::timeout(HANG_GUARD, call)
        .await
        .expect("the call finishes once the storage is released")
}

/// Holds the storage calls `call` makes up to the last of `calls`, and drops `call` while it
/// waits for that one. Returns once the held storage is released and every write queued so
/// far has run.
async fn dropped_at_held_storage<F: std::future::Future + Unpin>(
    storage: &SqliteStorage,
    mut call: F,
    calls: &[Call],
) {
    let held = held_through(storage, &mut call, calls).await;
    drop(call);
    held.release().await;
    queued_writes_done(storage).await;
}

#[tokio::test]
async fn a_full_sync_waits_for_each_held_storage_call_without_holding_the_thread() {
    let dir = tempfile::tempdir().expect("tempdir");
    let h = file_harness(&dir).await;
    let mut comments = HashMap::new();
    comments.insert("ARCH-1".to_owned(), vec![comment("c-1", "1", "first")]);
    comments.insert("ARCH-2".to_owned(), vec![comment("c-2", "2", "second")]);
    let fake = Arc::new(FakeJira {
        comments,
        ..FakeJira::with_pages(vec![vec![
            issue("1", "ARCH-1", "one"),
            issue("2", "ARCH-2", "two"),
        ]])
    });
    let cancel = CancellationToken::new();

    let report = steps_through_held_storage(
        &h.storage,
        Box::pin(h.sync(&fake, COMPLETE, &cancel)),
        &[
            Read,  // The previous checkpoint.
            Write, // The page of issues.
            Write, // Reconciling the project's membership.
            Write, // ARCH-1's comments.
            Write, // ARCH-2's comments.
            Read,  // The project's counts.
            Write, // The checkpoint.
            Write, // The reconcile time.
        ],
    )
    .await
    .expect("sync");

    assert_eq!(report.issues_synced, 2);
    assert_eq!(report.comments_synced, 2);
    let state = h.state().await.expect("checkpoint");
    assert!(state.watermark.is_some());
    assert!(state.comments_complete);
    assert_eq!(state.indexed_comments, 2);
    assert!(h.reconciled_at().await.is_some());
}

#[tokio::test]
async fn an_incremental_sync_waits_for_each_held_storage_call_without_holding_the_thread() {
    let dir = tempfile::tempdir().expect("tempdir");
    let h = file_harness(&dir).await;
    // Never reconciled, and comment coverage left partial, so the run scans the membership
    // and backfills the comments of every cached issue.
    let fake = deleted_on_server(&h, None).await;
    let cancel = CancellationToken::new();

    let report = steps_through_held_storage(
        &h.storage,
        Box::pin(h.sync(&fake, COMPLETE, &cancel)),
        &[
            Read,  // The previous checkpoint.
            Write, // The page of issues.
            Read,  // The last reconcile time.
            Write, // Reconciling the project's membership, which evicts ARCH-2.
            Read,  // The cached issues to backfill.
            Write, // ARCH-1's comments.
            Read,  // The project's counts.
            Write, // The checkpoint.
            Write, // The reconcile time.
        ],
    )
    .await
    .expect("sync");

    assert_eq!(report.issues_evicted, 1);
    assert_eq!(h.cached_keys().await, vec!["ARCH-1"]);
    assert!(h.state().await.expect("checkpoint").comments_complete);
    assert!(h.reconciled_at().await.is_some());
}

#[tokio::test]
async fn a_failed_sync_records_its_error_waiting_for_a_held_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let h = file_harness(&dir).await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
    let fake = Arc::new(FakeJira {
        fail_issue_page: Some(0),
        ..FakeJira::with_pages(vec![vec![issue("1", "ARCH-1", "one")]])
    });
    let cancel = CancellationToken::new();

    let result = steps_through_held_storage(
        &h.storage,
        Box::pin(h.sync(&fake, COMPLETE, &cancel)),
        &[
            Read,  // The previous checkpoint.
            Write, // The checkpoint, with the error.
        ],
    )
    .await;

    assert!(
        matches!(result, Err(JiraError::Transient { .. })),
        "{result:?}"
    );
    let state = h.state().await.expect("checkpoint");
    assert_eq!(state.watermark, prior.watermark, "the watermark stays");
    assert!(state.last_error.is_some(), "the error is recorded");
}

#[tokio::test]
async fn syncing_projects_waits_for_each_held_write_without_holding_the_thread() {
    let dir = tempfile::tempdir().expect("tempdir");
    let h = file_harness(&dir).await;
    seed_three_projects(&h).await;
    let fake = Arc::new(FakeJira {
        projects: vec![project(1), project(2)],
        ..FakeJira::with_pages(Vec::new())
    });

    let projects = steps_through_held_storage(
        &h.storage,
        Box::pin(h.sync_projects(&fake)),
        &[
            Write, // The listed projects.
            Write, // Evicting the project no longer listed.
        ],
    )
    .await
    .expect("sync projects");

    assert_eq!(projects.len(), 2);
    assert_eq!(h.cached_project_keys().await, vec!["P1", "P2"]);
}

/// A sync whose caller goes while a page of its traversal waits to be cached leaves the
/// checkpoint where it was. The page already queued is still cached, as every queued write
/// is, and caching it again next time does no harm.
#[tokio::test]
async fn a_sync_dropped_mid_traversal_keeps_its_checkpoint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let h = file_harness(&dir).await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
    let fake = Arc::new(FakeJira::with_pages(vec![
        vec![issue("1", "ARCH-1", "one")],
        vec![issue("2", "ARCH-2", "two")],
        vec![issue("3", "ARCH-3", "three")],
    ]));
    let cancel = CancellationToken::new();

    dropped_at_held_storage(
        &h.storage,
        Box::pin(h.sync(&fake, INCREMENTAL, &cancel)),
        &[
            Read,  // The previous checkpoint.
            Write, // The first page.
            Write, // The second page, where the sync is dropped.
        ],
    )
    .await;

    assert_eq!(
        h.state().await,
        Some(prior),
        "the checkpoint is left where it was"
    );
    assert_eq!(h.cached_keys().await, vec!["ARCH-1", "ARCH-2"]);
    assert_eq!(fake.tokens().len(), 2, "the third page is never fetched");
}

/// A sync whose caller goes once its traversal is cached, but before its checkpoint is
/// written, leaves the checkpoint where it was.
#[tokio::test]
async fn a_sync_dropped_before_its_checkpoint_is_written_keeps_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let h = file_harness(&dir).await;
    let prior = h.seed_checkpoint(ts("2026-03-10T12:00:00Z")).await;
    let fake = Arc::new(FakeJira::with_pages(vec![vec![issue(
        "1", "ARCH-1", "one",
    )]]));
    let cancel = CancellationToken::new();

    dropped_at_held_storage(
        &h.storage,
        Box::pin(h.sync(&fake, INCREMENTAL, &cancel)),
        &[
            Read,  // The previous checkpoint.
            Write, // The page of issues.
            Read,  // The last reconcile time; none is due.
            Read,  // The project's counts, where the sync is dropped.
        ],
    )
    .await;

    assert_eq!(
        h.state().await,
        Some(prior),
        "the checkpoint is left where it was"
    );
    assert_eq!(h.cached_keys().await, vec!["ARCH-1"]);
}
