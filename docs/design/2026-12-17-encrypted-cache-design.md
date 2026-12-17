# Encrypting the local cache with SQLCipher (#35)

Author: Paul Snow · Date: 2026-12-17 · Issue: [#35](https://github.com/bovinemagnet/rusty-jira/issues/35)

## Intent

ADR-004 requires persistent sensitive content (the issue and comment cache, the FTS5 index, the WAL, temporary files and backups) to be encrypted at rest, and persistence to be disabled when the protection is unavailable. #16 shipped interim measures (`MetadataOnly` default, `secure_delete`, in-memory temp store, scrubbing purges, `0600`/`0700` permissions) and said plainly that they do not meet the requirement. This change meets it by encrypting the whole cache database file with SQLCipher, using a random key kept in the OS credential store.

The threat this addresses: someone who gets the files without the user's unlocked session, such as from a lost disk, a backup or another local account. It does not protect against code running as the user while the keyring is unlocked.

## Goals

- `cache.db` and its `-wal` file are encrypted on every release target (Linux x86_64, macOS Apple silicon, Windows x86_64), the FTS5 index included. A seeded, distinctive summary cannot be found in their raw bytes.
- The key is 32 random bytes, generated on first use, stored in the OS credential store and never written anywhere else, logged or shown.
- Fail closed: when the key cannot be read or stored, nothing is written to disk. The session runs on an in-memory cache and the UI says so, and why.
- An existing plaintext `cache.db` (every installation before this change) is converted to an encrypted one on the first start with a working credential store, keeping everything in it, then the plaintext files are overwritten and removed. The cache holds data Jira cannot rebuild: saved sites, drafts, saved views, favourite and recent issues, preferences, MCP settings and notification state. Deleting it would sign every upgrading user out and orphan their stored Jira tokens.
- The existing storage behaviour (policies, purges, FTS, single writer and read pool, instance lock) is unchanged on the encrypted database.
- Every pull request builds and tests the workspace on Linux, macOS and Windows, so the SQLCipher builds and the encryption tests run on each platform's crypto backend before release.

## Non-goals

- Per-tenant keys or one database file per tenant (ADR-004 already notes a whole-file key does not need them).
- Key rotation, or a user-chosen passphrase.
- Changing the default cache policy. It stays `MetadataOnly`; ADR-004 says to default to the policy-approved minimum, and full content still needs explicitly selected projects. Only the "stored unencrypted" warnings go.

## Anti-goals (would be a failure even if it works)

- New plaintext cache content written to disk after this ships, including when the keyring is unavailable. (A plaintext cache left by 0.1.0 stays, exactly as it was, until the first start with a working credential store converts it; see the start-up sequence.)
- Deleting a cache because of an error that does not prove the file is unreadable with the key (a full disk, a permission error, a busy file). Only SQLite's "not a database" result (`SQLITE_NOTADB`) after the key is applied counts.
- Losing an upgrading user's saved sites, drafts, saved views or favourites, or leaving Jira tokens in the keyring that sign-out can no longer find.
- Losing the key while keeping the data: the key is stored and read back before any new encrypted file is created.
- The key in logs, error text, `Debug` output or panics.

## Constraints

- `libsqlite3-sys` 0.40.0 (already in `Cargo.lock`) pins `sqlcipher-src =420.0.0`: SQLCipher 4.20 on SQLite 3.54.1, which fixes RUSTSEC-2026-0459 / RUSTSEC-2026-0502. Stay on it or later.
- `cargo deny check` must pass. `OpenSSL` is already allowed; the licences of `sqlcipher-src` and `openssl-src` must be checked.
- ADR-011's writer thread and read pool open five connections per database; each must have the key applied as its first statement.
- ADR-010's instance lock is taken before the database is touched, and must still be held while a plaintext or unreadable cache is removed.
- Workspace lints forbid `unsafe` and deny `unwrap`/`expect`.
- Changes are test-driven (AGENTS.md).

## Approaches

The question was when start-up gets the key, since an encrypted database cannot be opened without it, and start-up currently never touches the keyring before the window opens (#59).

- **A. Read the key before the window opens, with a time limit (chosen).** The keyring is read on a blocking thread during start-up. If it fails or does not answer in time, the session runs on an in-memory cache. Simple, and everything after start-up works as now. Cost: start-up waits on the keyring, and on Linux a locked keyring's unlock prompt appears before the window.
- **B. Open on an in-memory cache, read the key in the background, then switch.** Start-up never waits, but the storage is shared by `WorkspaceService`, `SearchService` and `SyncCoordinator`, so swapping it mid-session is invasive, and anything cached before the switch is lost.

Paul chose A.

A second question was what to do with a plaintext cache. Deleting it, as the issue first proposed, is simplest, but it loses data Jira cannot rebuild and orphans stored tokens. Converting it with `sqlcipher_export` keeps everything, at the cost of a conversion step with its own failure handling. Paul chose conversion, and a CI workflow on all three platforms, so the SQLCipher builds are tested before a release.

## Design

### Build

SQLCipher replaces plain SQLite on every target, through `rusqlite`'s features (target-specific dependency tables, so each target gets one):

| Target | Feature | Crypto |
| --- | --- | --- |
| macOS | `bundled-sqlcipher` | Apple CommonCrypto (`SQLCIPHER_CRYPTO_CC`), no OpenSSL |
| Linux, Windows | `bundled-sqlcipher-vendored-openssl` | OpenSSL built from source and linked statically, so the Linux tarball gains no `libcrypto` runtime dependency and Windows needs no `OPENSSL_DIR` |

FTS5, `functions` and `modern_sqlite` must still be available; this is checked by the existing FTS tests passing on the SQLCipher build. The vendored OpenSSL build needs Perl, which GitHub's Ubuntu and Windows runners provide.

### CI workflow (new)

There is no CI workflow today: `release.yml` runs only on tags, or on pull requests that change it, and only builds. A new `.github/workflows/ci.yml` runs on every pull request and on pushes to `main`:

- On Ubuntu, macOS and Windows: `cargo build` and `cargo test --workspace --locked`. Ubuntu installs the GPUI system packages listed in ADR-001's reference, as `release.yml` does.
- Once, on Ubuntu: `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check`, and the packaging tests.
- Actions pinned the way `release.yml` pins them, `permissions: contents: read`, and a newer push cancelling the run it supersedes.

`packaging/test_workflows.py` gets tests for it, in the style of its existing tests for `release.yml`.

### The key

- 32 bytes from the OS random number generator (`getrandom`, already in the lock file), held in a type that zeroes its memory on drop and has a redacting `Debug`.
- Stored hex-encoded in the OS credential store in one app-wide slot (not per tenant), next to the existing per-tenant slots. Signing out or purging a tenant does not touch it.
- Applied as a raw key, `PRAGMA key = "x'<64 hex digits>'"`, as the first statement on every connection. A raw key skips SQLCipher's PBKDF2 derivation, which would otherwise run on each of the five connections.
- Right after applying it, the connection reads `sqlite_master`; a wrong key or a plaintext file fails there with `SQLITE_NOTADB`.

### Start-up sequence (`desktop/src/main.rs`)

1. Find the data directory and take the instance lock, as now. The lock is held for the whole process, in memory-only mode as well, so a second copy still stops.
2. Get the key from the credential store on a blocking thread, within **30 seconds** (the same as `RESTORE_TIME_LIMIT`, long enough to answer a keyring unlock prompt). The limit covers the whole exchange: reading, and when no key is stored, generating one, storing it and reading it back to compare.
   - **Credential store fails, or the time limit passes, or storing or reading back fails:** do not touch any file, plaintext included. Open `SqliteStorage::open_in_memory()` and record why persistence is unavailable. A plaintext cache waits for a later start.
3. With a key, look at `cache.db`:
   - **Missing:** create the encrypted database.
   - **Plaintext** (starts with the header `SQLite format 3\0`): convert it (below), then open it encrypted.
   - **Otherwise:** open it encrypted. If that fails with `SQLITE_NOTADB` (written with another key, the key was lost from the keyring, or the file is damaged), remove its files and create a new encrypted database. Any other error is reported as today and the process exits.
4. Continue to `WorkspaceService::bootstrap` as now, passing the persistence status.

**Converting a plaintext cache:**

1. Open the plaintext file without a key and checkpoint its WAL (`wal_checkpoint(TRUNCATE)`), so every committed change is in the main file.
2. Attach a new file beside it (`cache.db.encrypting`, `0600`) with the key, run `SELECT sqlcipher_export('encrypted')`, and detach. Remove any `cache.db.encrypting` left by an interrupted earlier attempt first.
3. Open the new file with the key and check it: `PRAGMA integrity_check`, and the same row count in every table, the per-tenant `search_fts_<n>` FTS5 tables included.
4. Overwrite the plaintext `cache.db`, `-wal` and `-shm` with zeros, sync, and remove them; then rename `cache.db.encrypting` to `cache.db`. On SSDs and copy-on-write file systems the overwrite is best effort, which ADR-004's update records.
5. **If any step fails:** (Amended by ruling R22 after the final review (2026-12-17).)
   - **The plaintext is intact** (nothing shows it is damaged: a full disk, an I/O or permission error, a busy or locked file, a path that is not valid UTF-8, or a failure to sync the copy, sync the directory or open `cache.db` for writing): remove nothing. A partial copy from a failed export is removed; a verified copy is left beside the plaintext, and the next start's recovery discards it and converts again. The plaintext, its saved sites and their tokens stay as they were, and the session runs on an in-memory cache with the not-saving reason "The cache from an earlier version could not be converted to an encrypted one." A failure that never clears leaves the plaintext on disk and the app not saving at every start, which is preferred to losing data.
   - **The plaintext is proven bad** (`SQLITE_CORRUPT` or `SQLITE_NOTADB` while reading it, or a fully written copy that fails `integrity_check` or the row counts): read the saved sites from the plaintext, remove any copy, overwrite and remove the plaintext files, then purge each saved site's credentials, so a removal failure never leaves sites without tokens. Create a new encrypted database and log that the cache was reset.
   - **Overwriting had begun** (the plaintext's first byte was written): the verified copy is the only good one. It is kept, and recovery puts it in place. Recovery finishes a conversion only when `cache.db` is missing or its first 16 bytes are zeroed, the state the first overwrite pass leaves, or a pass torn by a power cut (each byte zero or still the plaintext header's); beside any other `cache.db` the copy is removed and `cache.db` left alone.

**A cache that cannot be read with the stored key** (the third case in step 3) cannot be read for its site list either, so any Jira tokens it pointed to stay in the keyring. That only happens when the key itself has gone from the keyring or the file is damaged. The ADR-004 update records it as an accepted gap.

The decision logic (steps 2 and 3 and the conversion, minus `main`'s process handling) lives in a function GPUI does not need, so it is tested headlessly with `InMemoryCredentialStore` and temporary directories.

### Storage API

- `SqliteStorage::open_file` takes the key. `open_in_memory` is unchanged and unencrypted, since it never touches disk.
- An open that fails because the file is not a database with this key is a distinct error, so the start-up code can tell it apart from any other storage failure.

### Persistence status in the app

- `WorkspaceService` carries a persistence status: encrypted on disk, or not saving to disk with a reason (credential store unavailable, timed out, or the key could not be stored).
- When not saving, the status bar shows a labelled indicator ("Not saving to disk"), not colour alone. Its tooltip and the Help page give the reason and what it means: nothing is kept after quitting. Saved sites, preferences and the stored Jira token are all unavailable for that session, since the first two live in the cache and the token in the same keyring.
- When not saving, signing in to a Jira site is refused, in the service (`connect_personal_token`) and in the UI, with a message to restart once the credential store is available. Otherwise a keyring that answers late could store a token for a site recorded only in memory, orphaning it on the next start. The demo workspace still works.
- Help's "what is kept" text drops "not encrypted yet" and "stored unencrypted", and says the cache is encrypted with a key held in the OS credential store.

### Records

- ADR-004 gets a decision update: SQLCipher, how each target gets its crypto, the raw key and where it is kept, fail-closed behaviour and refused sign-in, converting a plaintext cache, the 30-second start-up limit, the default policy staying `MetadataOnly`, the best-effort overwrite, and the accepted gap of tokens left behind by a cache that cannot be read. The 2026-12-07 interim measures stay in force (`secure_delete`, in-memory temp store, scrubbing purges, permissions) and the "does not meet the requirement" line is replaced. It links to this design.
- CLAUDE.md's start-up description changes: bootstrap is still local only, but `main` now reads the database key before the window opens.
- The Antora site in `src/docs/` is updated: the user guide's `offline-and-storage.adoc` (encryption, the not-saving state, refused sign-in, conversion on upgrade), and the developer pages on storage and on building and releasing (SQLCipher, per-target crypto, the CI workflow). The site must still build with `gradle25w antora`.

### Tests (written first)

From the issue:

- Without the key, the database file cannot be opened, and neither it nor its `-wal` file contains a seeded distinctive summary.
- With the key from the credential store, the cache works as before. The storage suite's file-based tests run on the encrypted database.
- Credential store unavailable: no database file is written, and the persistence status says why.
- An existing plaintext cache is replaced on first encrypted start: no plaintext files remain, and the encrypted cache holds the same saved sites, drafts, saved views, favourites, preferences and FTS5 search results as before.

Also:

- A plaintext cache with uncheckpointed changes in its `-wal` keeps them after conversion.
- A conversion that fails because the plaintext is damaged leaves no plaintext and no partial file, a new encrypted cache, and no credentials for the old cache's saved sites. (Amended by ruling R22 after the final review (2026-12-17).)
- A conversion that fails for any other reason, before or after its copy is verified, removes nothing: the plaintext, any verified copy and the saved sites' tokens are kept, the session does not save, and the next start converts the cache. (Ruling R22.)
- A reset whose files cannot be removed keeps every token. (Ruling R22.)
- An encrypted cache beside a stale `cache.db.encrypting` is left alone and the copy removed. (Ruling R22.)
- A leftover `cache.db.encrypting` from an interrupted conversion is removed and the conversion runs again.
- Credential store unavailable, or slower than the time limit, with a plaintext cache present: in-memory, and the plaintext file is untouched.
- Key found but the file was written with another key: removed and recreated with the stored key.
- An open failing for another reason (such as a directory where the file should be) does not remove anything.
- No key stored and storing it fails: in-memory, and an existing encrypted file is left alone.
- Signing in is refused while not saving to disk (service test and GPUI test).
- The key's `Debug` output and the start-up logs do not contain it.
- The status bar shows the not-saving indicator when persistence is unavailable (GPUI test).

## Left to the builder

- Names of the key type, the credential slot and the persistence status type, and which crate owns the start-up decision (`application` or a module in `desktop`, as long as it is tested headlessly).
- How the app-wide slot fits the `CredentialStore` trait (new trait methods or a separate small trait), keeping `InMemoryCredentialStore` usable in tests.
- Whether the storage tests get a shared helper that opens an encrypted file database with a test key.
- The exact wording of the status bar indicator, tooltip and Help text, in the style of the existing Help page.
