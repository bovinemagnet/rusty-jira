# Rusty Jira

A fast, keyboard-first native Rust desktop Jira Cloud client built with Zed's **GPUI**, **Jira Cloud REST API v3**, **SQLite FTS5**, and optional **Atlassian Rovo MCP** support.

## Architecture

Modular Cargo workspace implementing [docs/prd/rusty-jira-prd.md](docs/prd/rusty-jira-prd.md):

- `crates/desktop`: Binary entry point (`rusty-jira`), GPUI + Tokio composition root.
- `crates/ui`: Three-pane GPUI workspace (collapsible sidebar, virtualised ticket list, multi-tab issue inspector, quick lookup `Ctrl/Cmd+K`, FTS5/Live content search `Ctrl/Cmd+Shift+F`, Settings modal, lossless ADF renderer).
- `crates/application`: Use-case orchestration, conflict detection, draft retention, offline gating, and seeded local demo workspace.
- `crates/jira-cloud`: Jira Cloud REST API v3 client (`POST /search/jql` cursor pagination, dynamic transitions/fields, strict HTTPS & redirect safety, jittered read retries honoring `Retry-After`).
- `crates/storage`: Tenant-partitioned `(account_id, site_id)` SQLite + FTS5 persistence with policy modes (`Disabled`, `MetadataOnly`, `FullSelectedProjects`) and full sign-out purge.
- `crates/search`: Quick lookup with server fallback, FTS5 query sanitization for technical identifiers, BM25 ranking with field boosts, and JQL builder/escaping.
- `crates/sync`: Incremental sync with overlapping timestamp windows, paginated comment backfill, and complete-scan reconciliation.
- `crates/adf`: Lossless Atlassian Document Format parser, safe rendering model, URL sanitizer, and plain-text extractor.
- `crates/credentials`: OS keyring credential storage abstraction (`keyring` + `secrecy`/`zeroize`), failing closed if unavailable.
- `crates/mcp-client`: Optional feature-gated (`--features mcp`) Atlassian Rovo MCP trust boundary (read-only default, tool allowlist, prompt-injection framing, explicit write confirmation gate).
- `docs/adr/`: ADR-001 through ADR-008.

## Running & Testing

```bash
# Run all unit & integration tests
cargo test --workspace

# Launch the native GPUI desktop application (boots into seeded Demo mode; configure Jira Cloud in Settings)
cargo run -p rusty-jira-desktop

# Build with optional Rovo MCP feature enabled
cargo check --workspace --all-features

# Lint & formatting
cargo fmt --check
cargo clippy --workspace --all-targets
```

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl/Cmd+K` | Global quick lookup |
| `Ctrl/Cmd+Shift+F` | Content search (SQLite FTS5 & Live JQL) |
| `Ctrl/Cmd+F` | Filter loaded ticket list |
| `Up` / `Down` / `Enter` | Navigate & open focused issue |
| `Ctrl/Cmd+W` | Close active ticket tab (warns on unsaved edits) |
| `Ctrl/Cmd+S` | Save active issue edits |
| `Ctrl/Cmd+Shift+C` | Copy issue key & link |
| `Ctrl/Cmd+B` | Toggle sidebar |
| `Ctrl/Cmd+R` | Sync active project |
| `Ctrl/Cmd+,` | Open Settings |
| `Ctrl/Cmd+Q` | Quit, asking first if a tab has unsaved edits (Windows uses `Alt+F4`) |
| `Esc` | Dismiss modal / overlay |
