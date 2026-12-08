//! The context menu of a Hierarchy node (#107), opened by right-clicking a row of the tree
//! or a card of the graph, or with Shift+F10 or the Menu key on the selected node. It offers
//! a new issue under the node (a child issue under an epic, a sub-issue under a standard
//! issue) and a link from it. An issue created there is kept in the hierarchy until Jira's
//! search returns it.

use super::*;
use crate::new_issue::{NewIssueParent, child_menu_item};

/// How long an issue created in a hierarchy is kept there while Jira's search does not
/// return it. Search usually catches up within seconds.
const KEEP_CREATED_FOR: chrono::Duration = chrono::Duration::minutes(15);

/// The context menu open on a Hierarchy node, which is the selected node.
pub(super) struct HierarchyMenu {
    /// Where the menu's top-left corner sits, in window coordinates.
    pub(super) position: gpui::Point<gpui::Pixels>,
    pub(super) menu: Entity<PopupMenu>,
    /// Close the menu when it is dismissed or loses focus.
    _subscriptions: [Subscription; 2],
}

impl WorkspaceView {
    /// Selects the Hierarchy node `key` and opens its menu with its top-left corner at
    /// `position`. The new issue item fits the node's level, and is disabled under a sub-task,
    /// offline, or once Jira has said the user cannot create issues in the project, saying
    /// which. Closing the menu returns focus to the tree.
    pub(super) fn open_hierarchy_menu(
        &mut self,
        key: IssueKey,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(issue) = self.hierarchy_state.issue(&key).cloned() else {
            return;
        };
        self.hierarchy_state.selected_node_key = Some(key.clone());
        let parent = NewIssueParent::of(&issue);
        let (label, enabled) = child_menu_item(
            parent.level,
            self.writes_offline(),
            self.create_permission.get(&issue.project_key).copied(),
        );
        let (link_label, link_enabled) = self.link_menu_item(&issue.project_key);
        let view = cx.entity().downgrade();
        // The tree, or the workspace while the tree pane is collapsed.
        let tree_focus = self.home_focus().clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let (create_view, open_view, link_view) = (view.clone(), view.clone(), view.clone());
            let link_issue = issue.clone();
            let (parent, project) = (parent.clone(), issue.project_key.clone());
            let (open_key, open_summary) = (issue.key.clone(), issue.summary.clone());
            menu.action_context(tree_focus)
                .item(
                    PopupMenuItem::new(label.clone())
                        .disabled(!enabled)
                        .on_click(move |_, window, cx| {
                            let (project, parent) = (project.clone(), parent.clone());
                            let _ = create_view.update(cx, |this, cx| {
                                this.open_new_issue(project, Some(parent), window, cx);
                            });
                        }),
                )
                .separator()
                .item(PopupMenuItem::new("Open").on_click(move |_, window, cx| {
                    let (key, summary) = (open_key.clone(), open_summary.clone());
                    let _ = open_view.update(cx, |this, cx| {
                        this.open_issue_in_tab(key, Some(summary), window, cx);
                    });
                }))
                .separator()
                .item(
                    PopupMenuItem::new(link_label)
                        .disabled(!link_enabled)
                        .on_click(move |_, window, cx| {
                            let issue = link_issue.clone();
                            let _ = link_view.update(cx, |this, cx| {
                                this.open_link_issue(issue, window, cx);
                            });
                        }),
                )
        });
        let dismissed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.hierarchy_menu = None;
            cx.notify();
        });
        let blurred = cx.on_focus_out(&menu.focus_handle(cx), window, |this, _, _, cx| {
            this.hierarchy_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.hierarchy_menu = Some(HierarchyMenu {
            position,
            menu,
            _subscriptions: [dismissed, blurred],
        });
        cx.notify();
    }

    /// Opens the selected Hierarchy node's menu from the keyboard, just below its tree row,
    /// or at the top of the tree when that row is not shown.
    pub(super) fn open_selected_hierarchy_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.hierarchy_state.selected_node_key.clone() else {
            return;
        };
        let filter = self.tree_filter_input.read(cx).value().to_string();
        let scroll = &self.hierarchy_state.tree_scroll;
        let row = self
            .hierarchy_state
            .tree_row_index(&filter, &key)
            .and_then(|ix| {
                scroll.scroll_to_item(ix);
                scroll.bounds_for_item(ix)
            });
        // A row being scrolled into view is measured where it was, so the menu is kept within
        // the tree.
        let tree = scroll.bounds();
        let position = match row {
            Some(row) => gpui::point(
                row.left() + px(24.0),
                row.bottom().max(tree.top()).min(tree.bottom()),
            ),
            None => tree.origin + gpui::point(px(24.0), px(24.0)),
        };
        self.open_hierarchy_menu(key, position, window, cx);
    }

    /// Shows `issue`, just created in the project whose hierarchy is on screen, without
    /// waiting for Jira's search to return it: it is added to the hierarchy, and selected
    /// when it was created under a parent, then the hierarchy is reloaded. Until a reload
    /// includes it, it is kept, so a reload that comes too soon does not lose it.
    pub(super) fn show_created_in_hierarchy(
        &mut self,
        issue: Issue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (key, project) = (issue.key.clone(), issue.project_key.clone());
        let select = issue.parent_key.is_some();
        self.hierarchy_created.retain(|i| i.key != key);
        self.hierarchy_created.push(issue.clone());
        let mut issues = self.hierarchy_state.issues().to_vec();
        issues.retain(|i| i.key != key);
        issues.push(issue);
        self.hierarchy_state.set_issues(issues);
        if select {
            self.reveal_in_hierarchy(&key, &project, window, cx);
        }
        self.open_hierarchy(project, None, window, cx);
    }

    /// `issues`, as Jira's search returned them for `project`'s hierarchy, with the issues
    /// created there that the search does not include yet. Those it does include, those of
    /// any other project, and those created more than [`KEEP_CREATED_FOR`] ago (which may
    /// since have been deleted) are no longer kept.
    pub(super) fn with_created_issues(
        &mut self,
        project: &ProjectKey,
        mut issues: Vec<Issue>,
    ) -> Vec<Issue> {
        let now = Utc::now();
        self.hierarchy_created.retain(|created| {
            &created.project_key == project
                && now - created.fetched_at < KEEP_CREATED_FOR
                && !issues.iter().any(|i| i.key == created.key)
        });
        issues.extend(self.hierarchy_created.iter().cloned());
        issues
    }
}
