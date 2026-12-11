//! Highlighting the issues new to a list, or changed by others since they were opened (#33): a
//! tint and a NEW or UPDATED marker on their rows until they are opened or the list is marked
//! as seen, the Settings › Appearance options for them, and View › Mark all as seen.

use super::list_headings::sort_memory_key;
use super::*;
use rusty_jira_domain::{
    Highlight, HighlightSettings, HighlightStyle, IssueId, ListSeen, OpenedIssue, seen_as_of,
};
use std::collections::HashMap;

/// Who opened an issue. One the app shows by itself, such as a list's first issue at start-up,
/// has not been seen by the user, so it stays highlighted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenedBy {
    User,
    App,
}

/// What a screen reader says for an issue's row.
pub(super) fn row_label(issue: &Issue, highlight: Option<Highlight>) -> String {
    let marker = match highlight {
        None => "",
        Some(Highlight::New) => ", new",
        Some(Highlight::Updated) => ", updated",
    };
    format!("{}{marker}: {}", issue.key, issue.summary)
}

/// How an issue's row shows its highlight, if it has one.
#[derive(Default)]
pub(super) struct RowHighlight {
    pub(super) tint: Option<gpui::Rgba>,
    pub(super) marker: Option<AnyElement>,
}

/// The marker on a highlighted row. It sits beside the summary, not in the KEY column, which
/// has no room for it next to a key and can be collapsed.
fn marker(key: &IssueKey, name: &str, text: &'static str, colour: gpui::Rgba) -> AnyElement {
    let selector = format!("row-{name}-{key}");
    div()
        .debug_selector(move || selector)
        .flex_shrink_0()
        .px(px(4.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(colour)
        .text_size(px(9.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colour)
        .child(text)
        .into_any_element()
}

impl WorkspaceView {
    /// Why `issue` is highlighted in the list shown, if it is.
    pub(super) fn highlighted(&self, issue: &Issue, now: DateTime<Utc>) -> Option<Highlight> {
        self.list_seen.highlight(issue, &self.highlights, now)
    }

    /// How the row of an issue with `highlight` shows it, in the style chosen.
    pub(super) fn row_highlight(
        &self,
        key: &IssueKey,
        highlight: Option<Highlight>,
        pal: &Palette,
    ) -> RowHighlight {
        let (tint, name, text, colour) = match highlight {
            None => return RowHighlight::default(),
            Some(Highlight::New) => (pal.bg_new, "new", "NEW", pal.new_text),
            Some(Highlight::Updated) => (pal.bg_updated, "updated", "UPDATED", pal.updated_text),
        };
        let style = self.highlights.style;
        RowHighlight {
            tint: style.has_tint().then_some(tint),
            marker: style.has_marker().then(|| marker(key, name, text, colour)),
        }
    }

    /// Takes in what was seen of `view`, just read and about to be listed. An issue opened, or
    /// a list marked as seen, while it was being read stays so.
    pub(super) fn apply_list_seen(&mut self, seen: ListSeen, view: &ActiveView) {
        let same_list = self
            .listed_request
            .as_ref()
            .is_some_and(|listed| sort_memory_key(&listed.view) == sort_memory_key(view));
        self.list_seen.since = if same_list {
            self.list_seen.since.max(seen.since)
        } else {
            seen.since
        };
        self.list_seen.take_opened(seen.opened);
    }

    /// Looks, in the background, at what others did to the issues listed since the user opened
    /// them. Nothing is asked where no update would be highlighted. A look for an earlier list
    /// is given up: this one covers it. A failure is only logged, as the rows are then simply
    /// not marked, and the next reading of the list looks again.
    pub(super) fn look_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.highlights.updated_issues || self.list_seen.since.is_none() {
            return;
        }
        let (svc, service_session) = (self.service.clone(), self.service_session);
        let (session, issues) = (self.session_generation, self.issues.clone());
        let handle =
            self.run_tokio(async move { svc.find_updates(service_session, &issues).await });
        Self::supersede_read(&mut self.updates_task, handle.abort_handle());
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| match this.task_output(joined) {
                Some(Ok(found)) => this.take_updates(session, found, cx),
                Some(Err(error)) => {
                    tracing::warn!(%error, "updates to the issues listed were not looked for");
                }
                None => {}
            });
        })
        .detach();
    }

    /// Takes in what was `found` of opened issues, unless the site was left since `session`.
    pub(super) fn take_updates(
        &mut self,
        session: Generation,
        found: HashMap<IssueId, OpenedIssue>,
        cx: &mut Context<Self>,
    ) {
        if self.session_generation == session && !found.is_empty() {
            self.list_seen.take_opened(found);
            cx.notify();
        }
    }

    /// Records that the user opened the issue `shown`, so no list highlights it until someone
    /// else changes it.
    pub(super) fn mark_issue_seen(&mut self, shown: &IssueDetailBundle) {
        let (issue, through) = (shown.issue.id.clone(), shown.seen_through());
        self.list_seen
            .take_opened(HashMap::from([(issue.clone(), OpenedIssue::new(through))]));
        let (svc, session) = (self.service.clone(), self.service_session);
        self.run_tokio(async move {
            if let Err(error) = svc.mark_issue_seen(session, issue, through).await {
                tracing::warn!(%error, "an opened issue was not stored as seen");
            }
        });
    }

    /// Marks every issue in the list shown as seen. A typed query, and the screens that are not
    /// lists, have nothing to mark, which a note says.
    pub(super) fn on_mark_all_seen(
        &mut self,
        _: &MarkAllSeen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let listed = self
            .listed_request
            .as_ref()
            .filter(|listed| listed.view == self.active_view);
        let Some(list) = listed.and_then(|listed| sort_memory_key(&listed.view)) else {
            self.toast_banner = Some(
                "Only issue lists highlight issues, and not those of a typed JQL query.".into(),
            );
            cx.notify();
            return;
        };
        // A change found since the list was read can be later than anything listed.
        let opened = &self.list_seen.opened;
        let changes = self
            .issues
            .iter()
            .filter_map(|issue| opened.get(&issue.id)?.changed_at);
        let at = changes.fold(seen_as_of(Utc::now(), &self.issues), DateTime::max);
        self.list_seen.since = Some(at);
        let (svc, session) = (self.service.clone(), self.service_session);
        let handle = self.run_tokio(async move { svc.mark_list_seen(session, &list, at).await });
        self.report_unsaved(
            handle,
            "The list could not be stored as seen, so its issues will be highlighted again.",
            window,
            cx,
        );
        cx.notify();
    }

    /// Shows `message` if the write `handle` is running fails.
    pub(super) fn report_unsaved(
        &mut self,
        handle: tokio::task::JoinHandle<Result<(), JiraError>>,
        message: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "{message}");
                    this.record_error(message.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Applies and stores a change to the highlight settings.
    fn set_highlights(
        &mut self,
        highlights: HighlightSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let look = highlights.updated_issues && !self.highlights.updated_issues;
        self.highlights = highlights;
        if look {
            self.look_for_updates(window, cx);
        }
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| prefs.highlights = highlights)
                .await
        });
        self.report_unsaved(
            handle,
            "The highlight settings could not be saved.",
            window,
            cx,
        );
        cx.notify();
    }

    /// The button above the list that marks it as seen, while anything in it is highlighted.
    /// Built here so its elements are not held in the list pane's frame (#151).
    pub(super) fn render_mark_all_seen(
        &self,
        now: DateTime<Utc>,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.issues
            .iter()
            .any(|issue| self.highlighted(issue, now).is_some())
            .then(|| {
                div()
                    .debug_selector(|| "mark-all-seen".to_owned())
                    .child(filter_chip(
                        "mark-all-seen",
                        "Mark all as seen",
                        false,
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.on_mark_all_seen(&MarkAllSeen, window, cx);
                        }),
                    ))
                    .into_any_element()
            })
    }

    /// The Settings › Appearance options for highlighting, applied and stored when clicked.
    pub(super) fn render_highlight_settings(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = self.highlights;
        let on_or_off = |on| if on { "On" } else { "Off" };
        // Each row's caption, and its chips: what clicking one sets, and whether it is set.
        let rows = [
            (
                "Highlight issues new to a list:",
                vec![(
                    "set-highlight-new",
                    on_or_off(now.new_issues),
                    HighlightSettings {
                        new_issues: !now.new_issues,
                        ..now
                    },
                    now.new_issues,
                )],
            ),
            (
                "Highlight issues others updated since you opened them:",
                vec![(
                    "set-highlight-updated",
                    on_or_off(now.updated_issues),
                    HighlightSettings {
                        updated_issues: !now.updated_issues,
                        ..now
                    },
                    now.updated_issues,
                )],
            ),
            (
                "Show highlights with:",
                [
                    (
                        "set-highlight-both",
                        "Tint and marker",
                        HighlightStyle::TintAndMarker,
                    ),
                    (
                        "set-highlight-marker",
                        "Marker only",
                        HighlightStyle::MarkerOnly,
                    ),
                    ("set-highlight-tint", "Tint only", HighlightStyle::TintOnly),
                ]
                .map(|(id, label, style)| {
                    (
                        id,
                        label,
                        HighlightSettings { style, ..now },
                        now.style == style,
                    )
                })
                .to_vec(),
            ),
            (
                "Clear highlights:",
                [
                    ("set-highlight-clear-opened", "When opened", None),
                    ("set-highlight-clear-7", "Also after 7 days", Some(7)),
                    ("set-highlight-clear-30", "Also after 30 days", Some(30)),
                ]
                .map(|(id, label, clear_after_days)| {
                    let set = HighlightSettings {
                        clear_after_days,
                        ..now
                    };
                    (id, label, set, now.clear_after_days == clear_after_days)
                })
                .to_vec(),
            ),
        ];
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(rows.map(|(caption, chips)| {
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
                    .children(chips.into_iter().map(|(id, label, set, on)| {
                        div()
                            .debug_selector(move || id.to_owned())
                            .child(filter_chip(
                                id,
                                label,
                                on,
                                pal,
                                cx.listener(move |this, _, window, cx| {
                                    this.set_highlights(set, window, cx);
                                }),
                            ))
                    }))
            }))
            .into_any_element()
    }
}
