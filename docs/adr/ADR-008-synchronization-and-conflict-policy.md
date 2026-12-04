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
- Predictable server state, zero duplicate comments on transient timeouts, and transparent staleness/coverage indicators.
