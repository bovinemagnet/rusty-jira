# Rusty Jira

A fast, keyboard-first native Rust desktop Jira Cloud client built with Zed's **GPUI**, **Jira Cloud REST API v3**, **SQLite FTS5**, and optional **Atlassian Rovo MCP** support.

## Architecture

Modular Cargo workspace implementing [docs/prd/rusty-jira-prd.md](docs/prd/rusty-jira-prd.md):

- `crates/desktop`: Binary entry point (`rusty-jira`), GPUI + Tokio composition root.
- `crates/ui`: Three-pane GPUI workspace (icon rail with a toggleable sidebar panel, virtualised ticket list, multi-tab issue inspector, quick lookup `Ctrl/Cmd+K`, FTS5/Live content search `Ctrl/Cmd+Shift+F`, Settings modal, lossless ADF renderer).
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

## Packaging

The app id `io.github.bovinemagnet.RustyJira` names the window (Wayland app id and X11 `WM_CLASS`) and the files below, so desktops match the window to its entry and icon.

- `packaging/icons/`: `rusty-jira.png` (1024×1024), `rusty-jira-256.png` (to be installed as `share/icons/hicolor/256x256/apps/io.github.bovinemagnet.RustyJira.png`) and `rusty-jira.ico` (16–256 pixels, for Windows; `crates/desktop/build.rs` embeds it in the executable as resource 1, which GPUI uses for the window icon and Explorer for the file icon).
- `packaging/linux/`: the desktop entry and AppStream metainfo.
- `packaging/macos/Info.plist`: the app bundle's property list. There is no bundle script yet: building the bundle means substituting `@VERSION@` and making `RustyJira.icns` from `rusty-jira.png` on macOS with `sips` and `iconutil`.

The icons are generated from the design master `docs/design/icons/app_icon_1.png` with ImageMagick 7; regenerate them with `packaging/icons/build-icons.sh`.

## Releasing

The version is set once, in `[workspace.package]` in `Cargo.toml`; the HTTP user agent follows it, and a test checks that the newest `<release>` in the AppStream metadata matches it. Record each release in `CHANGELOG.md`. For 0.0.1:

```bash
# 1. Run the quality gates (see CHANGELOG.md for the known `cargo deny check` findings)
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# 2. Bring main up to date, then tag the release
git switch main && git merge --ff-only initial && git push origin main
git tag -a v0.0.1 -m "Rusty Jira 0.0.1"
git push origin v0.0.1

# 3. Build the release binary and package it with the files described under Packaging
cargo build --release -p rusty-jira-desktop --locked
tar -czf rusty-jira-0.0.1-linux-x86_64.tar.gz LICENSE README.md CHANGELOG.md \
  -C target/release rusty-jira -C ../../packaging linux icons
# macOS only: fill in the bundle version (then make RustyJira.icns as described above)
sed 's/@VERSION@/0.0.1/g' packaging/macos/Info.plist > Info.plist

# 4. Publish the GitHub release with this version's changelog entry as its notes
awk '/^## \[0.0.1\]/{f=1; next} /^## \[|^\[0.0.1\]:/{f=0} f' CHANGELOG.md > release-notes.md
gh release create v0.0.1 --title "Rusty Jira 0.0.1" --notes-file release-notes.md \
  rusty-jira-0.0.1-linux-x86_64.tar.gz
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
| `Ctrl/Cmd+B` | Show or hide the sidebar panel (the icon rail stays) |
| `Ctrl/Cmd+R` | Sync active project |
| `Ctrl/Cmd+,` | Open Settings |
| `F1` / `Ctrl/Cmd+/` | Help on connecting to Jira Cloud |
| `Shift+F10` / `Menu` | Context menu for the selected issue row (Open, Open in Hierarchy, Copy link); right-click opens it too |
| `Ctrl/Cmd+Q` | Quit, asking first if a tab has unsaved edits (Windows uses `Alt+F4`) |
| `Esc` | Dismiss modal / overlay |

Every command is also in the application menu: the button at the left of the title bar opens File, Edit, View, Go and Help, and each item shows its shortcut. Help › Keyboard shortcuts lists the shortcuts in the app, built from the same key-binding table.

In Settings, `Verify` checks the site address, email and API token without connecting or storing anything: it shows who you are signed in as, how many projects you can see, and which of the permissions Rusty Jira uses (browse projects, create, edit, transition and assign issues, add comments) your account holds in at least one project.

## Licence

Rusty Jira is licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the full text.
