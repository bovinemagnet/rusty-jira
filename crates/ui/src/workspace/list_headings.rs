//! The issue list's column headings (#4). Choosing a heading, or its View › Sort by item, reads
//! the list again in that column's order; choosing the sorted column again reverses it, and
//! View › Sort by own order puts a list back in its own order. The Sort button shares the
//! project lists' sort.
//!
//! Project lists and My Work are sorted by Jira, as are saved views and typed JQL queries,
//! whose `ORDER BY` is replaced unless Settings › Issue list keeps their own. Recent and
//! Favourites are kept on this device and sorted here. Each view's sort is remembered as
//! Settings › Issue list says.

use super::*;
use crate::list_sort::{
    DEFAULT_SORT, HeadingState, LOCAL_SORT_REASON, ListSort, OFFLINE_SORT_REASON, SortColumn,
    choose_heading, heading_label, heading_state, heading_text, local_sort, remember_sort,
    remembered_sort, sort_for_reading,
};
use rusty_jira_application::QueryOrder;
use rusty_jira_domain::{QueryListSort, RememberListSort};

/// The name a view's sort is remembered by. A typed JQL query has none: each query opens in
/// its own order.
pub(super) fn sort_memory_key(view: &ActiveView) -> Option<String> {
    match view {
        ActiveView::Project { key, .. } => Some(format!("project:{key}")),
        ActiveView::MyWork => Some("my_work".into()),
        ActiveView::SavedView { id, .. } => Some(format!("saved:{id}")),
        ActiveView::Recent => Some("recent".into()),
        ActiveView::Favourites => Some("favourites".into()),
        ActiveView::CustomJql(_) | ActiveView::Releases(_) | ActiveView::Hierarchy(_) => None,
    }
}

/// The order a view opens in when no sort is remembered for it: project lists and My Work
/// most recently updated first, and the rest in their own order.
fn default_sort(view: &ActiveView) -> Option<ListSort> {
    matches!(view, ActiveView::Project { .. } | ActiveView::MyWork).then_some(DEFAULT_SORT)
}

/// Why saved views and typed queries keep their own order, under that setting.
const KEPT_QUERY_ORDER: &str = "Settings › Issue list keeps saved views and typed JQL \
     queries in their own order.";

impl WorkspaceView {
    /// Whether the listed view is sorted by Jira from the app's own query: a project list or
    /// My Work.
    fn has_built_query(&self) -> bool {
        matches!(
            self.active_view,
            ActiveView::Project { .. } | ActiveView::MyWork
        )
    }

    /// Whether the listed view is kept on this device and sorted here.
    fn is_local_list(&self) -> bool {
        matches!(
            self.active_view,
            ActiveView::Recent | ActiveView::Favourites
        )
    }

    /// Why the listed view cannot be sorted by its headings, or `None` when it can.
    fn own_order_reason(&self) -> Option<&'static str> {
        match self.active_view {
            ActiveView::Project { .. }
            | ActiveView::MyWork
            | ActiveView::Recent
            | ActiveView::Favourites => None,
            ActiveView::SavedView { .. } | ActiveView::CustomJql(_) => {
                (self.list_sort_settings.query_lists == QueryListSort::KeepOwnOrder)
                    .then_some(KEPT_QUERY_ORDER)
            }
            ActiveView::Releases(_) | ActiveView::Hierarchy(_) => {
                Some("Sorting applies to issue lists.")
            }
        }
    }

    /// Why only the columns the cache can order are offered, if so: a list kept on this
    /// device, or any list while offline.
    fn cache_only_reason(&self) -> Option<&'static str> {
        if self.is_local_list() {
            Some(LOCAL_SORT_REASON)
        } else if self.writes_offline() {
            Some(OFFLINE_SORT_REASON)
        } else {
            None
        }
    }

    /// Whether `column`'s heading sorts the listed view now.
    fn sort_heading_state(&self, column: SortColumn) -> HeadingState {
        heading_state(self.own_order_reason(), self.cache_only_reason(), column)
    }

    /// The sort the listed view is read in, `None` being its own order.
    pub(super) fn reading_sort(&self) -> Option<ListSort> {
        if self.own_order_reason().is_some() {
            None
        } else if self.is_local_list() {
            local_sort(self.sort)
        } else {
            self.sort
        }
    }

    /// When the view on screen is not the one last sorted, as after opening another, puts it in
    /// the sort remembered for it. A refresh, a filter chip or going offline keeps the sort.
    pub(super) fn restore_view_sort(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sorted_view.as_ref() == Some(&self.active_view) {
            return;
        }
        let key = sort_memory_key(&self.active_view);
        self.sort = remembered_sort(
            self.list_sort_settings.remember,
            &self.remembered_sorts,
            key.as_deref(),
            default_sort(&self.active_view),
        );
        self.sorted_view = Some(self.active_view.clone());
        self.show_list_jql(window, cx);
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
                let sort = choose_heading(self.reading_sort(), column);
                self.set_list_sort(Some(sort), window, cx);
            }
            HeadingState::Unavailable(reason) => {
                self.toast_banner = Some(reason.into());
                cx.notify();
            }
        }
    }

    /// Sorts the list by `sort`, or puts it in its own order, remembers it as Settings › Issue
    /// list says, and reads the list again from the first page.
    pub(super) fn set_list_sort(
        &mut self,
        sort: Option<ListSort>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sort = sort;
        self.sorted_view = Some(self.active_view.clone());
        self.remember_list_sort(sort);
        self.show_list_jql(window, cx);
        self.load_active_view(None, window, cx);
    }

    /// Remembers `sort` for the listed view, and stores it when that changed anything.
    fn remember_list_sort(&mut self, sort: Option<ListSort>) {
        let key = sort_memory_key(&self.active_view);
        if remember_sort(
            self.list_sort_settings.remember,
            &mut self.remembered_sorts,
            key.as_deref(),
            sort,
        ) {
            self.store_list_sorts();
        }
    }

    /// Stores the Settings › Issue list options and the sorts they keep.
    fn store_list_sorts(&mut self) {
        let session = self.service_session;
        let settings = self.list_sort_settings;
        let sorts = self.remembered_sorts.clone();
        let svc = self.service.clone();
        // A local write, left to finish; dropping its handle detaches it.
        drop(self.run_tokio(async move {
            if let Err(error) = svc.save_list_sorts(session, settings, sorts).await {
                tracing::warn!(%error, "the list sorts were not stored");
            }
        }));
    }

    /// View › Sort by own order: puts a saved view, typed query, Recent or Favourites back in
    /// its own order and forgets the sort chosen for it.
    pub(super) fn on_sort_in_own_order(
        &mut self,
        _: &SortInOwnOrder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        if let Some(reason) = self.own_order_reason() {
            self.toast_banner = Some(reason.into());
            cx.notify();
            return;
        }
        if self.has_built_query() {
            self.toast_banner = Some(
                "Project lists and My Work have no order of their own: choose a column \
                 heading to sort them."
                    .into(),
            );
            cx.notify();
            return;
        }
        self.set_list_sort(None, window, cx);
    }

    /// What a query list's load said about its order: when the sort could not be applied, the
    /// list is in its own order and the reason is shown. A sort remembered for the view alone is
    /// forgotten, so it is not tried again; one every list shares is kept for the others.
    pub(super) fn apply_query_order(
        &mut self,
        order: Option<QueryOrder>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(QueryOrder::KeptOwn(why)) = order else {
            return;
        };
        self.sort = None;
        if self.list_sort_settings.remember == RememberListSort::PerView {
            self.remember_list_sort(None);
        }
        self.show_list_jql(window, cx);
        self.toast_banner = Some(why);
    }

    /// Settings › Issue list › Remember list sort. The listed view keeps its sort, remembered
    /// the new way; not remembering forgets every sort kept so far.
    pub(super) fn set_remember_list_sort(
        &mut self,
        remember: RememberListSort,
        cx: &mut Context<Self>,
    ) {
        self.list_sort_settings.remember = remember;
        if remember == RememberListSort::DontRemember {
            self.remembered_sorts = Default::default();
        }
        let key = sort_memory_key(&self.active_view);
        remember_sort(
            remember,
            &mut self.remembered_sorts,
            key.as_deref(),
            self.sort,
        );
        self.store_list_sorts();
        cx.notify();
    }

    /// Settings › Issue list › Column sort in saved views and custom JQL.
    pub(super) fn set_query_list_sort(
        &mut self,
        query_lists: QueryListSort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list_sort_settings.query_lists = query_lists;
        self.store_list_sorts();
        self.show_list_jql(window, cx);
        self.reload_issue_list(window, cx);
    }

    /// Reads the listed issues again, when an issue list is on screen.
    fn reload_issue_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(
            self.active_view,
            ActiveView::Releases(_) | ActiveView::Hierarchy(_)
        ) {
            self.load_active_view(None, window, cx);
        }
        cx.notify();
    }

    /// Offline, a project list or My Work sorted in a way the cache cannot order is listed by
    /// updated instead, with a message, so the list is still shown rather than refused. The
    /// sort remembered for it is kept for when Jira can be read again.
    pub(super) fn sort_readable_offline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sort) = self.sort.filter(|_| self.has_built_query()) else {
            return;
        };
        let reading = sort_for_reading(sort, self.writes_offline());
        if reading == sort {
            return;
        }
        let name = SortColumn::of(sort.0).map_or("that column", SortColumn::name);
        self.toast_banner = Some(format!(
            "Sorted by updated, newest first: the list can't be sorted by {name} while offline."
        ));
        self.sort = Some(reading);
        self.show_list_jql(window, cx);
    }

    /// The JQL the listed view is read with, as the JQL bar shows it: a project list's or My
    /// Work's, or a saved view's or typed query's with its `ORDER BY` replaced when sorted.
    fn list_jql(&self) -> Option<String> {
        let (field, direction) = self.sort.unwrap_or(DEFAULT_SORT);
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
                b.assignee_filter(self.assignee_filter)
            }
            ActiveView::MyWork => rusty_jira_search::JqlBuilder::new().assigned_to_current_user(),
            ActiveView::SavedView { jql, .. } | ActiveView::CustomJql(jql) => {
                let sorted = self.reading_sort().and_then(|(field, direction)| {
                    rusty_jira_search::replace_order_by(jql, field, direction)
                });
                return Some(sorted.unwrap_or_else(|| jql.clone()));
            }
            _ => return None,
        };
        Some(builder.order_by(field, direction).build())
    }

    /// Shows the JQL the listed view is read with in the JQL bar.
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

    /// The Settings › Issue list options, each applied, stored and used to read the list again
    /// as soon as it is clicked.
    pub(super) fn render_list_sort_settings(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = self.list_sort_settings;
        // Each option is found by its selector, and shows its state in an inner one ending
        // `-on` or `-off`, for the tests.
        let option = |selector: &'static str, on: bool, chip: AnyElement| {
            div().debug_selector(move || selector.to_owned()).child(
                div()
                    .debug_selector(move || format!("{selector}-{}", if on { "on" } else { "off" }))
                    .child(chip),
            )
        };
        let remember = |value: RememberListSort, selector: &'static str, label: &'static str| {
            let on = settings.remember == value;
            option(
                selector,
                on,
                filter_chip(
                    selector,
                    label,
                    on,
                    pal,
                    cx.listener(move |this, _, _, cx| {
                        this.set_remember_list_sort(value, cx);
                    }),
                ),
            )
        };
        let query = |value: QueryListSort, selector: &'static str, label: &'static str| {
            let on = settings.query_lists == value;
            option(
                selector,
                on,
                filter_chip(
                    selector,
                    label,
                    on,
                    pal,
                    cx.listener(move |this, _, window, cx| {
                        this.set_query_list_sort(value, window, cx);
                    }),
                ),
            )
        };
        let row = |caption: &'static str| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(pal.text_secondary)
                        .child(caption),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                row("Remember list sort:")
                    .child(remember(
                        RememberListSort::PerView,
                        "set-sort-per-view",
                        "Per view",
                    ))
                    .child(remember(
                        RememberListSort::OneForAllLists,
                        "set-sort-all-lists",
                        "One sort for all lists",
                    ))
                    .child(remember(
                        RememberListSort::DontRemember,
                        "set-sort-dont-remember",
                        "Don't remember",
                    )),
            )
            .child(
                row("Column sort in saved views and custom JQL:")
                    .child(query(
                        QueryListSort::ReplaceOrder,
                        "set-query-sort-replace",
                        "Replace the view's order",
                    ))
                    .child(query(
                        QueryListSort::KeepOwnOrder,
                        "set-query-sort-keep",
                        "Keep the view's own order",
                    )),
            )
            .into_any_element()
    }

    /// The heading row: each column's heading, with ▲ or ▼ on the sorted one.
    pub(super) fn render_list_headings(
        &self,
        pal: &Palette,
        columns: &crate::column_layout::Fitted,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .debug_selector(|| "list-headings".to_owned())
            .on_drag_move(cx.listener(Self::on_column_drag_move))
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
            .children(SortColumn::ALL.into_iter().map(|column| {
                let heading = self.render_list_heading(column, columns, pal, cx);
                self.resizable_heading(column, columns, heading, cx)
            }))
            .into_any_element()
    }

    fn render_list_heading(
        &self,
        column: SortColumn,
        columns: &crate::column_layout::Fitted,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.sort_heading_state(column);
        let shown = self.reading_sort();
        let sorted = shown.is_some_and(|sort| sort.0 == column.field());
        let name = column.name();
        let marker = match (state, shown.filter(|_| sorted)) {
            (HeadingState::Unavailable(_), _) => "unavailable",
            (_, Some((_, SortDirection::Asc))) => "asc",
            (_, Some((_, SortDirection::Desc))) => "desc",
            (_, None) => "off",
        };
        let label: SharedString = heading_label(shown, column, state).into();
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
                    .child(heading_text(shown, column, state)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose_sort_heading(column, window, cx);
            }));
        // A resizable column's heading fills the cell that holds it and its handle.
        let resizable = crate::column_layout::limits(column).is_some();
        let cell = match columns.width(column) {
            Some(_) if resizable => cell.w_full(),
            Some(width) => cell.w(px(width)),
            None => cell.flex_1().min_w_0(),
        };
        match state {
            HeadingState::Sortable => cell.cursor_pointer().into_any_element(),
            HeadingState::Unavailable(_) => cell.into_any_element(),
        }
    }
}
