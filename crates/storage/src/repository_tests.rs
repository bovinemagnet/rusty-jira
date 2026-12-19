//! Repository, tenant-isolation and FTS5 consistency tests for `SqliteStorage`.

use super::*;
use rusty_jira_adf::AdfDocument;

fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("valid timestamp")
        .with_timezone(&Utc)
}

fn site(acc: &str, site_id: &str) -> AccountSite {
    AccountSite {
        account_id: AccountId::new(acc),
        site_id: SiteId::new(site_id),
        display_name: format!("{acc}@{site_id}"),
        base_url: "https://example.atlassian.net".into(),
        cloud_id: None,
        auth_mode: AuthMode::Demo,
        // Writes keep to the site's stored policy (see `policy_in_force`), and most tests
        // cache full content.
        cache_config: CacheConfig {
            policy: CachePolicy::FullSelectedProjects,
            ..CacheConfig::default()
        },
        created_at: ts("2026-01-01T00:00:00Z"),
    }
}

pub(super) async fn tenant(storage: &SqliteStorage, acc: &str, site_id: &str) -> TenantKey {
    let s = site(acc, site_id);
    storage
        .upsert_account_site(s.clone())
        .await
        .expect("register site");
    s.tenant_key()
}

fn user(id: &str, name: &str) -> UserRef {
    UserRef {
        account_id: UserAccountId::new(id),
        display_name: name.into(),
        email_address: None,
        avatar_url: None,
    }
}

fn issue(id: &str, key: &str, project: &str, summary: &str, desc: Option<&str>) -> Issue {
    let at = ts("2026-02-01T10:00:00Z");
    Issue {
        site_id: SiteId::new("ignored"),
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
            id: "10001".into(),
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

fn comment(id: &str, issue_id: &str, text: &str, author: &str, created: &str) -> Comment {
    Comment {
        id: CommentId::new(id),
        issue_id: IssueId::new(issue_id),
        author: user(&format!("u-{author}"), author),
        body_adf: AdfDocument::from_plain_text(text).into_value(),
        created_at: ts(created),
        updated_at: ts(created),
        fetched_at: ts(created),
    }
}

const FULL: CachePolicy = CachePolicy::FullSelectedProjects;

async fn upsert(storage: &SqliteStorage, t: &TenantKey, issues: &[Issue]) {
    storage
        .upsert_issues(t.clone(), FULL, issues.to_vec())
        .await
        .expect("upsert issues");
}

/// The documents a search for `text` under `filter` finds, through the search the app runs
/// ([`SqliteStorage::search_page`]), for up to 100 issues.
async fn search(
    storage: &SqliteStorage,
    t: &TenantKey,
    text: TextMatch,
    filter: SearchFilter,
) -> Result<Vec<RawSearchMatch>, JiraError> {
    storage
        .search_page(t.clone(), text, String::new(), filter, true, 100)
        .await
        .map(|page| page.matches)
}

async fn hits(storage: &SqliteStorage, t: &TenantKey, expr: &str) -> Vec<RawSearchMatch> {
    search(
        storage,
        t,
        TextMatch::Fts(expr.to_owned()),
        SearchFilter::default(),
    )
    .await
    .expect("fts query")
}

async fn hit_keys(storage: &SqliteStorage, t: &TenantKey, expr: &str) -> Vec<String> {
    let mut keys: Vec<String> = hits(storage, t, expr)
        .await
        .into_iter()
        .map(|m| m.issue_key.as_str().to_owned())
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// The tenant's cached issue with the Jira ID `id`. The app looks issues up by key, so this
/// reads the row directly.
async fn issue_by_id(
    storage: &SqliteStorage,
    t: &TenantKey,
    id: &IssueId,
) -> Result<Option<Issue>, JiraError> {
    let (t, id) = (t.clone(), id.clone());
    storage
        .read(move |conn| {
            conn.query_row(
                "SELECT site_id, issue_id, issue_key, project_id, project_key, summary,
                        description_adf_json, status_id, status_name, status_category,
                        issue_type_json, priority_json, assignee_json, reporter_json,
                        labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
                        custom_fields_json, links_json, comment_count, fix_versions_json
                 FROM issues
                 WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
                params![t.account_id.as_str(), t.site_id.as_str(), id.as_str()],
                row_to_issue,
            )
            .optional()
            .map_err(|e| JiraError::Storage(e.to_string()))
        })
        .await
}

/// Verifies that each tenant's FTS5 index exactly matches its rows of `search_documents`, that
/// every tenant with rows there has an index, and that no other index is left. FTS5's
/// `integrity-check` command is a write, so it runs on the writer.
async fn assert_fts_consistent(storage: &SqliteStorage) {
    on_writer(storage, |conn| {
        let indexes = strings(
            conn,
            "SELECT index_id FROM search_indexes ORDER BY index_id",
        );
        for id in &indexes {
            check_index(conn, id).expect("the FTS5 index must match search_documents");
        }
        let unindexed = strings(
            conn,
            "SELECT DISTINCT account_id || ' ' || site_id FROM search_documents d
             WHERE NOT EXISTS (SELECT 1 FROM search_indexes x
                               WHERE x.account_id = d.account_id AND x.site_id = d.site_id)",
        );
        assert!(unindexed.is_empty(), "no index for {unindexed:?}");
        let expected: Vec<String> = indexes
            .iter()
            .map(|id| format!("search_fts_{id}"))
            .collect();
        assert_eq!(fts_tables(conn), expected);
    })
    .await;
}

/// Runs FTS5's check of the index `id` against its tenant's rows of `search_documents`.
fn check_index(conn: &Connection, id: &str) -> rusqlite::Result<usize> {
    conn.execute(
        &format!("INSERT INTO search_fts_{id}(search_fts_{id}, rank) VALUES('integrity-check', 1)"),
        [],
    )
}

/// The database's FTS5 tables, without the tables FTS5 keeps for each.
fn fts_tables(conn: &Connection) -> Vec<String> {
    strings(
        conn,
        "SELECT name FROM sqlite_master WHERE sql LIKE 'CREATE VIRTUAL TABLE%' ORDER BY rowid",
    )
}

/// The first column of each row `sql` returns, as text.
fn strings(conn: &Connection, sql: &str) -> Vec<String> {
    conn.prepare(sql)
        .expect("prepare")
        .query_map([], |r| {
            r.get::<_, rusqlite::types::Value>(0).map(|v| match v {
                rusqlite::types::Value::Integer(i) => i.to_string(),
                rusqlite::types::Value::Text(t) => t,
                other => panic!("unexpected value {other:?}"),
            })
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// The one search index every tenant shared before migration 0003 (#92).
const SHARED_INDEX: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(
    extracted_text,
    content='search_documents',
    content_rowid='doc_id',
    tokenize='unicode61 tokenchars ''._-'''
);";

async fn count(storage: &SqliteStorage, sql: &str, t: &TenantKey) -> i64 {
    let (sql, t) = (sql.to_owned(), t.clone());
    storage
        .read(move |conn| {
            conn.query_row(
                &sql,
                params![t.account_id.as_str(), t.site_id.as_str()],
                |r| r.get(0),
            )
            .map_err(|e| JiraError::Storage(e.to_string()))
        })
        .await
        .expect("count query")
}

/// Runs `f` with the writer connection, inside a write's transaction, to inspect the
/// connection or set up a scenario the repository methods cannot.
async fn on_writer<T: Send + 'static>(
    storage: &SqliteStorage,
    f: impl FnOnce(&Connection) -> T + Send + 'static,
) -> T {
    storage
        .write(move |tx| Ok(f(tx)))
        .await
        .expect("the writer runs the job")
}

async fn doc_count(storage: &SqliteStorage, t: &TenantKey) -> i64 {
    count(
        storage,
        "SELECT COUNT(*) FROM search_documents WHERE account_id = ?1 AND site_id = ?2",
        t,
    )
    .await
}

// -----------------------------------------------------------------------------
// Migrations
// -----------------------------------------------------------------------------

#[tokio::test]
async fn reopening_file_database_reapplies_migration_idempotently() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("cache.db");

    {
        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("first open");
        let t = tenant(&storage, "acc", "site").await;
        upsert(
            &storage,
            &t,
            &[issue(
                "1",
                "ARCH-1",
                "ARCH",
                "Persisted ticket",
                Some("body"),
            )],
        )
        .await;
    }

    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("second open");
    let t = site("acc", "site").tenant_key();
    let found = storage
        .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
        .await
        .expect("read");
    assert_eq!(
        found.map(|i| i.summary),
        Some("Persisted ticket".to_owned())
    );
    assert_eq!(
        hit_keys(&storage, &t, "\"Persisted\"").await,
        vec!["ARCH-1"]
    );

    let (versions, mode, fk) = on_writer(&storage, |conn| {
        let versions: Vec<i64> = conn
            .prepare("SELECT version FROM schema_migrations")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("journal mode");
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .expect("fk pragma");
        (versions, mode, fk)
    })
    .await;
    assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    assert_eq!(fk, 1);
}

/// A connection of the test's own to the file database at `path`, with [`test_database_key`]
/// applied, as [`SqliteStorage::open_file`] applies it.
fn keyed_connection(path: &Path) -> Connection {
    let conn = Connection::open(path).expect("connection");
    conn.execute_batch(&test_database_key().pragma())
        .expect("apply the key");
    conn
}

/// The names of `table`'s columns, over a connection of the test's own.
fn columns(path: &Path, table: &str) -> Vec<String> {
    keyed_connection(path)
        .prepare("SELECT name FROM pragma_table_info(?1)")
        .expect("prepare")
        .query_map([table], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

#[test]
fn a_new_database_has_no_issue_capabilities_column() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    drop(SqliteStorage::open_file(&path, &test_database_key()).expect("open"));
    let columns = columns(&path, "issues");
    assert!(columns.contains(&"fix_versions_json".to_owned()));
    assert!(!columns.contains(&"capabilities_json".to_owned()));
}

/// A cache from before migration 0002 loses only the issues' unused capabilities column: its
/// issues, comments and search entries are kept, and it can be written to and opened again.
#[tokio::test]
async fn opening_a_version_1_database_drops_only_the_issue_capabilities_column() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let t = site("acc", "site").tenant_key();
    let cached = [
        ("1", "ARCH-1", "First", "[\"1.0\",\"1.1\"]"),
        ("2", "ARCH-2", "Second", "[]"),
    ];
    {
        // Version 1 of the schema, as earlier versions of the app made and filled it.
        let old = keyed_connection(&path);
        old.execute_batch(MIGRATION_0001).expect("version 1 schema");
        old.execute_batch(SHARED_INDEX).expect("shared index");
        let config = serde_json::to_string(&site("acc", "site").cache_config).expect("config");
        old.execute_batch("INSERT INTO schema_migrations VALUES (1, '2026-01-01T00:00:00Z')")
            .expect("version");
        old.execute(
            "INSERT INTO accounts_sites
                 (account_id, site_id, display_name, base_url, auth_mode_json,
                  cache_config_json, created_at)
             VALUES ('acc', 'site', 'acc@site', 'https://example.atlassian.net', '\"Demo\"',
                     ?1, '2026-01-01T00:00:00Z')",
            [config],
        )
        .expect("site");
        for (id, key, summary, fix_versions) in cached {
            old.execute(
                "INSERT INTO issues VALUES (
                    'acc', 'site', ?1, ?2, 'p-ARCH', 'ARCH', ?3, NULL, '1', 'Open', 'new',
                    '{\"id\":\"10001\",\"name\":\"Task\",\"subtask\":false}', NULL, 'u-1',
                    '{\"account_id\":\"u-1\",\"display_name\":\"Alice\"}', NULL, '[\"backend\"]',
                    ?4, 'ARCH-9', '2026-03-01', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z',
                    '2026-01-03T00:00:00Z', '{\"customfield_1\":5}', '[]', 3,
                    '{\"can_edit\":true,\"can_transition\":true,\"can_comment\":true,
                      \"can_assign\":true,\"editable_fields\":[\"summary\"]}')",
                params![id, key, summary, fix_versions],
            )
            .expect("issue");
            old.execute(
                "INSERT INTO search_documents
                     (account_id, site_id, issue_id, issue_key, project_key, source_type,
                      source_id, updated_at, extracted_text)
                 VALUES ('acc', 'site', ?1, ?2, 'ARCH', 'summary', ?1, '2026-01-02T00:00:00Z', ?3)",
                params![id, key, summary],
            )
            .expect("search document");
            old.execute(
                "INSERT INTO search_fts (rowid, extracted_text) VALUES (last_insert_rowid(), ?1)",
                [summary],
            )
            .expect("search entry");
        }
        old.execute_batch(
            "INSERT INTO comments VALUES
                 ('acc', 'site', 'c1', '1', '{\"account_id\":\"u-1\",\"display_name\":\"Alice\"}',
                  '{\"type\":\"doc\",\"version\":1,\"content\":[]}', '2026-01-02T00:00:00Z',
                  '2026-01-02T00:00:00Z', '2026-01-03T00:00:00Z');",
        )
        .expect("comment");
    }
    let before = columns(&path, "issues");

    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("upgrade");

    let kept: Vec<String> = before
        .into_iter()
        .filter(|c| c != "capabilities_json")
        .collect();
    assert_eq!(columns(&path, "issues"), kept);
    let indexes: i64 = count(
        &storage,
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type = 'index' AND tbl_name = 'issues' AND name LIKE 'idx_issues_%'
           AND ?1 = 'acc' AND ?2 = 'site'",
        &t,
    )
    .await;
    assert_eq!(indexes, 3);
    let mut first = issue("1", "ARCH-1", "ARCH", "First", None);
    first.site_id = SiteId::new("site");
    first.assignee = Some(user("u-1", "Alice"));
    first.labels = vec!["backend".into()];
    first.fix_versions = vec!["1.0".into(), "1.1".into()];
    first.parent_key = Some(IssueKey::new("ARCH-9"));
    first.due_date = Some("2026-03-01".into());
    first.created_at = ts("2026-01-01T00:00:00Z");
    first.updated_at = ts("2026-01-02T00:00:00Z");
    first.fetched_at = ts("2026-01-03T00:00:00Z");
    first.custom_fields = BTreeMap::from([("customfield_1".into(), serde_json::json!(5))]);
    first.comment_count = 3;
    let read = issue_by_id(&storage, &t, &first.id).await.expect("read");
    assert_eq!(read.as_ref(), Some(&first));
    assert_eq!(hit_keys(&storage, &t, "\"second\"").await, ["ARCH-2"]);
    assert_fts_consistent(&storage).await;
    let comments = "SELECT COUNT(*) FROM comments WHERE account_id = ?1 AND site_id = ?2";
    assert_eq!(count(&storage, comments, &t).await, 1);

    // The upgraded cache can be written to, and opens again.
    upsert(&storage, &t, &[issue("3", "ARCH-3", "ARCH", "Third", None)]).await;
    drop(storage);
    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open again");
    let issues = "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2";
    assert_eq!(count(&storage, issues, &t).await, 3);
    let versions: Vec<i64> = on_writer(&storage, |conn| {
        conn.prepare("SELECT version FROM schema_migrations ORDER BY version")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    })
    .await;
    assert_eq!(versions, [1, 2, 3, 4, 5, 6]);
}

#[tokio::test]
async fn reopening_a_database_from_before_reconcile_times_adds_the_column() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let at = ts("2026-03-01T00:00:00Z");
    {
        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("first open");
        let t = tenant(&storage, "acc", "site").await;
        storage
            .upsert_sync_state(
                t.clone(),
                (SyncState {
                    scope: "project:ARCH".into(),
                    watermark: Some(at),
                    last_completed_at: Some(at),
                    indexed_issues: 0,
                    indexed_comments: 0,
                    comments_complete: false,
                    last_error: None,
                })
                .clone(),
            )
            .await
            .expect("checkpoint");
        // Recreate the table as an older version of the schema had it.
        on_writer(&storage, |conn| {
            conn.execute_batch("ALTER TABLE sync_state DROP COLUMN last_reconciled_at")
                .expect("drop column");
        })
        .await;
    }

    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("second open");
    let t = site("acc", "site").tenant_key();
    assert_eq!(
        storage
            .last_reconciled_at(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("read"),
        None
    );
    storage
        .record_reconciled_at(t.clone(), ("project:ARCH").to_owned(), at)
        .await
        .expect("record");
    assert_eq!(
        storage
            .last_reconciled_at(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("read"),
        Some(at)
    );
}

#[tokio::test]
async fn issues_require_a_registered_tenant() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let unregistered = TenantKey::new("ghost", "nowhere");
    let result = storage
        .upsert_issues(
            unregistered.clone(),
            FULL,
            vec![issue("1", "ARCH-1", "ARCH", "Orphan", None)],
        )
        .await;
    assert!(matches!(result, Err(JiraError::Storage(_))));
    assert!(
        storage
            .list_issues(unregistered.clone(), None, None, 10, 0)
            .await
            .expect("list")
            .is_empty()
    );
}

// -----------------------------------------------------------------------------
// Tenant isolation
// -----------------------------------------------------------------------------

pub(super) struct Seeded {
    pub(super) tenant: TenantKey,
    word: &'static str,
}

pub(super) async fn seed_tenant(
    storage: &SqliteStorage,
    acc: &str,
    site_id: &str,
    word: &'static str,
) -> Seeded {
    let t = tenant(storage, acc, site_id).await;
    // Identical IDs and keys across tenants: only the tenant partition differs.
    let mut i = issue(
        "100",
        "ARCH-1",
        "ARCH",
        &format!("{word} summary"),
        Some(word),
    );
    i.assignee = Some(user("u-shared", "Shared User"));
    upsert(storage, &t, std::slice::from_ref(&i)).await;
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![Project {
                id: ProjectId::new("p-ARCH"),
                key: ProjectKey::new("ARCH"),
                name: format!("{word} project"),
                project_type_key: None,
                style: None,
                avatar_url: None,
                is_favourite: false,
                starred_in_jira: false,
            }],
        )
        .await
        .expect("projects");
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![comment(
                "c-1",
                "100",
                &format!("{word}comment"),
                word,
                "2026-02-02T00:00:00Z",
            )],
        )
        .await
        .expect("comments");
    storage
        .upsert_sync_state(
            t.clone(),
            (SyncState {
                scope: "project:ARCH".into(),
                watermark: Some(ts("2026-02-03T00:00:00Z")),
                last_completed_at: Some(ts("2026-02-03T00:00:00Z")),
                indexed_issues: 1,
                indexed_comments: 1,
                comments_complete: true,
                last_error: Some(word.into()),
            })
            .clone(),
        )
        .await
        .expect("sync state");
    storage
        .save_view(
            t.clone(),
            (SavedView {
                id: SavedViewId::new("v-1"),
                name: format!("{word} view"),
                jql: "project = ARCH".into(),
                project_key: None,
                columns: vec!["key".into()],
                group_by: None,
                created_at: ts("2026-02-01T00:00:00Z"),
            })
            .clone(),
        )
        .await
        .expect("view");
    storage
        .save_draft(
            t.clone(),
            FULL,
            (Draft {
                id: DraftId::new("d-1"),
                issue_id: i.id.clone(),
                issue_key: i.key.clone(),
                kind: DraftKind::Comment,
                payload_json: format!("{{\"text\":\"{word}\"}}"),
                updated_at: ts("2026-02-01T00:00:00Z"),
            })
            .clone(),
        )
        .await
        .expect("draft");
    let prefs = WorkspacePreferences {
        selected_project_key: Some(ProjectKey::new(word)),
        ..WorkspacePreferences::default()
    };
    storage
        .save_preferences(t.clone(), prefs.clone())
        .await
        .expect("prefs");
    storage
        .record_recent_issue(t.clone(), FULL, i.clone())
        .await
        .expect("recent");
    let opened = ts("2026-02-02T00:00:00Z");
    storage
        .mark_issue_seen(t.clone(), FULL, i.id.clone(), opened)
        .await
        .expect("seen");
    storage
        .start_list(t.clone(), FULL, "my_work".into(), opened)
        .await
        .expect("list view");
    assert!(
        storage
            .toggle_favourite_issue(t.clone(), i.key.clone())
            .await
            .expect("favourite")
    );
    Seeded { tenant: t, word }
}

pub(super) async fn assert_sees_only_own_data(
    storage: &SqliteStorage,
    s: &Seeded,
    others: &[&str],
) {
    let t = &s.tenant;
    let key = IssueKey::new("ARCH-1");
    let id = IssueId::new("100");
    let summary = format!("{} summary", s.word);

    let by_key = storage
        .get_issue_by_key(t.clone(), key.clone())
        .await
        .expect("by key")
        .expect("present");
    assert_eq!(by_key.summary, summary);
    let by_id = issue_by_id(storage, t, &id)
        .await
        .expect("by id")
        .expect("present");
    assert_eq!(by_id.summary, summary);
    let listed = storage
        .list_issues(
            t.clone(),
            Some(ProjectKey::new("ARCH")),
            Some(UserAccountId::new("u-shared")),
            10,
            0,
        )
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].summary, summary);
    let quick = storage
        .quick_lookup_issues(t.clone(), ("ARCH").to_owned(), 10)
        .await
        .expect("quick");
    assert_eq!(quick.len(), 1);
    assert_eq!(quick[0].summary, summary);

    let projects = storage.list_projects(t.clone()).await.expect("projects");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, format!("{} project", s.word));

    let comments = storage
        .list_comments(t.clone(), id.clone())
        .await
        .expect("comments");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].author.display_name, s.word);

    let state = storage
        .get_sync_state(t.clone(), ("project:ARCH").to_owned())
        .await
        .expect("state")
        .expect("present");
    assert_eq!(state.last_error.as_deref(), Some(s.word));
    let coverage = storage
        .index_coverage(t.clone(), FULL)
        .await
        .expect("coverage");
    assert_eq!(coverage.indexed_issues, 1);
    assert_eq!(coverage.indexed_comments, 1);

    let views = storage.list_saved_views(t.clone()).await.expect("views");
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].name, format!("{} view", s.word));
    let drafts = storage
        .list_drafts_for_issue(t.clone(), id.clone())
        .await
        .expect("drafts");
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].payload_json.contains(s.word));
    let prefs = storage.load_preferences(t.clone()).await.expect("prefs");
    assert_eq!(prefs.selected_project_key, Some(ProjectKey::new(s.word)));
    assert_eq!(
        storage
            .list_recent_issues(t.clone(), 10)
            .await
            .expect("recent")
            .len(),
        1
    );
    assert_eq!(
        storage
            .list_favourite_issues(t.clone())
            .await
            .expect("favs"),
        vec![key]
    );

    assert_eq!(
        hit_keys(storage, t, &format!("\"{}\"", s.word)).await,
        vec!["ARCH-1"]
    );
    assert_eq!(
        search(
            storage,
            t,
            TextMatch::Literal(format!("{}comment", s.word)),
            SearchFilter::default()
        )
        .await
        .expect("literal")
        .len(),
        1
    );
    for other in others {
        assert!(
            hits(storage, t, &format!("\"{other}\"")).await.is_empty(),
            "{other} leaked"
        );
        assert!(
            search(
                storage,
                t,
                TextMatch::Literal(other.to_string()),
                SearchFilter::default()
            )
            .await
            .expect("literal")
            .is_empty(),
            "{other} leaked via literal search"
        );
    }
}

#[tokio::test]
async fn every_repository_is_partitioned_by_account_and_site() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let a1 = seed_tenant(&storage, "acc-a", "site-1", "alpha").await;
    let a2 = seed_tenant(&storage, "acc-a", "site-2", "bravo").await;
    let b1 = seed_tenant(&storage, "acc-b", "site-1", "charlie").await;

    assert_sees_only_own_data(&storage, &a1, &["bravo", "charlie"]).await;
    assert_sees_only_own_data(&storage, &a2, &["alpha", "charlie"]).await;
    assert_sees_only_own_data(&storage, &b1, &["alpha", "bravo"]).await;
    assert_fts_consistent(&storage).await;

    // Mutations in one tenant never touch another tenant's identical IDs.
    let evicted = storage
        .reconcile_project_membership(a1.tenant.clone(), ProjectKey::new("ARCH"), HashSet::new())
        .await
        .expect("reconcile");
    assert_eq!(evicted, 1);
    storage
        .set_project_favourite(a1.tenant.clone(), ProjectKey::new("ARCH"), true)
        .await
        .expect("favourite project");
    storage
        .delete_saved_view(a1.tenant.clone(), SavedViewId::new("v-1"))
        .await
        .expect("delete view");
    storage
        .delete_draft(a1.tenant.clone(), DraftId::new("d-1"))
        .await
        .expect("delete draft");
    // The eviction took the issue's favourite with it, so toggling adds it back.
    assert!(
        storage
            .list_favourite_issues(a1.tenant.clone())
            .await
            .expect("favourites")
            .is_empty()
    );
    assert!(
        storage
            .toggle_favourite_issue(a1.tenant.clone(), IssueKey::new("ARCH-1"))
            .await
            .expect("favourite again")
    );

    assert_sees_only_own_data(&storage, &a2, &["alpha", "charlie"]).await;
    assert_sees_only_own_data(&storage, &b1, &["alpha", "bravo"]).await;
    assert!(!storage.list_projects(a2.tenant.clone()).await.expect("p")[0].is_favourite);
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn purge_on_sign_out_removes_cached_content_but_keeps_other_tenants() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let a1 = seed_tenant(&storage, "acc-a", "site-1", "alpha").await;
    let a2 = seed_tenant(&storage, "acc-a", "site-2", "bravo").await;
    let t = &a1.tenant;

    storage
        .purge_tenant(t.clone(), false)
        .await
        .expect("purge cache");
    for table in [
        "issues",
        "comments",
        "search_documents",
        "projects",
        "sync_state",
        "drafts",
        "favourite_issues",
        "recent_issues",
        "seen_issues",
        "list_views",
    ] {
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE account_id = ?1 AND site_id = ?2");
        assert_eq!(count(&storage, &sql, t).await, 0, "{table} not purged");
        assert!(
            count(&storage, &sql, &a2.tenant).await > 0,
            "{table} of another site"
        );
    }
    assert!(hits(&storage, t, "\"alpha\"").await.is_empty());
    let coverage = storage
        .index_coverage(t.clone(), FULL)
        .await
        .expect("coverage");
    assert_eq!(coverage.indexed_issues, 0);
    assert!(coverage.last_sync_at.is_none());
    // Without account removal, the site registration, saved views and preferences remain.
    assert_eq!(
        storage
            .list_saved_views(t.clone())
            .await
            .expect("views")
            .len(),
        1
    );
    assert_eq!(
        storage
            .load_preferences(t.clone())
            .await
            .expect("prefs")
            .selected_project_key,
        Some(ProjectKey::new("alpha"))
    );
    assert_eq!(storage.list_account_sites().await.expect("sites").len(), 2);
    assert_fts_consistent(&storage).await;

    storage
        .purge_tenant(t.clone(), true)
        .await
        .expect("purge account");
    assert!(
        storage
            .list_saved_views(t.clone())
            .await
            .expect("views")
            .is_empty()
    );
    assert_eq!(
        storage.load_preferences(t.clone()).await.expect("prefs"),
        WorkspacePreferences::default()
    );
    let sites = storage.list_account_sites().await.expect("sites");
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].tenant_key(), a2.tenant);

    assert_sees_only_own_data(&storage, &a2, &["alpha"]).await;
    assert_fts_consistent(&storage).await;
}

// -----------------------------------------------------------------------------
// Issues and FTS consistency
// -----------------------------------------------------------------------------

#[tokio::test]
async fn repeated_issue_upsert_is_idempotent() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Outbox relay",
        Some("Relay worker design"),
    );

    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    let docs_after_first = doc_count(&storage, &t).await;
    assert_eq!(
        docs_after_first, 3,
        "key, summary and description documents"
    );
    for _ in 0..3 {
        upsert(&storage, &t, std::slice::from_ref(&i)).await;
    }
    assert_eq!(doc_count(&storage, &t).await, docs_after_first);
    assert_eq!(
        storage
            .list_issues(t.clone(), None, None, 10, 0)
            .await
            .expect("list")
            .len(),
        1
    );
    assert_eq!(hits(&storage, &t, "\"relay\"").await.len(), 2);
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn issue_round_trips_all_persisted_fields() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue("1", "ARCH-1", "ARCH", "Round trip", Some("Body text"));
    i.assignee = Some(user("u-1", "Alice"));
    i.reporter = Some(user("u-2", "Bob"));
    i.priority = Some(Priority {
        id: "2".into(),
        name: "High".into(),
        icon_url: None,
    });
    i.labels = vec!["backend".into(), "infra".into()];
    i.fix_versions = vec!["1.0".into()];
    i.parent_key = Some(IssueKey::new("ARCH-0"));
    i.due_date = Some("2026-03-01".into());
    i.custom_fields
        .insert("customfield_10010".into(), serde_json::json!({"value": 5}));
    i.links = vec![IssueLink {
        id: "l-1".into(),
        relation: "blocks".into(),
        target_key: IssueKey::new("ARCH-2"),
        target_summary: "Other".into(),
        target_status: Some("Open".into()),
        link_type_id: None,
        direction: None,
    }];
    i.status.category = StatusCategory::InProgress;
    i.comment_count = 4;
    upsert(&storage, &t, std::slice::from_ref(&i)).await;

    let mut back = issue_by_id(&storage, &t, &i.id)
        .await
        .expect("read")
        .expect("present");
    // The persisted site comes from the tenant partition, not the DTO.
    assert_eq!(back.site_id, SiteId::new("site"));
    back.site_id = i.site_id.clone();
    assert_eq!(back, i);
}

#[tokio::test]
async fn issue_updates_replace_stale_index_terms() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Kafka partition skew",
        Some("Rebalance consumers"),
    );
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    assert_eq!(hit_keys(&storage, &t, "\"kafka\"").await, vec!["ARCH-1"]);

    i.summary = "Pulsar topic skew".into();
    i.description_adf = Some(AdfDocument::from_plain_text("Tune bookkeepers").into_value());
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    assert!(hits(&storage, &t, "\"kafka\"").await.is_empty());
    assert!(hits(&storage, &t, "\"rebalance\"").await.is_empty());
    assert_eq!(hit_keys(&storage, &t, "\"pulsar\"").await, vec!["ARCH-1"]);
    assert_eq!(
        hit_keys(&storage, &t, "\"bookkeepers\"").await,
        vec!["ARCH-1"]
    );
    assert_eq!(doc_count(&storage, &t).await, 3);
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn moved_issue_is_found_only_by_its_new_key() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue("1", "ARCH-1", "ARCH", "Moved ticket", None);
    upsert(&storage, &t, std::slice::from_ref(&i)).await;

    i.key = IssueKey::new("OPS-7");
    i.project_key = ProjectKey::new("OPS");
    upsert(&storage, &t, std::slice::from_ref(&i)).await;

    assert!(
        storage
            .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
            .await
            .expect("old")
            .is_none()
    );
    assert!(
        storage
            .get_issue_by_key(t.clone(), IssueKey::new("ops-7"))
            .await
            .expect("new")
            .is_some()
    );
    assert!(hits(&storage, &t, "\"ARCH-1\"").await.is_empty());
    let moved = hits(&storage, &t, "\"moved\"").await;
    assert!(
        moved
            .iter()
            .all(|m| m.issue_key.as_str() == "OPS-7" && m.project_key.as_str() == "OPS")
    );
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn clearing_description_text_removes_it_from_the_index() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Summary",
        Some("obsolete rollout plan"),
    );
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    assert_eq!(hit_keys(&storage, &t, "\"obsolete\"").await, vec!["ARCH-1"]);

    i.description_adf = Some(AdfDocument::from_plain_text("").into_value());
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    let stored = issue_by_id(&storage, &t, &i.id)
        .await
        .expect("read")
        .expect("present");
    assert_eq!(stored.description_adf, i.description_adf);
    assert!(
        hits(&storage, &t, "\"obsolete\"").await.is_empty(),
        "index must not retain text that is no longer in the stored description"
    );
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn description_removed_on_server_is_cleared_from_cache_and_index() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Summary",
        Some("withdrawn migration notes"),
    );
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    assert_eq!(
        hit_keys(&storage, &t, "\"withdrawn\"").await,
        vec!["ARCH-1"]
    );

    // Every full-content fetch requests `description`, so `None` means the server value is null.
    i.description_adf = None;
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    let stored = issue_by_id(&storage, &t, &i.id)
        .await
        .expect("read")
        .expect("present");
    assert!(
        stored.description_adf.is_none(),
        "a description cleared on the server must not survive in the cache"
    );
    assert!(
        hits(&storage, &t, "\"withdrawn\"").await.is_empty(),
        "a cleared description must leave the index"
    );
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn metadata_only_upsert_drops_a_previously_cached_description_and_custom_fields() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue("1", "ARCH-1", "ARCH", "Summary", Some("retained rollout"));
    i.custom_fields
        .insert("customfield_10010".into(), serde_json::json!({"value": 5}));
    upsert(&storage, &t, std::slice::from_ref(&i)).await;

    // MetadataOnly never keeps issue content, even content cached under a fuller policy.
    storage
        .upsert_issues(t.clone(), CachePolicy::MetadataOnly, vec![i.clone()])
        .await
        .expect("metadata upsert");
    let stored = issue_by_id(&storage, &t, &i.id)
        .await
        .expect("read")
        .expect("present");
    assert!(
        stored.description_adf.is_none(),
        "a cached description must not survive a MetadataOnly sync"
    );
    assert!(
        stored.custom_fields.is_empty(),
        "cached custom fields must not survive a MetadataOnly sync"
    );
    assert!(hits(&storage, &t, "\"retained\"").await.is_empty());
    assert_eq!(hit_keys(&storage, &t, "\"summary\"").await, vec!["ARCH-1"]);
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn metadata_only_insert_never_stores_custom_fields() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue("1", "ARCH-1", "ARCH", "Summary", None);
    i.custom_fields.insert(
        "customfield_10010".into(),
        serde_json::json!("secret estimate"),
    );
    storage
        .upsert_issues(t.clone(), CachePolicy::MetadataOnly, vec![i.clone()])
        .await
        .expect("metadata upsert");
    let stored = issue_by_id(&storage, &t, &i.id)
        .await
        .expect("read")
        .expect("present");
    assert!(stored.custom_fields.is_empty());
    assert_eq!(
        count(
            &storage,
            "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2 AND custom_fields_json = '{}'",
            &t,
        ).await,
        1
    );
}

#[tokio::test]
async fn metadata_only_comment_writes_remove_previously_cached_comments() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue("1", "ARCH-1", "ARCH", "Summary", None);
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    let old = comment("c-1", "1", "stalecomment", "Alice", "2026-02-02T00:00:00Z");
    let other = comment("c-2", "1", "othercomment", "Bob", "2026-02-02T01:00:00Z");
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![old, other.clone()],
        )
        .await
        .expect("full comments");
    assert_eq!(
        storage
            .list_comments(t.clone(), i.id.clone())
            .await
            .expect("comments")
            .len(),
        2
    );

    // A single comment write under MetadataOnly removes that comment's cached copy.
    storage
        .upsert_comment(
            t.clone(),
            CachePolicy::MetadataOnly,
            i.key.clone(),
            i.project_key.clone(),
            other.clone(),
        )
        .await
        .expect("metadata upsert");
    assert!(hits(&storage, &t, "\"othercomment\"").await.is_empty());
    assert_eq!(
        storage
            .list_comments(t.clone(), i.id.clone())
            .await
            .expect("comments")
            .len(),
        1
    );
    assert_fts_consistent(&storage).await;

    // A complete comment scan under MetadataOnly removes everything cached for the issue.
    let fresh = comment("c-3", "1", "freshcomment", "Carol", "2026-02-03T00:00:00Z");
    storage
        .replace_issue_comments(
            t.clone(),
            CachePolicy::MetadataOnly,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![fresh.clone()],
        )
        .await
        .expect("metadata replace");
    assert!(
        storage
            .list_comments(t.clone(), i.id.clone())
            .await
            .expect("comments")
            .is_empty()
    );
    assert!(hits(&storage, &t, "\"stalecomment\"").await.is_empty());
    assert!(hits(&storage, &t, "\"freshcomment\"").await.is_empty());
    assert_eq!(
        count(
            &storage,
            "SELECT COUNT(*) FROM search_documents WHERE account_id = ?1 AND site_id = ?2 AND source_type = 'comment'",
            &t,
        ).await,
        0
    );
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn purging_issue_content_keeps_metadata_and_other_tenants() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let a1 = seed_tenant(&storage, "acc-a", "site-1", "alpha").await;
    let a2 = seed_tenant(&storage, "acc-a", "site-2", "bravo").await;
    for s in [&a1, &a2] {
        let mut i = issue(
            "100",
            "ARCH-1",
            "ARCH",
            &format!("{} summary", s.word),
            Some(s.word),
        );
        i.assignee = Some(user("u-shared", "Shared User"));
        i.custom_fields
            .insert("customfield_10010".into(), serde_json::json!(s.word));
        upsert(&storage, &s.tenant, std::slice::from_ref(&i)).await;
    }
    let t = &a1.tenant;

    storage
        .purge_issue_content(t.clone())
        .await
        .expect("purge content");

    let stored = storage
        .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
        .await
        .expect("read")
        .expect("issue metadata remains");
    assert!(stored.description_adf.is_none());
    assert!(stored.custom_fields.is_empty());
    assert_eq!(stored.summary, "alpha summary");
    assert_eq!(stored.status.name, "Open");
    assert_eq!(
        stored.assignee.map(|a| a.account_id),
        Some(UserAccountId::new("u-shared"))
    );
    assert!(
        storage
            .list_comments(t.clone(), stored.id.clone())
            .await
            .expect("c")
            .is_empty()
    );
    assert_eq!(
        storage
            .list_projects(t.clone())
            .await
            .expect("projects")
            .len(),
        1
    );
    assert_eq!(
        count(
            &storage,
            "SELECT COUNT(*) FROM search_documents WHERE account_id = ?1 AND site_id = ?2 AND source_type IN ('description', 'comment')",
            t,
        ).await,
        0
    );
    assert!(hits(&storage, t, "\"alphacomment\"").await.is_empty());
    // Key and summary index entries are issue metadata and stay searchable.
    assert_eq!(hit_keys(&storage, t, "\"summary\"").await, vec!["ARCH-1"]);
    assert_eq!(doc_count(&storage, t).await, 2);

    // The other tenant keeps its content.
    assert_sees_only_own_data(&storage, &a2, &["alpha"]).await;
    let other = storage
        .get_issue_by_key(a2.tenant.clone(), IssueKey::new("ARCH-1"))
        .await
        .expect("read")
        .expect("present");
    assert!(other.description_adf.is_some());
    assert_eq!(other.custom_fields.len(), 1);
    assert_eq!(
        hit_keys(&storage, &a2.tenant, "\"bravo\"").await,
        vec!["ARCH-1"]
    );
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn metadata_only_policy_stores_neither_description_nor_comments() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Visible summary",
        Some("confidential body"),
    );
    storage
        .upsert_issues(t.clone(), CachePolicy::MetadataOnly, vec![i.clone()])
        .await
        .expect("upsert");
    let stored = issue_by_id(&storage, &t, &i.id)
        .await
        .expect("read")
        .expect("present");
    assert!(stored.description_adf.is_none());
    assert!(hits(&storage, &t, "\"confidential\"").await.is_empty());
    assert_eq!(hit_keys(&storage, &t, "\"visible\"").await, vec!["ARCH-1"]);

    let c = comment(
        "c-1",
        "1",
        "private remark",
        "Alice",
        "2026-02-02T00:00:00Z",
    );
    storage
        .replace_issue_comments(
            t.clone(),
            CachePolicy::MetadataOnly,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![c.clone()],
        )
        .await
        .expect("replace no-op");
    storage
        .upsert_comment(
            t.clone(),
            CachePolicy::MetadataOnly,
            i.key.clone(),
            i.project_key.clone(),
            c.clone(),
        )
        .await
        .expect("upsert no-op");
    assert!(
        storage
            .list_comments(t.clone(), i.id.clone())
            .await
            .expect("comments")
            .is_empty()
    );
    assert!(hits(&storage, &t, "\"private\"").await.is_empty());
}

#[tokio::test]
async fn disabled_policy_skips_projects_drafts_and_recents() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue("1", "ARCH-1", "ARCH", "S", None);
    storage
        .upsert_projects(
            t.clone(),
            CachePolicy::Disabled,
            vec![Project {
                id: ProjectId::new("p"),
                key: ProjectKey::new("ARCH"),
                name: "Arch".into(),
                project_type_key: None,
                style: None,
                avatar_url: None,
                is_favourite: false,
                starred_in_jira: false,
            }],
        )
        .await
        .expect("projects");
    storage
        .save_draft(
            t.clone(),
            CachePolicy::Disabled,
            (Draft {
                id: DraftId::new("d"),
                issue_id: i.id.clone(),
                issue_key: i.key.clone(),
                kind: DraftKind::IssueEdit,
                payload_json: "{}".into(),
                updated_at: Utc::now(),
            })
            .clone(),
        )
        .await
        .expect("draft");
    storage
        .record_recent_issue(t.clone(), CachePolicy::Disabled, i.clone())
        .await
        .expect("recent");
    assert!(
        storage
            .list_projects(t.clone())
            .await
            .expect("p")
            .is_empty()
    );
    assert!(
        storage
            .list_drafts_for_issue(t.clone(), i.id.clone())
            .await
            .expect("d")
            .is_empty()
    );
    assert!(
        storage
            .list_recent_issues(t.clone(), 10)
            .await
            .expect("r")
            .is_empty()
    );
}

// -----------------------------------------------------------------------------
// Eviction
// -----------------------------------------------------------------------------

#[tokio::test]
async fn reconcile_evicts_missing_issues_with_comments_and_index_entries() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let keep = issue("1", "ARCH-1", "ARCH", "Retained ticket", Some("kept body"));
    let gone = issue(
        "2",
        "ARCH-2",
        "ARCH",
        "Deleted ticket",
        Some("vanished body"),
    );
    let other = issue(
        "3",
        "OPS-1",
        "OPS",
        "Other project",
        Some("vanished elsewhere"),
    );
    upsert(&storage, &t, &[keep.clone(), gone.clone(), other.clone()]).await;
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            gone.id.clone(),
            gone.key.clone(),
            gone.project_key.clone(),
            vec![comment(
                "c-9",
                "2",
                "orphanable remark",
                "Bob",
                "2026-02-02T00:00:00Z",
            )],
        )
        .await
        .expect("comments");

    let live: HashSet<IssueId> = [keep.id.clone()].into_iter().collect();
    let evicted = storage
        .reconcile_project_membership(t.clone(), ProjectKey::new("ARCH"), live.clone())
        .await
        .expect("reconcile");
    assert_eq!(evicted, 1);

    assert!(
        issue_by_id(&storage, &t, &gone.id)
            .await
            .expect("read")
            .is_none()
    );
    assert!(
        storage
            .list_comments(t.clone(), gone.id.clone())
            .await
            .expect("comments")
            .is_empty()
    );
    assert!(hits(&storage, &t, "\"orphanable\"").await.is_empty());
    assert_eq!(hit_keys(&storage, &t, "\"vanished\"").await, vec!["OPS-1"]);
    assert!(
        issue_by_id(&storage, &t, &keep.id)
            .await
            .expect("read")
            .is_some()
    );
    assert!(
        issue_by_id(&storage, &t, &other.id)
            .await
            .expect("read")
            .is_some()
    );
    let docs_for_gone = storage
        .read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM search_documents WHERE issue_id = '2'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map_err(|e| JiraError::Storage(e.to_string()))
        })
        .await
        .expect("count");
    assert_eq!(docs_for_gone, 0);
    assert_fts_consistent(&storage).await;

    // A second pass with the same membership is a no-op.
    assert_eq!(
        storage
            .reconcile_project_membership(t.clone(), ProjectKey::new("ARCH"), live.clone())
            .await
            .expect("reconcile again"),
        0
    );
}

fn project_record(key: &str) -> Project {
    Project {
        id: ProjectId::new(format!("p-{key}")),
        key: ProjectKey::new(key),
        name: format!("{key} project"),
        project_type_key: None,
        style: None,
        avatar_url: None,
        is_favourite: false,
        starred_in_jira: false,
    }
}

fn draft_for(i: &Issue, text: &str) -> Draft {
    Draft {
        id: DraftId::new(format!("d-{}", i.id.as_str())),
        issue_id: i.id.clone(),
        issue_key: i.key.clone(),
        kind: DraftKind::Comment,
        payload_json: format!("{{\"text\":\"{text}\"}}"),
        updated_at: ts("2026-02-01T00:00:00Z"),
    }
}

fn checkpoint(scope: &str) -> SyncState {
    SyncState {
        scope: scope.into(),
        watermark: Some(ts("2026-02-03T00:00:00Z")),
        last_completed_at: Some(ts("2026-02-03T00:00:00Z")),
        indexed_issues: 1,
        indexed_comments: 0,
        comments_complete: true,
        last_error: None,
    }
}

async fn favourite_keys(storage: &SqliteStorage, t: &TenantKey) -> Vec<String> {
    sorted(
        storage
            .list_favourite_issues(t.clone())
            .await
            .expect("favourites")
            .into_iter()
            .map(|k| k.as_str().to_owned())
            .collect(),
    )
}

async fn recent_keys(storage: &SqliteStorage, t: &TenantKey) -> Vec<String> {
    sorted(
        storage
            .list_recent_issues(t.clone(), 100)
            .await
            .expect("recents")
            .into_iter()
            .map(|r| r.issue_key.as_str().to_owned())
            .collect(),
    )
}

#[tokio::test]
async fn reconcile_drops_recents_and_favourites_of_evicted_issues_but_keeps_drafts() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let keep = issue("1", "ARCH-1", "ARCH", "Retained", None);
    let gone = issue("2", "ARCH-2", "ARCH", "Deleted", None);
    upsert(&storage, &t, &[keep.clone(), gone.clone()]).await;
    for i in [&keep, &gone] {
        storage
            .record_recent_issue(t.clone(), FULL, i.clone())
            .await
            .expect("recent");
        assert!(
            storage
                .toggle_favourite_issue(t.clone(), i.key.clone())
                .await
                .expect("fav")
        );
    }
    let draft = draft_for(&gone, "unsent reply");
    storage
        .save_draft(t.clone(), FULL, draft.clone())
        .await
        .expect("draft");

    let live: HashSet<IssueId> = [keep.id.clone()].into_iter().collect();
    let evicted = storage
        .reconcile_project_membership(t.clone(), ProjectKey::new("ARCH"), live.clone())
        .await
        .expect("reconcile");

    assert_eq!(evicted, 1);
    assert_eq!(recent_keys(&storage, &t).await, vec!["ARCH-1"]);
    assert_eq!(favourite_keys(&storage, &t).await, vec!["ARCH-1"]);
    // A draft is the user's unsent text: it outlives the cached copy of its issue.
    assert_eq!(
        storage
            .list_drafts_for_issue(t.clone(), gone.id.clone())
            .await
            .expect("drafts"),
        vec![draft]
    );
}

#[tokio::test]
async fn complete_project_listing_evicts_missing_projects_with_their_data() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let other = seed_tenant(&storage, "acc-b", "site-b", "bravo").await;
    // A tenant that can still see its own OPS project keeps it.
    let still_listed = tenant(&storage, "acc-c", "site-c").await;
    storage
        .upsert_projects(still_listed.clone(), FULL, vec![project_record("OPS")])
        .await
        .expect("other projects");
    upsert(
        &storage,
        &still_listed,
        &[issue(
            "2",
            "OPS-1",
            "OPS",
            "Survivor",
            Some("survivor body"),
        )],
    )
    .await;
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![project_record("ARCH"), project_record("OPS")],
        )
        .await
        .expect("projects");
    let kept = issue("1", "ARCH-1", "ARCH", "Kept ticket", Some("kept body"));
    let gone = issue("2", "OPS-1", "OPS", "Gone ticket", Some("vanished body"));
    upsert(&storage, &t, &[kept.clone(), gone.clone()]).await;
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            gone.id.clone(),
            gone.key.clone(),
            gone.project_key.clone(),
            vec![comment(
                "c-1",
                "2",
                "orphanable remark",
                "Bob",
                "2026-02-02T00:00:00Z",
            )],
        )
        .await
        .expect("comments");
    for scope in ["project:ARCH", "project:OPS"] {
        storage
            .upsert_sync_state(t.clone(), checkpoint(scope).clone())
            .await
            .expect("checkpoint");
    }
    for i in [&kept, &gone] {
        storage
            .record_recent_issue(t.clone(), FULL, i.clone())
            .await
            .expect("recent");
        assert!(
            storage
                .toggle_favourite_issue(t.clone(), i.key.clone())
                .await
                .expect("fav")
        );
    }
    // A favourite of an issue in the project that was never cached goes too.
    assert!(
        storage
            .toggle_favourite_issue(t.clone(), IssueKey::new("OPS-77"))
            .await
            .expect("fav")
    );
    let draft = draft_for(&gone, "unsent reply");
    storage
        .save_draft(t.clone(), FULL, draft.clone())
        .await
        .expect("draft");

    let evicted = storage
        .evict_projects_missing_from(t.clone(), vec![project_record("ARCH")])
        .await
        .expect("evict");

    assert_eq!(evicted, 1);
    let keys: Vec<String> = storage
        .list_projects(t.clone())
        .await
        .expect("projects")
        .into_iter()
        .map(|p| p.key.as_str().to_owned())
        .collect();
    assert_eq!(keys, vec!["ARCH"]);
    assert_eq!(all_cached_keys(&storage, &t).await, vec!["ARCH-1"]);
    assert!(
        storage
            .list_comments(t.clone(), gone.id.clone())
            .await
            .expect("comments")
            .is_empty()
    );
    assert!(hits(&storage, &t, "\"vanished\"").await.is_empty());
    assert!(hits(&storage, &t, "\"orphanable\"").await.is_empty());
    assert_eq!(hit_keys(&storage, &t, "\"kept\"").await, vec!["ARCH-1"]);
    assert!(
        storage
            .get_sync_state(t.clone(), ("project:OPS").to_owned())
            .await
            .expect("state")
            .is_none()
    );
    assert!(
        storage
            .get_sync_state(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("state")
            .is_some()
    );
    assert_eq!(recent_keys(&storage, &t).await, vec!["ARCH-1"]);
    assert_eq!(favourite_keys(&storage, &t).await, vec!["ARCH-1"]);
    assert_eq!(
        storage
            .list_drafts_for_issue(t.clone(), gone.id.clone())
            .await
            .expect("drafts"),
        vec![draft]
    );
    assert_fts_consistent(&storage).await;
    assert_sees_only_own_data(&storage, &other, &["vanished", "orphanable"]).await;
    assert_eq!(
        storage
            .list_projects(still_listed.clone())
            .await
            .expect("other")
            .len(),
        1
    );
    assert_eq!(
        hit_keys(&storage, &still_listed, "\"survivor\"").await,
        vec!["OPS-1"]
    );

    // Evicting again with the same listing finds nothing left to remove.
    assert_eq!(
        storage
            .evict_projects_missing_from(t.clone(), vec![project_record("ARCH")])
            .await
            .expect("evict again"),
        0
    );
}

#[tokio::test]
async fn evicting_a_project_keeps_data_under_a_key_a_listed_project_now_holds() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut old = project_record("ARCH");
    old.id = ProjectId::new("p-old");
    storage
        .upsert_projects(t.clone(), FULL, vec![old])
        .await
        .expect("old project");
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Current", None)],
    )
    .await;

    // The listed project now holds the key the missing one had.
    let evicted = storage
        .evict_projects_missing_from(t.clone(), vec![project_record("ARCH")])
        .await
        .expect("evict");

    assert_eq!(evicted, 1);
    assert_eq!(all_cached_keys(&storage, &t).await, vec!["ARCH-1"]);
}

#[tokio::test]
async fn reconcile_time_is_stored_apart_from_the_checkpoint() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let at = ts("2026-03-01T00:00:00Z");
    let read = async |t: &TenantKey| {
        storage
            .last_reconciled_at(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("read reconcile time")
    };

    // Recording needs an existing sync record: it never creates one.
    storage
        .record_reconciled_at(t.clone(), ("project:ARCH").to_owned(), at)
        .await
        .expect("record without a row");
    assert!(
        storage
            .get_sync_state(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("state")
            .is_none()
    );
    assert_eq!(read(&t).await, None);

    storage
        .upsert_sync_state(t.clone(), checkpoint("project:ARCH").clone())
        .await
        .expect("checkpoint");
    assert_eq!(read(&t).await, None);
    storage
        .record_reconciled_at(t.clone(), ("project:ARCH").to_owned(), at)
        .await
        .expect("record");
    assert_eq!(read(&t).await, Some(at));

    // A later checkpoint write keeps it; another tenant has none.
    storage
        .upsert_sync_state(t.clone(), checkpoint("project:ARCH").clone())
        .await
        .expect("checkpoint again");
    assert_eq!(read(&t).await, Some(at));
    let other = tenant(&storage, "acc-b", "site-b").await;
    assert_eq!(read(&other).await, None);
}

// -----------------------------------------------------------------------------
// Comments
// -----------------------------------------------------------------------------

#[tokio::test]
async fn replacing_comments_reindexes_edits_and_drops_deletions() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue("1", "ARCH-1", "ARCH", "Ticket", None);
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    let first = [
        comment(
            "c-1",
            "1",
            "original wording",
            "Alice",
            "2026-02-02T00:00:00Z",
        ),
        comment("c-2", "1", "soon deleted", "Bob", "2026-02-03T00:00:00Z"),
    ];
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            first.to_vec(),
        )
        .await
        .expect("first");
    assert_eq!(
        issue_by_id(&storage, &t, &i.id)
            .await
            .expect("r")
            .expect("p")
            .comment_count,
        2
    );

    let edited = [comment(
        "c-1",
        "1",
        "revised wording",
        "Alice",
        "2026-02-02T00:00:00Z",
    )];
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            edited.to_vec(),
        )
        .await
        .expect("second");
    assert!(hits(&storage, &t, "\"original\"").await.is_empty());
    assert!(hits(&storage, &t, "\"deleted\"").await.is_empty());
    assert_eq!(hits(&storage, &t, "\"revised\"").await.len(), 1);
    let comments = storage
        .list_comments(t.clone(), i.id.clone())
        .await
        .expect("comments");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body_adf, edited[0].body_adf);
    assert_eq!(
        issue_by_id(&storage, &t, &i.id)
            .await
            .expect("r")
            .expect("p")
            .comment_count,
        1
    );
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn single_comment_upsert_is_idempotent_and_ordered_by_creation() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue("1", "ARCH-1", "ARCH", "Ticket", None);
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    let later = comment("c-2", "1", "second remark", "Bob", "2026-02-05T00:00:00Z");
    let earlier = comment("c-1", "1", "first remark", "Alice", "2026-02-04T00:00:00Z");
    for c in [&later, &earlier, &later] {
        storage
            .upsert_comment(
                t.clone(),
                FULL,
                i.key.clone(),
                i.project_key.clone(),
                c.clone(),
            )
            .await
            .expect("upsert comment");
    }
    let ids: Vec<String> = storage
        .list_comments(t.clone(), i.id.clone())
        .await
        .expect("comments")
        .into_iter()
        .map(|c| c.id.as_str().to_owned())
        .collect();
    assert_eq!(ids, vec!["c-1", "c-2"]);
    assert_eq!(hits(&storage, &t, "\"remark\"").await.len(), 2);
    assert_fts_consistent(&storage).await;
}

// -----------------------------------------------------------------------------
// Search queries
// -----------------------------------------------------------------------------

#[tokio::test]
async fn search_matches_reference_their_source_document() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Ledger summary",
        Some("ledger description"),
    );
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![comment(
                "c-42",
                "1",
                "ledger comment",
                "Alice",
                "2026-02-02T00:00:00Z",
            )],
        )
        .await
        .expect("comments");

    let matches = hits(&storage, &t, "\"ledger\"").await;
    assert_eq!(matches.len(), 3);
    for m in &matches {
        assert_eq!(m.issue_key.as_str(), "ARCH-1");
        assert!(
            m.snippet.to_lowercase().contains("«ledger»"),
            "snippet {:?}",
            m.snippet
        );
        match m.source_type {
            SearchFieldKind::Comment => {
                assert_eq!(m.source_id, "c-42");
                assert_eq!(m.author.as_deref(), Some("Alice"));
            }
            SearchFieldKind::Summary | SearchFieldKind::Description => {
                assert_eq!(m.source_id, "1");
                assert!(m.author.is_none());
            }
            SearchFieldKind::Key => panic!("key document must not match 'ledger'"),
        }
    }
}

#[tokio::test]
async fn search_filters_narrow_by_project_status_assignee_and_field() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut a = issue("1", "ARCH-1", "ARCH", "Cache warmup", Some("cache body"));
    a.assignee = Some(user("u-1", "Alice"));
    let mut b = issue("2", "OPS-1", "OPS", "Cache eviction", None);
    b.status.name = "Done".into();
    upsert(&storage, &t, &[a, b]).await;

    let run = async |filter: SearchFilter| -> Vec<String> {
        let mut keys: Vec<String> =
            search(&storage, &t, TextMatch::Fts("\"cache\"".to_owned()), filter)
                .await
                .expect("fts")
                .into_iter()
                .map(|m| m.issue_key.as_str().to_owned())
                .collect();
        keys.sort();
        keys.dedup();
        keys
    };
    assert_eq!(
        run(SearchFilter {
            project_key: Some(ProjectKey::new("OPS")),
            ..SearchFilter::default()
        })
        .await,
        vec!["OPS-1"]
    );
    assert_eq!(
        run(SearchFilter {
            status_name: Some("dOnE".into()),
            ..SearchFilter::default()
        })
        .await,
        vec!["OPS-1"]
    );
    assert_eq!(
        run(SearchFilter {
            assignee_account_id: Some(UserAccountId::new("u-1")),
            ..SearchFilter::default()
        })
        .await,
        vec!["ARCH-1"]
    );
    assert_eq!(
        run(SearchFilter {
            field_kind: Some(SearchFieldKind::Description),
            ..SearchFilter::default()
        })
        .await,
        vec!["ARCH-1"]
    );
}

#[tokio::test]
async fn cached_issue_types_keep_their_hierarchy_level_and_older_rows_still_read() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut epic = issue("1", "ARCH-1", "ARCH", "Épica de pagos", None);
    epic.issue_type = IssueType {
        id: "10000".into(),
        name: "Épica".into(),
        subtask: false,
        hierarchy_level: Some(1),
    };
    let older = issue("2", "ARCH-2", "ARCH", "Cached earlier", None);
    upsert(&storage, &t, &[epic, older]).await;
    // A row stored before hierarchy levels were recorded.
    on_writer(&storage, |conn| {
        conn.execute(
            "UPDATE issues SET issue_type_json = ?1 WHERE issue_key = 'ARCH-2'",
            params![r#"{"id":"10000","name":"Epic","subtask":false}"#],
        )
        .expect("store an older row");
    })
    .await;

    let read = async |key: &str| {
        storage
            .get_issue_by_key(t.clone(), IssueKey::new(key))
            .await
            .expect("read")
            .expect("cached")
            .issue_type
    };
    let epic = read("ARCH-1").await;
    assert_eq!(epic.hierarchy_level, Some(1));
    assert!(epic.is_epic());
    let older = read("ARCH-2").await;
    assert_eq!(older.name, "Epic", "not replaced by the Task stand-in");
    assert_eq!(older.hierarchy_level, None);
    assert!(older.is_epic());
}

#[tokio::test]
async fn search_filter_narrows_by_issue_type_name() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let task = issue("1", "ARCH-1", "ARCH", "Ledger task", Some("ledger body"));
    let mut bug = issue("2", "ARCH-2", "ARCH", "Ledger bug", Some("ledger body"));
    bug.issue_type = IssueType {
        id: "10004".into(),
        name: "Bug".into(),
        subtask: false,
        hierarchy_level: None,
    };
    upsert(&storage, &t, &[task, bug]).await;

    let filter = SearchFilter {
        issue_type: Some("bUg".into()),
        ..SearchFilter::default()
    };
    let keys = |matches: Vec<RawSearchMatch>| -> Vec<String> {
        let mut keys: Vec<String> = matches
            .into_iter()
            .map(|m| m.issue_key.as_str().to_owned())
            .collect();
        keys.sort();
        keys.dedup();
        keys
    };
    assert_eq!(
        keys(
            search(
                &storage,
                &t,
                TextMatch::Fts("\"ledger\"".to_owned()),
                filter.clone()
            )
            .await
            .expect("fts")
        ),
        vec!["ARCH-2"]
    );
    assert_eq!(
        keys(
            search(
                &storage,
                &t,
                TextMatch::Literal("ledger".to_owned()),
                filter.clone()
            )
            .await
            .expect("literal")
        ),
        vec!["ARCH-2"]
    );
}

#[tokio::test]
async fn malformed_fts_expression_is_an_error_and_storage_stays_usable() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Healthy", None)],
    )
    .await;
    for bad in ["\"unbalanced", "AND", "NEAR(", "a OR", "*", "ARCH-1"] {
        let result = search(
            &storage,
            &t,
            TextMatch::Fts(bad.to_owned()),
            SearchFilter::default(),
        )
        .await;
        assert!(
            matches!(result, Err(JiraError::Storage(_)) | Ok(_)),
            "{bad:?} must not panic"
        );
    }
    assert!(matches!(
        search(
            &storage,
            &t,
            TextMatch::Fts("\"unbalanced".to_owned()),
            SearchFilter::default()
        )
        .await,
        Err(JiraError::Storage(_))
    ));
    assert_eq!(hit_keys(&storage, &t, "\"healthy\"").await, vec!["ARCH-1"]);
}

/// One tenant's search results keep their order and scores whatever another caches (#92).
/// BM25 weighs a term by how many documents of its index hold it, so when the tenants shared
/// an index, another tenant's use of a term could flatten the scores of this one's matches.
#[tokio::test]
async fn another_tenants_documents_do_not_change_search_ranking() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let a = tenant(&storage, "acc-a", "site-1").await;
    let b = tenant(&storage, "acc-b", "site-1").await;
    // ARCH-2 is the better match. With equal scores ARCH-1 would come first, by its ID.
    let mut issues = vec![
        issue(
            "1",
            "ARCH-1",
            "ARCH",
            "Review the notes on timeouts, retries, caching and latency from the last workshop",
            None,
        ),
        issue("2", "ARCH-2", "ARCH", "Latency", None),
    ];
    issues.extend((3..20).map(|n| {
        issue(
            &n.to_string(),
            &format!("ARCH-{n}"),
            "ARCH",
            "Unrelated work",
            None,
        )
    }));
    upsert(&storage, &b, &issues).await;
    let before = scores(&storage, &b, "\"latency\"").await;
    let keys: Vec<&str> = before.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, ["ARCH-2", "ARCH-1"]);

    // The other tenant, whose documents nearly all hold the term.
    let flood: Vec<Issue> = (1..=100)
        .map(|n| {
            issue(
                &n.to_string(),
                &format!("OPS-{n}"),
                "OPS",
                "Latency alert",
                Some("High latency"),
            )
        })
        .collect();
    upsert(&storage, &a, &flood).await;

    assert_eq!(scores(&storage, &b, "\"latency\"").await, before);
}

/// The tenant's matches for `expr`, with their scores, best first.
async fn scores(storage: &SqliteStorage, t: &TenantKey, expr: &str) -> Vec<(String, f64)> {
    hits(storage, t, expr)
        .await
        .into_iter()
        .map(|m| (m.issue_key.as_str().to_owned(), m.score))
        .collect()
}

/// A tenant's index goes whole when it is purged (#92), and the other tenant's searches are
/// left as they were. A tenant without an index finds nothing, and gets a new one as soon as
/// something is cached for it.
#[tokio::test]
async fn purging_a_tenant_drops_only_its_own_search_index() {
    for remove_account_record in [false, true] {
        let storage = SqliteStorage::open_in_memory().expect("open");
        // Jira's account IDs hold punctuation, and nothing in an ID may reach the SQL.
        let a = tenant(&storage, "557058:o'neil\"; --", "site-1").await;
        let b = tenant(&storage, "acc-b", "site-1").await;
        assert!(hits(&storage, &a, "\"latency\"").await.is_empty());
        upsert(&storage, &a, &[issue("1", "OPS-1", "OPS", "Latency", None)]).await;
        upsert(
            &storage,
            &b,
            &[issue("1", "ARCH-1", "ARCH", "Latency", None)],
        )
        .await;
        assert_eq!(hit_keys(&storage, &a, "\"latency\"").await, ["OPS-1"]);
        let before = scores(&storage, &b, "\"latency\"").await;
        assert_eq!(on_writer(&storage, fts_tables).await.len(), 2);

        storage
            .purge_tenant(a.clone(), remove_account_record)
            .await
            .expect("purge");

        assert_eq!(on_writer(&storage, fts_tables).await.len(), 1);
        let views = on_writer(&storage, |conn| {
            strings(conn, "SELECT name FROM sqlite_master WHERE type = 'view'")
        })
        .await;
        assert_eq!(views.len(), 1);
        assert!(hits(&storage, &a, "\"latency\"").await.is_empty());
        assert_eq!(scores(&storage, &b, "\"latency\"").await, before);
        assert_fts_consistent(&storage).await;

        let a = tenant(&storage, a.account_id.as_str(), "site-1").await;
        upsert(&storage, &a, &[issue("2", "OPS-2", "OPS", "Latency", None)]).await;
        assert_eq!(hit_keys(&storage, &a, "\"latency\"").await, ["OPS-2"]);
        assert_fts_consistent(&storage).await;
    }
}

/// Caches an issue with a comment for each of two tenants in a new file database.
async fn two_tenant_cache(path: &Path) -> (TenantKey, TenantKey) {
    let storage = SqliteStorage::open_file(path, &test_database_key()).expect("open");
    let a = tenant(&storage, "557058:o'neil", "site-1").await;
    let b = tenant(&storage, "acc-b", "site-1").await;
    for (t, key, project) in [(&a, "OPS-1", "OPS"), (&b, "ARCH-1", "ARCH")] {
        let i = issue("1", key, project, "Latency alert", Some("Slow queries"));
        upsert(&storage, t, std::slice::from_ref(&i)).await;
        storage
            .upsert_comment(
                t.clone(),
                FULL,
                i.key.clone(),
                i.project_key.clone(),
                comment(
                    "c1",
                    "1",
                    "Restart the proxy",
                    "Alice",
                    "2026-02-02T00:00:00Z",
                ),
            )
            .await
            .expect("comment");
    }
    (a, b)
}

/// A cache from before migration 0003 keeps every tenant's search results: each gets an index
/// of its own, and the shared one goes and does not come back (#92).
#[tokio::test]
async fn opening_a_cache_with_a_shared_index_gives_each_tenant_its_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let (a, b) = two_tenant_cache(&path).await;
    {
        let old = keyed_connection(&path);
        for name in fts_tables(&old) {
            old.execute_batch(&format!("DROP TABLE {name}"))
                .expect("drop index");
        }
        for name in strings(&old, "SELECT name FROM sqlite_master WHERE type = 'view'") {
            old.execute_batch(&format!("DROP VIEW {name}"))
                .expect("drop view");
        }
        old.execute_batch(&format!(
            "DROP TABLE IF EXISTS search_indexes;
             DELETE FROM schema_migrations WHERE version = 3;
             {SHARED_INDEX}
             INSERT INTO search_fts(search_fts) VALUES('rebuild');"
        ))
        .expect("version 2 schema");
        assert_eq!(fts_tables(&old), ["search_fts"]);
    }

    for opening in ["upgrade", "open again"] {
        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect(opening);
        for (t, key) in [(&a, "OPS-1"), (&b, "ARCH-1")] {
            for term in ["\"latency\"", "\"queries\"", "\"proxy\""] {
                assert_eq!(
                    hit_keys(&storage, t, term).await,
                    [key],
                    "{opening}: {term}"
                );
            }
        }
        assert_fts_consistent(&storage).await;
        let versions = on_writer(&storage, |conn| {
            strings(
                conn,
                "SELECT version FROM schema_migrations ORDER BY version",
            )
        })
        .await;
        assert_eq!(versions, ["1", "2", "3", "4", "5", "6"], "{opening}");
        // Numbers are never used again, so the first two show the indexes were made only once.
        let indexes = on_writer(&storage, fts_tables).await;
        assert_eq!(indexes, ["search_fts_1", "search_fts_2"], "{opening}");
    }
}

/// An older build opening an upgraded cache makes the shared index again and keeps only that
/// one in step. The next start of this version then rebuilds the tenants' indexes, so none is
/// left with entries whose documents have changed (#92).
#[tokio::test]
async fn a_cache_an_older_build_has_written_to_is_indexed_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let (a, b) = two_tenant_cache(&path).await;
    {
        let old = keyed_connection(&path);
        old.execute_batch(SHARED_INDEX).expect("shared index");
        old.execute(
            "UPDATE search_documents SET extracted_text = 'Renamed'
             WHERE account_id = ?1 AND source_type = 'summary'",
            [b.account_id.as_str()],
        )
        .expect("edit");
        old.execute(
            "DELETE FROM search_documents WHERE account_id = ?1",
            [a.account_id.as_str()],
        )
        .expect("purge");
    }

    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open");

    assert!(hits(&storage, &a, "\"latency\"").await.is_empty());
    assert!(hits(&storage, &b, "\"latency\"").await.is_empty());
    assert_eq!(hit_keys(&storage, &b, "\"renamed\"").await, ["ARCH-1"]);
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn literal_search_matches_punctuated_identifiers_with_bounded_excerpt() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let long_prefix = "lorem ipsum ".repeat(10);
    upsert(
        &storage,
        &t,
        &[issue(
            "1",
            "ARCH-1",
            "ARCH",
            "Trace",
            Some(&format!(
                "{long_prefix}failure at Foo::bar() in com/example/x.rs"
            )),
        )],
    )
    .await;
    let matches = search(
        &storage,
        &t,
        TextMatch::Literal("foo::BAR()".to_owned()),
        SearchFilter::default(),
    )
    .await
    .expect("literal");
    assert_eq!(matches.len(), 1);
    let snippet = &matches[0].snippet;
    assert!(snippet.starts_with('…'));
    assert!(snippet.contains("Foo::bar()"));
    assert!(snippet.chars().count() <= 141);
}

#[tokio::test]
async fn literal_search_tolerates_case_folding_that_changes_byte_length() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "TR-1", "TR", "İstanbul çalışma planı", None)],
    )
    .await;
    let matches = search(
        &storage,
        &t,
        TextMatch::Literal("çalış".to_owned()),
        SearchFilter::default(),
    )
    .await
    .expect("literal search must not fail");
    assert_eq!(matches.len(), 1);
    assert!(matches[0].snippet.contains("çalışma"));
    // The connection must remain usable afterwards (no poisoned mutex).
    assert!(
        storage
            .list_issues(t.clone(), None, None, 10, 0)
            .await
            .is_ok()
    );
}

#[test]
fn literal_excerpt_is_char_boundary_safe() {
    assert_eq!(build_literal_excerpt("İİİİx", "x", 140), "İİİİx");
    let long = format!("{}needle tail", "İ".repeat(60));
    let excerpt = build_literal_excerpt(&long, "NEEDLE", 60);
    assert!(excerpt.starts_with('…'));
    assert!(excerpt.contains("needle"));
    assert_eq!(build_literal_excerpt("abc", "zzz", 2), "ab");
}

#[tokio::test]
async fn quick_lookup_ranks_exact_key_then_prefix_then_summary() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut prefix = issue("2", "ARCH-12", "ARCH", "Prefix match", None);
    prefix.updated_at = ts("2026-03-01T00:00:00Z");
    let mut summary = issue("3", "OPS-5", "OPS", "Mentions arch-1 in summary", None);
    summary.updated_at = ts("2026-04-01T00:00:00Z");
    let exact = issue("1", "ARCH-1", "ARCH", "Exact match", None);
    upsert(&storage, &t, &[summary, prefix, exact]).await;

    let keys: Vec<String> = storage
        .quick_lookup_issues(t.clone(), ("  arch-1 ").to_owned(), 10)
        .await
        .expect("lookup")
        .into_iter()
        .map(|i| i.key.as_str().to_owned())
        .collect();
    assert_eq!(keys, vec!["ARCH-1", "ARCH-12", "OPS-5"]);
    assert_eq!(
        storage
            .quick_lookup_issues(t.clone(), ("arch-1").to_owned(), 1)
            .await
            .expect("l")
            .len(),
        1
    );
}

#[tokio::test]
async fn quick_lookup_treats_like_wildcards_literally() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            issue(
                "1",
                "ARCH-1",
                "ARCH",
                "Raise quota to 50% for tenants",
                None,
            ),
            issue(
                "2",
                "ARCH-2",
                "ARCH",
                "Raise quota to 500 for tenants",
                None,
            ),
            issue("3", "ARCH-3", "ARCH", "Rename snake_case field", None),
            issue("4", "ARCH-4", "ARCH", "Rename snakeXcase field", None),
            issue("5", "ARCH-5", "ARCH", "Escape C:\\temp path", None),
            issue("6", "ARCH-6", "ARCH", "Escape C:temp path", None),
        ],
    )
    .await;
    let lookup = async |q: &str| -> Vec<String> {
        let mut keys: Vec<String> = storage
            .quick_lookup_issues(t.clone(), q.to_owned(), 10)
            .await
            .expect("lookup")
            .into_iter()
            .map(|i| i.key.as_str().to_owned())
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(lookup("50%").await, vec!["ARCH-1"]);
    assert_eq!(lookup("snake_case").await, vec!["ARCH-3"]);
    assert_eq!(lookup("C:\\temp").await, vec!["ARCH-5"]);
    assert_eq!(
        lookup("%").await,
        vec!["ARCH-1"],
        "a bare % must not match everything"
    );
    assert_eq!(
        lookup("_").await,
        vec!["ARCH-3"],
        "a bare _ must not match everything"
    );
}

#[tokio::test]
async fn list_issues_filters_and_paginates_newest_first() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut issues = Vec::new();
    for n in 1..=5 {
        let mut i = issue(&n.to_string(), &format!("ARCH-{n}"), "ARCH", "S", None);
        i.updated_at = ts(&format!("2026-02-0{n}T00:00:00Z"));
        issues.push(i);
    }
    issues.push(issue("9", "OPS-9", "OPS", "S", None));
    upsert(&storage, &t, &issues).await;

    let page = async |offset| -> Vec<String> {
        storage
            .list_issues(t.clone(), Some(ProjectKey::new("ARCH")), None, 2, offset)
            .await
            .expect("list")
            .into_iter()
            .map(|i| i.key.as_str().to_owned())
            .collect()
    };
    assert_eq!(page(0).await, vec!["ARCH-5", "ARCH-4"]);
    assert_eq!(page(2).await, vec!["ARCH-3", "ARCH-2"]);
    assert_eq!(page(4).await, vec!["ARCH-1"]);
    assert!(page(6).await.is_empty());
}

// -----------------------------------------------------------------------------
// Structured cached issue queries (offline lists, issue #7)
// -----------------------------------------------------------------------------

async fn query_keys(
    storage: &SqliteStorage,
    t: &TenantKey,
    query: &CachedIssueQuery,
    limit: usize,
) -> Vec<String> {
    storage
        .query_cached_issues(t.clone(), query.clone(), limit, 0)
        .await
        .expect("cached query")
        .into_iter()
        .map(|i| i.key.as_str().to_owned())
        .collect()
}

#[tokio::test]
async fn cached_query_offsets_page_through_ties_without_gaps_or_repeats() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc", "site").await;
    // Every issue shares one updated time, so only the tiebreak orders them.
    let issues: Vec<Issue> = (1..=250)
        .map(|n| issue(&n.to_string(), &format!("ARCH-{n}"), "ARCH", "paged", None))
        .collect();
    upsert(&storage, &t, &issues).await;
    let query = CachedIssueQuery {
        project_key: Some(ProjectKey::new("ARCH")),
        sort: (SortField::Updated, SortDirection::Desc),
        ..CachedIssueQuery::default()
    };
    let page = async |offset| {
        storage
            .query_cached_issues(t.clone(), query.clone(), 201, offset)
            .await
            .expect("cached query")
    };

    let first = page(0).await;
    assert_eq!(first.len(), 201, "one row past the page shows more remain");
    let second = page(200).await;
    assert_eq!(second.len(), 50);
    let mut keys: Vec<String> = first[..200]
        .iter()
        .chain(&second)
        .map(|i| i.key.as_str().to_owned())
        .collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 250);
}

async fn all_cached_keys(storage: &SqliteStorage, t: &TenantKey) -> Vec<String> {
    let mut keys: Vec<String> = storage
        .list_issues(t.clone(), None, None, 10_000, 0)
        .await
        .expect("list")
        .into_iter()
        .map(|i| i.key.as_str().to_owned())
        .collect();
    keys.sort();
    keys
}

fn sorted(mut keys: Vec<String>) -> Vec<String> {
    keys.sort();
    keys
}

fn with_status(mut i: Issue, name: &str, category: StatusCategory) -> Issue {
    i.status = Status {
        id: StatusId::new(name),
        name: name.into(),
        category,
    };
    i
}

fn with_type(mut i: Issue, name: &str) -> Issue {
    i.issue_type = IssueType {
        id: name.to_lowercase(),
        name: name.into(),
        subtask: false,
        hierarchy_level: None,
    };
    i
}

#[tokio::test]
async fn cached_query_filters_by_project() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-1", "ARCH", "S", None),
            issue("2", "OPS-2", "OPS", "S", None),
        ],
    )
    .await;
    assert_eq!(all_cached_keys(&storage, &t).await, vec!["ARCH-1", "OPS-2"]);

    let query = CachedIssueQuery {
        project_key: Some(ProjectKey::new("ARCH")),
        ..CachedIssueQuery::default()
    };
    assert_eq!(query_keys(&storage, &t, &query, 50).await, vec!["ARCH-1"]);
}

#[tokio::test]
async fn cached_query_filters_by_assignee() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut mine = issue("1", "ARCH-1", "ARCH", "S", None);
    mine.assignee = Some(user("user:me", "Me"));
    let mut theirs = issue("2", "ARCH-2", "ARCH", "S", None);
    theirs.assignee = Some(user("user:other", "Other"));
    let unassigned = issue("3", "ARCH-3", "ARCH", "S", None);
    upsert(&storage, &t, &[mine, theirs, unassigned]).await;
    assert_eq!(all_cached_keys(&storage, &t).await.len(), 3);

    let query = CachedIssueQuery {
        assignee: Some(UserAccountId::new("user:me")),
        ..CachedIssueQuery::default()
    };
    assert_eq!(query_keys(&storage, &t, &query, 50).await, vec!["ARCH-1"]);
}

/// The Assignee chip offline (#5): the user's own issues and unassigned ones are found only in
/// the tenant asked for, never in another site or account that has the same user or keys.
#[tokio::test]
async fn cached_assignee_filters_stay_within_the_tenant() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let other_site = tenant(&storage, "acc", "site-2").await;
    let other_account = tenant(&storage, "acc-2", "site").await;
    let assigned = |id: &str, key: &str, to: Option<&str>| {
        let mut i = issue(id, key, "ARCH", "S", None);
        i.assignee = to.map(|to| user(to, "Someone"));
        i
    };
    for (tk, prefix) in [(&t, "a"), (&other_site, "b"), (&other_account, "c")] {
        upsert(
            &storage,
            tk,
            &[
                assigned(&format!("{prefix}1"), "ARCH-1", Some("user:me")),
                assigned(&format!("{prefix}2"), "ARCH-2", Some("user:other")),
                assigned(&format!("{prefix}3"), "ARCH-3", None),
            ],
        )
        .await;
    }
    // A fourth issue in this tenant only, so another tenant's rows would show in the counts.
    upsert(&storage, &t, &[assigned("a4", "ARCH-4", None)]).await;

    let unassigned = CachedIssueQuery {
        project_key: Some(ProjectKey::new("ARCH")),
        unassigned: true,
        sort: (SortField::Key, SortDirection::Asc),
        ..CachedIssueQuery::default()
    };
    assert_eq!(
        query_keys(&storage, &t, &unassigned, 50).await,
        vec!["ARCH-3", "ARCH-4"]
    );
    let mine = CachedIssueQuery {
        assignee: Some(UserAccountId::new("user:me")),
        unassigned: false,
        ..unassigned.clone()
    };
    assert_eq!(query_keys(&storage, &t, &mine, 50).await, vec!["ARCH-1"]);
    for other in [&other_site, &other_account] {
        assert_eq!(
            query_keys(&storage, other, &unassigned, 50).await,
            vec!["ARCH-3"],
            "{other:?}"
        );
        assert_eq!(query_keys(&storage, other, &mine, 50).await, vec!["ARCH-1"]);
    }
}

#[tokio::test]
async fn cached_query_matches_status_name_ignoring_case() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            with_status(
                issue("1", "ARCH-1", "ARCH", "S", None),
                "In Progress",
                StatusCategory::InProgress,
            ),
            with_status(
                issue("2", "ARCH-2", "ARCH", "S", None),
                "In Review",
                StatusCategory::InProgress,
            ),
        ],
    )
    .await;
    assert_eq!(all_cached_keys(&storage, &t).await.len(), 2);

    let query = CachedIssueQuery {
        status_name: Some("in PROGRESS".into()),
        ..CachedIssueQuery::default()
    };
    assert_eq!(query_keys(&storage, &t, &query, 50).await, vec!["ARCH-1"]);
}

#[tokio::test]
async fn cached_query_can_exclude_done_issues() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            with_status(
                issue("1", "ARCH-1", "ARCH", "S", None),
                "To Do",
                StatusCategory::ToDo,
            ),
            with_status(
                issue("2", "ARCH-2", "ARCH", "S", None),
                "Done",
                StatusCategory::Done,
            ),
            with_status(
                issue("3", "ARCH-3", "ARCH", "S", None),
                "Closed",
                StatusCategory::Done,
            ),
            with_status(
                issue("4", "ARCH-4", "ARCH", "S", None),
                "Building",
                StatusCategory::InProgress,
            ),
        ],
    )
    .await;
    assert_eq!(all_cached_keys(&storage, &t).await.len(), 4);

    let query = CachedIssueQuery {
        exclude_done: true,
        ..CachedIssueQuery::default()
    };
    assert_eq!(
        sorted(query_keys(&storage, &t, &query, 50).await),
        vec!["ARCH-1", "ARCH-4"]
    );
}

#[tokio::test]
async fn cached_query_matches_issue_type_ignoring_case() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            with_type(issue("1", "ARCH-1", "ARCH", "S", None), "Bug"),
            with_type(issue("2", "ARCH-2", "ARCH", "S", None), "Story"),
        ],
    )
    .await;
    assert_eq!(all_cached_keys(&storage, &t).await.len(), 2);

    let query = CachedIssueQuery {
        issue_type_name: Some("bUG".into()),
        ..CachedIssueQuery::default()
    };
    assert_eq!(query_keys(&storage, &t, &query, 50).await, vec!["ARCH-1"]);
}

#[tokio::test]
async fn cached_query_filters_before_applying_the_limit() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut old_bug = with_type(issue("1", "ARCH-1", "ARCH", "S", None), "Bug");
    old_bug.updated_at = ts("2026-01-01T00:00:00Z");
    let mut issues = vec![old_bug];
    // More newer non-matching issues than the limit.
    for n in 2..=6 {
        let mut task = issue(&n.to_string(), &format!("ARCH-{n}"), "ARCH", "S", None);
        task.updated_at = ts(&format!("2026-03-0{n}T00:00:00Z"));
        issues.push(task);
    }
    upsert(&storage, &t, &issues).await;
    assert_eq!(
        query_keys(&storage, &t, &CachedIssueQuery::default(), 3).await,
        vec!["ARCH-6", "ARCH-5", "ARCH-4"],
        "the newest rows do not match, so a filter applied after the limit finds nothing"
    );

    let query = CachedIssueQuery {
        issue_type_name: Some("Bug".into()),
        ..CachedIssueQuery::default()
    };
    assert_eq!(query_keys(&storage, &t, &query, 3).await, vec!["ARCH-1"]);
}

#[tokio::test]
async fn cached_query_sorts_keys_numerically_both_ways() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut issues = Vec::new();
    // Most recently updated first would give ARCH-100, ARCH-9, OPS-2, ARCH-99.
    for (n, (id, key, project)) in [
        ("1", "ARCH-99", "ARCH"),
        ("2", "OPS-2", "OPS"),
        ("3", "ARCH-9", "ARCH"),
        ("4", "ARCH-100", "ARCH"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut i = issue(id, key, project, "S", None);
        i.updated_at = ts(&format!("2026-02-0{}T00:00:00Z", n + 1));
        issues.push(i);
    }
    upsert(&storage, &t, &issues).await;

    let by_key = |dir| CachedIssueQuery {
        sort: (SortField::Key, dir),
        ..CachedIssueQuery::default()
    };
    assert_eq!(
        query_keys(&storage, &t, &by_key(SortDirection::Asc), 50).await,
        vec!["ARCH-9", "ARCH-99", "ARCH-100", "OPS-2"]
    );
    assert_eq!(
        query_keys(&storage, &t, &by_key(SortDirection::Desc), 50).await,
        vec!["OPS-2", "ARCH-100", "ARCH-99", "ARCH-9"]
    );
}

#[tokio::test]
async fn cached_query_sorts_by_created_and_updated_with_a_numeric_key_tiebreak() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut a = issue("1", "ARCH-100", "ARCH", "S", None);
    a.created_at = ts("2026-01-01T00:00:00Z");
    a.updated_at = ts("2026-02-03T00:00:00Z");
    let mut b = issue("2", "ARCH-99", "ARCH", "S", None);
    b.created_at = ts("2026-01-01T00:00:00Z");
    b.updated_at = ts("2026-02-01T00:00:00Z");
    let mut c = issue("3", "ARCH-5", "ARCH", "S", None);
    c.created_at = ts("2026-01-03T00:00:00Z");
    c.updated_at = ts("2026-02-02T00:00:00Z");
    upsert(&storage, &t, &[a, b, c]).await;

    let by = |field, dir| CachedIssueQuery {
        sort: (field, dir),
        ..CachedIssueQuery::default()
    };
    assert_eq!(
        query_keys(
            &storage,
            &t,
            &by(SortField::Updated, SortDirection::Desc),
            50
        )
        .await,
        vec!["ARCH-100", "ARCH-5", "ARCH-99"]
    );
    assert_eq!(
        query_keys(
            &storage,
            &t,
            &by(SortField::Updated, SortDirection::Asc),
            50
        )
        .await,
        vec!["ARCH-99", "ARCH-5", "ARCH-100"]
    );
    // ARCH-99 and ARCH-100 were created together: the key breaks the tie, in numeric order.
    assert_eq!(
        query_keys(
            &storage,
            &t,
            &by(SortField::Created, SortDirection::Desc),
            50
        )
        .await,
        vec!["ARCH-5", "ARCH-99", "ARCH-100"]
    );
    assert_eq!(
        query_keys(
            &storage,
            &t,
            &by(SortField::Created, SortDirection::Asc),
            50
        )
        .await,
        vec!["ARCH-99", "ARCH-100", "ARCH-5"]
    );
}

#[tokio::test]
async fn cached_query_refuses_priority_status_and_type_sort() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(&storage, &t, &[issue("1", "ARCH-1", "ARCH", "S", None)]).await;

    for (field, operation) in [
        (SortField::Priority, "sort by priority"),
        (SortField::Status, "sort by status"),
        (SortField::IssueType, "sort by type"),
    ] {
        let query = CachedIssueQuery {
            sort: (field, SortDirection::Asc),
            ..CachedIssueQuery::default()
        };
        match storage
            .query_cached_issues(t.clone(), query.clone(), 50, 0)
            .await
        {
            Err(JiraError::Offline { operation: op }) => assert_eq!(op, operation),
            other => panic!("{field:?} sort must be refused offline, got {other:?}"),
        }
    }
}

/// Summaries sort alphabetically ignoring case, with the key breaking ties (#4).
#[tokio::test]
async fn cached_query_sorts_by_summary_ignoring_case() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-10", "ARCH", "beta", None),
            issue("2", "ARCH-2", "ARCH", "Alpha", None),
            issue("3", "ARCH-9", "ARCH", "beta", None),
            issue("4", "ARCH-4", "ARCH", "Gamma", None),
        ],
    )
    .await;

    let by = |dir| CachedIssueQuery {
        sort: (SortField::Summary, dir),
        ..CachedIssueQuery::default()
    };
    assert_eq!(
        query_keys(&storage, &t, &by(SortDirection::Asc), 50).await,
        vec!["ARCH-2", "ARCH-9", "ARCH-10", "ARCH-4"]
    );
    assert_eq!(
        query_keys(&storage, &t, &by(SortDirection::Desc), 50).await,
        vec!["ARCH-4", "ARCH-9", "ARCH-10", "ARCH-2"]
    );
}

/// Assignees sort by name, as Jira shows them; unassigned issues come last in ascending order
/// and first in descending order, and the key breaks ties (#4).
#[tokio::test]
async fn cached_query_sorts_by_assignee_name_with_unassigned_last() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut zed = issue("1", "ARCH-1", "ARCH", "S", None);
    zed.assignee = Some(user("user:a", "Zed Quinn"));
    let unassigned = issue("2", "ARCH-2", "ARCH", "S", None);
    let mut ana = issue("3", "ARCH-30", "ARCH", "S", None);
    ana.assignee = Some(user("user:z", "ana Ruiz"));
    let mut ana_too = issue("4", "ARCH-4", "ARCH", "S", None);
    ana_too.assignee = Some(user("user:z", "ana Ruiz"));
    upsert(&storage, &t, &[zed, unassigned, ana, ana_too]).await;

    let by = |dir| CachedIssueQuery {
        sort: (SortField::Assignee, dir),
        ..CachedIssueQuery::default()
    };
    assert_eq!(
        query_keys(&storage, &t, &by(SortDirection::Asc), 50).await,
        vec!["ARCH-4", "ARCH-30", "ARCH-1", "ARCH-2"]
    );
    assert_eq!(
        query_keys(&storage, &t, &by(SortDirection::Desc), 50).await,
        vec!["ARCH-2", "ARCH-1", "ARCH-4", "ARCH-30"]
    );
}

#[tokio::test]
async fn cached_query_is_scoped_to_the_tenant() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t1 = tenant(&storage, "acc-1", "site").await;
    let t2 = tenant(&storage, "acc-2", "site").await;
    upsert(&storage, &t1, &[issue("1", "ARCH-1", "ARCH", "S", None)]).await;
    upsert(&storage, &t2, &[issue("2", "ARCH-2", "ARCH", "S", None)]).await;

    let query = CachedIssueQuery {
        project_key: Some(ProjectKey::new("ARCH")),
        ..CachedIssueQuery::default()
    };
    assert_eq!(query_keys(&storage, &t1, &query, 50).await, vec!["ARCH-1"]);
    assert_eq!(query_keys(&storage, &t2, &query, 50).await, vec!["ARCH-2"]);
}

// -----------------------------------------------------------------------------
// Checkpoints and coverage
// -----------------------------------------------------------------------------

#[tokio::test]
async fn sync_checkpoint_round_trips_and_overwrites() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    assert!(
        storage
            .get_sync_state(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("get")
            .is_none()
    );

    let mut state = SyncState {
        scope: "project:ARCH".into(),
        watermark: Some(ts("2026-02-01T12:34:56Z")),
        last_completed_at: Some(ts("2026-02-01T12:35:00Z")),
        indexed_issues: 10,
        indexed_comments: 4,
        comments_complete: false,
        last_error: Some("boom".into()),
    };
    storage
        .upsert_sync_state(t.clone(), state.clone())
        .await
        .expect("save");
    assert_eq!(
        storage
            .get_sync_state(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("get"),
        Some(state.clone())
    );

    state.watermark = Some(ts("2026-02-02T00:00:00Z"));
    state.last_error = None;
    state.comments_complete = true;
    storage
        .upsert_sync_state(t.clone(), state.clone())
        .await
        .expect("overwrite");
    assert_eq!(
        storage
            .get_sync_state(t.clone(), ("project:ARCH").to_owned())
            .await
            .expect("get"),
        Some(state)
    );
    assert_eq!(
        count(
            &storage,
            "SELECT COUNT(*) FROM sync_state WHERE account_id = ?1 AND site_id = ?2",
            &t
        )
        .await,
        1
    );
}

#[tokio::test]
async fn index_coverage_reports_per_project_state_and_oldest_sync() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;

    let empty = storage
        .index_coverage(t.clone(), CachePolicy::MetadataOnly)
        .await
        .expect("coverage");
    assert_eq!(empty.indexed_issues, 0);
    assert!(
        !empty.comments_complete,
        "nothing indexed is never complete"
    );
    assert!(empty.last_sync_at.is_none());
    assert_eq!(empty.policy, CachePolicy::MetadataOnly);

    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-1", "ARCH", "a", None),
            issue("2", "OPS-1", "OPS", "b", None),
            issue("3", "WEB-1", "WEB", "c", None),
        ],
    )
    .await;
    let state = |scope: &str, at: &str, complete: bool, err: Option<&str>| SyncState {
        scope: scope.into(),
        watermark: Some(ts(at)),
        last_completed_at: Some(ts(at)),
        indexed_issues: 0,
        indexed_comments: 0,
        comments_complete: complete,
        last_error: err.map(str::to_owned),
    };
    storage
        .upsert_sync_state(
            t.clone(),
            (state("project:ARCH", "2026-02-01T00:00:00Z", true, None)).clone(),
        )
        .await
        .expect("a");
    storage
        .upsert_sync_state(
            t.clone(),
            (state("project:OPS", "2026-02-03T00:00:00Z", false, None)).clone(),
        )
        .await
        .expect("b");
    storage
        .upsert_sync_state(
            t.clone(),
            (state(
                "project:WEB",
                "2026-02-02T00:00:00Z",
                true,
                Some("HTTP 503"),
            ))
            .clone(),
        )
        .await
        .expect("c");

    let coverage = storage
        .index_coverage(t.clone(), FULL)
        .await
        .expect("coverage");
    assert_eq!(coverage.indexed_issues, 3);
    assert_eq!(coverage.projects_indexed, vec!["ARCH", "OPS", "WEB"]);
    assert_eq!(
        coverage.project_states,
        vec![
            (ProjectKey::new("ARCH"), ProjectIndexState::Complete),
            (ProjectKey::new("OPS"), ProjectIndexState::CommentsPartial),
            (ProjectKey::new("WEB"), ProjectIndexState::SyncFailed),
        ]
    );
    // Staleness is that of the least recently synced project, not the newest (#18).
    assert_eq!(coverage.last_sync_at, Some(ts("2026-02-01T00:00:00Z")));
    assert!(!coverage.comments_complete);

    storage
        .upsert_sync_state(
            t.clone(),
            (state("project:OPS", "2026-02-03T00:00:00Z", true, None)).clone(),
        )
        .await
        .expect("b complete");
    assert!(
        !storage
            .index_coverage(t.clone(), FULL)
            .await
            .expect("coverage")
            .comments_complete,
        "a project whose last sync failed is not complete (#18)"
    );
    storage
        .upsert_sync_state(
            t.clone(),
            (state("project:WEB", "2026-02-02T00:00:00Z", true, None)).clone(),
        )
        .await
        .expect("c recovered");
    assert!(
        storage
            .index_coverage(t.clone(), FULL)
            .await
            .expect("coverage")
            .comments_complete
    );
}

/// A project sync row for coverage tests.
fn synced(scope: &str, at: Option<&str>, complete: bool, err: Option<&str>) -> SyncState {
    SyncState {
        scope: scope.into(),
        watermark: at.map(ts),
        last_completed_at: at.map(ts),
        indexed_issues: 0,
        indexed_comments: 0,
        comments_complete: complete,
        last_error: err.map(str::to_owned),
    }
}

#[tokio::test]
async fn coverage_is_stale_while_any_synced_project_has_never_completed() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-1", "ARCH", "a", None),
            issue("2", "OPS-1", "OPS", "b", None),
        ],
    )
    .await;
    storage
        .upsert_sync_state(
            t.clone(),
            (synced("project:ARCH", Some("2026-02-03T00:00:00Z"), true, None)).clone(),
        )
        .await
        .expect("arch");
    // OPS's first sync failed, so it has never completed.
    storage
        .upsert_sync_state(
            t.clone(),
            (synced("project:OPS", None, false, Some("HTTP 503"))).clone(),
        )
        .await
        .expect("ops");

    let coverage = storage
        .index_coverage(t.clone(), FULL)
        .await
        .expect("coverage");
    assert_eq!(coverage.last_sync_at, None);
    assert_eq!(
        coverage.project_sync_times,
        vec![
            (ProjectKey::new("ARCH"), Some(ts("2026-02-03T00:00:00Z"))),
            (ProjectKey::new("OPS"), None),
        ]
    );
}

#[tokio::test]
async fn comment_coverage_is_never_complete_without_a_complete_comment_pass() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-1", "ARCH", "a", None),
            issue("2", "OPS-1", "OPS", "b", None),
        ],
    )
    .await;
    assert!(
        !storage
            .index_coverage(t.clone(), FULL)
            .await
            .expect("coverage")
            .comments_complete,
        "issues cached without any sync have no comment coverage"
    );

    storage
        .upsert_sync_state(
            t.clone(),
            (synced("project:ARCH", Some("2026-02-03T00:00:00Z"), true, None)).clone(),
        )
        .await
        .expect("arch");
    assert!(
        !storage
            .index_coverage(t.clone(), FULL)
            .await
            .expect("coverage")
            .comments_complete,
        "OPS issues are cached but OPS was never synced"
    );

    storage
        .upsert_sync_state(
            t.clone(),
            (synced("project:OPS", Some("2026-02-03T00:00:00Z"), true, None)).clone(),
        )
        .await
        .expect("ops");
    assert!(
        storage
            .index_coverage(t.clone(), FULL)
            .await
            .expect("coverage")
            .comments_complete
    );
    assert!(
        !storage
            .index_coverage(t.clone(), CachePolicy::MetadataOnly)
            .await
            .expect("coverage")
            .comments_complete,
        "MetadataOnly keeps no comments, so they are never complete"
    );
}

#[tokio::test]
async fn resetting_checkpoints_forces_a_full_scan_for_that_tenant_only() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let other = tenant(&storage, "acc", "other-site").await;
    let mut row = synced("project:ARCH", Some("2026-02-03T00:00:00Z"), true, None);
    row.indexed_issues = 5;
    row.indexed_comments = 7;
    storage
        .upsert_sync_state(t.clone(), row.clone())
        .await
        .expect("t");
    storage
        .upsert_sync_state(other.clone(), row.clone())
        .await
        .expect("other");

    storage
        .reset_sync_checkpoints(t.clone())
        .await
        .expect("reset");

    let reset = storage
        .get_sync_state(t.clone(), ("project:ARCH").to_owned())
        .await
        .expect("get")
        .expect("row kept");
    assert_eq!(reset.watermark, None);
    assert_eq!(reset.last_completed_at, None);
    assert!(!reset.comments_complete);
    assert_eq!(reset.indexed_comments, 0);
    assert_eq!(
        storage
            .get_sync_state(other.clone(), ("project:ARCH").to_owned())
            .await
            .expect("get"),
        Some(row),
        "another tenant's checkpoint is untouched"
    );
}

#[tokio::test]
async fn project_index_counts_cover_only_that_project() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let arch = issue("1", "ARCH-1", "ARCH", "a", None);
    let ops = issue("3", "OPS-1", "OPS", "c", None);
    upsert(
        &storage,
        &t,
        &[
            arch.clone(),
            issue("2", "ARCH-2", "ARCH", "b", None),
            ops.clone(),
        ],
    )
    .await;
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            arch.id.clone(),
            arch.key.clone(),
            arch.project_key.clone(),
            vec![comment("c1", "1", "hello", "Ann", "2026-02-02T00:00:00Z")],
        )
        .await
        .expect("arch comments");
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            ops.id.clone(),
            ops.key.clone(),
            ops.project_key.clone(),
            vec![
                comment("c2", "3", "one", "Ann", "2026-02-02T00:00:00Z"),
                comment("c3", "3", "two", "Ann", "2026-02-02T00:00:00Z"),
            ],
        )
        .await
        .expect("ops comments");

    assert_eq!(
        storage
            .project_index_counts(t.clone(), ProjectKey::new("ARCH"))
            .await
            .expect("counts"),
        (2, 1)
    );
    assert_eq!(
        storage
            .project_index_counts(t.clone(), ProjectKey::new("OPS"))
            .await
            .expect("counts"),
        (1, 2)
    );
}

// -----------------------------------------------------------------------------
// Workspace state repositories
// -----------------------------------------------------------------------------

#[tokio::test]
async fn project_favourite_survives_metadata_refresh() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let project = |id: &str, key: &str, name: &str| Project {
        id: ProjectId::new(id),
        key: ProjectKey::new(key),
        name: name.into(),
        project_type_key: None,
        style: None,
        avatar_url: None,
        is_favourite: false,
        starred_in_jira: false,
    };
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![
                project("1", "ARCH", "Architecture"),
                project("2", "OPS", "Operations"),
            ],
        )
        .await
        .expect("projects");
    storage
        .set_project_favourite(t.clone(), ProjectKey::new("OPS"), true)
        .await
        .expect("favourite");
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![
                project("1", "ARCH", "Architecture"),
                project("2", "OPS", "Operations (renamed)"),
            ],
        )
        .await
        .expect("refresh");
    let listed = storage.list_projects(t.clone()).await.expect("list");
    assert_eq!(listed.len(), 2);
    let ops = listed
        .iter()
        .find(|p| p.key.as_str() == "OPS")
        .expect("OPS");
    assert!(ops.is_favourite);
    assert_eq!(ops.name, "Operations (renamed)");
}

/// Jira's star is kept apart from the app's own favourite: each listing from Jira replaces
/// it, while the app's favourite stays as the user set it. Projects are listed by name, as
/// favourites have a sidebar section of their own (#3).
#[tokio::test]
async fn the_jira_star_is_refreshed_apart_from_the_local_favourite() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let project = |id: &str, key: &str, name: &str, starred: bool| Project {
        id: ProjectId::new(id),
        key: ProjectKey::new(key),
        name: name.into(),
        project_type_key: None,
        style: None,
        avatar_url: None,
        is_favourite: false,
        starred_in_jira: starred,
    };
    let listed = |storage: SqliteStorage, t: TenantKey| async move {
        storage
            .list_projects(t)
            .await
            .expect("list")
            .into_iter()
            .map(|p| (p.key.as_str().to_owned(), p.is_favourite, p.starred_in_jira))
            .collect::<Vec<_>>()
    };
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![
                project("2", "OPS", "Operations", false),
                project("1", "ZED", "Zebra", true),
                project("3", "ARCH", "Architecture", false),
            ],
        )
        .await
        .expect("projects");
    storage
        .set_project_favourite(t.clone(), ProjectKey::new("OPS"), true)
        .await
        .expect("favourite");
    assert_eq!(
        listed(storage.clone(), t.clone()).await,
        vec![
            ("ARCH".to_owned(), false, false),
            ("OPS".to_owned(), true, false),
            ("ZED".to_owned(), false, true),
        ]
    );

    // Starred and unstarred in Jira meanwhile.
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![
                project("2", "OPS", "Operations", true),
                project("1", "ZED", "Zebra", false),
                project("3", "ARCH", "Architecture", false),
            ],
        )
        .await
        .expect("refresh");
    assert_eq!(
        listed(storage.clone(), t.clone()).await,
        vec![
            ("ARCH".to_owned(), false, false),
            ("OPS".to_owned(), true, true),
            ("ZED".to_owned(), false, false),
        ]
    );

    assert!(
        storage
            .set_project_favourite(t.clone(), ProjectKey::new("OPS"), false)
            .await
            .expect("unfavourite"),
        "a stored project's favourite is stored"
    );
    assert!(
        !storage
            .set_project_favourite(t.clone(), ProjectKey::new("GONE"), true)
            .await
            .expect("favourite an unstored project"),
        "a project not stored, as under Disabled, keeps no favourite, and says so"
    );
    assert_eq!(
        listed(storage.clone(), t.clone()).await[1],
        ("OPS".to_owned(), false, true),
        "removing the app's favourite leaves Jira's star"
    );
}

/// A cache created before Jira's star was kept gains its column on open, and then stores it
/// (#3).
#[tokio::test]
async fn an_older_cache_gains_the_jira_star_column() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    {
        let conn = keyed_connection(&path);
        conn.execute_batch(
            "CREATE TABLE projects (
                account_id TEXT NOT NULL,
                site_id TEXT NOT NULL,
                project_id TEXT NOT NULL,
                project_key TEXT NOT NULL,
                name TEXT NOT NULL,
                project_type_key TEXT,
                style TEXT,
                avatar_url TEXT,
                is_favourite INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (account_id, site_id, project_id)
            );",
        )
        .expect("old projects table");
    }
    let storage =
        SqliteStorage::open_file(&path, &test_database_key()).expect("open the older cache");
    let t = tenant(&storage, "acc", "site").await;
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![Project {
                id: ProjectId::new("1"),
                key: ProjectKey::new("ARCH"),
                name: "Architecture".into(),
                project_type_key: None,
                style: None,
                avatar_url: None,
                is_favourite: false,
                starred_in_jira: true,
            }],
        )
        .await
        .expect("projects");
    assert!(storage.list_projects(t).await.expect("list")[0].starred_in_jira);
}

#[tokio::test]
async fn drafts_upsert_by_id_and_preserve_kind() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut draft = Draft {
        id: DraftId::new("d-1"),
        issue_id: IssueId::new("1"),
        issue_key: IssueKey::new("ARCH-1"),
        kind: DraftKind::Comment,
        payload_json: "{\"v\":1}".into(),
        updated_at: ts("2026-02-01T00:00:00Z"),
    };
    storage
        .save_draft(t.clone(), FULL, draft.clone())
        .await
        .expect("save");
    draft.payload_json = "{\"v\":2}".into();
    draft.updated_at = ts("2026-02-02T00:00:00Z");
    storage
        .save_draft(t.clone(), FULL, draft.clone())
        .await
        .expect("update");
    assert_eq!(
        storage
            .list_drafts_for_issue(t.clone(), draft.issue_id.clone())
            .await
            .expect("list"),
        vec![draft.clone()]
    );
    storage
        .delete_draft(t.clone(), draft.id.clone())
        .await
        .expect("delete");
    assert!(
        storage
            .list_drafts_for_issue(t.clone(), draft.issue_id.clone())
            .await
            .expect("list")
            .is_empty()
    );
}

/// The issue, comment, draft and recent issue calls read back what they stored, and the
/// key lookup ignores case (ADR-011).
#[tokio::test]
async fn issue_detail_calls_read_back_what_they_stored() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue("1", "ARCH-1", "ARCH", "Summary", Some("Body"));
    upsert(&storage, &t, std::slice::from_ref(&i)).await;

    assert_eq!(
        storage
            .get_issue_by_key(t.clone(), IssueKey::new("arch-1"))
            .await
            .expect("by key"),
        storage
            .get_issue_by_key(t.clone(), i.key.clone())
            .await
            .expect("by key")
    );

    let first = comment("c1", "1", "First", "ada", "2026-02-01T10:00:00Z");
    let second = comment("c2", "1", "Second", "ada", "2026-02-01T11:00:00Z");
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![first.clone()],
        )
        .await
        .expect("replace comments");
    storage
        .upsert_comment(
            t.clone(),
            FULL,
            i.key.clone(),
            i.project_key.clone(),
            second.clone(),
        )
        .await
        .expect("upsert comment");
    let comments = storage
        .list_comments(t.clone(), i.id.clone())
        .await
        .expect("comments");
    assert_eq!(comments, vec![first, second]);
    assert_fts_consistent(&storage).await;

    let draft = draft_for(&i, "unsent");
    storage
        .save_draft(t.clone(), FULL, draft.clone())
        .await
        .expect("save draft");
    let drafts = storage
        .list_drafts_for_issue(t.clone(), i.id.clone())
        .await
        .expect("drafts");
    assert_eq!(drafts, vec![draft.clone()]);
    storage
        .delete_draft(t.clone(), draft.id.clone())
        .await
        .expect("delete draft");
    assert!(
        storage
            .list_drafts_for_issue(t.clone(), i.id.clone())
            .await
            .expect("drafts")
            .is_empty()
    );

    storage
        .record_recent_issue(t.clone(), FULL, i.clone())
        .await
        .expect("record recent");
    assert_eq!(recent_keys(&storage, &t).await, vec!["ARCH-1".to_owned()]);

    // Under `Disabled` nothing is written.
    let other = issue("2", "ARCH-2", "ARCH", "Other", None);
    storage
        .save_draft(t.clone(), CachePolicy::Disabled, draft_for(&other, "x"))
        .await
        .expect("disabled draft");
    storage
        .record_recent_issue(t.clone(), CachePolicy::Disabled, other.clone())
        .await
        .expect("disabled recent");
    assert!(
        storage
            .list_drafts_for_issue(t.clone(), other.id.clone())
            .await
            .expect("drafts")
            .is_empty()
    );
    assert_eq!(recent_keys(&storage, &t).await, vec!["ARCH-1".to_owned()]);
}

/// The quick lookup puts the exact key first, and the index coverage counts the cached
/// issues (ADR-011).
#[tokio::test]
async fn search_reads_find_the_cached_issues() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-1", "ARCH", "Event bus", Some("Body")),
            issue("2", "ARCH-12", "ARCH", "Other", None),
        ],
    )
    .await;

    let quick = storage
        .quick_lookup_issues(t.clone(), "arch-1".to_owned(), 10)
        .await
        .expect("quick lookup");
    assert_eq!(quick.len(), 2);
    assert_eq!(quick[0].key.as_str(), "ARCH-1", "the exact key comes first");

    let coverage = storage
        .index_coverage(t.clone(), FULL)
        .await
        .expect("coverage");
    assert_eq!(coverage.indexed_issues, 2);
}

/// A new issue's draft keeps its kind when read back (#107).
#[tokio::test]
async fn a_new_issue_draft_keeps_its_kind() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let draft = Draft {
        id: DraftId::new("new-issue:ARCH"),
        issue_id: IssueId::new("new-issue:ARCH"),
        issue_key: IssueKey::new("ARCH"),
        kind: DraftKind::NewIssue,
        payload_json: "{}".into(),
        updated_at: ts("2026-02-01T00:00:00Z"),
    };
    storage
        .save_draft(t.clone(), FULL, draft.clone())
        .await
        .expect("save");
    assert_eq!(
        storage
            .list_drafts_for_issue(t.clone(), draft.issue_id.clone())
            .await
            .expect("list"),
        vec![draft]
    );
}

#[tokio::test]
async fn recent_issues_and_favourites_do_not_duplicate() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue("1", "ARCH-1", "ARCH", "Old title", None);
    storage
        .record_recent_issue(t.clone(), FULL, i.clone())
        .await
        .expect("recent");
    i.summary = "New title".into();
    storage
        .record_recent_issue(t.clone(), FULL, i.clone())
        .await
        .expect("recent again");
    let recents = storage
        .list_recent_issues(t.clone(), 10)
        .await
        .expect("list");
    assert_eq!(recents.len(), 1);
    assert_eq!(recents[0].summary, "New title");

    assert!(
        storage
            .toggle_favourite_issue(t.clone(), i.key.clone())
            .await
            .expect("on")
    );
    assert!(
        !storage
            .toggle_favourite_issue(t.clone(), i.key.clone())
            .await
            .expect("off")
    );
    assert!(
        storage
            .list_favourite_issues(t.clone())
            .await
            .expect("list")
            .is_empty()
    );
}

#[tokio::test]
async fn preferences_default_until_saved() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    assert_eq!(
        storage.load_preferences(t.clone()).await.expect("load"),
        WorkspacePreferences::default()
    );
    let prefs = WorkspacePreferences {
        animate_activity_light: false,
        status_desktop_alerts: true,
        density: ListDensity::Comfortable,
        zebra_stripes: rusty_jira_domain::ZebraStripes::Strong,
        highlights: rusty_jira_domain::HighlightSettings {
            new_issues: false,
            updated_issues: false,
            style: rusty_jira_domain::HighlightStyle::MarkerOnly,
            clear_after_days: Some(7),
        },
        theme: ThemePreference::Light,
        sidebar_collapsed: true,
        open_tab_keys: vec![IssueKey::new("ARCH-1")],
        active_tab_key: Some(IssueKey::new("ARCH-1")),
        pinned_tab_keys: vec![IssueKey::new("ARCH-124")],
        selected_project_key: Some(ProjectKey::new("ARCH")),
        pane_widths: PaneWidths {
            sidebar: 300,
            issue_panel: 640,
            ..PaneWidths::default()
        },
        layout: rusty_jira_domain::LayoutSettings {
            sidebar_width: rusty_jira_domain::SidebarWidth::PerScreen,
            remember_pane_widths: false,
            collapse_past_minimum: true,
        },
        notifications: rusty_jira_domain::NotificationSettings {
            check_interval_secs: 120,
            desktop_alerts: Some(true),
            alert_kinds: rusty_jira_domain::AlertKinds {
                commented: false,
                ..rusty_jira_domain::AlertKinds::default()
            },
            alert_content: rusty_jira_domain::AlertContent::KeyOnly,
            pause: rusty_jira_domain::NotificationPause::UntilResumed,
            badge_app_icon: false,
        },
        notification_sources: NotificationSources {
            enabled: vec![EnabledSource {
                source: NotificationSource::SavedView(SavedViewId::new("sv-1")),
                desktop_alerts: true,
            }],
        },
        last_view: Some(rusty_jira_domain::LastView::Project {
            key: ProjectKey::new("ARCH"),
            screen: rusty_jira_domain::ProjectScreen::Releases,
        }),
        list_sort: rusty_jira_domain::ListSortSettings {
            remember: rusty_jira_domain::RememberListSort::DontRemember,
            query_lists: rusty_jira_domain::QueryListSort::KeepOwnOrder,
        },
        list_sorts: rusty_jira_domain::RememberedListSorts {
            all_lists: None,
            by_view: std::collections::BTreeMap::from([(
                "saved:sv-1".to_owned(),
                (SortField::Status, SortDirection::Desc),
            )]),
        },
        column_widths: rusty_jira_domain::ColumnWidths {
            key: 120,
            status: 0,
            updated: 60,
        },
    };
    storage
        .save_preferences(t.clone(), prefs.clone())
        .await
        .expect("save");
    assert_eq!(
        storage.load_preferences(t.clone()).await.expect("load"),
        prefs
    );
}

/// Two updates of different preferences made at once both persist: each reads and writes
/// the stored preferences in one writer job, so neither writes back a copy read before the
/// other's (#6).
#[tokio::test]
async fn overlapping_preference_updates_both_persist() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let (theme, sidebar) = tokio::join!(
        storage.update_preferences(t.clone(), |prefs| prefs.theme = ThemePreference::Light),
        storage.update_preferences(t.clone(), |prefs| prefs.sidebar_collapsed = true),
    );
    theme.expect("update the theme");
    sidebar.expect("update the sidebar");
    let stored = storage.load_preferences(t.clone()).await.expect("load");
    assert_eq!(stored.theme, ThemePreference::Light);
    assert!(stored.sidebar_collapsed);
}

#[tokio::test]
async fn mcp_settings_are_kept_per_tenant() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let a = tenant(&storage, "acc-a", "site-1").await;
    let other_site = tenant(&storage, "acc-a", "site-2").await;
    let other_account = tenant(&storage, "acc-b", "site-1").await;
    assert_eq!(
        storage.load_mcp_settings(a.clone()).await.expect("load"),
        None
    );

    storage
        .save_mcp_settings(a.clone(), (r#"{"enabled":true}"#).to_owned())
        .await
        .expect("save");
    assert_eq!(
        storage
            .load_mcp_settings(a.clone())
            .await
            .expect("load")
            .as_deref(),
        Some(r#"{"enabled":true}"#)
    );
    for t in [&other_site, &other_account] {
        assert_eq!(
            storage.load_mcp_settings(t.clone()).await.expect("load"),
            None,
            "{t:?}"
        );
    }

    storage
        .save_mcp_settings(a.clone(), (r#"{"enabled":false}"#).to_owned())
        .await
        .expect("replace");
    assert_eq!(
        storage
            .load_mcp_settings(a.clone())
            .await
            .expect("load")
            .as_deref(),
        Some(r#"{"enabled":false}"#)
    );
}

#[tokio::test]
async fn sign_out_removes_only_that_tenants_mcp_settings() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let a = tenant(&storage, "acc-a", "site-1").await;
    let b = tenant(&storage, "acc-a", "site-2").await;
    for t in [&a, &b] {
        storage
            .save_mcp_settings(t.clone(), (r#"{"enabled":true}"#).to_owned())
            .await
            .expect("save");
    }

    // A cache purge, as when the cache policy is lowered to Disabled, is not a sign-out.
    storage
        .purge_tenant(a.clone(), false)
        .await
        .expect("purge cache");
    assert!(
        storage
            .load_mcp_settings(a.clone())
            .await
            .expect("load")
            .is_some()
    );

    storage
        .purge_tenant(a.clone(), true)
        .await
        .expect("purge account");
    assert_eq!(
        storage.load_mcp_settings(a.clone()).await.expect("load"),
        None
    );
    assert!(
        storage
            .load_mcp_settings(b.clone())
            .await
            .expect("load")
            .is_some()
    );
}

#[tokio::test]
async fn account_site_upsert_updates_in_place() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let mut s = site("acc", "site");
    storage
        .upsert_account_site(s.clone())
        .await
        .expect("insert");
    s.display_name = "Renamed".into();
    s.auth_mode = AuthMode::PersonalApiToken {
        email: "someone@example.com".into(),
    };
    s.cache_config.policy = CachePolicy::MetadataOnly;
    storage
        .upsert_account_site(s.clone())
        .await
        .expect("update");
    assert_eq!(storage.list_account_sites().await.expect("list"), vec![s]);
}

/// The site record `site(acc, site_id)` created at `created`.
fn site_created(acc: &str, site_id: &str, created: &str) -> AccountSite {
    AccountSite {
        created_at: ts(created),
        ..site(acc, site_id)
    }
}

fn site_ids(sites: &[AccountSite]) -> Vec<&str> {
    sites.iter().map(|s| s.site_id.as_str()).collect()
}

#[tokio::test]
async fn sites_are_listed_most_recently_used_first() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let oldest = site_created("acc", "oldest", "2026-01-01T00:00:00Z");
    let never_used = site_created("acc", "never-used", "2026-01-02T00:00:00Z");
    let newest = site_created("acc", "newest", "2026-01-03T00:00:00Z");
    for s in [&oldest, &never_used, &newest] {
        storage
            .upsert_account_site(s.clone())
            .await
            .expect("register site");
    }
    storage
        .mark_site_used(newest.tenant_key(), ts("2026-02-01T00:00:00Z"))
        .await
        .expect("mark used");
    storage
        .mark_site_used(oldest.tenant_key(), ts("2026-03-01T00:00:00Z"))
        .await
        .expect("mark used");

    // A site never used counts from when it was created.
    assert_eq!(
        site_ids(&storage.sites_by_last_use().await.expect("list")),
        ["oldest", "newest", "never-used"]
    );
    // The full listing keeps its order.
    assert_eq!(
        site_ids(&storage.list_account_sites().await.expect("list")),
        ["oldest", "never-used", "newest"]
    );
}

#[tokio::test]
async fn updating_a_site_keeps_when_it_was_last_used() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let other = site_created("acc", "other", "2026-01-01T00:00:00Z");
    let used = site_created("acc", "used", "2026-01-02T00:00:00Z");
    for s in [&other, &used] {
        storage
            .upsert_account_site(s.clone())
            .await
            .expect("register site");
    }
    // Ordered by creation alone, `other` would now come first.
    storage
        .mark_site_used(other.tenant_key(), ts("2026-01-05T00:00:00Z"))
        .await
        .expect("mark used");
    storage
        .mark_site_used(used.tenant_key(), ts("2026-02-01T00:00:00Z"))
        .await
        .expect("mark used");

    let mut changed = used.clone();
    changed.cache_config.policy = CachePolicy::MetadataOnly;
    storage
        .upsert_account_site(changed.clone())
        .await
        .expect("update");

    assert_eq!(
        site_ids(&storage.sites_by_last_use().await.expect("list")),
        ["used", "other"]
    );
}

#[tokio::test]
async fn reopening_a_database_from_before_last_use_times_adds_the_column() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    {
        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("first open");
        storage
            .upsert_account_site((site_created("acc", "a", "2026-01-01T00:00:00Z")).clone())
            .await
            .expect("register site");
        storage
            .upsert_account_site((site_created("acc", "b", "2026-01-02T00:00:00Z")).clone())
            .await
            .expect("register site");
        // Recreate the table as an older version of the schema had it.
        on_writer(&storage, |conn| {
            conn.execute_batch("ALTER TABLE accounts_sites DROP COLUMN last_used_at")
                .expect("drop column");
        })
        .await;
    }

    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("second open");
    assert_eq!(
        site_ids(&storage.sites_by_last_use().await.expect("list")),
        ["b", "a"]
    );
    storage
        .mark_site_used(site("acc", "a").tenant_key(), ts("2026-03-01T00:00:00Z"))
        .await
        .expect("mark used");
    assert_eq!(
        site_ids(&storage.sites_by_last_use().await.expect("list")),
        ["a", "b"]
    );
}

/// The site and preference calls read back what they stored.
#[tokio::test]
async fn site_and_preference_calls_read_back_what_they_stored() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let first = site_created("acc", "first", "2026-01-01T00:00:00Z");
    let second = site_created("acc", "second", "2026-01-02T00:00:00Z");
    storage
        .upsert_account_site(first.clone())
        .await
        .expect("register site");
    storage
        .upsert_account_site(second.clone())
        .await
        .expect("register site");
    let listed = storage.list_account_sites().await.expect("list");
    assert_eq!(site_ids(&listed), ["first", "second"]);

    let t = first.tenant_key();
    assert_eq!(
        storage.load_preferences(t.clone()).await.expect("load"),
        WorkspacePreferences::default()
    );
    let saved = WorkspacePreferences {
        sidebar_collapsed: true,
        selected_project_key: Some(ProjectKey::new("ARCH")),
        ..WorkspacePreferences::default()
    };
    storage
        .save_preferences(t.clone(), saved.clone())
        .await
        .expect("save");
    assert_eq!(
        storage.load_preferences(t.clone()).await.expect("load"),
        saved
    );
    let resaved = WorkspacePreferences {
        theme: ThemePreference::Light,
        ..saved
    };
    storage
        .save_preferences(t.clone(), resaved.clone())
        .await
        .expect("save");
    assert_eq!(storage.load_preferences(t).await.expect("load"), resaved);
}

#[tokio::test]
async fn fts_integrity_helper_detects_orphaned_index_rows() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Orphan me", None)],
    )
    .await;
    let check = on_writer(&storage, |conn| {
        // Remove a content row without the matching FTS5 'delete' command.
        conn.execute(
            "DELETE FROM search_documents WHERE source_type = 'summary'",
            [],
        )
        .expect("delete content row");
        let index = strings(conn, "SELECT index_id FROM search_indexes").remove(0);
        check_index(conn, &index)
    })
    .await;
    assert!(
        check.is_err(),
        "integrity-check must flag the orphaned index entry"
    );
}

#[tokio::test]
async fn comment_edited_to_no_text_is_removed_from_the_index() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue("1", "ARCH-1", "ARCH", "Ticket", None);
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    let mut c = comment(
        "c-1",
        "1",
        "superseded wording",
        "Alice",
        "2026-02-02T00:00:00Z",
    );
    storage
        .upsert_comment(
            t.clone(),
            FULL,
            i.key.clone(),
            i.project_key.clone(),
            c.clone(),
        )
        .await
        .expect("first");
    assert_eq!(hits(&storage, &t, "\"superseded\"").await.len(), 1);

    // The edited body keeps only non-text content (e.g. an attachment).
    c.body_adf = serde_json::json!({"type": "doc", "version": 1, "content": [
        {"type": "mediaSingle", "content": [{"type": "media", "attrs": {"id": "m-1"}}]}
    ]});
    storage
        .upsert_comment(
            t.clone(),
            FULL,
            i.key.clone(),
            i.project_key.clone(),
            c.clone(),
        )
        .await
        .expect("edit");
    assert_eq!(
        storage
            .list_comments(t.clone(), i.id.clone())
            .await
            .expect("list")[0]
            .body_adf,
        c.body_adf
    );
    assert!(
        hits(&storage, &t, "\"superseded\"").await.is_empty(),
        "index must not retain text that is no longer in the stored comment"
    );
    assert_fts_consistent(&storage).await;
}

// -----------------------------------------------------------------------------
// Hardening: pragmas, scrubbing purged content and file permissions (#16)
// -----------------------------------------------------------------------------

async fn pragma_value(storage: &SqliteStorage, name: &str) -> String {
    let name = name.to_owned();
    on_writer(storage, move |conn| connection_pragma(conn, &name)).await
}

fn connection_pragma(conn: &Connection, name: &str) -> String {
    conn.query_row(&format!("PRAGMA {name}"), [], |r| {
        r.get::<_, rusqlite::types::Value>(0)
    })
    .map(|v| match v {
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Text(t) => t,
        other => format!("{other:?}"),
    })
    .expect("pragma")
}

#[tokio::test]
async fn opened_databases_overwrite_deleted_content_and_keep_temporary_data_in_memory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key())
        .expect("file db");
    assert_eq!(pragma_value(&file, "secure_delete").await, "1");
    assert_eq!(pragma_value(&file, "temp_store").await, "2", "MEMORY");
    assert_eq!(pragma_value(&file, "journal_mode").await, "wal");

    let memory = SqliteStorage::open_in_memory().expect("memory db");
    assert_eq!(pragma_value(&memory, "secure_delete").await, "1");
    assert_eq!(pragma_value(&memory, "temp_store").await, "2", "MEMORY");
}

/// A token no other test data contains, lower case so a leftover FTS5 term matches too.
const SENTINEL: &str = "quokkasentinel7731";

/// Whether the sentinel appears, in any case, in the bytes of `path`. A missing file holds
/// nothing.
fn file_contains_sentinel(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let needle = SENTINEL.as_bytes();
    bytes
        .to_ascii_lowercase()
        .windows(needle.len())
        .any(|w| w == needle)
}

/// Opens a file database holding the sentinel in a description, a comment and their search
/// entries, and checks that the sentinel reached the files on disk.
async fn file_db_with_sentinel(dir: &Path) -> (SqliteStorage, TenantKey, [std::path::PathBuf; 2]) {
    let path = dir.join("cache.db");
    let storage = open_plaintext_file_for_tests(&path).expect("file db");
    let t = tenant(&storage, "acc", "site").await;
    let i = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Harmless summary",
        Some(&format!("Confidential {SENTINEL} rollout")),
    );
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![comment(
                "c-1",
                "1",
                &format!("Private {SENTINEL} remark"),
                "Alice",
                "2026-02-02T00:00:00Z",
            )],
        )
        .await
        .expect("comments");
    let files = [path.clone(), dir.join("cache.db-wal")];
    assert!(
        files.iter().any(|f| file_contains_sentinel(f)),
        "the sentinel must reach disk before the purge"
    );
    (storage, t, files)
}

#[tokio::test]
async fn purging_a_tenant_leaves_no_trace_in_the_database_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    let other = seed_tenant(&storage, "acc-b", "site-b", "bravo").await;

    storage.purge_tenant(t.clone(), true).await.expect("purge");

    // Read while the database is open: closing it would checkpoint and delete the WAL.
    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    // Rebuilding the file keeps the index in step and another tenant's data intact.
    assert_fts_consistent(&storage).await;
    assert_eq!(
        hit_keys(&storage, &other.tenant, "\"bravo\"").await,
        vec!["ARCH-1"]
    );
    assert_sees_only_own_data(&storage, &other, &[SENTINEL]).await;
    drop(storage);
}

#[tokio::test]
async fn purging_issue_content_leaves_no_trace_in_the_database_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    let other = seed_tenant(&storage, "acc-b", "site-b", "bravo").await;

    storage
        .purge_issue_content(t.clone())
        .await
        .expect("purge content");

    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    assert_eq!(hit_keys(&storage, &t, "\"harmless\"").await, vec!["ARCH-1"]);
    assert_eq!(
        hit_keys(&storage, &other.tenant, "\"bravo\"").await,
        vec!["ARCH-1"]
    );
    assert_sees_only_own_data(&storage, &other, &[SENTINEL]).await;
    assert!(
        storage
            .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
            .await
            .expect("read")
            .is_some(),
        "issue metadata remains"
    );
    drop(storage);
}

#[tokio::test]
async fn evicting_an_issue_leaves_no_trace_in_the_database_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;

    let evicted = storage
        .reconcile_project_membership(t.clone(), ProjectKey::new("ARCH"), HashSet::new())
        .await
        .expect("reconcile");

    assert_eq!(evicted, 1);
    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    drop(storage);
}

#[tokio::test]
async fn dropping_a_stale_key_holder_leaves_no_trace_in_the_database_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;

    // Jira has given ARCH-1 to another issue, so the cached holder is dropped.
    upsert(
        &storage,
        &t,
        &[issue("2", "ARCH-1", "ARCH", "New holder", None)],
    )
    .await;

    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    drop(storage);
}

/// The async upsert scrubs a dropped stale key holder too, once its write has committed.
#[tokio::test]
async fn an_async_upsert_dropping_a_stale_key_holder_leaves_no_trace_in_the_database_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;

    // Jira has given ARCH-1 to another issue, so the cached holder is dropped.
    storage
        .upsert_issues(
            t.clone(),
            FULL,
            vec![issue("2", "ARCH-1", "ARCH", "New holder", None)],
        )
        .await
        .expect("upsert issues");

    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    drop(storage);
}

/// Once its write has committed, an async upsert that dropped a stale key holder scrubs
/// even if its caller has gone without being polled again, as when the UI aborts a
/// superseded list load (#16).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_async_upsert_whose_caller_goes_after_it_commits_still_scrubs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    // A running read holds a snapshot from before the upsert, so the scrub has to wait.
    let gate = Gate::new();
    let read = tokio::spawn({
        let storage = storage.clone();
        let gate = Arc::clone(&gate);
        async move {
            storage
                .read(move |conn| {
                    count_sites(conn)?;
                    gate.pass();
                    Ok(())
                })
                .await
        }
    });
    gate.arrivals(1).await;

    // Jira has given ARCH-1 to another issue, so the cached holder is dropped. The upsert is
    // polled only here, so once it is dropped nothing it would do next can run.
    let mut upsert = Box::pin(storage.upsert_issues(
        t.clone(),
        FULL,
        vec![issue("2", "ARCH-1", "ARCH", "New holder", None)],
    ));
    assert!(
        poll_once(&mut upsert).await.is_pending(),
        "the upsert waits for its write"
    );
    // Seen from outside the pool, the new holder means the upsert's write has committed.
    let outside = Connection::open(dir.path().join("cache.db")).expect("outside connection");
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let holders: i64 = outside
                .query_row(
                    "SELECT COUNT(*) FROM issues WHERE issue_id = '2'",
                    [],
                    |r| r.get(0),
                )
                .expect("count");
            if holders == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the upsert commits");
    drop(outside);
    // The caller goes before the scrub has run, as the read still holds it up.
    drop(upsert);

    gate.open();
    read.await.expect("read task").expect("held read");
    // Writes run in order, so this one runs after anything the upsert left on the writer.
    storage.write(|_| Ok(())).await.expect("a later write");

    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    assert!(!gate.gave_up());
    drop(storage);
}

/// Polls `evict` until it has queued its write, while a running read holds a snapshot from
/// before it, so a scrub has to wait for that read. Once the eviction has committed, as a
/// count read from outside the pool (`committed`) shows, `evict` is dropped without being
/// polled again, so nothing it would do next can run. The read is then let end, and the
/// evicted sentinel must be gone from the files all the same.
async fn assert_an_eviction_scrubs_after_its_caller_goes<F>(
    dir: &Path,
    storage: SqliteStorage,
    files: [std::path::PathBuf; 2],
    committed: &str,
    evict: F,
) where
    F: std::future::Future<Output = Result<usize, JiraError>>,
{
    let gate = Gate::new();
    let read = tokio::spawn({
        let storage = storage.clone();
        let gate = Arc::clone(&gate);
        async move {
            storage
                .read(move |conn| {
                    count_sites(conn)?;
                    gate.pass();
                    Ok(())
                })
                .await
        }
    });
    gate.arrivals(1).await;

    let mut evict = Box::pin(evict);
    assert!(
        poll_once(&mut evict).await.is_pending(),
        "the eviction waits for its write"
    );
    let outside = Connection::open(dir.join("cache.db")).expect("outside connection");
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let count: i64 = outside
                .query_row(committed, [], |r| r.get(0))
                .expect("count");
            if count == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the eviction commits");
    drop(outside);
    // The caller goes before the scrub has run, as the read still holds it up.
    drop(evict);

    gate.open();
    read.await.expect("read task").expect("held read");
    // Writes run in order, so this one runs after anything the eviction left on the writer.
    storage.write(|_| Ok(())).await.expect("a later write");

    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    assert!(!gate.gave_up());
    drop(storage);
}

/// Once its write has committed, an async reconcile that evicted an issue scrubs even if its
/// caller has gone, as when a sync is dropped (#16).
#[tokio::test]
async fn an_async_reconcile_whose_caller_goes_after_it_commits_still_scrubs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;

    let evict = {
        let storage = storage.clone();
        async move {
            storage
                .reconcile_project_membership(t, ProjectKey::new("ARCH"), HashSet::new())
                .await
        }
    };
    assert_an_eviction_scrubs_after_its_caller_goes(
        dir.path(),
        storage,
        files,
        "SELECT COUNT(*) = 0 FROM issues WHERE issue_id = '1'",
        evict,
    )
    .await;
}

/// Once its write has committed, an async project eviction scrubs even if its caller has
/// gone, as when a project listing is dropped (#16).
#[tokio::test]
async fn an_async_project_eviction_whose_caller_goes_after_it_commits_still_scrubs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    storage
        .upsert_projects(t.clone(), FULL, vec![project_record("ARCH")])
        .await
        .expect("project");

    let evict = {
        let storage = storage.clone();
        async move { storage.evict_projects_missing_from(t, Vec::new()).await }
    };
    assert_an_eviction_scrubs_after_its_caller_goes(
        dir.path(),
        storage,
        files,
        "SELECT COUNT(*) = 0 FROM projects",
        evict,
    )
    .await;
}

/// Once its write has committed, an async upsert that dropped a stale key holder scrubs even
/// if its caller has gone without being polled again, as when a sync is dropped (#16).
#[tokio::test]
async fn an_async_upsert_dropping_a_stale_key_holder_scrubs_after_its_caller_goes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;

    // Jira has given ARCH-1 to another issue, so the cached holder is dropped.
    let evict = {
        let storage = storage.clone();
        async move {
            storage
                .upsert_issues(
                    t,
                    FULL,
                    vec![issue("2", "ARCH-1", "ARCH", "New holder", None)],
                )
                .await
                .map(|()| 1)
        }
    };
    assert_an_eviction_scrubs_after_its_caller_goes(
        dir.path(),
        storage,
        files,
        "SELECT COUNT(*) FROM issues WHERE issue_id = '2'",
        evict,
    )
    .await;
}

/// The async reconcile and project eviction evict and scrub.
#[tokio::test]
async fn async_evictions_leave_no_trace_in_the_database_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    let evicted = storage
        .reconcile_project_membership(t.clone(), ProjectKey::new("ARCH"), HashSet::new())
        .await
        .expect("reconcile");
    assert_eq!(evicted, 1);
    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    drop(storage);

    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    storage
        .upsert_projects(t.clone(), FULL, vec![project_record("ARCH")])
        .await
        .expect("project");
    let evicted = storage
        .evict_projects_missing_from(t, Vec::new())
        .await
        .expect("evict");
    assert_eq!(evicted, 1);
    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    drop(storage);
}

/// Which async purge a test runs.
#[derive(Clone, Copy, Debug)]
enum AsyncPurge {
    /// `purge_tenant`, removing the site's record too, as a sign-out does.
    Tenant,
    /// `purge_issue_content`, as lowering the policy to `MetadataOnly` does.
    IssueContent,
}

impl AsyncPurge {
    const ALL: [Self; 2] = [Self::Tenant, Self::IssueContent];

    fn run(
        self,
        storage: &SqliteStorage,
        t: &TenantKey,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), JiraError>>>> {
        let storage = storage.clone();
        let t = t.clone();
        match self {
            Self::Tenant => Box::pin(async move { storage.purge_tenant(t, true).await }),
            Self::IssueContent => Box::pin(async move { storage.purge_issue_content(t).await }),
        }
    }

    /// A count, read outside the pool, that is 1 once the purge has committed.
    fn committed(self) -> &'static str {
        match self {
            Self::Tenant => "SELECT COUNT(*) = 0 FROM issues",
            Self::IssueContent => "SELECT COUNT(*) = 0 FROM comments",
        }
    }

    /// Asserts that nothing of `t`'s cached content is left in the tables or the index.
    async fn assert_no_content_left(self, storage: &SqliteStorage, t: &TenantKey) {
        let comments = count(
            storage,
            "SELECT COUNT(*) FROM comments WHERE account_id = ?1 AND site_id = ?2",
            t,
        )
        .await;
        assert_eq!(comments, 0, "{self:?} left comments");
        let content_docs = count(
            storage,
            "SELECT COUNT(*) FROM search_documents WHERE account_id = ?1 AND site_id = ?2
             AND source_type IN ('description', 'comment')",
            t,
        )
        .await;
        assert_eq!(content_docs, 0, "{self:?} left content in the index");
        let descriptions = count(
            storage,
            "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2
             AND description_adf_json IS NOT NULL",
            t,
        )
        .await;
        assert_eq!(descriptions, 0, "{self:?} left descriptions");
        if let Self::Tenant = self {
            assert_eq!(
                doc_count(storage, t).await,
                0,
                "{self:?} left index entries"
            );
            let issues = count(
                storage,
                "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2",
                t,
            )
            .await;
            assert_eq!(issues, 0, "{self:?} left issues");
        }
        assert_fts_consistent(storage).await;
    }
}

/// The async purges purge and scrub.
#[tokio::test]
async fn async_purges_leave_no_trace_in_the_database_files() {
    for purge in AsyncPurge::ALL {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
        purge.run(&storage, &t).await.expect("purge");
        for f in &files {
            assert!(
                !file_contains_sentinel(f),
                "{purge:?}: {} still holds it",
                f.display()
            );
        }
        purge.assert_no_content_left(&storage, &t).await;
        drop(storage);
    }
}

/// Once its write has committed, an async purge scrubs even if its caller has gone without
/// being polled again, as when a sign-out or a cache settings change is dropped (#16).
#[tokio::test]
async fn an_async_purge_whose_caller_goes_after_it_commits_still_scrubs() {
    for purge in AsyncPurge::ALL {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
        let purging = purge.run(&storage, &t);
        assert_an_eviction_scrubs_after_its_caller_goes(
            dir.path(),
            storage,
            files,
            purge.committed(),
            async move { purging.await.map(|()| 1) },
        )
        .await;
    }
}

/// An async purge queued behind writes that cache content for its tenant runs after them,
/// so that content is purged with the rest and scrubbed from the database files: no write
/// queued before the purge can commit after it (ADR-011).
#[test]
fn an_async_purge_runs_after_the_writes_queued_before_it() {
    for purge in AsyncPurge::ALL {
        current_thread_runtime(READERS + 1).block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("cache.db");
            let storage = open_plaintext_file_for_tests(&path).expect("open");
            let t = tenant(&storage, "acc", "site").await;
            let gate = Gate::new();
            let held_gate = Arc::clone(&gate);
            let mut held = Box::pin(storage.write(move |_| {
                held_gate.pass();
                Ok(())
            }));
            assert!(poll_once(&mut held).await.is_pending());
            gate.arrivals(1).await;

            let i = issue(
                "1",
                "ARCH-1",
                "ARCH",
                "Harmless summary",
                Some(&format!("Confidential {SENTINEL} rollout")),
            );
            let mut caching = Box::pin(storage.upsert_issues(t.clone(), FULL, vec![i.clone()]));
            assert!(
                poll_once(&mut caching).await.is_pending(),
                "the issue queues"
            );
            let mut commenting = Box::pin(storage.replace_issue_comments(
                t.clone(),
                FULL,
                i.id.clone(),
                i.key.clone(),
                i.project_key.clone(),
                vec![comment(
                    "c-1",
                    "1",
                    &format!("Private {SENTINEL} remark"),
                    "Alice",
                    "2026-02-02T00:00:00Z",
                )],
            ));
            assert!(
                poll_once(&mut commenting).await.is_pending(),
                "the comments queue"
            );
            let mut purging = purge.run(&storage, &t);
            assert!(
                poll_once(&mut purging).await.is_pending(),
                "the purge queues behind them"
            );

            gate.open();
            held.await.expect("held write");
            caching.await.expect("the issue is cached");
            commenting.await.expect("the comments are cached");
            purging.await.expect("purge");

            purge.assert_no_content_left(&storage, &t).await;
            for f in [path.clone(), dir.path().join("cache.db-wal")] {
                assert!(
                    !file_contains_sentinel(&f),
                    "{purge:?}: {} still holds it",
                    f.display()
                );
            }
            assert!(!gate.gave_up());
            drop(storage);
        });
    }
}

/// Stores `lowered` as the policy of the site [`file_db_with_sentinel`] made, as lowering
/// the policy in the cache settings does before it purges.
async fn lower_policy(storage: &SqliteStorage, lowered: CachePolicy) {
    let mut lowered_site = site("acc", "site");
    lowered_site.cache_config.policy = lowered;
    storage
        .upsert_account_site(lowered_site)
        .await
        .expect("store the lower policy");
}

/// A sync, list load or comment that started under a fuller policy and is still running when
/// the user lowers the policy queues its writes after the purge, with the policy it started
/// with. They must not bring back what the lower policy does not allow (ADR-004).
#[tokio::test]
async fn a_write_queued_after_lowering_to_metadata_only_stores_no_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    lower_policy(&storage, CachePolicy::MetadataOnly).await;
    storage
        .purge_issue_content(t.clone())
        .await
        .expect("purge content");

    // Started under `FullSelectedProjects`, so they still carry it.
    let mut late = issue(
        "1",
        "ARCH-1",
        "ARCH",
        "Harmless summary",
        Some(&format!("Late {SENTINEL} description")),
    );
    late.custom_fields.insert(
        "customfield_1".into(),
        serde_json::json!(format!("late {SENTINEL}")),
    );
    storage
        .upsert_issues(t.clone(), FULL, vec![late.clone()])
        .await
        .expect("late issue");
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            late.id.clone(),
            late.key.clone(),
            late.project_key.clone(),
            vec![comment(
                "c-1",
                "1",
                &format!("Late {SENTINEL} remark"),
                "Alice",
                "2026-02-03T00:00:00Z",
            )],
        )
        .await
        .expect("late comments");
    storage
        .upsert_comment(
            t.clone(),
            FULL,
            late.key.clone(),
            late.project_key.clone(),
            comment(
                "c-2",
                "1",
                &format!("Late {SENTINEL} reply"),
                "Bo",
                "2026-02-04T00:00:00Z",
            ),
        )
        .await
        .expect("late comment");

    AsyncPurge::IssueContent
        .assert_no_content_left(&storage, &t)
        .await;
    let custom_fields = count(
        &storage,
        "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2
         AND custom_fields_json != '{}'",
        &t,
    )
    .await;
    assert_eq!(custom_fields, 0, "custom fields came back");
    assert_eq!(
        count(
            &storage,
            "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2",
            &t
        )
        .await,
        1,
        "the issue's metadata is still cached"
    );
    for f in &files {
        assert!(!file_contains_sentinel(f), "{} holds it", f.display());
    }
    drop(storage);
}

/// As [`a_write_queued_after_lowering_to_metadata_only_stores_no_content`], for a lowering
/// to `Disabled`, which keeps nothing of the site's issues on disk.
#[tokio::test]
async fn a_write_queued_after_lowering_to_disabled_stores_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    lower_policy(&storage, CachePolicy::Disabled).await;
    storage
        .purge_tenant(t.clone(), false)
        .await
        .expect("purge the cache");

    // Started under `FullSelectedProjects`, so they still carry it.
    let late = issue(
        "1",
        "ARCH-1",
        "ARCH",
        &format!("Late {SENTINEL} summary"),
        Some(&format!("Late {SENTINEL} description")),
    );
    storage
        .upsert_projects(t.clone(), FULL, vec![project_record("ARCH")])
        .await
        .expect("late projects");
    storage
        .upsert_issues(t.clone(), FULL, vec![late.clone()])
        .await
        .expect("late issue");
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            late.id.clone(),
            late.key.clone(),
            late.project_key.clone(),
            vec![comment(
                "c-1",
                "1",
                &format!("Late {SENTINEL} remark"),
                "Alice",
                "2026-02-03T00:00:00Z",
            )],
        )
        .await
        .expect("late comments");
    storage
        .upsert_comment(
            t.clone(),
            FULL,
            late.key.clone(),
            late.project_key.clone(),
            comment(
                "c-2",
                "1",
                &format!("Late {SENTINEL} reply"),
                "Bo",
                "2026-02-04T00:00:00Z",
            ),
        )
        .await
        .expect("late comment");
    storage
        .record_recent_issue(t.clone(), FULL, late.clone())
        .await
        .expect("late recent issue");
    storage
        .save_draft(
            t.clone(),
            FULL,
            draft_for(&late, &format!("late {SENTINEL} draft")),
        )
        .await
        .expect("late draft");
    storage
        .mark_issue_seen(t.clone(), FULL, late.id.clone(), Utc::now())
        .await
        .expect("late seen issue");
    storage
        .start_list(t.clone(), FULL, "my_work".into(), Utc::now())
        .await
        .expect("late list view");
    storage
        .mark_list_seen(t.clone(), FULL, "project:ARCH".into(), Utc::now())
        .await
        .expect("late seen list");
    let mut noticed = notification("ARCH-1", 1);
    noticed.summary = format!("Late {SENTINEL} summary");
    storage
        .upsert_notifications(t.clone(), vec![noticed])
        .await
        .expect("late notification");

    for table in [
        "issues",
        "search_documents",
        "comments",
        "projects",
        "recent_issues",
        "seen_issues",
        "list_views",
        "drafts",
        "notifications",
    ] {
        let rows = count(
            &storage,
            &format!("SELECT COUNT(*) FROM {table} WHERE account_id = ?1 AND site_id = ?2"),
            &t,
        )
        .await;
        assert_eq!(rows, 0, "{table} came back");
    }
    assert_fts_consistent(&storage).await;
    for f in &files {
        assert!(!file_contains_sentinel(f), "{} holds it", f.display());
    }
    drop(storage);
}

#[tokio::test]
async fn evicting_a_project_leaves_no_trace_in_the_database_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t, files) = file_db_with_sentinel(dir.path()).await;
    storage
        .upsert_projects(t.clone(), FULL, vec![project_record("ARCH")])
        .await
        .expect("project");

    let evicted = storage
        .evict_projects_missing_from(t.clone(), vec![])
        .await
        .expect("evict");

    assert_eq!(evicted, 1);
    for f in &files {
        assert!(!file_contains_sentinel(f), "{} still holds it", f.display());
    }
    assert_fts_consistent(&storage).await;
    drop(storage);
}

#[tokio::test]
async fn a_failed_fts_optimise_on_purge_is_reported() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    storage
        .upsert_projects(
            t.clone(),
            FULL,
            vec![Project {
                id: ProjectId::new("p-1"),
                key: ProjectKey::new("ARCH"),
                name: "Architecture".into(),
                project_type_key: None,
                style: None,
                avatar_url: None,
                is_favourite: false,
                starred_in_jira: false,
            }],
        )
        .await
        .expect("project");
    // The optimise step merges every tenant's index, so one that is missing makes it fail. The
    // purged tenant has no search entries, so nothing before that step touches an index.
    let other = tenant(&storage, "acc-b", "site").await;
    upsert(
        &storage,
        &other,
        &[issue("1", "OPS-1", "OPS", "Other", None)],
    )
    .await;
    on_writer(&storage, |conn| {
        for index in fts_tables(conn) {
            conn.execute_batch(&format!("DROP TABLE {index}"))
                .expect("drop index");
        }
    })
    .await;

    let result = storage.purge_tenant(t.clone(), false).await;

    assert!(
        matches!(&result, Err(JiraError::Storage(m)) if m.contains("optimise")),
        "{result:?}"
    );
    assert!(
        storage
            .list_projects(t.clone())
            .await
            .expect("projects")
            .is_empty()
    );
}

// -----------------------------------------------------------------------------
// Moved issues, reused keys, schema upgrades and corrupt timestamps (#75)
// -----------------------------------------------------------------------------

#[tokio::test]
async fn moved_issue_comment_documents_are_found_under_the_new_key_only() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue("1", "ARCH-1", "ARCH", "Moved ticket", None);
    upsert(&storage, &t, std::slice::from_ref(&i)).await;
    storage
        .replace_issue_comments(
            t.clone(),
            FULL,
            i.id.clone(),
            i.key.clone(),
            i.project_key.clone(),
            vec![comment(
                "c-1",
                "1",
                "Flaky turbine reading",
                "Alice",
                "2026-02-01T11:00:00Z",
            )],
        )
        .await
        .expect("comments");

    i.key = IssueKey::new("OPS-7");
    i.project_key = ProjectKey::new("OPS");
    upsert(&storage, &t, std::slice::from_ref(&i)).await;

    let found = hits(&storage, &t, "\"turbine\"").await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].source_type, SearchFieldKind::Comment);
    assert_eq!(found[0].issue_key.as_str(), "OPS-7");
    assert_eq!(found[0].project_key.as_str(), "OPS");
    let in_project = async |key: &str| {
        search(
            &storage,
            &t,
            TextMatch::Fts("\"turbine\"".to_owned()),
            SearchFilter {
                project_key: Some(ProjectKey::new(key)),
                ..SearchFilter::default()
            },
        )
        .await
        .expect("filtered search")
        .len()
    };
    assert_eq!(in_project("OPS").await, 1);
    assert_eq!(
        in_project("ARCH").await,
        0,
        "no document is left under the old key"
    );
    assert_eq!(
        count(
            &storage,
            "SELECT COUNT(*) FROM search_documents
             WHERE account_id = ?1 AND site_id = ?2 AND issue_key = 'ARCH-1'",
            &t,
        )
        .await,
        0
    );
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn recent_issue_follows_a_moved_issue_to_its_new_project() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let mut i = issue("1", "ARCH-1", "ARCH", "Moved ticket", None);
    storage
        .record_recent_issue(t.clone(), FULL, i.clone())
        .await
        .expect("recent");

    i.key = IssueKey::new("OPS-7");
    i.project_key = ProjectKey::new("OPS");
    storage
        .record_recent_issue(t.clone(), FULL, i.clone())
        .await
        .expect("recent again");

    let recents = storage
        .list_recent_issues(t.clone(), 10)
        .await
        .expect("list");
    assert_eq!(recents.len(), 1);
    assert_eq!(recents[0].issue_key.as_str(), "OPS-7");
    assert_eq!(recents[0].project_key.as_str(), "OPS");
}

#[tokio::test]
async fn a_batch_with_a_reused_key_stores_the_other_issues() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    // Cached before the issue holding ARCH-1 moved away and the key went to another issue.
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Stale holder", Some("orchid"))],
    )
    .await;

    storage
        .upsert_issues(
            t.clone(),
            FULL,
            vec![
                issue("2", "ARCH-2", "ARCH", "Before", None),
                issue("3", "ARCH-1", "ARCH", "New holder", None),
                issue("4", "ARCH-4", "ARCH", "After", None),
            ],
        )
        .await
        .expect("a reused key must not abort the batch");

    assert_eq!(
        all_cached_keys(&storage, &t).await,
        vec!["ARCH-1", "ARCH-2", "ARCH-4"]
    );
    let holder = storage
        .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
        .await
        .expect("read")
        .expect("present");
    assert_eq!(holder.id.as_str(), "3");
    assert!(
        issue_by_id(&storage, &t, &IssueId::new("1"))
            .await
            .expect("read")
            .is_none(),
        "the stale row is dropped; its next sync fetches it under its new key"
    );
    assert!(hits(&storage, &t, "\"orchid\"").await.is_empty());
    assert_fts_consistent(&storage).await;
}

#[tokio::test]
async fn issues_swapping_keys_in_one_batch_are_both_stored() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-1", "ARCH", "First", None),
            issue("2", "ARCH-2", "ARCH", "Second", None),
        ],
    )
    .await;

    upsert(
        &storage,
        &t,
        &[
            issue("1", "ARCH-2", "ARCH", "First", None),
            issue("2", "ARCH-1", "ARCH", "Second", None),
        ],
    )
    .await;

    let id_of = async |key: &str| {
        storage
            .get_issue_by_key(t.clone(), IssueKey::new(key))
            .await
            .expect("read")
            .map(|i| i.id.as_str().to_owned())
    };
    assert_eq!(id_of("ARCH-1").await.as_deref(), Some("2"));
    assert_eq!(id_of("ARCH-2").await.as_deref(), Some("1"));
    assert_fts_consistent(&storage).await;
}

#[test]
fn a_guarded_alter_ignores_only_a_duplicate_column() {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE t (a TEXT)")
        .expect("table");

    add_column_if_missing(&conn, "ALTER TABLE t ADD COLUMN b TEXT").expect("added");
    add_column_if_missing(&conn, "ALTER TABLE t ADD COLUMN b TEXT")
        .expect("a column that already exists is not an error");

    let err = add_column_if_missing(&conn, "ALTER TABLE missing ADD COLUMN b TEXT")
        .expect_err("any other failure is reported");
    assert!(matches!(err, JiraError::Storage(_)), "{err:?}");
}

/// Overwrites stored timestamps with a value that is not RFC 3339.
async fn corrupt(storage: &SqliteStorage, sql: &str) {
    let sql = sql.to_owned();
    on_writer(storage, move |conn| {
        conn.execute(&sql, []).expect("corrupt a stored timestamp");
    })
    .await;
}

const CORRUPT: &str = "not-a-time";

fn assert_corrupt_timestamp_error<T: std::fmt::Debug>(result: Result<T, JiraError>) {
    let err = result.expect_err("a corrupt timestamp is an error, not the current time");
    let JiraError::Storage(message) = &err else {
        panic!("expected a storage error: {err:?}");
    };
    assert!(
        !message.contains(CORRUPT),
        "the stored value is not echoed: {message}"
    );
}

#[tokio::test]
async fn a_corrupt_issue_timestamp_is_not_read_as_now() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Ticket", None)],
    )
    .await;
    corrupt(
        &storage,
        &format!("UPDATE issues SET updated_at = '{CORRUPT}' WHERE issue_id = '1'"),
    )
    .await;

    assert_corrupt_timestamp_error(
        storage
            .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
            .await,
    );
    assert_corrupt_timestamp_error(storage.list_issues(t.clone(), None, None, 10, 0).await);
}

#[tokio::test]
async fn a_corrupt_checkpoint_is_not_read_as_now() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    storage
        .upsert_sync_state(t.clone(), checkpoint("project:ARCH").clone())
        .await
        .expect("checkpoint");
    storage
        .record_reconciled_at(
            t.clone(),
            ("project:ARCH").to_owned(),
            ts("2026-03-01T00:00:00Z"),
        )
        .await
        .expect("reconciled");
    corrupt(
        &storage,
        &format!("UPDATE sync_state SET watermark = '{CORRUPT}', last_reconciled_at = '{CORRUPT}'"),
    )
    .await;

    assert_corrupt_timestamp_error(
        storage
            .get_sync_state(t.clone(), ("project:ARCH").to_owned())
            .await,
    );
    assert_corrupt_timestamp_error(
        storage
            .last_reconciled_at(t.clone(), ("project:ARCH").to_owned())
            .await,
    );
}

#[tokio::test]
async fn a_corrupt_recent_issue_time_is_not_read_as_now() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    storage
        .record_recent_issue(
            t.clone(),
            FULL,
            (issue("1", "ARCH-1", "ARCH", "Ticket", None)).clone(),
        )
        .await
        .expect("recent");
    corrupt(
        &storage,
        &format!("UPDATE recent_issues SET viewed_at = '{CORRUPT}'"),
    )
    .await;

    assert_corrupt_timestamp_error(storage.list_recent_issues(t.clone(), 10).await);
}

/// Stores sites `healthy` (created 30 days ago, used 2 hours ago) and `damaged` (created a
/// day ago, used an hour ago, so it would sort first), then corrupts `column` of `damaged`.
async fn sites_with_one_damaged(storage: &SqliteStorage, column: &str) -> (TenantKey, TenantKey) {
    let now = Utc::now();
    let healthy = AccountSite {
        created_at: now - chrono::Duration::days(30),
        ..site("healthy", "site")
    };
    let damaged = AccountSite {
        created_at: now - chrono::Duration::days(1),
        ..site("damaged", "site")
    };
    for (s, used) in [(&healthy, 2), (&damaged, 1)] {
        storage.upsert_account_site(s.clone()).await.expect("site");
        storage
            .mark_site_used(s.tenant_key(), now - chrono::Duration::hours(used))
            .await
            .expect("mark used");
    }
    corrupt(
        storage,
        &format!("UPDATE accounts_sites SET {column} = '{CORRUPT}' WHERE account_id = 'damaged'"),
    )
    .await;
    (healthy.tenant_key(), damaged.tenant_key())
}

#[tokio::test]
async fn a_site_with_a_corrupt_time_is_still_listed_and_ordered_last() {
    for column in ["last_used_at", "created_at"] {
        let storage = SqliteStorage::open_in_memory().expect("open");
        let (healthy, damaged) = sites_with_one_damaged(&storage, column).await;

        let by_use: Vec<TenantKey> = storage
            .sites_by_last_use()
            .await
            .unwrap_or_else(|e| panic!("{column}: one damaged row fails the listing: {e:?}"))
            .iter()
            .map(AccountSite::tenant_key)
            .collect();
        assert_eq!(by_use, vec![healthy.clone(), damaged.clone()], "{column}");

        let listed = storage
            .list_account_sites()
            .await
            .unwrap_or_else(|e| panic!("{column}: one damaged row fails the listing: {e:?}"));
        assert_eq!(listed.len(), 2, "{column}");
        let damaged_site = listed
            .iter()
            .find(|s| s.tenant_key() == damaged)
            .expect("damaged site still listed");
        if column == "created_at" {
            assert_eq!(
                damaged_site.created_at, UNKNOWN_TIME,
                "an unreadable time is marked unknown, never read as now"
            );
        }
    }
}

#[tokio::test]
async fn a_saved_view_with_a_corrupt_time_is_still_listed() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    storage
        .save_view(
            t.clone(),
            (SavedView {
                id: SavedViewId::new("v-1"),
                name: "Open work".into(),
                jql: "statusCategory != Done".into(),
                project_key: None,
                columns: Vec::new(),
                group_by: None,
                created_at: ts("2026-02-01T00:00:00Z"),
            })
            .clone(),
        )
        .await
        .expect("save view");
    corrupt(
        &storage,
        &format!("UPDATE saved_views SET created_at = '{CORRUPT}'"),
    )
    .await;

    let views = storage
        .list_saved_views(t.clone())
        .await
        .expect("one damaged time does not fail the listing");
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].name, "Open work");
    assert_eq!(views[0].created_at, UNKNOWN_TIME);
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[cfg(unix)]
#[tokio::test]
async fn a_new_database_and_its_directory_are_private_to_the_user() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("rusty-jira");
    let path = data_dir.join("cache.db");
    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Summary", None)],
    )
    .await;

    assert_eq!(mode(&data_dir), 0o700, "data directory");
    for name in ["cache.db", "cache.db-wal", "cache.db-shm", "instance.lock"] {
        assert_eq!(mode(&data_dir.join(name)), 0o600, "{name}");
    }
    drop(storage);
}

#[cfg(unix)]
#[tokio::test]
async fn opening_tightens_an_existing_database_and_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("rusty-jira");
    let path = data_dir.join("cache.db");
    {
        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("first open");
        let t = tenant(&storage, "acc", "site").await;
        upsert(
            &storage,
            &t,
            &[issue("1", "ARCH-1", "ARCH", "Summary", None)],
        )
        .await;
    }
    let loosen = |p: &Path, m: u32| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).expect("chmod")
    };
    loosen(&data_dir, 0o755);
    loosen(&path, 0o644);

    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("second open");
    let t = site("acc", "site").tenant_key();
    upsert(
        &storage,
        &t,
        &[issue("2", "ARCH-2", "ARCH", "Summary", None)],
    )
    .await;

    assert_eq!(mode(&data_dir), 0o700, "data directory");
    for name in ["cache.db", "cache.db-wal", "cache.db-shm", "instance.lock"] {
        assert_eq!(mode(&data_dir.join(name)), 0o600, "{name}");
    }
    drop(storage);
}

/// The cache database and its companions, by name, with their contents.
fn database_files(data_dir: &Path) -> BTreeMap<String, Vec<u8>> {
    ["cache.db", "cache.db-wal", "cache.db-shm"]
        .into_iter()
        .filter_map(|name| {
            let bytes = std::fs::read(data_dir.join(name)).ok()?;
            Some((name.to_owned(), bytes))
        })
        .collect()
}

/// A second open of a data directory that is in use is refused as another running copy, and
/// it neither reads nor writes the database (ADR-010).
#[tokio::test]
async fn a_second_open_of_a_data_directory_in_use_is_refused_and_leaves_the_database_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("rusty-jira");
    let path = data_dir.join("cache.db");
    let first = SqliteStorage::open_file(&path, &test_database_key()).expect("first open");
    let t = tenant(&first, "acc", "site").await;
    upsert(&first, &t, &[issue("1", "ARCH-1", "ARCH", "Summary", None)]).await;
    let before = database_files(&data_dir);
    assert!(before.contains_key("cache.db"));

    match SqliteStorage::open_file(&path, &test_database_key()) {
        Err(JiraError::AlreadyRunning { data_dir: named }) => {
            assert_eq!(Path::new(&named), data_dir.as_path());
        }
        Err(other) => panic!("expected AlreadyRunning, got {other:?}"),
        Ok(_) => panic!("a second open of a data directory in use must be refused"),
    }

    assert_eq!(
        database_files(&data_dir),
        before,
        "the database is untouched"
    );
    assert_eq!(
        first
            .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
            .await
            .expect("read")
            .map(|i| i.key),
        Some(IssueKey::new("ARCH-1")),
        "the first storage keeps working"
    );
}

/// A lock held by anything else, here a plain handle standing in for another process, stops
/// the open before the database file is even created.
#[test]
fn a_held_lock_stops_the_open_before_the_database_is_created() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("rusty-jira");
    std::fs::create_dir(&data_dir).expect("data dir");
    let holder = std::fs::File::create(data_dir.join("instance.lock")).expect("lock file");
    holder.try_lock().expect("hold the lock");

    assert!(matches!(
        SqliteStorage::open_file(data_dir.join("cache.db"), &test_database_key()),
        Err(JiraError::AlreadyRunning { .. })
    ));
    assert!(
        !data_dir.join("cache.db").exists(),
        "no database was created"
    );
}

/// The lock lasts as long as any clone of the storage, and the next open succeeds once the
/// last one is dropped.
#[test]
fn the_next_open_succeeds_once_every_clone_of_the_first_storage_is_dropped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("rusty-jira").join("cache.db");
    let first = SqliteStorage::open_file(&path, &test_database_key()).expect("first open");
    let clone = first.clone();
    drop(first);
    assert!(matches!(
        SqliteStorage::open_file(&path, &test_database_key()),
        Err(JiraError::AlreadyRunning { .. })
    ));

    drop(clone);
    SqliteStorage::open_file(&path, &test_database_key())
        .expect("open after the first storage is gone");
}

/// A child process shares its parent's open files from when it is created until it starts its
/// own program, and a shared file keeps its lock when only one side closes it. Closing the
/// storage releases the lock all the same. A duplicate of the lock file stands in for the child.
#[cfg(unix)]
#[test]
fn closing_the_storage_releases_the_lock_even_while_a_child_process_shares_the_lock_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("first open");
    let _shared = storage
        .inner
        ._instance_lock
        .as_ref()
        .expect("a file database holds the lock")
        ._file
        .0
        .try_clone()
        .expect("share the lock file");

    drop(storage);

    SqliteStorage::open_file(&path, &test_database_key()).expect("the same file reopens at once");
}

/// The lock is per data directory: copies with different data directories run side by side.
#[test]
fn different_data_directories_do_not_block_each_other() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _one = SqliteStorage::open_file(
        dir.path().join("one").join("cache.db"),
        &test_database_key(),
    )
    .expect("one");
    let _two = SqliteStorage::open_file(
        dir.path().join("two").join("cache.db"),
        &test_database_key(),
    )
    .expect("two");
}

/// Names the data directory a [`lock_holding_child_process`] run should lock.
const LOCK_CHILD_DIR: &str = "RUSTY_JIRA_TEST_LOCK_CHILD_DIR";

/// Not a test on its own: a no-op unless [`LOCK_CHILD_DIR`] is set. Run as a child process by
/// `a_lock_left_by_a_killed_process_does_not_block_the_next_open`, it opens the storage in that
/// directory, writes `child-ready` beside the directory and waits to be killed. The wait is
/// bounded, so a parent that fails before killing it cannot leave it holding the lock.
#[test]
fn lock_holding_child_process() {
    let Some(data_dir) = std::env::var_os(LOCK_CHILD_DIR).map(std::path::PathBuf::from) else {
        return;
    };
    let _storage = SqliteStorage::open_file(data_dir.join("cache.db"), &test_database_key())
        .expect("child open");
    let ready = data_dir.parent().expect("parent").join("child-ready");
    std::fs::write(ready, b"").expect("ready marker");
    std::thread::sleep(std::time::Duration::from_secs(60));
}

/// Kills the child process when dropped, so a failed assertion cannot leave it running.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A process that dies while holding the lock, as after a crash, releases it: the operating
/// system drops the lock with the process, so there is no stale lock to clean up (ADR-010).
#[test]
fn a_lock_left_by_a_killed_process_does_not_block_the_next_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("rusty-jira");
    let path = data_dir.join("cache.db");
    let ready = dir.path().join("child-ready");
    // The helper's name as libtest knows it: its module path without the crate name.
    let helper = concat!(module_path!(), "::lock_holding_child_process")
        .split_once("::")
        .expect("module path")
        .1;
    let mut child = KillOnDrop(
        std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([helper, "--exact", "--test-threads=1"])
            .env(LOCK_CHILD_DIR, &data_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start the child"),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !ready.exists() {
        if let Some(status) = child.0.try_wait().expect("child status") {
            panic!("the child exited before taking the lock: {status}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the child did not take the lock"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        matches!(
            SqliteStorage::open_file(&path, &test_database_key()),
            Err(JiraError::AlreadyRunning { .. })
        ),
        "the child holds the lock"
    );

    child.0.kill().expect("kill the child");
    child.0.wait().expect("wait for the child");

    SqliteStorage::open_file(&path, &test_database_key())
        .expect("open after the holder was killed");
}

// -----------------------------------------------------------------------------
// Connection set-up (ADR-011)
// -----------------------------------------------------------------------------

/// Asserts the settings every connection to a storage's database gets, whichever opened it.
fn assert_connection_settings(conn: &Connection, file: bool) {
    assert_eq!(connection_pragma(conn, "foreign_keys"), "1", "foreign_keys");
    assert_eq!(
        connection_pragma(conn, "busy_timeout"),
        "5000",
        "busy_timeout"
    );
    assert_eq!(
        connection_pragma(conn, "secure_delete"),
        "1",
        "secure_delete"
    );
    assert_eq!(connection_pragma(conn, "temp_store"), "2", "temp_store");
    let folded: String = conn
        .query_row("SELECT rj_casefold('ÉCLAIR')", [], |r| r.get(0))
        .expect("rj_casefold is registered");
    assert_eq!(folded, "éclair");
    if file {
        assert_eq!(connection_pragma(conn, "journal_mode"), "wal");
        assert_eq!(connection_pragma(conn, "synchronous"), "1", "NORMAL");
    }
}

#[tokio::test]
async fn every_connection_to_a_file_database_gets_the_same_settings() {
    let dir = tempfile::tempdir().expect("tempdir");
    let storage =
        SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key()).expect("open");
    on_writer(&storage, |conn| assert_connection_settings(conn, true)).await;

    let second = storage
        .inner
        .location
        .open_connection()
        .expect("second connection");
    assert_connection_settings(&second, true);
}

#[tokio::test]
async fn every_connection_to_a_memory_database_gets_the_same_settings() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    on_writer(&storage, |conn| assert_connection_settings(conn, false)).await;

    let second = storage
        .inner
        .location
        .open_connection()
        .expect("second connection");
    assert_connection_settings(&second, false);
}

/// Connections opened to an in-memory storage share its database, so pooled readers and a
/// writer can use one in tests (ADR-011).
#[tokio::test]
async fn connections_to_a_memory_database_see_each_others_committed_writes() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Shared ticket", None)],
    )
    .await;

    let second = storage
        .inner
        .location
        .open_connection()
        .expect("second connection");
    let summary: String = second
        .query_row(
            "SELECT summary FROM issues WHERE issue_key = 'ARCH-1'",
            [],
            |r| r.get(0),
        )
        .expect("the second connection reads the first's write");
    assert_eq!(summary, "Shared ticket");

    second
        .execute(
            "UPDATE issues SET summary = 'Changed elsewhere' WHERE issue_key = 'ARCH-1'",
            [],
        )
        .expect("update from the second connection");
    assert_eq!(
        storage
            .get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
            .await
            .expect("read")
            .map(|i| i.summary),
        Some("Changed elsewhere".to_owned())
    );
}

/// Each in-memory storage has a database of its own.
#[tokio::test]
async fn separate_memory_databases_do_not_share_data() {
    let one = SqliteStorage::open_in_memory().expect("one");
    let two = SqliteStorage::open_in_memory().expect("two");
    let t = tenant(&one, "acc", "site").await;
    upsert(
        &one,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Only in one", None)],
    )
    .await;

    assert!(two.list_account_sites().await.expect("sites").is_empty());
    assert_eq!(
        two.get_issue_by_key(t.clone(), IssueKey::new("ARCH-1"))
            .await
            .expect("read")
            .map(|i| i.key),
        None
    );
}

/// The start-up migrations run in one transaction: when a late step fails, the open fails and
/// none of the earlier steps is left behind (ADR-011).
#[test]
fn a_failed_migration_leaves_no_partial_schema() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    {
        // A `schema_migrations` table the migration keeps, with a trigger that refuses its
        // last step, the record of the last migration.
        let seed = keyed_connection(&path);
        seed.execute_batch(
            "CREATE TABLE schema_migrations (
                 version INTEGER PRIMARY KEY,
                 applied_at TEXT NOT NULL
             );
             CREATE TRIGGER refuse_migration_record BEFORE INSERT ON schema_migrations
             WHEN NEW.version = 5
             BEGIN
                 SELECT RAISE(ABORT, 'refused');
             END;",
        )
        .expect("seed schema");
    }

    match SqliteStorage::open_file(&path, &test_database_key()) {
        Err(JiraError::Storage(message)) => assert!(
            message.starts_with("record migration 5"),
            "fails at the last step: {message}"
        ),
        Err(other) => panic!("expected a storage error, got {other:?}"),
        Ok(_) => panic!("the migration cannot be recorded, so the open must fail"),
    }

    let conn = keyed_connection(&path);
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(tables, ["schema_migrations"]);
}

/// A write transaction takes the database's write lock when it begins (`BEGIN IMMEDIATE`),
/// not at its first write, so one that reads before it writes cannot find another connection
/// has written in between (ADR-011).
#[test]
fn a_write_transaction_holds_the_write_lock_from_its_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    let storage =
        SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key()).expect("open");
    let mut writer = storage.inner.location.open_connection().expect("writer");
    let other = storage.inner.location.open_connection().expect("other");
    other
        .pragma_update(None, "busy_timeout", 0_i64)
        .expect("do not wait for locks");

    let tx = begin_write(&mut writer).expect("begin");
    let refused = other
        .execute_batch("BEGIN IMMEDIATE")
        .expect_err("the write lock is held before any statement runs");
    assert_eq!(
        refused.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy),
        "{refused}"
    );

    drop(tx);
    other
        .execute_batch("BEGIN IMMEDIATE; ROLLBACK")
        .expect("the lock is released when the transaction ends");
}

fn notification(key: &str, minute: u32) -> IssueNotification {
    IssueNotification {
        issue_key: IssueKey::new(key),
        summary: format!("Summary of {key}"),
        kinds: [NotificationKind::Commented].into_iter().collect(),
        actor_account_id: Some(UserAccountId::new("bo")),
        actor_name: Some("Bo Example".into()),
        detail: None,
        changed_at: ts(&format!("2026-12-01T09:{minute:02}:00Z")),
        read_at: None,
        updated_since_read: false,
        sources: for_you_only(),
    }
}

/// A notification stored before sources existed has no `sources` in its JSON and reads as
/// "For you" (#149).
#[tokio::test]
async fn a_notification_row_written_before_sources_reads_as_for_you() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    let mut value = serde_json::to_value(notification("ARCH-1", 1)).expect("serialise");
    value
        .as_object_mut()
        .expect("an object")
        .remove("sources")
        .expect("the field was written");
    let json = value.to_string();
    let (account, site) = (
        t.account_id.as_str().to_owned(),
        t.site_id.as_str().to_owned(),
    );
    storage
        .write(move |tx| {
            tx.execute(
                "INSERT INTO notifications (account_id, site_id, issue_key, notification_json, changed_at)
                 VALUES (?1, ?2, 'ARCH-1', ?3, '2026-12-01T09:01:00+00:00')",
                params![account, site, json],
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
            Ok(())
        })
        .await
        .expect("an old row");

    let listed = storage.notifications(t).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].sources, for_you_only());
}

/// A notification only a source brought in, `minutes` after midnight on 1 December.
fn source_only(key: &str, minutes: i64) -> IssueNotification {
    let mut stored = notification(key, 0);
    stored.changed_at = ts("2026-12-01T00:00:00Z") + chrono::Duration::minutes(minutes);
    stored.sources =
        std::collections::BTreeSet::from([NotificationSource::Project(ProjectKey::new("ARCH"))]);
    stored
}

/// A "For you" notification, `minutes` after midnight on 1 December.
fn for_you_at(key: &str, minutes: i64) -> IssueNotification {
    let mut stored = notification(key, 0);
    stored.changed_at = ts("2026-12-01T00:00:00Z") + chrono::Duration::minutes(minutes);
    stored
}

/// "For you" and source-only notifications are kept to separate limits, so a new source-only
/// notification is kept however many of the user's own there are (#149).
#[tokio::test]
async fn a_source_only_notification_is_kept_beside_a_full_for_you_list() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    let for_you: Vec<_> = (0..NOTIFICATIONS_KEPT as i64)
        .map(|n| for_you_at(&format!("CORE-{n}"), n))
        .collect();
    storage
        .upsert_notifications(t.clone(), for_you)
        .await
        .expect("store");
    storage
        .upsert_notifications(t.clone(), vec![source_only("ARCH-1", 0)])
        .await
        .expect("store the source-only one");

    let listed = storage.notifications(t).await.expect("list");
    assert_eq!(listed.len(), NOTIFICATIONS_KEPT + 1);
    assert!(listed.iter().any(|n| n.issue_key.as_str() == "ARCH-1"));
    assert!(listed.iter().any(|n| n.issue_key.as_str() == "CORE-0"));
}

/// Past their own limit the oldest source-only notifications go, and none of the user's own
/// does, however old (#149).
#[tokio::test]
async fn source_only_notifications_are_trimmed_to_their_own_limit() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    storage
        .upsert_notifications(t.clone(), vec![for_you_at("CORE-1", -10_000)])
        .await
        .expect("an old one of the user's own");
    let busy: Vec<_> = (0..=SOURCE_NOTIFICATIONS_KEPT as i64)
        .map(|n| source_only(&format!("ARCH-{n}"), n))
        .collect();
    storage
        .upsert_notifications(t.clone(), busy)
        .await
        .expect("store");

    let listed = storage.notifications(t).await.expect("list");
    assert_eq!(listed.len(), SOURCE_NOTIFICATIONS_KEPT + 1);
    assert!(listed.iter().any(|n| n.issue_key.as_str() == "CORE-1"));
    assert!(
        listed.iter().all(|n| n.issue_key.as_str() != "ARCH-0"),
        "the oldest source-only one is dropped"
    );
}

/// The user's own notifications are still kept to the newest [`NOTIFICATIONS_KEPT`], and
/// trimming them leaves the source-only ones alone (#149).
#[tokio::test]
async fn for_you_notifications_are_trimmed_to_their_own_limit() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    storage
        .upsert_notifications(t.clone(), vec![source_only("ARCH-1", -10_000)])
        .await
        .expect("an old source-only one");
    let many: Vec<_> = (0..(NOTIFICATIONS_KEPT as i64 + 5))
        .map(|n| for_you_at(&format!("CORE-{n}"), n))
        .collect();
    storage
        .upsert_notifications(t.clone(), many)
        .await
        .expect("store");

    let listed = storage.notifications(t).await.expect("list");
    assert_eq!(listed.len(), NOTIFICATIONS_KEPT + 1);
    assert!(listed.iter().any(|n| n.issue_key.as_str() == "ARCH-1"));
    assert!(
        (0..5).all(|n| listed
            .iter()
            .all(|kept| kept.issue_key.as_str() != format!("CORE-{n}"))),
        "the oldest five of the user's own are dropped"
    );
}

/// One matched by "For you" as well as a source is the user's own, kept to its limit, not to
/// the source-only one.
#[tokio::test]
async fn a_notification_with_for_you_among_its_sources_is_kept() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    let mut both = notification("ARCH-1", 0);
    both.changed_at = ts("2020-01-01T00:00:00Z");
    both.sources = std::collections::BTreeSet::from([
        NotificationSource::ForYou,
        NotificationSource::Project(ProjectKey::new("ARCH")),
    ]);
    let mut batch = vec![both];
    batch.extend(
        (0..=SOURCE_NOTIFICATIONS_KEPT as i64).map(|n| source_only(&format!("ARCH-{}", n + 2), n)),
    );
    storage
        .upsert_notifications(t.clone(), batch)
        .await
        .expect("store");

    let listed = storage.notifications(t).await.expect("list");
    assert_eq!(listed.len(), SOURCE_NOTIFICATIONS_KEPT + 1);
    assert!(listed.iter().any(|n| n.issue_key.as_str() == "ARCH-1"));
}

/// Notifications are stored one per issue, listed newest first, and replaced when the issue
/// has more activity.
#[tokio::test]
async fn notifications_are_stored_one_per_issue_newest_first() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    assert!(
        storage
            .notifications(t.clone())
            .await
            .expect("none")
            .is_empty()
    );

    storage
        .upsert_notifications(
            t.clone(),
            vec![notification("ARCH-1", 1), notification("ARCH-2", 5)],
        )
        .await
        .expect("store");
    let mut newer = notification("ARCH-1", 9);
    newer.kinds.insert(NotificationKind::StatusChanged);
    storage
        .upsert_notifications(t.clone(), vec![newer.clone()])
        .await
        .expect("replace");

    let listed = storage.notifications(t.clone()).await.expect("list");
    let keys: Vec<&str> = listed.iter().map(|n| n.issue_key.as_str()).collect();
    assert_eq!(keys, vec!["ARCH-1", "ARCH-2"]);
    assert_eq!(listed[0], newer);
}

/// One notification, or all of them, can be marked read and one marked unread again.
#[tokio::test]
async fn notifications_can_be_marked_read_and_unread() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    storage
        .upsert_notifications(
            t.clone(),
            vec![notification("ARCH-1", 1), notification("ARCH-2", 5)],
        )
        .await
        .expect("store");
    let read_at = ts("2026-12-01T10:00:00Z");

    storage
        .set_notification_read(t.clone(), IssueKey::new("ARCH-1"), Some(read_at))
        .await
        .expect("read one");
    let unread: Vec<_> = storage
        .notifications(t.clone())
        .await
        .expect("list")
        .into_iter()
        .filter(IssueNotification::is_unread)
        .map(|n| n.issue_key)
        .collect();
    assert_eq!(unread, vec![IssueKey::new("ARCH-2")]);

    storage
        .mark_all_notifications_read(t.clone(), read_at)
        .await
        .expect("read all");
    assert!(
        storage
            .notifications(t.clone())
            .await
            .expect("list")
            .iter()
            .all(|n| n.read_at == Some(read_at))
    );
    storage
        .set_notification_read(t.clone(), IssueKey::new("ARCH-2"), None)
        .await
        .expect("unread");
    let listed = storage.notifications(t.clone()).await.expect("list");
    let arch_2 = listed.iter().find(|n| n.issue_key.as_str() == "ARCH-2");
    assert!(arch_2.is_some_and(IssueNotification::is_unread));
}

/// Notifications and the check checkpoint belong to one account and site, and a purge of
/// the tenant removes both.
#[tokio::test]
async fn notifications_and_their_checkpoint_are_kept_per_tenant_and_purged() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let a = tenant(&storage, "acc-1", "site-1").await;
    let b = tenant(&storage, "acc-2", "site-1").await;
    let checkpoint = NotificationCheckpoint {
        checked_at: ts("2026-12-01T10:00:00Z"),
        seen_through: ts("2026-12-01T09:58:00Z"),
    };
    storage
        .upsert_notifications(a.clone(), vec![notification("ARCH-1", 1)])
        .await
        .expect("store");
    storage
        .save_notification_checkpoint(a.clone(), checkpoint)
        .await
        .expect("checkpoint");

    assert!(
        storage
            .notifications(b.clone())
            .await
            .expect("b")
            .is_empty()
    );
    assert_eq!(
        storage.notification_checkpoint(b.clone()).await.expect("b"),
        None
    );
    assert_eq!(
        storage.notification_checkpoint(a.clone()).await.expect("a"),
        Some(checkpoint)
    );

    storage.purge_tenant(a.clone(), false).await.expect("purge");
    assert!(
        storage
            .notifications(a.clone())
            .await
            .expect("a")
            .is_empty()
    );
    assert_eq!(
        storage.notification_checkpoint(a.clone()).await.expect("a"),
        None
    );
}

/// Only the newest notifications are kept, so the table cannot grow without bound.
#[tokio::test]
async fn only_the_newest_notifications_are_kept() {
    let storage = SqliteStorage::open_in_memory().expect("db");
    let t = tenant(&storage, "acc-1", "site-1").await;
    let many: Vec<_> = (0..(NOTIFICATIONS_KEPT + 5))
        .map(|i| {
            let mut n = notification(&format!("ARCH-{i}"), 0);
            n.changed_at += chrono::Duration::seconds(i as i64);
            n
        })
        .collect();
    storage
        .upsert_notifications(t.clone(), many.to_vec())
        .await
        .expect("store");
    let kept = storage.notifications(t.clone()).await.expect("list");
    assert_eq!(kept.len(), NOTIFICATIONS_KEPT);
    assert_eq!(
        kept.last().map(|n| n.issue_key.as_str()),
        Some("ARCH-5"),
        "the oldest five are dropped"
    );
}

// -----------------------------------------------------------------------------
// Read pool (ADR-011)
// -----------------------------------------------------------------------------

/// How long a test waits for something that must happen before it fails. It only turns a
/// hang into a failure; no test passes because the wait ran out.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(10);

/// A pooled read held open, after its first statement, until it is released.
struct HeldRead {
    release: std::sync::mpsc::Sender<()>,
    reader: std::sync::mpsc::Receiver<Result<(), JiraError>>,
}

impl HeldRead {
    /// Ends the read and waits for its connection to go back to the pool.
    fn finish(self) {
        let _ = self.release.send(());
        self.reader
            .recv_timeout(HANG_GUARD)
            .expect("the held read ends")
            .expect("the held read");
    }
}

/// Starts a read on another thread and returns once it has a connection and has run a
/// statement, so that it holds a snapshot of the database until it is released.
fn hold_read(storage: &SqliteStorage) -> HeldRead {
    let (entered, has_entered) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let reader = in_background(storage, move |s| async move {
        s.read(move |conn| {
            count_sites(conn)?;
            let _ = entered.send(());
            let _ = released.recv();
            Ok(())
        })
        .await
    });
    has_entered
        .recv_timeout(HANG_GUARD)
        .expect("the held read gets a connection while the others run");
    HeldRead { release, reader }
}

/// Runs `work` on another thread, on a runtime of its own, and returns a receiver for its
/// result. It makes progress while the test's own thread waits.
fn in_background<T, F>(
    storage: &SqliteStorage,
    work: impl FnOnce(SqliteStorage) -> F + Send + 'static,
) -> std::sync::mpsc::Receiver<T>
where
    T: Send + 'static,
    F: Future<Output = T>,
{
    let (done, result) = std::sync::mpsc::channel();
    let storage = storage.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _ = done.send(runtime.block_on(work(storage)));
    });
    result
}

/// How many pooled readers are free.
fn idle_readers(storage: &SqliteStorage) -> usize {
    storage
        .inner
        .readers
        .state
        .lock()
        .expect("read pool state")
        .idle
        .len()
}

#[tokio::test]
async fn a_slow_read_does_not_block_a_concurrent_read() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    tenant(&storage, "acc", "site").await;
    let slow = hold_read(&storage);

    let sites = in_background(&storage, |s| async move { s.list_account_sites().await })
        .recv_timeout(HANG_GUARD)
        .expect("a second read completes while the first is still running")
        .expect("list sites");
    assert_eq!(sites.len(), 1);

    slow.finish();
}

#[tokio::test]
async fn four_reads_run_at_once_and_a_fifth_waits_for_a_free_reader() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    tenant(&storage, "acc", "site").await;
    let mut held: Vec<HeldRead> = (0..4).map(|_| hold_read(&storage)).collect();
    assert_eq!(idle_readers(&storage), 0, "the four reads use every reader");

    let mut fifth = Box::pin(storage.list_account_sites());
    assert!(
        poll_once(&mut fifth).await.is_pending(),
        "the fifth read waits while four are running"
    );
    assert_eq!(
        storage.inner.readers.permits.available_permits(),
        0,
        "it waits for a permit"
    );
    if let Some(one) = held.pop() {
        one.finish();
    }
    let sites = tokio::time::timeout(HANG_GUARD, fifth)
        .await
        .expect("the fifth read runs once a reader is free")
        .expect("list sites");
    assert_eq!(sites.len(), 1);

    for read in held {
        read.finish();
    }
    assert_eq!(
        idle_readers(&storage),
        4,
        "the fifth read used a pooled reader, not a connection of its own"
    );
}

#[tokio::test]
async fn a_pooled_read_cannot_write() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    tenant(&storage, "acc", "site").await;

    let refused = storage
        .read(|conn| Ok(conn.execute("DELETE FROM accounts_sites", [])))
        .await
        .expect("the read itself runs")
        .expect_err("a reader is query-only");
    assert_eq!(
        refused.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ReadOnly),
        "{refused}"
    );
    assert_eq!(storage.list_account_sites().await.expect("sites").len(), 1);
}

fn count_issues(conn: &Connection) -> Result<i64, JiraError> {
    conn.query_row("SELECT COUNT(*) FROM issues", [], |r| r.get(0))
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// A read that runs several statements, such as `index_coverage` or `search_page`, sees the
/// database as it was at its first statement, even when a write commits part-way through.
#[tokio::test]
async fn a_read_of_several_statements_sees_one_snapshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let storage =
        SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key()).expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(&storage, &t, &[issue("1", "ARCH-1", "ARCH", "First", None)]).await;

    let (counted, has_counted) = std::sync::mpsc::channel();
    let (written, has_written) = std::sync::mpsc::channel::<()>();
    let read = in_background(&storage, move |s| async move {
        s.read(move |conn| {
            let before = count_issues(conn)?;
            let _ = counted.send(());
            has_written
                .recv_timeout(HANG_GUARD)
                .map_err(|_| JiraError::Storage("the write never committed".to_owned()))?;
            Ok((before, count_issues(conn)?))
        })
        .await
    });
    has_counted
        .recv_timeout(HANG_GUARD)
        .expect("the read runs its first statement");
    upsert(
        &storage,
        &t,
        &[issue("2", "ARCH-2", "ARCH", "Second", None)],
    )
    .await;
    let _ = written.send(());
    let (before, after) = read
        .recv_timeout(HANG_GUARD)
        .expect("the read ends")
        .expect("read");
    assert_eq!((before, after), (1, 1), "the read kept its first snapshot");

    let next = storage.read(count_issues).await.expect("next read");
    assert_eq!(next, 2, "the next read sees the committed write");
}

/// Waits, without polling, until the read pool's state satisfies `ready`. Returns `false` if
/// it never does.
fn wait_for_pool(storage: &SqliteStorage, ready: impl Fn(&ReadPoolState) -> bool) -> bool {
    let state = storage.inner.readers.lock();
    let (_state, waited) = storage
        .inner
        .readers
        .changed
        .wait_timeout_while(state, HANG_GUARD, |s| !ready(s))
        .unwrap_or_else(PoisonError::into_inner);
    !waited.timed_out()
}

/// A file storage holding one issue with a description, and its tenant.
async fn purgeable_file_storage(dir: &tempfile::TempDir) -> (SqliteStorage, TenantKey) {
    let storage =
        SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key()).expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", "Purged", Some("secret body"))],
    )
    .await;
    (storage, t)
}

/// The scrub after a purge checkpoints the WAL, which a read holding a snapshot from before
/// the purge would make fail as busy. A purge that starts during a read waits for it, then
/// scrubs.
#[tokio::test]
async fn a_purge_during_a_running_read_waits_for_it_then_scrubs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t) = purgeable_file_storage(&dir).await;
    let held = hold_read(&storage);

    let purged_tenant = t.clone();
    let purge = in_background(&storage, move |s| async move {
        s.purge_tenant(purged_tenant, true).await
    });
    assert!(
        wait_for_pool(&storage, |s| s.draining),
        "the purge waits for the running read before it scrubs"
    );
    assert!(
        purge.try_recv().is_err(),
        "the purge has not finished while the read runs"
    );

    held.finish();
    purge
        .recv_timeout(HANG_GUARD)
        .expect("the purge finishes once the read has")
        .expect("the purge scrubs without a busy error once the read has finished");
    assert_eq!(doc_count(&storage, &t).await, 0);
    assert!(
        !storage.inner.readers.lock().draining,
        "reads may run again"
    );
}

/// While a scrub drains the pool, a read that starts waits until the scrub has ended. It
/// already holds a permit, so it waits for a connection on its blocking thread.
#[tokio::test]
async fn no_read_starts_while_a_scrub_drains_the_pool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t) = purgeable_file_storage(&dir).await;
    let held = hold_read(&storage);
    let purged_tenant = t.clone();
    let purge = in_background(&storage, move |s| async move {
        s.purge_tenant(purged_tenant, true).await
    });
    assert!(
        wait_for_pool(&storage, |s| s.draining),
        "the purge waits for the running read"
    );

    // Three readers are idle, but the new read must not take one.
    let new_read = in_background(&storage, |s| async move {
        let pool = s.clone();
        s.read(move |conn| {
            let draining = pool.inner.readers.lock().draining;
            Ok((draining, count_sites(conn)?))
        })
        .await
    });
    assert!(
        wait_for_pool(&storage, |s| s.waiting == 1),
        "a read that starts while the pool drains waits"
    );

    held.finish();
    purge
        .recv_timeout(HANG_GUARD)
        .expect("the purge finishes")
        .expect("the purge scrubs");
    let (draining, sites) = new_read
        .recv_timeout(HANG_GUARD)
        .expect("the waiting read runs after the scrub")
        .expect("the waiting read");
    assert!(!draining, "the waiting read ran only after the scrub ended");
    assert_eq!(sites, 0, "and saw the purge");
}

/// A scrub that fails still lets reads run again.
#[tokio::test]
async fn reads_still_run_after_a_scrub_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t) = purgeable_file_storage(&dir).await;
    // A connection outside the pool holds a snapshot from before the purge, so the scrub's
    // WAL checkpoint fails at once rather than after the busy timeout.
    let outside = storage.inner.location.open_connection().expect("outside");
    outside.execute_batch("BEGIN").expect("begin");
    let _: i64 = outside
        .query_row("SELECT COUNT(*) FROM issues", [], |r| r.get(0))
        .expect("take a snapshot");
    on_writer(&storage, |conn| {
        conn.pragma_update(None, "busy_timeout", 0_i64)
            .expect("do not wait for the outside reader");
    })
    .await;

    match storage.purge_tenant(t.clone(), true).await {
        Err(JiraError::Storage(message)) => assert!(message.contains("busy"), "{message}"),
        other => panic!("expected the scrub to fail as busy, got {other:?}"),
    }

    let sites = tokio::time::timeout(HANG_GUARD, storage.list_account_sites())
        .await
        .expect("a read runs after the failed scrub")
        .expect("list sites");
    assert!(sites.is_empty(), "the purge itself was committed");
    assert!(!storage.inner.readers.lock().draining);
}

#[tokio::test]
async fn pooled_readers_get_the_connection_settings_and_are_query_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key())
        .expect("open file");
    let memory = SqliteStorage::open_in_memory().expect("open memory");
    for (storage, is_file) in [(&file, true), (&memory, false)] {
        storage
            .read(move |conn| {
                assert_connection_settings(conn, is_file);
                assert_eq!(connection_pragma(conn, "query_only"), "1", "query_only");
                Ok(())
            })
            .await
            .expect("read");
    }
}

// -----------------------------------------------------------------------------
// Async reads (ADR-011)
// -----------------------------------------------------------------------------

/// A point that work waits at until the test opens it, counting the arrivals.
struct Gate {
    state: Mutex<GateState>,
    /// Signalled when work arrives or the gate opens.
    changed: Condvar,
    /// How many have arrived, for async waits.
    arrivals: tokio::sync::watch::Sender<usize>,
    /// Set if work stopped waiting because the test never opened the gate.
    gave_up: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct GateState {
    open: bool,
    arrived: usize,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            changed: Condvar::new(),
            arrivals: tokio::sync::watch::Sender::new(0),
            gave_up: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Arrives at the gate and waits until it opens, or gives up after the hang guard.
    fn pass(&self) {
        let mut state = self.state.lock().expect("gate");
        state.arrived += 1;
        self.arrivals.send_replace(state.arrived);
        self.changed.notify_all();
        let (_state, waited) = self
            .changed
            .wait_timeout_while(state, HANG_GUARD, |s| !s.open)
            .expect("gate");
        if waited.timed_out() {
            self.gave_up
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn open(&self) {
        self.state.lock().expect("gate").open = true;
        self.changed.notify_all();
    }

    /// Waits on this thread until `count` have arrived.
    fn wait_for_arrivals(&self, count: usize) {
        let state = self.state.lock().expect("gate");
        let (_state, waited) = self
            .changed
            .wait_timeout_while(state, HANG_GUARD, |s| s.arrived < count)
            .expect("gate");
        assert!(!waited.timed_out(), "{count} arrive at the gate");
    }

    /// Waits, without holding the thread, until `count` have arrived.
    async fn arrivals(&self, count: usize) {
        let mut arrivals = self.arrivals.subscribe();
        tokio::time::timeout(HANG_GUARD, arrivals.wait_for(|n| *n >= count))
            .await
            .expect("work arrives at the gate")
            .expect("gate");
    }

    fn gave_up(&self) -> bool {
        self.gave_up.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A query that stops at the gate on its first row and has work left once the gate opens,
/// so an interrupt sent while it waits stops it. SQLite does not check for an interrupt
/// inside a function, only between steps of the query.
const HELD_QUERY: &str =
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10000)
     SELECT SUM(rj_test_hold(i)) FROM n";

/// Gives every pooled reader, which must all be idle, the `rj_test_hold` function that
/// [`HELD_QUERY`] stops at.
fn install_hold(storage: &SqliteStorage, gate: &Arc<Gate>) {
    let state = storage.inner.readers.lock();
    assert_eq!(state.idle.len(), READERS, "every reader is idle");
    for conn in &state.idle {
        let gate = Arc::clone(gate);
        conn.create_scalar_function("rj_test_hold", 1, FunctionFlags::SQLITE_UTF8, move |ctx| {
            let row: i64 = ctx.get(0)?;
            if row == 1 {
                gate.pass();
            }
            Ok(row)
        })
        .expect("install rj_test_hold");
    }
}

fn held_query(conn: &Connection) -> Result<i64, JiraError> {
    conn.query_row(HELD_QUERY, [], |r| r.get(0))
        .map_err(|e| JiraError::Storage(e.to_string()))
}

fn count_sites(conn: &Connection) -> Result<i64, JiraError> {
    conn.query_row("SELECT COUNT(*) FROM accounts_sites", [], |r| r.get(0))
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Polls `future` once.
async fn poll_once<F: std::future::Future + Unpin>(future: &mut F) -> std::task::Poll<F::Output> {
    std::future::poll_fn(|cx| std::task::Poll::Ready(std::pin::Pin::new(&mut *future).poll(cx)))
        .await
}

/// A runtime on one thread, so a task that held that thread would stop every other.
fn current_thread_runtime(blocking_threads: usize) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(blocking_threads)
        .enable_all()
        .build()
        .expect("runtime")
}

#[test]
fn an_async_read_waits_for_a_free_reader_without_holding_a_thread() {
    // One blocking thread more than there are readers.
    current_thread_runtime(READERS + 1).block_on(async {
        let storage = SqliteStorage::open_in_memory().expect("open");
        tenant(&storage, "acc", "site").await;
        let gate = Gate::new();
        install_hold(&storage, &gate);
        let held: Vec<_> = (0..READERS)
            .map(|_| {
                let storage = storage.clone();
                tokio::spawn(async move { storage.read(held_query).await })
            })
            .collect();
        gate.arrivals(READERS).await;

        let mut fifth = Box::pin(storage.read(count_sites));
        assert!(
            poll_once(&mut fifth).await.is_pending(),
            "the fifth read waits while four are running"
        );
        let other_blocking = tokio::time::timeout(HANG_GUARD, tokio::task::spawn_blocking(|| 7))
            .await
            .expect("the waiting read leaves a blocking thread free");
        assert_eq!(other_blocking.expect("blocking task"), 7);
        assert_eq!(
            storage.inner.readers.lock().waiting,
            0,
            "the waiting read has no thread parked waiting for a reader"
        );
        assert_eq!(storage.inner.readers.permits.available_permits(), 0);
        let other_task = tokio::time::timeout(HANG_GUARD, tokio::spawn(async { 8 }))
            .await
            .expect("the runtime runs other tasks while four reads are held");
        assert_eq!(other_task.expect("task"), 8);

        gate.open();
        for read in held {
            read.await.expect("held read task").expect("held read");
        }
        let sites = tokio::time::timeout(HANG_GUARD, fifth)
            .await
            .expect("the fifth read runs once a reader is free")
            .expect("fifth read");
        assert_eq!(sites, 1);
        assert!(!gate.gave_up());
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_running_async_read_interrupts_it_and_the_next_read_on_its_connection_runs() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    tenant(&storage, "acc", "site").await;
    let gate = Gate::new();
    install_hold(&storage, &gate);
    // Three readers are busy, so the dropped read and the next one share the fourth.
    let others: Vec<HeldRead> = (0..READERS - 1).map(|_| hold_read(&storage)).collect();

    let (outcome, mut outcomes) = tokio::sync::mpsc::unbounded_channel();
    let running = tokio::spawn({
        let storage = storage.clone();
        async move {
            storage
                .read(move |conn| {
                    let held = conn.query_row(HELD_QUERY, [], |r| r.get::<_, i64>(0));
                    let _ =
                        outcome.send(held.as_ref().map(|_| ()).map_err(|e| e.sqlite_error_code()));
                    held.map_err(|e| JiraError::Storage(e.to_string()))
                })
                .await
        }
    });
    gate.arrivals(1).await;
    running.abort();
    assert!(running.await.is_err_and(|e| e.is_cancelled()));
    assert_eq!(
        storage.inner.readers.permits.available_permits(),
        0,
        "the dropped read keeps its permit until its statement has stopped, as the held \
         reads keep theirs"
    );
    gate.open();

    let held = tokio::time::timeout(HANG_GUARD, outcomes.recv())
        .await
        .expect("the dropped read's statement ends")
        .expect("outcome");
    assert_eq!(
        held,
        Err(Some(rusqlite::ErrorCode::OperationInterrupted)),
        "dropping the read interrupted its running statement"
    );
    assert!(
        wait_for_pool(&storage, |s| s.idle.len() == 1),
        "the dropped read's connection goes back to the pool"
    );
    let sites = tokio::time::timeout(HANG_GUARD, storage.read(count_sites))
        .await
        .expect("the next read runs")
        .expect("the next read on that connection is not interrupted");
    assert_eq!(sites, 1);
    for other in others {
        other.finish();
    }
}

#[tokio::test]
async fn an_interrupted_read_reports_cancelled_and_returns_its_connection() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    tenant(&storage, "acc", "site").await;
    let gate = Gate::new();
    install_hold(&storage, &gate);
    let slot = Arc::new(Mutex::new(ReadCancel::default()));
    let interrupt = InterruptOnDrop(Arc::clone(&slot));

    let read = in_background(&storage, move |s| async move {
        s.inner.readers.run_cancellable(&slot, held_query)
    });
    gate.wait_for_arrivals(1);
    drop(interrupt);
    gate.open();

    let result = read.recv_timeout(HANG_GUARD).expect("the read ends");
    assert!(
        matches!(result, Err(JiraError::Cancelled)),
        "expected Cancelled, got {result:?}"
    );
    assert_eq!(idle_readers(&storage), READERS);
    assert_eq!(
        storage.read(count_sites).await.expect("next read"),
        1,
        "the connection is usable again"
    );
}

#[test]
fn a_read_whose_caller_went_before_it_started_runs_no_statement() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let slot = Arc::new(Mutex::new(ReadCancel::default()));
    drop(InterruptOnDrop(Arc::clone(&slot)));

    let ran = std::sync::atomic::AtomicBool::new(false);
    let result = storage.inner.readers.run_cancellable(&slot, |_conn| {
        ran.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    });
    assert!(matches!(result, Err(JiraError::Cancelled)), "{result:?}");
    assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(idle_readers(&storage), READERS);
}

/// A read whose job has finished, but whose future is dropped before it sees the result,
/// must not interrupt the next read on its connection.
#[test]
fn a_read_dropped_after_it_finished_does_not_interrupt_the_next_read_on_its_connection() {
    current_thread_runtime(READERS + 1).block_on(async {
        let storage = SqliteStorage::open_in_memory().expect("open");
        tenant(&storage, "acc", "site").await;
        let gate = Gate::new();
        install_hold(&storage, &gate);
        // Three readers are busy, so both reads below use the fourth.
        let others: Vec<HeldRead> = (0..READERS - 1).map(|_| hold_read(&storage)).collect();

        // The first read waits until its future has been polled, and the future is not polled
        // again before it is dropped, so it never sees that its read has finished.
        let (started, has_started) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let mut finished = Box::pin(storage.read(move |conn| {
            let _ = started.send(());
            let _ = released.recv();
            count_sites(conn)
        }));
        assert!(poll_once(&mut finished).await.is_pending());
        has_started
            .recv_timeout(HANG_GUARD)
            .expect("the first read runs");
        release.send(()).expect("the first read is waiting");
        assert!(
            wait_for_pool(&storage, |s| s.idle.len() == 1),
            "the first read's connection goes back to the pool"
        );
        let next = in_background(&storage, |s| async move { s.read(held_query).await });
        gate.wait_for_arrivals(1);
        drop(finished);
        gate.open();

        let next = next
            .recv_timeout(HANG_GUARD)
            .expect("the next read ends")
            .expect("the next read is not interrupted");
        assert!(next > 0);
        for other in others {
            other.finish();
        }
    });
}

// -----------------------------------------------------------------------------
// Async writes (ADR-011)
// -----------------------------------------------------------------------------

/// A file storage with a `write_log` table that test writes append to. The table is made
/// over a connection of the test's own, so no runtime is needed.
fn file_storage_with_write_log(dir: &tempfile::TempDir) -> SqliteStorage {
    let storage =
        SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key()).expect("open");
    storage
        .inner
        .location
        .open_connection()
        .expect("connection")
        .execute_batch("CREATE TABLE write_log (n INTEGER NOT NULL, part TEXT NOT NULL)")
        .expect("create write_log");
    storage
}

fn log_write(tx: &Transaction<'_>, n: i64, part: &str) -> Result<(), JiraError> {
    tx.execute(
        "INSERT INTO write_log (n, part) VALUES (?1, ?2)",
        params![n, part],
    )
    .map(|_| ())
    .map_err(|e| JiraError::Storage(e.to_string()))
}

/// The committed `write_log`, read over a connection of the test's own.
fn write_log(storage: &SqliteStorage) -> Vec<(i64, String)> {
    let conn = storage
        .inner
        .location
        .open_connection()
        .expect("connection");
    let mut stmt = conn
        .prepare("SELECT n, part FROM write_log ORDER BY rowid")
        .expect("prepare");
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("read write_log")
}

/// A write that waits at `gate`, then logs `n`.
fn gated_write(
    storage: &SqliteStorage,
    gate: &Arc<Gate>,
    n: i64,
) -> std::pin::Pin<Box<dyn Future<Output = Result<(), JiraError>>>> {
    let gate = Arc::clone(gate);
    let storage = storage.clone();
    Box::pin(async move {
        storage
            .write(move |tx| {
                gate.pass();
                log_write(tx, n, "only")
            })
            .await
    })
}

#[test]
fn writes_queued_together_run_in_order_each_in_one_transaction_without_busy_errors() {
    current_thread_runtime(READERS + 1).block_on(async {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = file_storage_with_write_log(&dir);
        // Any lock contention between writes would fail at once rather than wait.
        on_writer(&storage, |conn| {
            conn.pragma_update(None, "busy_timeout", 0_i64)
                .expect("no busy timeout");
        })
        .await;
        let gate = Gate::new();

        let mut first = gated_write(&storage, &gate, 0);
        assert!(
            poll_once(&mut first).await.is_pending(),
            "a write waits for the writer without holding the runtime's thread"
        );
        gate.arrivals(1).await;

        // Queued one after another while the first holds the writer. Write 7 fails half-way.
        let mut queued = Vec::new();
        for n in 1..=20_i64 {
            let mut write = Box::pin(storage.write(move |tx| {
                log_write(tx, n, "first half")?;
                if n == 7 {
                    return Err(JiraError::Storage("write 7 fails".to_owned()));
                }
                log_write(tx, n, "second half")?;
                Ok(n)
            }));
            assert!(poll_once(&mut write).await.is_pending(), "write {n} queues");
            queued.push(write);
        }
        let other_task = tokio::time::timeout(HANG_GUARD, tokio::spawn(async { 8 }))
            .await
            .expect("the runtime runs other tasks while a write is held");
        assert_eq!(other_task.expect("task"), 8);

        gate.open();
        first.await.expect("first write");
        for (n, write) in (1..=20_i64).zip(queued) {
            let result = write.await;
            if n == 7 {
                assert!(
                    matches!(&result, Err(JiraError::Storage(m)) if m == "write 7 fails"),
                    "{result:?}"
                );
            } else {
                assert_eq!(result.expect("queued write"), n);
            }
        }

        let mut expected = vec![(0, "only".to_owned())];
        for n in (1..=20).filter(|n| *n != 7) {
            expected.push((n, "first half".to_owned()));
            expected.push((n, "second half".to_owned()));
        }
        assert_eq!(
            write_log(&storage),
            expected,
            "the writes ran in the order queued, and the failed one left nothing"
        );
        assert!(!gate.gave_up());
    });
}

#[test]
fn a_write_queued_after_a_sign_out_purge_is_refused() {
    current_thread_runtime(READERS + 1).block_on(async {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = file_storage_with_write_log(&dir);
        let t = tenant(&storage, "acc", "site").await;
        let gate = Gate::new();

        let mut first = gated_write(&storage, &gate, 0);
        assert!(poll_once(&mut first).await.is_pending());
        gate.arrivals(1).await;
        let purged = t.clone();
        let mut purge = Box::pin(storage.write(move |tx| {
            tx.execute(
                "DELETE FROM accounts_sites WHERE account_id = ?1 AND site_id = ?2",
                params![purged.account_id.as_str(), purged.site_id.as_str()],
            )
            .map_err(|e| JiraError::Storage(e.to_string()))
        }));
        assert!(poll_once(&mut purge).await.is_pending(), "the purge queues");
        let late = t.clone();
        let mut late_write = Box::pin(storage.write(move |tx| {
            upsert_issue_tx(
                tx,
                &late,
                FULL,
                &issue("1", "ARCH-1", "ARCH", "Late", Some("late body")),
            )
        }));
        assert!(
            poll_once(&mut late_write).await.is_pending(),
            "the late write queues after the purge"
        );

        gate.open();
        first.await.expect("first write");
        assert_eq!(purge.await.expect("purge"), 1);
        match late_write.await {
            Err(JiraError::Storage(message)) => {
                assert!(message.contains("FOREIGN KEY"), "{message}")
            }
            other => panic!("the late write must be refused, got {other:?}"),
        }
        assert_eq!(
            count(
                &storage,
                "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2",
                &t
            )
            .await,
            0
        );
        assert!(!gate.gave_up());
    });
}

#[test]
fn dropping_the_last_handle_finishes_queued_writes_and_the_file_reopens_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let mut wal = path.clone().into_os_string();
    wal.push("-wal");
    let storage = file_storage_with_write_log(&dir);
    let gate = Gate::new();

    current_thread_runtime(READERS + 1).block_on(async {
        let mut held = gated_write(&storage, &gate, 1);
        assert!(poll_once(&mut held).await.is_pending());
        gate.arrivals(1).await;
        let mut queued = Box::pin(storage.write(|tx| log_write(tx, 2, "only")));
        assert!(poll_once(&mut queued).await.is_pending());
        // The callers go away. Their writes were sent, so they still run.
        drop(held);
        drop(queued);
    });

    let dropping = std::thread::spawn(move || drop(storage));
    gate.open();
    dropping.join().expect("drop the storage");

    assert!(
        !Path::new(&wal).exists(),
        "every connection was closed before the drop returned"
    );
    let reopened = SqliteStorage::open_file(&path, &test_database_key())
        .expect("the same file reopens at once");
    assert_eq!(
        write_log(&reopened),
        vec![(1, "only".to_owned()), (2, "only".to_owned())],
        "the queued writes ran before the drop returned"
    );
    assert!(!gate.gave_up());
}

/// A write that may scrub is like any other queued write: dropping the last handle waits for
/// it, even when its caller has gone, so the file reopens as soon as the drop returns.
#[test]
fn dropping_the_last_handle_waits_for_a_queued_scrub_and_the_file_reopens_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let storage = file_storage_with_write_log(&dir);
    let gate = Gate::new();

    current_thread_runtime(READERS + 1).block_on(async {
        let job_gate = Arc::clone(&gate);
        let mut scrubbing = Box::pin(storage.write_and_scrub("a test write", move |tx| {
            job_gate.pass();
            log_write(tx, 1, "only")?;
            Ok(((), true))
        }));
        assert!(poll_once(&mut scrubbing).await.is_pending());
        gate.arrivals(1).await;
        // The caller goes away. Its write was sent, so it still runs.
    });

    let (dropped, has_dropped) = std::sync::mpsc::channel();
    let dropping = std::thread::spawn(move || {
        drop(storage);
        let _ = dropped.send(());
    });
    // The write is held at the gate, so a drop that waits for it cannot end in this time.
    assert!(
        has_dropped
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_err(),
        "the drop returned while the write was still running"
    );
    gate.open();
    dropping.join().expect("drop the storage");

    let reopened = SqliteStorage::open_file(&path, &test_database_key())
        .expect("the same file reopens at once");
    assert_eq!(write_log(&reopened), vec![(1, "only".to_owned())]);
    assert!(!gate.gave_up());
}

#[test]
fn writes_fail_once_the_writer_has_stopped() {
    current_thread_runtime(READERS + 1).block_on(async {
        let storage = SqliteStorage::open_in_memory().expect("open");
        let crashed = storage
            .write(|_tx| -> Result<(), JiraError> { panic!("a write job crashed") })
            .await;
        assert!(matches!(crashed, Err(JiraError::Storage(_))), "{crashed:?}");

        // Spawned, as the UI spawns storage calls, so its future must be `Send`.
        let next = tokio::spawn({
            let storage = storage.clone();
            async move { storage.write(|_tx| Ok(())).await }
        });
        let next = tokio::time::timeout(HANG_GUARD, next)
            .await
            .expect("a later write is answered")
            .expect("write task");
        assert!(matches!(next, Err(JiraError::Storage(_))), "{next:?}");
    });
}

#[test]
fn dropping_the_writer_waits_for_its_thread_to_stop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("writer.db");
    let mut wal = path.clone().into_os_string();
    wal.push("-wal");
    let conn = Connection::open(&path).expect("connection");
    conn.pragma_update(None, "journal_mode", "WAL")
        .expect("enable WAL");
    conn.execute_batch("CREATE TABLE t (n INTEGER)")
        .expect("write");
    assert!(Path::new(&wal).exists(), "an open connection keeps its WAL");

    let writer = Writer::start(conn).expect("start the writer");
    drop(writer);
    // The last connection to a database removes its WAL as it closes.
    assert!(
        !Path::new(&wal).exists(),
        "the thread had stopped and closed the connection when the drop returned"
    );
}

/// A dropped read that is still stopping holds the storage open, instance lock included,
/// until it ends; it is never cut short.
#[test]
fn a_dropped_read_still_stopping_keeps_the_storage_open_until_it_ends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open");
    let runtime = current_thread_runtime(READERS + 1);
    runtime.block_on(tenant(&storage, "acc", "site"));
    let gate = Gate::new();
    install_hold(&storage, &gate);
    runtime.block_on(async {
        let running = tokio::spawn({
            let storage = storage.clone();
            async move { storage.read(held_query).await }
        });
        gate.arrivals(1).await;
        running.abort();
        assert!(running.await.is_err_and(|e| e.is_cancelled()));
    });

    drop(storage);
    assert!(
        matches!(
            SqliteStorage::open_file(&path, &test_database_key()),
            Err(JiraError::AlreadyRunning { .. })
        ),
        "the read that is still stopping holds the storage open"
    );
    gate.open();
    // Dropping the runtime waits for its blocking jobs, the stopping read among them.
    drop(runtime);
    SqliteStorage::open_file(&path, &test_database_key())
        .expect("the file reopens once the read has ended");
    assert!(!gate.gave_up());
}

/// The scrub after a purge waits for a read whose statement is still running too, then
/// scrubs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_purge_during_a_running_async_read_waits_for_it_then_scrubs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (storage, t) = purgeable_file_storage(&dir).await;
    let gate = Gate::new();
    install_hold(&storage, &gate);
    let read = tokio::spawn({
        let storage = storage.clone();
        async move { storage.read(held_query).await }
    });
    gate.arrivals(1).await;

    let purged = t.clone();
    let purge = in_background(&storage, move |s| async move {
        s.purge_tenant(purged, true).await
    });
    assert!(
        wait_for_pool(&storage, |s| s.draining),
        "the purge waits for the running async read before it scrubs"
    );
    gate.open();
    read.await.expect("read task").expect("the read finishes");
    purge
        .recv_timeout(HANG_GUARD)
        .expect("the purge finishes once the read has")
        .expect("the purge scrubs without a busy error");
    assert_eq!(doc_count(&storage, &t).await, 0);
    assert!(!gate.gave_up());
}

/// A write job that owns the last handle drops it on the writer thread, which cannot join
/// itself. The thread finishes the job and stops instead.
#[test]
fn a_write_that_drops_the_last_handle_finishes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let storage = file_storage_with_write_log(&dir);
    let last = storage.clone();
    let gate = Gate::new();
    let (dropped, has_dropped) = std::sync::mpsc::channel();

    current_thread_runtime(READERS + 1).block_on(async {
        let job_gate = Arc::clone(&gate);
        let mut write = Box::pin(storage.write(move |tx| {
            job_gate.pass();
            log_write(tx, 1, "only")?;
            drop(last);
            let _ = dropped.send(());
            Ok(())
        }));
        assert!(poll_once(&mut write).await.is_pending());
        gate.arrivals(1).await;
    });
    drop(storage);
    gate.open();

    has_dropped
        .recv_timeout(HANG_GUARD)
        .expect("the job dropped the last handle and went on");
    // The open waits for the old writer's transaction to commit before it migrates.
    let reopened = SqliteStorage::open_file(&path, &test_database_key()).expect("reopen");
    assert_eq!(write_log(&reopened), vec![(1, "only".to_owned())]);
}

#[tokio::test]
async fn notification_reads_do_not_wait_for_the_writer() {
    // A file database, since a memory database's readers wait for an open write transaction.
    let dir = tempfile::tempdir().expect("tempdir");
    let storage =
        SqliteStorage::open_file(dir.path().join("cache.db"), &test_database_key()).expect("open");
    let key = tenant(&storage, "acc", "site").await;
    let gate = Gate::new();
    let job_gate = Arc::clone(&gate);
    let mut writer = Box::pin(storage.write(move |_tx| {
        job_gate.pass();
        Ok(())
    }));
    assert!(poll_once(&mut writer).await.is_pending());
    gate.arrivals(1).await;

    let (notifications, checkpoint) = tokio::time::timeout(HANG_GUARD, async {
        (
            storage.notifications(key.clone()).await,
            storage.notification_checkpoint(key).await,
        )
    })
    .await
    .expect("notification reads finish while the writer is held");
    gate.open();
    writer.await.expect("the held write");

    assert!(notifications.expect("notifications").is_empty());
    assert!(checkpoint.expect("checkpoint").is_none());
    assert!(!gate.gave_up());
}

#[tokio::test]
async fn cached_children_are_the_other_projects_issues_under_the_given_parents() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let mine = tenant(&storage, "acc", "site").await;
    let theirs = tenant(&storage, "other", "site").await;
    let child = |id: &str, key: &str, project: &str, parent: &str| {
        let mut issue = issue(id, key, project, &format!("{key} summary"), None);
        issue.parent_key = Some(IssueKey::new(parent));
        issue
    };
    upsert(
        &storage,
        &mine,
        &[
            issue("1", "ARCH-1", "ARCH", "Epic", None),
            child("2", "PLAT-7", "PLAT", "ARCH-1"),
            child("3", "OPS-2", "OPS", "arch-2"),
            // In the project itself, and under a parent not asked for.
            child("4", "ARCH-3", "ARCH", "ARCH-1"),
            child("5", "PLAT-8", "PLAT", "ARCH-9"),
        ],
    )
    .await;
    upsert(
        &storage,
        &theirs,
        &[child("6", "PLAT-70", "PLAT", "ARCH-1")],
    )
    .await;
    let parents = vec![IssueKey::new("ARCH-1"), IssueKey::new("ARCH-2")];
    let arch = ProjectKey::new("ARCH");
    let keys = |issues: Vec<Issue>| issues.into_iter().map(|i| i.key).collect::<Vec<_>>();

    let found = storage
        .cached_children(mine.clone(), parents.clone(), arch.clone(), 10)
        .await
        .expect("read");
    assert_eq!(
        keys(found),
        vec![IssueKey::new("OPS-2"), IssueKey::new("PLAT-7")]
    );

    let first = storage
        .cached_children(mine.clone(), parents, arch.clone(), 1)
        .await
        .expect("read");
    assert_eq!(keys(first), vec![IssueKey::new("OPS-2")], "at most `limit`");
    let none = storage
        .cached_children(mine, Vec::new(), arch, 10)
        .await
        .expect("read");
    assert!(none.is_empty());
}

#[tokio::test]
async fn an_issue_favourite_is_set_to_a_state_rather_than_toggled() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc-a", "site-1").await;
    let other = tenant(&storage, "acc-a", "site-2").await;
    let key = IssueKey::new("ARCH-9");
    let favourites = |t: &TenantKey| storage.list_favourite_issues(t.clone());

    for _ in 0..2 {
        storage
            .set_favourite_issue(t.clone(), key.clone(), true)
            .await
            .expect("favourite");
    }
    assert_eq!(
        favourites(&t).await.expect("list"),
        std::slice::from_ref(&key)
    );
    assert!(favourites(&other).await.expect("list").is_empty());

    // Marking it again keeps when it was first marked, so its place in the list.
    let later = IssueKey::new("ARCH-10");
    storage
        .set_favourite_issue(t.clone(), later.clone(), true)
        .await
        .expect("favourite another");
    storage
        .set_favourite_issue(t.clone(), key.clone(), true)
        .await
        .expect("favourite again");
    assert_eq!(
        favourites(&t).await.expect("list"),
        [later.clone(), key.clone()]
    );
    storage
        .set_favourite_issue(t.clone(), later, false)
        .await
        .expect("unfavourite another");

    for _ in 0..2 {
        storage
            .set_favourite_issue(t.clone(), key.clone(), false)
            .await
            .expect("unfavourite");
    }
    assert!(favourites(&t).await.expect("list").is_empty());
}

#[test]
fn the_bundled_sqlite_is_not_open_to_cve_2026_119375() {
    // RUSTSEC-2026-0459: SQLite before 3.54.0 can return uninitialised memory when a database
    // and its WAL have different page sizes.
    let version = rusqlite::version_number();
    assert!(version >= 3_054_000, "SQLite {}", rusqlite::version());
}

// -----------------------------------------------------------------------------
// What the user has seen of each list (#33)
// -----------------------------------------------------------------------------

/// What `t` has seen of `list`, asking about the issues `ids`.
async fn seen_of(storage: &SqliteStorage, t: &TenantKey, list: &str, ids: &[&str]) -> ListSeen {
    storage
        .list_seen(
            t.clone(),
            list.to_owned(),
            ids.iter().map(|id| IssueId::new(*id)).collect(),
        )
        .await
        .expect("list seen")
}

/// Those of `ids` that `t` has opened.
async fn opened(
    storage: &SqliteStorage,
    t: &TenantKey,
    list: &str,
    ids: &[&str],
) -> HashSet<IssueId> {
    let seen = seen_of(storage, t, list, ids).await;
    seen.opened.into_keys().collect()
}

#[tokio::test]
async fn a_list_keeps_when_it_was_first_viewed_until_it_is_marked_as_seen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let other = tenant(&storage, "acc", "other").await;
    let (first, later) = (ts("2026-03-01T00:00:00Z"), ts("2026-03-02T00:00:00Z"));
    assert_eq!(seen_of(&storage, &t, "my_work", &[]).await.since, None);

    for at in [first, later] {
        storage
            .start_list(t.clone(), FULL, "my_work".into(), at)
            .await
            .expect("view");
        assert_eq!(
            seen_of(&storage, &t, "my_work", &[]).await.since,
            Some(first),
            "viewing it again does not move it"
        );
    }
    assert_eq!(seen_of(&storage, &t, "project:ARCH", &[]).await.since, None);
    assert_eq!(seen_of(&storage, &other, "my_work", &[]).await.since, None);

    storage
        .mark_list_seen(t.clone(), FULL, "my_work".into(), later)
        .await
        .expect("mark as seen");
    drop(storage);
    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open again");
    assert_eq!(
        seen_of(&storage, &t, "my_work", &[]).await.since,
        Some(later)
    );
}

#[tokio::test]
async fn an_opened_issue_is_seen_in_every_list_of_its_site_while_it_is_cached() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let other = tenant(&storage, "acc", "other").await;
    let issues = [
        issue("1", "ARCH-1", "ARCH", "Kept", None),
        issue("2", "ARCH-2", "ARCH", "Deleted", None),
        issue("3", "ARCH-3", "ARCH", "Not opened", None),
    ];
    upsert(&storage, &t, &issues).await;
    upsert(&storage, &other, &issues).await;
    let at = ts("2026-03-01T00:00:00Z");
    // Issue 4 is not cached, so it has nothing to keep the time with. Issue 2 is opened twice.
    for id in ["1", "2", "4", "2"] {
        storage
            .mark_issue_seen(t.clone(), FULL, IssueId::new(id), at)
            .await
            .expect("open");
    }
    let ids = |ids: &[&str]| {
        ids.iter()
            .map(|id| IssueId::new(*id))
            .collect::<HashSet<_>>()
    };
    let all = ["1", "2", "3", "4"];
    for list in ["my_work", "project:ARCH"] {
        assert_eq!(
            opened(&storage, &t, list, &all).await,
            ids(&["1", "2"]),
            "{list}"
        );
    }
    assert_eq!(
        opened(&storage, &t, "my_work", &["2", "3"]).await,
        ids(&["2"]),
        "only the issues asked about"
    );
    assert!(
        seen_of(&storage, &other, "my_work", &all)
            .await
            .opened
            .is_empty()
    );

    // Reading the issue again keeps it seen; losing it from the cache does not.
    upsert(&storage, &t, &issues).await;
    storage
        .reconcile_project_membership(t.clone(), ProjectKey::new("ARCH"), ids(&["1", "3"]))
        .await
        .expect("reconcile");
    assert_eq!(opened(&storage, &t, "my_work", &all).await, ids(&["1"]));
}

#[tokio::test]
async fn nothing_seen_is_stored_under_disabled() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(&storage, &t, &[issue("1", "ARCH-1", "ARCH", "Kept", None)]).await;
    let (disabled, at) = (CachePolicy::Disabled, ts("2026-03-01T00:00:00Z"));
    storage
        .mark_issue_seen(t.clone(), disabled, IssueId::new("1"), at)
        .await
        .expect("open");
    storage
        .start_list(t.clone(), disabled, "my_work".into(), at)
        .await
        .expect("view");
    storage
        .mark_list_seen(t.clone(), disabled, "project:ARCH".into(), at)
        .await
        .expect("mark");
    for list in ["my_work", "project:ARCH"] {
        assert_eq!(
            seen_of(&storage, &t, list, &["1"]).await,
            ListSeen::default(),
            "{list}"
        );
    }
}

/// An opened issue as last looked at on the given days of March.
fn opened_issue(seen: u32, checked: Option<u32>, changed: Option<u32>) -> OpenedIssue {
    let day = |day: u32| ts(&format!("2026-03-{day:02}T00:00:00Z"));
    OpenedIssue {
        seen_through: day(seen),
        checked_through: checked.map(day),
        changed_at: changed.map(day),
    }
}

#[tokio::test]
async fn what_was_found_about_opened_issues_is_kept_and_only_moves_forward() {
    let storage = SqliteStorage::open_in_memory().expect("open");
    let t = tenant(&storage, "acc", "site").await;
    let other = tenant(&storage, "acc", "other").await;
    let issues = [
        issue("1", "ARCH-1", "ARCH", "Opened", None),
        issue("2", "ARCH-2", "ARCH", "Not opened", None),
    ];
    let open = async |t: &TenantKey, day: u32| {
        storage
            .mark_issue_seen(
                t.clone(),
                FULL,
                IssueId::new("1"),
                opened_issue(day, None, None).seen_through,
            )
            .await
            .expect("open");
    };
    for t in [&t, &other] {
        upsert(&storage, t, &issues).await;
        open(t, 3).await;
    }
    let record = async |policy, id: &str, found| {
        storage
            .record_issue_checks(
                t.clone(),
                policy,
                HashMap::from([(IssueId::new(id), found)]),
            )
            .await
            .expect("record");
    };
    let first = async |t: &TenantKey| {
        let seen = seen_of(&storage, t, "my_work", &["1", "2"]).await;
        assert_eq!(seen.opened.len(), 1, "an issue not opened gets no record");
        seen.opened[&IssueId::new("1")]
    };

    record(
        CachePolicy::Disabled,
        "1",
        opened_issue(3, Some(5), Some(4)),
    )
    .await;
    assert_eq!(first(&t).await, opened_issue(3, None, None));
    for id in ["1", "2"] {
        record(FULL, id, opened_issue(3, Some(5), Some(4))).await;
    }
    assert_eq!(first(&t).await, opened_issue(3, Some(5), Some(4)));
    assert_eq!(first(&other).await, opened_issue(3, None, None));

    // Opened again, then offline from an older copy; and a slower check answers late.
    open(&t, 6).await;
    open(&t, 2).await;
    record(FULL, "1", opened_issue(3, Some(4), None)).await;
    assert_eq!(first(&t).await, opened_issue(6, Some(5), Some(4)));
}

/// A cache from the version that only highlighted new issues keeps which were opened.
#[tokio::test]
async fn opening_a_version_4_database_keeps_the_issues_opened() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let t = {
        let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("open");
        let t = tenant(&storage, "acc", "site").await;
        upsert(&storage, &t, &[issue("1", "ARCH-1", "ARCH", "Kept", None)]).await;
        storage
            .mark_issue_seen(
                t.clone(),
                FULL,
                IssueId::new("1"),
                ts("2026-03-01T00:00:00Z"),
            )
            .await
            .expect("open");
        t
    };
    keyed_connection(&path)
        .execute_batch(
            "ALTER TABLE seen_issues DROP COLUMN checked_through;
             ALTER TABLE seen_issues DROP COLUMN changed_at;
             DELETE FROM schema_migrations WHERE version = 5;",
        )
        .expect("back to version 4");

    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("upgrade");
    assert_eq!(
        seen_of(&storage, &t, "my_work", &["1"]).await.opened,
        HashMap::from([(IssueId::new("1"), opened_issue(1, None, None))])
    );
}

// -----------------------------------------------------------------------------
// Encryption at rest (#35)
// -----------------------------------------------------------------------------

/// A summary no other test data contains, to look for in the raw bytes of the database files.
const DISTINCTIVE_SUMMARY: &str = "ZEBRA-QUASAR-7731";

/// An FTS5 search for [`DISTINCTIVE_SUMMARY`]. The index keeps `-` inside a token, so the whole
/// summary is one term.
const DISTINCTIVE_TERM: &str = "\"zebra-quasar-7731\"";

/// Whether `needle` appears, in any case, in the bytes of `path`. A missing file holds
/// nothing.
fn file_holds(path: &Path, needle: &str) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let needle = needle.to_ascii_lowercase();
    bytes
        .to_ascii_lowercase()
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

/// Opens an encrypted cache at `path` with [`test_database_key`] and caches an issue whose
/// summary is [`DISTINCTIVE_SUMMARY`], under a site whose policy caches full content.
async fn encrypted_cache_with_distinctive_summary(path: &Path) -> (SqliteStorage, TenantKey) {
    let storage = SqliteStorage::open_file(path, &test_database_key()).expect("open");
    let t = tenant(&storage, "acc", "site").await;
    upsert(
        &storage,
        &t,
        &[issue("1", "ARCH-1", "ARCH", DISTINCTIVE_SUMMARY, None)],
    )
    .await;
    (storage, t)
}

#[tokio::test]
async fn an_encrypted_cache_keeps_its_content_out_of_the_file_and_wal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let wal = dir.path().join("cache.db-wal");
    let (storage, t) = encrypted_cache_with_distinctive_summary(&path).await;

    // Read while the database is open: closing it would checkpoint and delete the WAL.
    assert!(
        std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0),
        "the upsert reached the WAL"
    );
    for file in [&path, &wal] {
        // FTS5 keeps its terms lower case, so look for one on its own as well.
        for needle in [DISTINCTIVE_SUMMARY, "quasar"] {
            assert!(
                !file_holds(file, needle),
                "{} holds {needle}",
                file.display()
            );
        }
    }
    assert_eq!(hit_keys(&storage, &t, DISTINCTIVE_TERM).await, ["ARCH-1"]);
    drop(storage);
}

#[tokio::test]
async fn an_encrypted_cache_cannot_be_opened_without_its_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let (storage, _) = encrypted_cache_with_distinctive_summary(&path).await;
    // Released first: the instance lock would refuse a second open as another running copy.
    drop(storage);

    let other_key = DatabaseKey::generate().expect("another key");
    match SqliteStorage::open_file(&path, &other_key) {
        Err(JiraError::CacheUnreadable) => {}
        Err(other) => panic!("expected CacheUnreadable, got {other:?}"),
        Ok(_) => panic!("a cache must not open with another key"),
    }

    let plain = Connection::open(&path).expect("a connection with no key");
    let err = plain
        .query_row("SELECT count(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .expect_err("the file is not a database without its key");
    assert_eq!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::NotADatabase)
    );
    drop(plain);

    // The failed opens left the cache as it was.
    let storage = SqliteStorage::open_file(&path, &test_database_key()).expect("its own key");
    let t = site("acc", "site").tenant_key();
    assert_eq!(hit_keys(&storage, &t, DISTINCTIVE_TERM).await, ["ARCH-1"]);
}

#[test]
fn an_open_that_fails_for_another_reason_is_not_unreadable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    std::fs::create_dir(&path).expect("a directory where the file should be");

    match SqliteStorage::open_file(&path, &test_database_key()) {
        Err(JiraError::Storage(message)) => assert!(
            !message.contains(test_database_key().to_hex().as_str()),
            "the error never shows the key: {message}"
        ),
        Err(other) => panic!("expected a storage error, got {other:?}"),
        Ok(_) => panic!("a directory is not a database"),
    }
}

#[tokio::test]
async fn a_plaintext_cache_is_unreadable_with_a_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cache.db");
    let plaintext = open_plaintext_file_for_tests(&path).expect("plaintext");
    tenant(&plaintext, "acc", "site").await;
    drop(plaintext);

    match SqliteStorage::open_file(&path, &test_database_key()) {
        Err(JiraError::CacheUnreadable) => {}
        Err(other) => panic!("expected CacheUnreadable, got {other:?}"),
        Ok(_) => panic!("a plaintext cache must not open as an encrypted one"),
    }
}

/// Only SQLite's "not a database" result, when the schema is read after the key is applied,
/// marks the cache unreadable: any other failure, such as a busy or damaged file, is a storage
/// error, so it can never lead to the cache being removed.
#[test]
fn only_not_a_database_marks_the_cache_unreadable() {
    let failure = |code| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
    assert!(matches!(
        keyed_schema_error(failure(rusqlite::ffi::SQLITE_NOTADB)),
        JiraError::CacheUnreadable
    ));
    for code in [
        rusqlite::ffi::SQLITE_BUSY,
        rusqlite::ffi::SQLITE_CORRUPT,
        rusqlite::ffi::SQLITE_IOERR,
        rusqlite::ffi::SQLITE_CANTOPEN,
    ] {
        let err = keyed_schema_error(failure(code));
        assert!(matches!(err, JiraError::Storage(_)), "{code}: {err:?}");
    }
}

/// The library is SQLCipher only if `PRAGMA cipher_version` answers. Plain SQLite gives no
/// row, and ignores `PRAGMA key`, so that is a storage error and never marks a cache
/// unreadable, which could lead to its removal.
#[test]
fn a_library_that_is_not_sqlcipher_is_a_storage_error() {
    assert!(require_sqlcipher(Some("4.20.0 community".to_owned())).is_ok());
    assert!(matches!(
        require_sqlcipher(None),
        Err(JiraError::Storage(_))
    ));
}

/// This build is SQLCipher: `PRAGMA cipher_version` answers with a version.
#[test]
fn this_build_is_sqlcipher() {
    let conn = Connection::open_in_memory().expect("a connection");
    let version = conn
        .query_row("PRAGMA cipher_version", [], |r| r.get::<_, String>(0))
        .optional()
        .expect("PRAGMA cipher_version");
    assert!(
        version.as_deref().is_some_and(|v| v.starts_with('4')),
        "{version:?}"
    );
    assert!(require_sqlcipher(version).is_ok());
}
