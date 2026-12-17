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
- Keeping a second running copy away from the cache is described in [proposed ADR-010](ADR-010-single-running-instance.md).

AdocFoundry's cancellable file search provides a reference for bounded result batches. Benchmark Rusty Jira's SQLite FTS5 implementation and test account isolation against its own fixtures. [AdocFoundry search worker](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adoc-engine/src/search.rs#L229-L234)

## Decision update (2026-12-07)

Encryption at rest was not implemented at this point; it was tracked in [#35](https://github.com/bovinemagnet/rusty-jira/issues/35). Until it landed, these interim measures applied ([#16](https://github.com/bovinemagnet/rusty-jira/issues/16)):

- The default policy is `MetadataOnly`, so no issue content is persisted unless the user chooses `FullSelectedProjects`, which stored it unencrypted at the time. Stored per-site policies are kept.
- Databases open with `secure_delete = ON` and `temp_store = MEMORY`.
- A purge that removes anything merges the FTS5 index (`optimize`), then, for a file database, checkpoints and truncates the WAL, runs `VACUUM` and truncates the WAL again. Index merge errors are reported. `VACUUM` rewrites the whole database, so it runs only after a purge that removed something, not on every start-up.
- On Unix the data directory is `0700` and the database, `-wal` and `-shm` files are `0600`. Without a local data directory the app exits rather than falling back to the current directory.

Encryption at rest has since been implemented; see [Decision update: encryption at rest (2026-12-17)](#decision-update-encryption-at-rest-2026-12-17). These interim measures stay in force.

## Decision update: applying the policy to reads and sync (2026-12-07)

These rules apply the policy consistently ([#18](https://github.com/bovinemagnet/rusty-jira/issues/18)):

- One rule decides whether a read may be answered from the cache. Under `Disabled` it never may. When Jira cannot answer, because the session is offline or a live read failed, the cache may stand in only if `allow_offline_reads` is set. A result read from the cache is labelled as cached.
- A 401 or 403 from Jira is always reported. The cache never replaces it.
- A sync under `Disabled` keeps no checkpoint. Raising the policy resets the tenant's checkpoints, so the next sync of each project is a full scan that fetches what the higher policy keeps.
- Freshness comes from stored times. Overall coverage is as fresh as the least recently synced project, and comments count as complete only under `FullSelectedProjects` when every cached project has had a successful sync that fetched all its comments.

## Decision update: the hierarchy's issues from other projects are not cached (2026-12-08)

The parents and children a hierarchy loads from other projects ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124), see ADR-002) are not written to the cache:

- They are read with only the fields the tree needs. An upsert replaces every column, so writing them would blank the description, custom fields and comment counts that a full read cached under `FullSelectedProjects`, and would record a read that the other project's sync did not make.
- Offline, when the policy allows cached reads, they come only from the cache: issues of other projects that their own sync or another read cached. Parents not cached are named as `not cached`, never fetched, and the note gives the age of the oldest cached one.

## Decision update: each tenant has its own search index (2026-12-11)

Every account and site shared one FTS5 table, `search_fts`. Results were always limited to the tenant, but BM25 weighs a term by how common it is in the whole table, so one tenant's cache changed the order of another's results ([#92](https://github.com/bovinemagnet/rusty-jira/issues/92)). In a test, 100 issues of one tenant that mention a term brought the scores of another's two matches down to the same minimum, and the worse match came first. In principle that also showed whether a term was common in another tenant's cache.

Each tenant now has an FTS5 table of its own in the same database file:

- `search_indexes` gives each tenant's index a number, and its table is `search_fts_<number>`. No account or site ID is ever part of a table name or other SQL. A number is never used again.
- The index keeps no text. It reads it through a view of that tenant's rows of `search_documents`, so FTS5's `rebuild` and `integrity-check` cover that tenant alone.
- The index is made when the tenant's first document is cached, in the same transaction. A tenant without one finds nothing.
- Purging a tenant drops its index whole instead of deleting each document from it. The scrub that follows a purge or an eviction merges every index that is left.
- Migration 0003 moves a cache made before it: each tenant's index is filled from `search_documents`, and the shared table is dropped, in the start-up migration's one transaction. Nothing is read from Jira again. In a release build on an Apple silicon Mac, 120,000 synthetic documents took 0.4 seconds, once.
- A build from before this change makes the shared table again when it opens the cache. It finds nothing in it, can fail to update issues already cached, and cannot purge them, so signing out there leaves them on disk. Start-up therefore goes by whether the shared table is there, not by the recorded version: when it is, every tenant's index is made again.

Alternatives:

- **One database file per tenant** would also separate the WAL and backups, and make a purge a file deletion. It changes how the storage opens, its single writer (ADR-011), its lock (ADR-010) and start-up, which reads every site, for the same ranking. Encryption ([#35](https://github.com/bovinemagnet/rusty-jira/issues/35)) covers a whole file, indexes included, so it does not need the tenants apart. If it is to use a key for each tenant, this should be looked at again there.
- **Keeping one table** and recording the skew as a known limit would leave search results in the wrong order for anyone with more than one site. The demo workspace is a tenant too.

## Decision update: what has been seen of each list is stored (2026-12-11)

Lists highlight the issues created since the user first viewed them ([#33](https://github.com/bovinemagnet/rusty-jira/issues/33)). Migration 0004 adds two tables, scoped by account and site:

- `list_views` holds one time for each list: when it was first viewed, or last marked as seen. Viewing the list again does not move it. If it did, a refresh or a new sort would clear every highlight before the user had read it.
- `seen_issues` holds when each issue was last opened. A row refers to the cached issue and goes with it, so an issue evicted from the cache leaves nothing behind. `recent_issues` is not used for this, because it is a list that is shown to the user and may be cut short, which would make issues look new again.

Both hold times, an issue ID or a list's name, and no issue content, so `MetadataOnly` keeps them. A purge removes them. Under `Disabled` they are kept in memory for the session.

Issue creation times come from Jira's clock and the list's time from this device's. So that nothing is new at first view, a list's time is never earlier than the newest issue read with it. If this device's clock is ahead of Jira's, an issue created within that difference after the list was viewed is not highlighted.

### Issues others have updated

Lists also highlight the issues someone else changed since the user opened them. `updated_at` says that an issue changed, but not who changed it or how, so its changelog and comments have to be read. Migration 0005 adds two times to `seen_issues`, so that each change is read about once:

- `checked_through` is the issue's `updated_at` when its changes were last looked at.
- `changed_at` is when someone else last made a change that counts. An issue is highlighted while this is later than both `seen_at` and the list's own time.

`seen_at` now holds the time of the last change shown when the issue was opened, not when it was opened. All three times are Jira's, so this device's clock does not matter, and an issue read offline from an old copy does not hide later changes. Each only moves forward, so an answer that arrives late undoes nothing. No changelog or comment text is stored.

**What counts** is one list, `UPDATE_FIELDS`, shared with notifications ([ADR-012](ADR-012-notifications-by-polling.md)), and a new comment.

**What is asked.** After a list is shown, only the issues in it that were opened and whose `updated_at` is past both `seen_at` and `checked_through` are asked about, at most 50 at a time, the most recently changed first. Nothing is asked offline, for a typed query, or with the setting off, and leaving the site stops the read.

- `POST /issue/bulkfetch` with `expand: changelog` and the `comment` field answers for all of them at once. It gives each issue's newest 40 changelog entries.
- `POST /changelog/bulkfetch` was not used. It lists whole changelogs oldest first, cannot start from a time, and leaves out comments.
- How many comments a bulk fetch gives is not documented, and it has given the oldest and miscounted them ([JRACLOUD-95179](https://jira.atlassian.com/browse/JRACLOUD-95179), since fixed). So an issue with 20 or more, or fewer than its total, has its newest comments read on their own.

**Nothing is guessed.** An update that is found is enough to highlight an issue. Finding none is recorded only if what was read goes back to what had been seen or looked at before. Otherwise the issue is left unmarked and looked at again when the list is next read. There is no back-off for this: a look that fails or settles nothing is repeated each time the list is refreshed, sorted or extended, at one request each time, plus one for each issue with many comments.

A notification check reads the same changes for the issues it covers, and records what it finds here too.

## Decision update: encryption at rest (2026-12-17)

The cache is encrypted with SQLCipher ([#35](https://github.com/bovinemagnet/rusty-jira/issues/35)). The full design is in [the encrypted cache design](../design/2026-12-17-encrypted-cache-design.md). This meets the encryption requirement in the consequences above, including the indexes and the `-wal` and `-shm` files.

- **Cipher:** SQLCipher 4.20 (`sqlcipher-src` 420.0.0, SQLite 3.54.1), through `rusqlite` 0.43 and `libsqlite3-sys` 0.40.0, which stays at that version or later. FTS5 is still available.
- **Crypto per target:** macOS uses `bundled-sqlcipher`, which uses Apple CommonCrypto and no OpenSSL. Linux and Windows use `bundled-sqlcipher-vendored-openssl`, which builds OpenSSL from source and links it statically, so the Linux tarball gains no `libcrypto` runtime dependency and Windows needs no `OPENSSL_DIR`.
- **Key:** 32 random bytes from the operating system, stored as 64 hex digits in one app-wide credential store entry, `cache-database-key`. Signing out or purging a tenant does not touch it. It is applied as a raw key with `PRAGMA key` as the first statement on every file connection, which skips key derivation on each of the pooled connections. The key is held in a type that zeroes its memory on drop and has a redacting `Debug`, and is never logged.
- **Pinned cipher settings:** right after the key, every file connection checks that `PRAGMA cipher_version` returns a row, and fails with a storage error if it does not (the library is then not SQLCipher, and would ignore the key). It then sets `PRAGMA cipher_compatibility = 4` (4096-byte pages, HMAC-SHA512, PBKDF2-HMAC-SHA512) before the database is first read. A conversion sets the same on the attached copy, as `PRAGMA encrypted.cipher_compatibility = 4`, before exporting to it. A later SQLCipher with other defaults still reads the files.
- **In-memory databases:** `SqliteStorage::open_in_memory()` is unchanged and unencrypted, since it never touches disk. `SqliteStorage::open_file` takes the key.
- **Unreadable cache:** only a not-a-database error after the key is applied (`JiraError::CacheUnreadable`) marks a cache unreadable: it was written with another key, the key was lost from the credential store, or the file is damaged. Every other error is returned and nothing is removed.
- **Fail closed:** when the credential store is unavailable, does not answer within 30 seconds (`CACHE_KEY_TIME_LIMIT`, equal to `RESTORE_TIME_LIMIT`, long enough to answer a keyring unlock prompt), or the key cannot be stored and read back, no file is touched, a plaintext cache included. The app runs on an in-memory cache and still holds the data-directory lock, so a second copy stops. A plaintext cache waits for a later start.
- **Sign-in is refused while not saving:** `connect_personal_token` returns `JiraError::NotSavingToDisk`. Otherwise a keyring that answers late could store a token for a site recorded only in memory, orphaning the token on the next start. The status bar shows "Not saving to disk", and Help says what that means. The demo workspace still works.
- **Converting a plaintext cache:** `application::open_cache` takes the data-directory lock, exchanges the key, recovers an interrupted conversion, then inspects `cache.db`. A plaintext file (header `SQLite format 3\0`) is checkpointed, exported with `sqlcipher_export` into `cache.db.encrypting` (`0600`), and verified with an integrity check and a row count per table, the per-tenant FTS5 tables included. The copy and the directory are synced and the plaintext `cache.db` opened for writing; then it is overwritten with zeros, its first 16 bytes (SQLite's header, one sector) first and synced, then the rest and synced, and removed. The copy is renamed into place and the directory synced. A file system that cannot sync a directory (`EINVAL` or `ENOTSUP`) counts as synced, as SQLite takes it. The same overwrite applies to any `-wal` or `-shm` file still present; after the checkpoint SQLite normally removes those itself, so usually only `cache.db` is left to overwrite. The converter refuses anything but a plaintext `cache.db`, deleting nothing. If recovering after a failed conversion fails, start-up stops with that error and nothing is reset.
- **A conversion failure removes nothing unless the plaintext is proven bad** (ruling R22 after the final review, 2026-12-17): a failure that leaves the plaintext intact, such as a full disk, an I/O or permission error, a busy or locked file, a cache path that is not valid UTF-8, or a failure to sync the copy, sync the directory or open `cache.db` for writing, leaves `cache.db`, any verified copy beside it, and the saved sites' tokens as they were. The session runs on an in-memory cache, and the status bar shows "Not saving to disk" with the reason "The cache from an earlier version could not be converted to an encrypted one." The next start tries again. A failure after the plaintext's first byte was written keeps the verified copy, which is then the only good one, and puts it in place.
- **Interrupted conversions:** at start-up, a `cache.db.encrypting` is put in place only when `cache.db` is missing or its first 16 bytes are zeroed, the state the first overwrite pass leaves; a pass torn by a power cut counts too (each byte zero or still the plaintext header's, and not the whole header intact), which an encrypted cache's random salt cannot be mistaken for. Beside anything else, a plaintext or an encrypted cache, the copy is removed and `cache.db` left as it is.
- **Resetting a plaintext cache proven bad:** only when reading the plaintext fails with `SQLITE_CORRUPT` or `SQLITE_NOTADB` (opening, checkpointing or counting its rows; a failed `sqlcipher_export` never resets, since it both reads the plaintext and writes the copy, and its error cannot show which failed), or a fully written copy fails `integrity_check` or does not hold the plaintext's row counts. Its saved sites are read where they still can be, any encrypted copy is removed (first, so a reset that stops part-way never leaves an unverified copy beside a missing cache), the cache files are overwritten and removed, and only then are the sites' tokens purged from the credential store, so a removal failure never leaves sites without their tokens. A purge failure is logged and the reset goes on, then a new encrypted cache is created. Tokens are purged only in this reset: replacing an encrypted cache that cannot be read with the stored key purges none (see the accepted gap below).
- **Default policy:** `MetadataOnly` is unchanged.
- **Best effort:** overwriting the plaintext file is not a guarantee on SSDs or copy-on-write file systems, which may keep the old blocks.
- **Accepted gap:** a cache that cannot be read with the stored key cannot be read for its site list either, so the Jira tokens it pointed to stay in the credential store. That happens only when the key itself has gone from the credential store or the file is damaged.
- **Interim measures stay in force:** `secure_delete`, the in-memory temp store, scrubbing purges and the file permissions from the 2026-12-07 update still apply.
- **CI:** `.github/workflows/ci.yml` runs on every pull request. The tests (which build the workspace) run on macOS, Linux and Windows, so each crypto backend is built and tested. The format check, clippy, a check with every feature, `cargo deny` and the packaging tests run once, on Ubuntu only.
