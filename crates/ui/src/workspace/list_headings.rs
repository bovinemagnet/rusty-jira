//! The issue list's column headings (#4). Choosing a heading, or its View › Sort by item, reads
//! the list again from Jira in that column's order; choosing the sorted column again reverses
//! it. The Sort button shares the same sort. Project lists and My Work can be sorted; lists
//! that keep their own order say why instead, as do columns the cache cannot order offline.

use super::*;
use crate::list_sort::{
    HeadingState, ListSort, SortColumn, choose_heading, column_width, heading_label, heading_state,
    heading_text, sort_for_reading,
};

impl WorkspaceView {
    /// Why the listed view cannot be sorted by its headings, or `None` when it can.
    fn own_order_reason(&self) -> Option<&'static str> {
        match self.active_view {
            ActiveView::Project { .. } | ActiveView::MyWork => None,
            ActiveView::SavedView { .. } | ActiveView::CustomJql(_) => {
                Some("This list is sorted by its JQL query's ORDER BY.")
            }
            ActiveView::Recent | ActiveView::Favourites => {
                Some("This list is kept on this device, in its own order.")
            }
            ActiveView::Releases(_) | ActiveView::Hierarchy(_) => {
                Some("Sorting applies to issue lists.")
            }
        }
    }

    /// Whether `column`'s heading sorts the listed view now.
    fn sort_heading_state(&self, column: SortColumn) -> HeadingState {
        heading_state(self.own_order_reason(), self.writes_offline(), column)
    }

    /// Chooses `column`'s heading: sorts by it, or reverses it when already sorted by it. When
    /// the list cannot be sorted by it, says why instead.
    pub(super) fn choose_sort_heading(
        &mut self,
        column: SortColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        match self.sort_heading_state(column) {
            HeadingState::Sortable => {
                self.set_list_sort(choose_heading(self.sort, column), window, cx);
            }
            HeadingState::Unavailable(reason) => {
                self.toast_banner = Some(reason.into());
                cx.notify();
            }
        }
    }

    /// Sorts the list by `sort`, reading it again from the first page.
    pub(super) fn set_list_sort(
        &mut self,
        sort: ListSort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sort = sort;
        self.show_list_jql(window, cx);
        self.load_active_view(None, window, cx);
    }

    /// Offline, a sort the cache cannot order is replaced with one it can, with a message, so
    /// the list is still shown rather than refused. Lists in their own order are left alone.
    pub(super) fn sort_readable_offline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.own_order_reason().is_some() {
            return;
        }
        let reading = sort_for_reading(self.sort, self.writes_offline());
        if reading == self.sort {
            return;
        }
        let name = SortColumn::of(self.sort.0).map_or("that column", SortColumn::name);
        self.toast_banner = Some(format!(
            "Sorted by updated, newest first: the list can't be sorted by {name} while offline."
        ));
        self.sort = reading;
        self.show_list_jql(window, cx);
    }

    /// The JQL a project list or My Work is read with, in the list's sort.
    fn list_jql(&self) -> Option<String> {
        let (field, direction) = self.sort;
        let builder = match &self.active_view {
            ActiveView::Project { key, preset } => {
                let mut b = rusty_jira_search::JqlBuilder::new().project(key);
                if *preset == ProjectPreset::OpenBugs {
                    b = b.status_not_done();
                }
                if self.status_filter != "All" {
                    b = b.status(&self.status_filter);
                }
                if self.type_filter != "All" {
                    b = b.issue_type(&self.type_filter);
                }
                b
            }
            ActiveView::MyWork => rusty_jira_search::JqlBuilder::new().assigned_to_current_user(),
            _ => return None,
        };
        Some(builder.order_by(field, direction).build())
    }

    /// Shows the JQL a project list or My Work is read with in the JQL bar.
    pub(super) fn show_list_jql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(jql) = self.list_jql() {
            self.jql_input
                .update(cx, |s, cx| s.set_value(jql, window, cx));
        }
    }

    pub(super) fn on_sort_by_key(&mut self, _: &SortByKey, w: &mut Window, cx: &mut Context<Self>) {
        self.choose_sort_heading(SortColumn::Key, w, cx);
    }

    pub(super) fn on_sort_by_type(
        &mut self,
        _: &SortByType,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_sort_heading(SortColumn::Type, w, cx);
    }

    pub(super) fn on_sort_by_summary(
        &mut self,
        _: &SortBySummary,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_sort_heading(SortColumn::Summary, w, cx);
    }

    pub(super) fn on_sort_by_status(
        &mut self,
        _: &SortByStatus,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_sort_heading(SortColumn::Status, w, cx);
    }

    pub(super) fn on_sort_by_priority(
        &mut self,
        _: &SortByPriority,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_sort_heading(SortColumn::Priority, w, cx);
    }

    pub(super) fn on_sort_by_assignee(
        &mut self,
        _: &SortByAssignee,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_sort_heading(SortColumn::Assignee, w, cx);
    }

    pub(super) fn on_sort_by_updated(
        &mut self,
        _: &SortByUpdated,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_sort_heading(SortColumn::Updated, w, cx);
    }

    /// The heading row: each column's heading, with ▲ or ▼ on the sorted one.
    pub(super) fn render_list_headings(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .h(px(30.0))
            .px_4()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .border_b_1()
            .border_color(pal.border)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .children(
                SortColumn::ALL
                    .into_iter()
                    .map(|column| self.render_list_heading(column, pal, cx)),
            )
            .into_any_element()
    }

    fn render_list_heading(
        &self,
        column: SortColumn,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.sort_heading_state(column);
        let sorted = self.sort.0 == column.field();
        let name = column.name();
        let marker = match (state, sorted, self.sort.1) {
            (HeadingState::Unavailable(_), ..) => "unavailable",
            (_, true, SortDirection::Asc) => "asc",
            (_, true, SortDirection::Desc) => "desc",
            (_, false, _) => "off",
        };
        let label: SharedString = heading_label(self.sort, column, state).into();
        let tooltip = label.clone();
        let colour = match state {
            HeadingState::Unavailable(_) => pal.text_muted,
            HeadingState::Sortable if sorted => pal.accent,
            HeadingState::Sortable => pal.text_caption,
        };
        let cell = div()
            .id(SharedString::from(format!("sort-heading-{name}")))
            .debug_selector(move || format!("sort-heading-{name}"))
            .role(gpui::Role::ColumnHeader)
            .aria_label(label)
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_color(colour)
            .when(column == SortColumn::Updated, |cell| cell.text_right())
            .child(
                div()
                    .debug_selector(move || format!("sort-heading-{name}-{marker}"))
                    .child(heading_text(self.sort, column, state)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose_sort_heading(column, window, cx);
            }));
        let cell = match column_width(column) {
            Some(width) => cell.w(px(width)),
            None => cell.flex_1().min_w_0(),
        };
        match state {
            HeadingState::Sortable => cell.cursor_pointer().into_any_element(),
            HeadingState::Unavailable(_) => cell.into_any_element(),
        }
    }
}
