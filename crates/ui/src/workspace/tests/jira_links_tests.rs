//! Opening Jira's pages in the browser (#29).

use super::*;

const SITE: &str = "https://example.atlassian.net";

/// The seeded workspace, taken for a live site at [`SITE`]: nothing is opened from the demo.
fn live(cx: &mut TestAppContext) -> DemoWorkspace {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    as_live_site(&mut demo, SITE);
    demo
}

fn active_key(demo: &mut DemoWorkspace) -> IssueKey {
    demo.read(|view| view.active_tab_key.clone())
        .expect("an issue is open")
}

fn opened(demo: &DemoWorkspace) -> Option<String> {
    demo.cx.opened_url()
}

fn toast(demo: &mut DemoWorkspace) -> String {
    demo.read(|view| view.toast_banner.clone())
        .unwrap_or_default()
}

/// Right-clicks, or clicks with Ctrl/Cmd held, the centre of `selector`.
fn click_with(
    demo: &mut DemoWorkspace,
    selector: &str,
    button: gpui::MouseButton,
    secondary: bool,
) {
    let selector: &'static str = selector.to_owned().leak();
    let bounds = demo
        .cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} was not rendered"));
    let modifiers = if secondary {
        demo.cx.update(|_, cx| gpui::Modifiers::secondary_key(cx))
    } else {
        gpui::Modifiers::none()
    };
    demo.cx
        .simulate_mouse_down(bounds.center(), button, modifiers);
    demo.cx
        .simulate_mouse_up(bounds.center(), button, modifiers);
    demo.cx.run_until_parked();
}

fn secondary_click(demo: &mut DemoWorkspace, selector: &str) {
    click_with(demo, selector, gpui::MouseButton::Left, true);
}

/// Opens the row menu of `key` and moves to its Open in Jira submenu, the menu's last item.
fn open_row_submenu(demo: &mut DemoWorkspace, key: &str) {
    right_click_row(demo, key);
    demo.press("up right");
}

#[gpui::test]
fn the_shortcut_opens_the_active_issue(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    let key = active_key(&mut demo);

    demo.press("secondary-shift-o");

    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/{key}")));
    assert_eq!(toast(&mut demo), format!("Opening {key} in your browser"));
}

/// On Hierarchy the inspector is not shown, so the shortcut follows the selected node.
#[gpui::test]
fn on_hierarchy_the_shortcut_opens_the_selected_node(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    right_click_row(&mut demo, "ARCH-118");
    demo.press("down down enter");
    wait_for_hierarchy(&mut demo, "ARCH");

    demo.press("secondary-shift-o");

    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/ARCH-118")));
}

/// The menu's issue, not the one open behind it, and the menu closes with focus kept.
#[gpui::test]
fn with_a_row_menu_open_the_shortcut_opens_its_issue(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    assert_ne!(active_key(&mut demo), IssueKey::new("ARCH-131"));
    right_click_row(&mut demo, "ARCH-131");

    demo.press("secondary-shift-o");

    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/ARCH-131")));
    assert_eq!(row_menu_issue(&mut demo), None, "the menu closes");
    assert!(workspace_focused(&mut demo));
}

#[gpui::test]
fn nothing_is_opened_behind_a_dialog(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    demo.press("f1");
    demo.press("secondary-shift-o");
    assert_eq!(opened(&demo), None);
}

/// The row menu's submenu acts on the right-clicked issue, from the keyboard, and the menu
/// closes with focus back on the workspace.
#[gpui::test]
fn the_row_menu_opens_each_page_of_the_clicked_issue(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    let parent = demo
        .read(|view| {
            view.issues
                .iter()
                .find(|i| i.key.as_str() == "ARCH-131")
                .and_then(|i| i.parent_key.clone())
        })
        .expect("ARCH-131 has a parent");

    for (presses, page) in [
        ("enter", "ARCH-131"),
        ("down enter", parent.as_str()),
        ("down down enter", "ARCH"),
    ] {
        open_row_submenu(&mut demo, "ARCH-131");
        assert!(
            row_menu_issue(&mut demo).is_some(),
            "entering the submenu keeps the menu open"
        );
        demo.press(presses);
        assert_eq!(opened(&demo), Some(format!("{SITE}/browse/{page}")));
        assert_eq!(row_menu_issue(&mut demo), None, "the menu closes");
        assert!(workspace_focused(&mut demo));
    }
}

/// A shortcut that opens a dialog from inside the submenu still leaves the shortcuts working.
#[gpui::test]
fn a_dialog_opened_from_the_submenu_gives_focus_back(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    open_row_submenu(&mut demo, "ARCH-131");
    demo.press("secondary-,");
    assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
    assert_eq!(row_menu_issue(&mut demo), None);
    demo.press("escape");
    demo.press("secondary-k");
    assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    demo.press("escape");

    // Nor is focus left in the submenu by a dialog that appears without taking it, as one shown
    // for a background result may.
    open_row_submenu(&mut demo, "ARCH-131");
    demo.update_in(|view, _, cx| {
        view.overlay = ActiveOverlay::Help;
        cx.notify();
    });
    demo.cx.run_until_parked();
    assert_eq!(row_menu_issue(&mut demo), None);
    assert!(workspace_focused(&mut demo));
}

#[gpui::test]
fn the_inspector_button_opens_the_issue_and_its_menu_the_rest(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    let key = active_key(&mut demo);

    click(&mut demo, "insp-open-jira".to_owned());
    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/{key}")));

    click_with(&mut demo, "insp-open-jira", gpui::MouseButton::Right, false);
    assert_eq!(row_menu_issue(&mut demo), Some(key));
    // Issue, Parent if it has one, Project, then Board, which is a submenu.
    demo.press("up up enter");
    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/ARCH")));
}

#[gpui::test]
fn a_secondary_click_opens_a_row_a_tab_or_the_inspector_key(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    let key = active_key(&mut demo);
    let selected = demo.read(|view| view.selected_index);

    secondary_click(&mut demo, "issue-row-ARCH-131");
    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/ARCH-131")));
    assert_eq!(active_key(&mut demo), key, "no tab is opened");
    assert_eq!(demo.read(|view| view.selected_index), selected);

    secondary_click(&mut demo, "insp-key");
    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/{key}")));

    click(&mut demo, "issue-row-ARCH-131".to_owned());
    demo.run_until("the issue to open", |view| view.busy_label.is_none());
    assert_eq!(active_key(&mut demo).as_str(), "ARCH-131");
    secondary_click(&mut demo, &format!("tab-open-{key}"));
    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/{key}")));
    assert_eq!(
        active_key(&mut demo).as_str(),
        "ARCH-131",
        "the tab clicked is not made active"
    );
}

/// The demo has no Jira site, so nothing is opened from it, and each way says why.
#[gpui::test]
fn the_demo_opens_nothing_and_says_why(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let reason = "The demo workspace has no Jira site to open.";

    click(&mut demo, "insp-open-jira".to_owned());
    assert_eq!(toast(&mut demo), reason);

    demo.update(|view| view.toast_banner = None);
    demo.press("secondary-shift-o");
    assert_eq!(toast(&mut demo), reason);

    demo.update(|view| view.toast_banner = None);
    secondary_click(&mut demo, "issue-row-ARCH-131");
    assert_eq!(toast(&mut demo), reason);

    // The disabled item is passed over: the menu's last item is the one before it. The
    // favourite shows once storage confirms it, which runs on Tokio, so wait for it.
    right_click_row(&mut demo, "ARCH-131");
    demo.press("up right enter");
    demo.run_until("Add to favourites to be chosen and stored", |view| {
        view.is_favourite_issue(&IssueKey::new("ARCH-131"))
    });

    click_with(&mut demo, "insp-open-jira", gpui::MouseButton::Right, false);
    assert_eq!(row_menu_issue(&mut demo), None, "no menu of pages");
    assert_eq!(opened(&demo), None);
}

/// An address that is not an https page of the connected site is refused, not opened.
#[gpui::test]
fn only_the_connected_sites_https_pages_are_opened(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    as_live_site(&mut demo, "http://example.atlassian.net");

    demo.press("secondary-shift-o");

    assert_eq!(opened(&demo), None);
    assert!(
        demo.read(|view| view.error_banner.clone())
            .is_some_and(|e| e.contains("https")),
    );
}

/// The page is the browser's to load, so working offline does not stop it.
#[gpui::test]
fn offline_the_issue_still_opens(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    demo.update(|view| {
        if let Some(connection) = &mut view.connection {
            connection.offline = true;
        }
    });
    let key = active_key(&mut demo);
    demo.press("secondary-shift-o");
    assert_eq!(opened(&demo), Some(format!("{SITE}/browse/{key}")));
}

/// The boards are asked for when their submenu is first shown, then kept for the project.
#[gpui::test]
fn the_board_submenu_lists_the_projects_boards(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    let arch = ProjectKey::new("ARCH");

    open_row_submenu(&mut demo, "ARCH-131");
    demo.press("down");
    assert!(
        demo.read(|view| view.project_boards.is_empty()),
        "nothing is asked until the Board submenu is shown"
    );
    demo.press("up up right");
    let listed = arch.clone();
    demo.run_until("the boards to be listed", move |view| {
        view.project_boards.contains_key(&listed)
    });
    demo.cx.run_until_parked();

    // The seeded boards, by name: Architecture backlog (84), then Architecture sprint (92).
    demo.press("down down enter");
    assert_eq!(
        opened(&demo),
        Some(format!("{SITE}/secure/RapidBoard.jspa?rapidView=92"))
    );
    assert_eq!(
        toast(&mut demo),
        "Opening Architecture sprint in your browser"
    );
    assert_eq!(row_menu_issue(&mut demo), None, "every menu closes");
    assert!(workspace_focused(&mut demo));

    // Kept for the project: there at once, and chosen without waiting.
    open_row_submenu(&mut demo, "ARCH-118");
    demo.press("up right enter");
    assert_eq!(
        opened(&demo),
        Some(format!("{SITE}/secure/RapidBoard.jspa?rapidView=84"))
    );

    // A refresh asks again.
    demo.press("secondary-r");
    assert!(demo.read(|view| view.project_boards.is_empty()));
}

/// Boards Jira refuses are said to be unavailable, with why, and are asked for again by the
/// next menu rather than remembered as none.
#[gpui::test]
fn refused_boards_are_unavailable_and_asked_for_again(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let server = mock_live_site(
        &demo,
        LiveSite {
            listed: vec![LIVE_ISSUE, LIVE_OTHER_ISSUE],
            ..Default::default()
        },
    );
    demo.runtime.block_on(
        Mock::given(method("GET"))
            .and(path("/rest/agile/1.0/board"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server),
    );
    connect_from_settings(&mut demo, &server);
    demo.update(|view| view.overlay = ActiveOverlay::None);
    demo.cx.run_until_parked();

    for asked in 1..=2 {
        open_row_submenu(&mut demo, LIVE_ISSUE);
        demo.press("up right");
        demo.run_until("the refusal to be shown", move |view| {
            view.boards_refused == asked
        });
        assert_eq!(requests_naming(&demo, &server, "agile"), asked);
        assert!(demo.read(|view| view.project_boards.is_empty()));
        demo.press("escape");
        assert_eq!(row_menu_issue(&mut demo), None);
    }
}

#[test]
fn each_failure_to_list_boards_is_explained() {
    use super::super::jira_links::boards_unavailable;
    for (error, why) in [
        (
            JiraError::Offline {
                operation: "list boards".into(),
            },
            "offline",
        ),
        (JiraError::Forbidden("no".into()), "no access"),
        (JiraError::NotFound("no".into()), "not found"),
        (JiraError::Unauthorized("no".into()), "sign-in rejected"),
        (
            JiraError::Transient {
                status: Some(503),
                message: "busy".into(),
            },
            "could not be read",
        ),
    ] {
        let label = boards_unavailable(&error);
        assert!(label.contains(why), "{error:?}: {label}");
    }
}

/// A project with no boards says so, and its Board submenu has nothing to choose.
#[gpui::test]
fn a_project_without_boards_says_so(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    let plat = ProjectKey::new("PLAT");
    demo.update_in(|view, window, cx| {
        view.select_project(ProjectKey::new("PLAT"), ProjectPreset::All, window, cx);
    });
    demo.run_until("PLAT to be listed", |view| view.busy_label.is_none());
    let key = demo
        .read(|view| view.filtered_issue(0).map(|i| i.key.to_string()))
        .expect("PLAT has issues");

    open_row_submenu(&mut demo, &key);
    demo.press("up right");
    let listed = plat.clone();
    demo.run_until("the boards to be listed", move |view| {
        view.project_boards.contains_key(&listed)
    });
    demo.cx.run_until_parked();
    demo.press("down enter");

    assert_eq!(demo.read(|view| view.project_boards[&plat].len()), 0);
    assert_eq!(opened(&demo), None, "the note cannot be chosen");
    assert!(
        row_menu_issue(&mut demo).is_some(),
        "the menu stays to be read"
    );
}

/// Another site's boards are not offered: they are forgotten with the site.
#[gpui::test]
fn boards_are_forgotten_when_the_site_is_left(cx: &mut TestAppContext) {
    let mut demo = live(cx);
    demo.update(|view| {
        view.project_boards
            .insert(ProjectKey::new("ARCH"), Vec::new());
    });
    demo.update_in(|view, window, cx| view.leave_site(window, cx));
    assert!(demo.read(|view| view.project_boards.is_empty()));
}

/// Boards that arrive after the site was left are dropped, not kept for the next site.
#[gpui::test]
fn boards_arriving_after_the_site_was_left_are_dropped(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let server = mock_live_site(
        &demo,
        LiveSite {
            listed: vec![LIVE_ISSUE, LIVE_OTHER_ISSUE],
            ..Default::default()
        },
    );
    demo.runtime.block_on(
        Mock::given(method("GET"))
            .and(path("/rest/agile/1.0/board"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "isLast": true,
                "values": [{ "id": 7, "name": "Live board" }]
            })))
            .mount(&server),
    );
    connect_from_settings(&mut demo, &server);
    demo.update(|view| view.overlay = ActiveOverlay::None);
    demo.cx.run_until_parked();

    // The boards are asked for, but cannot arrive until the site has been left.
    let release = hold_tokio_worker(&demo);
    open_row_submenu(&mut demo, LIVE_ISSUE);
    demo.press("up right");
    demo.cx.run_until_parked();
    let dropped = demo.read(|view| view.stale_reads_dropped);
    demo.update_in(|view, window, cx| view.leave_site(window, cx));
    release.send(()).expect("release tokio worker");
    demo.run_until("the boards to arrive", move |view| {
        view.stale_reads_dropped > dropped || !view.project_boards.is_empty()
    });
    assert!(demo.read(|view| view.project_boards.is_empty()));
}
