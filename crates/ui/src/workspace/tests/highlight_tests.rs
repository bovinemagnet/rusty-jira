//! Highlighting the issues new to a list, or updated since they were opened (#33): what is drawn, what clears it, and the
//! Settings › Appearance options.

use super::*;
use gpui::Hsla;
use rusty_jira_domain::{Highlight, HighlightSettings, HighlightStyle, OpenedIssue};
use std::collections::HashMap;

/// The demo site's lists that a test views.
const LISTS: [&str; 2] = ["project:ARCH", "my_work"];

/// A cache in which the demo workspace's lists were last seen before any of its issues were
/// created, so every issue is new to them.
fn cache_seen_long_ago(runtime: &tokio::runtime::Runtime) -> SqliteStorage {
    let storage = SqliteStorage::open_in_memory().expect("storage");
    runtime.block_on(async {
        let credentials = Arc::new(InMemoryCredentialStore::new());
        let service = WorkspaceService::bootstrap(storage.clone(), credentials)
            .await
            .expect("an earlier session");
        let site = service.connection_snapshot().await.site;
        for list in LISTS {
            storage
                .start_list(
                    site.tenant_key(),
                    site.cache_config.policy,
                    list.into(),
                    Utc::now() - chrono::Duration::days(365),
                )
                .await
                .expect("list seen");
        }
    });
    storage
}

/// The demo workspace showing ARCH, every issue of which is new.
fn open_with_new_issues(
    cx: &mut TestAppContext,
    edit: impl FnOnce(&mut HighlightSettings),
) -> DemoWorkspace {
    let runtime = DemoWorkspace::runtime(cx);
    let storage = cache_seen_long_ago(&runtime);
    let credentials = Arc::new(InMemoryCredentialStore::new());
    let mut demo = DemoWorkspace::open_on(cx, runtime, storage, credentials, |prefs| {
        edit(&mut prefs.highlights);
    });
    wait_for_workspace_loaded(&mut demo);
    list_arch(&mut demo);
    demo
}

/// The demo workspace showing ARCH, every issue of which was last opened soon after it was
/// created. Since then someone else changed ARCH-124, and no one changed ARCH-131.
fn open_with_opened_issues(
    cx: &mut TestAppContext,
    edit: impl FnOnce(&mut HighlightSettings),
) -> DemoWorkspace {
    let runtime = DemoWorkspace::runtime(cx);
    let storage = cache_seen_long_ago(&runtime);
    runtime.block_on(async {
        let sites = storage.list_account_sites().await.expect("sites");
        let site = &sites[0];
        let cached = storage
            .list_issues(
                site.tenant_key(),
                Some(ProjectKey::new("ARCH")),
                None,
                500,
                0,
            )
            .await
            .expect("cached");
        assert!(cached.len() > 5);
        for issue in cached {
            storage
                .mark_issue_seen(
                    site.tenant_key(),
                    site.cache_config.policy,
                    issue.id,
                    issue.created_at + chrono::Duration::hours(1),
                )
                .await
                .expect("opened");
        }
    });
    let credentials = Arc::new(InMemoryCredentialStore::new());
    let mut demo = DemoWorkspace::open_on(cx, runtime, storage, credentials, |prefs| {
        edit(&mut prefs.highlights);
    });
    wait_for_workspace_loaded(&mut demo);
    list_arch(&mut demo);
    demo
}

/// Waits until the changes to the issues listed have been looked at, and `key` is marked.
fn wait_until_updated(demo: &mut DemoWorkspace, key: &IssueKey) {
    demo.run_until("the updates to be found", |view| {
        let issue = view.issues.iter().find(|issue| &issue.key == key);
        issue.is_some_and(|issue| view.highlighted(issue, Utc::now()) == Some(Highlight::Updated))
    });
    demo.cx.run_until_parked();
}

fn marked_updated(demo: &mut DemoWorkspace, key: &IssueKey) -> bool {
    drawn(demo, format!("row-updated-{key}"))
}

/// Lists ARCH's issues and waits until they are shown.
fn list_arch(demo: &mut DemoWorkspace) {
    show(
        demo,
        ActiveView::Project {
            key: ProjectKey::new("ARCH"),
            preset: ProjectPreset::All,
        },
    );
}

/// Reads `view` afresh and waits until it is listed.
fn show(demo: &mut DemoWorkspace, view: ActiveView) {
    demo.update_in(|this, window, cx| {
        this.listed_request = None;
        this.active_view = view.clone();
        this.load_active_view(None, window, cx);
    });
    demo.run_until("the list to load", |this| {
        this.busy_label.is_none()
            && this
                .listed_request
                .as_ref()
                .is_some_and(|listed| listed.view == view)
    });
    demo.cx.run_until_parked();
}

/// The keys of the first rows listed.
fn listed(demo: &mut DemoWorkspace) -> Vec<IssueKey> {
    demo.read(|view| {
        (0..view.filtered_len().min(6))
            .filter_map(|at| Some(view.filtered_issue(at)?.key.clone()))
            .collect()
    })
}

/// The first rows' keys without that of the selected one.
fn unselected(demo: &mut DemoWorkspace) -> Vec<IssueKey> {
    let active = demo.read(|view| view.active_tab_key.clone());
    let mut keys = listed(demo);
    keys.retain(|key| Some(key) != active.as_ref());
    assert!(keys.len() > 2, "too few rows: {keys:?}");
    keys
}

fn drawn(demo: &mut DemoWorkspace, selector: String) -> bool {
    demo.cx.debug_bounds(selector.leak()).is_some()
}

fn marked(demo: &mut DemoWorkspace, key: &IssueKey) -> bool {
    drawn(demo, format!("row-new-{key}"))
}

/// The background painted for `key`'s row.
fn row_colour(demo: &mut DemoWorkspace, key: &IssueKey) -> Option<Hsla> {
    let bounds = demo
        .cx
        .debug_bounds(format!("issue-row-{key}").leak())
        .expect("row drawn");
    demo.cx.update(|window, _| {
        let bounds = bounds.scale(window.scale_factor());
        window
            .painted_quads()
            .into_iter()
            .filter(|quad| quad.bounds == bounds)
            .filter_map(|quad| quad.background.as_solid())
            .find(|colour| colour.a > 0.0)
    })
}

/// Whether `key`'s row is drawn with the tint, and with the marker.
fn highlight(demo: &mut DemoWorkspace, key: &IssueKey) -> (bool, bool) {
    let tint = Some(Hsla::from(Palette::dark().bg_new));
    (row_colour(demo, key) == tint, marked(demo, key))
}

fn click(demo: &mut DemoWorkspace, selector: String) {
    let at = demo
        .cx
        .debug_bounds(selector.clone().leak())
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
        .center();
    demo.cx.simulate_click(at, gpui::Modifiers::default());
    demo.cx.run_until_parked();
}

/// Opens `key` by clicking its row, and waits until its issue is shown.
fn open_row(demo: &mut DemoWorkspace, key: &IssueKey) {
    click(demo, format!("issue-row-{key}"));
    wait_for_detail(demo, key);
}

fn wait_for_detail(demo: &mut DemoWorkspace, key: &IssueKey) {
    demo.run_until("the issue to load", |view| {
        view.active_detail
            .as_ref()
            .is_some_and(|d| &d.issue.key == key)
            && view.busy_label.is_none()
    });
    demo.cx.run_until_parked();
}

/// Waits until `key`, whose issue is shown, is stored as opened.
fn wait_until_stored(demo: &mut DemoWorkspace, key: &IssueKey) {
    let id = demo.read(|view| {
        view.active_detail
            .as_ref()
            .filter(|d| &d.issue.key == key)
            .map(|d| d.issue.id.clone())
    });
    let id = id.expect("the issue is shown");
    wait_for_store(
        demo,
        |seen| seen.opened.contains_key(&id),
        std::slice::from_ref(&id),
    );
}

fn wait_for_store(
    demo: &mut DemoWorkspace,
    stored: impl Fn(&ListSeen) -> bool,
    issues: &[rusty_jira_domain::IssueId],
) {
    let tenant = demo.read(|view| {
        view.connection
            .as_ref()
            .expect("connected")
            .site
            .tenant_key()
    });
    let deadline = Instant::now() + DemoWorkspace::WAIT_LIMIT;
    loop {
        let seen = demo
            .runtime
            .block_on(
                demo.storage
                    .list_seen(tenant.clone(), LISTS[0].into(), issues.to_vec()),
            )
            .expect("stored");
        if stored(&seen) {
            return;
        }
        assert!(Instant::now() < deadline, "not stored: {seen:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn a_list_viewed_for_the_first_time_highlights_nothing(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    for _ in 0..2 {
        list_arch(&mut demo);
        for key in unselected(&mut demo) {
            assert_eq!(highlight(&mut demo, &key), (false, false), "{key}");
        }
    }
    assert!(!drawn(&mut demo, "mark-all-seen".into()));
}

#[gpui::test]
fn a_new_issue_is_highlighted_until_the_user_opens_it(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    // The app opened the first issue by itself, which the user may not have looked at. It
    // looks selected, and keeps its marker.
    let first = demo
        .read(|view| view.active_tab_key.clone())
        .expect("an issue is open");
    assert!(marked(&mut demo, &first));
    assert_eq!(
        row_colour(&mut demo, &first),
        Some(Hsla::from(Palette::dark().bg_selected))
    );

    let keys = unselected(&mut demo);
    for key in &keys {
        assert_eq!(highlight(&mut demo, key), (true, true), "{key}");
    }

    open_row(&mut demo, &keys[0]);
    assert!(!marked(&mut demo, &keys[0]), "cleared once it is open");
    wait_until_stored(&mut demo, &keys[0]);
    open_row(&mut demo, &keys[1]);
    wait_until_stored(&mut demo, &keys[1]);
    assert_eq!(highlight(&mut demo, &keys[0]), (false, false));
    assert_eq!(highlight(&mut demo, &keys[2]), (true, true));
    assert_eq!(highlight(&mut demo, &first), (true, true), "never opened");

    // The same after a refresh, and in another list.
    list_arch(&mut demo);
    assert_eq!(highlight(&mut demo, &keys[0]), (false, false));
    assert_eq!(highlight(&mut demo, &keys[2]), (true, true));
    show(&mut demo, ActiveView::MyWork);
    let (open, new): (Vec<_>, Vec<_>) = listed(&mut demo)
        .into_iter()
        .partition(|key| keys[..2].contains(key));
    assert!(!new.is_empty(), "My Work lists others");
    for key in open {
        assert!(!marked(&mut demo, &key), "{key} in My Work");
    }
    for key in new {
        assert!(marked(&mut demo, &key), "{key} in My Work");
    }
}

#[gpui::test]
fn opening_an_issue_from_quick_lookup_clears_its_highlight(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    let key = unselected(&mut demo).remove(0);
    assert!(marked(&mut demo, &key));
    demo.press("secondary-k");
    demo.cx.simulate_input(key.as_str());
    demo.run_until("quick lookup to find it", |view| {
        view.quick_lookup_hits.first().is_some_and(|h| h.key == key)
    });
    demo.press("enter");
    wait_for_detail(&mut demo, &key);
    assert!(!marked(&mut demo, &key));
}

#[gpui::test]
fn mark_all_as_seen_clears_the_list_shown_and_stays_cleared(cx: &mut TestAppContext) {
    for from_menu in [true, false] {
        let mut demo = open_with_new_issues(cx, |_| {});
        let keys = listed(&mut demo);
        assert!(keys.iter().all(|key| marked(&mut demo, key)));
        let before = Utc::now();
        if from_menu {
            demo.cx.dispatch_action(MarkAllSeen);
            demo.cx.run_until_parked();
        } else {
            click(&mut demo, "mark-all-seen".into());
        }
        for key in &keys {
            assert!(!marked(&mut demo, key), "{key}, from the menu: {from_menu}");
        }
        assert!(!drawn(&mut demo, "mark-all-seen".into()), "nothing is left");

        wait_for_store(&mut demo, |seen| seen.since >= Some(before), &[]);
        list_arch(&mut demo);
        assert!(!keys.iter().any(|key| marked(&mut demo, key)), "refreshed");
        show(&mut demo, ActiveView::MyWork);
        assert!(
            listed(&mut demo).iter().any(|key| marked(&mut demo, key)),
            "My Work was not marked"
        );
        demo.update_in(|_, window, _| window.remove_window());
    }
}

/// A typed query has no list to have seen, so nothing in it is new, and there is nothing to
/// mark.
#[gpui::test]
fn a_typed_query_highlights_nothing(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    show(&mut demo, ActiveView::CustomJql("project = ARCH".into()));
    for key in listed(&mut demo) {
        assert!(!marked(&mut demo, &key), "{key}");
    }
    demo.update(|view| view.toast_banner = None);
    demo.cx.dispatch_action(MarkAllSeen);
    demo.cx.run_until_parked();
    let toast = demo.read(|view| view.toast_banner.clone());
    assert!(
        toast.as_deref().is_some_and(|t| t.contains("typed JQL")),
        "{toast:?}"
    );
}

#[gpui::test]
fn the_marker_shows_with_the_key_column_narrow_or_collapsed(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    let key = unselected(&mut demo).remove(0);
    for width in [0, 40] {
        demo.update_in(|view, _, cx| {
            view.column_widths.key = width;
            cx.notify();
        });
        let marker = demo
            .cx
            .debug_bounds(format!("row-new-{key}").leak())
            .expect("marker drawn");
        let row = demo
            .cx
            .debug_bounds(format!("issue-row-{key}").leak())
            .expect("row drawn");
        assert!(marker.size.width > px(15.0), "{width}: {marker:?}");
        assert!(marker.left() >= row.left() && marker.right() <= row.right());
        assert!(marker.top() >= row.top() && marker.bottom() <= row.bottom());
    }
}

#[gpui::test]
fn each_highlight_setting_changes_the_rows_and_is_stored(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    let key = unselected(&mut demo).remove(0);
    // Each chip clicked, whether the row is then tinted and marked, and what is stored.
    let default = HighlightSettings::default();
    let week = HighlightSettings {
        clear_after_days: Some(7),
        ..default
    };
    let styled = |style| HighlightSettings { style, ..default };
    let off = HighlightSettings {
        new_issues: false,
        ..default
    };
    let updates_off = HighlightSettings {
        updated_issues: false,
        ..default
    };
    let steps = [
        (
            "set-highlight-marker",
            (false, true),
            styled(HighlightStyle::MarkerOnly),
        ),
        (
            "set-highlight-tint",
            (true, false),
            styled(HighlightStyle::TintOnly),
        ),
        ("set-highlight-both", (true, true), default),
        ("set-highlight-new", (false, false), off),
        ("set-highlight-new", (true, true), default),
        ("set-highlight-updated", (true, true), updates_off),
        ("set-highlight-updated", (true, true), default),
        // The demo's issues are older than a week, and newer than a month.
        ("set-highlight-clear-7", (false, false), week),
        ("set-highlight-clear-opened", (true, true), default),
    ];
    for (chip, expected, stored) in steps {
        demo.update_in(|view, window, cx| view.open_settings(window, cx));
        demo.cx.simulate_resize(size(px(1440.0), px(2400.0)));
        demo.cx.run_until_parked();
        click(&mut demo, chip.into());
        demo.press("escape");
        assert_eq!(highlight(&mut demo, &key), expected, "after {chip}");
        let service = demo.read(|view| view.service.clone());
        let deadline = Instant::now() + DemoWorkspace::WAIT_LIMIT;
        loop {
            let prefs = demo.runtime.block_on(service.load_preferences());
            let saved = prefs.expect("preferences").highlights;
            if saved == stored {
                break;
            }
            assert!(Instant::now() < deadline, "after {chip}: {saved:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[gpui::test]
fn a_stored_setting_applies_at_start_up(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |highlights| highlights.new_issues = false);
    for key in unselected(&mut demo) {
        assert_eq!(highlight(&mut demo, &key), (false, false), "{key}");
    }
}

#[gpui::test]
fn a_highlighted_rows_label_says_why(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let mut issue = demo.read(|view| view.issues[0].clone());
    issue.key = IssueKey::new("ARCH-7");
    issue.summary = "Synthetic summary".into();
    let label = |highlight| row_label(&issue, highlight);
    assert_eq!(label(None), "ARCH-7: Synthetic summary");
    assert_eq!(
        label(Some(Highlight::New)),
        "ARCH-7, new: Synthetic summary"
    );
    assert_eq!(
        label(Some(Highlight::Updated)),
        "ARCH-7, updated: Synthetic summary"
    );
}

/// The first issue of a list, which the app opened by itself, is reopened as a tab on the next
/// start. The user still has not opened it.
#[gpui::test]
fn an_issue_only_the_app_opened_is_still_new_after_a_restart(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    let first = demo
        .read(|view| view.active_tab_key.clone())
        .expect("an issue is open");
    let service = demo.read(|view| view.service.clone());
    let deadline = Instant::now() + DemoWorkspace::WAIT_LIMIT;
    loop {
        let prefs = demo.runtime.block_on(service.load_preferences());
        if prefs.expect("preferences").active_tab_key.as_ref() == Some(&first) {
            break;
        }
        assert!(Instant::now() < deadline, "the tab was not stored");
        std::thread::sleep(Duration::from_millis(10));
    }
    demo.update_in(|_, window, _| window.remove_window());
    let DemoWorkspace {
        runtime, storage, ..
    } = demo;

    let credentials = Arc::new(InMemoryCredentialStore::new());
    let mut demo = DemoWorkspace::open_on(cx, runtime, storage, credentials, |_| {});
    wait_for_workspace_loaded(&mut demo);
    wait_for_detail(&mut demo, &first);
    list_arch(&mut demo);
    assert!(marked(&mut demo, &first));
}

/// A refresh that read what was seen before the list was marked does not bring its highlights
/// back, but another list has a time of its own.
#[gpui::test]
fn a_refresh_read_before_the_list_was_marked_does_not_undo_it(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    let before = demo.read(|view| view.list_seen.clone());
    demo.cx.dispatch_action(MarkAllSeen);
    demo.cx.run_until_parked();
    let marked_at = demo.read(|view| view.list_seen.since);
    assert!(marked_at > before.since);
    demo.update(|view| {
        let shown = view.active_view.clone();
        view.apply_list_seen(before.clone(), &shown);
        assert_eq!(view.list_seen.since, marked_at, "the same list");
        view.apply_list_seen(before.clone(), &ActiveView::MyWork);
        assert_eq!(view.list_seen.since, before.since, "another list");
    });
}

#[gpui::test]
fn mark_all_as_seen_leaves_a_list_that_is_not_on_screen_alone(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    let before = demo.read(|view| view.list_seen.since);
    demo.update(|view| view.active_view = ActiveView::Releases(ProjectKey::new("ARCH")));
    demo.cx.dispatch_action(MarkAllSeen);
    demo.cx.run_until_parked();
    assert_eq!(demo.read(|view| view.list_seen.since), before, "Releases");

    demo.update(|view| {
        view.active_view = view.listed_request.as_ref().expect("listed").view.clone();
    });
    demo.update_in(|view, window, cx| view.open_settings(window, cx));
    demo.update_in(|view, window, cx| view.on_mark_all_seen(&MarkAllSeen, window, cx));
    assert_eq!(demo.read(|view| view.list_seen.since), before, "Settings");
}

/// Issue IDs are only unique within a site, so what was opened on one says nothing of another.
#[gpui::test]
fn leaving_a_site_forgets_what_was_seen_there(cx: &mut TestAppContext) {
    let mut demo = open_with_new_issues(cx, |_| {});
    let key = unselected(&mut demo).remove(0);
    open_row(&mut demo, &key);
    assert!(!demo.read(|view| view.list_seen.opened.is_empty()));
    demo.update_in(|view, window, cx| view.leave_site(window, cx));
    assert_eq!(
        demo.read(|view| view.list_seen.clone()),
        ListSeen::default()
    );
}

#[gpui::test]
fn an_issue_others_changed_is_highlighted_until_it_is_opened_again(cx: &mut TestAppContext) {
    let mut demo = open_with_opened_issues(cx, |_| {});
    let (changed, not) = (IssueKey::new("ARCH-124"), IssueKey::new("ARCH-131"));
    wait_until_updated(&mut demo, &changed);
    let tint = Some(Hsla::from(Palette::dark().bg_updated));
    open_row(&mut demo, &not);
    assert_eq!(row_colour(&mut demo, &changed), tint);
    assert!(marked_updated(&mut demo, &changed));
    assert!(!marked_updated(&mut demo, &not));
    for key in listed(&mut demo) {
        assert!(!marked(&mut demo, &key), "{key} was opened, so is not new");
    }

    // Kept when the list is read again, and cleared everywhere once it is opened.
    show(&mut demo, ActiveView::MyWork);
    list_arch(&mut demo);
    assert!(marked_updated(&mut demo, &changed));
    open_row(&mut demo, &changed);
    assert!(!marked_updated(&mut demo, &changed));
    open_row(&mut demo, &not);
    assert_ne!(row_colour(&mut demo, &changed), tint);
    list_arch(&mut demo);
    assert!(!marked_updated(&mut demo, &changed));
}

#[gpui::test]
fn mark_all_as_seen_clears_updated_issues_too(cx: &mut TestAppContext) {
    let mut demo = open_with_opened_issues(cx, |_| {});
    let changed = IssueKey::new("ARCH-124");
    wait_until_updated(&mut demo, &changed);
    click(&mut demo, "mark-all-seen".into());
    assert!(!marked_updated(&mut demo, &changed));
    assert!(!drawn(&mut demo, "mark-all-seen".into()), "nothing is left");
    show(&mut demo, ActiveView::MyWork);
    let mine = listed(&mut demo);
    assert!(
        mine.iter().any(|key| marked_updated(&mut demo, key)),
        "My Work was not marked: {mine:?}"
    );
}

/// Nothing is asked of Jira for a highlight that is off, or for a list that shows none.
#[gpui::test]
fn updates_are_looked_for_only_where_they_would_show(cx: &mut TestAppContext) {
    let mut demo = open_with_opened_issues(cx, |highlights| highlights.updated_issues = false);
    let changed = IssueKey::new("ARCH-124");
    assert!(demo.read(|view| view.updates_task.is_none()), "turned off");
    assert!(!marked_updated(&mut demo, &changed));

    show(&mut demo, ActiveView::CustomJql("project = ARCH".into()));
    demo.update_in(|view, window, cx| view.open_settings(window, cx));
    demo.cx.simulate_resize(size(px(1440.0), px(2400.0)));
    demo.cx.run_until_parked();
    click(&mut demo, "set-highlight-updated".into());
    demo.press("escape");
    assert!(demo.read(|view| view.updates_task.is_none()), "typed query");

    // Turning it on looks at the list shown, without reading the list again.
    demo.update(|view| view.highlights.updated_issues = false);
    list_arch(&mut demo);
    assert!(demo.read(|view| view.updates_task.is_none()));
    demo.update_in(|view, window, cx| view.open_settings(window, cx));
    demo.cx.run_until_parked();
    click(&mut demo, "set-highlight-updated".into());
    demo.press("escape");
    wait_until_updated(&mut demo, &changed);
    assert!(marked_updated(&mut demo, &changed));
}

/// What was found on one site says nothing of the next, whose issues may have the same IDs.
#[gpui::test]
fn updates_found_for_a_site_since_left_are_dropped(cx: &mut TestAppContext) {
    let mut demo = open_with_opened_issues(cx, |_| {});
    let issues = demo.read(|view| view.issues.clone());
    demo.update_in(|view, window, cx| {
        let before = view.session_generation;
        view.leave_site(window, cx);
        assert!(view.updates_task.is_none());
        let late = HashMap::from([(issues[0].id.clone(), OpenedIssue::new(Utc::now()))]);
        view.take_updates(before, late, cx);
    });
    assert_eq!(
        demo.read(|view| view.list_seen.clone()),
        ListSeen::default()
    );
}

/// Jira's clock can be ahead of this device's, and a change found may be later than the list.
#[gpui::test]
fn mark_all_as_seen_covers_a_change_later_than_this_devices_clock(cx: &mut TestAppContext) {
    let mut demo = open_with_opened_issues(cx, |_| {});
    let changed = IssueKey::new("ARCH-124");
    wait_until_updated(&mut demo, &changed);
    let ahead = Utc::now() + chrono::Duration::minutes(5);
    demo.update(|view| {
        let issue = view.issues.iter().find(|issue| issue.key == changed);
        let id = issue.expect("listed").id.clone();
        let opened = view.list_seen.opened.get_mut(&id).expect("opened");
        opened.changed_at = Some(ahead);
    });
    demo.cx.dispatch_action(MarkAllSeen);
    demo.cx.run_until_parked();
    assert!(!marked_updated(&mut demo, &changed));
    wait_for_store(&mut demo, |seen| seen.since >= Some(ahead), &[]);
}

/// An opened issue is seen as of its last change shown, not of this device's clock, which may
/// be ahead of Jira's.
#[gpui::test]
fn an_opened_issue_is_seen_as_of_the_last_change_shown(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    list_arch(&mut demo);
    let key = unselected(&mut demo).remove(0);
    open_row(&mut demo, &key);
    let (id, shown) = demo.read(|view| {
        let detail = view.active_detail.as_ref().expect("shown");
        (detail.issue.id.clone(), detail.seen_through())
    });
    assert!(shown < Utc::now());
    let seen = demo.read(|view| view.list_seen.opened.get(&id).copied());
    assert_eq!(seen, Some(OpenedIssue::new(shown)));
    wait_for_store(
        &mut demo,
        |seen| seen.opened.get(&id) == Some(&OpenedIssue::new(shown)),
        std::slice::from_ref(&id),
    );
}
