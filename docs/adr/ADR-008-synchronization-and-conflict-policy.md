# ADR-008: Synchronization and Conflict Policy

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Jira search indexes can lag writes, comments can change without bumping every issue field, and offline reads may become stale or outlive server permission revocation.

## Decision
1. **Online-only writes in MVP**: disable mutations offline; retain local drafts under cache policy without silent background replay.
2. **Best-effort conflict detection**: before saving edits, refresh the authoritative issue and compare changed fields against the loaded baseline; surface conflicts for reload/merge instead of blind overwrite.
3. **Never blindly retry ambiguous mutations**: retry idempotent GET/search reads with jittered backoff honoring `Retry-After`; never auto-retry POST comment/transition requests after timeouts.
4. **Incremental sync + periodic reconciliation**: use overlapping timestamp windows, advance checkpoints only after committed traversal, refresh comments independently, and evict unavailable items during complete reconciliation passes without treating failed/partial scans as proof of deletion.

## Consequences

- Reconcile ambiguous writes against Jira and show an unknown outcome when confirmation remains unavailable. Expose sync freshness and coverage.
- AdocFoundry tests that an intervening edit invalidates a preview. Adapt that case to changes between loading and saving a Jira issue. Test ambiguous writes, comment refresh and checkpoint recovery against Jira-specific scenarios. [AdocFoundry stale-preview test](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adoc-mcp/tests/changes.rs#L173-L192)
