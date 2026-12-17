# Encrypted Cache Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Encrypt `cache.db` with SQLCipher using a random key held in the OS credential store, fail closed to an in-memory cache when the key is unavailable, and convert existing plaintext caches without losing data (#35).

**Architecture:** `storage` switches to SQLCipher, applies a raw key on every connection, and gains a data-directory lock, plaintext detection, conversion (`sqlcipher_export`) and shredding. `credentials` gets one app-wide slot for the key. A new `application::cache_open` module runs the start-up decision headlessly; `desktop/src/main.rs` calls it before the window opens. `WorkspaceService` carries a `Persistence` status that refuses sign-in when not saving, and the UI shows it.

**Tech Stack:** Rust 1.100 (edition 2024), `rusqlite` 0.43 / `libsqlite3-sys` 0.40.0 with `bundled-sqlcipher`, `getrandom` 0.4, `zeroize`, `keyring` 3, GPUI test support, GitHub Actions, Python `unittest`.

**Spec:** `docs/design/2026-12-17-encrypted-cache-design.md`

## Global Constraints

- `libsqlite3-sys` stays at 0.40.0 or later (it pins `sqlcipher-src =420.0.0`, SQLCipher 4.20 on SQLite 3.54.1).
- macOS uses `rusqlite` feature `bundled-sqlcipher` (CommonCrypto); Linux and Windows use `bundled-sqlcipher-vendored-openssl`. `functions` and `modern_sqlite` stay on.
- The key is 32 bytes from `getrandom`, stored as 64 lowercase hex digits in the credential slot `cache-database-key`, applied as `PRAGMA key = "x'<64 hex>'"` as the first statement on every file connection.
- The key exchange time limit is 30 seconds (`RESTORE_TIME_LIMIT`).
- Plaintext header: the first 16 bytes are `b"SQLite format 3\0"`. A missing or zero-length `cache.db` counts as missing.
- Conversion writes to `cache.db.encrypting` (0600 on Unix).
- Only `SQLITE_NOTADB` after the key is applied may lead to removing a cache. No other error removes anything.
- The default cache policy stays `MetadataOnly`.
- Never log, `Debug`-print or put the key into error text. No `unsafe`, no `unwrap`/`expect` in production code. British spelling in prose and UI text.
- Every task is TDD: run the new test and see it fail for the expected reason before implementing.
- Commit messages: imperative sentence, matching the history (`Lock the data directory so only one copy uses the cache`), with no attribution lines.
- Quality gates before the last commit: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, `cargo deny check`, `python3 -m unittest discover -s packaging -p 'test_*.py'`, `gradle25w antora`.

## Review Focus

- **An interrupted conversion** (the app killed after `cache.db.encrypting` is written but before the rename): the next start must remove the leftover file and convert again from the intact plaintext. Test in Task 3.
- **A second copy started while the first waits on a keyring prompt:** the data-directory lock is taken before the keyring is read, so the second copy gets `AlreadyRunning` and never prompts. Test in Task 5.
- **A malformed stored key** (wrong length or not hex, for example edited by hand): treated as lost. A new key is generated and stored, and the existing encrypted cache, now unreadable, is replaced. Test in Task 5.
- **A zero-length `cache.db`** (left by `create_private_file` before a crash): counts as missing, not plaintext and not unreadable. Test in Task 3.
- **A plaintext cache whose recent changes are only in its `-wal`:** they survive the conversion. Test in Task 3.

---

### Task 1: CI workflow on three platforms

**Files:**
- Create: `.github/workflows/ci.yml`
- Modify: `packaging/test_workflows.py` (new `CiWorkflow` class, following `DocsWorkflow`)

**Interfaces:**
- Produces: a workflow named `CI` that later tasks' pull requests run.

- [ ] **Step 1: Write the failing tests** in `packaging/test_workflows.py`, reading `.github/workflows/ci.yml` as text the way `DocsWorkflow` reads `docs.yml`:
  - `test_every_pull_request_and_push_to_main_runs_it`: has `pull_request:` with no `paths:` filter, and `push:` with `branches: [main]`.
  - `test_it_builds_and_tests_on_linux_macos_and_windows`: a matrix whose runners are exactly `ubuntu-24.04`, `macos-15` and `windows-2025` (the same as `release.yml`), and a step running `cargo test --workspace --locked`.
  - `test_lints_and_policy_checks_run_once_on_linux`: a separate job with `runs-on: ubuntu-24.04` running `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` and `python3 -m unittest discover -s packaging -p 'test_*.py'`.
  - `test_every_action_is_pinned_to_a_commit`: every `uses:` line matches `@[0-9a-f]{40} # v`.
  - `test_it_can_only_read_the_repository`: top-level `permissions:\n  contents: read`, and `persist-credentials: false` on every checkout.
  - `test_a_newer_push_cancels_the_run_it_supersedes`: `cancel-in-progress: true` under a `concurrency:` group that includes `github.ref`.
- [ ] **Step 2: Run** `python3 -m unittest packaging.test_workflows -k CiWorkflow`. Expected: FAIL (`ci.yml` not found).
- [ ] **Step 3: Write `.github/workflows/ci.yml`.** Two jobs: `test` (the three-runner matrix, `fail-fast: false`, `timeout-minutes: 60`, toolchain install, the Linux system-library step copied from `release.yml`, `cargo test --workspace --locked`) and `checks` (Ubuntu: `rustup component add rustfmt clippy`, the Linux system libraries, fmt, clippy, `cargo deny check` through `EmbarkStudios/cargo-deny-action` pinned to the commit of its latest release tag, the packaging tests). Use `actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1`, and `CARGO_TERM_COLOR`/`CARGO_INCREMENTAL` env as in `release.yml`.
- [ ] **Step 4: Run** the packaging tests. Expected: all pass.
- [ ] **Step 5: Commit** `Run build, tests and lints on every pull request on all three platforms`.

### Task 2: SQLCipher build, the database key and encrypted file connections

**Files:**
- Modify: `Cargo.toml` (`rusqlite` workspace dependency drops `bundled`; add `getrandom = "0.4"`), `crates/storage/Cargo.toml`, `crates/application/Cargo.toml` (target-specific `rusqlite` features), `deny.toml` only if a licence must be added
- Create: `crates/storage/src/database_key.rs`
- Modify: `crates/storage/src/lib.rs` (`DatabaseLocation`, `open_connection`, `open_file`, `initialize`)
- Modify: `crates/domain/src/error.rs` (new variant)
- Modify: every `open_file(` call (`crates/storage/src/repository_tests.rs` ×50, `crates/sync/src/coordinator_tests.rs`, `crates/application/src/service.rs`, `crates/application/tests/integration_e2e.rs`, `crates/desktop/src/main.rs`)

**Interfaces:**
- Produces:
  - `rusty_jira_storage::DatabaseKey` (derives `Clone`): `generate() -> Result<DatabaseKey, JiraError>`, `from_hex(&str) -> Option<DatabaseKey>` (exactly 64 hex digits, either case), `to_hex(&self) -> zeroize::Zeroizing<String>` (lowercase). Holds `Zeroizing<[u8; 32]>`. `Debug` prints `DatabaseKey([REDACTED])`; no `Display`.
  - `SqliteStorage::open_file(path: impl AsRef<Path>, key: &DatabaseKey) -> Result<SqliteStorage, JiraError>`.
  - `JiraError::CacheUnreadable`: the file is not a database with this key (`SQLITE_NOTADB`). User message: "The local cache cannot be read with its key."
  - `pub fn test_database_key() -> DatabaseKey`, a fixed key, behind `#[cfg(any(test, feature = "test-support"))]`; storage gets a `test-support` feature, enabled from the dev-dependencies of `sync` and `application`.

- [ ] **Step 1: Write the failing tests** in `crates/storage/src/database_key.rs` and `repository_tests.rs`:
  - `generated_keys_are_32_random_bytes`: two `generate()` keys differ; `to_hex()` is 64 lowercase hex digits.
  - `a_key_round_trips_through_hex` and `from_hex_rejects_anything_but_64_hex_digits` (63 and 65 digits, a `g`, an empty string).
  - `debug_output_never_shows_the_key`: `format!("{key:?}")` is `DatabaseKey([REDACTED])` and does not contain `to_hex()`.
  - `an_encrypted_cache_keeps_its_content_out_of_the_file_and_wal`: open a temp file with `test_database_key()`, store `FullSelectedProjects` for the site (per CLAUDE.md), upsert an issue whose summary is `ZEBRA-QUASAR-7731`, and before dropping the storage read the raw bytes of `cache.db` and `cache.db-wal`: neither contains `ZEBRA-QUASAR-7731`. Searching the FTS index for `quasar` still finds the issue.
  - `an_encrypted_cache_cannot_be_opened_without_its_key`: after the above, `open_file(&path, &DatabaseKey::generate()?)` is `Err(JiraError::CacheUnreadable)`, and a plain `rusqlite::Connection::open(&path)` fails on `SELECT count(*) FROM sqlite_master` with `ErrorCode::NotADatabase`.
  - `an_open_that_fails_for_another_reason_is_not_unreadable`: `open_file` on a path that is a directory returns `JiraError::Storage(_)`, not `CacheUnreadable`.
- [ ] **Step 2: Run** `cargo test -p rusty-jira-storage database_key`, then the three cache tests by name. Expected: compile failure (`DatabaseKey` missing).
- [ ] **Step 3: Switch the build to SQLCipher.** Workspace `rusqlite = { version = "0.43", features = ["functions", "modern_sqlite"] }`; in each crate that depends on it, `[target.'cfg(target_os = "macos")'.dependencies] rusqlite = { workspace = true, features = ["bundled-sqlcipher"] }` and `[target.'cfg(not(target_os = "macos"))'.dependencies] rusqlite = { workspace = true, features = ["bundled-sqlcipher-vendored-openssl"] }`. Run `cargo tree -e features -i libsqlite3-sys` to confirm one SQLCipher feature per target and that `libsqlite3-sys` is still 0.40.0, then `cargo deny check licenses` (add a licence to `deny.toml` only if `sqlcipher-src` or `openssl-src` needs one, with a comment naming the crate).
- [ ] **Step 4: Implement `DatabaseKey`** in `database_key.rs` and re-export it from `lib.rs`.
- [ ] **Step 5: Apply the key.** `DatabaseLocation::File` carries the key; `open_connection` runs `execute_batch(&format!("PRAGMA key = \"x'{}'\";", key.to_hex().as_str()))` first, then `SELECT count(*) FROM sqlite_master`, mapping `ErrorCode::NotADatabase` to `JiraError::CacheUnreadable`. Memory databases get no key. Error text never includes the statement.
- [ ] **Step 6: Change `open_file`'s signature** and update every caller: tests use `test_database_key()`; `service.rs` and `main.rs` get a temporary `DatabaseKey::generate()?` only if they cannot compile otherwise, replaced in Tasks 5 and 7.
- [ ] **Step 7: Run** `cargo test -p rusty-jira-storage`, then `cargo test --workspace --locked`. Expected: all pass, the existing FTS tests included, on the SQLCipher build.
- [ ] **Step 8: Commit** `Encrypt the cache database with SQLCipher and a raw key`.

### Task 3: Data-directory lock, plaintext detection, conversion and shredding

**Files:**
- Create: `crates/storage/src/cache_file.rs`
- Modify: `crates/storage/src/lib.rs` (`InstanceLock` becomes public `DataDirLock`; new constructors)
- Test: `crates/storage/src/cache_file.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `DatabaseKey`, `JiraError::CacheUnreadable` (Task 2).
- Produces:
  - `pub struct DataDirLock`; `DataDirLock::acquire(data_dir: &Path) -> Result<DataDirLock, JiraError>` (creates the 0700 directory, then today's `lock_data_dir`).
  - `SqliteStorage::open_locked(path: &Path, key: &DatabaseKey, lock: DataDirLock) -> Result<SqliteStorage, JiraError>`; `open_file` becomes `DataDirLock::acquire` + `open_locked`.
  - `SqliteStorage::open_in_memory_holding(lock: DataDirLock) -> Result<SqliteStorage, JiraError>`.
  - `pub enum CacheFileState { Missing, Plaintext, Other }`; `pub fn inspect_cache_file(path: &Path) -> Result<CacheFileState, JiraError>`.
  - `pub fn convert_plaintext_cache(path: &Path, key: &DatabaseKey) -> Result<(), JiraError>`.
  - `pub fn plaintext_saved_tenants(path: &Path) -> Result<Vec<TenantKey>, JiraError>` (reads `accounts_sites` with no key).
  - `pub fn remove_cache_files(path: &Path) -> Result<(), JiraError>`: overwrite with zeros, `sync_all`, then remove `cache.db`, `-wal` and `-shm` (missing files are fine).
  - `pub fn open_plaintext_file_for_tests(path: &Path) -> Result<SqliteStorage, JiraError>` behind `test-support`: creates a cache the way 0.1.0 did (no key).

- [ ] **Step 1: Write the failing tests:**
  - `a_missing_or_empty_file_is_missing`, `a_plaintext_cache_is_plaintext` (made by `open_plaintext_file_for_tests`), `an_encrypted_cache_is_other`.
  - `converting_keeps_everything`: seed a plaintext cache with a saved site, a draft, a saved view, a favourite, a preference and a `FullSelectedProjects` issue indexed for FTS; convert; `inspect_cache_file` is `Other`; `open_file` with the key returns each of them, and an FTS search finds the issue; no `cache.db-wal`, `cache.db-shm` or `cache.db.encrypting` remains, and `cache.db`'s bytes do not contain the issue summary.
  - `converting_keeps_changes_still_in_the_wal`: write a row through a plaintext connection with `wal_autocheckpoint = 0`, leave it uncheckpointed, convert, and find it.
  - `an_interrupted_conversion_is_redone`: write junk to `cache.db.encrypting` beside an intact plaintext cache; `convert_plaintext_cache` succeeds and the data is there.
  - `plaintext_saved_tenants_lists_the_saved_sites`.
  - `removing_cache_files_removes_all_three`.
  - `an_in_memory_storage_keeps_the_data_dir_locked`: `open_in_memory_holding(DataDirLock::acquire(dir)?)`, then `DataDirLock::acquire(dir)` is `Err(JiraError::AlreadyRunning { .. })`.
- [ ] **Step 2: Run** `cargo test -p rusty-jira-storage cache_file`. Expected: compile failure.
- [ ] **Step 3: Implement** the lock split and constructors in `lib.rs`, and `cache_file.rs`. Conversion order, per the spec: remove a leftover `.encrypting`; open plaintext with no key, `PRAGMA wal_checkpoint(TRUNCATE)`; create the `.encrypting` file 0600; `ATTACH DATABASE ?1 AS encrypted KEY "x'<hex>'"`; `SELECT sqlcipher_export('encrypted')`; `DETACH`; close; open `.encrypting` with the key, `PRAGMA integrity_check` must be `ok`, and every table in `sqlite_master` (the `search_fts_<n>` tables included) has the same `count(*)` as in the plaintext; then `remove_cache_files(path)` and rename `.encrypting` to `cache.db`. On any failure remove `.encrypting` and return the error, leaving the plaintext as it was.
- [ ] **Step 4: Run** `cargo test -p rusty-jira-storage`. Expected: all pass.
- [ ] **Step 5: Commit** `Convert a plaintext cache to an encrypted one and shred the original`.

### Task 4: App-wide credential slot for the cache key

**Files:**
- Modify: `crates/credentials/src/lib.rs`

**Interfaces:**
- Produces: trait methods on `CredentialStore`, implemented for `OsKeyringStore` and `InMemoryCredentialStore` through `SecretSlots`:
  - `fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError>;`
  - `fn store_cache_key(&self, key_hex: &SecretToken) -> Result<(), JiraError>;`
  - The slot key is `const CACHE_KEY_ENTRY: &str = "cache-database-key";` (no `:`, so it can never equal a tenant `entry_key`).

- [ ] **Step 1: Write the failing tests:** `the_cache_key_round_trips`, `the_cache_key_is_separate_from_every_tenant_slot` (storing tenant tokens leaves `load_cache_key` `None`), `purging_a_tenant_keeps_the_cache_key`.
- [ ] **Step 2: Run** `cargo test -p rusty-jira-credentials cache_key`. Expected: compile failure.
- [ ] **Step 3: Implement** the methods; update any other `CredentialStore` implementers in tests (`grep -rn "impl CredentialStore for" crates`) so they compile.
- [ ] **Step 4: Run** `cargo test --workspace --locked`. Expected: pass.
- [ ] **Step 5: Commit** `Keep the cache key in its own credential slot`.

### Task 5: Start-up decision (`application::cache_open`)

**Files:**
- Create: `crates/application/src/cache_open.rs`, exported from `crates/application/src/lib.rs`
- Test: `crates/application/src/cache_open.rs` (`#[cfg(test)] mod tests`, `#[tokio::test(flavor = "multi_thread")]`, `tempfile`)

**Interfaces:**
- Consumes: Tasks 2–4.
- Produces:
  - `pub enum Persistence { Encrypted, NotSaving(NotSavingReason) }` (`Default` = `Encrypted`), `pub enum NotSavingReason { CredentialStoreUnavailable, CredentialStoreTimedOut, KeyNotStored }`, each reason with `pub fn describe(&self) -> &'static str` (plain sentences for the UI).
  - `pub struct OpenedCache { pub storage: SqliteStorage, pub persistence: Persistence }`.
  - `pub const CACHE_KEY_TIME_LIMIT: Duration = RESTORE_TIME_LIMIT;`
  - `pub async fn open_cache(db_path: &Path, credentials: Arc<dyn CredentialStore>, time_limit: Duration) -> Result<OpenedCache, JiraError>`, which calls a private `open_cache_with(…, convert: fn(&Path, &DatabaseKey) -> Result<(), JiraError>)` so tests can make conversion fail.

- [ ] **Step 1: Write the failing tests** (with `InMemoryCredentialStore`, plus test stores in the module: `FailingStore`, whose every call returns `JiraError::Credential`; `SlowStore`, which sleeps longer than the limit, used with a 200 ms limit; `NoStoreStore`, which reads `None` and fails on `store_cache_key`; `PanickingStore`):
  - `a_first_start_creates_a_key_and_an_encrypted_cache`: `Encrypted`; the store now holds a 64-hex key; `inspect_cache_file` is `Other`.
  - `a_later_start_reuses_the_stored_key`: data written in the first open is there in the second.
  - `an_unavailable_credential_store_writes_nothing`: `FailingStore`, no `cache.db` beforehand → `NotSaving(CredentialStoreUnavailable)`, and `cache.db` does not exist.
  - `a_slow_credential_store_times_out_and_leaves_a_plaintext_cache_alone`: `SlowStore` and a plaintext cache → `NotSaving(CredentialStoreTimedOut)`, and the file's bytes are unchanged.
  - `a_plaintext_cache_is_converted_on_the_first_encrypted_start`: its saved site and draft are readable through `opened.storage`.
  - `a_failed_conversion_resets_the_cache_and_purges_its_sites_credentials`: a plaintext cache with a saved site whose token is in the store; a `convert` that returns `Err`; result `Encrypted`, an empty new cache, no plaintext file, no `.encrypting` file, and `load` for that tenant's `JiraApiToken` is `None`.
  - `a_cache_written_with_another_key_is_replaced`: an encrypted cache made with key A, the store holding key B → `Encrypted`, and the cache is empty and opens with B.
  - `a_malformed_stored_key_is_replaced`: the store holds `"not-a-key"` → a new valid key is stored, `Encrypted`.
  - `no_stored_key_and_storing_fails_leaves_an_encrypted_cache_alone`: `NoStoreStore` → `NotSaving(KeyNotStored)`, and the existing encrypted file is unchanged.
  - `a_second_copy_stops_before_asking_for_the_key`: hold `DataDirLock::acquire(dir)`; `open_cache` with `PanickingStore` returns `Err(JiraError::AlreadyRunning { .. })`.
- [ ] **Step 2: Run** `cargo test -p rusty-jira-application cache_open`. Expected: compile failure.
- [ ] **Step 3: Implement.** Order: `DataDirLock::acquire(parent)`; the key exchange in one `spawn_blocking` closure wrapped in `tokio::time::timeout(time_limit, …)` (load → `from_hex`; if `None` or malformed: `generate`, `store_cache_key`, `load_cache_key`, compare hex, else `KeyNotStored`; a `Credential` error before storing is `CredentialStoreUnavailable`); on `NotSaving`, `open_in_memory_holding(lock)`. With a key, `inspect_cache_file`: `Missing` → `open_locked`; `Plaintext` → `convert`, and on its error `plaintext_saved_tenants` → `purge_tenant` each (on the blocking pool) → `remove_cache_files` → a warning that the cache was reset (no paths, no site URLs) → `open_locked`; `Other` → `open_locked`, and on `CacheUnreadable` `remove_cache_files` then `open_locked`. Any other error is returned.
- [ ] **Step 4: Run** `cargo test -p rusty-jira-application cache_open`. Expected: pass.
- [ ] **Step 5: Commit** `Decide at start-up how to open the encrypted cache`.

### Task 6: Persistence status in the service; refuse sign-in when not saving

**Files:**
- Modify: `crates/application/src/service.rs` (field, accessors, `connect_personal_token` guard)
- Modify: `crates/domain/src/error.rs` (new variant)
- Test: `crates/application/src/service.rs` `mod tests`

**Interfaces:**
- Consumes: `Persistence`, `NotSavingReason` (Task 5).
- Produces:
  - `WorkspaceService::with_persistence(self, persistence: Persistence) -> Self` and `WorkspaceService::persistence(&self) -> &Persistence`. `bootstrap` is unchanged and defaults to `Encrypted`.
  - `JiraError::NotSavingToDisk`, user message: "Rusty Jira is not saving to disk this session, so it cannot sign in. Restart it once the system's credential store is available."

- [ ] **Step 1: Write the failing tests:** `a_service_reports_the_persistence_it_was_given`; `signing_in_is_refused_while_not_saving`: `connect_personal_token` on a `with_persistence(Persistence::NotSaving(NotSavingReason::CredentialStoreTimedOut))` service against a wiremock server returns `Err(JiraError::NotSavingToDisk)`, makes no HTTP request (`server.received_requests()` is empty) and stores no credential.
- [ ] **Step 2: Run** `cargo test -p rusty-jira-application persistence`. Expected: compile failure.
- [ ] **Step 3: Implement** the field, accessors, the error variant (with its user-message arm) and the guard as the first thing `connect_personal_token` does.
- [ ] **Step 4: Run** `cargo test --workspace --locked`. Expected: pass.
- [ ] **Step 5: Commit** `Refuse to sign in while the cache is not saved to disk`.

### Task 7: Wire start-up in `desktop/src/main.rs`

**Files:**
- Modify: `crates/desktop/src/main.rs`
- Modify: `crates/application/tests/log_privacy.rs`

**Interfaces:**
- Consumes: `open_cache`, `CACHE_KEY_TIME_LIMIT`, `OpenedCache`, `with_persistence`.

- [ ] **Step 1: Write the test** in `log_privacy.rs`, following its existing capture pattern: `opening_the_cache_never_logs_its_key` runs `open_cache` for a first start and for a failed plaintext conversion with a captured subscriber; the output contains the reset warning (proving capture works) and does not contain the stored key's hex.
- [ ] **Step 2: Run** `cargo test -p rusty-jira-application --test log_privacy`. Expected: it passes only if nothing logs the key; if the reset warning is missing, fix the capture before moving on.
- [ ] **Step 3: Replace** `SqliteStorage::open_file(&db_path)` in `main.rs` with `tokio_rt.block_on(open_cache(&db_path, credentials.clone(), CACHE_KEY_TIME_LIMIT))`, creating `credentials` first. Keep today's `AlreadyRunning` and exit-code handling. Log the persistence at `info`, or at `warn` with the reason's `describe()` when not saving. Pass it to the service with `with_persistence`.
- [ ] **Step 4: Run** `cargo test -p rusty-jira-desktop` and `cargo test --workspace --locked`. Expected: pass. Then launch `cargo run -p rusty-jira-desktop` once on macOS with a 0.1.0 cache in place: the window opens, the demo works, saved sites are still listed, and `cache.db` no longer starts with `SQLite format 3`.
- [ ] **Step 5: Commit** `Read the cache key before the window opens`.

### Task 8: Show the not-saving state, and update Help

**Files:**
- Modify: `crates/ui/src/workspace/status_bar.rs`, `crates/ui/src/workspace.rs` (`render_status_bar`, the sign-in error path), `crates/ui/src/help.rs`
- Test: `crates/ui/src/workspace.rs` `mod tests`, `crates/ui/src/help.rs` tests

**Interfaces:**
- Consumes: `WorkspaceService::persistence`, `NotSavingReason::describe`, `JiraError::NotSavingToDisk`.

- [ ] **Step 1: Write the failing tests:**
  - `the_status_bar_says_when_nothing_is_saved_to_disk`: a `WorkspaceView` over a `NotSaving(CredentialStoreUnavailable)` demo service renders an element with the text `Not saving to disk`; one over an `Encrypted` service does not.
  - `signing_in_while_not_saving_shows_why`: `connect_jira_from_settings` on a not-saving service ends with `error_banner` containing "not saving to disk".
  - In `help.rs`, replace `what_is_kept_says_the_cache_is_unencrypted_and_metadata_only_is_the_default` with `what_is_kept_says_the_cache_is_encrypted_and_metadata_only_is_the_default`: no line contains "unencrypted" or "not encrypted"; a line mentions the credential store; a line explains "Not saving to disk"; the Metadata only line still says it is the default.
- [ ] **Step 2: Run** `cargo test -p rusty-jira-ui not_saving`, then the Help test by name. Expected: FAIL.
- [ ] **Step 3: Implement** the indicator in `status_bar.rs` (text label, and a tooltip with `describe()` plus "Nothing is kept after you quit."), rendered from `render_status_bar` through a helper rather than inline (stack headroom, see `stack_headroom_tests.rs`), and the Help lines.
- [ ] **Step 4: Run** `cargo test -p rusty-jira-ui`, the stack headroom test included. Expected: pass.
- [ ] **Step 5: Commit** `Show when the cache is not saved to disk, and say the cache is encrypted`.

### Task 9: Records and documentation

**Files:**
- Modify: `docs/adr/ADR-004-sqlite-fts5-and-cache-policy.md` (new "Decision update: encryption at rest (2026-12-17)" section; replace "This does not meet the encryption requirement in the consequences above." in the 2026-12-07 update with a pointer to it)
- Modify: `CLAUDE.md` (the start-up and `desktop/src/main.rs` bullets; the Storage bullet: `open_file` takes a key, tests use `test_database_key()` and the `test-support` feature)
- Modify: `CHANGELOG.md` (Unreleased: encrypted cache, conversion, not-saving state, CI)
- Modify: `src/docs/modules/ROOT/pages/offline-and-storage.adoc`, `src/docs/modules/developer/pages/storage-and-search.adoc`, `src/docs/modules/developer/pages/building-and-releasing.adoc`, `src/docs/modules/crates/pages/rusty-jira-storage.adoc`

- [ ] **Step 1:** Write the ADR-004 update from the spec's Records section (every item listed there, the accepted gap included), linking `docs/design/2026-12-17-encrypted-cache-design.md`.
- [ ] **Step 2:** Update `CLAUDE.md` and `CHANGELOG.md`.
- [ ] **Step 3:** Update the four Antora pages with the asciidoc-antora-writer agent, giving it the spec and the ADR update as sources.
- [ ] **Step 4: Run** `gradle25w antora` (expected: "Site generation complete!" and no warnings) and `python3 -m unittest discover -s packaging -p 'test_*.py'` (expected: pass; it checks British spelling and nav targets).
- [ ] **Step 5: Run every quality gate** in Global Constraints. Expected: all pass. Note any that cannot run locally (such as the Windows build) for the PR description; CI from Task 1 covers them.
- [ ] **Step 6: Commit** `Record encryption at rest in ADR-004 and the documentation`.
