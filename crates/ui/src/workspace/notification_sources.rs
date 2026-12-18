//! Saved searches and favourite projects as notification sources (#149): the bell at the end of
//! their sidebar rows, the project menu's item, Go › Toggle notifications for this view, and the
//! Sources group in Settings › Notifications. A source turned on is searched by every check; at
//! most [`NotificationSources::MAX_ENABLED`] can be on at once.

use super::*;
use crate::notification_sections::Section;
use gpui_component::checkbox::Checkbox;
use rusty_jira_application::notifications::{SourceQuery, saved_view_filter, source_queries};

/// What the status bar says when Go › Toggle notifications for this view has nothing to act on.
const NOT_A_SOURCE: &str =
    "Notifications can be turned on for a saved search or a favourite project.";

/// What the status bar says when turning on another source would pass the cap.
fn cap_reached_message() -> String {
    format!(
        "At most {} sources can notify you. Turn one off in Settings › Notifications.",
        NotificationSources::MAX_ENABLED
    )
}

/// The part of a source's selectors that names it: `project-KEY` or `view-id`.
fn source_selector(source: &NotificationSource) -> String {
    match source {
        NotificationSource::ForYou => "for-you".to_owned(),
        NotificationSource::Project(key) => format!("project-{key}"),
        NotificationSource::SavedView(id) => format!("view-{id}"),
    }
}

impl WorkspaceView {
    /// Turns `source` on or off and stores the sources. Past the cap nothing changes or is
    /// stored, and the status bar says why.
    pub(super) fn set_notification_source(
        &mut self,
        source: NotificationSource,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if on {
            if self.notification_sources.enable(source).is_err() {
                self.toast_banner = Some(cap_reached_message());
                cx.notify();
                return;
            }
        } else {
            self.notification_sources.disable(&source);
        }
        self.store_notification_sources(window, cx);
    }

    /// Turns the desktop alerts of `source` on or off, and stores the sources.
    pub(super) fn set_source_alerts(
        &mut self,
        source: NotificationSource,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notification_sources.set_alerts(&source, on);
        self.store_notification_sources(window, cx);
    }

    /// Stores the sources as they are now in the site's preferences.
    fn store_notification_sources(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sources = self.notification_sources.clone();
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| prefs.notification_sources = sources)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "notification sources were not saved");
                    this.record_error("The notification sources could not be saved.".into());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// The searches the next check sends for the sources that are on and still exist.
    pub(super) fn notification_source_queries(&self) -> Vec<SourceQuery> {
        source_queries(
            &self.notification_sources,
            &self.projects,
            &self.saved_views,
        )
    }

    /// Turns notifications on or off for the saved search on screen, or for the project on
    /// screen when it is a favourite; anywhere else the status bar says where they can be.
    pub(super) fn on_toggle_view_notifications(
        &mut self,
        _: &ToggleViewNotifications,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = match &self.active_view {
            ActiveView::SavedView { id, .. } => Some(NotificationSource::SavedView(id.clone())),
            ActiveView::Project { key, .. }
            | ActiveView::Releases(key)
            | ActiveView::Hierarchy(key)
                if self.favourite_project(key).is_some() =>
            {
                Some(NotificationSource::Project(key.clone()))
            }
            _ => None,
        };
        let Some(source) = source else {
            self.toast_banner = Some(NOT_A_SOURCE.to_owned());
            cx.notify();
            return;
        };
        let on = !self.notification_sources.is_enabled(&source);
        self.set_notification_source(source, on, window, cx);
    }

    /// Turns the source of `project` off once it is no longer listed under Favourites, so an
    /// unfavourited project stops notifying.
    pub(super) fn drop_unlisted_project_source(
        &mut self,
        project: &ProjectKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = NotificationSource::Project(project.clone());
        if self.favourite_project(project).is_none()
            && self.notification_sources.is_enabled(&source)
        {
            self.set_notification_source(source, false, window, cx);
        }
    }

    /// `key`'s project if it is listed under Favourites, the only projects that can notify.
    fn favourite_project(&self, key: &ProjectKey) -> Option<&Project> {
        self.projects
            .iter()
            .find(|p| &p.key == key && p.is_listed_favourite())
    }

    /// How Settings and the panel name `source`: the project's or saved search's name, or its
    /// key or id when it is no longer available, and so not searched. A saved search whose JQL
    /// cannot be searched, by the rule the checks use, says so too.
    pub(super) fn notification_source_name(&self, source: &NotificationSource) -> String {
        match source {
            NotificationSource::ForYou => "For you".to_owned(),
            NotificationSource::Project(key) => self
                .favourite_project(key)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("{key} (no longer available)")),
            NotificationSource::SavedView(id) => self
                .saved_views
                .iter()
                .find(|v| &v.id == id)
                .map(|v| match saved_view_filter(v) {
                    Some(_) => v.name.clone(),
                    None => format!("{} (cannot be searched)", v.name),
                })
                .unwrap_or_else(|| format!("{id} (no longer available)")),
        }
    }

    /// The title of a section's header in the notifications panel: the source's name, and
    /// how many of its notifications are unread when any are.
    pub(super) fn notification_section_title(&self, section: &Section<'_>) -> String {
        let name = match &section.source {
            NotificationSource::ForYou => "For you".to_owned(),
            NotificationSource::Project(key) => self
                .projects
                .iter()
                .find(|p| &p.key == key)
                .map_or_else(|| key.to_string(), |p| p.name.clone()),
            NotificationSource::SavedView(id) => self
                .saved_views
                .iter()
                .find(|v| &v.id == id)
                .map_or_else(|| "Deleted saved search".to_owned(), |v| v.name.clone()),
        };
        match section.items.iter().filter(|n| n.is_unread()).count() {
            0 => name,
            unread => format!("{name} · {unread} new"),
        }
    }

    /// A section's header in the notifications panel. A click, or `Enter` while it is
    /// selected, collapses the section to its header or expands it again; the chevron shows
    /// which.
    pub(super) fn render_notification_section_header(
        &self,
        section: &Section<'_>,
        selected: bool,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let collapsed = self.collapsed_sections.contains(&section.source);
        let selector = format!("notifications-section-{}", source_selector(&section.source));
        let title = self.notification_section_title(section);
        let label = if collapsed {
            format!("{title}, collapsed")
        } else {
            format!("{title}, expanded")
        };
        let source = section.source.clone();
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .pt(px(8.0))
            .pb(px(4.0))
            .rounded(px(7.0))
            .cursor_pointer()
            .when(selected, |d| d.bg(pal.bg_selected))
            .role(gpui::Role::Button)
            .aria_label(label)
            .child(stroke_icon(
                if collapsed {
                    StrokeIcon::ChevronRight
                } else {
                    StrokeIcon::ChevronDown
                },
                11.0,
                pal.text_muted,
            ))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_secondary)
                    .child(title),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_notification_section(source.clone(), cx);
            }))
            .into_any_element()
    }

    /// The caption of Settings › Notifications' Sources group, counting the sources on.
    pub(super) fn notification_sources_caption(&self) -> String {
        format!(
            "SOURCES · {} OF {}",
            self.notification_sources.enabled.len(),
            NotificationSources::MAX_ENABLED
        )
    }

    /// What the panel's status line says about the sources a check skipped because Jira
    /// refused their search; `None` when it skipped none.
    pub(super) fn skipped_sources_message(&self, skipped: &[NotificationSource]) -> Option<String> {
        let parts: Vec<String> = skipped
            .iter()
            .filter_map(|source| match source {
                NotificationSource::ForYou => None,
                NotificationSource::Project(key) => {
                    Some(format!("Jira could not search the project {key}."))
                }
                NotificationSource::SavedView(id) => {
                    let name = self
                        .saved_views
                        .iter()
                        .find(|v| &v.id == id)
                        .map_or(id.as_str(), |v| v.name.as_str());
                    Some(format!(
                        "Jira could not search the saved search “{name}”; check its JQL."
                    ))
                }
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// The bell at the end of a favourite project's or saved search's sidebar row: lit when
    /// `source` notifies, struck through when not. Clicking it turns the source on or off
    /// without opening the row.
    pub(super) fn render_source_bell(
        &self,
        source: NotificationSource,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.notification_sources.is_enabled(&source);
        let selector = format!("bell-{}", source_selector(&source));
        let hint = if on {
            "Stop notifying me about changes here"
        } else {
            "Notify me about changes here"
        };
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .flex_none()
            .p(px(2.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .role(gpui::Role::Button)
            .aria_label(hint)
            .tooltip(move |window, cx| Tooltip::new(hint).build(window, cx))
            .child(if on {
                stroke_icon(StrokeIcon::Bell, 13.0, pal.accent)
            } else {
                stroke_icon(StrokeIcon::BellOff, 13.0, pal.text_muted)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                // The row under the bell opens its issues on click; the bell must not.
                cx.stop_propagation();
                this.set_notification_source(source.clone(), !on, window, cx);
            }))
            .into_any_element()
    }

    /// Settings › Notifications' Sources group: each source on, with its desktop alerts and a
    /// way to turn it off, or a line saying how to turn one on.
    pub(super) fn render_notification_sources(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut group = div()
            .flex()
            .flex_col()
            .gap_1()
            .pt_2()
            .child(caption_label(&self.notification_sources_caption(), pal));
        if self.notification_sources.enabled.is_empty() {
            group = group.child(
                div()
                    .debug_selector(|| "notification-sources-none".to_owned())
                    .px(px(10.0))
                    .text_size(px(12.0))
                    .text_color(pal.text_muted)
                    .child(
                        "Turn on the bell on a saved search or favourite project to be \
                         notified of its changes.",
                    ),
            );
        }
        for enabled in &self.notification_sources.enabled {
            group = group.child(self.render_notification_source_row(enabled, pal, cx));
        }
        group.into_any_element()
    }

    /// One source in Settings › Notifications: its name, its `Desktop alerts` checkbox and
    /// its `Turn off` button.
    fn render_notification_source_row(
        &self,
        enabled: &EnabledSource,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = source_selector(&enabled.source);
        let row_id = format!("source-row-{name}");
        let alerts_id = format!("source-alerts-{name}");
        let off_id = format!("source-off-{name}");
        let (alerts_source, off_source) = (enabled.source.clone(), enabled.source.clone());
        div()
            .debug_selector(move || row_id.clone())
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(pal.text_primary)
                    .child(self.notification_source_name(&enabled.source)),
            )
            .child(
                div()
                    .debug_selector({
                        let alerts_id = alerts_id.clone();
                        move || alerts_id.clone()
                    })
                    .child(
                        Checkbox::new(SharedString::from(alerts_id))
                            .label("Desktop alerts")
                            .checked(enabled.desktop_alerts)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                this.set_source_alerts(alerts_source.clone(), *checked, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .debug_selector({
                        let off_id = off_id.clone();
                        move || off_id.clone()
                    })
                    .child(
                        Button::new(SharedString::from(off_id))
                            .label("Turn off")
                            .small()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_notification_source(off_source.clone(), false, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}
