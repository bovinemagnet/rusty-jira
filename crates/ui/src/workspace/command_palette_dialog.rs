//! The command palette (#107): `Ctrl/Cmd+Shift+P`, or View › Command palette…, lists every
//! command the menus offer, narrowed by what is typed. `Up`/`Down` choose one and `Enter` runs
//! it from where focus was when the palette opened, as the menus do. What it offers and how it
//! matches are in [`crate::command_palette`].

use super::*;
use crate::command_palette::{Command, commands, matching};
use gpui::ScrollHandle;

/// The command palette, while open.
pub(super) struct PaletteState {
    pub(super) input: Entity<InputState>,
    commands: Vec<Command>,
    /// The positions in `commands` of those matching what is typed, best first.
    pub(super) found: Vec<usize>,
    /// The highlighted entry of `found`.
    pub(super) selected: usize,
    /// Where focus was when the palette opened; a command runs from there, and closing the
    /// palette returns it there.
    pub(super) return_focus: FocusHandle,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl WorkspaceView {
    pub(super) fn on_open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Focus inside another dialog or a context menu goes with it, so a command runs from
        // where focus goes when they close.
        let in_menu =
            self.row_menu.is_some() || self.hierarchy_menu.is_some() || self.project_menu.is_some();
        let return_focus = match window.focused(cx) {
            Some(focused) if self.overlay == ActiveOverlay::None && !in_menu => focused,
            _ => self.home_focus().clone(),
        };
        self.row_menu = None;
        self.hierarchy_menu = None;
        self.project_menu = None;
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type a command…"));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    if let Some(palette) = this.palette.as_mut() {
                        palette.found = matching(&palette.commands, &query);
                        palette.selected = 0;
                        palette.scroll.scroll_to_item(0);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.run_palette_command(None, window, cx),
                _ => {}
            },
        );
        window.focus(&input.focus_handle(cx), cx);
        let commands = commands();
        self.palette = Some(PaletteState {
            input,
            found: (0..commands.len()).collect(),
            commands,
            selected: 0,
            return_focus,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        });
        self.overlay = ActiveOverlay::CommandPalette;
        cx.notify();
    }

    /// Moves the highlight down the commands found, or up when `forward` is false.
    pub(super) fn step_palette(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        if palette.found.is_empty() {
            return;
        }
        palette.selected = if forward {
            (palette.selected + 1).min(palette.found.len() - 1)
        } else {
            palette.selected.saturating_sub(1)
        };
        palette.scroll.scroll_to_item(palette.selected);
        cx.notify();
    }

    /// Closes the palette and runs the command at `entry` of those found, or the highlighted
    /// one, from where focus was when it opened. With nothing found, the palette stays open.
    fn run_palette_command(
        &mut self,
        entry: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `enter` can arrive twice: the first closes the palette, so the second finds none.
        let Some(palette) = self.palette.as_ref() else {
            return;
        };
        let Some(&at) = palette.found.get(entry.unwrap_or(palette.selected)) else {
            return;
        };
        let action = palette.commands[at].action.boxed_clone();
        let return_focus = palette.return_focus.clone();
        self.palette = None;
        self.overlay = ActiveOverlay::None;
        window.focus(&return_focus, cx);
        window.dispatch_action(action, cx);
        cx.notify();
    }

    pub(super) fn render_command_palette(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let Some(palette) = &self.palette else {
            return div().into_any_element();
        };
        let mut list = div()
            .id("palette-list")
            .track_scroll(&palette.scroll)
            .max_h(px(380.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.0));
        if palette.found.is_empty() {
            list = list.child(
                div()
                    .debug_selector(|| "palette-none".to_owned())
                    .px_2()
                    .py_2()
                    .text_size(px(12.5))
                    .text_color(pal.text_muted)
                    .child("No command matches."),
            );
        }
        for (entry, &at) in palette.found.iter().enumerate() {
            let command = &palette.commands[at];
            let selector = format!("palette-cmd-{entry}");
            let mut keys = div().flex().flex_row().gap(px(3.0));
            for key in command.keys.iter().flat_map(|k| k.split('+')) {
                keys = keys.child(kbd_cap(key, pal, &mono));
            }
            list = list.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .h(px(34.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .when(entry == palette.selected, |el| el.bg(pal.bg_selected))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_palette_command(Some(entry), window, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(pal.text_primary)
                            .child(command.label),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .child(command.menu),
                    )
                    .child(keys),
            );
        }

        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(pal.overlay_backdrop)
            .flex()
            .items_start()
            .justify_center()
            .pt(px(60.0))
            .child(
                div()
                    .id("palette-dialog")
                    .debug_selector(|| "palette-dialog".to_owned())
                    .w(px(560.0))
                    .p_3()
                    .rounded(px(12.0))
                    .bg(pal.bg_input)
                    .border_1()
                    .border_color(pal.border_control)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&palette.input)))
                            .child(kbd_cap("Esc", pal, &mono)),
                    )
                    .child(list),
            )
            .into_any_element()
    }
}
