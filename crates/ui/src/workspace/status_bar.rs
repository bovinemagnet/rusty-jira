//! The status bar's activity and connection lights (#46), and the Settings › Appearance option
//! for them. What each shows is decided in [`crate::status_lights`].

use super::*;
use crate::status_lights::{ActivityLight, ConnectionLight, activity_details, problem_label};
use rusty_jira_domain::JiraStatus;

/// How long the activity light stays lit, and then dim, while it blinks. It also stays on this
/// long at least, or a quick request would not be seen.
pub(super) const BLINK: Duration = Duration::from_millis(400);

/// What the lights are drawn from.
pub(super) struct StatusLights {
    /// What the active site's requests are doing. The demo sends none.
    pub(super) jira: JiraStatus,
    /// Whether the activity light blinks, rather than staying lit, while requests are sent.
    pub(super) animate: bool,
    /// Reads [`Self::jira`] as it changes, until the site is left.
    follow: Option<gpui::Task<()>>,
    /// Keeps the activity light's rhythm. It runs only while requests are being sent.
    blink: Option<gpui::Task<()>>,
    /// Whether a blink is in its dim half.
    dim: bool,
}

impl Default for StatusLights {
    fn default() -> Self {
        Self {
            jira: JiraStatus::default(),
            animate: true,
            follow: None,
            blink: None,
            dim: false,
        }
    }
}

impl StatusLights {
    /// Forgets the site left and its requests.
    pub(super) fn leave_site(&mut self) {
        *self = Self {
            animate: self.animate,
            ..Self::default()
        };
    }

    /// The activity light. While a blink is under way it shows requests that are already over.
    fn activity(&self, now: DateTime<Utc>) -> ActivityLight {
        match ActivityLight::of(&self.jira, now) {
            ActivityLight::Idle if self.blink.is_some() => ActivityLight::Fetching,
            light => light,
        }
    }

    #[cfg(test)]
    pub(super) fn blinking(&self) -> bool {
        self.blink.is_some()
    }
}

/// A light and the text beside it.
fn light(
    name: &'static str,
    colour: gpui::Rgba,
    label: impl Into<SharedString>,
    text: gpui::Rgba,
) -> gpui::Div {
    let label = label.into();
    let selector = format!("{name}-label-{label}");
    div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .text_color(text)
        .child(
            div()
                .debug_selector(move || name.to_owned())
                .w(px(7.0))
                .h(px(7.0))
                .rounded(px(4.0))
                .bg(colour),
        )
        .child(div().debug_selector(move || selector).child(label))
}

impl WorkspaceView {
    /// Shows what the active site's requests are doing from now until the site is left.
    pub(super) fn follow_jira_status(&mut self, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.jira_status().await });
        self.lights.follow = Some(cx.spawn(async move |this, cx| {
            let Ok(Some(mut changes)) = handle.await else {
                return;
            };
            loop {
                let status = changes.borrow_and_update().clone();
                let shown = this.update(cx, |this, cx| this.take_jira_status(status, cx));
                if shown.is_err() || changes.changed().await.is_err() {
                    return;
                }
            }
        }));
    }

    /// Takes in the latest `status`. The screen is drawn again only if a light changes, as
    /// every request changes the status several times.
    pub(super) fn take_jira_status(&mut self, status: JiraStatus, cx: &mut Context<Self>) {
        let now = Utc::now();
        let before = (self.lights.activity(now), self.connection_light());
        // A quick request can be over by the time its status is read.
        let answered = status.last_request != self.lights.jira.last_request;
        let active = status.busy() || (answered && status.last_request.is_some());
        self.lights.jira = status;
        if active && self.lights.blink.is_none() {
            self.start_blinking(cx);
        }
        if before != (self.lights.activity(now), self.connection_light()) {
            cx.notify();
        }
    }

    /// Lights the activity light, and keeps its rhythm until no request is being sent.
    fn start_blinking(&mut self, cx: &mut Context<Self>) {
        self.lights.dim = false;
        self.lights.blink = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let Ok(true) = this.update(cx, |this, cx| {
                    let busy = this.lights.jira.busy();
                    if !busy {
                        this.lights.blink = None;
                    }
                    let dim = busy && this.lights.animate && !this.lights.dim;
                    if !busy || dim != this.lights.dim {
                        this.lights.dim = dim;
                        cx.notify();
                    }
                    busy
                }) else {
                    return;
                };
            }
        }));
    }

    fn connection_light(&self) -> ConnectionLight {
        let shown = self.connection.as_ref();
        let shown = shown.filter(|_| self.connecting_to.is_none());
        ConnectionLight::of(shown.map(|c| c.offline), self.lights.jira.problem)
    }

    /// What the status bar says of the connection: the saved site being opened (#23), that the
    /// workspace is loading until the start-up load delivers, else whether the active site is
    /// offline, the demo or connected, or what is wrong with its connection.
    pub(super) fn connection_label(&self) -> String {
        if let Some(site) = &self.connecting_to {
            return format!("Connecting to {site}…");
        }
        match self.connection_light() {
            ConnectionLight::Off => "Loading…".into(),
            ConnectionLight::Offline => "Offline".into(),
            ConnectionLight::Problem(problem) => problem_label(problem).into(),
            ConnectionLight::Connected if self.shows_demo() => "Connected (Demo)".into(),
            ConnectionLight::Connected => "Connected".into(),
        }
    }

    fn shows_demo(&self) -> bool {
        self.connection.as_ref().is_some_and(|c| c.is_demo)
    }

    /// The lines shown on hovering over the activity light.
    pub(super) fn activity_details(&self, now: DateTime<Utc>) -> Vec<String> {
        if self.shows_demo() {
            return vec!["The demo sends no requests to Jira".to_owned()];
        }
        activity_details(&self.lights.jira, now, |at| {
            at.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
    }

    /// The two lights. Built here so their elements are not held in the status bar's frame
    /// (#151).
    pub(super) fn render_status_lights(
        &self,
        now: DateTime<Utc>,
        pal: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let off = pal.border_control;
        let activity = self.lights.activity(now);
        let (colour, text) = match activity {
            ActivityLight::Idle => (off, pal.text_muted),
            ActivityLight::Fetching => (pal.success, pal.text_muted),
            ActivityLight::NearLimit => (pal.warning, pal.warning_text),
            ActivityLight::RateLimited => (pal.danger, pal.danger),
        };
        let dim = self.lights.dim && activity != ActivityLight::RateLimited;
        let activity_light = light(
            "activity-light",
            if dim { off } else { colour },
            activity.label(),
            text,
        );
        let (colour, text) = match self.connection_light() {
            ConnectionLight::Off => (off, pal.text_muted),
            ConnectionLight::Connected => (pal.success, pal.success_text),
            ConnectionLight::Offline => (pal.warning, pal.warning_text),
            ConnectionLight::Problem(_) => (pal.danger, pal.danger),
        };
        let view = cx.weak_entity();
        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_4()
            .child(
                activity_light
                    .id("activity-light")
                    // Wide enough for its usual texts, so what follows does not move about.
                    .min_w(px(64.0))
                    .role(gpui::Role::Status)
                    .aria_label(format!("Jira activity: {}", activity.label()))
                    .tooltip(move |window, cx| {
                        let view = view.clone();
                        // Read each time it is drawn, so it changes with the lights.
                        Tooltip::element(move |_, cx| {
                            let lines =
                                view.read_with(cx, |this, _| this.activity_details(Utc::now()));
                            div()
                                .debug_selector(|| "activity-details".to_owned())
                                .flex()
                                .flex_col()
                                .children(lines.unwrap_or_default())
                        })
                        .build(window, cx)
                    }),
            )
            .child(light(
                "connection-light",
                colour,
                self.connection_label(),
                text,
            ))
            .into_any_element()
    }

    /// The Settings › Appearance option for the activity light, applied and stored when clicked.
    pub(super) fn render_activity_light_setting(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.lights.animate;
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
                    .child("Animate activity light:"),
            )
            .child(
                div()
                    .debug_selector(|| "set-activity-animation".to_owned())
                    .child(filter_chip(
                        "set-activity-animation",
                        if on { "On" } else { "Off" },
                        on,
                        pal,
                        cx.listener(move |this, _, window, cx| {
                            this.set_animate_activity_light(!on, window, cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    fn set_animate_activity_light(
        &mut self,
        animate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lights.animate = animate;
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| prefs.animate_activity_light = animate)
                .await
        });
        self.report_unsaved(
            handle,
            "The activity light setting could not be saved.",
            window,
            cx,
        );
        cx.notify();
    }
}
