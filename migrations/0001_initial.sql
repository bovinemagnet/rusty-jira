-- Rusty Jira SQLite Schema v1 (PRD Section 9, ADR-004)
-- Strictly partitioned by (account_id, site_id). Secrets are NEVER stored here.

PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS accounts_sites (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    cloud_id TEXT,
    auth_mode_json TEXT NOT NULL,
    cache_config_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    -- When the site was last signed in to; startup restores the most recently used site.
    last_used_at TEXT,
    PRIMARY KEY (account_id, site_id)
);

CREATE TABLE IF NOT EXISTS projects (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    project_key TEXT NOT NULL,
    name TEXT NOT NULL,
    project_type_key TEXT,
    style TEXT,
    avatar_url TEXT,
    is_favourite INTEGER NOT NULL DEFAULT 0,
    starred_in_jira INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, project_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_projects_key
    ON projects (account_id, site_id, project_key);

CREATE TABLE IF NOT EXISTS issues (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    project_id TEXT NOT NULL,
    project_key TEXT NOT NULL,
    summary TEXT NOT NULL,
    description_adf_json TEXT,
    status_id TEXT NOT NULL,
    status_name TEXT NOT NULL,
    status_category TEXT NOT NULL,
    issue_type_json TEXT NOT NULL,
    priority_json TEXT,
    assignee_account_id TEXT,
    assignee_json TEXT,
    reporter_json TEXT,
    labels_json TEXT NOT NULL,
    fix_versions_json TEXT NOT NULL DEFAULT '[]',
    parent_key TEXT,
    due_date TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    custom_fields_json TEXT NOT NULL,
    links_json TEXT NOT NULL,
    comment_count INTEGER NOT NULL DEFAULT 0,
    capabilities_json TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, issue_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_issues_tenant_key
    ON issues (account_id, site_id, issue_key);
CREATE INDEX IF NOT EXISTS idx_issues_tenant_project_updated
    ON issues (account_id, site_id, project_key, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_issues_tenant_assignee
    ON issues (account_id, site_id, assignee_account_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS comments (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    comment_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    author_json TEXT NOT NULL,
    body_adf_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, comment_id),
    FOREIGN KEY (account_id, site_id, issue_id) REFERENCES issues(account_id, site_id, issue_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_comments_issue
    ON comments (account_id, site_id, issue_id, created_at ASC);

CREATE TABLE IF NOT EXISTS search_documents (
    doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    project_key TEXT NOT NULL,
    source_type TEXT NOT NULL,
    source_id TEXT NOT NULL,
    author TEXT,
    updated_at TEXT NOT NULL,
    extracted_text TEXT NOT NULL,
    UNIQUE (account_id, site_id, issue_id, source_type, source_id)
);

CREATE INDEX IF NOT EXISTS idx_search_docs_tenant_issue
    ON search_documents (account_id, site_id, issue_id);
CREATE INDEX IF NOT EXISTS idx_search_docs_tenant_project
    ON search_documents (account_id, site_id, project_key);

-- FTS5 virtual table synced transactionally with search_documents.
-- tokenchars '._-' preserves technical identifiers such as ARCH-124,
-- com.example.Service, spring.graphql, and snake_case symbols.
CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(
    extracted_text,
    content='search_documents',
    content_rowid='doc_id',
    tokenize='unicode61 tokenchars ''._-'''
);

CREATE TABLE IF NOT EXISTS sync_state (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    watermark TEXT,
    last_completed_at TEXT,
    indexed_issues INTEGER NOT NULL DEFAULT 0,
    indexed_comments INTEGER NOT NULL DEFAULT 0,
    comments_complete INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    -- When a complete membership scan last evicted issues gone from the scope (ADR-008).
    last_reconciled_at TEXT,
    PRIMARY KEY (account_id, site_id, scope),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS saved_views (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    view_id TEXT NOT NULL,
    name TEXT NOT NULL,
    jql TEXT NOT NULL,
    project_key TEXT,
    columns_json TEXT NOT NULL,
    group_by TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, view_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS drafts (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    draft_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, draft_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS preferences (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    prefs_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

-- Optional MCP settings (ADR-007, ADR-009), per tenant so that enabling MCP or changing its
-- allowlist for one account and site never applies to another.
CREATE TABLE IF NOT EXISTS mcp_settings (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    settings_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS favourite_issues (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    added_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, issue_key),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS recent_issues (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    summary TEXT NOT NULL,
    project_key TEXT NOT NULL,
    viewed_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, issue_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

-- Notifications worked out from Jira's changes (#32), one per issue, and how far the checks
-- of each account and site have got.
CREATE TABLE IF NOT EXISTS notifications (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    notification_json TEXT NOT NULL,
    changed_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, issue_key),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS notification_checkpoints (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    seen_through TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);
