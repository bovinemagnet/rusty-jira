//! The sidebar's projects from the keyboard (#107). `Ctrl/Cmd+Shift+E`, or Go › Projects, gives
//! them focus at the project on screen, showing the sidebar if it is hidden. `Up`/`Down` move
//! between projects, `Enter` opens the one highlighted and gives focus to its issues,
//! `Shift+F10` or the Menu key opens its menu (New issue…), and `Esc` gives focus back.

use super::*;

impl WorkspaceView {
    pub(super) fn on_focus_projects(
        &mut self,
        _: &FocusProjects,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        if self.sidebar_hidden(window) {
            self.toggle_sidebar(window, cx);
        }
        if self.sidebar_hidden(window) {
            self.toast_banner =
                Some("The window is too narrow to show the sidebar's projects.".to_owned());
            cx.notify();
            return;
        }
        let Some(project) = self.rail_project_key() else {
            return;
        };
        self.project_cursor = Some(project);
        window.focus(&self.projects_focus, cx);
        cx.notify();
    }

    /// Whether the sidebar is not drawn, being hidden or the window too narrow for it.
    fn sidebar_hidden(&self, window: &Window) -> bool {
        self.fitted_panes(f32::from(window.viewport_size().width))
            .sidebar
            .is_none()
    }

    /// Whether the sidebar's projects have keyboard focus.
    pub(super) fn projects_have_focus(&self, window: &Window) -> bool {
        self.projects_focus.is_focused(window)
    }

    /// Moves the highlight to the next project, or the previous when `forward` is false,
    /// stopping at either end.
    pub(super) fn step_project_cursor(&mut self, forward: bool, cx: &mut Context<Self>) {
        let at = self
            .project_cursor
            .as_ref()
            .and_then(|key| self.projects.iter().position(|p| &p.key == key));
        let next = match at {
            None => 0,
            Some(at) if forward => (at + 1).min(self.projects.len().saturating_sub(1)),
            Some(at) => at.saturating_sub(1),
        };
        if let Some(project) = self.projects.get(next) {
            self.project_cursor = Some(project.key.clone());
            cx.notify();
        }
    }

    /// Makes `project` one of the app's favourites, or not, and shows it so once storage
    /// confirms (#3); nothing changes on screen before then. A project not stored on this
    /// device, as under the Disabled cache policy, keeps no favourite, and the status bar says
    /// so.
    pub(super) fn set_project_favourite(
        &mut self,
        project: ProjectKey,
        favourite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session_generation;
        let service_session = self.service_session;
        let svc = self.service.clone();
        let key = project.clone();
        let handle = self.run_write(async move {
            svc.toggle_project_favourite(service_session, &key, favourite)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    return;
                }
                match this.task_output(joined) {
                    Some(Ok(true)) => {
                        if let Some(listed) = this.projects.iter_mut().find(|p| p.key == project) {
                            listed.is_favourite = favourite;
                        }
                        // A project no longer under Favourites stops notifying (#149).
                        this.drop_unlisted_project_source(&project, window, cx);
                    }
                    Some(Ok(false)) => this.record_error(format!(
                        "{project} is not stored on this device, so it cannot be kept as a \
                         favourite. Favourites need a cache policy other than Disabled."
                    )),
                    Some(Err(e)) => this.record_error(format!(
                        "The favourite could not be saved. {}",
                        e.actionable_message()
                    )),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the highlighted project's issues and gives them focus.
    pub(super) fn open_project_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project_cursor.clone() else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        self.select_project(project, ProjectPreset::All, window, cx);
    }

    /// Opens the highlighted project's menu just below its name; closing the menu gives focus
    /// back to the projects.
    pub(super) fn open_project_menu_at_cursor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project_cursor.clone() else {
            return;
        };
        let position = self
            .project_header_bounds
            .borrow()
            .get(&project)
            .map(|header| header.bottom_left() + gpui::point(px(24.0), px(0.0)))
            .unwrap_or_else(|| gpui::point(px(80.0), px(120.0)));
        let projects_focus = self.projects_focus.clone();
        self.open_project_menu(project, position, projects_focus, window, cx);
    }
}
