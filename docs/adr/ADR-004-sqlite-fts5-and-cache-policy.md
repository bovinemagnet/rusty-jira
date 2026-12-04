# ADR-004: SQLite FTS5 and Policy-Controlled Cache

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Fast cross-project search across summaries, descriptions, and comments requires a local full-text index, while enterprise policies vary on permitting local caching of Jira data.

## Decision
Use embedded SQLite (`rusqlite` with bundled FTS5) in WAL mode with foreign keys enabled, partitioned by `(account_id, site_id)`. Enforce an explicit `CachePolicy`:
- `Disabled`: no issue/comment persistence (in-memory only).
- `MetadataOnly`: projects, saved views, and issue metadata without full descriptions/comments.
- `FullSelectedProjects`: full issue descriptions, comments, and transactional FTS5 index for selected projects.

Track freshness, index coverage, and expiry; surface stale labels offline; disable writes offline; and support explicit full purge on sign-out.

## Consequences
- Sub-250 ms BM25 ranked search with highlighted snippets and provenance (summary/description/comment).
- Strict tenant isolation and policy compliance; encrypted-at-rest SQLite (e.g. SQLCipher) or OS-backed disk encryption is required before enabling persistent caching in restricted corporate environments.
