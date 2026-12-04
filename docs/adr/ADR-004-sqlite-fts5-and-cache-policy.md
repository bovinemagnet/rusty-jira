# ADR-004: SQLite FTS5 and Policy-Controlled Cache

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Fast cross-project search across summaries, descriptions, and comments requires a local full-text index, while enterprise policies vary on permitting local caching of Jira data.

## Decision
Use embedded SQLite (`rusqlite` with bundled FTS5), with foreign keys enabled and WAL where compatible with the approved storage configuration. Partition records and indexes by `(account_id, site_id)`. Enforce an explicit `CachePolicy`:
- `Disabled`: no issue/comment persistence (in-memory only).
- `MetadataOnly`: projects, saved views, and issue metadata without full descriptions/comments.
- `FullSelectedProjects`: full issue descriptions, comments, and transactional FTS5 index for selected projects.

Default to the policy-approved minimum. Track freshness, index coverage and expiry. Label stale results offline, disable writes offline and support full purge on explicit sign-out.

## Consequences

- FTS5 supports BM25 ranking, highlighted snippets and source provenance for summaries, descriptions and comments. The [PRD benchmark](../prd/rusty-jira-prd.md#13-non-functional-requirements-and-proposed-benchmarks) sets a proposed p95 target of under 250 ms for the first 50 local hits. Measure on the specified synthetic corpus.
- Persistent sensitive content requires policy-approved encryption at rest, including indexes, WAL files, temporary files and backups. Use approved OS-backed protection or an evaluated encrypted SQLite build. Disable persistence if the required protection is unavailable.

AdocFoundry's cancellable file search provides a reference for bounded result batches. Benchmark Rusty Jira's SQLite FTS5 implementation and test account isolation against its own fixtures. [AdocFoundry search worker](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adoc-engine/src/search.rs#L229-L234)
