//! Resizing the issue list's columns (#4).

use super::*;
use crate::column_layout::{self, COLLAPSED_WIDTH};

/// The window every test here uses: the list is 1600 - 52 - 232 - 560 = 756 px wide.
fn open_issues(
    cx: &mut TestAppContext,
    edit: impl FnOnce(&mut WorkspacePreferences),
) -> DemoWorkspace {
    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, edit);
    demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
    wait_for_workspace_loaded(&mut demo);
    demo.cx.run_until_parked();
    demo
}

fn bounds(demo: &mut DemoWorkspace, selector: String) -> gpui::Bounds<gpui::Pixels> {
    let selector: &'static str = selector.leak();
    demo.cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} was not rendered"))
}

fn width(demo: &mut DemoWorkspace, selector: String) -> f32 {
    f32::from(bounds(demo, selector).size.width)
}

/// A listed issue whose row is not selected; a selected row has a border on its left.
fn unselected_row(demo: &mut DemoWorkspace) -> IssueKey {
    demo.read(|view| {
        view.issues
            .iter()
            .map(|issue| issue.key.clone())
            .find(|key| view.active_tab_key.as_ref() != Some(key))
            .expect("an unselected row")
    })
}

/// Each resizable column's cells in `row` start and end where its heading does.
fn assert_lined_up(demo: &mut DemoWorkspace, row: &IssueKey, context: &str) {
    for column in column_layout::RESIZABLE {
        let name = column.name();
        let heading = bounds(demo, format!("column-heading-{name}"));
        let cell = bounds(demo, format!("row-cell-{name}-{row}"));
        assert_eq!(
            (heading.left(), heading.right()),
            (cell.left(), cell.right()),
            "{name} is not lined up {context}"
        );
    }
}

fn shown_widths(demo: &mut DemoWorkspace, row: &IssueKey) -> (f32, f32, f32) {
    (
        width(demo, format!("row-cell-key-{row}")),
        width(demo, format!("row-cell-status-{row}")),
        width(demo, format!("row-cell-updated-{row}")),
    )
}

fn stored_columns(demo: &mut DemoWorkspace) -> ColumnWidths {
    let service = demo.read(|view| view.service.clone());
    demo.runtime
        .block_on(service.load_preferences())
        .expect("load")
        .column_widths
}

/// Presses `column`'s handle and drags it to `to_x`, along the heading row; released there
/// when `release`.
fn drag_handle(demo: &mut DemoWorkspace, column: &str, to_x: f32, release: bool) {
    let handle = bounds(demo, format!("column-handle-{column}"));
    let start = handle.center();
    demo.cx
        .simulate_mouse_down(start, gpui::MouseButton::Left, gpui::Modifiers::none());
    demo.cx.simulate_mouse_move(
        gpui::point(start.x + px(4.0), start.y),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    let end = gpui::point(px(to_x), start.y);
    demo.cx
        .simulate_mouse_move(end, gpui::MouseButton::Left, gpui::Modifiers::none());
    if release {
        demo.cx
            .simulate_mouse_up(end, gpui::MouseButton::Left, gpui::Modifiers::none());
    }
    demo.cx.run_until_parked();
}

fn double_click_handle(demo: &mut DemoWorkspace, column: &str) {
    let at = bounds(demo, format!("column-handle-{column}")).center();
    demo.cx.simulate_click(at, gpui::Modifiers::none());
    demo.cx.simulate_event(gpui::MouseDownEvent {
        button: gpui::MouseButton::Left,
        position: at,
        click_count: 2,
        ..Default::default()
    });
    demo.cx.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Left,
        position: at,
        click_count: 2,
        ..Default::default()
    });
    demo.cx.run_until_parked();
}

/// The columns are drawn at their default widths, or at the stored ones, and every row's
/// cells line up with the headings.
#[gpui::test]
fn the_columns_are_drawn_at_the_stored_widths_in_line_with_the_headings(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |_| {});
    let row = unselected_row(&mut demo);
    assert_eq!(shown_widths(&mut demo, &row), (74.0, 104.0, 44.0));
    assert_lined_up(&mut demo, &row, "at the defaults");

    // Each handle is on the heading's edge facing the summary.
    for (name, right_edge) in [("key", true), ("status", false), ("updated", false)] {
        let heading = bounds(&mut demo, format!("column-heading-{name}"));
        let handle = bounds(&mut demo, format!("column-handle-{name}"));
        let edge = if right_edge {
            heading.right()
        } else {
            heading.left()
        };
        assert!(
            handle.left() <= edge && edge <= handle.right(),
            "{name}'s handle is not on its edge"
        );
    }

    let mut demo = open_issues(cx, |prefs| {
        prefs.column_widths = ColumnWidths {
            key: 120,
            status: 140,
            updated: 60,
        };
    });
    let row = unselected_row(&mut demo);
    assert_eq!(shown_widths(&mut demo, &row), (120.0, 140.0, 60.0));
    assert_lined_up(&mut demo, &row, "at the stored widths");
}

/// In a list too narrow for the stored widths, STATUS gives way first, and the rows still
/// line up with the headings.
#[gpui::test]
fn a_narrow_list_shrinks_status_first_and_stays_lined_up(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |prefs| prefs.column_widths.status = 240);
    let row = unselected_row(&mut demo);
    assert_eq!(width(&mut demo, format!("row-cell-status-{row}")), 240.0);

    // The list is 1400 - 52 - 232 - 560 - 1 = 555 px wide, leaving the summary 21 px with a
    // 240 px status: status gives 99 px so the summary keeps its 120.
    demo.cx.simulate_resize(size(px(1400.0), px(900.0)));
    demo.cx.run_until_parked();
    assert_eq!(shown_widths(&mut demo, &row), (74.0, 141.0, 44.0));
    assert_lined_up(&mut demo, &row, "in a narrow list");
}

/// Dragging KEY's handle resizes the column as the pointer moves, keeps the rows lined up, and
/// stores the width when the button is released, not before.
#[gpui::test]
fn dragging_a_column_handle_resizes_it_and_saves_on_release(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |_| {});
    let row = unselected_row(&mut demo);
    let key_left = f32::from(bounds(&mut demo, format!("row-cell-key-{row}")).left());

    drag_handle(&mut demo, "key", key_left + 130.0, false);
    assert_eq!(width(&mut demo, format!("row-cell-key-{row}")), 130.0);
    assert_lined_up(&mut demo, &row, "during a drag");
    assert_eq!(stored_columns(&mut demo).key, 74, "not saved mid-drag");

    demo.cx.simulate_mouse_up(
        gpui::point(px(key_left + 130.0), px(0.0)),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    stored_preferences_when(&mut demo, "the key column's width", |prefs| {
        prefs.column_widths.key == 130
    });
}

/// STATUS and UPD. grow from their right edge: their handle faces the summary.
#[gpui::test]
fn status_and_updated_grow_towards_the_summary(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |_| {});
    let row = unselected_row(&mut demo);

    let status_left = f32::from(bounds(&mut demo, format!("row-cell-status-{row}")).left());
    drag_handle(&mut demo, "status", status_left - 40.0, true);
    let updated_left = f32::from(bounds(&mut demo, format!("row-cell-updated-{row}")).left());
    drag_handle(&mut demo, "updated", updated_left - 20.0, true);

    assert_eq!(shown_widths(&mut demo, &row), (74.0, 144.0, 64.0));
    assert_lined_up(&mut demo, &row, "after dragging status and updated");
    stored_preferences_when(&mut demo, "the status and updated widths", |prefs| {
        prefs.column_widths.status == 144 && prefs.column_widths.updated == 64
    });
}

/// A click or double-click on a handle, or a drag released over another heading, never sorts
/// the list; the double-click restores the column instead.
#[gpui::test]
fn pressing_a_column_handle_never_sorts(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |prefs| prefs.column_widths.status = 160);
    let row = unselected_row(&mut demo);
    let sort = demo.read(|view| view.sort);

    let at = bounds(&mut demo, "column-handle-key".into()).center();
    demo.cx.simulate_click(at, gpui::Modifiers::none());
    demo.cx.run_until_parked();
    assert_eq!(
        demo.read(|view| view.sort),
        sort,
        "a click on a handle sorted"
    );

    double_click_handle(&mut demo, "status");
    assert_eq!(demo.read(|view| view.sort), sort, "a double-click sorted");
    assert_eq!(width(&mut demo, format!("row-cell-status-{row}")), 104.0);

    let summary = bounds(&mut demo, "sort-heading-summary".into()).center();
    drag_handle(&mut demo, "updated", f32::from(summary.x), true);
    assert_eq!(demo.read(|view| view.sort), sort, "a drag sorted");

    // A click on the heading itself does sort.
    click(&mut demo, "sort-heading-key".into());
    assert_ne!(
        demo.read(|view| view.sort),
        sort,
        "the heading did not sort"
    );
}

/// Double-clicking a handle restores its column's default width and stores it; Reset layout
/// restores every column.
#[gpui::test]
fn a_double_click_or_reset_layout_restores_the_columns(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |prefs| {
        prefs.column_widths = ColumnWidths {
            key: 120,
            status: 140,
            updated: 60,
        };
    });
    let row = unselected_row(&mut demo);

    double_click_handle(&mut demo, "key");
    assert_eq!(shown_widths(&mut demo, &row), (74.0, 140.0, 60.0));
    stored_preferences_when(&mut demo, "the key column's default width", |prefs| {
        prefs.column_widths.key == 74 && prefs.column_widths.status == 140
    });

    demo.cx.dispatch_action(ResetLayout);
    demo.cx.run_until_parked();
    assert_eq!(shown_widths(&mut demo, &row), (74.0, 104.0, 44.0));
    stored_preferences_when(&mut demo, "every column's default width", |prefs| {
        prefs.column_widths == ColumnWidths::default()
    });
}

/// View › Widen and Narrow key, status and updated column resize each column from the
/// keyboard, and store the widths.
#[gpui::test]
fn the_view_menu_widens_and_narrows_each_column(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |_| {});
    let row = unselected_row(&mut demo);

    demo.cx.dispatch_action(WidenKeyColumn);
    demo.cx.dispatch_action(NarrowStatusColumn);
    demo.cx.dispatch_action(WidenUpdatedColumn);
    demo.cx.run_until_parked();
    assert_eq!(shown_widths(&mut demo, &row), (90.0, 88.0, 60.0));
    assert_lined_up(&mut demo, &row, "after the View menu's commands");
    stored_preferences_when(&mut demo, "the stepped widths", |prefs| {
        prefs.column_widths
            == ColumnWidths {
                key: 90,
                status: 88,
                updated: 60,
            }
    });

    demo.cx.dispatch_action(NarrowKeyColumn);
    demo.cx.dispatch_action(WidenStatusColumn);
    demo.cx.dispatch_action(NarrowUpdatedColumn);
    demo.cx.run_until_parked();
    assert_eq!(shown_widths(&mut demo, &row), (74.0, 104.0, 44.0));
}

/// With Remember pane and column widths off, the stored column widths are not used at start, and a drag
/// does not store them.
#[gpui::test]
fn column_widths_follow_the_remember_setting(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |prefs| {
        prefs.layout.remember_pane_widths = false;
        prefs.column_widths.key = 120;
    });
    let row = unselected_row(&mut demo);
    assert_eq!(width(&mut demo, format!("row-cell-key-{row}")), 74.0);

    let key_left = f32::from(bounds(&mut demo, format!("row-cell-key-{row}")).left());
    drag_handle(&mut demo, "key", key_left + 100.0, true);
    assert_eq!(width(&mut demo, format!("row-cell-key-{row}")), 100.0);
    drain_tokio(&demo);
    assert_eq!(
        stored_columns(&mut demo).key,
        120,
        "stored though not remembered"
    );
}

/// With Collapse panes and columns dragged past their minimum on, a column dragged past its minimum is
/// hidden, leaving its handle, and still lines up. A double-click shows it again, and turning
/// the option off shows every hidden column.
#[gpui::test]
fn with_collapse_on_a_column_dragged_past_its_minimum_is_hidden(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |prefs| prefs.layout.collapse_past_minimum = true);
    let row = unselected_row(&mut demo);

    let key_left = f32::from(bounds(&mut demo, format!("row-cell-key-{row}")).left());
    drag_handle(&mut demo, "key", key_left + 10.0, true);
    assert_eq!(
        width(&mut demo, format!("row-cell-key-{row}")),
        COLLAPSED_WIDTH
    );
    assert!(demo.cx.debug_bounds("column-handle-key").is_some());
    assert!(
        demo.cx.debug_bounds("sort-heading-key").is_none(),
        "a hidden column's heading is drawn"
    );
    stored_preferences_when(&mut demo, "the hidden key column", |prefs| {
        prefs.column_widths.key == 0
    });

    double_click_handle(&mut demo, "key");
    assert_eq!(width(&mut demo, format!("row-cell-key-{row}")), 74.0);

    let status_right = f32::from(bounds(&mut demo, format!("row-cell-status-{row}")).right());
    drag_handle(&mut demo, "status", status_right - 10.0, true);
    assert_eq!(
        width(&mut demo, format!("row-cell-status-{row}")),
        COLLAPSED_WIDTH
    );
    assert_lined_up(&mut demo, &row, "with status hidden");

    demo.update_in(|view, window, cx| view.set_collapse_past_minimum(false, window, cx));
    demo.cx.run_until_parked();
    assert_eq!(width(&mut demo, format!("row-cell-status-{row}")), 104.0);
}

/// Leaving a site forgets its column widths; the next site's load with its preferences.
#[gpui::test]
fn leaving_a_site_forgets_its_column_widths(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |prefs| prefs.column_widths.key = 120);
    demo.update_in(|view, window, cx| view.leave_site(window, cx));
    assert_eq!(
        demo.read(|view| view.column_widths),
        ColumnWidths::default()
    );
}

/// The column commands do nothing where the issue list is not shown, so no width changes, or is
/// stored, out of sight.
#[gpui::test]
fn the_column_commands_do_nothing_without_the_issue_list(cx: &mut TestAppContext) {
    let mut demo = open_issues(cx, |_| {});
    open_hierarchy_from_the_sidebar(&mut demo);

    demo.cx.dispatch_action(WidenKeyColumn);
    demo.cx.dispatch_action(NarrowStatusColumn);
    demo.cx.run_until_parked();
    drain_tokio(&demo);

    assert_eq!(
        demo.read(|view| view.column_widths),
        ColumnWidths::default()
    );
    assert_eq!(stored_columns(&mut demo), ColumnWidths::default());
}
