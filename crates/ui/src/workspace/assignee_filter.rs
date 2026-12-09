//! The Assignee chip (#5): narrows a project list to the issues assigned to the signed-in user,
//! or to those assigned to nobody. Clicking the chip cycles Anyone → Me → Unassigned; View ›
//! Assigned to me and View › Unassigned issues turn each on or off. The choice applies to
//! project lists only and stays as it is when another project is opened, for the session.

use super::*;

/// What the list says when it has no rows and nothing went wrong.
const NO_MATCHES: &str = "No tickets match the current view or filter.";

impl WorkspaceView {
    /// The Assignee chip, built here so its elements are not held in the list pane's frame
    /// (#151). Its label names the filter in force, so its state is not shown by colour alone.
    pub(super) fn render_assignee_chip(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let value = match self.assignee_filter {
            AssigneeFilter::Anyone => "All",
            AssigneeFilter::Me => "Me",
            AssigneeFilter::Unassigned => "Unassigned",
        };
        div()
            .debug_selector(|| "chip-assignee".to_owned())
            .child(filter_chip(
                "chip-assignee",
                &chip_label("Assignee", value),
                self.assignee_filter != AssigneeFilter::Anyone,
                pal,
                cx.listener(|this, _, window, cx| {
                    let next = match this.assignee_filter {
                        AssigneeFilter::Anyone => AssigneeFilter::Me,
                        AssigneeFilter::Me => AssigneeFilter::Unassigned,
                        AssigneeFilter::Unassigned => AssigneeFilter::Anyone,
                    };
                    this.set_assignee_filter(next, window, cx);
                }),
            ))
            .into_any_element()
    }

    pub(super) fn on_toggle_assigned_to_me(
        &mut self,
        _: &ToggleAssignedToMe,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_assignee_filter(AssigneeFilter::Me, window, cx);
    }

    pub(super) fn on_toggle_unassigned_issues(
        &mut self,
        _: &ToggleUnassignedIssues,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_assignee_filter(AssigneeFilter::Unassigned, window, cx);
    }

    /// Turns `filter` on, or off when it is already on.
    fn toggle_assignee_filter(
        &mut self,
        filter: AssigneeFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = if self.assignee_filter == filter {
            AssigneeFilter::Anyone
        } else {
            filter
        };
        self.set_assignee_filter(next, window, cx);
    }

    /// Lists the project again from its first page with `filter`, showing the JQL it is read
    /// with in the JQL bar. Elsewhere the filter is left as it is and a note says why, as it
    /// narrows project lists only.
    fn set_assignee_filter(
        &mut self,
        filter: AssigneeFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.active_view, ActiveView::Project { .. }) {
            self.toast_banner = Some("The assignee filter applies to project lists only.".into());
            cx.notify();
            return;
        }
        self.assignee_filter = filter;
        self.show_list_jql(window, cx);
        self.load_active_view(None, window, cx);
    }
}

/// What an empty list says: on a project list narrowed by the Assignee chip, whose issues it
/// looked for. Rows hidden by the local filter, or another list, get the general message.
pub(super) fn empty_list_message(
    view: &ActiveView,
    status_filter: &str,
    type_filter: &str,
    assignee: AssigneeFilter,
    local_filter_active: bool,
) -> String {
    let ActiveView::Project { key, preset } = view else {
        return NO_MATCHES.to_owned();
    };
    if local_filter_active {
        return NO_MATCHES.to_owned();
    }
    let narrowed =
        status_filter != "All" || type_filter != "All" || *preset == ProjectPreset::OpenBugs;
    match (assignee, narrowed) {
        (AssigneeFilter::Anyone, _) => NO_MATCHES.to_owned(),
        (AssigneeFilter::Me, false) => format!("No issues in {key} are assigned to you."),
        (AssigneeFilter::Me, true) => {
            format!("No issues in {key} assigned to you match the other filters.")
        }
        (AssigneeFilter::Unassigned, false) => format!("No issues in {key} are unassigned."),
        (AssigneeFilter::Unassigned, true) => {
            format!("No unassigned issues in {key} match the other filters.")
        }
    }
}
