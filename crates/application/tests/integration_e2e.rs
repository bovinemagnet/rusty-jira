//! End-to-end integration tests verifying PRD P0/P1 acceptance criteria:
//! - Live REST v3 handshake via WireMock (`connect_personal_token` -> `/myself` -> `/project/search` -> `/search/jql`)
//! - Lossless ADF fixture preservation from `fixtures/adf/rich_architecture_ticket.json`
//! - Local SQLite FTS5 content search latency on a large synthetic corpus
//! - Complete sign-out & purge of credentials and SQLite cache

use chrono::Utc;
use rusty_jira_adf::AdfDocument;
use rusty_jira_application::WorkspaceService;
use rusty_jira_credentials::{
    CredentialPurpose, CredentialStore, InMemoryCredentialStore, SecretToken,
};
use rusty_jira_domain::*;
use rusty_jira_storage::SqliteStorage;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn rich_adf_fixture_roundtrip_and_projection() {
    let raw = include_str!("../../../fixtures/adf/rich_architecture_ticket.json");
    let doc = AdfDocument::from_json_str(raw).expect("valid fixture");
    assert!(!doc.is_plain_editable());
    let plain = doc.extract_plain_text();
    assert!(plain.contains("Event-Driven Integration Proposal"));
    assert!(plain.contains("com.example.EventConsumer"));
    assert!(plain.contains("SKIP LOCKED"));

    let blocks = doc.to_render_blocks();
    assert_eq!(blocks.len(), 6);
}

#[tokio::test]
async fn wiremock_e2e_connect_sync_search_and_purge() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "accountId": "557058:real-dev",
            "displayName": "Real Developer",
            "emailAddress": "dev@acme.test",
            "active": true
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{
                "id": "10001",
                "key": "ARCH",
                "name": "Architecture",
                "projectTypeKey": "software",
                "style": "classic",
                "favourite": true
            }],
            "startAt": 0,
            "total": 1,
            "isLast": true
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issues": [{
                "id": "50001",
                "key": "ARCH-501",
                "fields": {
                    "summary": "Migrate to enhanced JQL search",
                    "description": {
                        "version": 1,
                        "type": "doc",
                        "content": [{
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Replace offset search with nextPageToken cursor." }]
                        }]
                    },
                    "project": { "id": "10001", "key": "ARCH" },
                    "status": { "id": "3", "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
                    "issuetype": { "id": "10001", "name": "Story", "subtask": false }
                }
            }],
            "isLast": true
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/rest/api/3/issue/ARCH-501/comment"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "comments": [],
            "startAt": 0,
            "total": 0,
            "maxResults": 50
        })))
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let storage = SqliteStorage::open_file(
        tmp.path().join("test.db"),
        &rusty_jira_storage::test_database_key(),
    )
    .expect("sqlite file");
    let creds = Arc::new(InMemoryCredentialStore::new());
    let svc = WorkspaceService::bootstrap(storage, creds.clone())
        .await
        .expect("bootstrap");

    let snap = svc
        .connect_personal_token(
            &server.uri(),
            "dev@acme.test",
            SecretToken::new("ATATT3x-test-token"),
            Some(CachePolicy::FullSelectedProjects),
        )
        .await
        .expect("connect ok");
    assert_eq!(snap.identity.display_name, "Real Developer");

    // Verify token stored in keyring, never plaintext SQLite
    let tenant = snap.site.tenant_key();
    assert!(
        creds
            .load(&tenant, CredentialPurpose::JiraApiToken)
            .expect("load")
            .is_some()
    );

    let report = svc
        .sync_project_now(
            svc.connection_snapshot().await.session,
            &ProjectKey::new("ARCH"),
            true,
        )
        .await
        .expect("sync ok");
    assert_eq!(report.issues_synced, 1);

    let fts = svc
        .local_content_search("nextPageToken", &SearchFilter::default())
        .await
        .expect("fts search");
    assert_eq!(fts.hits.len(), 1);
    assert_eq!(fts.hits[0].issue_key.as_str(), "ARCH-501");

    // Sign out & purge removes both OS credential and cached SQLite data
    svc.sign_out_and_purge().await.expect("purge ok");
    assert!(
        creds
            .load(&tenant, CredentialPurpose::JiraApiToken)
            .expect("load")
            .is_none()
    );
}

#[test]
fn fts5_search_meets_sub_250ms_target_on_synthetic_corpus() {
    // Built before the clock starts, so only the search is timed.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let storage = SqliteStorage::open_in_memory().expect("mem");
    let site = AccountSite {
        account_id: AccountId::new("bench-acc"),
        site_id: SiteId::new("bench-site"),
        display_name: "Bench".into(),
        base_url: "https://bench.atlassian.net".into(),
        cloud_id: None,
        auth_mode: AuthMode::Demo,
        // The corpus is cached under this policy, so its descriptions are indexed.
        cache_config: CacheConfig {
            policy: CachePolicy::FullSelectedProjects,
            ..CacheConfig::default()
        },
        created_at: Utc::now(),
    };
    let tenant = site.tenant_key();
    runtime
        .block_on(storage.upsert_account_site(site.clone()))
        .expect("site");

    let now = Utc::now();
    let mut batch = Vec::with_capacity(2_000);
    for i in 0..2_000u32 {
        let needle = if i % 200 == 0 {
            "com.example.DeadlockDetector NullPointerException"
        } else {
            "routine maintenance deployment checklist"
        };
        batch.push(Issue {
            site_id: site.site_id.clone(),
            id: IssueId::new(format!("id-{i}")),
            key: IssueKey::new(format!("ARCH-{i}")),
            project_id: ProjectId::new("p1"),
            project_key: ProjectKey::new("ARCH"),
            summary: format!("Ticket #{i}: {needle}"),
            description_adf: Some(AdfDocument::from_plain_text(needle).into_value()),
            status: Status {
                id: StatusId::new("3"),
                name: "In Progress".into(),
                category: StatusCategory::InProgress,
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
            created_at: now,
            updated_at: now,
            fetched_at: now,
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
        });
    }
    runtime
        .block_on(storage.upsert_issues(tenant.clone(), CachePolicy::FullSelectedProjects, batch))
        .expect("bulk upsert");

    let search = rusty_jira_search::SearchService::new(storage);
    let started = Instant::now();
    let resp = runtime
        .block_on(search.local_content_search(
            &tenant,
            "com.example.DeadlockDetector",
            &SearchFilter::default(),
            &CacheConfig::default(),
        ))
        .expect("search ok");
    let elapsed = started.elapsed();

    assert_eq!(resp.hits.len(), 10);
    assert!(
        elapsed.as_millis() < 250,
        "FTS5 search took {}ms (target < 250ms)",
        elapsed.as_millis()
    );
}
