//! The notice a second copy of Rusty Jira shows when another running copy holds its data
//! directory (ADR-010). The second copy never opens the cache, reads the keyring or contacts
//! Jira; this window is all it shows, and the process ends when the window closes.

use gpui::{
    App, Context, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, SharedString, Styled, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};

/// The notice's heading.
pub const NOTICE_TITLE: &str = "Rusty Jira is already running";

/// The notice's explanation: which data directory the other copy holds and how to find its
/// window.
pub fn notice_body(data_dir: &str) -> String {
    format!(
        "Another Rusty Jira window is already open with the data directory {data_dir}. \
         Switch to it from the Dock, taskbar or window list. \
         Only one copy can use a data directory at a time, so this one will close."
    )
}

/// The window a second copy opens to say that Rusty Jira is already running. Escape, Enter
/// or the Close button closes it.
pub struct AlreadyRunningNotice {
    body: SharedString,
    focus_handle: FocusHandle,
}

impl AlreadyRunningNotice {
    /// A notice naming `data_dir`, focused so the keyboard can close it at once.
    pub fn new(data_dir: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        Self {
            body: notice_body(data_dir).into(),
            focus_handle,
        }
    }
}

impl Focusable for AlreadyRunningNotice {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AlreadyRunningNotice {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = crate::appearance::palette(cx);
        div()
            .id("already-running-notice")
            .key_context("AlreadyRunningNotice")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, _| {
                if matches!(event.keystroke.key.as_str(), "escape" | "enter") {
                    window.remove_window();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .bg(pal.bg_window)
            .text_color(pal.text_primary)
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_strong)
                    .child(NOTICE_TITLE),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(pal.text_secondary)
                    .child(self.body.clone()),
            )
            .child(
                div().flex().flex_row().justify_end().child(
                    Button::new("close-notice")
                        .primary()
                        .label("Close")
                        .on_click(|_, window, _| window.remove_window()),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, TestAppContext, size};

    #[test]
    fn the_notice_names_the_data_directory_and_how_to_find_the_other_window() {
        let body = notice_body("/home/user/.local/share/rusty-jira");
        assert!(
            body.contains("/home/user/.local/share/rusty-jira"),
            "{body}"
        );
        for place in ["Dock", "taskbar", "window list"] {
            assert!(body.contains(place), "{body} should mention {place}");
        }
    }

    /// Opens the notice as `desktop` does, in a test window.
    fn open_notice(cx: &mut TestAppContext) -> gpui::AnyWindowHandle {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::appearance::install_themes(cx);
        });
        let window = cx.open_window(size(px(480.0), px(200.0)), |window, cx| {
            let notice = cx.new(|cx| AlreadyRunningNotice::new("/data/rusty-jira", window, cx));
            gpui_component::Root::new(notice, window, cx)
        });
        cx.run_until_parked();
        window.into()
    }

    /// The notice takes the keyboard when it opens, so Escape closes it with no click first.
    #[gpui::test]
    fn escape_closes_the_notice(cx: &mut TestAppContext) {
        let window = open_notice(cx);
        assert_eq!(cx.windows().len(), 1);
        cx.simulate_keystrokes(window, "escape");
        cx.run_until_parked();
        assert!(cx.windows().is_empty(), "the notice window closed");
    }

    #[gpui::test]
    fn enter_closes_the_notice(cx: &mut TestAppContext) {
        let window = open_notice(cx);
        cx.simulate_keystrokes(window, "enter");
        cx.run_until_parked();
        assert!(cx.windows().is_empty(), "the notice window closed");
    }
}
