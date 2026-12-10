//! Opening Jira's pages in the browser (#29). Every link to the site is opened by
//! [`WorkspaceView::open_site_link`], which opens only https pages of the connected site, and
//! nothing from the demo workspace, which has no site.
//!
//! An issue's menus hold an Open in Jira submenu with the pages it leads to: the issue, its
//! parent, its project and, in a submenu of their own, the project's boards. Jira is asked for
//! the boards when that submenu is first shown, and they are kept for the project until the
//! workspace is refreshed or the site left.

use super::*;
use gpui::WeakEntity;
use rusty_jira_domain::{Board, JiraPage, check_opens_on_site};
use std::cell::Cell;
use std::rc::Rc;

/// Why nothing is opened from the demo workspace.
const DEMO_HAS_NO_SITE: &str = "The demo workspace has no Jira site to open.";

/// More boards than this, and their menu scrolls.
const BOARDS_SHOWN: usize = 12;

/// What the Open in Jira submenu of a menu is built from.
#[derive(Clone)]
pub(super) struct JiraPagesMenu {
    view: WeakEntity<WorkspaceView>,
    pages: Vec<JiraPage>,
    /// The project whose boards are offered, with those already listed.
    boards_of: Option<(ProjectKey, Option<Vec<Board>>)>,
    /// Whether pages can be opened at all: not in the demo workspace.
    available: bool,
}

impl JiraPagesMenu {
    /// Adds the Open in Jira submenu to `menu`, or in the demo, an item saying why not.
    pub(super) fn add_to(
        self,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        if !self.available {
            return menu.item(PopupMenuItem::new("Open in Jira (not in the demo)").disabled(true));
        }
        menu.submenu("Open in Jira", window, cx, move |menu, window, cx| {
            self.clone().pages_in(menu, window, cx)
        })
    }

    /// Adds an item for each page, and the Board submenu, to `menu`.
    fn pages_in(
        self,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let view = self.view;
        let menu = self
            .pages
            .into_iter()
            .fold(menu, |menu, page| menu.item(page_item(&view, page)));
        let Some((project, listed)) = self.boards_of else {
            return menu;
        };
        menu.submenu("Board", window, cx, move |menu, _, cx| match &listed {
            Some(boards) => boards_in(menu, &view, &project, boards),
            None => menu.item(boards_pending(&view, &project, cx.entity().downgrade())),
        })
    }
}

/// The item that opens `page`.
fn page_item(view: &WeakEntity<WorkspaceView>, page: JiraPage) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(page.label()).on_click(move |_, _, cx| {
        let _ = view.update(cx, |this, cx| this.open_jira_page(&page, cx));
    })
}

/// Adds an item for each of `project`'s `boards` to `menu`, or one saying it has none.
fn boards_in(
    menu: PopupMenu,
    view: &WeakEntity<WorkspaceView>,
    project: &ProjectKey,
    boards: &[Board],
) -> PopupMenu {
    if boards.is_empty() {
        return menu.item(PopupMenuItem::new(format!("No boards for {project}")).disabled(true));
    }
    boards
        .iter()
        .cloned()
        .fold(menu, |menu, board| {
            menu.item(page_item(view, JiraPage::Board(board)))
        })
        .scrollable(boards.len() > BOARDS_SHOWN)
}

/// The item shown while `project`'s boards are asked for. A submenu is drawn only once it is
/// shown, so drawing this item is what asks for them, once.
fn boards_pending(
    view: &WeakEntity<WorkspaceView>,
    project: &ProjectKey,
    menu: WeakEntity<PopupMenu>,
) -> PopupMenuItem {
    let (view, project) = (view.clone(), project.clone());
    let asked = Rc::new(Cell::new(false));
    PopupMenuItem::element(move |window, cx| {
        if !asked.replace(true) {
            let (view, project, menu) = (view.clone(), project.clone(), menu.clone());
            window.defer(cx, move |window, cx| {
                let _ = view.update(cx, |this, cx| this.list_boards(project, menu, window, cx));
            });
        }
        div().child("Looking up boards…")
    })
    .disabled(true)
}

/// Why a project's boards cannot be listed, for their menu.
pub(super) fn boards_unavailable(error: &JiraError) -> &'static str {
    match error {
        JiraError::Offline { .. } => "Boards unavailable (offline)",
        JiraError::Forbidden(_) => "Boards unavailable (no access to Jira Software)",
        JiraError::NotFound(_) => "Boards unavailable (not found on this site)",
        JiraError::Unauthorized(_) => "Boards unavailable (sign-in rejected)",
        _ => "Boards unavailable (Jira could not be read)",
    }
}

impl WorkspaceView {
    /// Why nothing can be opened in Jira, if so.
    pub(super) fn jira_closed_reason(&self) -> Option<&'static str> {
        self.connection
            .as_ref()
            .is_none_or(|c| c.is_demo)
            .then_some(DEMO_HAS_NO_SITE)
    }

    /// Opens `link`, the page of `name`, in the default browser if it is an https page of the
    /// connected site. The platform reports nothing back, so the message says only that it was
    /// asked to.
    pub(super) fn open_site_link(
        &mut self,
        name: &str,
        link: Result<String, JiraError>,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.jira_closed_reason() {
            self.toast_banner = Some(reason.into());
            cx.notify();
            return;
        }
        let site = self.site_base_url();
        match link.and_then(|link| check_opens_on_site(&link, &site).map(|()| link)) {
            Ok(link) => {
                cx.open_url(&link);
                self.toast_banner = Some(format!("Opening {name} in your browser"));
            }
            Err(error) => self.record_error(format!("The link could not be opened. {error}")),
        }
        cx.notify();
    }

    pub(super) fn open_jira_page(&mut self, page: &JiraPage, cx: &mut Context<Self>) {
        let name = match page {
            JiraPage::Issue(key) | JiraPage::Parent(key) => key.to_string(),
            JiraPage::Project(_) | JiraPage::Board(_) => page.label(),
        };
        self.open_site_link(&name, page.url(&self.site_base_url()), cx);
    }

    /// Opens `key`'s own page.
    pub(super) fn open_issue_in_jira(&mut self, key: IssueKey, cx: &mut Context<Self>) {
        self.open_jira_page(&JiraPage::Issue(key), cx);
    }

    /// Go › Open in Jira: the issue of the menu that is open, which closes, or else the
    /// selected node on Hierarchy, the active tab's issue, or the selected row's.
    pub(super) fn on_open_in_jira(
        &mut self,
        _: &OpenInJira,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let row_menu = self.row_menu.take().map(|menu| menu.issue_key);
        let tab_menu = self.tab_menu.take().map(|menu| menu.key);
        let menu_issue = row_menu.or(tab_menu);
        if menu_issue.is_some() {
            window.focus(&self.home_focus().clone(), cx);
        }
        let on_screen = || match &self.active_view {
            ActiveView::Hierarchy(_) => self.hierarchy_state.selected_node_key.clone(),
            _ => self.active_tab_key.clone().or_else(|| {
                self.selected_index
                    .and_then(|pos| self.filtered_issue(pos))
                    .map(|issue| issue.key.clone())
            }),
        };
        if let Some(key) = menu_issue.or_else(on_screen) {
            self.open_issue_in_jira(key, cx);
        }
    }

    /// The Open in Jira submenu for the issue `key` under `parent`.
    pub(super) fn jira_pages_menu(
        &self,
        key: &IssueKey,
        parent: Option<&IssueKey>,
        cx: &Context<Self>,
    ) -> JiraPagesMenu {
        JiraPagesMenu {
            view: cx.entity().downgrade(),
            pages: JiraPage::for_issue(key, parent),
            boards_of: key.project_key().map(|project| {
                let listed = self.project_boards.get(&project).cloned();
                (project, listed)
            }),
            available: self.jira_closed_reason().is_none(),
        }
    }

    /// Opens a menu of the pages `issue` leads to at `position`, as right-clicking the
    /// inspector's Open in Jira button does.
    pub(super) fn open_jira_pages_menu(
        &mut self,
        issue: &Issue,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.jira_closed_reason() {
            self.toast_banner = Some(reason.into());
            cx.notify();
            return;
        }
        let pages = self.jira_pages_menu(&issue.key, issue.parent_key.as_ref(), cx);
        let focus = self.focus_handle.clone();
        let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
            pages
                .clone()
                .pages_in(menu.action_context(focus), window, cx)
        });
        self.show_row_menu(issue.key.clone(), position, menu, window, cx);
    }

    /// The inspector's Open in Jira button: a click opens the issue, and a right-click the menu
    /// of the pages it leads to. In the demo it is dimmed and says why.
    pub(super) fn render_open_in_jira_button(
        &self,
        issue: &Issue,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let closed = self.jira_closed_reason();
        let hint = closed.unwrap_or("Right-click for its parent, project and boards");
        let key = issue.key.clone();
        let issue = issue.clone();
        div()
            .id("insp-open-jira")
            .debug_selector(|| "insp-open-jira".to_owned())
            .h(px(28.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(pal.border_control)
            .cursor_pointer()
            .flex()
            .items_center()
            .text_size(px(12.0))
            .text_color(if closed.is_some() {
                pal.text_muted
            } else {
                pal.text_secondary
            })
            .aria_description(hint)
            .tooltip(move |window, cx| Tooltip::new(hint).build(window, cx))
            .child("Open in Jira ↗")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_issue_in_jira(key.clone(), cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_jira_pages_menu(&issue, event.position, window, cx);
                }),
            )
            .into_any_element()
    }

    /// The issue's key in the inspector header, which a Ctrl/Cmd+click opens in Jira.
    pub(super) fn render_inspector_key(
        &self,
        key: &IssueKey,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let opens = key.clone();
        div()
            .id("insp-key")
            .debug_selector(|| "insp-key".to_owned())
            .font_family(mono_font(cx))
            .text_size(px(12.0))
            .text_color(pal.text_primary)
            .child(key.as_str().to_owned())
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                if event.modifiers().secondary(cx) {
                    this.open_issue_in_jira(opens.clone(), cx);
                }
            }))
            .into_any_element()
    }

    /// Asks Jira for `project`'s boards and puts them, or why they cannot be listed, in
    /// `menu`. Only an answer is kept: after a failure, the next menu asks again.
    fn list_boards(
        &mut self,
        project: ProjectKey,
        menu: WeakEntity<PopupMenu>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session_generation;
        let svc = self.service.clone();
        let asked = project.clone();
        let handle = self.run_tokio(async move { svc.project_boards(&asked).await });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_read();
                    return;
                }
                let Some(result) = this.task_output(joined) else {
                    return;
                };
                let view = cx.entity().downgrade();
                match &result {
                    Ok(boards) => {
                        this.project_boards.insert(project.clone(), boards.clone());
                    }
                    Err(error) => {
                        tracing::warn!(%error, "a project's boards could not be listed");
                        #[cfg(test)]
                        {
                            this.boards_refused += 1;
                        }
                    }
                }
                // The menu may have been closed meanwhile.
                let _ = menu.update(cx, |menu, cx| {
                    menu.rebuild(window, cx, |menu, _, _| match &result {
                        Ok(boards) => boards_in(menu, &view, &project, boards),
                        Err(error) => {
                            menu.item(PopupMenuItem::new(boards_unavailable(error)).disabled(true))
                        }
                    });
                });
            });
        })
        .detach();
    }
}
