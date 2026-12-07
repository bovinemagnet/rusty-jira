//! Query handling, routing and coverage tests for `SearchService`.

use super::*;
use async_trait::async_trait;
use chrono::DateTime;
use proptest::prelude::*;
use rusty_jira_adf::AdfDocument;
use std::sync::Mutex;

// -----------------------------------------------------------------------------
// Test doubles and fixtures
// -----------------------------------------------------------------------------

fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("valid timestamp")
        .with_timezone(&Utc)
}

fn issue(id: &str, key: &str, summary: &str, desc: Option<&str>) -> Issue {
    let at = ts("2026-02-01T10:00:00Z");
    let project = key.split('-').next().unwrap_or("ARCH");
    Issue {
        site_id: SiteId::new("site"),
        id: IssueId::new(id),
        key: IssueKey::new(key),
        project_id: ProjectId::new(format!("p-{project}")),
        project_key: ProjectKey::new(project),
        summary: summary.into(),
        description_adf: desc.map(|d| AdfDocument::from_plain_text(d).into_value()),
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
        capabilities: IssueCapabilities::default(),
    }
}

struct Fixture {
    storage: SqliteStorage,
    service: SearchService,
    tenant: TenantKey,
}

/// The fixture indexes full content, so it searches under `FullSelectedProjects`.
fn full_content() -> CacheConfig {
    CacheConfig {
        policy: CachePolicy::FullSelectedProjects,
        ..CacheConfig::default()
    }
}

fn fixture(issues: &[Issue]) -> Fixture {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let site = AccountSite {
        account_id: AccountId::new("acc"),
        site_id: SiteId::new("site"),
        display_name: "Example".into(),
        base_url: "https://example.atlassian.net".into(),
        cloud_id: None,
        auth_mode: AuthMode::Demo,
        cache_config: full_content(),
        created_at: ts("2026-01-01T00:00:00Z"),
    };
    storage.upsert_account_site(&site).expect("site");
    let tenant = site.tenant_key();
    storage
        .upsert_issues(&tenant, CachePolicy::FullSelectedProjects, issues)
        .expect("upsert");
    Fixture {
        service: SearchService::new(storage.clone()),
        storage,
        tenant,
    }
}

fn mark_synced(fx: &Fixture, at: DateTime<Utc>) {
    fx.storage
        .upsert_sync_state(
            &fx.tenant,
            &SyncState {
                scope: "project:ARCH".into(),
                watermark: Some(at),
                last_completed_at: Some(at),
                indexed_issues: 0,
                indexed_comments: 0,
                comments_complete: true,
                last_error: None,
            },
        )
        .expect("sync state");
}

fn search(fx: &Fixture, query: &str, filter: &SearchFilter) -> SearchResponse {
    fx.service
        .local_content_search(&fx.tenant, query, filter, &full_content())
        .expect("search")
}

fn keys(resp: &SearchResponse) -> Vec<&str> {
    resp.hits.iter().map(|h| h.issue_key.as_str()).collect()
}

/// Gateway double: records calls and serves a single configurable issue lookup.
struct RecordingGateway {
    remote_issue: Result<Issue, JiraError>,
    issue_calls: Mutex<Vec<String>>,
    searches: Mutex<Vec<IssueQuery>>,
}

impl RecordingGateway {
    fn new(remote_issue: Result<Issue, JiraError>) -> Arc<Self> {
        Arc::new(Self {
            remote_issue,
            issue_calls: Mutex::new(Vec::new()),
            searches: Mutex::new(Vec::new()),
        })
    }

    fn issue_calls(&self) -> Vec<String> {
        self.issue_calls.lock().expect("lock").clone()
    }
}

fn unused<T>() -> Result<T, JiraError> {
    Err(JiraError::Internal("not used by search tests".into()))
}

#[async_trait]
impl JiraGateway for RecordingGateway {
    async fn myself(&self) -> Result<UserIdentity, JiraError> {
        unused()
    }
    async fn projects(&self, _page: PageRequest) -> Result<ProjectPage, JiraError> {
        unused()
    }
    async fn versions(&self, _key: &ProjectKey) -> Result<Vec<ProjectVersion>, JiraError> {
        unused()
    }
    async fn search(&self, query: IssueQuery) -> Result<IssuePage, JiraError> {
        self.searches.lock().expect("lock").push(query);
        Ok(IssuePage {
            issues: vec![issue("77", "LIVE-1", "Live result", None)],
            next_page_token: Some("next-token".into()),
            is_last: false,
            total_approx: None,
            source: DataSource::LiveServer,
        })
    }
    async fn issue(&self, id_or_key: &str) -> Result<Issue, JiraError> {
        self.issue_calls
            .lock()
            .expect("lock")
            .push(id_or_key.to_owned());
        self.remote_issue.clone()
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
    async fn comments(&self, _id: &str, _page: PageRequest) -> Result<CommentPage, JiraError> {
        unused()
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
}

fn as_port(gw: &Arc<RecordingGateway>) -> Arc<dyn JiraGateway> {
    gw.clone()
}

// -----------------------------------------------------------------------------
// FTS query sanitisation
// -----------------------------------------------------------------------------

#[test]
fn fts_sanitiser_rejects_empty_and_punctuation_only_input() {
    for raw in ["", "   ", "\t\n", "\"", "()", "* ^ :", "\" \" \""] {
        assert_eq!(sanitize_fts_query(raw), None, "{raw:?}");
    }
}

#[test]
fn fts_sanitiser_neutralises_operators_and_unbalanced_syntax() {
    assert_eq!(
        sanitize_fts_query("foo OR bar"),
        Some("\"foo\"* AND \"OR\"* AND \"bar\"*".to_owned())
    );
    assert_eq!(
        sanitize_fts_query("NOT NEAR(x"),
        Some("\"NOT\"* AND \"NEARx\"*".to_owned())
    );
    assert_eq!(
        sanitize_fts_query("\"unterminated phrase"),
        Some("\"unterminated\"* AND \"phrase\"*".to_owned())
    );
    assert_eq!(
        sanitize_fts_query("-excluded ^start col:val*"),
        Some("\"-excluded\"* AND \"start\"* AND \"colval\"*".to_owned())
    );
}

#[test]
fn fts_sanitiser_skips_prefix_wildcard_for_single_chars_and_dotted_tokens() {
    assert_eq!(sanitize_fts_query("a"), Some("\"a\"".to_owned()));
    assert_eq!(
        sanitize_fts_query("spring.graphql x"),
        Some("\"spring.graphql\" AND \"x\"".to_owned())
    );
    assert_eq!(
        sanitize_fts_query("snake_case_name"),
        Some("\"snake_case_name\"*".to_owned())
    );
}

#[test]
fn unicode_edge_tokens_produce_executable_fts_queries() {
    let fx = fixture(&[issue(
        "1",
        "ARCH-1",
        "Relay ⓐ ͅ ः Ⅻ ² 東京",
        Some("İstanbul ß ǅ"),
    )]);
    // Characters Rust treats as alphanumeric but the unicode61 tokenizer may not.
    for raw in [
        "Ⓐ",
        "ⓐ",
        "\u{345}",
        "\u{903}",
        "Ⅻ",
        "²",
        "ǅ",
        "İ",
        "\u{301}",
        "a\u{301}",
        "relay Ⓐ",
        "Ⓐ relay",
        "\u{345} relay \u{903}",
        "東京",
        "ß",
    ] {
        if let Some(expr) = sanitize_fts_query(raw) {
            let result = fx
                .storage
                .search_fts(&fx.tenant, &expr, &SearchFilter::default(), 10);
            assert!(result.is_ok(), "{raw:?} -> {expr:?}: {:?}", result.err());
        }
        let resp = fx.service.local_content_search(
            &fx.tenant,
            raw,
            &SearchFilter::default(),
            &CacheConfig::default(),
        );
        assert!(resp.is_ok(), "{raw:?}: {:?}", resp.err());
    }
}

proptest! {
    #[test]
    fn sanitised_queries_always_execute_against_a_populated_index(raw in "\\PC{0,40}") {
        let fx = fixture(&[issue("1", "ARCH-1", "Résumé naïve café ARCH-1", Some("Unicode ü ß 東京 データ"))]);
        if let Some(expr) = sanitize_fts_query(&raw) {
            let result = fx.storage.search_fts(&fx.tenant, &expr, &SearchFilter::default(), 10);
            prop_assert!(result.is_ok(), "expr {:?} failed: {:?}", expr, result.err());
        }
        let resp = fx.service.local_content_search(
            &fx.tenant,
            &raw,
            &SearchFilter::default(),
            &CacheConfig::default(),
        );
        prop_assert!(resp.is_ok(), "query {:?} failed: {:?}", raw, resp.err());
    }

    #[test]
    fn jql_text_clause_escaping_round_trips(raw in "\\PC{0,40}") {
        let escaped = escape_jql_string(&raw);
        // Undo the escaping and compare with the newline-flattened input.
        let mut unescaped = String::new();
        let mut chars = escaped.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                let next = chars.next();
                prop_assert!(matches!(next, Some('\\') | Some('"')), "dangling escape in {:?}", escaped);
                unescaped.extend(next);
            } else {
                prop_assert!(c != '"', "unescaped quote in {:?}", escaped);
                unescaped.push(c);
            }
        }
        prop_assert_eq!(unescaped, raw.replace(['\r', '\n'], " "));
    }
}

// -----------------------------------------------------------------------------
// JQL builder
// -----------------------------------------------------------------------------

#[test]
fn empty_jql_builder_orders_by_recency_with_stable_tiebreak() {
    assert_eq!(JqlBuilder::new().build(), "ORDER BY updated DESC, key ASC");
    assert_eq!(
        JqlBuilder::new()
            .order_by(SortField::Priority, SortDirection::Asc)
            .build(),
        "ORDER BY priority ASC, key ASC"
    );
}

#[test]
fn jql_builder_quotes_every_user_value_and_skips_blank_text() {
    let jql = JqlBuilder::new()
        .project(&ProjectKey::new("AR\"CH"))
        .status("In \"Review\"")
        .issue_type("Bug\\Defect")
        .assignee_account_id(&UserAccountId::new("557058:abc"))
        .text_contains("   ")
        .build();
    assert_eq!(
        jql,
        "project = \"AR\\\"CH\" AND status = \"In \\\"Review\\\"\" AND issuetype = \"Bug\\\\Defect\" \
         AND assignee = \"557058:abc\" ORDER BY updated DESC, key ASC"
    );
}

#[test]
fn jql_builder_flattens_newlines_in_text_search() {
    let jql = JqlBuilder::new().text_contains(" line1\nline2 ").build();
    assert!(jql.starts_with("text ~ \"line1 line2\""), "{jql}");
}

#[test]
fn jql_builder_expresses_updated_since_as_relative_minutes() {
    // Absolute JQL dates are read in the searching user's configured time zone, so the
    // window is sent relative to now. 3h37m since the watermark plus a 5-minute overlap.
    let now = ts("2026-02-03T12:00:00Z");
    let jql = JqlBuilder::new()
        .updated_since(ts("2026-02-03T08:18:00Z"), now)
        .assigned_to_current_user()
        .order_by(SortField::Updated, SortDirection::Desc)
        .build();
    assert_eq!(
        jql,
        "updated >= \"-222m\" AND assignee = currentUser() AND resolution IS EMPTY \
         ORDER BY updated DESC, key ASC"
    );
}

#[test]
fn jql_builder_rounds_partial_minutes_up_to_widen_the_window() {
    let now = ts("2026-02-03T12:00:00Z");
    let jql = JqlBuilder::new()
        .updated_since(ts("2026-02-03T11:49:29Z"), now)
        .build();
    assert!(jql.starts_with("updated >= \"-11m\" "), "{jql}");
}

#[test]
fn jql_builder_clamps_a_future_since_to_now() {
    let now = ts("2026-02-03T12:00:00Z");
    let jql = JqlBuilder::new()
        .updated_since(ts("2026-02-03T12:02:00Z"), now)
        .build();
    assert!(jql.starts_with("updated >= \"-0m\" "), "{jql}");
}

#[test]
fn jql_builder_sorting_by_key_does_not_repeat_the_key_tiebreak() {
    assert_eq!(
        JqlBuilder::new()
            .order_by(SortField::Key, SortDirection::Desc)
            .build(),
        "ORDER BY key DESC"
    );
}

// -----------------------------------------------------------------------------
// Local content search
// -----------------------------------------------------------------------------

#[test]
fn blank_query_returns_no_hits_but_still_reports_coverage() {
    let fx = fixture(&[issue("1", "ARCH-1", "Anything", None)]);
    let resp = search(&fx, "   ", &SearchFilter::default());
    assert!(resp.hits.is_empty());
    assert_eq!(resp.total_matched, 0);
    assert_eq!(resp.query, "");
    assert_eq!(resp.source, DataSource::LocalCache);
    assert_eq!(resp.coverage.indexed_issues, 1);
}

#[test]
fn disabled_policy_never_returns_cached_hits() {
    let fx = fixture(&[issue("1", "ARCH-1", "Searchable", None)]);
    let cfg = CacheConfig {
        policy: CachePolicy::Disabled,
        ..CacheConfig::default()
    };
    let resp = fx
        .service
        .local_content_search(&fx.tenant, "Searchable", &SearchFilter::default(), &cfg)
        .expect("search");
    assert!(resp.hits.is_empty());
    assert_eq!(resp.coverage.policy, CachePolicy::Disabled);
}

#[test]
fn metadata_only_policy_never_returns_description_or_comment_hits() {
    // Content indexed under a fuller policy must not be served once the policy is
    // MetadataOnly, even before any purge has run.
    let fx = fixture(&[issue(
        "1",
        "ARCH-1",
        "Visible headline",
        Some("confidential rollout"),
    )]);
    let i = issue("1", "ARCH-1", "", None);
    fx.storage
        .replace_issue_comments(
            &fx.tenant,
            CachePolicy::FullSelectedProjects,
            &i.id,
            &i.key,
            &i.project_key,
            &[Comment {
                id: CommentId::new("c-1"),
                issue_id: i.id.clone(),
                author: UserRef {
                    account_id: UserAccountId::new("u-1"),
                    display_name: "Alice".into(),
                    email_address: None,
                    avatar_url: None,
                },
                body_adf: AdfDocument::from_plain_text("private remark").into_value(),
                created_at: ts("2026-02-02T00:00:00Z"),
                updated_at: ts("2026-02-02T00:00:00Z"),
                fetched_at: ts("2026-02-02T00:00:00Z"),
            }],
        )
        .expect("comments");
    let cfg = CacheConfig {
        policy: CachePolicy::MetadataOnly,
        ..CacheConfig::default()
    };
    let run = |query: &str, literal: bool| {
        let filter = SearchFilter {
            literal_substring: literal,
            ..SearchFilter::default()
        };
        fx.service
            .local_content_search(&fx.tenant, query, &filter, &cfg)
            .expect("search")
    };

    for literal in [false, true] {
        for query in ["confidential", "private"] {
            let resp = run(query, literal);
            assert!(
                resp.hits.is_empty(),
                "{query} (literal: {literal}) must not match withheld content"
            );
            assert_eq!(resp.total_matched, 0);
        }
        let summary = run("headline", literal);
        assert_eq!(keys(&summary), vec!["ARCH-1"]);
        assert!(
            summary.hits[0]
                .excerpts
                .iter()
                .all(|e| matches!(e.field, SearchFieldKind::Key | SearchFieldKind::Summary))
        );
    }
}

#[test]
fn freshness_is_stale_until_a_sync_completes_within_max_age() {
    let fx = fixture(&[issue("1", "ARCH-1", "Freshness", None)]);
    assert!(search(&fx, "Freshness", &SearchFilter::default()).stale);

    mark_synced(&fx, Utc::now() - Duration::minutes(5));
    let fresh = search(&fx, "Freshness", &SearchFilter::default());
    assert!(!fresh.stale);
    assert!(fresh.coverage.last_sync_at.is_some());
    assert_eq!(
        fresh.coverage.project_states,
        vec![(ProjectKey::new("ARCH"), ProjectIndexState::Complete)]
    );

    let max_age = i64::from(CacheConfig::default().max_age_hours);
    mark_synced(&fx, Utc::now() - Duration::hours(max_age + 1));
    assert!(search(&fx, "Freshness", &SearchFilter::default()).stale);
}

#[test]
fn freshness_follows_the_searched_project_or_the_stalest_one() {
    let fx = fixture(&[
        issue("1", "ARCH-1", "Freshness", None),
        issue("2", "OPS-1", "Freshness", None),
    ]);
    let max_age = i64::from(CacheConfig::default().max_age_hours);
    let synced_at = |scope: &str, at: DateTime<Utc>| {
        fx.storage
            .upsert_sync_state(
                &fx.tenant,
                &SyncState {
                    scope: scope.into(),
                    watermark: Some(at),
                    last_completed_at: Some(at),
                    indexed_issues: 0,
                    indexed_comments: 0,
                    comments_complete: true,
                    last_error: None,
                },
            )
            .expect("sync state");
    };
    synced_at("project:ARCH", Utc::now() - Duration::minutes(5));
    synced_at("project:OPS", Utc::now() - Duration::hours(max_age + 1));
    let in_project = |key: &str| SearchFilter {
        project_key: Some(ProjectKey::new(key)),
        ..SearchFilter::default()
    };

    assert!(search(&fx, "Freshness", &SearchFilter::default()).stale);
    assert!(!search(&fx, "Freshness", &in_project("ARCH")).stale);
    assert!(search(&fx, "Freshness", &in_project("OPS")).stale);
    assert!(
        search(&fx, "Freshness", &in_project("WEB")).stale,
        "a project never synced is stale"
    );
}

#[test]
fn hits_group_excerpts_per_issue_with_comment_provenance() {
    let fx = fixture(&[issue(
        "1",
        "ARCH-1",
        "Deadlock in relay",
        Some("relay deadlock details"),
    )]);
    let i = issue("1", "ARCH-1", "", None);
    fx.storage
        .replace_issue_comments(
            &fx.tenant,
            CachePolicy::FullSelectedProjects,
            &i.id,
            &i.key,
            &i.project_key,
            &[Comment {
                id: CommentId::new("c-5"),
                issue_id: i.id.clone(),
                author: UserRef {
                    account_id: UserAccountId::new("u-1"),
                    display_name: "Alice".into(),
                    email_address: None,
                    avatar_url: None,
                },
                body_adf: AdfDocument::from_plain_text("deadlock reproduced").into_value(),
                created_at: ts("2026-02-02T00:00:00Z"),
                updated_at: ts("2026-02-02T00:00:00Z"),
                fetched_at: ts("2026-02-02T00:00:00Z"),
            }],
        )
        .expect("comments");

    let resp = search(&fx, "deadlock", &SearchFilter::default());
    assert_eq!(resp.total_matched, 1);
    let hit = &resp.hits[0];
    assert_eq!(hit.excerpts.len(), 3);
    assert!(hit.excerpts.windows(2).all(|w| w[0].score >= w[1].score));
    assert_eq!(hit.excerpts[0].field, SearchFieldKind::Summary);
    assert!((hit.best_score - hit.excerpts[0].score).abs() < f64::EPSILON);
    let from_comment = hit
        .excerpts
        .iter()
        .find(|e| e.field == SearchFieldKind::Comment)
        .expect("comment excerpt");
    assert_eq!(from_comment.source_id, "c-5");
    assert_eq!(from_comment.author.as_deref(), Some("Alice"));
}

#[test]
fn pagination_applies_offset_and_limit_after_grouping() {
    let issues: Vec<Issue> = (1..=5)
        .map(|n| {
            issue(
                &n.to_string(),
                &format!("ARCH-{n}"),
                &format!("paged topic {n}"),
                None,
            )
        })
        .collect();
    let fx = fixture(&issues);
    let first = search(
        &fx,
        "paged",
        &SearchFilter {
            limit: 2,
            ..SearchFilter::default()
        },
    );
    let second = search(
        &fx,
        "paged",
        &SearchFilter {
            limit: 2,
            offset: 2,
            ..SearchFilter::default()
        },
    );
    let beyond = search(
        &fx,
        "paged",
        &SearchFilter {
            limit: 2,
            offset: 10,
            ..SearchFilter::default()
        },
    );
    assert_eq!(first.total_matched, 5);
    assert_eq!(first.hits.len(), 2);
    assert_eq!(second.hits.len(), 2);
    assert!(beyond.hits.is_empty());
    assert_eq!(beyond.total_matched, 5);
    let mut seen: Vec<&str> = keys(&first);
    seen.extend(keys(&second));
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 4, "pages must not overlap");
}

#[test]
fn partial_dotted_identifier_falls_back_to_literal_search() {
    let fx = fixture(&[issue(
        "1",
        "ARCH-1",
        "Crash",
        Some("Thrown from com.example.Service during start"),
    )]);
    // The FTS token is `com.example.Service`, so a partial dotted name needs the literal path.
    let resp = search(&fx, "example.Service", &SearchFilter::default());
    assert_eq!(keys(&resp), vec!["ARCH-1"]);
    assert!(
        resp.hits[0].excerpts[0]
            .snippet
            .contains("com.example.Service")
    );
}

#[test]
fn literal_substring_mode_matches_inside_words() {
    let fx = fixture(&[issue("1", "ARCH-1", "Misconfigured ingress", None)]);
    assert!(
        search(&fx, "config", &SearchFilter::default())
            .hits
            .is_empty()
    );
    let resp = search(
        &fx,
        "CONFIG",
        &SearchFilter {
            literal_substring: true,
            ..SearchFilter::default()
        },
    );
    assert_eq!(keys(&resp), vec!["ARCH-1"]);
}

#[test]
fn punctuation_only_query_uses_literal_search_without_error() {
    let fx = fixture(&[issue("1", "ARCH-1", "Rate is 100% (approx)", None)]);
    let resp = search(&fx, "%", &SearchFilter::default());
    assert_eq!(keys(&resp), vec!["ARCH-1"]);
    let none = search(&fx, "\"*(", &SearchFilter::default());
    assert!(none.hits.is_empty());
}

#[test]
fn search_is_scoped_to_the_requesting_tenant() {
    let fx = fixture(&[issue("1", "ARCH-1", "Tenant scoped", None)]);
    let other = TenantKey::new("acc", "other-site");
    let resp = fx
        .service
        .local_content_search(
            &other,
            "Tenant",
            &SearchFilter::default(),
            &CacheConfig::default(),
        )
        .expect("search");
    assert!(resp.hits.is_empty());
    assert_eq!(resp.coverage.indexed_issues, 0);
}

// -----------------------------------------------------------------------------
// Quick lookup routing and live JQL
// -----------------------------------------------------------------------------

#[tokio::test]
async fn blank_quick_lookup_lists_cached_issues_without_remote_call() {
    let fx = fixture(&[issue("1", "ARCH-1", "Cached", None)]);
    let gw = RecordingGateway::new(Ok(issue("9", "ARCH-9", "Remote", None)));
    let port = as_port(&gw);
    let (found, source) = fx
        .service
        .quick_lookup(&fx.tenant, "  ", Some(&port), 10)
        .await
        .expect("lookup");
    assert_eq!(source, DataSource::LocalCache);
    assert_eq!(found.len(), 1);
    assert!(gw.issue_calls().is_empty());
}

#[tokio::test]
async fn exact_cached_key_is_served_locally() {
    let fx = fixture(&[issue("1", "ARCH-1", "Cached", None)]);
    let gw = RecordingGateway::new(Ok(issue("9", "ARCH-1", "Remote copy", None)));
    let port = as_port(&gw);
    let (found, source) = fx
        .service
        .quick_lookup(&fx.tenant, "arch-1", Some(&port), 10)
        .await
        .expect("lookup");
    assert_eq!(source, DataSource::LocalCache);
    assert_eq!(found[0].summary, "Cached");
    assert!(gw.issue_calls().is_empty());
}

#[tokio::test]
async fn uncached_valid_key_falls_back_to_authoritative_server_lookup() {
    let fx = fixture(&[issue("1", "ARCH-12", "Prefix neighbour", None)]);
    let gw = RecordingGateway::new(Ok(issue("9", "ARCH-1", "Remote only", None)));
    let port = as_port(&gw);
    let (found, source) = fx
        .service
        .quick_lookup(&fx.tenant, " ARCH-1 ", Some(&port), 10)
        .await
        .expect("lookup");
    assert_eq!(source, DataSource::LiveServer);
    assert_eq!(gw.issue_calls(), vec!["ARCH-1"]);
    assert_eq!(found[0].key.as_str(), "ARCH-1");
    assert_eq!(found[0].summary, "Remote only");
    assert!(found.iter().any(|i| i.key.as_str() == "ARCH-12"));
}

#[tokio::test]
async fn failed_server_lookup_degrades_to_cached_results() {
    let fx = fixture(&[issue("1", "ARCH-12", "Prefix neighbour", None)]);
    let gw = RecordingGateway::new(Err(JiraError::NotFound("ARCH-1".into())));
    let port = as_port(&gw);
    let (found, source) = fx
        .service
        .quick_lookup(&fx.tenant, "ARCH-1", Some(&port), 10)
        .await
        .expect("lookup must not fail");
    assert_eq!(source, DataSource::LocalCache);
    assert_eq!(gw.issue_calls().len(), 1);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].key.as_str(), "ARCH-12");
}

#[tokio::test]
async fn rejected_credentials_on_server_lookup_are_surfaced_not_masked_by_the_cache() {
    for rejection in [
        JiraError::Unauthorized("token revoked".into()),
        JiraError::Forbidden("no browse permission".into()),
    ] {
        let fx = fixture(&[issue("1", "ARCH-12", "Prefix neighbour", None)]);
        let gw = RecordingGateway::new(Err(rejection.clone()));
        let port = as_port(&gw);
        let result = fx
            .service
            .quick_lookup(&fx.tenant, "ARCH-1", Some(&port), 10)
            .await;
        match (result, &rejection) {
            (Err(JiraError::Unauthorized(_)), JiraError::Unauthorized(_))
            | (Err(JiraError::Forbidden(_)), JiraError::Forbidden(_)) => {}
            (other, _) => panic!("expected {rejection:?}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn free_text_and_offline_lookups_never_call_the_server() {
    let fx = fixture(&[issue("1", "ARCH-1", "Relay design", None)]);
    let gw = RecordingGateway::new(Ok(issue("9", "ARCH-9", "Remote", None)));
    let port = as_port(&gw);
    for query in ["relay", "ARCH", "ARCH-", "project = ARCH", "%_%"] {
        let (_, source) = fx
            .service
            .quick_lookup(&fx.tenant, query, Some(&port), 10)
            .await
            .expect("lookup");
        assert_eq!(source, DataSource::LocalCache, "{query}");
    }
    assert!(gw.issue_calls().is_empty());

    let (found, source) = fx
        .service
        .quick_lookup(&fx.tenant, "ARCH-404", None, 10)
        .await
        .expect("offline lookup");
    assert_eq!(source, DataSource::LocalCache);
    assert!(found.is_empty());
}

#[tokio::test]
async fn live_jql_search_forwards_query_token_and_page_size() {
    let fx = fixture(&[]);
    let gw = RecordingGateway::new(unused());
    let port = as_port(&gw);
    let page = fx
        .service
        .live_jql_search(&port, "project = \"ARCH\"", Some("tok-2".into()), 25)
        .await
        .expect("live search");
    assert_eq!(page.source, DataSource::LiveServer);
    let sent = gw.searches.lock().expect("lock").clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].jql, "project = \"ARCH\"");
    assert_eq!(sent[0].next_page_token.as_deref(), Some("tok-2"));
    assert_eq!(sent[0].max_results, 25);
}
