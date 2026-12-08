//! Favourite issues (#3). An issue is marked or unmarked from its row's menu, the issue panel's
//! Favourite button or `Ctrl/Cmd+D` for the open issue. Nothing changes on screen until storage
//! confirms. Under My Work › Favourites a removed issue's row goes at once, the next row is
//! selected and its tab stays open, so it can be marked again; the favourites the view cannot
//! list are named below its rows, with the reason and a way to remove them.

use super::*;
use crate::favourites::unavailable_favourite_text;

impl WorkspaceView {
    /// Whether `key` is one of the app's favourite issues, as last stored.
    pub(super) fn is_favourite_issue(&self, key: &IssueKey) -> bool {
        self.favourite_keys.contains(key)
    }

    /// Makes `key` a favourite issue, or not, and shows it so once storage confirms.
    pub(super) fn set_issue_favourite(
        &mut self,
        key: IssueKey,
        favourite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session_generation;
        let service_session = self.service_session;
        let svc = self.service.clone();
        let stored = key.clone();
        let handle = self.run_write(async move {
            svc.set_issue_favourite(service_session, &stored, favourite)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    return;
                }
                match this.task_output(joined) {
                    Some(Ok(())) => this.show_issue_favourite(key, favourite, window, cx),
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

    /// Shows a stored change to `key`'s favourite: the sidebar's count, and under Favourites
    /// its row, which a removal drops at once, selecting the next row. Favourites is then read
    /// again, which also drops a reading of it begun before the change.
    fn show_issue_favourite(
        &mut self,
        key: IssueKey,
        favourite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.favourite_keys.retain(|k| k != &key);
        if favourite {
            self.favourite_keys.insert(0, key.clone());
        }
        self.unavailable_favourites.retain(|(k, _)| k != &key);
        self.toast_banner = Some(if favourite {
            format!("Added {key} to favourites")
        } else {
            format!("Removed {key} from favourites")
        });
        if self.active_view == ActiveView::Favourites {
            if !favourite {
                let selected = self.selected_issue_id();
                self.issues.retain(|issue| issue.key != key);
                self.apply_filter(selected);
            }
            self.load_active_view(None, window, cx);
        }
    }

    /// `Ctrl/Cmd+D` or Edit › Add or remove favourite: marks the open issue a favourite, or
    /// unmarks it.
    pub(super) fn on_toggle_favourite_issue(
        &mut self,
        _: &ToggleFavouriteIssue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let Some(key) = self.active_detail.as_ref().map(|d| d.issue.key.clone()) else {
            return;
        };
        let favourite = !self.is_favourite_issue(&key);
        self.set_issue_favourite(key, favourite, window, cx);
    }

    /// Edit › Remove favourites Jira no longer has: removes each favourite Favourites lists as
    /// not returned by Jira. Those not read, as offline, are kept.
    pub(super) fn on_remove_unavailable_favourites(
        &mut self,
        _: &RemoveUnavailableFavourites,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let gone: Vec<IssueKey> = self
            .unavailable_favourites
            .iter()
            .filter(|(_, why)| *why == FavouriteUnavailable::NotReturned)
            .map(|(key, _)| key.clone())
            .collect();
        if gone.is_empty() {
            let why = if self.active_view != ActiveView::Favourites {
                "Open My Work › Favourites to see which favourites Jira no longer has."
            } else if self.unavailable_favourites.is_empty() {
                "No favourites to remove: Jira returned them all."
            } else {
                "No favourites removed: those not available could not be read from Jira, so \
                 they are kept."
            };
            self.toast_banner = Some(why.into());
            cx.notify();
            return;
        }
        for key in gone {
            self.set_issue_favourite(key, false, window, cx);
        }
    }

    /// Under My Work › Favourites, the favourites it could not list: each key, why, and a
    /// Remove button.
    pub(super) fn render_unavailable_favourites(
        &self,
        pal: &Palette,
        mono: &SharedString,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.active_view != ActiveView::Favourites || self.unavailable_favourites.is_empty() {
            return None;
        }
        // Up to 100 can be listed, so the section scrolls rather than squeezing the rows.
        let mut section = div()
            .id("fav-unavailable")
            .max_h(px(160.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(pal.border)
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(pal.text_caption)
                    .child("NOT AVAILABLE"),
            );
        for (key, why) in &self.unavailable_favourites {
            let row_id = format!("fav-unavail-{key}");
            let remove_id = format!("fav-unavail-remove-{key}");
            let remove_key = key.clone();
            section = section.child(
                div()
                    .debug_selector(move || row_id.clone())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .py_1()
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_size(px(12.0))
                            .text_color(pal.text_primary)
                            .child(key.as_str().to_owned()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.0))
                            .text_color(pal.text_muted)
                            .child(unavailable_favourite_text(*why)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(remove_id.clone()))
                            .debug_selector(move || remove_id.clone())
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(pal.border_control)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .text_color(pal.text_secondary)
                            .child("Remove")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_issue_favourite(remove_key.clone(), false, window, cx);
                            })),
                    ),
            );
        }
        Some(section.into_any_element())
    }
}

impl WorkspaceView {
    /// The issue panel's Favourite button for `key`. When it is one, the star and label take
    /// the accent colour and the label gains a tick, so it is said by more than colour.
    pub(super) fn render_favourite_button(
        &self,
        key: &IssueKey,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.is_favourite_issue(key);
        let state = if on {
            "insp-favourite-on"
        } else {
            "insp-favourite-off"
        };
        let (label, colour) = if on {
            ("Favourite ✓", pal.accent)
        } else {
            ("Favourite", pal.text_secondary)
        };
        let key = key.clone();
        div()
            .id("insp-favourite")
            .debug_selector(|| "insp-favourite".to_owned())
            .h(px(28.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(pal.border_control)
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .text_color(colour)
            .child(
                div()
                    .debug_selector(move || state.to_owned())
                    .child(stroke_icon(StrokeIcon::Star, 12.0, colour)),
            )
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                let favourite = !this.is_favourite_issue(&key);
                this.set_issue_favourite(key.clone(), favourite, window, cx);
            }))
            .into_any_element()
    }
}
