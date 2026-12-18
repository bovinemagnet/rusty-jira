//! In-memory realistic Jira Cloud demo gateway aligned with the Workspace UI Design
//! Specification (synthetic projects, epics, child stories/tasks/bugs, sub-tasks,
//! blocking dependencies, fix versions, rich ADF descriptions, comments, and history).

use async_trait::async_trait;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use rusty_jira_adf::AdfDocument;
use rusty_jira_domain::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::RwLock;

struct DemoState {
    me: UserIdentity,
    users: Vec<UserRef>,
    projects: Vec<Project>,
    versions: Vec<ProjectVersion>,
    issues: Vec<Issue>,
    comments: BTreeMap<String, Vec<Comment>>,
    history: BTreeMap<String, Vec<HistoryEntry>>,
    next_comment_seq: u64,
    next_issue_seq: u64,
}

pub struct DemoJiraGateway {
    state: RwLock<DemoState>,
}

/// When the seeded issues were created. It does not move with the clock: they are made again at
/// every start, and would otherwise become new to lists seen in an earlier session (#33). Their
/// comments and changes are dated from it too, or issues opened then would become updated.
fn issues_created() -> DateTime<Utc> {
    NaiveDate::from_ymd_opt(2026, 11, 1)
        .and_then(|day| day.and_hms_opt(8, 0, 0))
        .map_or(UNKNOWN_TIME, |time| time.and_utc())
}

impl DemoJiraGateway {
    pub fn seeded() -> Self {
        let now = Utc::now();
        let priya = UserRef {
            account_id: UserAccountId::new("demo:priya"),
            display_name: "Priya Nair".into(),
            email_address: Some("priya@demo.atlassian.net".into()),
            avatar_url: None,
        };
        let mei = UserRef {
            account_id: UserAccountId::new("demo:mei"),
            display_name: "Mei Lin".into(),
            email_address: Some("mei@demo.atlassian.net".into()),
            avatar_url: None,
        };
        let tom = UserRef {
            account_id: UserAccountId::new("demo:tom"),
            display_name: "Tom Okafor".into(),
            email_address: Some("tom@demo.atlassian.net".into()),
            avatar_url: None,
        };
        let sam = UserRef {
            account_id: UserAccountId::new("demo:sam"),
            display_name: "Sam Kowalski".into(),
            email_address: Some("sam@demo.atlassian.net".into()),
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
                is_favourite: false,
                // Starred in the demo's "Jira", which the app shows but cannot change.
                starred_in_jira: true,
            },
            Project {
                id: ProjectId::new("10002"),
                key: ProjectKey::new("PLAT"),
                name: "Platform".into(),
                project_type_key: Some("software".into()),
                style: Some("next-gen".into()),
                avatar_url: None,
                // Seeds an app favourite the first time the demo lists its projects, so the
                // sidebar shows both kinds; a Jira listing never sets one.
                is_favourite: true,
                starred_in_jira: false,
            },
            Project {
                id: ProjectId::new("10003"),
                key: ProjectKey::new("INT"),
                name: "Integration".into(),
                project_type_key: Some("software".into()),
                style: Some("classic".into()),
                avatar_url: None,
                is_favourite: false,
                starred_in_jira: false,
            },
        ];

        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day);
        let versions = vec![
            ProjectVersion {
                id: "v-250".into(),
                project_key: ProjectKey::new("ARCH"),
                name: "2.5.0".into(),
                description: Some("Federated graph".into()),
                archived: false,
                released: false,
                start_date: d(2026, 12, 15),
                release_date: d(2027, 1, 30),
                overdue: false,
            },
            ProjectVersion {
                id: "v-240".into(),
                project_key: ProjectKey::new("ARCH"),
                name: "2.4.0".into(),
                description: Some("Order events".into()),
                archived: false,
                released: false,
                start_date: d(2026, 11, 18),
                release_date: d(2026, 12, 12),
                overdue: false,
            },
            ProjectVersion {
                id: "v-232".into(),
                project_key: ProjectKey::new("ARCH"),
                name: "2.3.2".into(),
                description: Some("Webhook replay hotfix".into()),
                archived: false,
                released: false,
                start_date: d(2026, 11, 24),
                release_date: d(2026, 11, 28),
                overdue: true,
            },
            ProjectVersion {
                id: "v-231".into(),
                project_key: ProjectKey::new("ARCH"),
                name: "2.3.1".into(),
                description: Some("Gateway hardening".into()),
                archived: false,
                released: true,
                start_date: d(2026, 11, 3),
                release_date: d(2026, 11, 14),
                overdue: false,
            },
            ProjectVersion {
                id: "v-230".into(),
                project_key: ProjectKey::new("ARCH"),
                name: "2.3.0".into(),
                description: Some("Outbox publisher".into()),
                archived: false,
                released: true,
                start_date: d(2026, 10, 1),
                release_date: d(2026, 10, 31),
                overdue: false,
            },
            ProjectVersion {
                id: "v-220".into(),
                project_key: ProjectKey::new("ARCH"),
                name: "2.2.0".into(),
                description: Some("Legacy schema baseline".into()),
                archived: true,
                released: true,
                start_date: d(2026, 8, 1),
                release_date: d(2026, 9, 15),
                overdue: false,
            },
            ProjectVersion {
                id: "v-p12".into(),
                project_key: ProjectKey::new("PLAT"),
                name: "1.2.0".into(),
                description: Some("Failover & autoscaler".into()),
                archived: false,
                released: false,
                start_date: d(2026, 11, 20),
                release_date: d(2026, 12, 20),
                overdue: false,
            },
            ProjectVersion {
                id: "v-i10".into(),
                project_key: ProjectKey::new("INT"),
                name: "1.0.0".into(),
                description: Some("Kafka idempotency GA".into()),
                archived: false,
                released: false,
                start_date: d(2026, 11, 25),
                release_date: d(2026, 12, 18),
                overdue: false,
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
                        { "type": "mention", "attrs": { "id": "demo:mei", "text": "@Mei Lin" } },
                        { "type": "text", "text": ". See " },
                        {
                            "type": "text",
                            "text": "RFC-042 Architecture Doc",
                            "marks": [{ "type": "link", "attrs": { "href": "https://demo.atlassian.net/wiki/RFC-042" } }]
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

        let status_todo = || Status {
            id: StatusId::new("1"),
            name: "To Do".into(),
            category: StatusCategory::ToDo,
        };
        let status_prog = || Status {
            id: StatusId::new("3"),
            name: "In Progress".into(),
            category: StatusCategory::InProgress,
        };
        let status_review = || Status {
            id: StatusId::new("4"),
            name: "In Review".into(),
            category: StatusCategory::InProgress,
        };
        let status_done = || Status {
            id: StatusId::new("5"),
            name: "Done".into(),
            category: StatusCategory::Done,
        };
        let itype = |name: &str, subtask: bool| IssueType {
            id: name.to_lowercase(),
            name: name.to_owned(),
            subtask,
            hierarchy_level: Some(demo_hierarchy_level(name, subtask)),
        };
        let prio = |name: &str| {
            Some(Priority {
                id: name.to_lowercase(),
                name: name.to_owned(),
                icon_url: None,
            })
        };

        #[allow(clippy::too_many_arguments)]
        let mk = |id: &str,
                  key: &str,
                  proj_id: &str,
                  proj_key: &str,
                  summary: &str,
                  desc: &str,
                  status: Status,
                  issue_type: IssueType,
                  priority: Option<Priority>,
                  assignee: Option<UserRef>,
                  reporter: Option<UserRef>,
                  labels: &[&str],
                  fix_versions: &[&str],
                  parent_key: Option<&str>,
                  mins_ago: i64,
                  links: Vec<IssueLink>| Issue {
            site_id: site_id.clone(),
            id: IssueId::new(id),
            key: IssueKey::new(key),
            project_id: ProjectId::new(proj_id),
            project_key: ProjectKey::new(proj_key),
            summary: summary.into(),
            description_adf: Some(AdfDocument::from_plain_text(desc).into_value()),
            status,
            issue_type,
            priority,
            assignee,
            reporter,
            labels: labels.iter().map(|s| (*s).to_owned()).collect(),
            fix_versions: fix_versions.iter().map(|s| (*s).to_owned()).collect(),
            parent_key: parent_key.map(IssueKey::new),
            due_date: None,
            created_at: issues_created(),
            updated_at: now - Duration::minutes(mins_ago),
            fetched_at: now,
            custom_fields: BTreeMap::new(),
            links,
            comment_count: 0,
        };

        let mut arch_124 = mk(
            "10124",
            "ARCH-124",
            "10001",
            "ARCH",
            "Design event integration for the order lifecycle",
            "",
            status_prog(),
            itype("Story", false),
            prio("High"),
            Some(priya.clone()),
            Some(sam.clone()),
            &["events", "outbox", "q1-roadmap"],
            &["2.4.0"],
            Some("ARCH-125"),
            12,
            vec![
                IssueLink {
                    id: "lnk-1".into(),
                    relation: "blocks".into(),
                    target_key: IssueKey::new("ARCH-121"),
                    target_summary: "Canonical data model for shipments".into(),
                    target_status: Some("In Progress".into()),
                    link_type_id: None,
                    direction: None,
                },
                IssueLink {
                    id: "lnk-2".into(),
                    relation: "blocks".into(),
                    target_key: IssueKey::new("INT-42"),
                    target_summary: "Implement Kafka consumer idempotency store".into(),
                    target_status: Some("To Do".into()),
                    link_type_id: None,
                    direction: None,
                },
                IssueLink {
                    id: "lnk-3".into(),
                    relation: "relates to".into(),
                    target_key: IssueKey::new("ARCH-118"),
                    target_summary: "PostgreSQL 17 upgrade review".into(),
                    target_status: Some("In Review".into()),
                    link_type_id: None,
                    direction: None,
                },
            ],
        );
        arch_124.description_adf = Some(rich_adf_arch_124);
        arch_124.comment_count = 2;
        arch_124
            .custom_fields
            .insert("customfield_10020".into(), json!("Architecture Sprint 14"));

        let mut arch_119 = mk(
            "10119",
            "ARCH-119",
            "10001",
            "ARCH",
            "Deadlock in outbox relay under load",
            "Under sustained load we reproduced the deadlock at 400 msg/s with two relay workers. The relay retries, so no events are lost, but p99 latency climbs past 8 s.",
            status_todo(),
            itype("Bug", false),
            prio("Highest"),
            None,
            Some(mei.clone()),
            &["postgres", "outbox", "deadlock"],
            &["2.4.0"],
            Some("ARCH-125"),
            45,
            vec![IssueLink {
                id: "lnk-4".into(),
                relation: "blocks".into(),
                target_key: IssueKey::new("ARCH-126"),
                target_summary: "Consumer lag alerts".into(),
                target_status: Some("In Progress".into()),
                link_type_id: None,
                direction: None,
            }],
        );
        arch_119.comment_count = 1;

        let mut arch_118 = mk(
            "10118",
            "ARCH-118",
            "10001",
            "ARCH",
            "PostgreSQL 17 upgrade review",
            "Checklist: confirm extension versions, re-run the migration suite, review deadlock_timeout and deadlock alerts on the new dashboards before the cut-over.",
            status_review(),
            itype("Task", false),
            prio("High"),
            Some(tom.clone()),
            Some(priya.clone()),
            &["postgres", "performance"],
            &["2.3.1"],
            None,
            90,
            Vec::new(),
        );
        arch_118.comment_count = 1;

        let mut plat_77 = mk(
            "20077",
            "PLAT-77",
            "10002",
            "PLAT",
            "Connection pool exhaustion during failover",
            "Investigate connection pool exhaustion when the primary database flips and ensure idle connections recycle within 5 seconds.",
            status_prog(),
            itype("Bug", false),
            prio("Highest"),
            Some(tom.clone()),
            Some(priya.clone()),
            &["failover", "postgres"],
            &["1.2.0"],
            None,
            180,
            Vec::new(),
        );
        plat_77.comment_count = 1;

        let issues = vec![
            // Primary active ticket + siblings
            arch_124,
            // Epic 1: ARCH-125 Order event platform
            mk(
                "10125",
                "ARCH-125",
                "10001",
                "ARCH",
                "Order event platform",
                "End-to-end transactional outbox and event streaming architecture for the order lifecycle.",
                status_prog(),
                itype("Epic", false),
                prio("High"),
                Some(priya.clone()),
                Some(priya.clone()),
                &["events", "q1-roadmap"],
                &["2.4.0"],
                None,
                30,
                Vec::new(),
            ),
            mk(
                "10121",
                "ARCH-121",
                "10001",
                "ARCH",
                "Canonical data model for shipments",
                "Partition every repository table and FTS5 index row by (account_id, site_id) and define canonical shipment event schemas.",
                status_prog(),
                itype("Story", false),
                prio("Medium"),
                Some(mei.clone()),
                Some(priya.clone()),
                &["data-model", "events"],
                &["2.4.0"],
                Some("ARCH-125"),
                180,
                vec![IssueLink {
                    id: "lnk-1-rev".into(),
                    relation: "is blocked by".into(),
                    target_key: IssueKey::new("ARCH-124"),
                    target_summary: "Design event integration for the order lifecycle".into(),
                    target_status: Some("In Progress".into()),
                    link_type_id: None,
                    direction: None,
                }],
            ),
            arch_119,
            mk(
                "10126",
                "ARCH-126",
                "10001",
                "ARCH",
                "Consumer lag alerts",
                "Define SLO lag thresholds and route PagerDuty alerts for stalled order event consumers.",
                status_prog(),
                itype("Task", false),
                prio("Medium"),
                Some(tom.clone()),
                Some(priya.clone()),
                &["observability", "kafka"],
                &["2.4.0"],
                Some("ARCH-125"),
                210,
                vec![IssueLink {
                    id: "lnk-4-rev".into(),
                    relation: "is blocked by".into(),
                    target_key: IssueKey::new("ARCH-119"),
                    target_summary: "Deadlock in outbox relay under load".into(),
                    target_status: Some("To Do".into()),
                    link_type_id: None,
                    direction: None,
                }],
            ),
            mk(
                "10112",
                "ARCH-112",
                "10001",
                "ARCH",
                "Null timestamps from webhook replay",
                "Handle missing timestamp fields defensively when replaying historical webhook deliveries.",
                status_done(),
                itype("Bug", false),
                prio("High"),
                Some(mei.clone()),
                Some(sam.clone()),
                &["webhooks"],
                &["2.4.0", "2.3.2"],
                Some("ARCH-125"),
                600,
                Vec::new(),
            ),
            // Sub-tasks under ARCH-124, ARCH-121, ARCH-126
            mk(
                "10140",
                "ARCH-140",
                "10001",
                "ARCH",
                "Draft event contract",
                "Author JSON Schema and protobuf contract for OrderPlaced v1.",
                status_done(),
                itype("Sub-task", true),
                prio("Medium"),
                Some(priya.clone()),
                Some(priya.clone()),
                &["events"],
                &["2.4.0"],
                Some("ARCH-124"),
                1440,
                Vec::new(),
            ),
            mk(
                "10141",
                "ARCH-141",
                "10001",
                "ARCH",
                "Outbox publisher spike",
                "Benchmark SELECT ... FOR UPDATE SKIP LOCKED under concurrent worker load.",
                status_done(),
                itype("Sub-task", true),
                prio("Medium"),
                Some(priya.clone()),
                Some(priya.clone()),
                &["outbox"],
                &["2.4.0"],
                Some("ARCH-124"),
                1200,
                Vec::new(),
            ),
            mk(
                "10142",
                "ARCH-142",
                "10001",
                "ARCH",
                "Consumer de-dup guide",
                "Document idempotency key retention windows for downstream consumers.",
                status_prog(),
                itype("Sub-task", true),
                prio("Low"),
                Some(priya.clone()),
                Some(priya.clone()),
                &["docs"],
                &["2.4.0"],
                Some("ARCH-124"),
                150,
                Vec::new(),
            ),
            mk(
                "10143",
                "ARCH-143",
                "10001",
                "ARCH",
                "Map carrier fields",
                "Normalize carrier tracking codes across 4 shipping providers.",
                status_prog(),
                itype("Sub-task", true),
                prio("Medium"),
                Some(mei.clone()),
                Some(mei.clone()),
                &["data-model"],
                &["2.4.0"],
                Some("ARCH-121"),
                300,
                Vec::new(),
            ),
            mk(
                "10144",
                "ARCH-144",
                "10001",
                "ARCH",
                "Lag SLO thresholds",
                "Agree p99 consumer lag thresholds per tier.",
                status_todo(),
                itype("Sub-task", true),
                prio("Medium"),
                Some(tom.clone()),
                Some(tom.clone()),
                &["observability"],
                &["2.4.0"],
                Some("ARCH-126"),
                400,
                Vec::new(),
            ),
            mk(
                "10145",
                "ARCH-145",
                "10001",
                "ARCH",
                "Alert routing",
                "Configure PagerDuty escalation rules for order-relay-alerts.",
                status_todo(),
                itype("Sub-task", true),
                prio("Low"),
                Some(tom.clone()),
                Some(tom.clone()),
                &["observability"],
                &["2.4.0"],
                Some("ARCH-126"),
                420,
                Vec::new(),
            ),
            // Epic 2: ARCH-116 GraphQL federation rollout
            mk(
                "10116",
                "ARCH-116",
                "10001",
                "ARCH",
                "GraphQL federation rollout",
                "Coordinate spring.graphql subgraph federation rollout and resolve NullPointerException in federation query planner.",
                status_prog(),
                itype("Epic", false),
                prio("High"),
                Some(sam.clone()),
                Some(priya.clone()),
                &["graphql", "federation"],
                &["2.5.0"],
                None,
                360,
                Vec::new(),
            ),
            mk(
                "10130",
                "ARCH-130",
                "10001",
                "ARCH",
                "Gateway query planner limits",
                "Enforce depth and complexity limits in the federated gateway.",
                status_prog(),
                itype("Task", false),
                prio("High"),
                Some(sam.clone()),
                Some(priya.clone()),
                &["graphql", "gateway"],
                &["2.5.0"],
                Some("ARCH-116"),
                240,
                Vec::new(),
            ),
            mk(
                "10131",
                "ARCH-131",
                "10001",
                "ARCH",
                "Subgraph ownership map",
                "Publish team ownership matrix for every federated GraphQL subgraph.",
                status_todo(),
                itype("Story", false),
                prio("Medium"),
                Some(priya.clone()),
                Some(sam.clone()),
                &["graphql"],
                &["2.5.0"],
                Some("ARCH-116"),
                500,
                vec![IssueLink {
                    id: "lnk-5".into(),
                    relation: "blocks".into(),
                    target_key: IssueKey::new("ARCH-110"),
                    target_summary: "Schema registry compatibility checks".into(),
                    target_status: Some("To Do".into()),
                    link_type_id: None,
                    direction: None,
                }],
            ),
            mk(
                "10110",
                "ARCH-110",
                "10001",
                "ARCH",
                "Schema registry compatibility checks",
                "Fail CI builds when breaking GraphQL schema edits are proposed.",
                status_todo(),
                itype("Story", false),
                prio("Medium"),
                Some(sam.clone()),
                Some(priya.clone()),
                &["graphql", "ci"],
                &["2.5.0", "2.4.0"],
                Some("ARCH-116"),
                520,
                vec![IssueLink {
                    id: "lnk-5-rev".into(),
                    relation: "is blocked by".into(),
                    target_key: IssueKey::new("ARCH-131"),
                    target_summary: "Subgraph ownership map".into(),
                    target_status: Some("To Do".into()),
                    link_type_id: None,
                    direction: None,
                }],
            ),
            mk(
                "10133",
                "ARCH-133",
                "10001",
                "ARCH",
                "Federated auth context",
                "Propagate signed OAuth claims across subgraph hops.",
                status_review(),
                itype("Story", false),
                prio("High"),
                Some(tom.clone()),
                Some(priya.clone()),
                &["security", "graphql"],
                &["2.5.0"],
                Some("ARCH-116"),
                480,
                Vec::new(),
            ),
            mk(
                "10146",
                "ARCH-146",
                "10001",
                "ARCH",
                "Depth limit config",
                "Configure max query depth of 8 in staging gateway.",
                status_done(),
                itype("Sub-task", true),
                prio("Low"),
                Some(sam.clone()),
                Some(sam.clone()),
                &["graphql"],
                &["2.5.0"],
                Some("ARCH-130"),
                1440,
                Vec::new(),
            ),
            // Epic 3: ARCH-102 Observability baseline
            mk(
                "10102",
                "ARCH-102",
                "10001",
                "ARCH",
                "Observability baseline",
                "Standardize OpenTelemetry tracing and structured JSON logging across services.",
                status_done(),
                itype("Epic", false),
                prio("Medium"),
                Some(tom.clone()),
                Some(priya.clone()),
                &["observability"],
                &["2.3.0"],
                None,
                4320,
                Vec::new(),
            ),
            mk(
                "10104",
                "ARCH-104",
                "10001",
                "ARCH",
                "Trace propagation across async hops",
                "Inject W3C traceparent headers into outbox event envelopes.",
                status_review(),
                itype("Story", false),
                prio("Medium"),
                None,
                Some(tom.clone()),
                &["observability", "events"],
                &["2.4.0"],
                Some("ARCH-102"),
                720,
                Vec::new(),
            ),
            mk(
                "10105",
                "ARCH-105",
                "10001",
                "ARCH",
                "Structured log fields",
                "Mandate service, trace_id, and tenant_id in all structured logs with credential redaction.",
                status_done(),
                itype("Task", false),
                prio("Low"),
                Some(tom.clone()),
                Some(priya.clone()),
                &["observability"],
                &["2.3.0"],
                Some("ARCH-102"),
                5000,
                Vec::new(),
            ),
            // Standalone issues (No epic) & releases 2.3.2 / 2.3.1 / 2.3.0
            mk(
                "10123",
                "ARCH-123",
                "10001",
                "ARCH",
                "API gateway rate-limit policy review",
                "Standardize sliding-window rate limits at the edge gateway and respect Retry-After headers.",
                status_done(),
                itype("Task", false),
                prio("High"),
                Some(priya.clone()),
                Some(sam.clone()),
                &["security", "gateway"],
                &["2.3.1"],
                None,
                60,
                Vec::new(),
            ),
            mk(
                "10128",
                "ARCH-128",
                "10001",
                "ARCH",
                "Replay guard for duplicate webhooks",
                "Reject duplicate webhook deliveries using bounded idempotency window.",
                status_review(),
                itype("Bug", false),
                prio("High"),
                Some(mei.clone()),
                Some(priya.clone()),
                &["webhooks", "hotfix"],
                &["2.3.2"],
                None,
                75,
                Vec::new(),
            ),
            arch_118,
            // Platform & Integration projects
            plat_77,
            mk(
                "20010",
                "PLAT-10",
                "10002",
                "PLAT",
                "Upgrade Kubernetes cluster autoscaler and pod disruption budgets",
                "Ensure zero-downtime rolling upgrades across production worker pools with strict PodDisruptionBudget coverage.",
                status_prog(),
                itype("Task", false),
                prio("High"),
                Some(sam.clone()),
                Some(priya.clone()),
                &["kubernetes", "sre"],
                &["1.2.0"],
                None,
                200,
                Vec::new(),
            ),
            mk(
                "30042",
                "INT-42",
                "10003",
                "INT",
                "Implement Kafka consumer idempotency store",
                "Store processed event UUIDs with TTL in PostgreSQL to guarantee idempotent consumption after rebalance retries.",
                status_todo(),
                itype("Story", false),
                prio("High"),
                Some(priya.clone()),
                Some(mei.clone()),
                &["kafka", "idempotency"],
                &["1.0.0"],
                None,
                65,
                vec![IssueLink {
                    id: "lnk-2-rev".into(),
                    relation: "is blocked by".into(),
                    target_key: IssueKey::new("ARCH-124"),
                    target_summary: "Design event integration for the order lifecycle".into(),
                    target_status: Some("In Progress".into()),
                    link_type_id: None,
                    direction: None,
                }],
            ),
            // Across projects (#124): an ARCH story under a PLAT epic, and a PLAT task under
            // an ARCH epic. Updated long ago, so they come last in lists by update time.
            mk(
                "20005",
                "PLAT-5",
                "10002",
                "PLAT",
                "Shared database platform",
                "Run every team's PostgreSQL behind one pooled, monitored platform.",
                status_prog(),
                itype("Epic", false),
                prio("Medium"),
                Some(sam.clone()),
                Some(sam.clone()),
                &["postgres", "platform"],
                &[],
                None,
                9_000,
                Vec::new(),
            ),
            mk(
                "10150",
                "ARCH-150",
                "10001",
                "ARCH",
                "Move the outbox relay onto the shared connection pooler",
                "Point the relay at the platform pooler and drop the relay's own pool.",
                status_todo(),
                itype("Story", false),
                prio("Medium"),
                Some(mei.clone()),
                Some(sam.clone()),
                &["outbox", "postgres"],
                &[],
                Some("PLAT-5"),
                9_100,
                vec![IssueLink {
                    id: "lnk-7".into(),
                    relation: "relates to".into(),
                    target_key: IssueKey::new("PLAT-77"),
                    target_summary: "Connection pool exhaustion during failover".into(),
                    target_status: Some("In Progress".into()),
                    link_type_id: None,
                    direction: None,
                }],
            ),
            mk(
                "20012",
                "PLAT-12",
                "10002",
                "PLAT",
                "Provision the order events topic on the shared cluster",
                "Create the topic with the partition count and retention the order event platform needs.",
                status_todo(),
                itype("Task", false),
                prio("Medium"),
                Some(sam.clone()),
                Some(priya.clone()),
                &["kafka", "platform"],
                &[],
                Some("ARCH-125"),
                9_200,
                Vec::new(),
            ),
        ];

        let active = issues_created() + Duration::days(7);
        let mut comments = BTreeMap::new();
        comments.insert(
            "10124".to_owned(),
            vec![
                Comment {
                    id: CommentId::new("c-1001"),
                    issue_id: IssueId::new("10124"),
                    author: mei.clone(),
                    body_adf: AdfDocument::from_plain_text(
                        "Benchmarked SKIP LOCKED on staging: eliminated lock wait spikes completely under 4,000 events/sec.",
                    )
                    .into_value(),
                    created_at: active - Duration::days(2),
                    updated_at: active - Duration::days(2),
                    fetched_at: now,
                },
                Comment {
                    id: CommentId::new("c-1002"),
                    issue_id: IssueId::new("10124"),
                    author: tom.clone(),
                    body_adf: AdfDocument::from_plain_text(
                        "Confirmed dead-letter topic alerts are wired to PagerDuty. Ready for final sign-off once INT-42 merges.",
                    )
                    .into_value(),
                    created_at: active - Duration::hours(4),
                    updated_at: active - Duration::hours(4),
                    fetched_at: now,
                },
            ],
        );
        comments.insert(
            "10119".to_owned(),
            vec![Comment {
                id: CommentId::new("c-1005"),
                issue_id: IssueId::new("10119"),
                author: mei.clone(),
                body_adf: AdfDocument::from_plain_text(
                    "Captured pg_locks during the soak test. The relay and the cleanup job take row locks in opposite order, a classic deadlock once both run in the same second. Ordering the cleanup by id should fix it; I will pair with Tom tomorrow.",
                )
                .into_value(),
                created_at: active - Duration::days(1),
                updated_at: active - Duration::days(1),
                fetched_at: now,
            }],
        );
        comments.insert(
            "10118".to_owned(),
            vec![Comment {
                id: CommentId::new("c-1003"),
                issue_id: IssueId::new("10118"),
                author: tom.clone(),
                body_adf: AdfDocument::from_plain_text(
                    "Root cause was out-of-order row locking between order_items and inventory_ledger causing PostgreSQL deadlock 40P01.",
                )
                .into_value(),
                created_at: active - Duration::hours(8),
                updated_at: active - Duration::hours(8),
                fetched_at: now,
            }],
        );
        comments.insert(
            "20077".to_owned(),
            vec![Comment {
                id: CommentId::new("c-1006"),
                issue_id: IssueId::new("20077"),
                author: tom.clone(),
                body_adf: AdfDocument::from_plain_text(
                    "Looked again: this is not a deadlock — the pool never returns connections after the primary flips, so callers queue until timeout.",
                )
                .into_value(),
                created_at: active - Duration::days(5),
                updated_at: active - Duration::days(5),
                fetched_at: now,
            }],
        );

        let mut history = BTreeMap::new();
        history.insert(
            "10124".to_owned(),
            vec![
                HistoryEntry {
                    id: "h-1".into(),
                    author: Some(mei.clone()),
                    created_at: active - Duration::days(3),
                    items: vec![HistoryItem {
                        field: "status".into(),
                        field_id: Some("status".into()),
                        from_string: Some("To Do".into()),
                        to_string: Some("In Progress".into()),
                        from: None,
                        to: None,
                    }],
                },
                HistoryEntry {
                    id: "h-2".into(),
                    author: Some(priya.clone()),
                    created_at: active - Duration::days(1),
                    items: vec![HistoryItem {
                        field: "priority".into(),
                        field_id: Some("priority".into()),
                        from_string: Some("Medium".into()),
                        to_string: Some("High".into()),
                        from: None,
                        to: None,
                    }],
                },
            ],
        );

        Self {
            state: RwLock::new(DemoState {
                me: UserIdentity {
                    account_id: priya.account_id.clone(),
                    display_name: priya.display_name.clone(),
                    email_address: priya.email_address.clone(),
                    active: true,
                    avatar_url: None,
                },
                users: vec![priya, mei, tom, sam],
                projects,
                versions,
                issues,
                comments,
                history,
                next_comment_seq: 2000,
                next_issue_seq: 150,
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

    async fn versions(&self, project_key: &ProjectKey) -> Result<Vec<ProjectVersion>, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        Ok(g.versions
            .iter()
            .filter(|v| &v.project_key == project_key)
            .cloned()
            .collect())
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
                if let Some(proj) = extract_clause_value(&jql_lower, "project =")
                    && !issue.project_key.as_str().eq_ignore_ascii_case(&proj)
                {
                    return false;
                }
                if let Some(proj) = extract_clause_value(&jql_lower, "project !=")
                    && issue.project_key.as_str().eq_ignore_ascii_case(&proj)
                {
                    return false;
                }
                if let Some(keys) = extract_clause_list(&jql_lower, "key in (")
                    && !keys.contains(&issue.key.as_str().to_lowercase())
                {
                    return false;
                }
                if let Some(parents) = extract_clause_list(&jql_lower, "parent in (") {
                    let parent = issue.parent_key.as_ref().map(|p| p.as_str().to_lowercase());
                    if !parent.is_some_and(|p| parents.contains(&p)) {
                        return false;
                    }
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
                if jql_lower.contains("assignee is empty") && issue.assignee.is_some() {
                    return false;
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
                if let Some(it) = extract_clause_value(&jql_lower, "issuetype =")
                    && !issue.issue_type.name.eq_ignore_ascii_case(&it)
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

        sort_demo_results(&mut matched, &jql_lower);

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

    async fn issues_by_keys(&self, keys: &[IssueKey]) -> Result<KeyedIssues, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let now = Utc::now();
        let issues = keys
            .iter()
            .filter_map(|key| Self::find_issue_index(&g.issues, key.as_str()))
            .map(|idx| Issue {
                fetched_at: now,
                ..g.issues[idx].clone()
            })
            .collect();
        Ok(KeyedIssues {
            issues,
            unanswered: 0,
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
                    allowed_options: Vec::new(),
                    schema_system: None,
                    schema_custom: None,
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
                field_id: Some("summary".into()),
                from_string: Some(issue.summary.clone()),
                to_string: Some(summary.clone()),
                from: None,
                to: None,
            });
            issue.summary = summary;
        }
        if let Some(desc) = patch.description_adf {
            issue.description_adf = Some(desc);
            history_items.push(HistoryItem {
                field: "description".into(),
                field_id: Some("description".into()),
                from_string: None,
                to_string: Some("Updated description".into()),
                from: None,
                to: None,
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
                field_id: Some("priority".into()),
                from_string: old,
                to_string: Some(prio),
                from: None,
                to: None,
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
                field_id: Some("assignee".into()),
                from_string: old,
                to_string: issue.assignee.as_ref().map(|a| a.display_name.clone()),
                from: None,
                to: None,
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
                has_screen: true,
                fields: BTreeMap::from([(
                    "customfield_10060".to_owned(),
                    FieldMeta {
                        schema_type: Some("option".into()),
                        schema_custom: Some(
                            "com.atlassian.jira.plugin.system.customfieldtypes:select".into(),
                        ),
                        ..required_choice(
                            "customfield_10060",
                            "Review team",
                            &[
                                ("10600", "Platform"),
                                ("10601", "Security"),
                                ("10602", "Design"),
                            ],
                        )
                    },
                )]),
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
                        schema_type: Some("resolution".into()),
                        schema_system: Some("resolution".into()),
                        ..required_choice(
                            "resolution",
                            "Resolution",
                            &[
                                ("10000", "Done"),
                                ("10001", "Won't Do"),
                                ("10002", "Duplicate"),
                            ],
                        )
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
            if let Some(value) = request.fields.get(&req_field.key)
                && !is_allowed_choice(req_field, value)
            {
                return Err(JiraError::Validation {
                    message: format!("Invalid field value for transition '{}'", target.name),
                    field_errors: BTreeMap::from([(
                        req_field.key.clone(),
                        format!("Not an allowed value for {}", req_field.name),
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
                    field_id: Some("status".into()),
                    from_string: Some(old_status),
                    to_string: Some(target.to_status.name),
                    from: None,
                    to: None,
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

    async fn changelog(&self, id_or_key: &str) -> Result<IssueHistory, JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let idx = Self::find_issue_index(&g.issues, id_or_key)
            .ok_or_else(|| JiraError::NotFound(id_or_key.to_owned()))?;
        let iid = g.issues[idx].id.as_str();
        Ok(IssueHistory {
            entries: g.history.get(iid).cloned().unwrap_or_default(),
            complete: true,
        })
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

    async fn search_assignable_users(
        &self,
        project_key: &ProjectKey,
        query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError> {
        self.assignable_users(project_key, query).await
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
        let issue_type = match &request.issue_type_id {
            Some(id) => demo_issue_types()
                .into_iter()
                .find(|t| &t.id == id)
                .ok_or_else(|| JiraError::Validation {
                    message: "Unknown issue type".into(),
                    field_errors: BTreeMap::from([(
                        "issuetype".to_owned(),
                        "Not an issue type of this project".to_owned(),
                    )]),
                })?,
            None => IssueType {
                id: request.issue_type_name.to_lowercase(),
                hierarchy_level: Some(demo_hierarchy_level(&request.issue_type_name, false)),
                name: request.issue_type_name.clone(),
                subtask: false,
            },
        };
        let mut g = self
            .state
            .write()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        check_demo_parent(&g.issues, &request, &issue_type)?;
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
            issue_type,
            priority: request.priority_name.map(|n| Priority {
                id: n.to_lowercase(),
                name: n,
                icon_url: None,
            }),
            assignee: None,
            reporter: g.users.first().cloned(),
            labels: request.labels,
            fix_versions: Vec::new(),
            parent_key: request.parent_key,
            due_date: None,
            created_at: now,
            updated_at: now,
            fetched_at: now,
            custom_fields: request.fields,
            links: Vec::new(),
            comment_count: 0,
        };
        g.issues.insert(0, issue.clone());
        Ok(issue)
    }

    async fn create_issue_types(
        &self,
        project: &ProjectKey,
    ) -> Result<Vec<CreateIssueType>, JiraError> {
        self.require_project(project)?;
        Ok(demo_issue_types()
            .into_iter()
            .map(|t| CreateIssueType {
                id: t.id,
                name: t.name,
                subtask: t.subtask,
                hierarchy_level: t.hierarchy_level,
            })
            .collect())
    }

    async fn create_fields(
        &self,
        project: &ProjectKey,
        issue_type_id: &str,
    ) -> Result<Vec<FieldMeta>, JiraError> {
        self.require_project(project)?;
        if !demo_issue_types().iter().any(|t| t.id == issue_type_id) {
            return Err(JiraError::NotFound(format!("issue type {issue_type_id}")));
        }
        let field = |key: &str, name: &str, required: bool, schema_type: &str| FieldMeta {
            key: key.to_owned(),
            name: name.to_owned(),
            required,
            schema_type: Some(schema_type.to_owned()),
            allowed_values: Vec::new(),
            allowed_options: Vec::new(),
            schema_system: Some(key.to_owned()),
            schema_custom: None,
        };
        let mut priority = field("priority", "Priority", issue_type_id == "bug", "priority");
        priority.allowed_values = ["Highest", "High", "Medium", "Low", "Lowest"]
            .map(String::from)
            .to_vec();
        Ok(vec![
            field("project", "Project", true, "project"),
            field("issuetype", "Issue type", true, "issuetype"),
            field("summary", "Summary", true, "string"),
            field("description", "Description", false, "string"),
            field("parent", "Parent", issue_type_id == "sub-task", "issuelink"),
            priority,
            field("labels", "Labels", false, "array"),
        ])
    }

    async fn can_create_issues(&self, project: &ProjectKey) -> Result<bool, JiraError> {
        self.require_project(project)?;
        Ok(true)
    }

    async fn link_types(&self) -> Result<Vec<IssueLinkType>, JiraError> {
        Ok(demo_link_types())
    }

    async fn link_issues(&self, link: &NewIssueLink) -> Result<(), JiraError> {
        if link.issue_key == link.other_key {
            return Err(JiraError::Validation {
                message: "An issue cannot be linked to itself".into(),
                field_errors: BTreeMap::new(),
            });
        }
        let link_type = demo_link_types()
            .into_iter()
            .find(|t| t.id == link.link_type.id)
            .ok_or_else(|| JiraError::NotFound(format!("link type {}", link.link_type.id)))?;
        let mut g = self
            .state
            .write()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        let position = |key: &IssueKey| g.issues.iter().position(|i| &i.key == key);
        let (Some(at), Some(other_at)) = (position(&link.issue_key), position(&link.other_key))
        else {
            return Err(JiraError::NotFound(format!(
                "the link from {} to {}",
                link.issue_key, link.other_key
            )));
        };
        // Jira reports a link asked for again as made, and keeps one.
        if link.found_in(&g.issues[at].links) == LinkFound::AsAsked {
            return Ok(());
        }
        let back = match link.direction {
            LinkDirection::Outward => LinkDirection::Inward,
            LinkDirection::Inward => LinkDirection::Outward,
        };
        let id = format!("lnk-{}-{}-{}", link_type.id, link.issue_key, link.other_key);
        let listed = |to: &Issue, direction| IssueLink {
            id: id.clone(),
            relation: match direction {
                LinkDirection::Outward => link_type.outward.clone(),
                LinkDirection::Inward => link_type.inward.clone(),
            },
            target_key: to.key.clone(),
            target_summary: to.summary.clone(),
            target_status: Some(to.status.name.clone()),
            link_type_id: Some(link_type.id.clone()),
            direction: Some(direction),
        };
        let here = listed(&g.issues[other_at], link.direction);
        let there = listed(&g.issues[at], back);
        g.issues[at].links.push(here);
        g.issues[other_at].links.push(there);
        Ok(())
    }

    async fn can_link_issues(&self, project: &ProjectKey) -> Result<bool, JiraError> {
        self.require_project(project)?;
        Ok(true)
    }

    async fn boards(&self, project: &ProjectKey) -> Result<Vec<Board>, JiraError> {
        self.require_project(project)?;
        Ok(match project.as_str() {
            "ARCH" => vec![
                Board {
                    id: 84,
                    name: "Architecture backlog".into(),
                },
                Board {
                    id: 92,
                    name: "Architecture sprint".into(),
                },
            ],
            _ => Vec::new(),
        })
    }
}

/// The link types the demo site offers.
fn demo_link_types() -> Vec<IssueLinkType> {
    [
        ("10000", "Blocks", "is blocked by", "blocks"),
        ("10001", "Duplicate", "is duplicated by", "duplicates"),
        ("10003", "Relates", "relates to", "relates to"),
    ]
    .into_iter()
    .map(|(id, name, inward, outward)| IssueLinkType {
        id: id.into(),
        name: name.into(),
        inward: inward.into(),
        outward: outward.into(),
    })
    .collect()
}

impl DemoJiraGateway {
    /// Refuses a project the demo does not have, as Jira answers 404.
    fn require_project(&self, project: &ProjectKey) -> Result<(), JiraError> {
        let g = self
            .state
            .read()
            .map_err(|_| JiraError::Internal("demo lock".into()))?;
        if g.projects.iter().any(|p| &p.key == project) {
            Ok(())
        } else {
            Err(JiraError::NotFound(project.as_str().to_owned()))
        }
    }
}

/// The issue types the demo's projects offer, with the ids and levels its seeded issues use.
/// Refuses a new issue whose parent Jira would refuse: a sub-task needs one, and a parent
/// must be in the same project, one hierarchy level up.
fn check_demo_parent(
    issues: &[Issue],
    request: &CreateIssueRequest,
    issue_type: &IssueType,
) -> Result<(), JiraError> {
    let refuse = |why: &str| JiraError::Validation {
        message: "The parent cannot hold this issue".into(),
        field_errors: BTreeMap::from([("parent".to_owned(), why.to_owned())]),
    };
    let Some(parent_key) = &request.parent_key else {
        return if issue_type.subtask {
            Err(refuse("A sub-task needs a parent"))
        } else {
            Ok(())
        };
    };
    let parent = issues
        .iter()
        .find(|i| &i.key == parent_key && i.project_key == request.project_key)
        .ok_or_else(|| refuse("Not an issue of this project"))?;
    let level = |t: &IssueType| t.hierarchy_level.unwrap_or(if t.subtask { -1 } else { 0 });
    if level(&parent.issue_type) != level(issue_type) + 1 {
        return Err(refuse(&format!(
            "A {} cannot be created under a {}",
            issue_type.name, parent.issue_type.name
        )));
    }
    Ok(())
}

fn demo_issue_types() -> Vec<IssueType> {
    [
        ("Epic", false),
        ("Story", false),
        ("Task", false),
        ("Bug", false),
        ("Sub-task", true),
    ]
    .into_iter()
    .map(|(name, subtask)| IssueType {
        id: name.to_lowercase(),
        name: name.to_owned(),
        subtask,
        hierarchy_level: Some(demo_hierarchy_level(name, subtask)),
    })
    .collect()
}

/// The hierarchy level Jira gives the demo's issue types: 1 for epics, -1 for sub-tasks and
/// 0 for the rest.
fn demo_hierarchy_level(type_name: &str, subtask: bool) -> i32 {
    if subtask {
        -1
    } else if type_name.eq_ignore_ascii_case("epic") {
        1
    } else {
        0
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

/// Orders `issues` by the first field of the `ORDER BY` in lower-cased `jql_lower`, as Jira
/// would, with the key breaking ties; most recently updated first when there is none. Status
/// follows the demo's status IDs, standing in for a site's workflow order, and priority and
/// issue type the order Jira's administrators would give them.
fn sort_demo_results(issues: &mut [Issue], jql_lower: &str) {
    use std::cmp::Ordering;

    let mut terms = jql_lower
        .rfind("order by ")
        .map(|idx| &jql_lower[idx + "order by ".len()..])
        .and_then(|order| order.split(',').next())
        .unwrap_or("updated desc")
        .split_whitespace();
    let field = terms.next().unwrap_or("updated").to_owned();
    let descending = terms.next() == Some("desc");

    let key_order = |a: &Issue, b: &Issue| {
        let number = |i: &Issue| -> u64 {
            i.key
                .as_str()
                .rsplit('-')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        };
        a.project_key
            .as_str()
            .cmp(b.project_key.as_str())
            .then(number(a).cmp(&number(b)))
    };
    let rank = |names: &[&str], name: &str| {
        names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .unwrap_or(names.len())
    };
    let priority_rank = |i: &Issue| {
        // Lowest first, so that descending lists the highest priority first.
        let names = ["Lowest", "Low", "Medium", "High", "Highest"];
        i.priority.as_ref().map(|p| rank(&names, &p.name))
    };
    let type_rank = |i: &Issue| {
        rank(
            &["Epic", "Story", "Task", "Bug", "Sub-task"],
            &i.issue_type.name,
        )
    };
    let status_rank = |i: &Issue| i.status.id.as_str().parse::<u64>().unwrap_or(u64::MAX);
    let assignee = |i: &Issue| i.assignee.as_ref().map(|a| a.display_name.to_lowercase());
    // Missing values sort after every value, as Jira lists them last in ascending order.
    fn missing_last<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }

    issues.sort_by(|a, b| {
        let by_field = match field.as_str() {
            "key" => key_order(a, b),
            "summary" => a.summary.to_lowercase().cmp(&b.summary.to_lowercase()),
            "status" => status_rank(a).cmp(&status_rank(b)),
            "priority" => missing_last(priority_rank(a), priority_rank(b)),
            "issuetype" | "type" => type_rank(a).cmp(&type_rank(b)),
            "assignee" => missing_last(assignee(a), assignee(b)),
            "created" => a.created_at.cmp(&b.created_at),
            _ => a.updated_at.cmp(&b.updated_at),
        };
        let by_field = if descending {
            by_field.reverse()
        } else {
            by_field
        };
        by_field.then_with(|| key_order(a, b))
    });
}

/// The values of a list clause such as `key in (` in lower-cased JQL, quoted or bare, up to
/// its closing bracket.
fn extract_clause_list(jql_lower: &str, prefix: &str) -> Option<Vec<String>> {
    let idx = jql_lower.find(prefix)?;
    let rest = &jql_lower[idx + prefix.len()..];
    let end = rest.find(')')?;
    Some(
        rest[..end]
            .split(',')
            .map(|v| v.trim().trim_matches('"').to_owned())
            .filter(|v| !v.is_empty())
            .collect(),
    )
}

/// A required transition field whose allowed values are the `(id, name)` pairs in `options`.
fn required_choice(key: &str, name: &str, options: &[(&str, &str)]) -> FieldMeta {
    FieldMeta {
        key: key.into(),
        name: name.into(),
        required: true,
        schema_type: None,
        allowed_values: options.iter().map(|(_, n)| (*n).to_owned()).collect(),
        allowed_options: options
            .iter()
            .map(|(id, n)| AllowedValue {
                id: (*id).to_owned(),
                name: (*n).to_owned(),
            })
            .collect(),
        schema_system: None,
        schema_custom: None,
    }
}

/// Whether `value` names one of `field`'s allowed values, as Jira accepts them: by `id`, or by
/// `name` or `value`. Fields without allowed values accept anything.
fn is_allowed_choice(field: &FieldMeta, value: &serde_json::Value) -> bool {
    if field.allowed_options.is_empty() {
        return true;
    }
    let matches = |v: &serde_json::Value| {
        let by = |attr: &str| v.get(attr).and_then(serde_json::Value::as_str);
        field.allowed_options.iter().any(|o| {
            by("id") == Some(o.id.as_str())
                || by("name") == Some(o.name.as_str())
                || by("value") == Some(o.name.as_str())
        })
    };
    match value.as_array() {
        Some(items) => !items.is_empty() && items.iter().all(matches),
        None => matches(value),
    }
}

/// A few synthetic notifications for the demo workspace, so the panel can be tried without
/// a Jira site. They name demo issues and people, and are dated just before `now`.
pub fn demo_notifications(now: chrono::DateTime<Utc>) -> Vec<IssueNotification> {
    let notification = |key: &str,
                        summary: &str,
                        kinds: &[NotificationKind],
                        (actor, name): (&str, &str),
                        detail: Option<&str>,
                        minutes_ago: i64| IssueNotification {
        issue_key: IssueKey::new(key),
        summary: summary.into(),
        kinds: kinds.iter().copied().collect(),
        actor_account_id: Some(UserAccountId::new(actor)),
        actor_name: Some(name.into()),
        detail: detail.map(str::to_owned),
        changed_at: now - chrono::Duration::minutes(minutes_ago),
        read_at: None,
        updated_since_read: false,
        sources: for_you_only(),
    };
    vec![
        notification(
            "ARCH-119",
            "Deadlock in outbox relay under load",
            &[NotificationKind::Assigned, NotificationKind::Mentioned],
            ("demo:mei", "Mei Lin"),
            None,
            4,
        ),
        notification(
            "ARCH-124",
            "Design event integration for the order lifecycle",
            &[NotificationKind::Commented],
            ("demo:priya", "Priya Nair"),
            None,
            18,
        ),
        notification(
            "ARCH-116",
            "GraphQL federation rollout",
            &[NotificationKind::StatusChanged],
            ("demo:tom", "Tom Okafor"),
            Some("Status: To Do → In Progress"),
            65,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Each demo notification names an issue the demo workspace has, by its summary.
    #[tokio::test]
    async fn demo_notifications_name_demo_issues() {
        let demo = DemoJiraGateway::seeded();
        for n in demo_notifications(Utc::now()) {
            let issue = demo
                .issue(n.issue_key.as_str())
                .await
                .expect("a demo issue");
            assert_eq!(issue.summary, n.summary, "{}", n.issue_key);
        }
    }

    fn all_issues_query(jql: &str) -> IssueQuery {
        let mut q = IssueQuery::for_jql(jql);
        q.max_results = 1_000;
        q
    }

    #[tokio::test]
    async fn search_paginates_with_offset_tokens_without_gaps_or_duplicates() {
        let gw = DemoJiraGateway::seeded();
        let mut query = IssueQuery::for_jql("project = ARCH");
        query.max_results = 2;
        let mut seen = BTreeSet::new();
        let mut pages = 0;
        let total = loop {
            let page = gw.search(query.clone()).await.expect("page");
            pages += 1;
            assert_eq!(page.source, DataSource::DemoSeed);
            for issue in &page.issues {
                assert!(seen.insert(issue.key.clone()), "duplicate {}", issue.key);
            }
            if page.is_last {
                assert!(page.next_page_token.is_none());
                break page.total_approx.expect("total") as usize;
            }
            query.next_page_token = page.next_page_token;
            assert!(query.next_page_token.is_some());
        };
        assert_eq!(seen.len(), total);
        assert!(pages > 1, "expected several pages of two");
    }

    #[tokio::test]
    async fn search_applies_supported_jql_filters() {
        let gw = DemoJiraGateway::seeded();
        let me = gw.myself().await.expect("me");

        let mine = gw
            .search(all_issues_query(
                "assignee = currentUser() ORDER BY updated DESC",
            ))
            .await
            .expect("mine");
        assert!(!mine.issues.is_empty());
        assert!(
            mine.issues
                .iter()
                .all(|i| i.assignee.as_ref().map(|a| &a.account_id) == Some(&me.account_id))
        );

        let open = gw
            .search(all_issues_query("statusCategory != Done"))
            .await
            .expect("open");
        assert!(
            open.issues
                .iter()
                .all(|i| i.status.category != StatusCategory::Done)
        );

        let in_progress = gw
            .search(all_issues_query(
                "project = ARCH AND status = \"In Progress\"",
            ))
            .await
            .expect("in progress");
        assert!(!in_progress.issues.is_empty());
        assert!(
            in_progress
                .issues
                .iter()
                .all(|i| { i.status.name == "In Progress" && i.project_key.as_str() == "ARCH" })
        );

        let epics = gw
            .search(all_issues_query("issuetype = Epic"))
            .await
            .expect("epics");
        assert!(!epics.issues.is_empty());
        assert!(epics.issues.iter().all(|i| i.issue_type.name == "Epic"));

        let text = gw
            .search(all_issues_query("text ~ \"order lifecycle\""))
            .await
            .expect("text");
        assert!(text.issues.iter().any(|i| i.key.as_str() == "ARCH-124"));

        let none = gw
            .search(all_issues_query("project = NOPE"))
            .await
            .expect("none");
        assert!(none.issues.is_empty() && none.is_last);
    }

    /// The Assignee chip (#5) can be tried in the demo: ARCH has issues assigned to the demo
    /// user, to others and to nobody, and PLAT has none of the demo user's, for the empty list.
    #[tokio::test]
    async fn the_demo_lists_issues_by_assignee() {
        let gw = DemoJiraGateway::seeded();
        let me = gw.myself().await.expect("me").account_id;
        let search = async |jql: &str| -> Vec<Issue> {
            gw.search(all_issues_query(jql))
                .await
                .expect("search")
                .issues
        };
        let keys = |issues: &[Issue]| -> std::collections::BTreeSet<String> {
            issues.iter().map(|i| i.key.as_str().to_owned()).collect()
        };

        let arch = search("project = \"ARCH\"").await;
        let assigned_to = |i: &Issue| i.assignee.as_ref().map(|a| a.account_id.clone());
        assert!(arch.iter().any(|i| assigned_to(i) == Some(me.clone())));
        assert!(arch.iter().any(|i| assigned_to(i).is_some_and(|a| a != me)));
        let nobody: Vec<Issue> = arch
            .iter()
            .filter(|i| i.assignee.is_none())
            .cloned()
            .collect();
        assert!(!nobody.is_empty());

        let unassigned = search("project = \"ARCH\" AND assignee IS EMPTY").await;
        assert_eq!(keys(&unassigned), keys(&nobody));

        let plat_mine = search("project = \"PLAT\" AND assignee = currentUser()").await;
        assert!(plat_mine.is_empty(), "{:?}", keys(&plat_mine));
        assert!(!search("project = \"PLAT\"").await.is_empty());
    }

    /// The demo orders results by the JQL's first `ORDER BY` field, as Jira does, so sorting the
    /// issue list can be seen and tested in the demo workspace (#4).
    #[tokio::test]
    async fn search_orders_by_the_first_order_by_field() {
        let gw = DemoJiraGateway::seeded();
        let sorted = async |order: &str| -> Vec<Issue> {
            gw.search(all_issues_query(&format!(
                "project = ARCH ORDER BY {order}"
            )))
            .await
            .expect("sorted")
            .issues
        };
        let is_ordered = |issues: &[Issue], rank: &dyn Fn(&Issue) -> (i64, String)| {
            issues.windows(2).all(|w| rank(&w[0]) <= rank(&w[1]))
        };
        let key_number = |i: &Issue| -> i64 {
            i.key
                .as_str()
                .rsplit('-')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        };

        let by_key = sorted("key ASC").await;
        assert!(by_key.len() > 3);
        assert!(is_ordered(&by_key, &|i| (key_number(i), String::new())));
        let by_key_desc = sorted("key DESC").await;
        assert!(is_ordered(&by_key_desc, &|i| (
            -key_number(i),
            String::new()
        )));

        let by_summary = sorted("summary ASC, key ASC").await;
        assert!(is_ordered(&by_summary, &|i| (0, i.summary.to_lowercase())));

        // Status in its workflow order, which the demo's status IDs follow.
        let status_rank = |i: &Issue| i.status.id.as_str().parse::<i64>().unwrap_or(0);
        let by_status = sorted("status ASC, key ASC").await;
        assert!(is_ordered(&by_status, &|i| (status_rank(i), String::new())));
        assert_ne!(
            by_status.first().map(|i| &i.status.name),
            by_status.last().map(|i| &i.status.name)
        );

        // Priority DESC lists the highest priority first.
        let by_priority = sorted("priority DESC, key ASC").await;
        assert_eq!(
            by_priority
                .first()
                .and_then(|i| i.priority.as_ref())
                .map(|p| p.name.as_str()),
            Some("Highest")
        );
        let by_priority_asc = sorted("priority ASC, key ASC").await;
        assert_ne!(
            by_priority_asc
                .first()
                .and_then(|i| i.priority.as_ref())
                .map(|p| p.name.as_str()),
            Some("Highest")
        );

        let by_type = sorted("issuetype ASC, key ASC").await;
        assert_eq!(
            by_type.first().map(|i| i.issue_type.name.as_str()),
            Some("Epic")
        );

        // Assignees by name, unassigned last when ascending and first when descending.
        let by_assignee = sorted("assignee ASC, key ASC").await;
        let name = |i: &Issue| i.assignee.as_ref().map(|a| a.display_name.to_lowercase());
        assert!(is_ordered(&by_assignee, &|i| match name(i) {
            Some(n) => (0, n),
            None => (1, String::new()),
        }));
        let by_assignee_desc = sorted("assignee DESC, key ASC").await;
        assert!(
            by_assignee_desc
                .first()
                .is_some_and(|i| i.assignee.is_none())
        );

        // Ties are broken by the key, ascending.
        let ties = by_summary
            .windows(2)
            .filter(|w| w[0].summary.to_lowercase() == w[1].summary.to_lowercase());
        assert!(
            ties.into_iter()
                .all(|w| key_number(&w[0]) < key_number(&w[1]))
        );
    }

    /// Later pages carry on in the same order, so "Load next page" keeps a sorted list sorted.
    #[tokio::test]
    async fn sorted_pages_continue_in_order() {
        let gw = DemoJiraGateway::seeded();
        let mut query = IssueQuery::for_jql("project = ARCH ORDER BY summary DESC, key ASC");
        query.max_results = 3;
        let mut summaries = Vec::new();
        loop {
            let page = gw.search(query.clone()).await.expect("page");
            summaries.extend(page.issues.iter().map(|i| i.summary.to_lowercase()));
            if page.is_last {
                break;
            }
            query.next_page_token = page.next_page_token;
        }
        assert!(summaries.len() > 6);
        let mut expected = summaries.clone();
        expected.sort_by(|a, b| b.cmp(a));
        assert_eq!(summaries, expected);
    }

    /// Reading by key answers as Jira's bulk fetch does: an unknown key is left out, without
    /// failing the read (#141).
    #[tokio::test]
    async fn issues_by_keys_leaves_out_keys_it_does_not_have() {
        let gw = DemoJiraGateway::seeded();

        let read = gw
            .issues_by_keys(&[
                IssueKey::new("PLAT-5"),
                IssueKey::new("NOPE-1"),
                IssueKey::new("arch-125"),
            ])
            .await
            .expect("read");

        let keys: Vec<&str> = read.issues.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, vec!["PLAT-5", "ARCH-125"]);
        assert_eq!(read.unanswered, 0);
    }

    #[tokio::test]
    async fn search_finds_issues_by_key_and_by_parent_outside_a_project() {
        let gw = DemoJiraGateway::seeded();
        let keys = |page: IssuePage| -> BTreeSet<String> {
            page.issues
                .into_iter()
                .map(|i| i.key.as_str().to_owned())
                .collect()
        };

        let by_key = gw
            .search(all_issues_query(
                "key in (\"PLAT-5\", \"ARCH-125\", \"NOPE-1\") ORDER BY updated DESC, key ASC",
            ))
            .await
            .expect("by key");
        assert_eq!(
            keys(by_key),
            BTreeSet::from(["ARCH-125".to_owned(), "PLAT-5".to_owned()]),
            "an unknown key is left out"
        );

        let children = gw
            .search(all_issues_query(
                "parent in (\"ARCH-125\", \"ARCH-116\") AND project != \"ARCH\" ORDER BY key ASC",
            ))
            .await
            .expect("children");
        assert_eq!(keys(children), BTreeSet::from(["PLAT-12".to_owned()]));
    }

    #[tokio::test]
    async fn the_demo_has_a_parent_and_a_child_in_another_project() {
        let gw = DemoJiraGateway::seeded();
        let arch_150 = gw.issue("ARCH-150").await.expect("ARCH-150");
        assert_eq!(arch_150.parent_key, Some(IssueKey::new("PLAT-5")));
        let plat_5 = gw.issue("PLAT-5").await.expect("PLAT-5");
        assert!(plat_5.issue_type.is_epic());
        let plat_12 = gw.issue("PLAT-12").await.expect("PLAT-12");
        assert_eq!(plat_12.parent_key, Some(IssueKey::new("ARCH-125")));
        assert!(
            arch_150
                .links
                .iter()
                .any(|l| l.relation == "relates to" && l.target_key.as_str() == "PLAT-77"),
            "a link of a type other than blocks"
        );
    }

    #[tokio::test]
    async fn issue_lookup_accepts_id_or_case_insensitive_key() {
        let gw = DemoJiraGateway::seeded();
        let by_key = gw.issue("arch-124").await.expect("by key");
        assert_eq!(by_key.key.as_str(), "ARCH-124");
        let by_id = gw.issue(by_key.id.as_str()).await.expect("by id");
        assert_eq!(by_id.key, by_key.key);
        assert!(matches!(
            gw.issue("ARCH-99999").await,
            Err(JiraError::NotFound(_))
        ));
        assert!(matches!(
            gw.edit_meta("ARCH-99999").await,
            Err(JiraError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn issue_types_carry_jiras_hierarchy_levels() {
        let gw = DemoJiraGateway::seeded();
        let all = gw
            .search(all_issues_query("project = ARCH"))
            .await
            .expect("issues");
        assert!(!all.issues.is_empty());
        for issue in &all.issues {
            let t = &issue.issue_type;
            let expected = match t.name.as_str() {
                "Epic" => 1,
                _ if t.subtask => -1,
                _ => 0,
            };
            assert_eq!(t.hierarchy_level, Some(expected), "{}", issue.key);
        }

        let created = gw
            .create_issue(CreateIssueRequest {
                project_key: ProjectKey::new("ARCH"),
                issue_type_name: "Epic".into(),
                issue_type_id: None,
                parent_key: None,
                summary: "Synthetic epic".into(),
                description_adf: None,
                priority_name: None,
                labels: Vec::new(),
                fields: BTreeMap::new(),
            })
            .await
            .expect("created");
        assert_eq!(created.issue_type.hierarchy_level, Some(1));
    }

    #[tokio::test]
    async fn edit_meta_exposes_required_summary_and_priority_values() {
        let gw = DemoJiraGateway::seeded();
        let meta = gw.edit_meta("ARCH-124").await.expect("meta");
        assert!(meta.fields["summary"].required);
        assert!(!meta.fields["labels"].required);
        assert!(
            meta.fields["priority"]
                .allowed_values
                .contains(&"Highest".to_owned())
        );
    }

    #[tokio::test]
    async fn transitions_exclude_current_status_and_enforce_required_fields() {
        let gw = DemoJiraGateway::seeded();
        let issue = gw.issue("ARCH-124").await.expect("issue");
        let transitions = gw.transitions("ARCH-124").await.expect("transitions");
        assert!(
            transitions
                .iter()
                .all(|t| t.to_status.name != issue.status.name)
        );
        let done = transitions
            .iter()
            .find(|t| t.id.as_str() == "31")
            .expect("done transition");
        assert_eq!(done.required_fields()[0].key, "resolution");

        // A transition to the current status is not offered, so it is rejected.
        let current = gw
            .transition(
                "ARCH-124",
                TransitionRequest {
                    transition_id: TransitionId::new("21"),
                    fields: BTreeMap::new(),
                    comment_adf: None,
                },
            )
            .await;
        assert!(matches!(current, Err(JiraError::Validation { .. })));

        match gw
            .transition(
                "ARCH-124",
                TransitionRequest {
                    transition_id: TransitionId::new("31"),
                    fields: BTreeMap::new(),
                    comment_adf: None,
                },
            )
            .await
        {
            Err(JiraError::Validation { field_errors, .. }) => {
                assert!(field_errors.contains_key("resolution"));
            }
            other => panic!("expected validation error, got {other:?}"),
        }
        assert_eq!(
            gw.issue("ARCH-124").await.expect("issue").status.name,
            issue.status.name,
            "a rejected transition must not change status"
        );

        gw.transition(
            "ARCH-124",
            TransitionRequest {
                transition_id: TransitionId::new("31"),
                fields: BTreeMap::from([("resolution".into(), json!({ "name": "Done" }))]),
                comment_adf: None,
            },
        )
        .await
        .expect("done");
        assert_eq!(
            gw.issue("ARCH-124").await.expect("issue").status.category,
            StatusCategory::Done
        );
        let history = gw.changelog("ARCH-124").await.expect("history");
        assert!(history.entries.iter().any(|h| {
            h.items
                .iter()
                .any(|i| i.field == "status" && i.to_string.as_deref() == Some("Done"))
        }));
    }

    #[tokio::test]
    async fn in_review_requires_a_review_team_chosen_by_id() {
        let gw = DemoJiraGateway::seeded();
        let transitions = gw.transitions("ARCH-124").await.expect("transitions");
        let in_review = transitions
            .iter()
            .find(|t| t.id.as_str() == "25")
            .expect("in review transition");
        let required = in_review.required_fields();
        assert_eq!(required.len(), 1);
        assert_eq!(required[0].key, "customfield_10060");
        assert_eq!(required[0].name, "Review team");
        assert!(!required[0].allowed_options.is_empty());
        let team = required[0].allowed_options[0].id.clone();
        let done = transitions
            .iter()
            .find(|t| t.id.as_str() == "31")
            .expect("done transition");
        assert!(
            !done.required_fields()[0].allowed_options.is_empty(),
            "resolutions carry ids too"
        );

        let request = |value: serde_json::Value| TransitionRequest {
            transition_id: TransitionId::new("25"),
            fields: BTreeMap::from([("customfield_10060".into(), value)]),
            comment_adf: None,
        };
        match gw
            .transition("ARCH-124", request(json!({ "id": "no-such-team" })))
            .await
        {
            Err(JiraError::Validation { field_errors, .. }) => {
                assert!(field_errors.contains_key("customfield_10060"));
            }
            other => panic!("expected validation error, got {other:?}"),
        }

        gw.transition("ARCH-124", request(json!({ "id": team })))
            .await
            .expect("in review");
        assert_eq!(
            gw.issue("ARCH-124").await.expect("issue").status.name,
            "In Review"
        );
    }

    #[tokio::test]
    async fn update_validates_summary_and_records_history() {
        let gw = DemoJiraGateway::seeded();
        let before = gw.issue("ARCH-124").await.expect("issue");
        let blank = gw
            .update(
                "ARCH-124",
                IssuePatch {
                    summary: Some("   ".into()),
                    ..Default::default()
                },
            )
            .await;
        assert!(matches!(blank, Err(JiraError::Validation { .. })));
        assert_eq!(
            gw.issue("ARCH-124").await.expect("issue").summary,
            before.summary
        );

        gw.update(
            "ARCH-124",
            IssuePatch {
                priority_name: Some("Lowest".into()),
                ..Default::default()
            },
        )
        .await
        .expect("update");
        let after = gw.issue("ARCH-124").await.expect("issue");
        assert_eq!(after.priority.map(|p| p.name).as_deref(), Some("Lowest"));
        assert!(after.updated_at >= before.updated_at);
        let history = gw.changelog("ARCH-124").await.expect("history");
        assert!(
            history
                .entries
                .iter()
                .any(|h| h.items.iter().any(|i| i.field == "priority"))
        );

        assert!(matches!(
            gw.update("NOPE-1", IssuePatch::default()).await,
            Err(JiraError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn assign_and_unassign_by_account_id() {
        let gw = DemoJiraGateway::seeded();
        let users = gw
            .assignable_users(&ProjectKey::new("ARCH"), Some("mei"))
            .await
            .expect("users");
        assert_eq!(users.len(), 1);
        let mei = users[0].account_id.clone();

        gw.assign("ARCH-124", Some(&mei)).await.expect("assign");
        assert_eq!(
            gw.issue("ARCH-124")
                .await
                .expect("issue")
                .assignee
                .map(|a| a.account_id),
            Some(mei)
        );
        gw.assign("ARCH-124", None).await.expect("unassign");
        assert!(
            gw.issue("ARCH-124")
                .await
                .expect("issue")
                .assignee
                .is_none()
        );
    }

    #[tokio::test]
    async fn comments_paginate_and_new_comments_are_counted() {
        let gw = DemoJiraGateway::seeded();
        let before = gw.issue("ARCH-124").await.expect("issue").comment_count;
        let first = gw
            .comments(
                "ARCH-124",
                PageRequest {
                    max_results: 1,
                    ..Default::default()
                },
            )
            .await
            .expect("first");
        assert_eq!(first.comments.len(), 1);
        assert!(first.total >= 2);
        assert!(!first.is_last);

        let body = json!({ "version": 1, "type": "doc", "content": [] });
        let created = gw.add_comment("ARCH-124", body.clone()).await.expect("add");
        assert_eq!(created.body_adf, body);
        assert_eq!(
            gw.issue("ARCH-124").await.expect("issue").comment_count,
            before + 1
        );
        let all = gw
            .comments("ARCH-124", PageRequest::default())
            .await
            .expect("all");
        assert!(all.is_last);
        assert!(all.comments.iter().any(|c| c.id == created.id));

        assert!(matches!(
            gw.add_comment("NOPE-1", body).await,
            Err(JiraError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn parse_jql_flags_empty_and_unterminated_queries() {
        let gw = DemoJiraGateway::seeded();
        assert!(!gw.parse_jql("   ").await.expect("empty").valid);
        let unterminated = gw.parse_jql("summary ~ \"open").await.expect("quote");
        assert!(!unterminated.valid);
        assert!(!unterminated.errors.is_empty());
        let ok = gw.parse_jql("project = \"ARCH\"").await.expect("ok");
        assert!(ok.valid && ok.errors.is_empty());
    }

    /// The demo's create metadata offers its seeded issue types, with their ids and levels, and
    /// each type's fields: a bug needs a priority as well as a summary (#107).
    #[tokio::test]
    async fn create_metadata_offers_the_seeded_types_and_their_fields() {
        let gw = DemoJiraGateway::seeded();
        let arch = ProjectKey::new("ARCH");
        let types = gw.create_issue_types(&arch).await.expect("types");
        let summary: Vec<_> = types
            .iter()
            .map(|t| (t.id.as_str(), t.name.as_str(), t.subtask, t.hierarchy_level))
            .collect();
        assert_eq!(
            summary,
            [
                ("epic", "Epic", false, Some(1)),
                ("story", "Story", false, Some(0)),
                ("task", "Task", false, Some(0)),
                ("bug", "Bug", false, Some(0)),
                ("sub-task", "Sub-task", true, Some(-1)),
            ]
        );
        assert!(matches!(
            gw.create_issue_types(&ProjectKey::new("NOPE")).await,
            Err(JiraError::NotFound(_))
        ));

        let required = |fields: Vec<FieldMeta>| {
            fields
                .into_iter()
                .filter(|f| f.required)
                .map(|f| f.key)
                .collect::<Vec<_>>()
        };
        let bug = gw.create_fields(&arch, "bug").await.expect("bug fields");
        assert!(
            bug.iter()
                .any(|f| f.key == "priority" && f.allowed_values.len() == 5)
        );
        assert_eq!(
            required(bug),
            ["project", "issuetype", "summary", "priority"]
        );
        let story = gw
            .create_fields(&arch, "story")
            .await
            .expect("story fields");
        assert_eq!(required(story), ["project", "issuetype", "summary"]);
        let sub_task = gw
            .create_fields(&arch, "sub-task")
            .await
            .expect("sub-task fields");
        assert_eq!(
            required(sub_task),
            ["project", "issuetype", "summary", "parent"]
        );
        assert!(matches!(
            gw.create_fields(&arch, "nope").await,
            Err(JiraError::NotFound(_))
        ));
        assert!(gw.can_create_issues(&arch).await.expect("permission"));
    }

    /// A new issue named by type id takes that type, with its level; an unknown id is refused.
    #[tokio::test]
    async fn create_issue_takes_the_type_named_by_id() {
        let gw = DemoJiraGateway::seeded();
        let request = |id: &str| CreateIssueRequest {
            project_key: ProjectKey::new("ARCH"),
            issue_type_name: "ignored".into(),
            issue_type_id: Some(id.into()),
            parent_key: Some(IssueKey::new("ARCH-124")),
            summary: "Synthetic sub-task".into(),
            description_adf: None,
            priority_name: None,
            labels: Vec::new(),
            fields: BTreeMap::new(),
        };
        let created = gw.create_issue(request("sub-task")).await.expect("created");
        assert_eq!(
            created.issue_type,
            IssueType {
                id: "sub-task".into(),
                name: "Sub-task".into(),
                subtask: true,
                hierarchy_level: Some(-1),
            }
        );
        let Err(JiraError::Validation { field_errors, .. }) =
            gw.create_issue(request("nope")).await
        else {
            panic!("an unknown type is refused");
        };
        assert!(field_errors.contains_key("issuetype"));
    }

    /// A child issue sits under its parent, one level down, as Jira allows: a story under an
    /// epic, a sub-task under a story. Any other parent is refused against the parent field.
    #[tokio::test]
    async fn a_child_issue_is_created_one_level_under_its_parent() {
        let gw = DemoJiraGateway::seeded();
        let request = |type_id: &str, parent: Option<&str>| CreateIssueRequest {
            project_key: ProjectKey::new("ARCH"),
            issue_type_name: String::new(),
            issue_type_id: Some(type_id.into()),
            parent_key: parent.map(IssueKey::new),
            summary: "Synthetic child".into(),
            description_adf: None,
            priority_name: None,
            labels: Vec::new(),
            fields: BTreeMap::new(),
        };
        let story = gw
            .create_issue(request("story", Some("ARCH-125")))
            .await
            .expect("a story under an epic");
        assert_eq!(story.parent_key, Some(IssueKey::new("ARCH-125")));
        let sub = gw
            .create_issue(request("sub-task", Some("ARCH-124")))
            .await
            .expect("a sub-task under a story");
        assert_eq!(sub.parent_key, Some(IssueKey::new("ARCH-124")));

        for (type_id, parent) in [
            ("sub-task", None),
            ("story", Some("ARCH-124")),
            ("sub-task", Some("ARCH-125")),
            ("story", Some("ARCH-999")),
        ] {
            let result = gw.create_issue(request(type_id, parent)).await;
            assert!(
                matches!(&result, Err(JiraError::Validation { field_errors, .. }) if field_errors.contains_key("parent")),
                "{type_id} under {parent:?}: {result:?}"
            );
        }
    }

    /// A link shows on both issues, reading each way from each, once however often it is
    /// asked for. Linking an issue to itself, an unknown issue or an unknown type is refused.
    #[tokio::test]
    async fn a_link_shows_on_both_issues() {
        let gw = DemoJiraGateway::seeded();
        let types = gw.link_types().await.expect("types");
        let blocks = types
            .iter()
            .find(|t| t.name == "Blocks")
            .cloned()
            .expect("Blocks");
        assert!(
            types.iter().any(|t| t.is_symmetric()),
            "Relates reads both ways"
        );
        let link = NewIssueLink {
            issue_key: IssueKey::new("ARCH-126"),
            link_type: blocks.clone(),
            direction: LinkDirection::Inward,
            other_key: IssueKey::new("ARCH-112"),
        };
        gw.link_issues(&link).await.expect("linked");
        gw.link_issues(&link).await.expect("asked again");

        let issue = gw.issue("ARCH-126").await.expect("issue");
        assert_eq!(link.found_in(&issue.links), LinkFound::AsAsked);
        let made: Vec<_> = issue
            .links
            .iter()
            .filter(|l| l.target_key.as_str() == "ARCH-112")
            .collect();
        assert_eq!(made.len(), 1, "made once");
        assert_eq!(made[0].relation, "is blocked by");
        let other = gw.issue("ARCH-112").await.expect("other");
        let back = other
            .links
            .iter()
            .find(|l| l.target_key.as_str() == "ARCH-126")
            .expect("shown on the other issue");
        assert_eq!(
            (back.relation.as_str(), back.direction),
            ("blocks", Some(LinkDirection::Outward))
        );

        for bad in [
            NewIssueLink {
                other_key: IssueKey::new("ARCH-126"),
                ..link.clone()
            },
            NewIssueLink {
                other_key: IssueKey::new("ARCH-999"),
                ..link.clone()
            },
            NewIssueLink {
                link_type: IssueLinkType {
                    id: "nope".into(),
                    ..blocks
                },
                ..link
            },
        ] {
            assert!(gw.link_issues(&bad).await.is_err(), "{bad:?}");
        }
        assert!(
            gw.can_link_issues(&ProjectKey::new("ARCH"))
                .await
                .expect("permission")
        );
    }

    #[tokio::test]
    async fn create_issue_requires_known_project_and_is_retrievable() {
        let gw = DemoJiraGateway::seeded();
        let request = |project: &str| CreateIssueRequest {
            project_key: ProjectKey::new(project),
            issue_type_name: "Bug".into(),
            issue_type_id: None,
            parent_key: None,
            summary: "Synthetic bug".into(),
            description_adf: None,
            priority_name: Some("High".into()),
            labels: vec!["synthetic".into()],
            fields: BTreeMap::new(),
        };
        assert!(matches!(
            gw.create_issue(request("NOPE")).await,
            Err(JiraError::NotFound(_))
        ));

        let created = gw.create_issue(request("ARCH")).await.expect("create");
        assert!(created.key.as_str().starts_with("ARCH-"));
        assert_eq!(created.status.category, StatusCategory::ToDo);
        let fetched = gw.issue(created.key.as_str()).await.expect("fetch");
        assert_eq!(fetched.summary, "Synthetic bug");
        assert_eq!(fetched.labels, vec!["synthetic".to_owned()]);
    }

    #[tokio::test]
    async fn projects_versions_and_users_are_filtered() {
        let gw = DemoJiraGateway::seeded();
        let all = gw.projects(PageRequest::default()).await.expect("all");
        assert!(all.is_last);
        assert_eq!(all.total, Some(all.projects.len() as u32));

        let paged = gw
            .projects(PageRequest {
                max_results: 1,
                ..Default::default()
            })
            .await
            .expect("paged");
        assert_eq!(paged.projects.len(), 1);
        assert_eq!(paged.is_last, all.projects.len() <= 1);

        let filtered = gw
            .projects(PageRequest {
                query: Some("arch".into()),
                ..Default::default()
            })
            .await
            .expect("filtered");
        assert!(filtered.projects.iter().any(|p| p.key.as_str() == "ARCH"));
        assert!(filtered.projects.iter().all(|p| {
            p.key.as_str().to_lowercase().contains("arch") || p.name.to_lowercase().contains("arch")
        }));

        let arch = ProjectKey::new("ARCH");
        let versions = gw.versions(&arch).await.expect("versions");
        assert!(!versions.is_empty());
        assert!(versions.iter().all(|v| v.project_key == arch));

        let everyone = gw.assignable_users(&arch, None).await.expect("users");
        let nobody = gw
            .assignable_users(&arch, Some("zzz-no-match"))
            .await
            .expect("users");
        assert!(everyone.len() > 1);
        assert!(nobody.is_empty());
    }

    #[test]
    fn extract_clause_value_handles_quoted_and_bare_values() {
        assert_eq!(
            extract_clause_value("project = \"arch\" and x", "project ="),
            Some("arch".to_owned())
        );
        assert_eq!(
            extract_clause_value("project = arch order by key", "project ="),
            Some("arch".to_owned())
        );
        assert_eq!(
            extract_clause_value("(project = arch)", "project ="),
            Some("arch".to_owned())
        );
        assert_eq!(extract_clause_value("status = \"open", "status ="), None);
        assert_eq!(extract_clause_value("labels = x", "project ="), None);
    }
}
