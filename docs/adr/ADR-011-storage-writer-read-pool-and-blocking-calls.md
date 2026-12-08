# ADR-011: Storage Writer, Read Pool and Blocking Calls

- **Status:** Accepted
- **Date:** 2026-12-07

## Context

[ADR-006](ADR-006-async-runtime-and-ui-handoff.md) calls for a dedicated SQLite writer and bounded read workers. Neither exists yet ([#90](https://github.com/bovinemagnet/rusty-jira/issues/90)). `SqliteStorage` holds one `Arc<Mutex<Connection>>`, and every method takes it through `lock_conn` on whichever Tokio worker called it. Nothing in the workspace uses `spawn_blocking`. A long query, such as a large FTS search or a full resync, holds the only connection and stalls every other read, including the UI's list and detail loads. `OsKeyringStore` calls block a worker too, and on Linux they go over D-Bus and can wait for the keyring to be unlocked. `supersede_read` aborts a superseded Tokio task, but an abort only takes effect at an `.await`, so a query that is already running still finishes.

This is a new proposed ADR, not a decision update to ADR-006. In this repository, decision updates record rules already in force, while a design awaiting review is its own proposed ADR with a pointer from its parent, as [ADR-009](ADR-009-rovo-mcp-connection-and-session-lifecycle.md) is for ADR-007. It also covers keyring calls, which ADR-006 does not.

## Decision

- **Async boundary.** The boundary is in `storage`. Repository code stays synchronous and takes a connection. `SqliteStorage` becomes a handle with async `read` and `write` entry points that run that code off the Tokio workers. `storage` gains the workspace `tokio` dependency, whose features already include `sync` and the runtime that provides `spawn_blocking`. No new crate is needed.
- **Writer.** One writer connection is owned by a dedicated thread, `rusty-jira-db-writer`. Writes reach it as jobs on a bounded `tokio::sync::mpsc` channel (capacity 64) and return results on a `oneshot`. A caller waits asynchronously when the channel is full. Jobs run in the order sent. Each job's changes commit in one `BEGIN IMMEDIATE` transaction. Once sent, a job is never cancelled, as `run_write` already leaves writes to finish. If the thread stops, later writes return `JiraError::Storage`. When the last handle is dropped, the writer thread and the readers are closed and joined before the drop returns, so the same file can be opened again at once.
- **Readers.** A pool of 4 reader connections is guarded by a `tokio::sync::Semaphore` with 4 permits. A read waits for a permit asynchronously, in arrival order, then takes a connection and runs on `spawn_blocking`. While it waits it uses no thread, and dropping it cancels it. The permit moves into the blocking job and is released only once the connection is back in the pool, so a dropped read keeps its permit until its statement has stopped. Readers open after migrations, with the writer's settings (`foreign_keys`, `busy_timeout`, `secure_delete`, `temp_store = MEMORY`, `rj_casefold`) plus `query_only = ON`. A read that runs more than one statement, such as `index_coverage` or `search_page`, runs in one read transaction so that it sees one snapshot. The single mutex gives that consistency today.
- **WAL.** File databases keep WAL (ADR-004), so readers never block the writer or each other. With one process per database file, as proposed for [#91](https://github.com/bovinemagnet/rusty-jira/issues/91), the writer connection is the only writer.
- **In-memory tests.** `open_in_memory` opens a uniquely named memory database (`file:/rusty-jira-<pid>-<counter>?vfs=memdb`). The bundled SQLite (3.49.1) shares such a database between every connection in the process that opens the same name starting with `/`, and frees it when the last one closes. The memdb VFS has no shared-memory methods, so it cannot use WAL, and a commit waits for active readers. Tests of overlapping reads and writes therefore use a temporary file (`tempfile` is already a dev-dependency). Shared-cache mode is not used: SQLite discourages it, and its table-lock conflicts return `SQLITE_LOCKED`, which `busy_timeout` does not retry.
- **Keyring.** `CredentialStore` stays synchronous. The application calls it through one helper that runs the call on `spawn_blocking` behind a one-permit semaphore, so at most one keyring call runs at a time and two unlock prompts never compete. A call that has started is not cancelled. If its caller has gone, the result is dropped, and the `SecretToken` zeroes itself.
- **Concurrency limit.** Storage and keyring work use at most 6 threads: the writer thread, 4 readers and 1 keyring call. Permits are taken before `spawn_blocking`, so the work waiting for them takes no threads from Tokio's blocking pool.
- **Atomicity.** Each of these stays one writer job and one transaction. Issue upserts with their `search_documents` and `search_fts` rows (ADR-004). Comment replacement and upsert with their index rows. Project and membership evictions (ADR-008). `purge_issue_content`. `purge_tenant`. `reset_sync_checkpoints`. Start-up migrations, which today run as `execute_batch` plus separate guarded `ALTER TABLE`s outside a transaction, become one transaction before any reader opens. A use case never splits one of these across two jobs. Because jobs run in order, a write queued after a purge still finds the site's `accounts_sites` row gone and is refused by its foreign key, as it is today.
- **Purge scrub.** `scrub_purged_content` runs `VACUUM` and WAL checkpoints, which cannot run inside a transaction, so it runs on the writer thread after the purge commits, as it does now. It needs no reader holding a snapshot, or `checkpoint_and_truncate_wal` reports the database busy. The async purge method therefore sends the purge job, and when it reports that something was removed, takes all 4 read permits before sending the scrub job, and releases them when the scrub ends. It waits for running reads to finish rather than interrupting them, and new reads queue until the permits are released.
- **Cancelling running reads.** Each checkout has a slot that holds the connection's `InterruptHandle` while the read runs. When the read's future is dropped, for example by `supersede_read`, a drop guard marks the read cancelled and calls `interrupt()`, but only if the slot is still armed. The job checks the mark before its first statement. It disarms the slot, under the same lock, after its last statement and before the connection goes back to the pool. An interrupt therefore never reaches the next read on that connection. `SQLITE_INTERRUPT` maps to `JiraError::Cancelled`, and the UI's generation check drops it.

## Decision update: closing the storage (2026-12-08)

These rules refine "closed and joined before the drop returns" for the two cases where it cannot hold:

- **A dropped read still stopping.** A running async read holds a storage handle until its connection is back. If the last caller's handle goes while a dropped read is still stopping, the drop returns at once, and the storage, instance lock included, closes when that read ends. Until then a new open of the same data directory is refused as `AlreadyRunning`. Waiting in the drop instead could deadlock, for example if the read's own closure held the last handle.
- **A write that drops the last handle.** That drop runs on the writer thread, which cannot join itself. The thread finishes the job and stops; the writer connection closes when it does.
- **A multi-statement read.** SQLite clears an interrupt that arrives while no statement is running. A read dropped between two of its statements therefore runs to its end, holding its permit, before it reports `Cancelled`.

## Decision update: until the callers move (2026-12-08)

Slice 4 adds the writer thread and the async `read` and `write` while the synchronous methods still have callers. Until slice 5 removes them:

- **One writer connection.** The writer thread takes the existing writer connection through its mutex for each job, and the synchronous write methods keep locking it on the caller's thread. One connection still does every write, so writes never meet `SQLITE_BUSY` from each other. Async writes run in the order queued; a synchronous write can run between two of them. Routing synchronous writes through the queue would block a Tokio worker on the reply, which Tokio's blocking channel calls refuse.
- **One pool, two ways in.** Synchronous and async reads check out the same 4 connections. Only async reads take a permit, so a synchronous read never queues behind async reads, which could deadlock a current-thread runtime. An async read that holds a permit while a synchronous read holds a connection waits for one on its blocking thread, so at most 4 such threads wait.
- **Purge.** The async purge, with its permits and scrub job, comes with the purge and sign-out callers in slice 5. The synchronous purge's scrub already waits for running async reads.

## Decision update: how callers move (2026-12-08)

The start-up and sites area moved first, and set the pattern each later area of slice 5 follows:

- **One query function per operation.** A repository operation's SQL lives in one private function that takes a `&Connection`, such as `read_account_sites` or `write_site_used`. A write function takes `&Connection` too, so the writer's `&Transaction` and the synchronous path's locked connection can both call it. Nothing else holds the operation's SQL, so the two paths cannot drift. Sorting or mapping a result, such as the order `sites_by_last_use` returns, belongs in that function or another one that both paths call.
- **The async method takes the plain name.** It is `pub async fn`, and its body passes the query function to `read` or `write`. It takes owned arguments, such as `TenantKey` or `AccountSite`, which move into the `'static` closure, so any copy the caller needs is visible where it is made.
- **A synchronous twin is renamed, not kept under the plain name.** While a method still has callers in areas that have not moved, including tests in other crates, its synchronous version is renamed `blocking_*`, after Tokio's `blocking_lock` and `blocking_send`, and calls the same query function. It is removed once its last caller moves, and the end of slice 5 removes the rest. Renaming now, rather than adding `*_async` methods and renaming them at the end, means each area's callers change once. It also makes the compiler find every caller: a call to the plain name that is not awaited does not compile where its result is used. A `blocking_*` grep lists the work left.
- **The silent no-op.** A plain-named call whose result is discarded, as in `let _ = storage.save_view(..)`, still compiles once the method is async, and then never runs. Before an area moves, its `let _ =` storage calls are found and given an `.await`.
- **Await each step.** A use case awaits each write before its next storage call, as it did with the synchronous call. Readers see only committed data, and a write that a later write depends on, such as a site row and the rows that refer to it, must have committed first. Each service operation still sees its own writes in order.
- **Moved so far.**
  - **Start-up and sites.** In the application: `bootstrap`, `restore_saved_site`, `connect_personal_token`, `switch_to_demo`, `update_cache_config`, `load_preferences` and `save_preferences`. In storage: `upsert_account_site`, `list_account_sites`, `sites_by_last_use`, `mark_site_used`, `load_preferences` and `save_preferences`. `sites_by_last_use` and `mark_site_used` have no synchronous version left; the other four keep a `blocking_*` twin for callers in other areas.
  - **Projects and lists, with saved views, recent issues and favourites.** In the application: the project list (`list_projects_with_source`) and `toggle_project_favourite`; the issue lists (`load_project_issues`, `load_my_work`, `load_issues_by_jql`) and the issues they cache; the Releases and Hierarchy snapshots, cached and live; `load_issues_by_keys`; the saved views, including the defaults `seed_demo_cache` stores; `list_recent_issues`; and the favourite issues. In storage: `list_projects`, `set_project_favourite`, `upsert_issues`, `get_issues_by_keys`, `list_issues`, `query_cached_issues`, `save_view`, `list_saved_views`, `delete_saved_view`, `list_recent_issues`, `toggle_favourite_issue` and `list_favourite_issues`. Each keeps a `blocking_*` twin: `blocking_upsert_issues` for issue detail, the cache after a confirmed write, and sync; `blocking_list_issues` for search and sync; and the rest for tests only. When the async `upsert_issues` drops a stale key holder, it scrubs in the same writer job, straight after the commit, so a caller that goes after the commit, such as an aborted list load, cannot leave the purged content in the files. The scrub drains the readers itself on the writer thread, which cannot deadlock because a read never waits for the writer; reads that start meanwhile wait for a connection on their blocking threads, at most 4, rather than for a permit. The async purge must follow the same rule: once its write is queued, its scrub must not depend on the caller still waiting. Recording a recent issue stays with issue detail, which opens the issue (`blocking_record_recent_issue`).
  - **Still blocking inside moved operations.** `bootstrap` and `switch_to_demo` call `purge_issue_content`, and seed the demo cache through the sync coordinator. `connect_personal_token` and `update_cache_config` call the purges and the checkpoint reset. The live project list syncs the projects first, through the sync coordinator. Each list task in the UI ends by reading the index coverage, which moves with search. They stop blocking a worker when those areas move.

## Migration plan

Each slice is test-first and small enough for one pull request.

1. **Keyring off the workers.** Add the application helper and route `load`, `store` and `purge_tenant` through it. This is independent of storage.
2. **Connection set-up.** Extract the per-connection settings. Make `open_in_memory` a named memdb database, run the migrations in one transaction, and begin write transactions with `IMMEDIATE`. The app behaves as before, and existing tests pass unchanged. Slices 1 and 2 can land first.
3. **Read pool.** Move read-only methods to pooled readers, still synchronous, and add read transactions where a read runs several statements.
4. **Writer thread and async entry points.** Add the writer thread, the async `read` and `write`, and interrupt-on-drop.
5. **Callers.** Move callers to the async entry points one area at a time: start-up and sites, projects and lists, issue detail and comments, search, sync, purge and sign-out. Then remove the synchronous public methods.

## Consequences

- One long read no longer stalls other reads. Storage and keyring calls no longer occupy Tokio workers, and a superseded read stops running.
- Readers see only committed data. Code that writes and then reads must wait for the write to complete before it reads.
- A sign-out can wait for the longest running read before it scrubs.
- Five connections use more memory and file handles than one. An encrypted SQLite build ([#35](https://github.com/bovinemagnet/rusty-jira/issues/35)) must open every connection with the key.
- Slice 5 touches most `WorkspaceService`, `SyncCoordinator` and `SearchService` methods.

## Acceptance tests

Write these first.

- A slow read does not block a concurrent read. A test-only SQL function holds one read on a gate while a second read completes.
- Writes are serialised. Two concurrent writers on a temporary-file database never get `SQLITE_BUSY` from each other.
- A storage or keyring call made from async code does not occupy a Tokio worker. A current-thread runtime runs other tasks while a gated read, write or `CredentialStore` call is held.
- Existing atomicity guarantees still hold. Issue and FTS updates commit together, and a purge removes both. A purge during a running read waits for it, then scrubs without a busy error.
- Dropping a running read interrupts it, returns its connection to the pool, and leaves the next read on that connection unaffected.
- `a_read_answered_after_sign_out_does_not_cache_the_purged_site` and the existing FTS consistency tests stay green.
