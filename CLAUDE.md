# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

@AGENTS.md

AGENTS.md (imported above) holds the mission, engineering rules, security constraints and quality gates. This file adds commands and the architecture as it is actually implemented. Product requirements live in `docs/prd/rusty-jira-prd.md`; design decisions are recorded in `docs/adr/ADR-001` to `ADR-013`.

## Commands

Rust workspace (edition 2024, Rust 1.100.0 pinned in `rust-toolchain.toml`). Package names are `rusty-jira-<crate dir>`; the binary is `rusty-jira`.

```sh
cargo run -p rusty-jira-desktop                      # launch GPUI app (boots into seeded Demo workspace)
cargo test --workspace --locked                      # all tests
cargo test -p rusty-jira-storage                     # one crate
cargo test -p rusty-jira-storage <test_name_substr>  # one test
cargo test -p rusty-jira-application --test integration_e2e   # end-to-end integration tests
cargo check --workspace --all-features               # include optional `mcp` feature (rmcp)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo deny check                                     # licence/advisory policy in deny.toml
```

Workspace lints: `unsafe_code = "forbid"`; clippy `unwrap_used`/`expect_used` warn (so they fail under `-D warnings`). UI-independent crates (`domain`, `adf`, `storage`, `search`, `sync`, `jira-cloud`, `credentials`) can be built and tested without GPUI; `ui` and `desktop` pull in the pinned `gpui-pre`/`gpui-component` stack, which needs the Linux system packages listed in ADR-001's AdocFoundry reference.

## Architecture as implemented

Where this differs from the planned layering in AGENTS.md, treat it as current state, not licence to deepen the divergence.

- **Ports live in `domain`**, not `application`: `crates/domain/src/ports.rs` defines `JiraGateway` (REST v3 operations) and `SemanticSearchPort` (optional Rovo MCP). Stable ID newtypes (`IssueKey`, `AccountId`, `SiteId`, `TenantKey`, `Generation`, …) are in `domain/src/ids.rs`; `JiraError` in `domain/src/error.rs` is the shared error type across crates.
- **`application::WorkspaceService`** (`crates/application/src/service.rs`) is the single façade the UI calls. It depends directly on concrete adapters (`SqliteStorage`, `JiraCloudClient`, `SearchService`, `SyncCoordinator`, `RovoMcpAdapter`) and holds the active session (`site`, `identity`, `Arc<dyn JiraGateway>`, offline/demo flags) behind a `tokio::sync::RwLock`. Connecting with a personal token swaps the gateway; sign-out purges credentials and the tenant's cache.
- **Demo mode and start-up**: `WorkspaceService::bootstrap` is local only. It always registers a demo tenant backed by `DemoJiraGateway` (`application/src/demo.rs`, an in-memory seeded `JiraGateway`) and notes the most recently used live site, but contacts neither Jira nor the keyring. Once the window is open, `WorkspaceView` calls `restore_saved_site()` in the background. That reads the credentials, checks them against Jira within `RESTORE_TIME_LIMIT`, and returns a `StartupOutcome`: restored live, offline on the cached site (network failure with offline reads allowed), sign-in rejected, unavailable, or superseded by a site switch. Synthetic demo data is what screenshots and manual smoke tests should use.
- **`desktop/src/main.rs`** is a thin composition root: builds the multi-thread Tokio runtime, opens `SqliteStorage` at `<data_local_dir>/rusty-jira/cache.db`, creates `OsKeyringStore`, `block_on`s `WorkspaceService::bootstrap`, then starts GPUI and opens `WorkspaceView` inside a `gpui_component::Root`. If the window can't be opened, or there is no display server, it exits with status 1 (`exit_code_if_window_failed`).
- **UI async handoff** (ADR-006): `WorkspaceView` (`crates/ui/src/workspace.rs`, the bulk of the UI) holds a Tokio `Handle`. Pattern: `self.tokio.spawn(service call)` → `cx.spawn_in(window, …)` awaits the `JoinHandle` → `this.update_in(…)` applies the result. List, detail and search requests bump a `Generation` counter first and drop results whose generation no longer matches; follow this for any new cancellable request. Inside `update_in`, unwrap the joined result with `task_output`, which clears the busy state and records an error when a task fails and ignores tasks cancelled on purpose; superseded reads (never writes) are aborted via `supersede_read` slots.
- **Keyboard actions and menus**: actions are declared with `actions!` in `crates/ui/src/actions.rs`. `default_bindings()` there is the single table (keys, action, key context, description) that `register_keybindings`, the application menu (`menus.rs`, which also builds the macOS native menu bar) and the Help shortcut list (`help.rs`) are all built from. `secondary-*` = Cmd/Ctrl. Bindings sit under the `Workspace` key context, plus `left`/`right` under `HierarchyTree` and form-only keys under a dialog's own context (`NewIssue`, `LinkIssue`), so they work while typing; the `IssueList` context has no bindings. A new action needs a `default_bindings` entry if it has a shortcut, a menu item in `menus.rs` or an entry in its `NOT_IN_MENUS` list (the `every_*_action_is_in_a_menu` tests enforce this), and a handler in `WorkspaceView`.
- **Dialogs, menus and writes**: modal dialogs are an `ActiveOverlay` variant rendered at the end of `WorkspaceView::render`; larger ones live in `crates/ui/src/workspace/*_dialog.rs`, with their GPUI-free rules in a sibling pure module (`ui/src/new_issue.rs`, `ui/src/link_issue.rs`) so they can be unit-tested. Context menus (issue row, Hierarchy node in `workspace/hierarchy_menu.rs`) are `PopupMenu`s whose `action_context` is `home_focus()`; append new items at the end so existing keyboard tests keep working. A write passes the session and site the issue was loaded under; the service checks them with `write_session` (refusing `WrongSite` and offline), and the UI wraps it in `begin_write`/`finish_write` and calls `drop_stale_write` when the site changed meanwhile. `WorkspaceService` use cases beyond the core are split into `application/src/service/*.rs`. A write Jira does not confirm (`AmbiguousMutation`) is never resent: the service reads Jira back to find it, then reports it as made or unknown.
- **Storage**: `crates/storage/src/lib.rs` is one `SqliteStorage` type with all repositories. Every query is scoped by `TenantKey` (account + site). The only migration, `migrations/0001_initial.sql`, is embedded with `include_str!` and re-executed idempotently on each open (recorded in `schema_migrations`); WAL is enabled for file databases. Reads run on a pool of 4 read-only connections. The async `read` and `write` entry points (ADR-011) run off the Tokio workers: reads on the blocking pool behind a 4-permit semaphore, interrupted when their future is dropped, and writes in order on the `rusty-jira-db-writer` thread. Production code calls only the async repository methods (ADR-011 slice 5): an async method has the plain name and runs a private query function through `read` or `write`, and its synchronous twin, kept for tests until a clean-up removes it, is named `blocking_*` and calls the same function. Purges and evictions scrub in their own writer job (`write_and_scrub`). Writes that keep to a cache policy keep to the lower of the policy passed and the site's stored one (`policy_in_force`), so a test that caches full content must store `FullSelectedProjects` for its site. Use `SqliteStorage::open_in_memory()` in tests, and a temporary file where a held read overlaps a write.
- **ADF**: `crates/adf` keeps the original JSON for lossless round-trips, separate from the safe render model (`ui/src/adf_view.rs`) and plain-text extraction used for FTS. The round-trip fixture is `fixtures/adf/rich_architecture_ticket.json`.
- **MCP**: `mcp-client` always compiles and implements `SemanticSearchPort`; the `rmcp` dependency is behind the `mcp` feature (`cargo run -p rusty-jira-desktop --features mcp`). The adapter is disabled unless enabled in config, and even with the feature on, `semantic_search` is still a stub that returns `Unauthorized` (no OAuth session yet). See ADR-007/ADR-009.

## Testing conventions

- **Changes must be TDD** (see AGENTS.md "Testing and quality gates"): write a failing test first, confirm it fails for the expected reason, then implement until it passes. Bug fixes start with a regression test that reproduces the defect. Startup and UI wiring (key bindings, actions, component initialisation) must be covered headlessly so failures show up in `cargo test`, not at launch.
- Unit tests are `#[cfg(test)]` modules inside each crate's source files. The larger suites are sibling files included as modules: `storage/src/repository_tests.rs`, `search/src/service_tests.rs` and `sync/src/coordinator_tests.rs`.
- UI tests run headlessly through `gpui`'s `test-support` feature (`TestAppContext`/`VisualTestContext`); most live in the `tests` module of `crates/ui/src/workspace.rs` and drive a `WorkspaceView` over the seeded demo gateway.
- HTTP behaviour is tested with `wiremock` (`jira-cloud` unit tests and `application/tests/integration_e2e.rs`); credentials are tested with `InMemoryCredentialStore`; storage is tested against in-memory SQLite.
