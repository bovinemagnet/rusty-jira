//! The issue tabs kept between sessions, and the actions that close several at once (#55).
//!
//! The open tabs and the active one are stored for each site and account whenever they change,
//! in the order they changed. On start, the saved tabs come back in order, with one keyed read
//! that names them and drops those whose issues are gone; only the active tab's issue is
//! loaded, and each other loads when first chosen. A reopened tab not checked at start, as
//! when Jira's search failed, is dropped quietly when its first load finds the issue gone.
//!
//! A tab's context menu, opened by right-clicking it or by Shift+F10 or the Menu key while the
//! tab strip has focus (Go › Tabs), closes it, the others, those to its left or right, or all.
//! Tabs with unsaved edits are closed only after one confirmation that names them all.

use super::*;
use crate::open_tabs::{
    CloseChoice, CloseScope, closed_by_choice, next_active, tabs_to_close, tabs_to_save,
};
use rusty_jira_application::SavedTabs;

/// The tabs last stored for the site, in tab order, and the active one.
pub(super) type StoredTabs = (Vec<IssueKey>, Option<IssueKey>);

/// A close of several tabs waiting for the answer to its confirmation.
pub(super) struct CloseTabsPrompt {
    /// The tabs it closes, in tab order.
    closing: Vec<IssueKey>,
    /// Those with unsaved edits or a typed comment when it was asked.
    unsaved: Vec<IssueKey>,
    /// The tab whose menu was used, made active if the active one closes.
    target: Option<IssueKey>,
}

/// An issue tab's open context menu.
pub(super) struct TabMenu {
    /// The tab the menu acts on.
    pub(super) key: IssueKey,
    /// Where the menu's top-left corner sits, in window coordinates; `None` when opened from
    /// the keyboard, which places it under its tab.
    pub(super) position: Option<gpui::Point<gpui::Pixels>>,
    pub(super) menu: Entity<PopupMenu>,
    /// Close the menu when it is dismissed or loses focus.
    _subscriptions: [Subscription; 2],
}

impl WorkspaceView {
    /// Stores the open tabs and the active one for the next start, when they differ from those
    /// last stored. Nothing is stored before the site's saved tabs have been put back. Each
    /// write waits for the one before, so a burst of tab changes is stored as it was made.
    pub(super) fn store_open_tabs(&mut self) {
        let Some(stored) = &self.stored_tabs else {
            return;
        };
        let keys: Vec<IssueKey> = self.open_tabs.iter().map(|t| t.key.clone()).collect();
        let active = self.active_tab_key.clone();
        let tabs = (tabs_to_save(&keys, active.as_ref()), active);
        if *stored == tabs {
            return;
        }
        self.stored_tabs = Some(tabs.clone());
        let svc = self.service.clone();
        let session = self.service_session;
        let previous = self.tabs_write.take();
        self.tabs_write = Some(self.run_tokio(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let (keys, active) = tabs;
            if let Err(error) = svc.save_open_tabs(session, keys, active).await {
                tracing::warn!(%error, "the open tabs were not stored");
            }
        }));
    }

    /// Puts back the tabs saved for this site, with the saved one active, and reads their
    /// issues in one keyed read; see [`Self::apply_saved_tabs`]. Until then, the issue list
    /// does not open its first issue, as a tab is active.
    pub(super) fn reopen_saved_tabs(
        &mut self,
        prefs: &WorkspacePreferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut saved: Vec<IssueKey> = Vec::new();
        for key in &prefs.open_tab_keys {
            if !saved.contains(key) {
                saved.push(key.clone());
            }
        }
        let active = prefs
            .active_tab_key
            .clone()
            .filter(|key| saved.contains(key))
            .or_else(|| saved.last().cloned());
        let saved = tabs_to_save(&saved, active.as_ref());
        self.stored_tabs = Some((saved.clone(), active.clone()));
        if saved.is_empty() {
            return;
        }
        self.open_tabs = saved
            .iter()
            .map(|key| OpenIssueTab {
                key: key.clone(),
                summary: key.as_str().to_owned(),
                dirty: false,
                draft: None,
                conflict: None,
                unavailable: false,
                reopened: true,
            })
            .collect();
        self.active_tab_key = active.clone();
        self.awaiting_saved_tabs = true;

        let session = self.session_generation;
        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.read_saved_tabs(&saved).await });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    return;
                }
                let Some(result) = this.task_output(joined) else {
                    return;
                };
                this.apply_saved_tabs(result, active, window, cx);
            });
        })
        .detach();
    }

    /// Names the reopened tabs, drops those whose issues are gone with one notice, then opens
    /// the saved active tab, or the last left when it was dropped, unless another tab was opened
    /// meanwhile. When the read fails, every tab is kept, to be checked when it is opened.
    fn apply_saved_tabs(
        &mut self,
        result: Result<SavedTabs, JiraError>,
        saved_active: Option<IssueKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Ok(saved) = result {
            for issue in saved.found {
                if let Some(tab) = self.tab_mut(&issue.key)
                    && tab.reopened
                {
                    tab.summary = issue.summary;
                }
            }
            let gone: Vec<IssueKey> = saved
                .dropped
                .into_iter()
                .filter(|key| self.open_tabs.iter().any(|t| &t.key == key))
                .collect();
            if !gone.is_empty() {
                self.open_tabs.retain(|t| !gone.contains(&t.key));
                let tabs = if gone.len() == 1 { "tab" } else { "tabs" };
                self.toast_banner = Some(format!(
                    "{} {tabs} from the last session could not be reopened: their issues were \
                     deleted, are no longer shown to you, or are not cached for offline use.",
                    gone.len()
                ));
            }
        }
        if std::mem::take(&mut self.awaiting_saved_tabs) {
            let remaining = self.tabs_left();
            match next_active(&remaining, saved_active.as_ref(), None) {
                Some(key) => self.show_issue_tab(key, None, window, cx),
                None => {
                    self.active_tab_key = None;
                    // The list may have loaded meanwhile without opening its first issue.
                    if let Some(first) = self.filtered_issue(0).cloned() {
                        self.selected_index = Some(0);
                        self.show_issue_tab(first.key, Some(first.summary), window, cx);
                    }
                }
            }
        }
        self.store_open_tabs();
        cx.notify();
    }

    /// The open tabs in order, each with whether its issue can be loaded.
    fn tabs_left(&self) -> Vec<(IssueKey, bool)> {
        self.open_tabs
            .iter()
            .map(|t| (t.key.clone(), !t.unavailable))
            .collect()
    }

    /// A tab's issue could not be loaded. A tab reopened from the last session whose issue is
    /// gone is dropped quietly, with a notice; any other failure is reported.
    pub(super) fn tab_load_failed(
        &mut self,
        key: IssueKey,
        error: JiraError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reopened = self.open_tabs.iter().any(|t| t.key == key && t.reopened);
        if !reopened || !matches!(error, JiraError::NotFound(_)) {
            self.record_error(error.actionable_message());
            return;
        }
        self.open_tabs.retain(|t| t.key != key);
        self.toast_banner = Some(format!(
            "{key} from the last session could not be reopened: its issue was deleted or is no \
             longer shown to you."
        ));
        match next_active(&self.tabs_left(), Some(&key), None) {
            Some(next) => self.show_issue_tab(next, None, window, cx),
            None => self.clear_active_tab(),
        }
        self.store_open_tabs();
    }

    /// Leaves no tab active and the inspector empty.
    fn clear_active_tab(&mut self) {
        self.active_tab_key = None;
        self.active_detail = None;
        self.inputs_issue = None;
    }

    /// Closes the tabs `scope` names on `target`'s menu, or every tab for
    /// [`CloseScope::All`] with no target. When any has unsaved edits or a typed comment, asks
    /// once first, naming them.
    pub(super) fn close_tabs(
        &mut self,
        scope: CloseScope,
        target: Option<IssueKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys: Vec<IssueKey> = self.open_tabs.iter().map(|t| t.key.clone()).collect();
        let closing = tabs_to_close(&keys, target.as_ref(), scope);
        if closing.is_empty() {
            return;
        }
        let unsaved = self.unsaved_among(&closing, cx);
        if unsaved.is_empty() {
            self.close_tabs_now(&closing, target.as_ref(), window, cx);
        } else {
            self.close_tab_warning = None;
            self.close_tabs_prompt = Some(CloseTabsPrompt {
                closing,
                unsaved,
                target,
            });
            cx.notify();
        }
    }

    /// Those of `keys` whose tabs hold unsaved edits or a typed comment.
    fn unsaved_among(&self, keys: &[IssueKey], cx: &App) -> Vec<IssueKey> {
        self.open_tabs
            .iter()
            .filter(|tab| keys.contains(&tab.key) && self.tab_unsaved(tab, cx))
            .map(|tab| tab.key.clone())
            .collect()
    }

    /// Answers the confirmation. Which tabs are unsaved is checked again, as they may have
    /// changed since it was asked.
    pub(super) fn answer_close_tabs(
        &mut self,
        choice: CloseChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.close_tabs_prompt.take() else {
            return;
        };
        let closing: Vec<IssueKey> = prompt
            .closing
            .into_iter()
            .filter(|key| self.open_tabs.iter().any(|t| &t.key == key))
            .collect();
        let unsaved = self.unsaved_among(&closing, cx);
        let closed = closed_by_choice(&closing, &unsaved, choice);
        self.close_tabs_now(&closed, prompt.target.as_ref(), window, cx);
        cx.notify();
    }

    /// Closes `closing` in one pass. Writes in flight for them are left to finish, their
    /// results handled as for any closed tab. If the active tab closes, `target` becomes
    /// active when it is open, or else the last tab left.
    fn close_tabs_now(
        &mut self,
        closing: &[IssueKey],
        target: Option<&IssueKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if closing.is_empty() {
            return;
        }
        for key in closing {
            self.drop_conflict(key);
        }
        if self
            .close_tab_warning
            .as_ref()
            .is_some_and(|key| closing.contains(key))
        {
            self.close_tab_warning = None;
        }
        self.open_tabs.retain(|t| !closing.contains(&t.key));
        let next = next_active(&self.tabs_left(), self.active_tab_key.as_ref(), target);
        if next != self.active_tab_key {
            match next {
                Some(key) => self.show_issue_tab(key, None, window, cx),
                None => self.clear_active_tab(),
            }
        }
        self.store_open_tabs();
        cx.notify();
    }

    /// The confirmation's question, naming the tabs with unsaved edits.
    pub(super) fn close_tabs_prompt_text(&self) -> String {
        let Some(prompt) = &self.close_tabs_prompt else {
            return String::new();
        };
        let names: Vec<&str> = prompt.unsaved.iter().map(IssueKey::as_str).collect();
        let (list, verb) = match names.as_slice() {
            [one] => ((*one).to_owned(), "has"),
            [rest @ .., last] => (format!("{} and {last}", rest.join(", ")), "have"),
            [] => (String::new(), "have"),
        };
        format!("{list} {verb} unsaved edits or a typed comment. Close them too?")
    }

    /// The confirmation, under the tab strip, when one is waiting.
    pub(super) fn render_close_tabs_prompt(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.close_tabs_prompt.as_ref()?;
        let answer = |id: &'static str, label: &'static str, choice: CloseChoice| {
            div().debug_selector(move || id.to_owned()).child(
                Button::new(id)
                    .small()
                    .label(label)
                    .when(choice == CloseChoice::CloseAll, |b| b.danger())
                    .when(choice != CloseChoice::CloseAll, |b| b.ghost())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.answer_close_tabs(choice, window, cx);
                    })),
            )
        };
        Some(
            div()
                .debug_selector(|| "close-tabs-prompt".to_owned())
                .px_4()
                .py_2()
                .bg(pal.warning_bg)
                .border_b_1()
                .border_color(pal.warning_border)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(pal.warning_text)
                        .child(self.close_tabs_prompt_text()),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(answer(
                            "close-tabs-close-all",
                            "Close all",
                            CloseChoice::CloseAll,
                        ))
                        .child(answer(
                            "close-tabs-keep-unsaved",
                            "Keep unsaved tabs open",
                            CloseChoice::KeepUnsaved,
                        ))
                        .child(answer("close-tabs-cancel", "Cancel", CloseChoice::Cancel)),
                )
                .into_any_element(),
        )
    }

    /// Opens `key`'s tab menu at `position`, or under the tab when `None`.
    pub(super) fn open_tab_menu(
        &mut self,
        key: IssueKey,
        position: Option<gpui::Point<gpui::Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let workspace_focus = self.focus_handle.clone();
        let keys: Vec<IssueKey> = self.open_tabs.iter().map(|t| t.key.clone()).collect();
        let closes_any = |scope| !tabs_to_close(&keys, Some(&key), scope).is_empty();
        let (others, left, right) = (
            closes_any(CloseScope::Others),
            closes_any(CloseScope::ToTheLeft),
            closes_any(CloseScope::ToTheRight),
        );
        let for_items = key.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let item = |label: &'static str, scope: Option<CloseScope>, enabled: bool| {
                let view = view.clone();
                let key = for_items.clone();
                PopupMenuItem::new(label)
                    .disabled(!enabled)
                    .on_click(move |_, window, cx| {
                        let key = key.clone();
                        let _ = view.update(cx, |this, cx| match scope {
                            None => this.close_tab(key, false, window, cx),
                            Some(scope) => this.close_tabs(scope, Some(key), window, cx),
                        });
                    })
            };
            menu.action_context(workspace_focus)
                .item(item("Close tab", None, true))
                .item(item("Close other tabs", Some(CloseScope::Others), others))
                .item(item(
                    "Close tabs to the left",
                    Some(CloseScope::ToTheLeft),
                    left,
                ))
                .item(item(
                    "Close tabs to the right",
                    Some(CloseScope::ToTheRight),
                    right,
                ))
                .separator()
                .item(item("Close all tabs", Some(CloseScope::All), true))
        });
        let dismissed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.tab_menu = None;
            cx.notify();
        });
        let blurred = cx.on_focus_out(&menu.focus_handle(cx), window, |this, _, _, cx| {
            this.tab_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.tab_menu = Some(TabMenu {
            key,
            position,
            menu,
            _subscriptions: [dismissed, blurred],
        });
        cx.notify();
    }

    /// Whether the tab strip has keyboard focus.
    pub(super) fn tabs_have_focus(&self, window: &Window) -> bool {
        self.tabs_focus.is_focused(window)
    }

    /// Go › Tabs: focuses the tab strip, where Shift+F10 opens the active tab's menu. Nothing
    /// happens where the strip is not shown, on Hierarchy and Releases, so focus is not left on
    /// something not drawn, which would stop the shortcuts.
    pub(super) fn on_focus_tabs(
        &mut self,
        _: &FocusTabs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let strip_shown = !matches!(
            self.active_view,
            ActiveView::Hierarchy(_) | ActiveView::Releases(_)
        );
        if self.dialog_open() || self.open_tabs.is_empty() || !strip_shown {
            return;
        }
        window.focus(&self.tabs_focus, cx);
        cx.notify();
    }

    /// View › Close all tabs.
    pub(super) fn on_close_all_tabs(
        &mut self,
        _: &CloseAllTabs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.close_tabs(CloseScope::All, None, window, cx);
    }

    /// Shift+F10 or the Menu key with the tab strip focused: the active tab's menu.
    pub(super) fn open_active_tab_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.active_tab_key.clone() {
            self.open_tab_menu(key, None, window, cx);
        }
    }
}
