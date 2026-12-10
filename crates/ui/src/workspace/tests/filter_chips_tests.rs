//! The Status and Type chips show the query they list in the JQL bar (#158).

use super::*;

/// Waits until the list has been read with the chips at `status` and `issue_type`.
fn wait_for_chips_list(demo: &mut DemoWorkspace, status: &'static str, issue_type: &'static str) {
    demo.run_until("the list to be read with the chips' filters", move |view| {
        view.busy_label.is_none()
            && view
                .listed_request
                .as_ref()
                .is_some_and(|r| r.status_filter == status && r.type_filter == issue_type)
    });
}

#[gpui::test]
fn each_status_chip_step_shows_its_query_in_the_jql_bar(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let unfiltered = jql_bar(&mut demo);
    assert!(!unfiltered.contains("status"), "{unfiltered}");

    for status in ["In Progress", "To Do", "In Review", "Done"] {
        click(&mut demo, "chip-status".to_owned());
        wait_for_chips_list(&mut demo, status, "All");
        let jql = jql_bar(&mut demo);
        assert!(
            jql.contains(&format!(" AND status = \"{status}\" ORDER BY")),
            "{status}: {jql}"
        );
    }

    click(&mut demo, "chip-status".to_owned());
    wait_for_chips_list(&mut demo, "All", "All");
    assert_eq!(jql_bar(&mut demo), unfiltered);
}

#[gpui::test]
fn each_type_chip_step_shows_its_query_in_the_jql_bar(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let unfiltered = jql_bar(&mut demo);
    assert!(!unfiltered.contains("issuetype"), "{unfiltered}");

    for issue_type in ["Story", "Bug", "Task", "Epic"] {
        click(&mut demo, "chip-type".to_owned());
        wait_for_chips_list(&mut demo, "All", issue_type);
        let jql = jql_bar(&mut demo);
        assert!(
            jql.contains(&format!(" AND issuetype = \"{issue_type}\" ORDER BY")),
            "{issue_type}: {jql}"
        );
    }

    click(&mut demo, "chip-type".to_owned());
    wait_for_chips_list(&mut demo, "All", "All");
    assert_eq!(jql_bar(&mut demo), unfiltered);
}

/// Choosing the view already listed resets both chips without changing the view.
#[gpui::test]
fn choosing_the_listed_view_again_clears_the_chips_from_the_jql_bar(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let unfiltered = jql_bar(&mut demo);
    click(&mut demo, "chip-status".to_owned());
    wait_for_chips_list(&mut demo, "In Progress", "All");
    click(&mut demo, "chip-type".to_owned());
    wait_for_chips_list(&mut demo, "In Progress", "Story");
    let jql = jql_bar(&mut demo);
    assert!(
        jql.contains(" AND status = \"In Progress\" AND issuetype = \"Story\" ORDER BY"),
        "{jql}"
    );

    demo.update_in(|view, window, cx| {
        let ActiveView::Project { key, preset } = view.active_view.clone() else {
            panic!("a project is listed");
        };
        view.select_project(key, preset, window, cx);
    });
    wait_for_chips_list(&mut demo, "All", "All");
    assert_eq!(jql_bar(&mut demo), unfiltered);
}
