-- Rusty Jira SQLite Schema v3 (#92, ADR-004)
-- Each tenant has an FTS5 index of its own, `search_fts_<index_id>`, so that one tenant's
-- documents never change how another's are ranked. It reads its text through the view
-- `search_documents_<index_id>`, which holds only that tenant's rows of `search_documents`.
-- The storage code makes both when the tenant's first document is cached, and drops both when
-- the tenant is purged. It also moves the documents of the index all tenants shared before.

-- AUTOINCREMENT, so that a purged tenant's index name is never used again for another.
CREATE TABLE search_indexes (
    index_id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    UNIQUE (account_id, site_id)
);
