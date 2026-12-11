-- Rusty Jira SQLite Schema v4 (#33)
-- What the user has seen of each issue list, so that issues new to it can be highlighted.

-- When each cached issue was last opened. Unlike recent_issues, this is not a list that is
-- shown or cut short: a row goes only when its issue leaves the cache.
CREATE TABLE seen_issues (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    seen_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, issue_id),
    FOREIGN KEY (account_id, site_id, issue_id) REFERENCES issues(account_id, site_id, issue_id) ON DELETE CASCADE
);

-- When each list was first viewed, or last marked as seen. `list` names it, such as
-- `project:ARCH`, `my_work` or `saved:<id>`.
CREATE TABLE list_views (
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    list TEXT NOT NULL,
    seen_at TEXT NOT NULL,
    PRIMARY KEY (account_id, site_id, list),
    FOREIGN KEY (account_id, site_id) REFERENCES accounts_sites(account_id, site_id) ON DELETE CASCADE
);
