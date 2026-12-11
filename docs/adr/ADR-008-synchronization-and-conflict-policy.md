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

## Decision update: evicting removed projects and issues (2026-12-07)

These rules put decision 4 into practice ([#22](https://github.com/bovinemagnet/rusty-jira/issues/22)):

- **Projects.** A project listing is complete only when Jira marks its last page and the listing holds as many distinct projects as any total Jira reported. A complete listing evicts the cached projects it lacks, matched by project ID. Their issues, comments, search entries, sync records, recent issues and favourites go too, unless a listed project now holds the same key. An error, a cancellation, or a listing that ends without a last page evicts nothing.
- **Issues.** A full project scan reconciles the project's issues, as before. An incremental sync also runs a membership scan when the project's last complete reconcile is at least 7 days old or was never recorded. The membership scan is a key-ordered search of the whole project that asks only for issue IDs, and its results are never stored. Issues it does not list are evicted. A scan that fails or reaches the page cap evicts nothing and leaves the reconcile due, so the next sync tries again. A cancelled scan cancels the sync. A failed scan does not fail the sync: the delta it fetched is already committed.
- **Reconcile time.** The time of the last complete reconcile is kept per project in `sync_state.last_reconciled_at`. Existing databases get the column from a guarded `ALTER TABLE` at start-up, as `issues.fix_versions_json` did. It is written only next to an existing sync record, so `Disabled`, which keeps none, records nothing. Its syncs are always full scans, so they never need a separate membership scan.
- **Orphans.** Recent issues and favourites of evicted issues are deleted. Drafts are kept: they hold text the user has not sent, they are tied to an issue ID and not to a cached row, and they reappear if the issue is cached again. They go on sign-out or purge, as before.
- Each eviction runs in one transaction that keeps `search_documents` and the tenant's search index in step. When it removes anything, the content is scrubbed from the database files, as a purge is (ADR-004).
- An explicit "Full resync" command is not provided yet.

## Decision update: resuming a truncated project sync (2026-12-07)

These rules refine "advance checkpoints only after committed traversal" for a project too large for one sync ([#20](https://github.com/bovinemagnet/rusty-jira/issues/20)):

- **Order.** A project sync reads issues oldest `updated` first. A traversal that the page cap stops has then committed every issue updated before the newest one it reached.
- **Checkpoint.** A truncated run moves the watermark to the newest `updated` time among the issues it committed, but never earlier than the previous watermark and never to the clock. The next incremental run starts there, less the usual overlap, and so resumes instead of fetching the same issues again. The run is not recorded as completed, keeps `last_error`, and coverage shows the project's sync as failed.
- **Reporting.** `SyncReport::truncated` tells the caller the run was partial.
- **Comments.** A truncated run fetches comments only for the issues it reached; the backfill of every cached issue waits for a run that reaches the end.
- **Eviction.** A truncated traversal still evicts nothing.
- **Limit.** If more issues than one sync can read were updated within the 5-minute overlap before the watermark, as after a bulk import, a run cannot get past them. A full reconcile ignores the watermark, as before, so it does not resume.

## Decision update: a sync ends with its session (2026-12-11)

A sync used to carry on after the user signed out or changed site, sending requests with the sign-in they had left ([#169](https://github.com/bovinemagnet/rusty-jira/issues/169)):

- **Cancelling.** Each session has a cancel token. Every change of site cancels it: connecting, opening the demo, restoring the saved site and signing out. The session's syncs and project listings stop at once, dropping a request in progress or a wait to send one again. Only reads are dropped this way, never a write to Jira or to the cache.
- **The right site.** A project sync names the session its project was listed under, and is refused if that session has ended, so a project's key is never sent to another site.
- **What is kept.** A cancelled sync keeps the pages it has stored, where the purge of a sign-out does not remove them, and leaves its checkpoint as it was. It is not shown as an error.
- **The demo.** Filling the demo workspace is not cancelled: it asks nothing of Jira.

## Consequences

- Reconcile ambiguous writes against Jira and show an unknown outcome when confirmation remains unavailable. Expose sync freshness and coverage.
- AdocFoundry tests that an intervening edit invalidates a preview. Adapt that case to changes between loading and saving a Jira issue. Test ambiguous writes, comment refresh and checkpoint recovery against Jira-specific scenarios. [AdocFoundry stale-preview test](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adoc-mcp/tests/changes.rs#L173-L192)
