//! The Assignee chip and its View menu items (#5).

use super::*;
use crate::workspace::assignee_filter::empty_list_message;

const NO_MATCHES: &str = "No tickets match the current view or filter.";

/// The signed-in demo user's account.
fn me(demo: &mut DemoWorkspace) -> UserAccountId {
    let service = demo.read(|view| view.service.clone());
    demo.runtime
        .block_on(service.connection_snapshot())
        .identity
        .account_id
}

/// Waits until the list has been read with `filter`.
fn wait_for_assignee_list(demo: &mut DemoWorkspace, filter: AssigneeFilter) {
    demo.run_until(
        "the list to be read with the assignee filter",
        move |view| {
            view.busy_label.is_none()
                && view
                    .listed_request
                    .as_ref()
                    .is_some_and(|r| r.assignee_filter == filter)
        },
    );
}

fn listed(demo: &mut DemoWorkspace) -> Vec<Issue> {
    demo.read(|view| view.issues.clone())
}

fn keys(issues: &[Issue]) -> Vec<String> {
    issues.iter().map(|i| i.key.as_str().to_owned()).collect()
}

fn assignee_of(issue: &Issue) -> Option<UserAccountId> {
    issue.assignee.as_ref().map(|a| a.account_id.clone())
}

#[gpui::test]
fn the_assignee_chip_cycles_through_me_unassigned_and_anyone(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let me = me(&mut demo);
    let everyone = listed(&mut demo);
    assert!(
        everyone.iter().any(|i| assignee_of(i) != Some(me.clone())),
        "the project lists other people's issues to begin with"
    );
    assert!(!jql_bar(&mut demo).contains("assignee"));

    click(&mut demo, "chip-assignee".to_owned());
    wait_for_assignee_list(&mut demo, AssigneeFilter::Me);
    let mine = listed(&mut demo);
    assert!(!mine.is_empty());
    assert!(
        mine.iter().all(|i| assignee_of(i) == Some(me.clone())),
        "{:?}",
        keys(&mine)
    );
    assert!(
        jql_bar(&mut demo).contains(" AND assignee = currentUser() ORDER BY"),
        "{}",
        jql_bar(&mut demo)
    );

    click(&mut demo, "chip-assignee".to_owned());
    wait_for_assignee_list(&mut demo, AssigneeFilter::Unassigned);
    let nobodys = listed(&mut demo);
    assert!(!nobodys.is_empty());
    assert!(
        nobodys.iter().all(|i| i.assignee.is_none()),
        "{:?}",
        keys(&nobodys)
    );
    assert!(jql_bar(&mut demo).contains(" AND assignee IS EMPTY ORDER BY"));

    click(&mut demo, "chip-assignee".to_owned());
    wait_for_assignee_list(&mut demo, AssigneeFilter::Anyone);
    assert_eq!(keys(&listed(&mut demo)), keys(&everyone));
    assert!(!jql_bar(&mut demo).contains("assignee"));
}

#[gpui::test]
fn view_menu_items_turn_each_assignee_filter_on_and_off(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);

    // (View › Assigned to me rather than View › Unassigned issues, the filter after it)
    let steps = [
        (true, AssigneeFilter::Me),
        (true, AssigneeFilter::Anyone),
        (false, AssigneeFilter::Unassigned),
        (true, AssigneeFilter::Me),
        (false, AssigneeFilter::Unassigned),
        (false, AssigneeFilter::Anyone),
    ];
    for (assigned_to_me, expected) in steps {
        if assigned_to_me {
            demo.cx.dispatch_action(ToggleAssignedToMe);
        } else {
            demo.cx.dispatch_action(ToggleUnassignedIssues);
        }
        wait_for_assignee_list(&mut demo, expected);
        assert_eq!(
            demo.read(|view| view.assignee_filter),
            expected,
            "after {}",
            if assigned_to_me {
                "Assigned to me"
            } else {
                "Unassigned issues"
            }
        );
    }
}

#[gpui::test]
fn the_assignee_filter_is_left_alone_outside_project_lists(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    demo.update_in(|view, window, cx| view.select_my_work(window, cx));
    demo.run_until("My Work to be listed", |view| {
        view.busy_label.is_none()
            && view
                .listed_request
                .as_ref()
                .is_some_and(|r| r.view == ActiveView::MyWork)
    });
    assert!(!rendered(&mut demo, "chip-assignee"));
    let generation = demo.read(|view| view.list_generation);

    demo.cx.dispatch_action(ToggleAssignedToMe);
    demo.cx.run_until_parked();

    assert_eq!(
        demo.read(|view| view.assignee_filter),
        AssigneeFilter::Anyone
    );
    assert_eq!(demo.read(|view| view.list_generation), generation);
    let toast = demo.read(|view| view.toast_banner.clone());
    assert!(
        toast
            .as_deref()
            .is_some_and(|t| t.contains("project lists only")),
        "{toast:?}"
    );
}

#[gpui::test]
fn the_assignee_filter_stays_on_in_another_project(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    demo.cx.dispatch_action(ToggleAssignedToMe);
    wait_for_assignee_list(&mut demo, AssigneeFilter::Me);

    let plat = ProjectKey::new("PLAT");
    let open = plat.clone();
    demo.update_in(move |view, window, cx| {
        view.select_project(open, ProjectPreset::All, window, cx)
    });
    demo.run_until("PLAT to be listed", |view| {
        view.busy_label.is_none()
            && view.listed_request.as_ref().is_some_and(
                |r| matches!(&r.view, ActiveView::Project { key, .. } if key.as_str() == "PLAT"),
            )
    });

    assert_eq!(demo.read(|view| view.assignee_filter), AssigneeFilter::Me);
    assert!(
        listed(&mut demo).is_empty(),
        "no PLAT issue is the demo user's"
    );
    assert!(rendered(&mut demo, "issue-list-empty"));
    let message = demo.read(|view| {
        empty_list_message(
            &view.active_view,
            &view.status_filter,
            &view.type_filter,
            view.assignee_filter,
            !view.filter_query.is_empty(),
        )
    });
    assert_eq!(message, "No issues in PLAT are assigned to you.");
}

#[gpui::test]
fn the_selected_issue_stays_selected_when_it_is_still_listed(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let me = me(&mut demo);
    // Not the first of the user's issues, so keeping row 0 selected would not pass.
    let chosen = listed(&mut demo)
        .into_iter()
        .filter(|i| assignee_of(i) == Some(me.clone()))
        .nth(1)
        .expect("two of the demo user's issues")
        .key;
    let row = demo.read(|view| {
        (0..view.filtered_len()).find(|&pos| {
            view.filtered_issue(pos)
                .is_some_and(|issue| issue.key == chosen)
        })
    });
    let open = chosen.clone();
    demo.update_in(move |view, window, cx| {
        view.selected_index = row;
        view.open_issue_in_tab(open, None, window, cx);
    });

    demo.cx.dispatch_action(ToggleAssignedToMe);
    wait_for_assignee_list(&mut demo, AssigneeFilter::Me);

    assert_eq!(
        demo.read(|view| view.active_tab_key.clone()),
        Some(chosen.clone())
    );
    let selected = demo.read(|view| {
        view.selected_index
            .and_then(|pos| view.filtered_issue(pos))
            .map(|issue| issue.key.clone())
    });
    assert_eq!(selected, Some(chosen));
}

#[test]
fn an_empty_list_says_whose_issues_it_looked_for() {
    let arch = |preset| ActiveView::Project {
        key: ProjectKey::new("ARCH"),
        preset,
    };
    let all = arch(ProjectPreset::All);
    let cases = [
        (
            &all,
            "All",
            "All",
            AssigneeFilter::Me,
            "No issues in ARCH are assigned to you.",
        ),
        (
            &all,
            "All",
            "All",
            AssigneeFilter::Unassigned,
            "No issues in ARCH are unassigned.",
        ),
        (
            &all,
            "Done",
            "All",
            AssigneeFilter::Me,
            "No issues in ARCH assigned to you match the other filters.",
        ),
        (
            &all,
            "All",
            "Story",
            AssigneeFilter::Unassigned,
            "No unassigned issues in ARCH match the other filters.",
        ),
    ];
    for (view, status, issue_type, assignee, expected) in cases {
        assert_eq!(
            empty_list_message(view, status, issue_type, assignee, false),
            expected
        );
    }
    // Open bugs leaves out Done issues even with the Type chip cleared.
    assert_eq!(
        empty_list_message(
            &arch(ProjectPreset::OpenBugs),
            "All",
            "All",
            AssigneeFilter::Me,
            false
        ),
        "No issues in ARCH assigned to you match the other filters."
    );

    // Rows hidden by the local filter, a list not narrowed by assignee, or another list.
    assert_eq!(
        empty_list_message(&all, "All", "All", AssigneeFilter::Me, true),
        NO_MATCHES
    );
    assert_eq!(
        empty_list_message(&all, "All", "All", AssigneeFilter::Anyone, false),
        NO_MATCHES
    );
    assert_eq!(
        empty_list_message(&ActiveView::MyWork, "All", "All", AssigneeFilter::Me, false),
        NO_MATCHES
    );
}
