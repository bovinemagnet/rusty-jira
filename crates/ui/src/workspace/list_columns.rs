//! Resizing the issue list's columns (#4). KEY, STATUS and UPD. each have a handle at the edge
//! of their heading facing the summary: dragging it resizes the column, and double-clicking it
//! restores the column's width. View › Widen and Narrow key, status and updated column do the
//! same from the keyboard, and View › Reset layout restores every column. The widths are saved
//! with the pane widths when a drag ends, and follow the same Settings › Layout options.

use super::*;
use crate::column_layout::{self, Fitted};

/// The border on the issue list's right edge, inside its width.
const LIST_BORDER: f32 = 1.0;

/// What a column handle's drag carries: the column it resizes.
#[derive(Clone, Copy)]
pub(super) struct ColumnDrag(SortColumn);

impl Render for ColumnDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl WorkspaceView {
    /// The column widths to draw in a window `window_width` pixels wide, fitted to the width
    /// the issue list is given there.
    pub(super) fn fitted_columns(&self, window_width: f32) -> Fitted {
        column_layout::fit(&self.column_widths, self.list_width(window_width))
    }

    /// The issue list's width in a window `window_width` pixels wide: what the panes leave it,
    /// less its border.
    fn list_width(&self, window_width: f32) -> f32 {
        let panes = self.fitted_panes(window_width);
        pane_layout::middle_width(&panes, window_width) - LIST_BORDER
    }

    /// Follows a column handle's drag across the heading row, whose bounds the event gives.
    pub(super) fn on_column_drag_move(
        &mut self,
        event: &gpui::DragMoveEvent<ColumnDrag>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ColumnDrag(column) = *event.drag(cx);
        self.pane_drag_active = true;
        let widths = column_layout::dragged(
            &self.column_widths,
            column,
            f32::from(event.event.position.x),
            f32::from(event.bounds.left()),
            f32::from(event.bounds.right()),
            self.layout.collapse_past_minimum,
        );
        if widths != self.column_widths {
            self.column_widths = widths;
            cx.notify();
        }
    }

    /// Gives `column` its default width, and stores it.
    fn reset_column(&mut self, column: SortColumn, window: &mut Window, cx: &mut Context<Self>) {
        self.column_widths = column_layout::reset(&self.column_widths, column);
        self.save_layout(window, cx);
        cx.notify();
    }

    /// Widens `column` by `by` pixels, or narrows it when negative, and stores the width. Does
    /// nothing where the issue list is not shown.
    fn step_column(
        &mut self,
        column: SortColumn,
        by: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane_screen() != Screen::Issues {
            return;
        }
        let list_width = self.list_width(f32::from(window.viewport_size().width));
        self.column_widths = column_layout::stepped(
            &self.column_widths,
            column,
            by,
            list_width,
            self.layout.collapse_past_minimum,
        );
        self.save_layout(window, cx);
        cx.notify();
    }

    pub(super) fn on_widen_key_column(
        &mut self,
        _: &WidenKeyColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_column(SortColumn::Key, column_layout::STEP, window, cx);
    }

    pub(super) fn on_narrow_key_column(
        &mut self,
        _: &NarrowKeyColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_column(SortColumn::Key, -column_layout::STEP, window, cx);
    }

    pub(super) fn on_widen_status_column(
        &mut self,
        _: &WidenStatusColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_column(SortColumn::Status, column_layout::STEP, window, cx);
    }

    pub(super) fn on_narrow_status_column(
        &mut self,
        _: &NarrowStatusColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_column(SortColumn::Status, -column_layout::STEP, window, cx);
    }

    pub(super) fn on_widen_updated_column(
        &mut self,
        _: &WidenUpdatedColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_column(SortColumn::Updated, column_layout::STEP, window, cx);
    }

    pub(super) fn on_narrow_updated_column(
        &mut self,
        _: &NarrowUpdatedColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_column(SortColumn::Updated, -column_layout::STEP, window, cx);
    }

    /// `heading`, the heading cell of `column`, at the width the column is drawn at, with the
    /// handle that resizes it beside it. The handle is the heading's sibling, so pressing it
    /// never sorts. A hidden column shows only its handle.
    pub(super) fn resizable_heading(
        &self,
        column: SortColumn,
        columns: &Fitted,
        heading: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = column.name();
        let width = columns.width(column).unwrap_or(0.0);
        let Some(edge) = handle_edge(column) else {
            return heading;
        };
        let hidden = column_layout::is_collapsed(&self.column_widths, column);
        let handle_selector = format!("column-handle-{name}");
        div()
            .debug_selector(move || format!("column-heading-{name}"))
            .relative()
            .flex_none()
            .h_full()
            .w(px(width))
            .flex()
            .items_center()
            .when(!hidden, |this| this.child(heading))
            .child(
                resize_handle::<ColumnDrag, ColumnDrag>(
                    SharedString::from(handle_selector.clone()),
                    gpui::Axis::Horizontal,
                )
                .inside(edge)
                .debug_selector(move || handle_selector.clone())
                .role(gpui::Role::Splitter)
                .aria_label(SharedString::from(format!(
                    "Resize {} column",
                    column_label(column)
                )))
                .on_drag(ColumnDrag(column), |drag, _, _, cx| cx.new(|_| *drag))
                .on_double_click(cx.listener(move |this, _, window, cx| {
                    this.reset_column(column, window, cx);
                })),
            )
            .into_any_element()
    }
}

/// Where `column`'s handle sits: on the edge facing the summary. `None` for a column that
/// cannot be resized.
fn handle_edge(column: SortColumn) -> Option<HandleEdge> {
    match column {
        SortColumn::Key => Some(HandleEdge::Trailing),
        SortColumn::Status | SortColumn::Updated => Some(HandleEdge::Leading),
        SortColumn::Type | SortColumn::Summary | SortColumn::Priority | SortColumn::Assignee => {
            None
        }
    }
}

/// The name a column's handle is read out with.
fn column_label(column: SortColumn) -> &'static str {
    match column {
        SortColumn::Key => "key",
        SortColumn::Type => "type",
        SortColumn::Summary => "summary",
        SortColumn::Status => "status",
        SortColumn::Priority => "priority",
        SortColumn::Assignee => "assignee",
        SortColumn::Updated => "updated",
    }
}
