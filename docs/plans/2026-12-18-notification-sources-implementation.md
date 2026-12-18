# Notification Sources Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Saved views and favourite projects can be turned on as notification sources, so changes others make to their issues show in the notifications panel, each in its own section, with desktop alerts per source off by default.

**Architecture:** A `NotificationSource` (For you, a project, a saved view) is tagged on every notification. The UI works out which enabled sources still exist and hands them to the service as `SourceQuery`s. The notification check runs today's search, then one small search per source, merges the issues by key, and records each notification once with every source that matched it. The panel groups notifications into sections by their first source. Settings › Notifications lists the sources, shows the cap and the per-source alert switch.

**Tech Stack:** Rust 2024, GPUI (`gpui-pre`, `gpui-component`), Tokio, SQLite (SQLCipher), wiremock for HTTP tests.

**Spec:** GitHub issue #149 ("Notifications from saved views and favourite projects"), its "Agreed behaviour" and "Acceptance criteria", and ADR-012 (`docs/adr/ADR-012-notifications-by-polling.md`), which this extends. There is no separate design doc; the rulings below settle what the issue leaves open.

## Global Constraints

- TDD for every task: write the failing test, run it to see it fail for the expected reason, then implement (AGENTS.md).
- British spelling in code comments, UI text and docs ("favourite", "licence", "colour").
- No `unwrap`/`expect` outside tests; `unsafe_code = "forbid"`.
- Every new stored field is `#[serde(default)]`, so older preferences and notifications load unchanged.
- Never log ticket content, JQL text of saved views, or account details.
- Use synthetic data only (the `ARCH`/`CORE` demo projects and made-up keys) in tests and docs.
- With every source off, a check sends exactly the requests it sends today (acceptance criterion).
- The cap on enabled sources is **10** (`NotificationSources::MAX_ENABLED`).
- A notification matched by several sources is stored once, and shown once.
- Desktop alerts for a saved view or a favourite project are **off** by default.
- Quality gates before each commit: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and the crate's tests. Run the full `cargo test --workspace --locked` at the end of each UI task: the stack-headroom test re-runs the UI suite on a 1.5 MiB stack.
- Do not push or open a PR; the user decides.

## Rulings (what the issue leaves open)

- **Section of a notification matched by several sources:** the first in panel order. `NotificationSource`'s `Ord` is that order: `ForYou` < `Project(key)` < `SavedView(id)`; projects by key, views by id. — If wrong, only the grouping function changes.
- **Size of a source's search:** one page of **20** issues (`SOURCE_PAGE_SIZE`), newest first. Further matches in the window are not reported, and the check still counts as complete, so a busy project cannot hold back the checkpoint for "For you". Recorded in ADR-012 with the cost: worst case per check 10 × (1 search + 20 × 2 reads) = 410 requests more than today.
- **A source whose search Jira refuses** (`JiraError::Validation` or `ClientError { status: 400, .. }`, typically a saved view's JQL that is no longer valid) is skipped for that check; the check goes on and stays complete. The panel's status line names it. Any other error stops the check as today.
- **A source that no longer exists** (the saved view is gone, or the project is no longer a listed favourite) is not searched. It stays in Settings, marked "no longer available", until turned off, and still counts toward the cap. Unfavouriting a project in the app also turns its source off.
- **Sources across reads:** `merge` treats sources as it treats kinds: they accumulate while the notification is unread, and new activity on a read notification starts again from this check's sources.
- **New issues in a source:** today an issue someone else creates is reported only if it is assigned to the user; with no changelog and no comments yet, `detect` finds nothing. A source would then never report new issues. Add `NotificationKind::Created`, labelled `Created`: an issue created after the cutoff by someone other than the user (its reporter is not `me`). It applies to "For you" too (an issue created assigned to the user gets both `Assigned` and `Created`). `AlertKinds` gains `created: bool`, on by default, shown in Settings › Notifications as `New issues`. **Awaiting the user's confirmation; Task 2 owns it.**
- **Other changes that bring an issue into a saved view** (for example a label, outside `UPDATE_FIELDS`) are not reported, as for "For you" (#33).
- **The 200 kept notifications:** source-only notifications are trimmed before "For you" ones, so a busy source cannot push out the user's own. Migration `0006_notification_sources.sql` adds `notifications.for_you INTEGER NOT NULL DEFAULT 1`; the trim keeps the newest 200 ordered by `for_you DESC, changed_at DESC`.
- **A saved view's scope is its JQL alone:** `open_saved_view` (`workspace.rs:2373`) loads `saved.jql` and ignores `project_key`, so the source filter matches what the view shows.
- **Older notifications** stored before this change have no `sources` and load as `{ForYou}`.
- **Section headers** show only when the panel holds notifications from more than one section, so the panel looks as it does today until a source is on. Section collapse state lives in the view for the session; it is not stored.
- **Keyboard:** section headers are entries in the panel's keyboard sequence. `Enter` on a header collapses or expands it; on a row it opens the issue as today. The bell is toggled with the mouse on the sidebar row, from the project menu, and from a new action, `ToggleViewNotifications`, which acts on the open saved view or open favourite project.

## Review Focus

1. A saved view whose JQL ends in `ORDER BY …`, or holds `order by` inside quotes: the source query must drop only the trailing clause, and refuse (skip the source) when the JQL cannot be read safely. → Task 2 tests.
2. A saved view with an `OR` at its top level: without brackets, `a OR b AND updated >= -6m` would match all of `a`. → Task 2 test that the filter is bracketed.
3. Turning on an 11th source: refused, nothing stored, message shown. → Task 1 (pure) and Task 5 (UI) tests.
4. The same issue in "For you" and a favourite project: one notification, one alert, shown under "For you". → Task 3 and Task 6 tests.
5. A change the signed-in user made to an issue in a favourite project: not reported. → Task 3 test.

---

### Task 1: Domain types for sources

**Files:**
- Modify: `crates/domain/src/models.rs` (next to `NotificationKind`, `IssueNotification` and `WorkspacePreferences`)
- Create: `migrations/0006_notification_sources.sql`; register it in `crates/storage/src/lib.rs` as `MIGRATION_0006`, as 0005 is (`lib.rs:40` and the list near `lib.rs:3681`)
- Modify: `crates/storage/src/lib.rs` (`write_notification` writes `for_you`; `write_notifications`' trim orders by `for_you DESC, changed_at DESC`)
- Modify (struct literals the new field breaks): `crates/application/src/demo.rs:2197`, `crates/application/src/service.rs:5111`, `crates/application/src/notifications.rs:742`, `crates/storage/src/repository_tests.rs:6275`, `crates/ui/src/notification_alerts.rs:114`
- Test: the `#[cfg(test)]` module of `crates/domain/src/models.rs`; `crates/storage/src/repository_tests.rs` for the stored-row and trim cases

**Interfaces:**
- Produces:
  - `pub enum NotificationSource { ForYou, Project(ProjectKey), SavedView(SavedViewId) }`, deriving `Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize` (check that `opaque_id!` gives `ProjectKey`/`SavedViewId` `Ord`; add it if missing).
  - `IssueNotification.sources: BTreeSet<NotificationSource>`, `#[serde(default = "for_you_only")]`, where `pub fn for_you_only() -> BTreeSet<NotificationSource>` returns `{ForYou}`.
  - `impl IssueNotification { pub fn section(&self) -> NotificationSource }`: the first source, `ForYou` when empty.
  - `pub struct EnabledSource { pub source: NotificationSource, pub desktop_alerts: bool }`.
  - `#[serde(default)] pub struct NotificationSources { pub enabled: Vec<EnabledSource> }` with:
    - `pub const MAX_ENABLED: usize = 10;`
    - `pub fn is_enabled(&self, source: &NotificationSource) -> bool`
    - `pub fn alerts_on(&self, source: &NotificationSource) -> bool`
    - `pub fn enable(&mut self, source: NotificationSource) -> Result<(), SourceCapReached>`: no-op if already on; `desktop_alerts: false`.
    - `pub fn disable(&mut self, source: &NotificationSource)`
    - `pub fn set_alerts(&mut self, source: &NotificationSource, on: bool)`: no-op unless enabled.
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct SourceCapReached;`
  - `WorkspacePreferences.notification_sources: NotificationSources` (kept out of `NotificationSettings`, which is `Copy`).
  - `ForYou` is never stored in `NotificationSources`; `enable(ForYou)` returns `Ok(())` and stores nothing.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn sources_sort_in_panel_order() {
    let mut set = BTreeSet::new();
    set.insert(NotificationSource::SavedView(SavedViewId::new("v1")));
    set.insert(NotificationSource::Project(ProjectKey::new("CORE")));
    set.insert(NotificationSource::ForYou);
    set.insert(NotificationSource::Project(ProjectKey::new("ARCH")));
    let order: Vec<_> = set.into_iter().collect();
    assert_eq!(order[0], NotificationSource::ForYou);
    assert_eq!(order[1], NotificationSource::Project(ProjectKey::new("ARCH")));
    assert_eq!(order[3], NotificationSource::SavedView(SavedViewId::new("v1")));
}

#[test]
fn an_eleventh_source_is_refused_and_not_stored() {
    let mut sources = NotificationSources::default();
    for n in 0..10 {
        sources.enable(NotificationSource::SavedView(SavedViewId::new(format!("v{n}")))).unwrap();
    }
    let extra = NotificationSource::Project(ProjectKey::new("ARCH"));
    assert_eq!(sources.enable(extra.clone()), Err(SourceCapReached));
    assert!(!sources.is_enabled(&extra));
    assert_eq!(sources.enabled.len(), 10);
}

#[test]
fn a_source_starts_with_desktop_alerts_off() { /* enable → !alerts_on; set_alerts(true) → alerts_on */ }

#[test]
fn turning_alerts_on_for_a_source_that_is_off_does_nothing() { /* set_alerts on a disabled source → still !is_enabled */ }

#[test]
fn preferences_stored_before_sources_load_with_every_source_off() {
    let prefs: WorkspacePreferences = serde_json::from_str("{}").unwrap();
    assert!(prefs.notification_sources.enabled.is_empty());
}

#[test]
fn a_notification_stored_before_sources_is_for_you() {
    // Serialise an IssueNotification, remove the "sources" key from the JSON, read it back.
    // assert_eq!(n.sources, BTreeSet::from([NotificationSource::ForYou]));
    // assert_eq!(n.section(), NotificationSource::ForYou);
}
```

In `crates/storage/src/repository_tests.rs`, add `a_notification_row_written_before_sources_reads_as_for_you`: write a row with `write` whose `notification_json` lacks `sources` (follow how nearby tests damage rows), then `storage.notifications(tenant)` → sources `{ForYou}`. Add `source_only_notifications_are_trimmed_first`: store 200 "For you" notifications, then one newer with sources `{Project(ARCH)}` only; the 201 → 200 trim drops the source-only one, not the oldest "For you" one.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p rusty-jira-domain sources` and `cargo test -p rusty-jira-storage written_before_sources`
Expected: compile errors for the missing types and field.

- [ ] **Step 3: Implement the types listed under Interfaces.** Fix every `IssueNotification { .. }` literal the compiler then rejects (`demo.rs` `demo_notifications`, tests) with `sources: for_you_only()`; in `notifications.rs` `merge`, do the same for now (Task 2 changes it).

- [ ] **Step 4: Run** `cargo test -p rusty-jira-domain -p rusty-jira-storage -p rusty-jira-application` and `cargo clippy --workspace --all-targets --locked -- -D warnings` (the UI crate's tests build these structs too). Expected: PASS.

- [ ] **Step 5: Commit** `git commit -m "Add notification sources to the domain, preferences and storage"`

---

### Task 2: The search for each source, and merging sources

**Files:**
- Modify: `crates/search/src/lib.rs` (beside `replace_order_by`)
- Modify: `crates/application/src/notifications.rs`
- Modify (for `Created`): `crates/domain/src/models.rs` (`NotificationKind`, `AlertKinds`), `crates/ui/src/workspace.rs` (`render_notification_settings`)
- Test: the `#[cfg(test)]` modules of both files

**Interfaces:**
- Consumes: `NotificationSource`, `NotificationSources`, `IssueNotification.sources` (Task 1).
- Produces:
  - `rusty_jira_search::without_order_by(jql: &str) -> Option<&str>`: `jql` without its trailing `ORDER BY` clause, trimmed; `None` when `trailing_order_by` says it cannot be read safely.
  - `pub struct SourceQuery { pub source: NotificationSource, pub filter: String }` in `application::notifications`, where `filter` is JQL without `ORDER BY`.
  - `pub fn source_queries(sources: &NotificationSources, projects: &[Project], views: &[SavedView]) -> Vec<SourceQuery>`: one per enabled source that still exists, in the order enabled. A project counts only if `Project::is_listed_favourite()`; its filter is `project = "KEY"`. A saved view's filter is `without_order_by(&view.jql)`, skipped when `None` or empty.
  - `pub fn source_jql(filter: &str, minutes: i64) -> String`: `({filter}) AND updated >= -{minutes}m ORDER BY updated DESC`.
  - `merge(existing, issue, detected, sources: &BTreeSet<NotificationSource>) -> IssueNotification`: the new parameter is the sources this check matched; sources accumulate exactly as kinds do.
  - If the user confirms the ruling on new issues: `NotificationKind::Created` (label `Created`, placed after `Assigned`/`Unassigned`/`Mentioned` and before `Commented` in `ALL`), detected in `detect` when `issue.created_at > after` and the reporter is not `me` (noted at `issue.created_at` with the reporter as actor); `AlertKinds.created: bool` (default `true`, `allows(Created)` reads it); a `New issues` checkbox in Settings › Notifications' "Notify me about" list beside the others in `render_notification_settings`.

- [ ] **Step 1: Write the failing tests**

```rust
// search crate
#[test]
fn without_order_by_drops_only_the_trailing_clause() {
    assert_eq!(without_order_by("project = ARCH ORDER BY rank"), Some("project = ARCH"));
    assert_eq!(without_order_by("summary ~ \"order by\""), Some("summary ~ \"order by\""));
    assert_eq!(without_order_by("summary ~ \"open"), None);
    assert_eq!(without_order_by("ORDER BY created"), Some(""));
}

// application::notifications
#[test]
fn a_source_search_brackets_its_filter() {
    assert_eq!(
        source_jql("assignee = empty OR priority = High", 6),
        "(assignee = empty OR priority = High) AND updated >= -6m ORDER BY updated DESC"
    );
}

#[test]
fn source_queries_cover_enabled_sources_that_still_exist() {
    // enabled: Project(ARCH) [favourite], Project(CORE) [not favourite], SavedView(v1) [exists,
    // jql "status = Open ORDER BY rank"], SavedView(gone) [missing], SavedView(bad) [jql with
    // an open quote].
    // expect exactly: Project(ARCH) with `project = "ARCH"`, SavedView(v1) with `status = Open`.
}

#[test]
fn sources_accumulate_while_unread_and_restart_after_reading() {
    // existing unread {ForYou} + this check {Project(ARCH)} → {ForYou, Project(ARCH)}
    // existing read {ForYou, Project(ARCH)} + this check {SavedView(v1)} → {SavedView(v1)}
}

#[test]
fn an_issue_someone_else_created_is_reported_as_created() {
    // issue created after the cutoff, reporter another account, assignee none, no history or
    // comments → Some(kinds == {Created}), actor the reporter, changed_at the created time
}

#[test]
fn an_issue_the_user_created_is_not_reported() { /* reporter == me → None */ }

#[test]
fn an_issue_created_assigned_to_the_user_is_assigned_and_created() { /* {Assigned, Created} */ }
```

Add to the domain tests: `created_alerts_follow_their_own_setting` (`AlertKinds { created: false, ..Default::default() }.allows(Created) == false`), and update `NotificationKind::ALL`'s tests and the filter-chip tests that count kinds.

- [ ] **Step 2: Run** `cargo test -p rusty-jira-search without_order_by` and `cargo test -p rusty-jira-application notifications::`. Expected: compile errors.

- [ ] **Step 3: Implement** the functions under Interfaces, and change `merge`'s caller in `notification_checks.rs` to pass `&for_you_only()` for now.

- [ ] **Step 4: Run** the two commands again, then `cargo test --workspace --locked` and workspace clippy (the new kind reaches the UI's filter chips and Settings). Expected: PASS.

- [ ] **Step 5: Commit** `git commit -m "Build the search for each notification source"`

---

### Task 3: Checking the sources

**Files:**
- Modify: `crates/application/src/service/notification_checks.rs`
- Modify (struct literals the new fields break): `crates/ui/src/notification_alerts.rs:113`, `crates/ui/src/workspace.rs` tests near lines 23540-23570 (`CheckReport { .. }`, `NewActivity { .. }`)
- Test: `crates/application/src/service.rs` tests beside the existing `check_notifications` tests (around line 11400), with wiremock as they do

**Interfaces:**
- Consumes: `SourceQuery`, `source_jql`, `merge` with sources (Task 2).
- Produces:
  - `pub async fn check_notifications_with(&self, sources: Vec<SourceQuery>) -> CheckReport`; `check_notifications()` becomes `self.check_notifications_with(Vec::new())`, so existing callers and tests are untouched.
  - `NewActivity.sources: BTreeSet<NotificationSource>`: the sources this check matched the issue by.
  - `CheckReport.skipped_sources: Vec<NotificationSource>`: sources whose search Jira refused this check.
  - `const SOURCE_PAGE_SIZE: u32 = 20;`

Behaviour: after today's watch search (unchanged), run one search per source with `source_jql(&q.filter, window)` (the same window), `max_results: SOURCE_PAGE_SIZE`, `WATCH_FIELDS`, one page only. Build a `BTreeMap<IssueKey, (Issue, BTreeSet<NotificationSource>)>`: watch results tagged `ForYou`, source results add their source. The existing per-issue loop then runs over the merged issues, passing each issue's set to `merge` and into `NewActivity.sources`. `Validation` or `ClientError { status: 400, .. }` from a source search pushes it to `skipped_sources` and carries on; any other error stops the check as the watch search does. A source search with more pages does not make the check incomplete. The first check on a site still only records the checkpoint and sends no source searches.

- [ ] **Step 1: Write the failing tests**
  - `with_no_sources_a_check_sends_what_it_did_before`: after a baseline check, a wiremock search mock with `.expect(1)` for the watch JQL and no other search mock; `check_notifications_with(vec![])`; `server.verify()` passes.
  - `a_favourite_projects_change_is_notified_under_its_source`: the watch search returns no issues; the source search (body `jql` contains `(project = "ARCH") AND updated >=`) returns `ARCH-7`, whose changelog has a status change by another account. Expect one notification with `sources == {Project(ARCH)}`, and `NewActivity.sources` the same.
  - `an_issue_found_by_two_searches_is_notified_once`: both searches return `ARCH-7`. Expect one stored notification, `sources == {ForYou, Project(ARCH)}`, and `ARCH-7`'s changelog and comments requested once each (`.expect(1)`).
  - `the_users_own_change_in_a_source_is_not_notified`: the source returns `ARCH-7` whose only change is by the signed-in account. Expect no notification.
  - `a_source_jira_refuses_is_skipped_and_the_check_completes`: the source search answers 400 with a JQL error body. Expect `result == Ok(Checked { complete: true })`, `skipped_sources == [SavedView(v1)]`, and the checkpoint moved on (follow the existing checkpoint tests).
  - `a_busy_source_does_not_hold_back_the_checkpoint`: the source's page has `isLast: false` and a token. Expect `complete: true` and no second request for that source.

- [ ] **Step 2: Run** `cargo test -p rusty-jira-application notifi`. Expected: compile errors, then the behaviour tests failing.

- [ ] **Step 3: Implement** as described under Behaviour.

- [ ] **Step 4: Run** `cargo test -p rusty-jira-application`, `cargo test -p rusty-jira-application --test integration_e2e` and workspace clippy. Expected: PASS.

- [ ] **Step 5: Commit** `git commit -m "Check enabled notification sources alongside the user's own issues"`

---

### Task 4: Alerts per source

**Files:**
- Modify: `crates/ui/src/notification_alerts.rs`
- Modify: `crates/ui/src/workspace.rs` (`post_desktop_alerts`; a `notification_sources: NotificationSources` field on `WorkspaceView`, loaded beside `notification_settings` at about line 2079 with `prefs.notification_sources.clone()`, and reset to the default where per-site state is cleared on leaving a site, beside `self.saved_views.clear()` near line 1936, so one site's sources never reach the next site's first check)
- Test: the `#[cfg(test)]` module of `notification_alerts.rs`

**Interfaces:**
- Consumes: `NewActivity.sources` (Task 3), `NotificationSources::alerts_on` (Task 1).
- Produces: `desktop_alerts(found: &[NewActivity], settings: &NotificationSettings, sources: &NotificationSources, now: DateTime<Utc>) -> Vec<DesktopAlert>`. An activity raises an alert only if its `sources` contains `ForYou` or a source with `alerts_on`; the other rules are unchanged.

- [ ] **Step 1: Write the failing tests**
  - `a_source_with_alerts_off_raises_no_alert`: activity sources `{Project(ARCH)}`, alerts on globally, source enabled with alerts off → empty.
  - `a_source_with_alerts_on_raises_one`: as above after `set_alerts(.., true)` → one alert.
  - `an_issue_for_you_alerts_whatever_its_other_sources_say`: sources `{ForYou, Project(ARCH)}`, source alerts off → one alert.
  - `a_source_alert_obeys_the_global_switch`: source alerts on, `desktop_alerts: Some(false)` → empty.
  - In `workspace.rs` tests: `leaving_a_site_forgets_its_notification_sources`, following the existing tests that switch sites.

- [ ] **Step 2: Run** `cargo test -p rusty-jira-ui notification_alerts`. Expected: compile error on the new parameter.

- [ ] **Step 3: Implement**, and pass `&self.notification_sources` from `post_desktop_alerts`.

- [ ] **Step 4: Run** `cargo test -p rusty-jira-ui notification`. Expected: PASS.

- [ ] **Step 5: Commit** `git commit -m "Raise desktop alerts for a source only when it asks for them"`

---

### Task 5: Turning sources on and off, and the check loop

**Files:**
- Create: `crates/ui/src/workspace/notification_sources.rs` (`impl WorkspaceView` for source toggling and the helper elements; `mod notification_sources;` in `workspace.rs` beside the other submodules)
- Modify: `crates/ui/src/workspace.rs` (favourite-project rows near line 6436, saved-search rows near line 6743, the check loop near line 1289, `apply_notification_check`, `render_notification_settings` at line 10574)
- Modify: `crates/ui/src/workspace/new_issue_dialog.rs` (`open_project_menu`: add the item at the end)
- Modify: `crates/ui/src/workspace/sidebar_projects.rs` (`set_project_favourite`: unfavouriting turns the source off once the project is no longer a listed favourite)
- Modify: `crates/ui/src/actions.rs` (`ToggleViewNotifications`, no default binding), `crates/ui/src/menus.rs` (an item in the menu that holds the notification commands; find it with `grep -n OpenNotifications crates/ui/src/menus.rs`)
- Test: new `crates/ui/src/workspace/tests/notification_sources_tests.rs`, included like `tabs_tests.rs`

**Interfaces:**
- Consumes: `NotificationSources` (Task 1), `source_queries` (Task 2), `check_notifications_with` and `CheckReport.skipped_sources` (Task 3).
- Produces on `WorkspaceView`:
  - `fn set_notification_source(&mut self, source: NotificationSource, on: bool, window: &mut Window, cx: &mut Context<Self>)`: edits `self.notification_sources` and stores it with `svc.update_preferences(move |p| p.notification_sources = sources)`, as `update_notification_settings` does. On `SourceCapReached` it stores nothing and shows in the status bar: `At most 10 sources can notify you. Turn one off in Settings › Notifications.`
  - `fn set_source_alerts(&mut self, source: NotificationSource, on: bool, window, cx)`.
  - `fn notification_source_queries(&self) -> Vec<SourceQuery>`: `source_queries(&self.notification_sources, &self.projects, &self.saved_views)`.
  - `fn on_toggle_view_notifications(&mut self, _: &ToggleViewNotifications, window, cx)`: acts on `ActiveView::SavedView { id, .. }`, or on the open project when it is a listed favourite; otherwise shows `Notifications can be turned on for a saved search or a favourite project.`
- UI elements and selectors:
  - A bell button at the end of each favourite-project row and each saved-search row: `bell-project-{KEY}` / `bell-view-{id}`; `StrokeIcon::Bell` in `pal.accent` when on, `StrokeIcon::BellOff` in `pal.text_muted` when off. Its click toggles and does not open the row.
  - The project menu's last item, favourites only: `Notify me about this project` / `Stop notifying me about this project`.
  - Settings › Notifications, a "Sources" group after the existing options: caption `SOURCES · {n} OF 10`; one row per enabled source with its name (the project's name, the saved search's name, or `{key or id} (no longer available)`), a `Desktop alerts` checkbox (`source-alerts-{project-KEY|view-id}`) and a `Turn off` button (`source-off-{project-KEY|view-id}`). With none on: `Turn on the bell on a saved search or favourite project to be notified of its changes.`
- The check loop calls `svc.check_notifications_with(queries)`, with `queries = this.notification_source_queries()` read in the same `this.update` that reads the pause. When the check otherwise succeeded, `apply_notification_check` shows each skipped source in `notification_status`: `Jira could not search the saved search “{name}”; check its JQL.` (for a project: `Jira could not search the project {KEY}.`).

- [ ] **Step 1: Write the failing tests** (headless over the demo workspace, following `tabs_tests.rs`; `store_saved_view` at `workspace.rs:14098` makes a saved view)
  - `the_bell_on_a_saved_search_turns_its_notifications_on_and_off`: click `bell-view-{id}`; `notification_sources.is_enabled(..)`, and the stored preferences (`svc.load_preferences`) agree; click again → off.
  - `the_bell_on_a_favourite_project_turns_it_on`.
  - `an_eleventh_source_is_refused_with_a_message`: ten views enabled; an eleventh bell → not enabled, status text is the cap message.
  - `unfavouriting_a_project_turns_its_notifications_off`.
  - `toggle_view_notifications_acts_on_the_open_saved_search`, and `toggle_view_notifications_explains_itself_elsewhere` (My Work open → the message).
  - `settings_list_the_sources_and_their_alert_switch`: one enabled view → its row, caption `SOURCES · 1 OF 10`; clicking `source-alerts-…` turns `alerts_on` true; `source-off-…` turns the source off.
  - `the_check_loop_sends_the_enabled_sources`: with a view enabled, `notification_source_queries()` holds its filter.
  - `turning_a_source_off_stops_its_checks`: after turning it off, `notification_source_queries()` no longer holds it.
  - `a_skipped_source_is_named_in_the_panel_status`: call `apply_notification_check` with a report whose `skipped_sources` holds the view → `notification_status` names it.
  - Update the menus tests' expectations for the new item.

- [ ] **Step 2: Run** `cargo test -p rusty-jira-ui notification_sources`. Expected: compile errors, then failures.

- [ ] **Step 3: Implement** the above. Keep the new elements in helper functions in `notification_sources.rs` that return their part, so `render_sidebar` and `render_notification_settings` do not grow their stack frames (#151).

- [ ] **Step 4: Run** `cargo test --workspace --locked` (includes stack headroom) and clippy. Expected: PASS.

- [ ] **Step 5: Commit** `git commit -m "Turn notifications on for saved searches and favourite projects"`

---

### Task 6: Sections in the panel

**Files:**
- Create: `crates/ui/src/notification_sections.rs` (pure; `mod notification_sections;` in `lib.rs`)
- Modify: `crates/ui/src/workspace.rs` (`render_notifications_overlay` at line 10845, `visible_notifications`, the `Notifications` key handling and `notification_selected`)
- Test: the pure module's tests, and `crates/ui/src/workspace/tests/notification_sections_tests.rs`

**Interfaces:**
- Consumes: `IssueNotification::section()` (Task 1).
- Produces:
  - `pub struct Section<'a> { pub source: NotificationSource, pub items: Vec<&'a IssueNotification> }`
  - `pub fn sections<'a>(shown: &[&'a IssueNotification]) -> Vec<Section<'a>>`: grouped by `section()`, in source order; within each, unread first, then newest `changed_at` first. (`shown` is what the kind filter leaves.)
  - `pub enum PanelEntry<'a> { Header(NotificationSource), Row(&'a IssueNotification) }` and `pub fn entries<'a>(sections: &[Section<'a>], collapsed: &HashSet<NotificationSource>) -> Vec<PanelEntry<'a>>`: no headers when there is one section; a collapsed section keeps its header and drops its rows.
  - On `WorkspaceView`: `collapsed_sections: HashSet<NotificationSource>`; `notification_selected` indexes `entries(..)`.
  - Header text: `For you`, the project's name (or key), or the saved search's name (or `Deleted saved search`), then `· {n} new` when it has unread items. Selector `notifications-section-{for-you|project-KEY|view-id}`; a click or `Enter` toggles collapse.
  - Empty-state text: `No notifications. Changes others make to issues you are assigned to, reported or watch, and to saved searches and favourite projects whose bell is on, show here.`

- [ ] **Step 1: Write the failing tests**
  - Pure: `sections_follow_panel_order_with_unread_first`; `an_issue_from_two_sources_appears_once_in_the_first`; `one_section_has_no_header`; `a_collapsed_section_keeps_its_header_only`.
  - UI: `the_panel_groups_notifications_by_source` (set `view.notifications` directly in an `update`, with `sources` set on each; open the panel; assert header selectors and row order). Do not add sources to `demo_notifications`, so the existing panel tests keep their expectations; `enter_on_a_section_header_collapses_it`; `with_only_for_you_the_panel_has_no_headers`. The existing panel tests must pass unchanged.

- [ ] **Step 2: Run** `cargo test -p rusty-jira-ui notification_sections`. Expected: compile errors, then failures.

- [ ] **Step 3: Implement.** Render the header in its own helper so `render_notifications_overlay` does not grow.

- [ ] **Step 4: Run** `cargo test --workspace --locked` and clippy. Expected: PASS.

- [ ] **Step 5: Commit** `git commit -m "Group the notifications panel into sections by source"`

---

### Task 7: Records and documentation

**Files:**
- Modify: `docs/adr/ADR-012-notifications-by-polling.md` (new "Decision update: saved searches and favourite projects (2026-12-18)")
- Modify: `README.md` (the notifications paragraph), `CHANGELOG.md` (`[Unreleased]` › Added)
- Modify, through the asciidoc-antora-writer agent: `src/docs/modules/ROOT/pages/notifications-and-status.adoc`, `src/docs/modules/ROOT/pages/settings.adoc`, `src/docs/modules/ROOT/pages/keyboard-shortcuts.adoc` (the new action)

- [ ] **Step 1:** The ADR update: sources and their search; one page of 20 per source and why the check still completes; the cap of 10 and the worst-case cost (410 requests per check above today); refused sources skipped; sections and the first-source rule; per-source alerts off by default; the `Created` kind (if confirmed); source-only notifications trimmed first from the 200 kept; nothing changes with every source off.
- [ ] **Step 2:** README, CHANGELOG, and the Antora pages.
- [ ] **Step 3: Verify** `gradle25w antora` builds without errors, and `python3 -m unittest discover -s packaging -p 'test_*.py'` passes (it checks British spelling in the docs).
- [ ] **Step 4: Commit** `git commit -m "Record notification sources in ADR-012 and the docs"`

---

## Done when

- Every acceptance criterion of #149 has a test: a change in an enabled source's issue appears in its section after a check (Tasks 3 and 6); alerts only when on for the source (Task 4); with every source off, the same requests as today (Task 3).
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, the packaging tests, `cargo deny check` and `gradle25w antora` all pass.
- No `Cargo.lock` change is expected; if there is one, regenerate `THIRD-PARTY-LICENSES.txt`.
