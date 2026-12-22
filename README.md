# Rusty Jira

[![CI](https://github.com/bovinemagnet/rusty-jira/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/bovinemagnet/rusty-jira/actions/workflows/ci.yml)
[![Docs](https://github.com/bovinemagnet/rusty-jira/actions/workflows/docs.yml/badge.svg?branch=main)](https://bovinemagnet.github.io/rusty-jira/)
[![Release](https://img.shields.io/github/v/release/bovinemagnet/rusty-jira?color=2f81f7)](https://github.com/bovinemagnet/rusty-jira/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.100%20%C2%B7%202024-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![GPUI](https://img.shields.io/badge/UI-GPUI-c4642d)](https://www.gpui.rs/)
[![Jira Cloud](https://img.shields.io/badge/Jira-Cloud-0052cc)](https://developer.atlassian.com/cloud/jira/platform/rest/v3/intro/)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-3b3b3b)](#installing)
[![unsafe: forbidden](https://img.shields.io/badge/unsafe-forbidden-2ea043)](Cargo.toml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-2ea043)](LICENSE)

A fast, keyboard-first native Rust desktop Jira Cloud client built with Zed's **GPUI**, **Jira Cloud REST API v3**, **SQLite FTS5**, and optional **Atlassian Rovo MCP** support.

The user and developer guides are at [bovinemagnet.github.io/rusty-jira](https://bovinemagnet.github.io/rusty-jira/).

## Installing

- **macOS with Homebrew** (Apple silicon, macOS 13 or later; from release 0.1.0, the first with the DMG the cask needs, [#176](https://github.com/bovinemagnet/rusty-jira/issues/176)): `brew install --cask bovinemagnet/tap/rusty-jira` installs `Rusty Jira.app` into `/Applications` from the release's DMG, using [the tap](https://github.com/bovinemagnet/homebrew-tap). `brew upgrade --cask rusty-jira` updates it once the tap has the new release, and `brew uninstall --cask rusty-jira` removes it; adding `--zap` also removes the local cache, but not the API token, which stays in the keychain until you sign out.
- **Any platform**: download the package for your platform from [the releases](https://github.com/bovinemagnet/rusty-jira/releases); see [Releasing](#releasing) for what each holds.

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
- `docs/adr/`: The architecture decision records.

## Running & Testing

```bash
# Run all unit & integration tests
cargo test --workspace

# Launch the native GPUI desktop application (opens the seeded Demo workspace, then reconnects
# to the last Jira Cloud site used in the background; configure Jira Cloud in Settings)
cargo run -p rusty-jira-desktop

# Build with optional Rovo MCP feature enabled
cargo check --workspace --all-features

# Lint & formatting
cargo fmt --check
cargo clippy --workspace --all-targets
```

## Local data

Rusty Jira keeps a SQLite cache, `cache.db`, in a `rusty-jira` folder in the platform's local data directory (for example `~/.local/share/rusty-jira` on Linux). If that directory cannot be found, the app exits with an error rather than keeping the cache anywhere else. API tokens are never stored there; they live in the operating system's credential store.

- **The cache is encrypted on disk** ([#35](https://github.com/bovinemagnet/rusty-jira/issues/35)) with a key kept in the system's credential store.
- The default cache policy is `MetadataOnly`: projects and issue details such as summary, status and assignee, without descriptions, comments or custom fields. Choosing `FullSelectedProjects` in Settings stores descriptions, comments and their search index in the encrypted cache. Sites that already had a policy keep it.
- On Linux and macOS the folder is readable only by your user account (`0700`) and the database files only by you (`0600`).
- New issue drafts are kept there too, one per project, until Jira confirms the issue; none are kept under `Disabled`.
- Preferences such as the theme, layout and the last view are kept for each site and account. On start, the app reopens the view last shown for that site: a project's list with the same preset (All issues, In progress or Open bugs), its Releases or Hierarchy, My Work, or a saved view, with that project expanded in the sidebar. If the project or saved view is no longer there, it opens the first project instead. Recent, Favourites and typed JQL queries are not reopened; the view before them is. The issue tabs open at the end come back too; see [Issue tabs](#issue-tabs). Signing out clears them.
- Notifications are kept in the same database for each site and account: the issue key and summary, what changed, who changed it and when, never comment or description text. With the cache policy `Disabled` they are kept in memory only.
- Deleted content is overwritten (`secure_delete`), and temporary tables stay in memory. Signing out, or lowering the cache policy, also rebuilds the database file and empties its write-ahead log, so purged content does not stay on disk.

## Packaging

The app id `io.github.bovinemagnet.RustyJira` names the window (Wayland app id and X11 `WM_CLASS`) and the files below, so desktops match the window to its entry and icon.

- `packaging/icons/`: `rusty-jira.png` (1024×1024), `rusty-jira-256.png` (to be installed as `share/icons/hicolor/256x256/apps/io.github.bovinemagnet.RustyJira.png`) and `rusty-jira.ico` (16–256 pixels, for Windows; `crates/desktop/build.rs` embeds it in the executable as resource 1, which GPUI uses for the window icon and Explorer for the file icon).
- `packaging/linux/`: the desktop entry and AppStream metainfo.
- `packaging/macos/`: the app bundle's property list, `Info.plist`, and `bundle.sh`, which builds `Rusty Jira.app` and its DMG from a release binary: `packaging/macos/bundle.sh target/release/rusty-jira X.Y.Z <output-dir>`. With the Developer ID variables described in the script it signs, notarises and staples both; without them it signs ad hoc. Its tests, and the release workflow's, run with `python3 -m unittest discover -s packaging -p 'test_*.py'`.

The icons are generated from the design master `docs/design/icons/app_icon_1.png` with ImageMagick 7; regenerate them with `packaging/icons/build-icons.sh`.

## Releasing

The version is set once, in `[workspace.package]` in `Cargo.toml`; the HTTP user agent follows it, and a test checks that the newest `<release>` in the AppStream metadata matches it. Record each release in `CHANGELOG.md` under a `## [X.Y.Z] - YYYY-MM-DD` heading.

Pushing a tag `vX.Y.Z` runs `.github/workflows/release.yml`, which:

1. fails before building if the tag does not match the version in `Cargo.toml`, or if `CHANGELOG.md` has no entry for it;
2. builds the release binary for Linux x86_64, macOS on Apple silicon and Windows x86_64;
3. once all three have built, publishes a GitHub release with that version's changelog entry as its notes, the packages below and a `SHA256SUMS` file.

| Package | Contents |
| --- | --- |
| `rusty-jira-X.Y.Z-linux-x86_64.tar.gz` | `rusty-jira`, `LICENSE`, `THIRD-PARTY-LICENSES.txt`, `README.md`, `CHANGELOG.md`, and the `linux/` and `icons/` files described under Packaging |
| `rusty-jira-X.Y.Z-macos-aarch64.dmg` | `Rusty Jira.app`, for Apple silicon, made by `packaging/macos/bundle.sh` |
| `rusty-jira-X.Y.Z-windows-x86_64.zip` | `rusty-jira.exe` (with its icon embedded), `LICENSE`, `THIRD-PARTY-LICENSES.txt`, `README.md`, `CHANGELOG.md` |

The macOS app is signed with a Developer ID, notarised and stapled when the repository has the `APPLE_CERTIFICATE` (a base64 `.p12`), `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD` secrets; the run's summary says which. Without them the app is signed ad hoc, and macOS blocks it once downloaded until the quarantine is cleared with `xattr -dr com.apple.quarantine "/Applications/Rusty Jira.app"`. The Linux and Windows binaries are not signed; Windows SmartScreen may warn before the first run.

A pull request that changes the workflow builds all three packages without publishing anything, so the workflow is tested before a tag relies on it.

```bash
# 1. Run the quality gates
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check

# 2. Tag the release on main and push the tag; the workflow does the rest
git switch main && git pull --ff-only
git tag -a vX.Y.Z -m "Rusty Jira X.Y.Z"
git push origin vX.Y.Z
```

Once the release is published, update the Homebrew cask in [`bovinemagnet/homebrew-tap`](https://github.com/bovinemagnet/homebrew-tap): set `version` and `sha256` in `Casks/rusty-jira.rb`, taking the `sha256` from the DMG's line in the release's `SHA256SUMS`, check the cask, then merge the change.

```bash
brew style --cask bovinemagnet/tap/rusty-jira
brew audit --cask --online bovinemagnet/tap/rusty-jira
```

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl/Cmd+Shift+P` | Command palette: type words from any menu command, such as "new issue", choose with `Up` / `Down` and run it with `Enter` (also View › Command palette…) |
| `Ctrl/Cmd+K` | Global quick lookup |
| `Ctrl/Cmd+Shift+F` | Content search (SQLite FTS5 & Live JQL) |
| `Ctrl/Cmd+N` | New issue in the project on screen (also File › New issue…, or right-click a project in the sidebar). In the form, `Tab` / `Shift+Tab` move between fields, `Left` / `Right` choose a value in a choice field, `Ctrl/Cmd+Alt+Up` / `Down` change the type, `Ctrl/Cmd+Alt+Left` / `Right` the priority, and `Ctrl/Cmd+Enter` creates it |
| `Ctrl/Cmd+Shift+N` | Notifications; in the panel, `Up` / `Down` move, `Enter` opens the issue and `R` marks it read or unread |
| `Ctrl/Cmd+F` | Filter loaded ticket list |
| `Up` / `Down` / `Enter` | Navigate & open focused issue |
| `Ctrl/Cmd+W` | Close active ticket tab (warns on unsaved edits) |
| `Ctrl/Cmd+Shift+W` | Close all issue tabs, asking once first about any with unsaved edits (also View › Close all tabs) |
| `Ctrl/Cmd+S` | Save active issue edits |
| `Ctrl/Cmd+Shift+C` | Copy issue key & link |
| `Ctrl/Cmd+Shift+O` | Open the issue in Jira, in your browser (also Go › Open in Jira): the issue of the row or tab menu that is open, on Hierarchy the selected node's, or else the active tab's |
| `Ctrl/Cmd` + click | On an issue row, an issue tab or the issue panel's key: open that issue in Jira |
| `Ctrl/Cmd+B` | Show or hide the sidebar panel (the icon rail stays) |
| `Ctrl/Cmd+Alt+=` / `Ctrl/Cmd+Alt+-` | Widen or narrow the issue panel, Release Detail or Hierarchy tree |
| `Ctrl/Cmd+D` | Add the open issue to your favourites, or remove it (also Edit › Add or remove favourite) |
| `Ctrl/Cmd+R` | Sync active project |
| `Ctrl/Cmd+Shift+R` | Full resync of the active project: list projects again, re-read every issue and drop what Jira no longer has |
| `Ctrl/Cmd+,` | Open Settings |
| `F1` / `Ctrl/Cmd+/` | Help on connecting to Jira Cloud |
| `Shift+F10` / `Menu` | Context menu for the selected issue row (Open, Open in Hierarchy, Copy link, Link issue…, Open in Jira), on Hierarchy for the selected node (New child issue… or Add sub-issue…, Open, Link issue…), or on the sidebar's projects for the highlighted project (New issue…); right-click opens it too |
| `Tab` / `Shift+Tab` | On Hierarchy: move from the tree to the graph and back. For an issue that is not an epic the graph shows how it is connected, and `Up` / `Down` / `Left` / `Right` move between its cards by where they are; for an epic they step through its links under the graph. `Enter` opens the card's or link's issue in a tab and `Shift+F10` opens its node menu |
| `Ctrl/Cmd+Shift+E` | Focus the sidebar's projects (also Go › Projects): `Up` / `Down` move, `Enter` opens the project, `Shift+F10` opens its menu and `Esc` goes back |
| `Ctrl/Cmd+=` / `Ctrl/Cmd+-` | On Releases: zoom the timeline in or out (Year, Quarter, Month) |
| `Ctrl/Cmd+0` | On Releases: fit the timeline to every release |
| `Ctrl/Cmd+9` | On Releases: zoom the timeline to the selected release |
| `Left` / `Right` | On Releases: show earlier or later dates on a zoomed timeline |
| `Ctrl/Cmd+Shift+T` | On Releases: Focus timeline, hiding the Release Detail pane to give the timeline its width |
| `Ctrl/Cmd+Q` | Quit, asking first if a tab has unsaved edits (Windows uses `Alt+F4`) |
| `Esc` | Dismiss modal / overlay |

Every command is also in the application menu: the button at the left of the title bar opens File, Edit, View, Go and Help, and each item shows its shortcut. Help › Keyboard shortcuts lists the shortcuts in the app, built from the same key-binding table.

### Issue tabs

The issue tabs open when the app closes come back on the next start, in the same order and with the same tab active. Only the active tab's issue is loaded at start; each other tab loads when you first choose it. Up to 20 tabs are kept, the oldest opened dropped first, though never the active one. A tab whose issue was deleted or is no longer shown to you, or that is not cached while offline, is dropped, and one notice says how many were. When Jira cannot be read at start, the tabs it could not check are kept, and one whose issue turns out to be gone is dropped quietly when first chosen. Each site, and the demo workspace, keeps its own tabs, and signing out clears them. Unsaved edits are not kept between sessions.

When more tabs are open than the issue panel shows, the tab strip scrolls sideways, with the mouse wheel or trackpad, and it scrolls by itself to show the active tab whenever you choose or open one. Widening the issue panel shows more tabs at once.

Right-click a tab for **Close tab**, **Close other tabs**, **Close tabs to the left**, **Close tabs to the right** and **Close all tabs**. From the keyboard, use Go › Tabs to focus the tab strip, then `Shift+F10` or the Menu key opens the active tab's menu. When tabs being closed have unsaved edits or a typed comment, one question names them all and offers **Close all**, **Keep unsaved tabs open** or **Cancel**. A save, comment or transition still being sent for a closed tab is not cancelled.

The same menu has:

- **Pin tab** / **Unpin tab**: a pinned tab shows a pin and stays open when you close other tabs, or those to the left or right. **Close tab** and **Close all tabs** still close it. Pins are kept between sessions, and when more than 20 tabs are open, pinned ones are the last to be dropped.
- **Open in Jira**, described below, and **Open in Hierarchy**.
- **Reveal in issue list**: selects the issue's row in the list on screen, clearing the filter box if it hides the row, or else lists all the issues of its project and selects it there. If it is not among those loaded, a message says so.
- **Copy key**, **Copy link** and **Copy key and summary**.

### Opening issues in Jira

**Open in Jira** on an issue row's menu or a tab's menu, or on a right-click of the issue panel's **Open in Jira ↗** button, lists the Jira pages the issue leads to: the issue, its parent if it has one, its project and, under **Board**, its project's boards. From the keyboard, `Enter` opens a submenu. Clicking the button itself opens the issue.

The boards are read from Jira Software when you first open **Board**, and kept for that project until you sync or change site. If they cannot be read, for example offline or without access to Jira Software, the submenu says why, and opening it again tries again.

Only `https` pages of the connected site are opened. The demo workspace has no Jira site, so there the menu items are disabled and the buttons say why. Offline, pages can still be opened, as your browser makes its own request.

### Layout

The projects sidebar and each screen's side pane (the issue panel, Release Detail and the Hierarchy tree) can be resized by dragging the divider at their edge; double-clicking a divider restores that pane's default width. View › Widen sidebar, Narrow sidebar, Widen side pane and Narrow side pane do the same from the keyboard, and View › Reset layout restores every default. The sidebar is the same width on every screen, and each side pane keeps its own. Widths are kept within each pane's limits, the pane between them gives way first when the window narrows, and they are saved for each site and account.

The issue list's KEY, STATUS and UPD. columns can be resized too, by dragging the handle at the edge of their heading that faces SUMMARY; dragging a handle never sorts the list, and double-clicking it restores the column's default width. View › Widen and Narrow key column, status column and updated column do the same from the keyboard, and View › Reset layout restores the columns as well. SUMMARY takes the width left over, and the type, priority and assignee icons keep their width. Each column stays within its limits, and when the list is too narrow, STATUS gives way first, then KEY and then UPD., before SUMMARY goes below its minimum. Column widths are saved with the pane widths.

Settings › Layout changes how the panes and columns behave:

- **Sidebar width:** *Same on every screen* (the default) or *Per screen*, where Issues, Releases and Hierarchy each keep their own sidebar width. Switching back to one width keeps the width on screen.
- **Remember pane and column widths between sessions:** on by default. When off, every start uses the default layout and resizing is not saved.
- **Collapse panes and columns dragged past their minimum:** off by default. When on, a pane dragged past its minimum width, or narrowed from the keyboard when already at its minimum, collapses to its divider. Double-click the divider, drag it back out or use View › Reset layout to open it again; `Ctrl/Cmd+B` also reopens the sidebar. A column is hidden the same way, leaving its handle, and comes back the same ways. Turning the option off opens every collapsed pane and column.

### Zebra stripes

Long lists shade every other row, so that a row is easier to follow across: the issue list in every view, the releases and a release's issues, the Hierarchy tree, and content search results. Stripes go by a row's place in the list, so they still alternate after filtering, sorting or loading more, and a selected row keeps its own colour. Settings › Appearance › **Zebra stripes in long lists** turns them *Off*, or makes them *Subtle* (the default) or *Strong*. The choice is saved for each site and account.

### New and updated issues

An issue created since you first viewed a list stands out there, with a light blue-green row and a **NEW** marker beside its summary, until you open it. Each project's list, My Work, Favourites and each saved view keep their own time, so the first time you view a list nothing in it is new. An issue you have opened stands out again, with a light amber row and an **UPDATED** marker, once someone else changes its status, assignee, priority, summary, description, resolution, fix versions or due date, or comments on it. Your own changes do not count, nor do others, such as to its rank, labels or logged work.

Opening an issue from anywhere, such as quick lookup or a notification, clears it in every list. An issue the app shows by itself, such as the first one in the list when no tab is open, stays highlighted until you open it yourself. **Mark all as seen**, above the list while anything in it is highlighted and in the View menu, clears the list shown and leaves the others as they are. A typed JQL query highlights nothing.

Jira's lists do not say who changed an issue, or how. So once a list is shown, Rusty Jira asks Jira for the latest changes and comments of the issues in it that you have opened and that changed since: one request for up to 50 issues, and one more for each with many comments. Until Jira answers, an issue is not marked. Offline, only what was found before is shown.

Settings › Appearance turns the highlighting of new and of updated issues off separately, shows it as a *Tint and marker* (the default), *Marker only* or *Tint only*, and can also clear it 7 or 30 days after the issue was created or changed. The settings, and what you have seen, are kept for each site and account and removed when you sign out. Under the `Disabled` cache policy what you have seen is kept only until you close the app or change site.

### Filtering by assignee

The **Assignee** chip beside Status and Type narrows a project's issue list, on All issues, In progress and Open bugs alike. Choosing it steps through `Assignee` (anyone), `Assignee: Me`, the issues assigned to you, and `Assignee: Unassigned`, those assigned to nobody. From the keyboard, View › Assigned to me and View › Unassigned issues turn each one on, or off again. Resolved issues are listed too. The filter works together with the view, the Status and Type chips and the sort, and the list is read again from its first page, keeping the selected issue if it is still listed. It stays on when you open another project, until you turn it off or close the app. Offline, the cached issues are filtered by the account you last signed in with. It applies to project lists only: My Work already lists your own issues, and saved views and typed JQL use their own query.

### Sorting the issue list

Choose a column heading to sort a project's issue list or My Work by that column; choose it again to reverse the order. KEY, SUMMARY, the type (**T**), STATUS and the assignee (**A**) start ascending, and the priority (**P**) and UPD. descending, with the highest and the newest first. Jira decides how each column orders: status, priority and type follow its site's settings rather than their names. The sorted heading shows ▲ or ▼, and each heading's tooltip says how it sorts. The list is read again from Jira in the new order, keeping the selected issue, and later pages continue in that order. Ties are broken by the issue key. From the keyboard, use View › Sort by key, type, summary, status, priority, assignee or updated; choosing the sorted column again reverses it. The **Sort** button on a project list steps through Updated, Priority and Key, and shows the heading's sort when one is chosen.

The cache does not have those settings, so offline the status, priority and type headings are unavailable, and a list sorted by one of them is listed by updated, newest first, with a message. Offline, assignees are sorted by name with unassigned issues last.

Saved views and typed JQL queries open in their own order, the query's `ORDER BY`. A heading sorts them by replacing that `ORDER BY` (only a trailing one, outside quotes and brackets), and the JQL bar shows the query as read; the view as saved is unchanged unless you save it again. When the `ORDER BY` cannot be found safely, as when a quote or bracket is left open, or Jira does not accept the query in the new order, the list keeps its own order and says why. Recent and Favourites are kept on this device, so they are sorted here by key, summary, assignee or updated; status, priority and type need Jira's site settings. View › Sort by own order puts a saved view, typed query, Recent or Favourites back in its own order. Project lists and My Work have no order of their own.

Settings › Issue list changes how lists are sorted:

- **Remember list sort:** *Per view* (the default) reopens each project, My Work, saved view, Recent and Favourites in the sort last chosen for it, including after a restart. *One sort for all lists* uses the last sort chosen on any list for every list. *Don't remember* opens every list in its default order, and forgets the sorts kept so far. Typed JQL queries always open in their own order.
- **Column sort in saved views and custom JQL:** *Replace the view's order* (the default) lets the headings sort them as above. *Keep the view's own order* leaves their `ORDER BY` alone, and their headings say so.

### Favourites

#### Favourite projects

The sidebar lists favourite projects under **Favourites**, above **Projects**, where every project keeps its place by name and a favourite is marked with ★. Right-click a project, in either list, and choose **Add to favourites** or **Remove from favourites** (from the keyboard, press `Ctrl/Cmd+Shift+E`, move to the project and press `Shift+F10`). These favourites are kept on this device for each site and account, and signing out clears them. Under the `Disabled` cache policy no project is stored, so none can be kept as a favourite.

Projects you starred in Jira are listed under Favourites too, marked **Jira**. Jira's REST API can read a star but not change one, so the menu says to change it in Jira. Stars are read again at start-up and on each sync: `Ctrl/Cmd+R` reads the project list without removing any project, and a full resync also removes projects Jira no longer lists. With no last view to reopen, start-up opens the first favourite.

#### Favourite issues

Mark an issue as a favourite from its row's menu (right-click, or `Shift+F10` on the selected row), with the issue panel's **Favourite** button, or with `Ctrl/Cmd+D` for the open issue. The same action removes it again. Jira has no issue favourites, so these are kept on this device only, for each site and account; they work offline and signing out clears them. The demo workspace starts with two.

My Work › Favourites lists them, the latest marked first, and the sidebar counts them. Removing one there drops its row at once and selects the next; its tab stays open, so it can be marked again. Cached issues are listed from the cache and the rest are read from Jira; when Jira cannot be read, the cached copies are listed and marked as cached. A favourite that cannot be listed is named under **Not available**, with the reason:

- **Jira did not return it:** it may have been deleted or moved, or you can no longer see it. Remove it with its **Remove** button, or remove all of these with Edit › Remove favourites Jira no longer has.
- **Not cached, and it could not be read from Jira:** for example offline. It is kept, and listed again once Jira can be read.

At most the first 100 favourites are listed. Jira refuses a search that names an issue it no longer has, so while one such favourite is not cached, the other favourites that are not cached are listed as not read too; removing it lets them be read.

### New issues

Right-click a project in the sidebar and choose **New issue…** (from the keyboard, press `Ctrl/Cmd+Shift+E`, move to the project and press `Shift+F10`), or press `Ctrl/Cmd+N` for the project on screen. The form offers the project's issue types except sub-tasks, and asks for the summary and description, plus the priority and labels when the type has them. It also asks for any other required field it can set; a required field it cannot set yet, such as a user picker, is named instead. Missing fields, and Jira's own field errors, are shown against the fields. The new issue opens in a tab.

In Hierarchy, right-click an epic and choose **New child issue…**, or a story or task and choose **Add sub-issue…** (or press `Shift+F10` on the selected node). The form shows the parent and offers only the types Jira allows one level down: standard types under an epic, sub-tasks under a standard issue. The new issue is selected under its parent, and stays there while Jira's search catches up.

To link issues, choose **Link issue…** on an issue row's menu or a Hierarchy node's menu. Pick the relation with `Ctrl/Cmd+Alt+Up` / `Down` (each link type is offered both ways, such as "blocks" and "is blocked by"), type the other issue's key or words from its summary, choose it with `Up` / `Down` and `Enter`, and press `Ctrl/Cmd+Enter`. The inspector then shows the link. Offline, or without the Link Issues permission, the item is disabled and says why. If Jira does not answer whether it made the link, Rusty Jira reads the issue instead of sending it again.

`Esc` closes the form and keeps what you typed as that project's draft, which the form shows next time. Offline, or without permission to create issues in the project, the form says why nothing can be created. If Jira does not answer whether it created the issue, Rusty Jira does not send it again: it looks for the issue among your recent ones in the project, and if it is not there yet, says so and keeps the draft. See [ADR-013](docs/adr/ADR-013-creating-issues.md).

### Notifications

The bell in the rail counts the unread notifications: what others changed on issues you are assigned to, reported or watch. It, Go › Notifications and `Ctrl/Cmd+Shift+N` open a panel listing them unread first, then newest first, with the unread marked *New*, or *Updated* when there has been more activity since you read them. Chips filter it by kind (assigned, unassigned, mentioned, commented, created, status changed, updated), and Mark all as read clears the badge.

Rusty Jira checks Jira in the background, every minute by default; Settings › Notifications offers 30 seconds to 5 minutes. A quiet site costs one search a minute, plus two or three requests for each issue that changed. The first check on a site only marks where checking starts, so no old activity appears, and after 24 hours without a complete check (the device asleep, say), older activity is not reported. After a failure or a rate limit, checks back off, and the panel says so. There are no checks offline, and the demo workspace has a few synthetic notifications instead. See [ADR-012](docs/adr/ADR-012-notifications-by-polling.md).

New activity can also raise a **desktop notification**, which opens the issue when clicked. They are off until you turn them on: the first time a Jira site loads, a bar under the title bar asks once, and Settings › Notifications changes the answer. Settings also chooses:

- **Notify me about:** assigned (and unassigned), mentions, comments, new issues, status changes and other updates. The panel lists every kind either way. An update is a change to the issue's assignee, priority, summary, description, resolution, fix versions or due date; other changes, such as to its rank, labels or logged work, are not reported.
- **Show in notifications:** the issue key only, the key and summary (the default), or also who made the change. Desktop notifications can appear on a locked screen, so this is a privacy choice. A notification that also covers a kind you left out shows neither the detail nor who made the change.
- **Pause notifications:** for an hour, until 08:00, or until resumed. While paused, Rusty Jira does not check Jira or show desktop notifications, and the bell is struck through. Resuming catches up on up to 24 hours.

The bell can also watch a **saved search** or a **favourite project**. Turn it on from the bell on the sidebar row, from the project menu, or with Toggle notifications for this view while the saved search or project is open, and Settings › Notifications lists every source. What others change there, and issues they create (the `New issues` kind), appear in the panel under a section for each source: For you, favourite projects, then saved searches, with a header shown once more than one section has entries. An issue found by several sources is listed once, in the first section. Each source checks one page of its 20 newest changed issues, and at most 10 sources can be on at once, which adds up to 61 requests per source to a busy check: its search, then two or three for each issue it finds. A source Jira refuses, such as a saved search whose JQL is no longer valid, is skipped and named in the panel. Desktop alerts for a source are off until you turn them on for it. With every source off, checks are as before.

On macOS, desktop notifications only work when Rusty Jira runs from an app bundle (`Rusty Jira.app`, as the release's DMG and the Homebrew cask install it); a bare binary, such as one run with `cargo run`, cannot show them, and Settings says so.

The **app's icon** shows the bell's unread count too, and clears at zero. Settings › Notifications › **Show unread count on the app icon** turns it off; it is on at first. Pausing notifications does not hide it.

| Platform | Count on the app icon |
| --- | --- |
| macOS | On the Dock icon, `99+` over 99, from the app bundle or a bare binary |
| Linux | On docks that follow the Unity `LauncherEntry` API, such as Ubuntu's dock, Dash to Dock and KDE Plasma's task manager, once the app's desktop entry is installed; nothing elsewhere |
| Windows | Not yet |

### Activity and connection lights

Two lights at the left of the status bar, each with its state beside it, show how Rusty Jira is getting on with Jira.

The **activity light** blinks green (*Fetching*) while any request is under way, background checks and syncs included. Amber (*Near limit*) means that Jira said a rate limit is near, or that one was reached in the last five minutes. Red (*Rate limited*) means that Jira refused a request because of a limit, and no request sent since has succeeded. Hover over it for the requests under way, the last one's outcome, which limit was reached and how long Jira said to wait, the limits Jira has reported, and what the app has counted this hour. Settings › Appearance › **Animate activity light** keeps it lit instead of blinking.

Jira does not report everything. It says how much of an hourly quota is left only when little is, and never what a request cost, so Rusty Jira shows only what Jira reported and calls its own counts that. Atlassian says the hourly quotas do not apply to personal API tokens, which stay under the limits per second. With a token, then, amber usually means that a limit was reached a short while ago.

The **connection light** is green when connected and in the demo workspace, amber when you have gone offline, and red with the reason when Jira rejects the sign-in (*Sign in again*), cannot be reached, or is unavailable after retrying, or when something else answers in its place, such as a network's sign-in page. It is green again once a request succeeds. While connecting it is off, and the requests that make the connection do not show in the activity light. The demo sends no requests to Jira, so its activity light stays off.

When either light turns amber or red, a bar under the title bar says why. It says so again only if things get worse: the activity light turning from amber to red, or Jira rejecting the sign-in. When a light eases, from red to amber, the bar's text changes to match, and it goes by itself once the light is back to normal; × closes it sooner. When Jira has rejected the sign-in, the bar's **Sign in again** button opens the connection form in Settings. Settings › Notifications › **Desktop alert for rate limits and connection problems** shows the same message as a desktop notification. It is off at first, is offered only where desktop notifications are, and is paused with the other notifications.

### Releases

The Releases screen lists a project's versions beside a timeline that fills its pane, with the selected release's issues in the Release Detail pane. The timeline opens fitted to every release. Its header names the zoom level and the dates shown, and has Zoom out, Zoom in, Fit all, Today and Focus timeline buttons; the same commands are in the View menu. With the mouse, `Ctrl/Cmd` and the scroll wheel zoom around the pointer, scrolling or dragging a zoomed timeline pans it, double-clicking a bar zooms to its release, and right-clicking a bar or row offers Zoom to release. While zoomed, the list shows only the releases with dates in view and says how many are hidden. Each project keeps its zoom until the app quits.

In Settings, `Verify` checks the site address, email and API token without connecting or storing anything: it shows who you are signed in as, how many projects you can see, and which of the permissions Rusty Jira uses (browse projects, create, edit, transition and assign issues, add comments) your account holds in at least one project.

## Licence

Rusty Jira is licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the full text.
