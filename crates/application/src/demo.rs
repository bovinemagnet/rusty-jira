//! In-memory realistic Jira Cloud demo gateway so users can launch Rusty Jira
//! immediately and exercise every P0/P1 workflow before configuring live credentials.

use async_trait::async_trait;
use chrono::{Duration, Utc};
use rusty_jira_adf::AdfDocument;
use rusty_jira_domain::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::RwLock;

struct DemoState {
    me: UserIdentity,
    users: Vec<UserRef>,
    projects: Vec<Project>,
    issues: Vec<Issue>,
    comments: BTreeMap<String, Vec<Comment>>,
    history: BTreeMap<String, Vec<HistoryEntry>>,
    next_comment_seq: u64,
    next_issue_seq: u64,
}

pub struct DemoJiraGateway {
    state: RwLock<DemoState>,
}

impl DemoJiraGateway {
    pub fn seeded() -> Self {
        let now = Utc::now();
        let me_ref = UserRef {
            account_id: UserAccountId::new("demo:paul"),
            display_name: "Paul Architect".into(),
            email_address: Some("paul@example.internal".into()),
            avatar_url: None,
        };
        let alice = UserRef {
            account_id: UserAccountId::new("demo:alice"),
            display_name: "Alice Chen".into(),
            email_address: Some("alice@example.internal".into()),
            avatar_url: None,
        };
        let sam = UserRef {
            account_id: UserAccountId::new("demo:sam"),
            display_name: "Sam Patel".into(),
            email_address: Some("sam@example.internal".into()),
            avatar_url: None,
        };

        let projects = vec![
            Project {
                id: ProjectId::new("10001"),
                key: ProjectKey::new("ARCH"),
                name: "Architecture".into(),
                project_type_key: Some("software".into()),
                style: Some("classic".into()),
                avatar_url: None,
                is_favourite: true,
            },
            Project {
                id: ProjectId::new("10002"),
                key: ProjectKey::new("PLAT"),
                name: "Platform".into(),
                project_type_key: Some("software".into()),
                style: Some("next-gen".into()),
                avatar_url: None,
                is_favourite: true,
            },
            Project {
                id: ProjectId::new("10003"),
                key: ProjectKey::new("INT"),
                name: "Integration".into(),
                project_type_key: Some("software".into()),
                style: Some("classic".into()),
                avatar_url: None,
                is_favourite: false,
            },
        ];

        let rich_adf_arch_124 = json!({
            "version": 1,
            "type": "doc",
            "content": [
                {
                    "type": "heading",
                    "attrs": { "level": 2 },
                    "content": [{ "type": "text", "text": "Event Integration Design" }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Design the transactional outbox relay for " },
                        { "type": "text", "text": "com.example.EventService", "marks": [{ "type": "code" }] },
                        { "type": "text", "text": " with " },
                        { "type": "mention", "attrs": { "id": "demo:alice", "text": "@Alice Chen" } },
                        { "type": "text", "text": ". See " },
                        {
                            "type": "text",
                            "text": "RFC-042 Architecture Doc",
                            "marks": [{ "type": "link", "attrs": { "href": "https://example.atlassian.net/wiki/RFC-042" } }]
                        },
                        { "type": "text", "text": "." }
                    ]
                },
                {
                    "type": "bulletList",
                    "content": [
                        { "type": "listItem", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "At-least-once delivery with idempotency key deduplication" }] }] },
                        { "type": "listItem", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Prevent PostgreSQL lock contention under burst load" }] }] }
                    ]
                },
                {
                    "type": "codeBlock",
                    "attrs": { "language": "sql" },
                    "content": [{ "type": "text", "text": "SELECT id, payload FROM outbox WHERE published_at IS NULL\nORDER BY id ASC FOR UPDATE SKIP LOCKED LIMIT 100;" }]
                },
                {
                    "type": "table",
                    "content": [
                        {
                            "type": "tableRow",
                            "content": [
                                { "type": "tableHeader", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Component" }] }] },
                                { "type": "tableHeader", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Target p99" }] }] }
                            ]
                        },
                        {
                            "type": "tableRow",
                            "content": [
                                { "type": "tableCell", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Outbox Relay" }] }] },
                                { "type": "tableCell", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "< 120 ms" }] }] }
                            ]
                        }
                    ]
                },
                {
                    "type": "mediaSingle",
                    "attrs": { "layout": "center" },
                    "content": [{ "type": "media", "attrs": { "id": "seq-diagram-01", "type": "file", "collection": "arch" } }]
                }
            ]
        });

        let site_id = SiteId::new("demo-site");
        let caps = IssueCapabilities {
            can_edit: true,
            can_transition: true,
            can_comment: true,
            can_assign: true,
            editable_fields: vec![
                "summary".into(),
                "description".into(),
                "priority".into(),
                "labels".into(),
                "assignee".into(),
            ],
        };

        let issues = vec![
            Issue {
                site_id: site_id.clone(),
                id: IssueId::new("10124"),
                key: IssueKey::new("ARCH-124"),
                project_id: ProjectId::new("10001"),
                project_key: ProjectKey::new("ARCH"),
                summary: "Design event integration".into(),
                description_adf: Some(rich_adf_arch_124),
                status: Status {
                    id: StatusId::new("3"),
                    name: "In Progress".into(),
                    category: StatusCategory::InProgress,
                },
                issue_type: IssueType { id: "10001".into(), name: "Story".into(), subtask: false },
                priority: Some(Priority { id: "2".into(), name: "High".into(), icon_url: None }),
                assignee: Some(me_ref.clone()),
                reporter: Some(alice.clone()),
                labels: vec!["architecture".into(), "outbox".into(), "kafka".into()],
                parent_key: Some(IssueKey::new("ARCH-100")),
                due_date: Some("2026-12-18".into()),
                created_at: now - Duration::days(6),
                updated_at: now - Duration::minutes(12),
                fetched_at: now,
                custom_fields: BTreeMap::from([(
                    "customfield_10020".to_owned(),
                    json!("Architecture Sprint 14"),
                )]),
                links: vec![
                    IssueLink {
                        id: "lnk-1".into(),
                        relation: "blocks".into(),
                        target_key: IssueKey::new("INT-42"),
                        target_summary: "Implement Kafka consumer idempotency store".into(),
                        target_status: Some("To Do".into()),
                    },
                    IssueLink {
                        id: "lnk-2".into(),
                        relation: "relates to".into(),
                        target_key: IssueKey::new("ARCH-118"),
                        target_summary: "PostgreSQL connection pooling and deadlock review".into(),
                        target_status: Some("In Review".into()),
                    },
                ],
                comment_count: 2,
                capabilities: caps.clone(),
            },
            Issue {
                site_id: site_id.clone(),
                id: IssueId::new("10123"),
                key: IssueKey::new("ARCH-123"),
                project_id: ProjectId::new("10001"),
                project_key: ProjectKey::new("ARCH"),
                summary: "API gateway rate limiting and OAuth token propagation".into(),
                description_adf: Some(
                    AdfDocument::from_plain_text(
                        "Standardize sliding-window rate limits at the edge gateway and forward verified OAuth scopes downstream without exposing refresh tokens.",
                    )
                    .into_value(),
                ),
                status: Status {
                    id: StatusId::new("1"),
                    name: "To Do".into(),
                    category: StatusCategory::ToDo,
                },
                issue_type: IssueType { id: "10001".into(), name: "Story".into(), subtask: false },
                priority: Some(Priority { id: "2".into(), name: "High".into(), icon_url: None }),
                assignee: Some(alice.clone()),
                reporter: Some(me_ref.clone()),
                labels: vec!["security".into(), "gateway".into()],
                parent_key: None,
                due_date: None,
                created_at: now - Duration::days(9),
                updated_at: now - Duration::hours(2),
                fetched_at: now,
                custom_fields: BTreeMap::new(),
                links: Vec::new(),
                comment_count: 1,
                capabilities: caps.clone(),
            },
            Issue {
                site_id: site_id.clone(),
                id: IssueId::new("10121"),
                key: IssueKey::new("ARCH-121"),
                project_id: ProjectId::new("10001"),
                project_key: ProjectKey::new("ARCH"),
                summary: "Canonical domain data model for multi-tenant isolation".into(),
                description_adf: Some(
                    AdfDocument::from_plain_text(
                        "Partition every repository table and FTS5 index row by (account_id, site_id) so switching accounts can never leak cached results.",
                    )
                    .into_value(),
                ),
                status: Status {
                    id: StatusId::new("3"),
                    name: "In Progress".into(),
                    category: StatusCategory::InProgress,
                },
                issue_type: IssueType { id: "10002".into(), name: "Task".into(), subtask: false },
                priority: Some(Priority { id: "3".into(), name: "Medium".into(), icon_url: None }),
                assignee: Some(me_ref.clone()),
                reporter: Some(sam.clone()),
                labels: vec!["data-model".into(), "multi-tenant".into()],
                parent_key: None,
                due_date: None,
                created_at: now - Duration::days(12),
                updated_at: now - Duration::hours(5),
                fetched_at: now,
                custom_fields: BTreeMap::new(),
                links: Vec::new(),
                comment_count: 0,
                capabilities: caps.clone(),
            },
            Issue {
                site_id: site_id.clone(),
                id: IssueId::new("10118"),
                key: IssueKey::new("ARCH-118"),
                project_id: ProjectId::new("10001"),
                project_key: ProjectKey::new("ARCH"),
                summary: "PostgreSQL connection pooling and deadlock review".into(),
                description_adf: Some(
                    AdfDocument::from_plain_text(
                        "Post-mortem on transaction deadlock during batch upserts. Verified PgBouncer transaction pooling and consistent lock acquisition ordering.",
                    )
                    .into_value(),
                ),
                status: Status {
                    id: StatusId::new("4"),
                    name: "In Review".into(),
                    category: StatusCategory::InProgress,
                },
                issue_type: IssueType { id: "10003".into(), name: "Bug".into(), subtask: false },
                priority: Some(Priority { id: "1".into(), name: "Highest".into(), icon_url: None }),
                assignee: Some(sam.clone()),
                reporter: Some(alice.clone()),
                labels: vec!["postgres".into(), "performance".into()],
                parent_key: None,
                due_date: None,
                created_at: now - Duration::days(14),
                updated_at: now - Duration::hours(7),
                fetched_at: now,
                custom_fields: BTreeMap::new(),
                links: Vec::new(),
                comment_count: 1,
                capabilities: caps.clone(),
            },
            Issue {
                site_id: site_id.clone(),
                id: IssueId::new("10116"),
                key: IssueKey::new("ARCH-116"),
                project_id: ProjectId::new("10001"),
                project_key: ProjectKey::new("ARCH"),
                summary: "GraphQL federation subgraph schema governance".into(),
                description_adf: Some(
                    AdfDocument::from_plain_text(
                        "Investigate spring.graphql schema checks in CI and resolve NullPointerException in federation query planner when optional directives are omitted.",
                    )
                    .into_value(),
                ),
                status: Status {
                    id: StatusId::new("5"),
                    name: "Done".into(),
                    category: StatusCategory::Done,
                },
                issue_type: IssueType { id: "10001".into(), name: "Story".into(), subtask: false },
                priority: Some(Priority { id: "3".into(), name: "Medium".into(), icon_url: None }),
                assignee: Some(alice.clone()),
                reporter: Some(me_ref.clone()),
                labels: vec!["graphql".into(), "federation".into()],
                parent_key: None,
                due_date: None,
                created_at: now - Duration::days(20),
                updated_at: now - Duration::days(1),
                fetched_at: now,
                custom_fields: BTreeMap::new(),
                links: Vec::new(),
                comment_count: 0,
                capabilities: caps.clone(),
            },
            Issue {
                site_id: site_id.clone(),
                id: IssueId::new("20010"),
                key: IssueKey::new("PLAT-10"),
                project_id: ProjectId::new("10002"),
                project_key: ProjectKey::new("PLAT"),
                summary: "Upgrade Kubernetes cluster autoscaler and pod disruption budgets".into(),
                description_adf: Some(
                    AdfDocument::from_plain_text(
                        "Ensure zero-downtime rolling upgrades across production worker pools with strict PodDisruptionBudget coverage.",
                    )
                    .into_value(),
                ),
                status: Status {
                    id: StatusId::new("3"),
                    name: "In Progress".into(),
                    category: StatusCategory::InProgress,
                },
                issue_type: IssueType { id: "10002".into(), name: "Task".into(), subtask: false },
                priority: Some(Priority { id: "2".into(), name: "High".into(), icon_url: None }),
                assignee: Some(sam.clone()),
                reporter: Some(me_ref.clone()),
                labels: vec!["kubernetes".into(), "sre".into()],
                parent_key: None,
                due_date: None,
                created_at: now - Duration::days(5),
                updated_at: now - Duration::hours(3),
                fetched_at: now,
                custom_fields: BTreeMap::new(),
                links: Vec::new(),
                comment_count: 0,
                capabilities: caps.clone(),
            },
            Issue {
                site_id: site_id.clone(),
                id: IssueId::new("30042"),
                key: IssueKey::new("INT-42"),
                project_id: ProjectId::new("10003"),
                project_key: ProjectKey::new("INT"),
                summary: "Implement Kafka consumer idempotency store".into(),
                description_adf: Some(
                    AdfDocument::from_plain_text(
                        "Store processed event UUIDs with TTL in PostgreSQL to guarantee idempotent consumption after rebalance retries.",
                    )
                    .into_value(),
                ),
                status: Status {
                    id: StatusId::new("1"),
                    name: "To Do".into(),
                    category: StatusCategory::ToDo,
                },
                issue_type: IssueType { id: "10001".into(), name: "Story".into(), subtask: false },
                priority: Some(Priority { id: "2".into(), name: "High".into(), icon_url: None }),
                assignee: Some(me_ref.clone()),
                reporter: Some(alice.clone()),
                labels: vec!["kafka".into(), "idempotency".into()],
                parent_key: None,
                due_date: None,
                created_at: now - Duration::days(4),
                updated_at: now - Duration::hours(1),
                fetched_at: now,
                custom_fields: BTreeMap::new(),
                links: Vec::new(),
                comment_count: 0,
                capabilities: caps,
            },
        ];

        let mut comments = BTreeMap::new();
        comments.insert(
            "10124".to_owned(),
            vec![
                Comment {
                    id: CommentId::new("c-1001"),
                    issue_id: IssueId::new("10124"),
                    author: alice.clone(),
                    body_adf: AdfDocument::from_plain_text(
                        "Benchmarked SKIP LOCKED on staging: eliminated lock wait spikes completely under 4,000 events/sec.",
                    )
                    .into_value(),
                    created_at: now - Duration::days(2),
                    updated_at: now - Duration::days(2),
                    fetched_at: now,
                },
                Comment {
                    id: CommentId::new("c-1002"),
                    issue_id: IssueId::new("10124"),
                    author: sam.clone(),
                    body_adf: AdfDocument::from_plain_text(
                        "Confirmed dead-letter topic alerts are wired to PagerDuty. Ready for final sign-off once INT-42 merges.",
                    )
                    .into_value(),
                    created_at: now - Duration::hours(4),
                    updated_at: now - Duration::hours(4),
                    fetched_at: now,
                },
            ],
        );
        comments.insert(
            "10118".to_owned(),
            vec![Comment {
                id: CommentId::new("c-1003"),
                issue_id: IssueId::new("10118"),
                author: sam.clone(),
                body_adf: AdfDocument::from_plain_text(
                    "Root cause was out-of-order row locking between order_items and inventory_ledger causing PostgreSQL deadlock 40P01.",
                )
                .into_value(),
                created_at: now - Duration::hours(8),
                updated_at: now - Duration::hours(8),
                fetched_at: now,
            }],
        );
        comments.insert(
            "10123".to_owned(),
            vec![Comment {
                id: CommentId::new("c-1004"),
                issue_id: IssueId::new("10123"),
                author: me_ref.clone(),
                body_adf: AdfDocument::from_plain_text(
                    "Verified OAuth 3LO scopes with security team; no client secrets will ever be embedded in desktop binaries.",
                )
                .into_value(),
                created_at: now - Duration::hours(3),
                updated_at: now - Duration::hours(3),
                fetched_at: now,
            }],
        );

        let mut history = BTreeMap::new();
        history.insert(
            "10124".to_owned(),
            vec![
                HistoryEntry {
                    id: "h-1".into(),
                    author: Some(alice.clone()),
                    created_at: now - Duration::days(3),
                    items: vec![HistoryItem {
                        field: "status".into(),
                        from_string: Some("To Do".into()),
                        to_string: Some("In Progress".into()),
                    }],
                },
                HistoryEntry {
                    id: "h-2".into(),
                    author: Some(me_ref.clone()),
                    created_at: now - Duration::days(1),
                    items: vec![HistoryItem {
                        field: "priority".into(),
                        from_string: Some("Medium".into()),
                        to_string: Some("High".into()),
                    }],
                },
            ],
        );

        Self {
            state: RwLock::new(DemoState {
                me: UserIdentity {
                    account_id: me_ref.account_id.clone(),
                    display_name: me_ref.display_name.clone(),
                    email_address: me_ref.email_address.clone(),
                    active: true,
                    avatar_url: None,
                },
                users: vec![me_ref, alice, sam],
                projects,
                issues,
                comments,
                history,
                next_comment_seq: 2000,
                next_issue_seq: 125,
            }),
        }
    }

    fn find_issue_index(issues: &[Issue], id_or_key: &str) -> Option<usize> {
        issues.iter().position(|i| {
            i.id.as_str() == id_or_key || i.key.as_str().eq_ignore_ascii_case(id_or_key)
        })
    }
}

#[async_trait]
impl JiraGateway for DemoJiraGateway {
    async fn myself(&self) -> Result<UserIdentity, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        Ok(g.me.clone())
    }

    async fn projects(&self, page: PageRequest) -> Result<ProjectPage, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let filtered: Vec<Project> = g
            .projects
            .iter()
            .filter(|p| {
                page.query.as_ref().is_none_or(|q| {
                    let ql = q.to_lowercase();
                    p.name.to_lowercase().contains(&ql)
                        || p.key.as_str().to_lowercase().contains(&ql)
                })
            })
            .cloned()
            .collect();
        let total = filtered.len() as u32;
        let slice: Vec<Project> = filtered
            .into_iter()
            .skip(page.start_at as usize)
            .take(page.max_results as usize)
            .collect();
        let is_last = page.start_at + slice.len() as u32 >= total;
        Ok(ProjectPage {
            projects: slice,
            start_at: page.start_at,
            total: Some(total),
            is_last,
        })
    }

    async fn search(&self, query: IssueQuery) -> Result<IssuePage, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let jql = query.jql.trim();
        let jql_lower = jql.to_lowercase();

        let mut matched: Vec<Issue> = g
            .issues
            .iter()
            .filter(|issue| {
                // Lightweight JQL clause matching for demo workspace
                if let Some(proj) = extract_clause_value(&jql_lower, "project =")
                    && !issue.project_key.as_str().eq_ignore_ascii_case(&proj)
                {
                    return false;
                }
                if jql_lower.contains("assignee = currentuser()") {
                    let is_me = issue
                        .assignee
                        .as_ref()
                        .is_some_and(|a| a.account_id == g.me.account_id);
                    if !is_me {
                        return false;
                    }
                }
                if jql_lower.contains("statuscategory != done")
                    && issue.status.category == StatusCategory::Done
                {
                    return false;
                }
                if let Some(st) = extract_clause_value(&jql_lower, "status =")
                    && !issue.status.name.eq_ignore_ascii_case(&st)
                {
                    return false;
                }
                if let Some(text) = extract_clause_value(&jql_lower, "text ~") {
                    let desc = issue
                        .description_adf
                        .as_ref()
                        .and_then(|v| AdfDocument::from_value(v.clone()).ok())
                        .map(|d| d.extract_plain_text().to_lowercase())
                        .unwrap_or_default();
                    let in_sum = issue.summary.to_lowercase().contains(&text);
                    let in_key = issue.key.as_str().to_lowercase().contains(&text);
                    let in_desc = desc.contains(&text);
                    if !(in_sum || in_key || in_desc) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        matched.sort_by_key(|a| std::cmp::Reverse(a.updated_at));

        let offset: usize = query
            .next_page_token
            .as_deref()
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let limit = query.max_results.max(1) as usize;
        let total = matched.len();
        let page_items: Vec<Issue> = matched.into_iter().skip(offset).take(limit).collect();
        let next_offset = offset + page_items.len();
        let is_last = next_offset >= total;

        Ok(IssuePage {
            issues: page_items,
            next_page_token: if is_last {
                None
            } else {
                Some(next_offset.to_string())
            },
            is_last,
            total_approx: Some(total as u32),
            source: DataSource::DemoSeed,
        })
    }

    async fn issue(&self, id_or_key: &str) -> Result<Issue, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let idx = Self::find_issue_index(&g.issues, id_or_key)
            .ok_or_else(|| JiraError::NotFound(id_or_key.to_owned()))?;
        let mut issue = g.issues[idx].clone();
        issue.fetched_at = Utc::now();
        Ok(issue)
    }

    async fn edit_meta(&self, id_or_key: &str) -> Result<EditMeta, JiraError> {
        let _ = self.issue(id_or_key).await?;
        let mut fields = BTreeMap::new();
        for (k, name) in [
            ("summary", "Summary"),
            ("description", "Description"),
            ("priority", "Priority"),
            ("labels", "Labels"),
            ("assignee", "Assignee"),
        ] {
            fields.insert(
                k.to_owned(),
                FieldMeta {
                    key: k.to_owned(),
                    name: name.to_owned(),
                    required: k == "summary",
                    schema_type: Some("string".into()),
                    allowed_values: if k == "priority" {
                        vec![
                            "Highest".into(),
                            "High".into(),
                            "Medium".into(),
                            "Low".into(),
                            "Lowest".into(),
                        ]
                    } else {
                        Vec::new()
                    },
                },
            );
        }
        Ok(EditMeta { fields })
    }

    async fn update(&self, id_or_key: &str, patch: IssuePatch) -> Result<(), JiraError> {
        let mut g = self
            .state
            .write()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let idx = Self::find_issue_index(&g.issues, id_or_key)
            .ok_or_else(|| JiraError::NotFound(id_or_key.to_owned()))?;

        let me_ref = g.users.first().cloned();
        let mut history_items = Vec::new();
        let users_clone = g.users.clone();
        let issue = &mut g.issues[idx];

        if let Some(summary) = patch.summary {
            if summary.trim().is_empty() {
                return Err(JiraError::Validation {
                    message: "Summary cannot be empty".into(),
                    field_errors: BTreeMap::from([("summary".into(), "Required".into())]),
                });
            }
            history_items.push(HistoryItem {
                field: "summary".into(),
                from_string: Some(issue.summary.clone()),
                to_string: Some(summary.clone()),
            });
            issue.summary = summary;
        }
        if let Some(desc) = patch.description_adf {
            issue.description_adf = Some(desc);
            history_items.push(HistoryItem {
                field: "description".into(),
                from_string: None,
                to_string: Some("Updated description".into()),
            });
        }
        if let Some(prio) = patch.priority_name {
            let old = issue.priority.as_ref().map(|p| p.name.clone());
            issue.priority = Some(Priority {
                id: prio.to_lowercase(),
                name: prio.clone(),
                icon_url: None,
            });
            history_items.push(HistoryItem {
                field: "priority".into(),
                from_string: old,
                to_string: Some(prio),
            });
        }
        if let Some(labels) = patch.labels {
            issue.labels = labels;
        }
        if let Some(assignee_opt) = patch.assignee_account_id {
            let old = issue.assignee.as_ref().map(|a| a.display_name.clone());
            issue.assignee = assignee_opt
                .and_then(|aid| users_clone.iter().find(|u| u.account_id == aid).cloned());
            history_items.push(HistoryItem {
                field: "assignee".into(),
                from_string: old,
                to_string: issue.assignee.as_ref().map(|a| a.display_name.clone()),
            });
        }
        for (k, v) in patch.custom_fields {
            issue.custom_fields.insert(k, v);
        }

        let now = Utc::now();
        issue.updated_at = now;
        issue.fetched_at = now;
        let issue_id_str = issue.id.as_str().to_owned();

        if !history_items.is_empty() {
            g.history
                .entry(issue_id_str)
                .or_default()
                .push(HistoryEntry {
                    id: uuid::Uuid::new_v4().to_string(),
                    author: me_ref,
                    created_at: now,
                    items: history_items,
                });
        }
        Ok(())
    }

    async fn assign(
        &self,
        id_or_key: &str,
        account_id: Option<&UserAccountId>,
    ) -> Result<(), JiraError> {
        self.update(
            id_or_key,
            IssuePatch {
                assignee_account_id: Some(account_id.cloned()),
                ..Default::default()
            },
        )
        .await
    }

    async fn transitions(&self, id_or_key: &str) -> Result<Vec<Transition>, JiraError> {
        let issue = self.issue(id_or_key).await?;
        let mut all = vec![
            Transition {
                id: TransitionId::new("11"),
                name: "To Do".into(),
                to_status: Status {
                    id: StatusId::new("1"),
                    name: "To Do".into(),
                    category: StatusCategory::ToDo,
                },
                has_screen: false,
                fields: BTreeMap::new(),
            },
            Transition {
                id: TransitionId::new("21"),
                name: "In Progress".into(),
                to_status: Status {
                    id: StatusId::new("3"),
                    name: "In Progress".into(),
                    category: StatusCategory::InProgress,
                },
                has_screen: false,
                fields: BTreeMap::new(),
            },
            Transition {
                id: TransitionId::new("25"),
                name: "In Review".into(),
                to_status: Status {
                    id: StatusId::new("4"),
                    name: "In Review".into(),
                    category: StatusCategory::InProgress,
                },
                has_screen: false,
                fields: BTreeMap::new(),
            },
            Transition {
                id: TransitionId::new("31"),
                name: "Done".into(),
                to_status: Status {
                    id: StatusId::new("5"),
                    name: "Done".into(),
                    category: StatusCategory::Done,
                },
                has_screen: true,
                fields: BTreeMap::from([(
                    "resolution".to_owned(),
                    FieldMeta {
                        key: "resolution".into(),
                        name: "Resolution".into(),
                        required: true,
                        schema_type: Some("resolution".into()),
                        allowed_values: vec!["Done".into(), "Won't Do".into(), "Duplicate".into()],
                    },
                )]),
            },
        ];
        all.retain(|t| t.to_status.name != issue.status.name);
        Ok(all)
    }

    async fn transition(
        &self,
        id_or_key: &str,
        request: TransitionRequest,
    ) -> Result<(), JiraError> {
        let valid = self.transitions(id_or_key).await?;
        let target = valid
            .into_iter()
            .find(|t| t.id == request.transition_id)
            .ok_or_else(|| JiraError::Validation {
                message: format!(
                    "Transition '{}' is not currently valid",
                    request.transition_id
                ),
                field_errors: BTreeMap::new(),
            })?;

        for req_field in target.required_fields() {
            if !request.fields.contains_key(&req_field.key) {
                return Err(JiraError::Validation {
                    message: format!("Missing required field for transition '{}'", target.name),
                    field_errors: BTreeMap::from([(
                        req_field.key.clone(),
                        format!("{} is required", req_field.name),
                    )]),
                });
            }
        }

        let mut g = self
            .state
            .write()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let idx = Self::find_issue_index(&g.issues, id_or_key)
            .ok_or_else(|| JiraError::NotFound(id_or_key.to_owned()))?;
        let me_ref = g.users.first().cloned();
        let now = Utc::now();
        let old_status = g.issues[idx].status.name.clone();
        g.issues[idx].status = target.to_status.clone();
        g.issues[idx].updated_at = now;
        g.issues[idx].fetched_at = now;
        let issue_id_str = g.issues[idx].id.as_str().to_owned();

        g.history
            .entry(issue_id_str)
            .or_default()
            .push(HistoryEntry {
                id: uuid::Uuid::new_v4().to_string(),
                author: me_ref,
                created_at: now,
                items: vec![HistoryItem {
                    field: "status".into(),
                    from_string: Some(old_status),
                    to_string: Some(target.to_status.name),
                }],
            });
        Ok(())
    }

    async fn comments(&self, id_or_key: &str, page: PageRequest) -> Result<CommentPage, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let idx = Self::find_issue_index(&g.issues, id_or_key)
            .ok_or_else(|| JiraError::NotFound(id_or_key.to_owned()))?;
        let iid = g.issues[idx].id.as_str();
        let all = g.comments.get(iid).cloned().unwrap_or_default();
        let total = all.len() as u32;
        let slice: Vec<Comment> = all
            .into_iter()
            .skip(page.start_at as usize)
            .take(page.max_results as usize)
            .collect();
        let is_last = page.start_at + slice.len() as u32 >= total;
        Ok(CommentPage {
            comments: slice,
            start_at: page.start_at,
            total,
            is_last,
        })
    }

    async fn add_comment(
        &self,
        id_or_key: &str,
        body_adf: serde_json::Value,
    ) -> Result<Comment, JiraError> {
        let mut g = self
            .state
            .write()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let idx = Self::find_issue_index(&g.issues, id_or_key)
            .ok_or_else(|| JiraError::NotFound(id_or_key.to_owned()))?;
        let iid = g.issues[idx].id.clone();
        g.next_comment_seq += 1;
        let cid = CommentId::new(format!("c-{}", g.next_comment_seq));
        let now = Utc::now();
        let author = g.users.first().cloned().unwrap_or(UserRef {
            account_id: g.me.account_id.clone(),
            display_name: g.me.display_name.clone(),
            email_address: g.me.email_address.clone(),
            avatar_url: None,
        });
        let comment = Comment {
            id: cid,
            issue_id: iid.clone(),
            author,
            body_adf,
            created_at: now,
            updated_at: now,
            fetched_at: now,
        };
        g.comments
            .entry(iid.as_str().to_owned())
            .or_default()
            .push(comment.clone());
        g.issues[idx].comment_count += 1;
        g.issues[idx].updated_at = now;
        Ok(comment)
    }

    async fn changelog(&self, id_or_key: &str) -> Result<Vec<HistoryEntry>, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let idx = Self::find_issue_index(&g.issues, id_or_key)
            .ok_or_else(|| JiraError::NotFound(id_or_key.to_owned()))?;
        let iid = g.issues[idx].id.as_str();
        Ok(g.history.get(iid).cloned().unwrap_or_default())
    }

    async fn assignable_users(
        &self,
        _project_key: &ProjectKey,
        query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        Ok(g.users
            .iter()
            .filter(|u| {
                query.is_none_or(|q| u.display_name.to_lowercase().contains(&q.to_lowercase()))
            })
            .cloned()
            .collect())
    }

    async fn parse_jql(&self, jql: &str) -> Result<JqlParseResult, JiraError> {
        let trimmed = jql.trim();
        if trimmed.is_empty() {
            return Ok(JqlParseResult {
                valid: false,
                errors: vec!["JQL query cannot be empty".into()],
            });
        }
        if trimmed.chars().filter(|&c| c == '"').count() % 2 != 0 {
            return Ok(JqlParseResult {
                valid: false,
                errors: vec!["Unterminated string literal in JQL".into()],
            });
        }
        Ok(JqlParseResult {
            valid: true,
            errors: Vec::new(),
        })
    }

    async fn create_issue(&self, request: CreateIssueRequest) -> Result<Issue, JiraError> {
        let mut g = self
            .state
            .write()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        g.next_issue_seq += 1;
        let seq = g.next_issue_seq;
        let now = Utc::now();
        let proj = g
            .projects
            .iter()
            .find(|p| p.key == request.project_key)
            .cloned()
            .ok_or_else(|| JiraError::NotFound(request.project_key.as_str().to_owned()))?;
        let issue = Issue {
            site_id: SiteId::new("demo-site"),
            id: IssueId::new(format!("90{seq}")),
            key: IssueKey::new(format!("{}-{seq}", proj.key.as_str())),
            project_id: proj.id,
            project_key: proj.key,
            summary: request.summary,
            description_adf: request.description_adf,
            status: Status {
                id: StatusId::new("1"),
                name: "To Do".into(),
                category: StatusCategory::ToDo,
            },
            issue_type: IssueType {
                id: "10002".into(),
                name: request.issue_type_name,
                subtask: false,
            },
            priority: request.priority_name.map(|n| Priority {
                id: n.to_lowercase(),
                name: n,
                icon_url: None,
            }),
            assignee: None,
            reporter: g.users.first().cloned(),
            labels: request.labels,
            parent_key: None,
            due_date: None,
            created_at: now,
            updated_at: now,
            fetched_at: now,
            custom_fields: request.fields,
            links: Vec::new(),
            comment_count: 0,
            capabilities: IssueCapabilities {
                can_edit: true,
                can_transition: true,
                can_comment: true,
                can_assign: true,
                editable_fields: vec!["summary".into(), "description".into(), "priority".into()],
            },
        };
        g.issues.insert(0, issue.clone());
        Ok(issue)
    }
}

fn extract_clause_value(jql_lower: &str, prefix: &str) -> Option<String> {
    let idx = jql_lower.find(prefix)?;
    let rest = jql_lower[idx + prefix.len()..].trim_start();
    if let Some(after_quote) = rest.strip_prefix('"') {
        let end = after_quote.find('"')?;
        Some(after_quote[..end].to_owned())
    } else {
        let end = rest
            .find(|c: char| c.is_whitespace() || c == ')')
            .unwrap_or(rest.len());
        Some(rest[..end].to_owned())
    }
}
