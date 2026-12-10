//! What an issue tab's menu offers besides closing tabs (#29): pinning it, opening its issue's
//! pages in Jira, showing it in Hierarchy or the issue list, and copying its key.

use super::tabs_tests::{active_tab, four_tabs, keys, open_tab_keys, wait_for_reopened_tabs};
use super::*;

const SITE: &str = "https://example.atlassian.net";

/// Pin tab's place from the last item. The demo's disabled Open in Jira item is passed over.
const PIN: usize = 6;

/// The issue on the selected row.
fn selected_key(demo: &mut DemoWorkspace) -> Option<String> {
    demo.read(|view| {
        view.selected_index
            .and_then(|pos| view.filtered_issue(pos))
            .map(|issue| issue.key.to_string())
    })
}

/// Opens `key`'s tab menu and chooses its item `up` places from the last, going round once.
fn choose_from_last(demo: &mut DemoWorkspace, key: &str, up: usize) {
    let key = IssueKey::new(key);
    demo.update_in(move |view, window, cx| view.open_tab_menu(key, None, window, cx));
    demo.cx.run_until_parked();
    for _ in 0..up {
        demo.press("up");
    }
    demo.press("enter");
}

fn copied(demo: &DemoWorkspace) -> String {
    demo.cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("something is copied")
}

fn pinned(demo: &mut DemoWorkspace) -> Vec<IssueKey> {
    demo.read(|view| {
        view.open_tabs
            .iter()
            .filter(|t| t.pinned)
            .map(|t| t.key.clone())
            .collect()
    })
}

#[gpui::test]
fn the_tab_menu_copies_the_key_the_link_and_the_summary(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    let summary = demo.read(|view| {
        view.open_tabs
            .iter()
            .find(|t| t.key.as_str() == "ARCH-124")
            .map(|t| t.summary.clone())
            .expect("the tab")
    });
    assert_ne!(summary, "ARCH-124", "the tab is named");

    choose_from_last(&mut demo, "ARCH-124", 1);
    assert_eq!(copied(&demo), format!("ARCH-124 {summary}"));
    choose_from_last(&mut demo, "ARCH-124", 2);
    assert!(copied(&demo).ends_with("/browse/ARCH-124"));
    choose_from_last(&mut demo, "ARCH-124", 3);
    assert_eq!(copied(&demo), "ARCH-124");

    // A tab whose issue has not been read is named by its key, which is copied once.
    demo.update(|view| {
        if let Some(tab) = view.tab_mut(&IssueKey::new("ARCH-131")) {
            tab.summary = "ARCH-131".into();
        }
    });
    choose_from_last(&mut demo, "ARCH-131", 1);
    assert_eq!(copied(&demo), "ARCH-131");
    assert_eq!(
        active_tab(&mut demo),
        Some(IssueKey::new("ARCH-118")),
        "the active tab stays so"
    );
}

#[gpui::test]
fn the_tab_menu_opens_its_issues_pages_in_jira(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    as_live_site(&mut demo, SITE);
    let parent = demo
        .read(|view| {
            view.issues
                .iter()
                .find(|i| i.key.as_str() == "ARCH-131")
                .and_then(|i| i.parent_key.clone())
        })
        .expect("ARCH-131 has a parent");

    // ARCH-131's tab was reopened but not loaded, and its parent is known all the same.
    let key = IssueKey::new("ARCH-131");
    demo.update_in(move |view, window, cx| view.open_tab_menu(key, None, window, cx));
    demo.cx.run_until_parked();
    // Enter, as the submenu opens to the left here, at the right of the window, and the arrow
    // key that enters it follows the side.
    demo.press("up up up up up up enter");
    assert!(
        demo.read(|view| view.tab_menu.is_some()),
        "entering the submenu keeps the menu open"
    );
    demo.press("down enter");

    assert_eq!(
        demo.cx.opened_url(),
        Some(format!("{SITE}/browse/{parent}"))
    );
    assert!(demo.read(|view| view.tab_menu.is_none()));
}

/// With a tab menu open, the shortcut opens that tab's issue rather than the active one's.
#[gpui::test]
fn the_shortcut_opens_the_issue_of_the_tab_menu(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    as_live_site(&mut demo, SITE);
    let key = IssueKey::new("ARCH-131");
    demo.update_in(move |view, window, cx| view.open_tab_menu(key, None, window, cx));
    demo.cx.run_until_parked();

    demo.press("secondary-shift-o");

    assert_eq!(
        demo.cx.opened_url(),
        Some(format!("{SITE}/browse/ARCH-131"))
    );
    assert!(demo.read(|view| view.tab_menu.is_none()));
    assert!(workspace_focused(&mut demo));
}

#[gpui::test]
fn the_tab_menu_shows_its_issue_in_hierarchy(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    choose_from_last(&mut demo, "ARCH-131", 5);
    wait_for_hierarchy(&mut demo, "ARCH");
    assert_eq!(
        demo.read(|view| view.hierarchy_state.selected_node_key.clone()),
        Some(IssueKey::new("ARCH-131"))
    );
}

/// The issue is selected in the list on show, past a local filter that hides it, and the
/// active tab is left as it is.
#[gpui::test]
fn a_tabs_issue_is_revealed_in_the_list_on_show(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    let generation = demo.read(|view| view.list_generation);
    demo.press("secondary-f");
    demo.cx.simulate_input("ARCH-118");
    demo.cx.run_until_parked();
    assert_eq!(
        demo.read(|view| view.filtered_rows.len()),
        1,
        "the filter hides ARCH-131"
    );

    choose_from_last(&mut demo, "ARCH-131", 4);
    demo.cx.run_until_parked();

    assert_eq!(selected_key(&mut demo).as_deref(), Some("ARCH-131"));
    assert_eq!(active_tab(&mut demo), Some(IssueKey::new("ARCH-118")));
    assert_eq!(
        demo.read(|view| view.list_generation),
        generation,
        "the list is not read again"
    );
}

/// An issue the list does not hold is looked for in its project's list.
#[gpui::test]
fn a_tabs_issue_is_revealed_in_its_projects_list(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.update_in(|view, window, cx| {
        view.select_project(ProjectKey::new("PLAT"), ProjectPreset::All, window, cx);
    });
    demo.run_until("PLAT to be listed", |view| view.busy_label.is_none());

    choose_from_last(&mut demo, "ARCH-131", 4);
    demo.run_until("ARCH to be listed", |view| {
        view.busy_label.is_none() && view.active_project_key() == Some(ProjectKey::new("ARCH"))
    });

    assert_eq!(selected_key(&mut demo).as_deref(), Some("ARCH-131"));

    // One that is not there either is said not to be, rather than another row being chosen.
    demo.update_in(|view, window, cx| {
        view.reveal_in_list(IssueKey::new("ARCH-9999"), window, cx);
    });
    demo.run_until("ARCH to be listed again", |view| view.busy_label.is_none());
    assert!(
        demo.read(|view| view.toast_banner.clone())
            .is_some_and(|t| t.starts_with("ARCH-9999 is not among the issues listed")),
    );
}

#[gpui::test]
fn a_pinned_tab_stays_when_the_others_close(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    choose_from_last(&mut demo, "ARCH-110", PIN);
    assert_eq!(pinned(&mut demo), keys(&["ARCH-110"]));
    assert!(rendered(&mut demo, "tab-pinned-ARCH-110"));

    let on = IssueKey::new("ARCH-124");
    demo.update_in(move |view, window, cx| {
        view.close_tabs(crate::open_tabs::CloseScope::Others, Some(on), window, cx);
    });
    assert_eq!(open_tab_keys(&mut demo), keys(&["ARCH-110", "ARCH-124"]));

    // The same item unpins it.
    choose_from_last(&mut demo, "ARCH-110", PIN);
    assert!(pinned(&mut demo).is_empty());
    assert!(!rendered(&mut demo, "tab-pinned-ARCH-110"));
}

#[gpui::test]
fn pins_come_back_with_their_tabs(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
        prefs.open_tab_keys = keys(&["ARCH-110", "ARCH-118"]);
        prefs.active_tab_key = Some(IssueKey::new("ARCH-118"));
        prefs.pinned_tab_keys = keys(&["ARCH-110"]);
    });
    wait_for_reopened_tabs(&mut demo, IssueKey::new("ARCH-118"));
    assert_eq!(pinned(&mut demo), keys(&["ARCH-110"]));

    choose_from_last(&mut demo, "ARCH-118", PIN);
    stored_preferences_when(&mut demo, "both pins to be stored", |prefs| {
        prefs.pinned_tab_keys == keys(&["ARCH-110", "ARCH-118"])
    });
}

/// A list chosen while a reveal waits for its own is not searched for the issue.
#[gpui::test]
fn another_list_chosen_meanwhile_ends_the_reveal(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    demo.update_in(|view, window, cx| {
        view.reveal_in_list(IssueKey::new("ARCH-9999"), window, cx);
        assert!(view.reveal_when_listed.is_some(), "it waits for the list");
        view.select_project(ProjectKey::new("PLAT"), ProjectPreset::All, window, cx);
    });
    demo.run_until("PLAT to be listed", |view| view.busy_label.is_none());
    assert_eq!(demo.read(|view| view.toast_banner.clone()), None);
}

/// A tab opened from the list learns its issue's parent when the issue loads.
#[gpui::test]
fn a_loaded_tab_knows_its_parent(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let key = IssueKey::new("ARCH-131");
    open_tab_and_wait(&mut demo, &key);
    assert_eq!(
        demo.read(|view| {
            view.open_tabs
                .iter()
                .find(|t| t.key == key)
                .and_then(|t| t.parent_key.clone())
        }),
        Some(IssueKey::new("ARCH-116"))
    );
}

/// A dialog that appears without taking focus, as one shown for a background result may, closes
/// the menu, and focus left in the submenu returns to the workspace.
#[gpui::test]
fn a_dialog_opened_from_the_tab_submenu_gives_focus_back(cx: &mut TestAppContext) {
    let mut demo = four_tabs(cx);
    as_live_site(&mut demo, SITE);
    let key = IssueKey::new("ARCH-131");
    demo.update_in(move |view, window, cx| view.open_tab_menu(key, None, window, cx));
    demo.cx.run_until_parked();
    demo.press("up up up up up up enter");
    demo.update_in(|view, _, cx| {
        view.overlay = ActiveOverlay::Help;
        cx.notify();
    });
    demo.cx.run_until_parked();
    assert!(demo.read(|view| view.tab_menu.is_none()));
    assert!(workspace_focused(&mut demo));
}
