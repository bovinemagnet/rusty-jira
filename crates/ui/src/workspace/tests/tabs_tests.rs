//! The issue tabs kept between sessions, and closing several at once (#55).

use super::*;
use crate::open_tabs::CloseScope;

pub(super) fn keys(names: &[&str]) -> Vec<IssueKey> {
    names.iter().map(|name| IssueKey::new(*name)).collect()
}

pub(super) fn open_tab_keys(demo: &mut DemoWorkspace) -> Vec<IssueKey> {
    demo.read(|view| view.open_tabs.iter().map(|t| t.key.clone()).collect())
}

pub(super) fn active_tab(demo: &mut DemoWorkspace) -> Option<IssueKey> {
    demo.read(|view| view.active_tab_key.clone())
}

/// Opens `key` in a tab and waits for its issue to load.
fn open_tab(demo: &mut DemoWorkspace, key: &str) {
    let k = IssueKey::new(key);
    let open = k.clone();
    demo.update_in(move |view, window, cx| view.open_issue_in_tab(open, None, window, cx));
    demo.run_until("the tab's issue to load", move |view| {
        view.busy_label.is_none()
            && view
                .active_detail
                .as_ref()
                .is_some_and(|detail| detail.issue.key == k)
    });
}

/// Waits until the stored tabs are `tabs`, with `active` active.
fn stored_tabs(demo: &mut DemoWorkspace, tabs: &[&str], active: Option<&str>) {
    let tabs = keys(tabs);
    let active = active.map(IssueKey::new);
    stored_preferences_when(demo, "the tabs to be stored", |prefs| {
        prefs.open_tab_keys == tabs && prefs.active_tab_key == active
    });
}

/// A workspace whose saved tabs are `tabs`, with `active` active, waited on until the active
/// tab has loaded.
fn reopened_with(cx: &mut TestAppContext, tabs: &[&str], active: &str) -> DemoWorkspace {
    let saved = keys(tabs);
    let active_key = IssueKey::new(active);
    let stored_active = active_key.clone();
    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, move |prefs| {
        prefs.open_tab_keys = saved;
        prefs.active_tab_key = Some(stored_active);
    });
    wait_for_reopened_tabs(&mut demo, active_key);
    demo
}

/// Waits until start-up has listed issues and loaded `active`'s tab.
pub(super) fn wait_for_reopened_tabs(demo: &mut DemoWorkspace, active: IssueKey) {
    demo.run_until("the reopened tab to load", move |view| {
        view.busy_label.is_none()
            && !view.issues.is_empty()
            && view
                .active_detail
                .as_ref()
                .is_some_and(|detail| detail.issue.key == active)
    });
}

#[gpui::test]
fn opening_switching_and_closing_tabs_stores_them(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let first = active_tab(&mut demo).expect("start-up opens an issue");
    open_tab(&mut demo, "ARCH-118");
    open_tab(&mut demo, "ARCH-110");
    stored_tabs(
        &mut demo,
        &[first.as_str(), "ARCH-118", "ARCH-110"],
        Some("ARCH-110"),
    );

    open_tab(&mut demo, "ARCH-118");
    stored_tabs(
        &mut demo,
        &[first.as_str(), "ARCH-118", "ARCH-110"],
        Some("ARCH-118"),
    );

    demo.update_in(|view, window, cx| view.close_tab(IssueKey::new("ARCH-110"), false, window, cx));
    stored_tabs(&mut demo, &[first.as_str(), "ARCH-118"], Some("ARCH-118"));
}

/// A quick tab change and a theme change both persist: each write changes only its own
/// fields (#6).
#[gpui::test]
fn a_tab_change_and_a_theme_change_are_both_stored(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let first = active_tab(&mut demo).expect("start-up opens an issue");

    demo.update_in(|view, window, cx| {
        view.open_issue_in_tab(IssueKey::new("ARCH-118"), None, window, cx);
    });
    demo.cx.dispatch_action(UseLightTheme);

    stored_preferences_when(&mut demo, "the tab and the theme to be stored", |prefs| {
        prefs.theme == ThemePreference::Light
            && prefs.open_tab_keys == keys(&[first.as_str(), "ARCH-118"])
            && prefs.active_tab_key == Some(IssueKey::new("ARCH-118"))
    });
}

/// Quit with A, B and C open and B active: on restart, A, B and C are open, B is active, and
/// only B has loaded.
#[gpui::test]
fn the_last_sessions_tabs_reopen_with_only_the_active_one_loaded(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let first = active_tab(&mut demo).expect("start-up opens an issue");
    demo.update_in(|view, window, cx| {
        let first = first.clone();
        view.close_tab(first, true, window, cx);
    });
    for key in ["ARCH-110", "ARCH-124", "ARCH-118"] {
        open_tab(&mut demo, key);
    }
    open_tab(&mut demo, "ARCH-124");
    stored_tabs(
        &mut demo,
        &["ARCH-110", "ARCH-124", "ARCH-118"],
        Some("ARCH-124"),
    );

    let mut demo = restart(cx, demo);
    wait_for_reopened_tabs(&mut demo, IssueKey::new("ARCH-124"));

    assert_eq!(
        open_tab_keys(&mut demo),
        keys(&["ARCH-110", "ARCH-124", "ARCH-118"])
    );
    assert_eq!(active_tab(&mut demo), Some(IssueKey::new("ARCH-124")));
    assert_eq!(
        demo.read(|view| view.detail_loads.clone()),
        keys(&["ARCH-124"]),
        "only the active tab's issue is loaded"
    );
    // The others are named, though not loaded, and still marked as reopened, so a first load
    // that finds the issue gone drops them quietly; the loaded one no longer is.
    demo.read(|view| {
        for tab in &view.open_tabs {
            assert_ne!(tab.summary, tab.key.as_str(), "{} has its summary", tab.key);
            assert_eq!(tab.reopened, tab.key.as_str() != "ARCH-124", "{}", tab.key);
        }
    });

    // Another loads when first chosen.
    open_tab(&mut demo, "ARCH-110");
    assert_eq!(
        demo.read(|view| view.detail_loads.clone()),
        keys(&["ARCH-124", "ARCH-110"])
    );
}

/// Tabs whose issues cannot be read are dropped with one notice, and the tab chosen in their
/// place is the last one that can be.
#[gpui::test]
fn tabs_whose_issues_are_gone_are_dropped_with_one_notice(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
        prefs.open_tab_keys = keys(&["ARCH-110", "NOPE-1", "ARCH-118", "NOPE-2"]);
        prefs.active_tab_key = Some(IssueKey::new("NOPE-2"));
    });
    wait_for_reopened_tabs(&mut demo, IssueKey::new("ARCH-118"));

    assert_eq!(open_tab_keys(&mut demo), keys(&["ARCH-110", "ARCH-118"]));
    demo.read(|view| {
        let notice = view.toast_banner.clone().unwrap_or_default();
        assert!(notice.contains("2 tabs"), "{notice}");
        assert_eq!(view.error_banner, None, "no error is shown for them");
    });
    stored_tabs(&mut demo, &["ARCH-110", "ARCH-118"], Some("ARCH-118"));
}

/// A reopened tab not checked at start-up, as when Jira's search failed, is dropped quietly
/// when its first load finds the issue gone.
#[gpui::test]
fn a_reopened_tab_whose_issue_is_gone_is_dropped_when_opened(cx: &mut TestAppContext) {
    let mut demo = reopened_with(cx, &["ARCH-110", "ARCH-118"], "ARCH-118");
    demo.update(|view| {
        view.open_tabs.push(OpenIssueTab {
            key: IssueKey::new("NOPE-9"),
            summary: "NOPE-9".into(),
            dirty: false,
            draft: None,
            conflict: None,
            unavailable: false,
            reopened: true,
            pinned: false,
            parent_key: None,
        });
    });

    demo.update_in(|view, window, cx| {
        view.open_issue_in_tab(IssueKey::new("NOPE-9"), None, window, cx);
    });
    demo.run_until("the gone tab to be dropped", |view| {
        view.busy_label.is_none() && !view.open_tabs.iter().any(|t| t.key.as_str() == "NOPE-9")
    });

    demo.read(|view| {
        assert_eq!(view.error_banner, None);
        let notice = view.toast_banner.clone().unwrap_or_default();
        assert!(notice.contains("NOPE-9"), "{notice}");
        assert_eq!(view.active_tab_key, Some(IssueKey::new("ARCH-118")));
    });
}

/// A tab opened while the saved tabs are read wins: the saved active tab is not opened over
/// it.
#[gpui::test]
fn a_tab_opened_during_start_up_stays_active(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let prefs = WorkspacePreferences {
        open_tab_keys: keys(&["ARCH-110", "ARCH-118"]),
        active_tab_key: Some(IssueKey::new("ARCH-110")),
        ..WorkspacePreferences::default()
    };

    // In one update, so the saved tabs' read cannot finish between the two.
    demo.update_in(move |view, window, cx| {
        view.open_tabs.clear();
        view.detail_loads.clear();
        view.reopen_saved_tabs(&prefs, window, cx);
        view.open_issue_in_tab(IssueKey::new("ARCH-131"), None, window, cx);
    });
    wait_for_reopened_tabs(&mut demo, IssueKey::new("ARCH-131"));
    demo.run_until("the saved tabs to be named", |view| {
        view.open_tabs.iter().all(|t| t.summary != t.key.as_str())
    });

    assert_eq!(active_tab(&mut demo), Some(IssueKey::new("ARCH-131")));
    assert_eq!(
        demo.read(|view| view.detail_loads.clone()),
        keys(&["ARCH-131"]),
        "the saved active tab is not loaded over the one chosen"
    );
}

/// The demo workspace and a connected site each keep their own tabs.
#[gpui::test]
fn each_site_keeps_its_own_tabs(cx: &mut TestAppContext) {
    let mut demo = reopened_with(cx, &["ARCH-110", "ARCH-118"], "ARCH-110");

    let server = mock_live_site(&demo, LiveSite::default());
    connect_from_settings(&mut demo, &server);
    demo.read(|view| {
        assert!(
            !view
                .open_tabs
                .iter()
                .any(|t| ["ARCH-110", "ARCH-118"].contains(&t.key.as_str())),
            "the demo's tabs are not shown on the live site"
        );
    });

    demo.cx.dispatch_action(UseDemoWorkspace);
    wait_for_reopened_tabs(&mut demo, IssueKey::new("ARCH-110"));
    assert_eq!(open_tab_keys(&mut demo), keys(&["ARCH-110", "ARCH-118"]));

    // Until a site's saved tabs are back, nothing is stored over them.
    demo.update_in(|view, window, cx| view.leave_site(window, cx));
    assert_eq!(demo.read(|view| view.stored_tabs.clone()), None);
}

/// A workspace reopened with tabs ARCH-110, ARCH-118, ARCH-124 and ARCH-131, ARCH-118 active.
pub(super) fn four_tabs(cx: &mut TestAppContext) -> DemoWorkspace {
    reopened_with(
        cx,
        &["ARCH-110", "ARCH-118", "ARCH-124", "ARCH-131"],
        "ARCH-118",
    )
}

/// Marks `key`'s tab as holding unsaved edits.
fn mark_unsaved(demo: &mut DemoWorkspace, key: &str) {
    let key = IssueKey::new(key);
    demo.update(move |view| {
        if let Some(tab) = view.tab_mut(&key) {
            tab.dirty = true;
            tab.draft = Some(TabDraft {
                comment: "half a thought".into(),
                ..TabDraft::default()
            });
        }
    });
}

#[gpui::test]
fn each_close_action_closes_its_tabs_and_keeps_a_sensible_one_active(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.update_in(|view, window, cx| {
        view.close_tabs(
            CloseScope::ToTheRight,
            Some(IssueKey::new("ARCH-124")),
            window,
            cx,
        );
    });
    assert_eq!(
        open_tab_keys(&mut demo),
        keys(&["ARCH-110", "ARCH-118", "ARCH-124"])
    );
    assert_eq!(active_tab(&mut demo), Some(IssueKey::new("ARCH-118")));

    // Closing the active tab makes the chosen one active.
    demo.update_in(|view, window, cx| {
        view.close_tabs(
            CloseScope::ToTheLeft,
            Some(IssueKey::new("ARCH-124")),
            window,
            cx,
        );
    });
    assert_eq!(open_tab_keys(&mut demo), keys(&["ARCH-124"]));
    assert_eq!(active_tab(&mut demo), Some(IssueKey::new("ARCH-124")));
    stored_tabs(&mut demo, &["ARCH-124"], Some("ARCH-124"));

    open_tab(&mut demo, "ARCH-110");
    demo.update_in(|view, window, cx| {
        view.close_tabs(
            CloseScope::Others,
            Some(IssueKey::new("ARCH-124")),
            window,
            cx,
        );
    });
    assert_eq!(open_tab_keys(&mut demo), keys(&["ARCH-124"]));
    assert_eq!(active_tab(&mut demo), Some(IssueKey::new("ARCH-124")));

    demo.cx.dispatch_action(CloseAllTabs);
    assert!(open_tab_keys(&mut demo).is_empty());
    demo.read(|view| {
        assert_eq!(view.active_tab_key, None);
        assert!(view.active_detail.is_none());
    });
    stored_tabs(&mut demo, &[], None);
}

/// An issue still loading when every tab closes is not shown when it arrives: the inspector
/// stays empty, as on a slow machine where `CloseAllTabs` comes before the load finishes.
#[gpui::test]
fn closing_every_tab_drops_an_issue_still_loading(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.update_in(|view, window, cx| {
        // Closing the active tab makes ARCH-124 active, which starts loading it.
        view.close_tabs(
            CloseScope::ToTheLeft,
            Some(IssueKey::new("ARCH-124")),
            window,
            cx,
        );
        assert!(view.detail_task.is_some(), "ARCH-124 should be loading");
        view.close_tabs(CloseScope::All, None, window, cx);
    });
    demo.run_until("the load to finish or stop", |view| {
        view.detail_task
            .as_ref()
            .is_none_or(tokio::task::AbortHandle::is_finished)
    });
    demo.cx.run_until_parked();

    demo.read(|view| {
        assert!(view.open_tabs.is_empty());
        assert!(
            view.active_detail.is_none(),
            "the closed tab's issue is shown"
        );
        assert_eq!(view.busy_label, None);
    });
}

/// Closing every tab leaves another operation's busy label alone: only the label of the load
/// it stops goes.
#[gpui::test]
fn closing_every_tab_keeps_another_operations_busy_label(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.update_in(|view, window, cx| {
        view.busy_label = Some("Saving ARCH-131…".into());
        view.close_tabs(CloseScope::All, None, window, cx);
    });
    assert_eq!(
        demo.read(|view| view.busy_label.clone()),
        Some("Saving ARCH-131…".to_owned())
    );
}

/// One confirmation covers every tab with unsaved edits, and its three answers do as they say.
#[gpui::test]
fn one_confirmation_covers_every_unsaved_tab(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    mark_unsaved(&mut demo, "ARCH-110");
    mark_unsaved(&mut demo, "ARCH-131");

    demo.cx.dispatch_action(CloseAllTabs);
    assert_eq!(
        open_tab_keys(&mut demo).len(),
        4,
        "nothing closes before the answer"
    );
    assert!(rendered(&mut demo, "close-tabs-prompt"));
    let prompt = demo.read(|view| view.close_tabs_prompt_text());
    assert!(
        prompt.contains("ARCH-110") && prompt.contains("ARCH-131"),
        "{prompt}"
    );

    click(&mut demo, "close-tabs-cancel".to_owned());
    assert_eq!(open_tab_keys(&mut demo).len(), 4);
    assert!(!rendered(&mut demo, "close-tabs-prompt"));

    demo.cx.dispatch_action(CloseAllTabs);
    click(&mut demo, "close-tabs-keep-unsaved".to_owned());
    assert_eq!(open_tab_keys(&mut demo), keys(&["ARCH-110", "ARCH-131"]));
    assert!(
        demo.read(|view| view
            .active_tab_key
            .as_ref()
            .is_some_and(|key| ["ARCH-110", "ARCH-131"].contains(&key.as_str()))),
        "an unsaved tab kept open is active"
    );

    demo.cx.dispatch_action(CloseAllTabs);
    click(&mut demo, "close-tabs-close-all".to_owned());
    assert!(open_tab_keys(&mut demo).is_empty());
}

/// A save in flight is not cancelled by closing its tab with the others.
#[gpui::test]
fn closing_tabs_leaves_a_write_in_flight_to_finish(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.update(|view| {
        view.writes_in_flight.insert(IssueKey::new("ARCH-118"));
    });

    demo.update_in(|view, window, cx| {
        view.close_tabs(CloseScope::All, None, window, cx);
    });

    assert!(demo.read(|view| view.writes_in_flight.contains(&IssueKey::new("ARCH-118"))));
}

#[gpui::test]
fn right_clicking_a_tab_opens_its_menu(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    let bounds = demo
        .cx
        .debug_bounds("tab-open-ARCH-124")
        .expect("the tab is shown");
    demo.cx.simulate_mouse_down(
        bounds.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    demo.cx.run_until_parked();
    assert_eq!(
        demo.read(|view| view.tab_menu.as_ref().map(|m| m.key.clone())),
        Some(IssueKey::new("ARCH-124"))
    );

    // Close tab, Close other tabs, Close tabs to the left, then to the right.
    demo.press("down down down down enter");
    assert_eq!(
        open_tab_keys(&mut demo),
        keys(&["ARCH-110", "ARCH-118", "ARCH-124"])
    );
    assert!(demo.read(|view| view.tab_menu.is_none()), "the menu closes");
}

/// Go › Tabs focuses the tab strip, where Shift+F10 opens the active tab's menu.
#[gpui::test]
fn the_keyboard_opens_the_active_tabs_menu(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.cx.dispatch_action(FocusTabs);
    let view = demo.view.clone();
    assert!(
        demo.cx
            .update(|window, cx| view.read(cx).tabs_focus.is_focused(window)),
        "the tab strip has focus"
    );
    assert!(rendered(&mut demo, "tab-focused-ARCH-118"));

    // Esc leaves the strip, as it leaves the sidebar's projects.
    demo.press("escape");
    assert!(!rendered(&mut demo, "tab-focused-ARCH-118"));
    demo.cx.dispatch_action(FocusTabs);

    demo.press("shift-f10");
    assert_eq!(
        demo.read(|view| view.tab_menu.as_ref().map(|m| m.key.clone())),
        Some(IssueKey::new("ARCH-118"))
    );
    // Close tab, then Close other tabs.
    demo.press("down down enter");
    assert_eq!(open_tab_keys(&mut demo), keys(&["ARCH-118"]));
}

#[gpui::test]
fn the_close_all_shortcut_dispatches_its_action(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.press("secondary-shift-w");
    assert!(open_tab_keys(&mut demo).is_empty());
}

/// Reopening tabs at start-up does not move the app off the screen it reopens on.
#[gpui::test]
fn tabs_reopened_on_hierarchy_leave_it_on_screen(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
        prefs.last_view = Some(project_view("ARCH", ProjectScreen::Hierarchy));
        prefs.open_tab_keys = keys(&["ARCH-110", "ARCH-118"]);
        prefs.active_tab_key = Some(IssueKey::new("ARCH-118"));
    });

    demo.run_until("the reopened tab to load on Hierarchy", |view| {
        view.busy_label.is_none()
            && view
                .active_detail
                .as_ref()
                .is_some_and(|detail| detail.issue.key.as_str() == "ARCH-118")
    });
    demo.cx.run_until_parked();

    assert_eq!(
        demo.read(|view| view.active_view.clone()),
        ActiveView::Hierarchy(ProjectKey::new("ARCH"))
    );
}

/// Clicking a tab focuses the tab strip; once another screen replaces it, the shortcuts still
/// work.
#[gpui::test]
fn shortcuts_work_after_leaving_a_clicked_tab_for_hierarchy(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    click(&mut demo, "tab-open-ARCH-110".to_owned());
    demo.update_in(|view, window, cx| {
        view.open_hierarchy(ProjectKey::new("ARCH"), None, window, cx);
    });
    demo.run_until("Hierarchy to show", |view| {
        matches!(view.active_view, ActiveView::Hierarchy(_)) && view.busy_label.is_none()
    });

    assert_shortcuts_work(&mut demo, "a tab was clicked before Hierarchy opened");
}

/// Go › Tabs does nothing where the tab strip is not shown, so focus is not lost there.
#[gpui::test]
fn focusing_tabs_on_hierarchy_keeps_the_shortcuts_working(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
        prefs.last_view = Some(project_view("ARCH", ProjectScreen::Hierarchy));
        prefs.open_tab_keys = keys(&["ARCH-110", "ARCH-118"]);
        prefs.active_tab_key = Some(IssueKey::new("ARCH-118"));
    });
    demo.run_until("the reopened tab to load on Hierarchy", |view| {
        view.busy_label.is_none() && view.active_detail.is_some()
    });

    demo.cx.dispatch_action(FocusTabs);

    assert_shortcuts_work(&mut demo, "Go › Tabs was chosen on Hierarchy");
}

/// Whether `key`'s tab is shown in full within the tab strip.
fn tab_in_view(demo: &mut DemoWorkspace, key: &str) -> bool {
    let strip = demo.cx.debug_bounds("tab-strip").expect("the tab strip");
    let selector: &'static str = Box::leak(format!("tab-open-{key}").into_boxed_str());
    let tab = demo.cx.debug_bounds(selector).expect("the tab");
    tab.left() >= strip.left() && tab.right() <= strip.right()
}

/// When more tabs are open than the issue panel shows, the strip scrolls sideways to keep the
/// active tab in view, whether it is chosen or newly opened, including once a new tab's
/// summary has loaded and widened it (#21).
#[gpui::test]
fn the_active_tab_is_scrolled_into_view(cx: &mut TestAppContext) {
    let open = ["ARCH-110", "ARCH-112", "ARCH-116", "ARCH-118", "ARCH-119"];
    let mut demo = reopened_with(cx, &open, "ARCH-110");
    demo.cx.simulate_resize(gpui::size(px(1100.0), px(900.0)));
    demo.cx.run_until_parked();
    assert!(tab_in_view(&mut demo, "ARCH-110"));
    assert!(!tab_in_view(&mut demo, "ARCH-119"), "the strip overflows");

    open_tab(&mut demo, "ARCH-119");
    assert!(tab_in_view(&mut demo, "ARCH-119"), "a chosen tab");

    open_tab(&mut demo, "ARCH-110");
    assert!(tab_in_view(&mut demo, "ARCH-110"), "back to the first");

    open_tab(&mut demo, "ARCH-121");
    assert!(tab_in_view(&mut demo, "ARCH-121"), "a newly opened tab");
}

/// The strip scrolls only when the active tab changes: a redraw does not undo the user
/// scrolling it away from the active tab (#21).
#[gpui::test]
fn a_redraw_keeps_the_strip_where_the_user_scrolled_it(cx: &mut TestAppContext) {
    let open = ["ARCH-110", "ARCH-112", "ARCH-116", "ARCH-118", "ARCH-119"];
    let mut demo = reopened_with(cx, &open, "ARCH-110");
    demo.cx.simulate_resize(gpui::size(px(1100.0), px(900.0)));
    demo.cx.run_until_parked();
    open_tab(&mut demo, "ARCH-119");
    assert!(tab_in_view(&mut demo, "ARCH-119"));

    // As if the user scrolled the strip back to its start.
    demo.update(|view| view.tab_scroll.set_offset(gpui::point(px(0.0), px(0.0))));
    update_and_redraw(&mut demo, |_| {});

    assert!(tab_in_view(&mut demo, "ARCH-110"));
    assert!(
        !tab_in_view(&mut demo, "ARCH-119"),
        "the user's scroll is kept"
    );
}
