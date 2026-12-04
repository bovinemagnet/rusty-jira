# Workspace UI design implementation plan

**Author:** Paul Snow · **Version:** 0.0.0 · **Date:** 2026-12-04

> **Execution:** work through the tasks in order. Steps use checkbox (`- [ ]`) syntax for tracking. Each phase can be merged on its own; phases 2 and 3 may be split into their own plans.

**Goal:** Implement the five designed screens in the native GPUI client: the restyled Workspace, Quick lookup and Content search, plus the new Releases and Epic hierarchy screens.

**Architecture:** Pure, testable view-model logic goes in a new `application::view_models` module: formatting, tree building, graph layout, timelines and release notes. Rendering stays in `ui`. The new screens are separate GPUI entities (`ReleasesView`, `HierarchyView`) owned by `WorkspaceView` and selected through new `ActiveView` variants, so `workspace.rs` does not grow further. Remote data comes through `WorkspaceService` use cases; the one new gateway call (`project_versions`) is implemented in both `JiraCloudClient` and `DemoJiraGateway`.

**Tech stack:** Rust 2024 · gpui-pre 0.3.11 · gpui-component 0.9.0 (`tree`, `theme`, `button`, `input`) · chrono · Jira Cloud REST API v3 · wiremock.

**Spec:** [`docs/design/2026-12-04-workspace-ui-design.md`](../design/2026-12-04-workspace-ui-design.md). Read it alongside this plan. Section references such as "spec §2.5" point into it. The screen design source files are in [`docs/design/workspace-ui/`](../design/workspace-ui/README.md); use them for exact colours, spacing and copy. Also see the PRD §5, §6 (FR-03, FR-08–FR-13, FR-18) and §8, and the ADR-002, ADR-005, ADR-006 and ADR-008 decision records.

## Global constraints

- Follow `AGENTS.md`: no `unwrap`/`expect`/`panic` in production code. `clippy.toml` allows them in tests. `unsafe_code = "forbid"`.
- The quality gates must pass at the end of every task that touches Rust code:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo test --workspace --locked`
- Use British spelling in all copy, comments and docs.
- Use only synthetic data, matching the demo workspace (`ARCH`, `PLAT`, `INT`; people Priya Nair, Tom Okafor, Mei Lin, Sam Kowalski).
- Keep HTTP behind `WorkspaceService`; the UI never calls a gateway directly.
- Every async UI request bumps its own `Generation` and drops results whose generation no longer matches (ADR-006).
- Fetch versions and hierarchy live. Do not add new SQLite tables or migrations.
- Never imply server-wide coverage from cached data (AGENTS.md, search section).
- Use the GPUI and gpui-component APIs at the pinned versions only. Read the source under `~/.cargo/registry/src/*/gpui-pre-0.3.11` and `gpui-component-0.9.0` before calling an API this plan does not name.
- Commit only when the person running this plan has authorised commits. Each task's commit step assumes that authorisation.

## Review focus

These are the failure modes that are most likely to reach a user. Each one is pinned by a test in the task named.

1. **Stale results after quickly switching epic or version.** The latest selection must win. Covered by the generation checks and smoke steps in Tasks 2.5 and 3.4.
2. **Versions with no start or release date.** They must still be listed, never break the timeline, and read `no release date`. Covered by `timeline_skips_undated_versions` and `timing_label_without_date` (Task 3.2).
3. **An epic with no children, or with more children than one page holds.** These show an empty graph or every child respectively. Covered by `empty_epic_has_no_children` (Task 2.2) and `load_epic_tree_follows_pagination` (Task 2.4).
4. **Blocking links that leave the epic or form a cycle.** Outside links appear only in the detail panel; cycles draw both arrows without overlapping. Covered by `outside_links_are_not_edges`, `cycle_keeps_both_edges` (Task 2.2) and `right_to_left_block_routes_below` (Task 2.3).
5. **403 or offline on the new screens.** Show a distinct message and never imply the data is cached. Covered by `list_versions_offline_is_typed_error` (Task 3.3), `versions_forbidden_maps_to_forbidden` (Task 3.1) and the smoke steps in Tasks 2.5 and 3.4.

---

## Phase 0 — Foundation

### Task 0.1: Record the baseline

**Files:** none.

- [ ] **Step 1: Run the gates on the unmodified tree**

Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked`
Expected: all three succeed. If any fails, stop and report the exact output before you change anything.

- [ ] **Step 2: Smoke-run the app**

Run: `cargo run -p rusty-jira-desktop`
Expected: the window opens in the Demo workspace. Note the existing panes, the quick lookup and the content search as the "before" state.

### Task 0.2: Theme and design tokens

**Files:**
- Create: `crates/ui/assets/themes/rusty.json` — a theme set named `Rusty`, containing one theme `Rusty Dark` (`"mode": "dark"`). Its colour keys are copied from the dark entry in `gpui-component-0.9.0/src/theme/default-theme.json`. The values come from spec §1.1: `background` = `bg.window`, `border` = `border`, `foreground` = `text.primary`, `muted.foreground` = `text.muted`, `primary.background` = `accent`, `primary.foreground` = `accent.on`, `ring` = `accent`, `list.active.background` = `bg.selected`, `list.hover.background` = `bg.hover`.
- Create: `crates/ui/src/theme.rs`
- Create: `crates/ui/src/tokens.rs`
- Modify: `crates/ui/src/lib.rs` (add `pub mod theme; pub mod tokens;`)
- Modify: `crates/desktop/src/main.rs` (call `rusty_jira_ui::theme::install_theme(cx)` before `Theme::change`)

**Interfaces:**
- Produces:
  - `pub fn install_theme(cx: &mut App)`. It loads the JSON with `ThemeRegistry::global_mut(cx).load_themes_from_str(include_str!(...))` and sets `Theme::global_mut(cx).dark_theme` to the registered `Rusty Dark` config. On failure it logs `warn!` and keeps the default theme.
  - `tokens.rs`:
    - `pub struct Pill { pub dot: Hsla, pub text: Hsla, pub bg: Hsla }`
    - `pub fn status_pill(category: StatusCategory) -> Pill`
    - `pub fn type_style(issue_type: &IssueType) -> (Hsla, IconName)`
    - `pub fn priority_style(priority_name: &str) -> Option<(Hsla, IconName)>`
    - one `pub const` per spec §1.1 token as a `u32` hex (`ACCENT: u32 = 0xF08A4B`, …) for use with `gpui::rgb`
  - Version-state pills are added in Task 3.4.

- [ ] **Step 1: Write `rusty.json`, `theme.rs` and `tokens.rs` with the values from spec §1.1 and §1.2**

For icons, use the nearest `gpui_component::IconName` variant. List the variants in `gpui-component-0.9.0/src/icon.rs`, and record any shape that differs from spec §1.2 in a doc comment on `type_style`.

- [ ] **Step 2: Verify**

Run: `cargo clippy -p rusty-jira-ui -p rusty-jira-desktop --all-targets --locked -- -D warnings`
Expected: no warnings.
Run `cargo run -p rusty-jira-desktop` and check that the window background is `#0F1012` and buttons are rust-coloured.

- [ ] **Step 3: Commit** — `git add crates/ui crates/desktop && git commit -m "Add Rusty Dark theme and design tokens"`

### Task 0.3: Formatting view models

**Files:**
- Create: `crates/application/src/view_models/mod.rs`. It contains `pub mod format;`, and later `hierarchy`, `graph_layout` and `releases`. It also has a `#[cfg(test)] pub(crate) fn test_issue(key: &str) -> Issue` that fills every field with fixed values:
  - site `s1` and id `id-{key}`;
  - the project key taken from the prefix of `key`;
  - status `To Do`/`ToDo`, type `Task` (`subtask: false`);
  - no parent or links;
  - every timestamp `2026-12-01T00:00:00Z`.
- Create: `crates/application/src/view_models/format.rs`
- Modify: `crates/application/src/lib.rs` (`pub mod view_models;`)

**Interfaces:**
- Produces (all in `format.rs`):
  - `pub fn relative_age(then: DateTime<Utc>, now: DateTime<Utc>) -> String`
  - `pub fn loaded_summary(loaded: usize, is_last: bool, total_approx: Option<u32>) -> String`
  - `pub fn freshness_label(source: DataSource, fetched_at: DateTime<Utc>, now: DateTime<Utc>, offset: FixedOffset) -> String`
  - `pub fn initials(display_name: &str) -> String`
  - `pub fn key_prefix_split(key: &str, query: &str) -> (String, String)`
  - `pub fn snippet_segments(snippet: &str) -> Vec<(String, bool)>`. The `bool` marks a highlighted segment. The markers are `«` and `»`, as produced by `storage::search_fts`.

- [ ] **Step 1: Write the failing tests in `format.rs`**

```rust
#[test]
fn relative_age_buckets() {
    let now = Utc.with_ymd_and_hms(2026, 12, 4, 14, 32, 0).unwrap();
    assert_eq!(relative_age(now - Duration::seconds(30), now), "now");
    assert_eq!(relative_age(now + Duration::minutes(5), now), "now");
    assert_eq!(relative_age(now - Duration::minutes(12), now), "12m");
    assert_eq!(relative_age(now - Duration::hours(1), now), "1h");
    assert_eq!(relative_age(now - Duration::days(3), now), "3d");
    assert_eq!(relative_age(now - Duration::days(14), now), "2w");
    assert_eq!(relative_age(now - Duration::days(70), now), "25 Sep");
}

#[test]
fn loaded_summary_variants() {
    assert_eq!(loaded_summary(50, false, None), "50 loaded · more on server");
    assert_eq!(loaded_summary(12, true, None), "12 loaded · all results");
    assert_eq!(loaded_summary(50, false, Some(128)), "50 of 128 loaded");
    assert_eq!(loaded_summary(128, true, Some(128)), "128 loaded · all results");
}

#[test]
fn freshness_labels() {
    let now = Utc.with_ymd_and_hms(2026, 12, 4, 14, 32, 0).unwrap();
    let utc = FixedOffset::east_opt(0).unwrap();
    let aest = FixedOffset::east_opt(10 * 3600).unwrap();
    assert_eq!(freshness_label(DataSource::LiveServer, now, now, utc), "Fresh from server · 14:32");
    assert_eq!(freshness_label(DataSource::LiveServer, now, now, aest), "Fresh from server · 00:32");
    assert_eq!(freshness_label(DataSource::LocalCache, now - Duration::hours(2), now, utc), "Cached · 2h old");
    assert_eq!(freshness_label(DataSource::DemoSeed, now, now, utc), "Demo data");
}

#[test]
fn initials_from_names() {
    assert_eq!(initials("Priya Nair"), "PN");
    assert_eq!(initials("Mei"), "M");
    assert_eq!(initials("  ana de souza "), "AS");
    assert_eq!(initials("élise brun"), "ÉB");
    assert_eq!(initials(""), "?");
}

#[test]
fn key_prefix_split_is_case_insensitive() {
    assert_eq!(key_prefix_split("ARCH-124", "arch-12"), ("ARCH-12".into(), "4".into()));
    assert_eq!(key_prefix_split("ARCH-124", "plat"), (String::new(), "ARCH-124".into()));
}

#[test]
fn snippet_segments_split_on_markers() {
    assert_eq!(
        snippet_segments("…row «locks» in «deadlock» order…"),
        vec![
            ("…row ".into(), false), ("locks".into(), true), (" in ".into(), false),
            ("deadlock".into(), true), (" order…".into(), false),
        ]
    );
    assert_eq!(snippet_segments("«unterminated"), vec![("«unterminated".into(), false)]);
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p rusty-jira-application view_models::format`
Expected: compile errors for the missing functions.

- [ ] **Step 3: Implement the six functions** — the age buckets and copy follow spec §3.

- [ ] **Step 4: Run them and watch them pass**

Run: `cargo test -p rusty-jira-application view_models::format`
Expected: 6 passed.

- [ ] **Step 5: Commit** — `git commit -m "Add workspace formatting view models"`

---

## Phase 1 — Restyle the existing screens

Phase 1 changes no behaviour except per-project coverage (Task 1.1) and the quick-lookup commands (Task 1.5). Each UI task ends with gates and a named smoke checklist in Demo mode.

### Task 1.1: Per-project index coverage

**Files:**
- Modify: `crates/domain/src/models.rs`
  - Add `ProjectCoverage`.
  - Add `#[serde(default)] pub projects: Vec<ProjectCoverage>` to `IndexCoverage`.
- Modify: `crates/storage/src/lib.rs` — `index_coverage` (about lines 798–860).
- Modify: `crates/application/src/view_models/format.rs` — add `project_index_label`.

**Interfaces:**
- Produces:
  - `pub struct ProjectCoverage { pub project_key: ProjectKey, pub indexed_issues: u64, pub comments_complete: bool, pub last_sync_at: Option<DateTime<Utc>>, pub last_error: Option<String> }`
  - `pub fn project_index_label(c: &ProjectCoverage) -> String`

- [ ] **Step 1: Write the failing storage test**

```rust
#[test]
fn index_coverage_reports_each_project() {
    // Arrange: in-memory storage and one tenant. Upsert sync_state rows:
    //   scope "project:ARCH", comments_complete = true, last_error = None
    //   scope "project:PLAT", comments_complete = false, last_error = Some("timeout")
    //   scope "comments:backfill" (ignored)
    // and two ARCH issues plus one PLAT issue.
    let cov = storage.index_coverage(&tenant, CachePolicy::FullSelectedProjects).unwrap();
    let keys: Vec<_> = cov.projects.iter().map(|p| p.project_key.as_str().to_owned()).collect();
    assert_eq!(keys, vec!["ARCH", "PLAT"]);
    assert_eq!(cov.projects[0].indexed_issues, 2);
    assert!(cov.projects[0].comments_complete);
    assert_eq!(cov.projects[1].last_error.as_deref(), Some("timeout"));
}
```

- [ ] **Step 2: Write the failing label test in `format.rs`**

```rust
#[test]
fn project_index_labels() {
    let base = ProjectCoverage { project_key: ProjectKey::new("ARCH"), indexed_issues: 2,
        comments_complete: true, last_sync_at: None, last_error: None };
    assert_eq!(project_index_label(&base), "ARCH full");
    let partial = ProjectCoverage { comments_complete: false, ..base.clone() };
    assert_eq!(project_index_label(&partial), "ARCH comments partial");
    let failed = ProjectCoverage { last_error: Some("timeout".into()), ..base };
    assert_eq!(project_index_label(&failed), "ARCH sync failed");
}
```

- [ ] **Step 3: Run both and watch them fail** — `cargo test -p rusty-jira-storage index_coverage_reports_each_project && cargo test -p rusty-jira-application project_index_labels`

- [ ] **Step 4: Implement**

Build `projects` from `sync_state` rows whose `scope` starts with `project:`, joined to `SELECT project_key, COUNT(*) FROM issues … GROUP BY project_key`. Sort by key. Use parameterised SQL scoped by tenant.

- [ ] **Step 5: Run both and watch them pass** — same command; expected PASS.

- [ ] **Step 6: Commit** — `git commit -m "Report index coverage per project"`

### Task 1.2: Title bar, sidebar and status bar

**Files:**
- Create: `crates/ui/src/widgets.rs`
- Modify: `crates/ui/src/workspace.rs` — `render_top_bar` (about line 1342), `render_sidebar` (about 1532), `render_status_bar` (about 2984)
- Modify: `crates/ui/src/lib.rs`

**Interfaces:**
- Consumes: `tokens::*` (Task 0.2), `format::{relative_age, project_index_label}` (Tasks 0.3 and 1.1)
- Produces (`widgets.rs`):
  - `pub fn status_badge(name: &str, category: StatusCategory) -> AnyElement` (uses `tokens::status_pill`)
  - `pub fn kbd(label: &str) -> AnyElement`
  - `pub fn section_caption(text: &str) -> AnyElement`
  - `pub fn avatar(initials: &str, bg: Hsla, size: Pixels) -> AnyElement`
  - `pub struct OpenIssue(pub IssueKey);` — the event that child views emit (Tasks 2.5 and 3.4)

- [ ] **Step 1: Restyle the title bar to spec §2.1**

The search button dispatches the existing `OpenQuickLookup` action. The avatar uses `initials(identity.display_name)`.

- [ ] **Step 2: Restyle the sidebar to spec §2.1**

Do not add the `Releases` and `Hierarchy` rows yet; Tasks 2.5 and 3.4 add them. The `Local index` card reads `IndexCoverage` and lists `project_index_label` for each project.

- [ ] **Step 3: Restyle the status bar to spec §2.1**

The index segment joins the `project_index_label` values with `, `.

- [ ] **Step 4: Gates and smoke test**

Run the global gates.
Smoke test in Demo mode:
- (a) `Ctrl+K` and a click on the search button both open quick lookup;
- (b) `Ctrl+B` still toggles the sidebar;
- (c) the status bar shows `ARCH full`, or the cache's actual state.

- [ ] **Step 5: Commit** — `git commit -m "Restyle workspace chrome to the design"`

### Task 1.3: Issue list pane

**Files:** Modify `crates/ui/src/workspace.rs` — `render_issue_list_pane` (about line 1792).

**Interfaces:** Consumes `format::{relative_age, loaded_summary, initials}`, `tokens::{status_pill, type_style, priority_style}` and `widgets::*`.

- [ ] **Step 1: Header**

Show the breadcrumb and `loaded_summary(issues.len(), is_last, total_approx)`. Do not show "of N" unless `total_approx` is `Some`. Store `is_last` and `total_approx` from `IssuePage` on `WorkspaceView` next to `next_page_token`.

- [ ] **Step 2: Toolbar and column header**

The existing status filter becomes a `Status: …` chip and the existing sort becomes `Sort: {field} {↑|↓}`. Do not render the `Group` and `Columns` controls (deferred, spec §5).

- [ ] **Step 3: Rows**

Lay out rows to spec §2.1 inside the existing `uniform_list`: 32 px rows for `ListDensity::Compact`, 40 px otherwise. The selected row uses the selection treatment from spec §1.1.

- [ ] **Step 4: Footer**

Show the summary, key hints and `Load next page`, which calls the existing pagination and is hidden when `is_last`.

- [ ] **Step 5: Gates and smoke test**

Smoke test in Demo mode:
- (a) up/down and Enter still work;
- (b) the selection stays put across `Ctrl+R`;
- (c) density toggles the row height;
- (d) the footer reads `… loaded · all results` on the last page.

- [ ] **Step 6: Commit** — `git commit -m "Restyle issue list to the design"`

### Task 1.4: Inspector

**Files:**
- Modify: `crates/ui/src/workspace.rs` — `render_inspector_pane` (about line 2099), `InspectorTab` (about line 41)
- Modify: `crates/ui/src/adf_view.rs` — placeholder copy
- Modify: `crates/ui/src/actions.rs` — add `SubmitComment`, bound to `secondary-enter` in the new key context `CommentComposer`

**Interfaces:** Consumes `format::{freshness_label, relative_age}`. Produces the `SubmitComment` action.

- [ ] **Step 1: Activity tabs**

Replace `InspectorTab { Description, Comments, Related, History }` with `ActivityTab { Comments, History }`. Description and linked issues are always shown above the tabs, per spec §2.1. Remove the variants that this change orphans.

- [ ] **Step 2: Tab strip**

Draw the tab strip, showing a draft dot when `IssueDetailBundle.drafts` is not empty for that key.

- [ ] **Step 3: Header, field cards and labels row**

Status opens the existing transition flow; Priority and Assignee open the existing edit flows. Do not add new edit paths.

- [ ] **Step 4: Unsupported ADF placeholder**

Set the copy in `adf_view.rs` to `Unsupported block: {node type}` / `not shown, preserved unchanged on save`. Leave the ADF preservation logic unchanged.

- [ ] **Step 5: Linked issues, activity tabs, freshness label and composer**

Draw the linked issues, activity tabs and freshness label (`freshness_label(bundle.source, issue.fetched_at, Utc::now(), local_offset)`). Build the composer with the existing submit path. `SubmitComment` triggers the same handler as the `Comment` button, and the draft is kept on failure (FR-07).

- [ ] **Step 6: Gates and smoke test**

Smoke test in Demo mode:
- (a) open two issues, edit one, and check that the draft dot appears on its tab;
- (b) `Ctrl+Enter` posts a comment;
- (c) a fixture with an unsupported node shows the placeholder and saves unchanged;
- (d) switching issues quickly never shows the wrong issue's comments.

- [ ] **Step 7: Commit** — `git commit -m "Restyle issue inspector to the design"`

### Task 1.5: Quick lookup

**Files:**
- Create: `crates/application/src/view_models/palette.rs`
- Modify: `crates/ui/src/workspace.rs` — `render_quick_lookup_modal` (about line 3056)

**Interfaces:**
- Produces:
  - `pub enum PaletteCommand { SearchContent(String), GoToProject(ProjectKey, String) }`
  - `pub fn palette_commands(query: &str, projects: &[Project]) -> Vec<PaletteCommand>`
  - `pub fn looks_like_issue_key(query: &str) -> bool`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn commands_for_query() {
    let projects = vec![project("ARCH", "Architecture"), project("PLAT", "Platform")];
    assert_eq!(palette_commands("arch", &projects), vec![
        PaletteCommand::SearchContent("arch".into()),
        PaletteCommand::GoToProject(ProjectKey::new("ARCH"), "Architecture".into()),
    ]);
    assert_eq!(palette_commands("plat", &projects)[1],
        PaletteCommand::GoToProject(ProjectKey::new("PLAT"), "Platform".into()));
    assert!(palette_commands("   ", &projects).is_empty());
}

#[test]
fn issue_key_shape() {
    assert!(looks_like_issue_key("arch-12"));
    assert!(looks_like_issue_key("ARCH-124"));
    assert!(!looks_like_issue_key("deadlock"));
    assert!(!looks_like_issue_key("ARCH-"));
}
```

Here `project(key, name)` is a test helper that builds `Project` with fixed values.

- [ ] **Step 2: Run them and watch them fail** — `cargo test -p rusty-jira-application view_models::palette`

- [ ] **Step 3: Implement the two functions**

Matching is case-insensitive on the project key prefix or the name prefix.

- [ ] **Step 4: Run them and watch them pass** — expected 2 passed.

- [ ] **Step 5: Render to spec §2.2**

The prefix highlight uses `key_prefix_split`. `NOT CACHED` is shown only when `looks_like_issue_key`, and Enter on it calls the existing server-fallback lookup. `SearchContent` opens the content search with the query; `GoToProject` calls `select_project`.

- [ ] **Step 6: Gates and smoke test**

Smoke test in Demo mode: `arch-12` shows cached ARCH-12x rows, the server row and the commands; `Esc` closes the palette.

- [ ] **Step 7: Commit** — `git commit -m "Restyle quick lookup with commands"`

### Task 1.6: Content search

**Files:** Modify `crates/ui/src/workspace.rs` — `render_content_search_modal` (about line 3155) and its state (`content_search_*` fields).

**Interfaces:** Consumes `format::snippet_segments`, `IndexCoverage.projects` (Task 1.1) and the existing `SearchResponse`/`SearchHit` types.

- [ ] **Step 1: Segmented control**

Draw the `Local index` / `Live Jira (JQL)` control on the existing `ContentSearchMode`.

- [ ] **Step 2: Local mode**

Group results by issue (`SearchHit.excerpts`). Highlight each excerpt with `snippet_segments`. Add a `selected_excerpt: Option<(IssueKey, String)>` field that drives the preview column. Draw the coverage panel from `IndexCoverage.projects` with the fixed disclaimer from spec §2.3.

- [ ] **Step 3: Live mode**

Show the JQL actually sent, then `Results from {host} · page {n} · Jira matches whole words, not substrings`.

- [ ] **Step 4: Gates and smoke test**

Smoke test in Demo mode:
- (a) `deadlock` shows grouped excerpts with highlights;
- (b) typing quickly never shows results for an earlier query, because `search_generation` is checked;
- (c) the two modes never mix their results.

- [ ] **Step 5: Commit** — `git commit -m "Restyle content search with grouped excerpts and coverage"`

---

## Phase 2 — Epic hierarchy

### Task 2.1: Link type, direction and hierarchy level

**Files:**
- Modify: `crates/domain/src/models.rs`
  - `IssueLink` gains `#[serde(default)] pub type_name: Option<String>` and `#[serde(default)] pub outward: bool`.
  - `IssueType` gains `#[serde(default)] pub hierarchy_level: Option<i32>`.
- Modify: `crates/jira-cloud/src/dto.rs` — `parse_issue_links` (about lines 478–530) and the issue-type parse.
- Modify: every struct literal that the new fields break: demo, tests, storage.

**Interfaces:** Produces the fields above. `type_name` comes from `type.name` (for example `"Blocks"`), `outward` is true for `outwardIssue`, and `hierarchy_level` comes from `issuetype.hierarchyLevel`.

- [ ] **Step 1: Write the failing DTO test in `jira-cloud`**

```rust
#[test]
fn parses_link_type_name_and_direction() {
    let fields = json!({ "issuelinks": [
        { "id": "1", "type": { "name": "Blocks", "outward": "blocks", "inward": "is blocked by" },
          "outwardIssue": { "key": "ARCH-121", "fields": { "summary": "Canonical data model for shipments" } } },
        { "id": "2", "type": { "name": "Blocks", "outward": "blocks", "inward": "is blocked by" },
          "inwardIssue": { "key": "ARCH-119", "fields": { "summary": "Deadlock in outbox relay under load" } } }
    ]});
    let links = parse_issue_links(fields.get("issuelinks"));
    assert_eq!(links[0].type_name.as_deref(), Some("Blocks"));
    assert!(links[0].outward);
    assert_eq!(links[0].relation, "blocks");
    assert!(!links[1].outward);
    assert_eq!(links[1].relation, "is blocked by");
}
```

- [ ] **Step 2: Write the failing compatibility test in `storage`**

Name it `issue_links_without_new_fields_deserialise`. It inserts an issue row whose `links_json` lacks `type_name`/`outward`, reads it back, and asserts `type_name == None && !outward`.

- [ ] **Step 3: Run both and watch them fail**

- [ ] **Step 4: Implement** — the DTO parse and the new fields, then fix the struct literals until it compiles.

- [ ] **Step 5: Run the workspace tests** — `cargo test --workspace --locked`; expected PASS.

- [ ] **Step 6: Commit** — `git commit -m "Capture issue link type, direction and hierarchy level"`

### Task 2.2: Epic tree model

**Files:** Create `crates/application/src/view_models/hierarchy.rs`.

**Interfaces:**
- Produces:
  - `pub struct EpicTree { pub epic: Issue, pub children: Vec<EpicChild>, pub blocks: Vec<BlockEdge> }`
  - `pub struct EpicChild { pub issue: Issue, pub subtasks: Vec<Issue> }`
  - `pub struct BlockEdge { pub from: IssueKey, pub to: IssueKey }`
  - `pub fn build_epic_tree(epic: Issue, issues: Vec<Issue>) -> EpicTree`
    - Children are issues whose `parent_key` is the epic, sorted by the numeric part of the key.
    - Sub-tasks are issues whose `parent_key` is a child.
    - Any other issue is dropped.
    - Blocks come from links with `type_name == Some("Blocks")`. Both ends must be children. Each edge is normalised to blocker → blocked and deduplicated.
  - `pub struct LinkRef { pub key: IssueKey, pub summary: String, pub outside_epic: bool }`
  - `pub struct BlockingSummary { pub blocked_by: Vec<LinkRef>, pub blocks: Vec<LinkRef> }`
  - `pub fn blocking_summary(issue: &Issue, tree: &EpicTree) -> BlockingSummary`

- [ ] **Step 1: Write the failing tests**

The tests use `test_issue` and set `parent_key` and `links` on it. `blocks_link(target, outward)` is a test helper that builds a `Blocks` link.

```rust
#[test]
fn groups_children_and_subtasks() {
    let tree = build_epic_tree(test_issue("ARCH-125"), vec![
        child("ARCH-124", "ARCH-125"), child("ARCH-121", "ARCH-125"),
        child("ARCH-140", "ARCH-124"), child("ARCH-200", "ARCH-999"),
    ]);
    let keys: Vec<_> = tree.children.iter().map(|c| c.issue.key.as_str()).collect();
    assert_eq!(keys, vec!["ARCH-121", "ARCH-124"]);
    assert_eq!(tree.children[1].subtasks[0].key.as_str(), "ARCH-140");
}

#[test]
fn block_edges_are_deduplicated() {
    // ARCH-124 links outward Blocks ARCH-121, and ARCH-121 links inward Blocks ARCH-124.
    assert_eq!(tree.blocks, vec![BlockEdge { from: IssueKey::new("ARCH-124"), to: IssueKey::new("ARCH-121") }]);
}

#[test]
fn outside_links_are_not_edges() {
    // ARCH-124 links outward Blocks ARCH-300, and ARCH-300 is not a child.
    assert!(tree.blocks.is_empty());
    let summary = blocking_summary(&tree.children[0].issue, &tree);
    assert_eq!(summary.blocks[0].key.as_str(), "ARCH-300");
    assert!(summary.blocks[0].outside_epic);
}

#[test]
fn cycle_keeps_both_edges() {
    // ARCH-121 blocks ARCH-124, and ARCH-124 blocks ARCH-121.
    assert_eq!(tree.blocks.len(), 2);
}

#[test]
fn empty_epic_has_no_children() {
    let tree = build_epic_tree(test_issue("ARCH-102"), vec![]);
    assert!(tree.children.is_empty() && tree.blocks.is_empty());
}
```

- [ ] **Step 2: Run them and watch them fail** — `cargo test -p rusty-jira-application view_models::hierarchy`

- [ ] **Step 3: Implement `build_epic_tree` and `blocking_summary`**

- [ ] **Step 4: Run them and watch them pass** — expected 5 passed.

- [ ] **Step 5: Commit** — `git commit -m "Add epic tree view model"`

### Task 2.3: Graph layout

**Files:** Create `crates/application/src/view_models/graph_layout.rs`.

**Interfaces:**
- Consumes: `EpicTree` (Task 2.2)
- Produces:
  - `pub struct NodeBox { pub key: IssueKey, pub x: f32, pub y: f32, pub w: f32, pub h: f32 }`
  - `pub struct Segment { pub from: (f32, f32), pub to: (f32, f32) }`
  - `pub struct Arrow { pub points: Vec<(f32, f32)> }` — the last point is the tip
  - `pub struct GraphLayout { pub width: f32, pub height: f32, pub epic: NodeBox, pub children: Vec<NodeBox>, pub subtasks: Vec<NodeBox>, pub tree_lines: Vec<Segment>, pub block_arrows: Vec<Arrow> }`
  - `pub fn layout_epic_graph(tree: &EpicTree) -> GraphLayout`
  - The geometry is exactly the table in spec §2.5. Lanes `k` are numbered in `tree.blocks` order, counting only routed (non-adjacent) edges.

- [ ] **Step 1: Write the failing tests**

`tree_with(n_children, subtasks_of_first, blocks)` is a test helper.

```rust
#[test]
fn five_children_geometry() {
    let l = layout_epic_graph(&tree_with(5, 3, &[]));
    assert_eq!((l.width, l.height), (950.0, 416.0));
    assert_eq!((l.epic.x, l.epic.y, l.epic.w, l.epic.h), (345.0, 40.0, 260.0, 72.0));
    assert_eq!(l.children[4].x, 772.0);
    assert_eq!((l.subtasks[2].x, l.subtasks[2].y, l.subtasks[2].w, l.subtasks[2].h), (50.0, 356.0, 112.0, 32.0));
    assert!(l.tree_lines.contains(&Segment { from: (475.0, 112.0), to: (475.0, 144.0) }));
    assert!(l.tree_lines.contains(&Segment { from: (103.0, 144.0), to: (847.0, 144.0) }));
}

#[test]
fn single_child_has_no_bus() {
    let l = layout_epic_graph(&tree_with(1, 0, &[]));
    assert_eq!(l.width, 700.0);
    assert_eq!(l.children[0].x, 275.0);
    assert_eq!(l.tree_lines.len(), 2);
}

#[test]
fn adjacent_block_is_straight() {
    let l = layout_epic_graph(&tree_with(5, 0, &[(0, 1)]));
    assert_eq!(l.block_arrows[0].points, vec![(178.0, 226.0), (213.0, 226.0)]);
}

#[test]
fn distant_block_routes_below() {
    let l = layout_epic_graph(&tree_with(5, 0, &[(0, 2)]));
    assert_eq!(l.block_arrows[0].points, vec![(170.0, 252.0), (170.0, 268.0), (542.0, 268.0), (542.0, 253.0)]);
    assert_eq!(l.height, 296.0);
}

#[test]
fn right_to_left_block_routes_below() {
    let l = layout_epic_graph(&tree_with(5, 0, &[(1, 0)]));
    assert_eq!(l.block_arrows[0].points, vec![(356.0, 252.0), (356.0, 268.0), (170.0, 268.0), (170.0, 253.0)]);
}
```

- [ ] **Step 2: Run them and watch them fail** — `cargo test -p rusty-jira-application view_models::graph_layout`

- [ ] **Step 3: Implement `layout_epic_graph`**

- [ ] **Step 4: Run them and watch them pass** — expected 5 passed.

- [ ] **Step 5: Commit** — `git commit -m "Add epic graph layout"`

### Task 2.4: Hierarchy use cases and demo data

**Files:**
- Modify: `crates/application/src/service.rs`
- Modify: `crates/application/src/demo.rs`
  - Seed data: below.
  - Search: the JQL parser gains `issuetype = epic`, `parent = KEY` and `parent in (K1, K2, …)`.
- Test: `crates/application/tests/hierarchy.rs`

**Interfaces:**
- Consumes: `build_epic_tree` (Task 2.2)
- Produces:
  - `pub async fn list_epics(&self, project: &ProjectKey) -> Result<Vec<Issue>, JiraError>` — JQL `project = "{KEY}" AND issuetype = Epic ORDER BY created DESC`
  - `pub async fn load_epic_tree(&self, epic_key: &IssueKey) -> Result<EpicTree, JiraError>`. It fetches the epic, then all children with `parent = {EPIC}`, then sub-tasks with `parent in (…)` in batches of 50 keys, and calls `build_epic_tree`.
  - A private `async fn search_all(gateway: &dyn JiraGateway, query: IssueQuery) -> Result<Vec<Issue>, JiraError>` that follows `next_page_token` until `is_last`.
  - `pub fn with_search_page_size(self, max_results: u32) -> Self` on `WorkspaceService`, backed by a new `search_page_size: u32` field (default 50) that `search_all` callers use as `IssueQuery.max_results`.
  - Both public methods return `JiraError::Offline { operation }` when the session is offline, matching the existing pattern at `service.rs` about line 400.

The demo seed adds these issues, all project `ARCH`:

| Epic | Children (type, status, assignee) | Sub-tasks | Blocks |
|---|---|---|---|
| ARCH-125 Order event platform | ARCH-124 Story In progress PN; ARCH-121 Story In progress ML; ARCH-119 Bug To do –; ARCH-126 Task In progress TO; ARCH-112 Bug Done ML | ARCH-140, 141 (Done), 142 under 124; ARCH-143 under 121; ARCH-144, 145 under 126 | 124 → 121; 119 → 126 |
| ARCH-116 GraphQL federation rollout | ARCH-130 Task; ARCH-131 Story; ARCH-110 Story; ARCH-133 Story In review | ARCH-146, 147 under 130; ARCH-148 under 133 | 131 → 110 |
| ARCH-102 Observability baseline | ARCH-104 Story; ARCH-105 Task Done; ARCH-106 Task Done | — | — |

Reuse any of these keys that already exist in the seed, and change their `parent_key` to match the table.

- [ ] **Step 0: Verify the JQL against the Atlassian docs**

Confirm in the Jira Cloud JQL field reference that `parent` matches epic children and sub-tasks in both company-managed and team-managed projects. If the docs differ, record the correct clause in this task before you go on.

- [ ] **Step 1: Write the failing integration tests**

```rust
#[tokio::test]
async fn load_epic_tree_from_demo() {
    let svc = demo_service().await;
    let tree = svc.load_epic_tree(&IssueKey::new("ARCH-125")).await.unwrap();
    assert_eq!(tree.children.len(), 5);
    let c124 = tree.children.iter().find(|c| c.issue.key.as_str() == "ARCH-124").unwrap();
    assert_eq!(c124.subtasks.len(), 3);
    assert!(tree.blocks.contains(&BlockEdge { from: IssueKey::new("ARCH-124"), to: IssueKey::new("ARCH-121") }));
}

#[tokio::test]
async fn load_epic_tree_follows_pagination() {
    let svc = demo_service().await.with_search_page_size(2);
    let tree = svc.load_epic_tree(&IssueKey::new("ARCH-125")).await.unwrap();
    assert_eq!(tree.children.len(), 5);
}

#[tokio::test]
async fn list_epics_returns_three() {
    let svc = demo_service().await;
    assert_eq!(svc.list_epics(&ProjectKey::new("ARCH")).await.unwrap().len(), 3);
}
```

`demo_service()` builds `WorkspaceService::bootstrap(SqliteStorage::open_in_memory()?, Arc::new(InMemoryCredentialStore::new()))`, as `integration_e2e.rs` does.

- [ ] **Step 2: Run them and watch them fail** — `cargo test -p rusty-jira-application --test hierarchy`

- [ ] **Step 3: Implement** — the demo seed, the demo JQL clauses, `search_all`, `with_search_page_size`, `list_epics` and `load_epic_tree`.

- [ ] **Step 4: Run them and watch them pass** — expected 3 passed. Then run `cargo test --workspace --locked` to catch seed regressions in existing tests.

- [ ] **Step 5: Commit** — `git commit -m "Load epic hierarchies through the workspace service"`

### Task 2.5: Hierarchy view

**Files:**
- Create: `crates/ui/src/hierarchy_view.rs`
- Modify:
  - `crates/ui/src/workspace.rs` — `ActiveView::Hierarchy { key: ProjectKey }`, a `hierarchy: Option<Entity<HierarchyView>>` field, a new `Hierarchy` sidebar row under the expanded project, and the icon-rail entry
  - `crates/ui/src/lib.rs`

**Interfaces:**
- Consumes: `list_epics`, `load_epic_tree` (Task 2.4); `layout_epic_graph` (Task 2.3); `blocking_summary` (Task 2.2); `widgets::OpenIssue`
- Produces:
  - `pub struct HierarchyView`, with `pub fn new(service: Arc<WorkspaceService>, tokio: TokioHandle, project: ProjectKey, window: &mut Window, cx: &mut Context<Self>) -> Self`
  - `impl EventEmitter<OpenIssue> for HierarchyView`. `WorkspaceView` subscribes to it and calls `open_issue_in_tab`.

- [ ] **Step 1: Left pane**

Build a `gpui_component::tree::tree(&self.tree_state, …)` from `TreeItem::new(key, summary).children(…).expanded(…)` (gpui-base 0.9.0 `tree.rs`). `render_item` looks the issue up by id and draws the row from spec §2.5. Selecting an epic bumps `epic_generation` and loads the tree.

- [ ] **Step 2: Graph pane**

The graph sits in a scrollable container sized `GraphLayout.width × height`, over a dot-grid background. Cards are absolutely positioned `div`s at their `NodeBox` positions. Lines and arrows are drawn in one `gpui::canvas`:
- tree lines with `PathBuilder::stroke(px(1.5))`;
- block arrows with `PathBuilder::stroke(px(2.)).dash_array(&[px(5.), px(4.)])`;
- each arrow head as a filled triangle, using `PathBuilder::fill()`;
- each path drawn with `window.paint_path(path, colour)`, offset by the canvas bounds' origin.

Draw the key in the header.

- [ ] **Step 3: Detail panel**

Draw the panel from `blocking_summary`, including `outside this epic`. `Open in tab` emits `OpenIssue`.

- [ ] **Step 4: States**

Show a spinner with `Loading epic…` while loading. An empty epic shows `This epic has no child issues.` Errors are distinct:
- `Forbidden`: `You don't have access to issues in {KEY}.`
- `Offline`: `The hierarchy needs a connection; it isn't cached.`
- anything else: the error message with a `Retry` button.

- [ ] **Step 5: Gates and smoke test**

Smoke test in Demo mode:
- (a) Hierarchy shows ARCH-125 with 5 children and both block arrows;
- (b) clicking ARCH-116, then ARCH-125 quickly, ends on ARCH-125;
- (c) `Open in tab` opens the inspector tab;
- (d) with the app set offline in Settings, the offline message appears;
- (e) arrow keys expand and collapse the tree.

- [ ] **Step 6: Commit** — `git commit -m "Add epic hierarchy view"`

---

## Phase 3 — Releases (read-only)

### Task 3.1: Versions in the domain, the gateway, the REST adapter and the demo

**Files:**
- Modify: `crates/domain/src/ids.rs` (`VersionId`), `crates/domain/src/models.rs`, `crates/domain/src/ports.rs`
- Modify: `crates/jira-cloud/src/lib.rs`, `crates/jira-cloud/src/dto.rs`
- Modify: `crates/application/src/demo.rs`

**Interfaces:**
- Produces:
  - `pub struct VersionId(String)`, with the same API as the other ID newtypes
  - `pub struct VersionIssueCounts { pub to_do: u32, pub in_progress: u32, pub done: u32, pub unmapped: u32 }`
  - `pub struct Version { pub id: VersionId, pub name: String, pub description: Option<String>, pub released: bool, pub archived: bool, pub start_date: Option<NaiveDate>, pub release_date: Option<NaiveDate>, pub overdue: bool, pub issue_counts: Option<VersionIssueCounts> }`
  - `JiraGateway::project_versions(&self, project_key: &ProjectKey) -> Result<Vec<Version>, JiraError>`. Adapters paginate internally.
  - Demo: versions `2.3.0` (1–31 Oct 2026, released), `2.3.1` (3–14 Nov, released), `2.3.2` (24–28 Nov, unreleased), `2.4.0` (18 Nov – 12 Dec), `2.5.0` (15 Dec 2026 – 30 Jan 2027) and `2.6.0` (no dates). The demo also keeps a `VersionId → Vec<IssueKey>` map that answers `fixVersion = "{id}"` in demo search. `2.4.0` contains ARCH-124, 121, 104, 119, 110, 126, 127 (not done) plus done issues to reach 11 done.

- [ ] **Step 0: Verify the endpoint**

Read *Project versions → Get project versions paginated* in the Jira Cloud REST v3 docs. Confirm:
- the path `GET /rest/api/3/project/{projectIdOrKey}/version`;
- the parameters `startAt`, `maxResults`, `orderBy` and `expand=issuesstatus`;
- the response fields `values`, `isLast`, `startDate`, `releaseDate`, `overdue`, `archived`, `released` and `issuesStatusForFixVersion.{unmapped,toDo,inProgress,done}`.

If anything differs, correct this task's tests first.

- [ ] **Step 1: Write the failing wiremock tests in `jira-cloud`**

```rust
#[tokio::test]
async fn project_versions_paginates_and_parses() {
    // Page 1 (startAt=0): isLast false, one version "2.4.0" with releaseDate "2026-12-12"
    //   and issuesStatusForFixVersion {unmapped:0,toDo:2,inProgress:5,done:11}.
    // Page 2 (startAt=1): isLast true, version "2.6.0" with no dates and no counts.
    let versions = client.project_versions(&ProjectKey::new("ARCH")).await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].release_date, NaiveDate::from_ymd_opt(2026, 12, 12));
    assert_eq!(versions[0].issue_counts.as_ref().unwrap().in_progress, 5);
    assert_eq!(versions[1].release_date, None);
    assert!(versions[1].issue_counts.is_none());
}

#[tokio::test]
async fn versions_forbidden_maps_to_forbidden() {
    // 403 on the versions path.
    assert!(matches!(client.project_versions(&ProjectKey::new("ARCH")).await, Err(JiraError::Forbidden(_))));
}
```

- [ ] **Step 2: Run them and watch them fail** — `cargo test -p rusty-jira-jira-cloud project_versions versions_forbidden`

- [ ] **Step 3: Implement**

Add the domain types and the trait method, the adapter (URL-encode the key with the existing `url_encode_segment`; read retries as for other GETs), the DTO, and the demo implementation and seed.

- [ ] **Step 4: Run them and watch them pass**, then `cargo test --workspace --locked`.

- [ ] **Step 5: Commit** — `git commit -m "Fetch project versions from Jira"`

### Task 3.2: Release view models

**Files:** Create `crates/application/src/view_models/releases.rs`.

**Interfaces:**
- Produces:
  - `pub enum VersionState { Unreleased, Overdue, Released, Archived }`
  - `pub fn version_state(v: &Version, today: NaiveDate) -> VersionState`. Archived wins, then released, then overdue (when `v.overdue`, or when `release_date < today`), then unreleased.
  - `pub fn timing_label(v: &Version, today: NaiveDate) -> String` — copy from spec §3
  - `pub struct Progress { pub total: u32, pub done_frac: f32, pub in_progress_frac: f32 }`
  - `pub fn progress(c: &VersionIssueCounts) -> Progress`. Unmapped issues count towards the total.
  - `pub struct MonthTick { pub label: String, pub frac: f32 }`
  - `pub struct TimelineBar { pub version_id: VersionId, pub lane: usize, pub start_frac: f32, pub end_frac: f32 }`
  - `pub struct Timeline { pub months: Vec<MonthTick>, pub bars: Vec<TimelineBar>, pub today_frac: f32 }`
  - `pub fn timeline_layout(versions: &[Version], today: NaiveDate) -> Timeline`
    - The range runs from the first day of the earliest month among all dates and today, to the last day of the latest such month.
    - Fractions are day offsets divided by the days in the range.
    - Undated versions are skipped; a version with only a release date gets `start_frac == end_frac`.
    - Lanes are numbered by ascending release date.
  - `pub fn release_notes(issues: &[Issue]) -> String`
    - Markdown sections, in this order and omitting empty ones: `## Features` (Story), `## Fixes` (Bug), `## Tasks` (everything else).
    - Excludes epics (`hierarchy_level == Some(1)` or name `Epic`) and sub-tasks.
    - Each line is `- {summary} ({KEY})`, sorted by key number; sections are separated by a blank line.

- [ ] **Step 1: Write the failing tests** (today = 2026-12-04)

```rust
#[test]
fn state_precedence() {
    assert_eq!(version_state(&v("2.3.1").released(), today()), VersionState::Released);
    assert_eq!(version_state(&v("2.2.0").released().archived(), today()), VersionState::Archived);
    assert_eq!(version_state(&v("2.3.2").release(2026, 11, 28), today()), VersionState::Overdue);
    assert_eq!(version_state(&v("2.4.0").release(2026, 12, 12), today()), VersionState::Unreleased);
}

#[test]
fn timing_labels() {
    assert_eq!(timing_label(&v("a").release(2026, 12, 12), today()), "in 8 days");
    assert_eq!(timing_label(&v("a").release(2026, 12, 5), today()), "tomorrow");
    assert_eq!(timing_label(&v("a").release(2026, 12, 4), today()), "today");
    assert_eq!(timing_label(&v("a").release(2026, 11, 28), today()), "6 days overdue");
    assert_eq!(timing_label(&v("a").release(2026, 12, 3), today()), "1 day overdue");
    assert_eq!(timing_label(&v("a").release(2026, 11, 14).released(), today()), "released");
}

#[test]
fn timing_label_without_date() {
    assert_eq!(timing_label(&v("2.6.0"), today()), "no release date");
}

#[test]
fn progress_fractions() {
    let p = progress(&VersionIssueCounts { to_do: 2, in_progress: 5, done: 11, unmapped: 0 });
    assert_eq!(p.total, 18);
    assert!((p.done_frac - 11.0 / 18.0).abs() < 1e-6);
    let z = progress(&VersionIssueCounts { to_do: 0, in_progress: 0, done: 0, unmapped: 0 });
    assert_eq!((z.total, z.done_frac, z.in_progress_frac), (0, 0.0, 0.0));
}

#[test]
fn timeline_geometry() {
    let t = timeline_layout(&[
        v("2.3.0").start(2026, 10, 1).release(2026, 10, 31),
        v("2.4.0").start(2026, 11, 18).release(2026, 12, 12),
        v("2.5.0").start(2026, 12, 15).release(2027, 1, 30),
    ], today());
    let labels: Vec<_> = t.months.iter().map(|m| m.label.as_str()).collect();
    assert_eq!(labels, vec!["Oct", "Nov", "Dec", "Jan"]);
    assert!((t.months[2].frac - 61.0 / 122.0).abs() < 1e-3);
    assert!((t.today_frac - 64.0 / 122.0).abs() < 1e-3);
    let b = &t.bars[1];
    assert_eq!(b.lane, 1);
    assert!((b.start_frac - 48.0 / 122.0).abs() < 1e-3 && (b.end_frac - 72.0 / 122.0).abs() < 1e-3);
}

#[test]
fn timeline_skips_undated_versions() {
    let t = timeline_layout(&[v("2.6.0"), v("2.4.0").release(2026, 12, 12)], today());
    assert_eq!(t.bars.len(), 1);
    assert_eq!(t.bars[0].start_frac, t.bars[0].end_frac);
}

#[test]
fn release_notes_markdown() {
    let notes = release_notes(&[
        typed("ARCH-124", "Story", "Order lifecycle events"),
        typed("ARCH-119", "Bug", "Deadlock in outbox relay"),
        typed("ARCH-108", "Task", "ADR for idempotency keys"),
        typed("ARCH-125", "Epic", "Order event platform"),
        subtask("ARCH-140", "Draft event contract"),
    ]);
    assert_eq!(notes, "## Features\n- Order lifecycle events (ARCH-124)\n\n## Fixes\n- Deadlock in outbox relay (ARCH-119)\n\n## Tasks\n- ADR for idempotency keys (ARCH-108)\n");
    assert_eq!(release_notes(&[]), "");
}
```

`v(name)` is a builder over `Version` with `.start`, `.release`, `.released()` and `.archived()`. `typed` and `subtask` build on `test_issue`.

- [ ] **Step 2: Run them and watch them fail** — `cargo test -p rusty-jira-application view_models::releases`

- [ ] **Step 3: Implement**

- [ ] **Step 4: Run them and watch them pass** — expected 7 passed.

- [ ] **Step 5: Commit** — `git commit -m "Add release view models"`

### Task 3.3: Release use cases

**Files:**
- Modify: `crates/application/src/service.rs`
- Test: `crates/application/tests/releases.rs`

**Interfaces:**
- Consumes: `JiraGateway::project_versions` (Task 3.1); `search_all` (Task 2.4)
- Produces:
  - `pub async fn list_versions(&self, project: &ProjectKey) -> Result<Vec<Version>, JiraError>`
  - `pub async fn load_version_issues(&self, version: &VersionId) -> Result<Vec<Issue>, JiraError>` — JQL `fixVersion = {id} ORDER BY key ASC`
  - Both return `Offline` when the session is offline.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test]
async fn list_versions_from_demo() {
    let names: Vec<_> = demo_service().await.list_versions(&ProjectKey::new("ARCH")).await.unwrap()
        .into_iter().map(|v| v.name).collect();
    assert!(names.contains(&"2.4.0".to_owned()) && names.contains(&"2.6.0".to_owned()));
}

#[tokio::test]
async fn version_issues_from_demo() {
    let svc = demo_service().await;
    let v240 = /* "2.4.0" from list_versions */;
    let issues = svc.load_version_issues(&v240.id).await.unwrap();
    assert!(issues.iter().any(|i| i.key.as_str() == "ARCH-124"));
}

#[tokio::test]
async fn list_versions_offline_is_typed_error() {
    let svc = demo_service().await;
    svc.set_offline(true).await;
    assert!(matches!(svc.list_versions(&ProjectKey::new("ARCH")).await, Err(JiraError::Offline { .. })));
}
```

Before writing the offline test, check the `set_offline` signature at `service.rs` about line 360.

- [ ] **Step 2: Run them and watch them fail** — `cargo test -p rusty-jira-application --test releases`

- [ ] **Step 3: Implement both use cases**

- [ ] **Step 4: Run them and watch them pass** — expected 3 passed.

- [ ] **Step 5: Commit** — `git commit -m "Add release use cases"`

### Task 3.4: Releases view

**Files:**
- Create: `crates/ui/src/releases_view.rs`
- Modify:
  - `crates/ui/src/tokens.rs` — add `pub fn version_pill(state: VersionState) -> Pill`
  - `crates/ui/src/workspace.rs` — `ActiveView::Releases { key: ProjectKey }`, a `releases: Option<Entity<ReleasesView>>` field, and a new `Releases` sidebar row that shows `{n} overdue` once versions are loaded
  - `crates/ui/src/lib.rs`

**Interfaces:**
- Consumes: Tasks 3.2 and 3.3, `widgets::OpenIssue`, `format::relative_age`
- Produces: `pub struct ReleasesView`, with `pub fn new(service, tokio, project, window, cx) -> Self` and `impl EventEmitter<OpenIssue>`

- [ ] **Step 1: Header and timeline**

Draw the header and toggle (archived versions are filtered client-side), and the timeline from `timeline_layout`. Bars are absolutely positioned at `start_frac`/`end_frac` of the container width, with a 10 px minimum width, and clicking a bar selects that version.

- [ ] **Step 2: Version list**

Draw the rows from spec §2.4 using `version_state`, `timing_label` and `progress`. When `issue_counts` is `None`, compute the counts from the loaded issues of the selected version and show `—` for the others.

- [ ] **Step 3: Detail pane**

Selecting a version bumps `version_generation` and calls `load_version_issues`; the issues are split by status category. Draw the warning box when there are open issues on an unreleased version. `Show {n} done issues` toggles the done list. `Copy as Markdown` writes `release_notes(..)` to the clipboard with `ClipboardItem::new_string`. `Open in Jira ↗` opens `{base_url}/projects/{KEY}/versions/{id}` with `open::that`. First verify that URL shape against a Jira Cloud site; if it is uncertain, open `{base_url}/browse/{KEY}`. Do not render `Release…`, `Archive…` or `Edit dates` (spec §5).

- [ ] **Step 4: States**

Show the loading state. Errors are distinct:
- `Forbidden`: `You don't have access to versions in {KEY}.`
- `Offline`: `Releases need a connection; versions aren't cached.`
- no versions: `This project has no versions.`

- [ ] **Step 5: Gates and smoke test**

Smoke test in Demo mode:
- (a) Releases lists six versions and the timeline shows five bars, because 2.6.0 is undated;
- (b) `2.3.2` reads `6 days overdue` when the date is 4 Dec 2026;
- (c) clicking 2.5.0, then 2.4.0 quickly, ends on 2.4.0's issues;
- (d) `Copy as Markdown` pastes the notes;
- (e) offline shows the offline message;
- (f) an issue row opens in an inspector tab.

- [ ] **Step 6: Commit** — `git commit -m "Add releases view"`

---

## Phase 4 — Close out

### Task 4.1: Documentation and final gates

**Files:**
- Modify: `README.md` — the screen list and the shortcut table (add `Ctrl/Cmd+Enter`, Submit comment)
- Modify: `docs/design/2026-12-04-workspace-ui-design.md` — set the status to `implemented` and update §5 with any further deviations found during the work

- [ ] **Step 1: Update the docs**

- [ ] **Step 2: Run the full gates**

Run: `cargo fmt --all -- --check && cargo check --workspace --all-targets --locked && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked && cargo check --workspace --all-features`
Expected: all succeed.

- [ ] **Step 3: Review the diff**

Check for secrets and real data: `git diff --stat` and `git diff | grep -iE "atlassian.net|token|@"` should show only `demo.atlassian.net` and test fixtures.

- [ ] **Step 4: Commit** — `git commit -m "Document the redesigned workspace"`
