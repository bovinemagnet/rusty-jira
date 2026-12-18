//! The application menu, as in Zed and AdocFoundry: a menu button at the left of the title bar
//! opens the first menu and shows every menu's name in its place; pointing at a name opens that
//! menu, and closing the menu folds the names back into the button.
//!
//! Every item dispatches one of the workspace's actions, from the element that had focus when the
//! menu opened, so a menu shows each item's key binding and runs it exactly as the key would.
//! The same table builds macOS's native menu bar.

use crate::actions::*;
use crate::icons::{StrokeIcon, stroke_icon};
use gpui::prelude::FluentBuilder;
use gpui::{
    Action, App, Context, DismissEvent, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Render, Role, StatefulInteractiveElement,
    Styled, Subscription, Window, anchored, deferred, div, px,
};
use gpui_component::menu::PopupMenu;

/// An entry in a menu's definition.
#[derive(Clone, Copy)]
pub(crate) enum Entry {
    /// A label and the action it dispatches.
    Item(&'static str, fn() -> Box<dyn Action>),
    Separator,
}

use Entry::{Item, Separator};

/// Where a menu's popup may start: below the 48 px title bar.
const MENU_TOP: Pixels = px(48.0);
/// The room a menu leaves below it.
const MENU_MARGIN: Pixels = px(8.0);

/// The tallest a menu's popup may be in a window `viewport_height` tall: at most the height
/// below the title bar, scrolling past it, since a taller menu would be moved up to fit the
/// window, over the menu names, and hide them. Never negative, in a window shorter than that.
fn menu_max_height(viewport_height: Pixels) -> Pixels {
    (viewport_height - MENU_TOP - MENU_MARGIN).max(px(0.0))
}

/// Quit as each platform names it: macOS names the app, Windows says Exit.
pub(crate) const fn quit_title() -> &'static str {
    if cfg!(target_os = "macos") {
        "Quit Rusty Jira"
    } else if cfg!(target_os = "windows") {
        "Exit"
    } else {
        "Quit"
    }
}

/// The menus, in title bar order.
const MENUS: &[(&str, &[Entry])] = &[
    (
        "File",
        &[
            Item("New issue…", || Box::new(NewIssue)),
            Separator,
            Item("Connect to Jira…", || Box::new(ConnectToJira)),
            Item("Verify connection", || Box::new(VerifyConnection)),
            Item("Use Demo Workspace", || Box::new(UseDemoWorkspace)),
            Item("Sign out…", || Box::new(SignOut)),
            Separator,
            Item("Settings…", || Box::new(OpenSettings)),
            Separator,
            Item(quit_title(), || Box::new(Quit)),
        ],
    ),
    (
        "Edit",
        &[
            Item("Save edit", || Box::new(SaveActiveEdit)),
            Item("Submit comment", || Box::new(SubmitComment)),
            Separator,
            Item("Copy issue link", || Box::new(CopyIssueLink)),
            Separator,
            Item("Add or remove favourite", || Box::new(ToggleFavouriteIssue)),
            Item("Remove favourites Jira no longer has", || {
                Box::new(RemoveUnavailableFavourites)
            }),
        ],
    ),
    (
        "View",
        &[
            Item("Command palette…", || Box::new(OpenCommandPalette)),
            Separator,
            Item("Toggle sidebar", || Box::new(ToggleSidebar)),
            Item("Widen sidebar", || Box::new(WidenSidebar)),
            Item("Narrow sidebar", || Box::new(NarrowSidebar)),
            Item("Widen side pane", || Box::new(WidenSidePane)),
            Item("Narrow side pane", || Box::new(NarrowSidePane)),
            Item("Widen key column", || Box::new(WidenKeyColumn)),
            Item("Narrow key column", || Box::new(NarrowKeyColumn)),
            Item("Widen status column", || Box::new(WidenStatusColumn)),
            Item("Narrow status column", || Box::new(NarrowStatusColumn)),
            Item("Widen updated column", || Box::new(WidenUpdatedColumn)),
            Item("Narrow updated column", || Box::new(NarrowUpdatedColumn)),
            Item("Reset layout", || Box::new(ResetLayout)),
            Separator,
            Item("Close all tabs", || Box::new(CloseAllTabs)),
            Separator,
            Item("Light theme", || Box::new(UseLightTheme)),
            Item("Dark theme", || Box::new(UseDarkTheme)),
            Item("Follow system appearance", || Box::new(FollowSystemTheme)),
            Separator,
            Item("Refresh", || Box::new(RefreshWorkspace)),
            Item("Full resync", || Box::new(FullResync)),
            Separator,
            Item("Sort by key", || Box::new(SortByKey)),
            Item("Sort by type", || Box::new(SortByType)),
            Item("Sort by summary", || Box::new(SortBySummary)),
            Item("Sort by status", || Box::new(SortByStatus)),
            Item("Sort by priority", || Box::new(SortByPriority)),
            Item("Sort by assignee", || Box::new(SortByAssignee)),
            Item("Sort by updated", || Box::new(SortByUpdated)),
            Item("Sort by own order", || Box::new(SortInOwnOrder)),
            Separator,
            Item("Assigned to me", || Box::new(ToggleAssignedToMe)),
            Item("Unassigned issues", || Box::new(ToggleUnassignedIssues)),
            Item("Mark all as seen", || Box::new(MarkAllSeen)),
            Separator,
            Item("Zoom timeline in", || Box::new(ZoomTimelineIn)),
            Item("Zoom timeline out", || Box::new(ZoomTimelineOut)),
            Item("Fit timeline", || Box::new(FitTimeline)),
            Item("Zoom to release", || Box::new(ZoomToRelease)),
            Item("Show today on timeline", || Box::new(ShowTodayOnTimeline)),
            Item("Focus timeline", || Box::new(ToggleTimelineFocus)),
        ],
    ),
    (
        "Go",
        &[
            Item("Quick lookup", || Box::new(OpenQuickLookup)),
            Item("Content search", || Box::new(OpenContentSearch)),
            Item("Local filter", || Box::new(FocusLocalFilter)),
            Item("Projects", || Box::new(FocusProjects)),
            Item("Tabs", || Box::new(FocusTabs)),
            Item("Notifications", || Box::new(OpenNotifications)),
            Item("Mark all notifications read", || {
                Box::new(MarkAllNotificationsRead)
            }),
            Item("Toggle notifications for this view", || {
                Box::new(ToggleViewNotifications)
            }),
            Separator,
            Item("Open selected issue", || Box::new(OpenSelectedIssue)),
            Item("Open in Hierarchy", || Box::new(OpenInHierarchy)),
            Item("Open in Jira", || Box::new(OpenInJira)),
            Separator,
            Item("New tab", || Box::new(NewTab)),
            Item("Close tab", || Box::new(CloseActiveTab)),
        ],
    ),
    (
        "Help",
        &[
            Item("Connecting to Jira", || Box::new(OpenHelp)),
            Item("Keyboard shortcuts", || Box::new(ShowKeyboardShortcuts)),
            Separator,
            Item("About Rusty Jira", || Box::new(OpenAbout)),
        ],
    ),
];

/// Actions no menu offers, with why: the arrow keys and Esc act on whatever has focus, the
/// row menu belongs to a row, Tab and Shift+Tab move between the Hierarchy tree and its graph
/// pane, and the New issue form's keys belong to the form.
#[cfg(test)]
const NOT_IN_MENUS: &[&str] = &[
    "rusty_jira::SelectNextIssue",
    "rusty_jira::SelectPrevIssue",
    "rusty_jira::TreeCollapseNode",
    "rusty_jira::TreeExpandNode",
    "rusty_jira::FocusHierarchyLinks",
    "rusty_jira::FocusHierarchyTree",
    "rusty_jira::GraphCursorLeft",
    "rusty_jira::GraphCursorRight",
    "rusty_jira::DismissOverlay",
    "rusty_jira::OpenRowMenu",
    "rusty_jira::PanTimelineEarlier",
    "rusty_jira::PanTimelineLater",
    "rusty_jira::SelectNextNotification",
    "rusty_jira::SelectPrevNotification",
    "rusty_jira::OpenSelectedNotification",
    "rusty_jira::ToggleNotificationRead",
    "rusty_jira::SubmitNewIssue",
    "rusty_jira::NextNewIssueType",
    "rusty_jira::PrevNewIssueType",
    "rusty_jira::NextNewIssuePriority",
    "rusty_jira::PrevNewIssuePriority",
    "rusty_jira::NextLinkRelation",
    "rusty_jira::PrevLinkRelation",
    "rusty_jira::SubmitLink",
    "rusty_jira::NextNewIssueField",
    "rusty_jira::PrevNewIssueField",
    "rusty_jira::NextNewIssueChoice",
    "rusty_jira::PrevNewIssueChoice",
];

/// An item of a menu as shown.
pub(crate) enum MenuItem {
    Action {
        label: &'static str,
        action: Box<dyn Action>,
    },
    Separator,
}

/// A menu as shown: its name and items.
pub(crate) struct Menu {
    pub name: &'static str,
    pub items: Vec<MenuItem>,
}

/// Whether `action` is Quit, which macOS offers in its own app menu instead of File.
fn is_quit(action: &dyn Action) -> bool {
    action.partial_eq(&Quit)
}

/// The menus as this platform shows them: Quit is left to the app menu on macOS, and no
/// separator sits at either end of a menu or next to another.
pub(crate) fn menus() -> Vec<Menu> {
    MENUS
        .iter()
        .map(|(name, entries)| {
            let mut items: Vec<MenuItem> = Vec::new();
            for entry in *entries {
                match *entry {
                    Separator => {
                        if matches!(items.last(), Some(MenuItem::Action { .. })) {
                            items.push(MenuItem::Separator);
                        }
                    }
                    Item(label, action) => {
                        let action = action();
                        if cfg!(target_os = "macos") && is_quit(action.as_ref()) {
                            continue;
                        }
                        items.push(MenuItem::Action { label, action });
                    }
                }
            }
            if matches!(items.last(), Some(MenuItem::Separator)) {
                items.pop();
            }
            Menu { name, items }
        })
        .collect()
}

/// The [`menus`] as native menus, for macOS's menu bar.
fn native_menus() -> Vec<gpui::Menu> {
    menus()
        .into_iter()
        .map(|menu| {
            gpui::Menu::new(menu.name).items(menu.items.into_iter().map(|item| match item {
                MenuItem::Action { label, action } => gpui::MenuItem::Action {
                    name: label.into(),
                    action,
                    os_action: None,
                    checked: false,
                    disabled: false,
                },
                MenuItem::Separator => gpui::MenuItem::separator(),
            }))
        })
        .collect()
}

/// Sets macOS's menu bar, which shows the keys bound when it is set, so call it after
/// [`register_keybindings`]: the app menu, then the title bar's menus. Other platforms have no
/// menu bar, and this does nothing there.
pub fn set_app_menus(cx: &mut App) {
    if cfg!(target_os = "macos") {
        let mut bar = vec![app_menu()];
        bar.extend(native_menus());
        cx.set_menus(bar);
    }
}

/// macOS's app menu: About, Settings, Services and Quit, as macOS apps order them.
fn app_menu() -> gpui::Menu {
    use gpui::{MenuItem, SystemMenuType};
    gpui::Menu::new("Rusty Jira").items([
        MenuItem::action("About Rusty Jira", OpenAbout),
        MenuItem::separator(),
        MenuItem::action("Settings…", OpenSettings),
        MenuItem::separator(),
        MenuItem::os_submenu("Services", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action(quit_title(), Quit),
    ])
}

/// The menu button, and the menus it opens into.
pub struct AppMenu {
    /// Where actions go when nothing had focus.
    fallback: FocusHandle,
    /// The open menu, by index, and its popup.
    open: Option<(usize, Entity<PopupMenu>)>,
    /// What had focus when the menus opened: actions are dispatched from it.
    action_context: Option<FocusHandle>,
    /// Fold the menus when the open popup is dismissed or loses focus.
    _subscriptions: Vec<Subscription>,
}

impl AppMenu {
    pub fn new(fallback: FocusHandle) -> Self {
        Self {
            fallback,
            open: None,
            action_context: None,
            _subscriptions: Vec::new(),
        }
    }

    /// Whether the menus are unfolded, and which is open.
    pub(crate) fn open_menu(&self) -> Option<usize> {
        self.open.as_ref().map(|(index, _)| *index)
    }

    /// Opens menu `index`, closing any other. The first menu to open notes where focus was.
    fn open(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = menus().into_iter().nth(index) else {
            return;
        };
        if self.open.is_none() {
            self.action_context = Some(window.focused(cx).unwrap_or(self.fallback.clone()));
        }
        let context = self.action_context.clone().unwrap_or(self.fallback.clone());
        let height = menu_max_height(window.viewport_size().height);
        let popup = PopupMenu::build(window, cx, move |popup, _, _| {
            let popup = popup.scrollable(true).max_h(height).action_context(context);
            menu.items
                .into_iter()
                .fold(popup, |popup, item| match item {
                    MenuItem::Action { label, action } => popup.menu(label, action),
                    MenuItem::Separator => popup.separator(),
                })
        });
        // Choosing an item or dismissing the popup puts focus where it belongs (the item's
        // command may move it), so folding leaves focus alone. A shortcut that moves focus
        // elsewhere while the menu is open folds it too.
        let dismissed = cx.subscribe_in(&popup, window, |this, _, _: &DismissEvent, _, cx| {
            this.fold(cx);
        });
        let blurred = cx.on_focus_out(&popup.focus_handle(cx), window, |this, _, _, cx| {
            this.fold(cx);
        });
        window.focus(&popup.focus_handle(cx), cx);
        self.open = Some((index, popup));
        self._subscriptions = vec![dismissed, blurred];
        cx.notify();
    }

    /// Folds the menus when something else, such as an overlay, takes their place, handing focus
    /// to the workspace.
    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_some() {
            self.fold(cx);
            window.focus(&self.fallback, cx);
        }
    }

    /// Closes the open menu from its own name, handing focus back to where it was.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let context = self.action_context.take();
        self.fold(cx);
        if let Some(context) = context {
            window.focus(&context, cx);
        }
    }

    /// Folds the names back into the button, leaving focus where choosing an item or dismissing
    /// the popup put it.
    fn fold(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        self.action_context = None;
        self._subscriptions.clear();
        cx.notify();
    }
}

impl Render for AppMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = crate::appearance::palette(cx);
        let hover_bg = pal.bg_hover;
        let Some((open, popup)) = self.open.clone() else {
            return div().flex().flex_row().items_center().child(
                div()
                    .id("app-menu")
                    .debug_selector(|| "app-menu".to_owned())
                    .role(Role::Button)
                    .aria_label("Menu")
                    .w(px(30.0))
                    .h(px(30.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |style| style.bg(hover_bg))
                    .child(stroke_icon(StrokeIcon::Menu, 16.0, pal.text_secondary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.open(0, window, cx);
                        }),
                    ),
            );
        };
        let names = menus().into_iter().map(|menu| menu.name).enumerate();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .children(names.map(|(index, name)| {
                let selected = index == open;
                div()
                    .id(index)
                    .relative()
                    .debug_selector(move || format!("app-menu-{name}"))
                    .role(Role::MenuItem)
                    .aria_label(name)
                    .child(
                        div()
                            .h(px(28.0))
                            .px(px(8.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(13.0))
                            .when(selected, |el| {
                                el.bg(pal.bg_selected).text_color(pal.text_strong)
                            })
                            .when(!selected, |el| {
                                el.text_color(pal.text_secondary)
                                    .hover(move |style| style.bg(hover_bg))
                            })
                            .child(name)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    if index == open {
                                        this.close(window, cx);
                                    } else {
                                        this.open(index, window, cx);
                                    }
                                }),
                            ),
                    )
                    .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                        let switching = this.open.as_ref().is_some_and(|(open, _)| *open != index);
                        if *hovered && switching {
                            this.open(index, window, cx);
                        }
                    }))
                    .when(selected, |el| {
                        el.child(deferred(
                            anchored()
                                .snap_to_window_with_margin(px(8.0))
                                .child(div().occlude().top_1().child(popup.clone())),
                        ))
                    })
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[test]
    fn a_menu_is_the_height_below_the_title_bar() {
        assert_eq!(menu_max_height(px(600.0)), px(544.0));
    }

    #[test]
    fn a_window_shorter_than_the_title_bar_gives_a_menu_no_height() {
        assert_eq!(menu_max_height(px(20.0)), px(0.0));
        assert_eq!(menu_max_height(px(56.0)), px(0.0));
    }

    fn labels(menu: &Menu) -> Vec<String> {
        menu.items
            .iter()
            .map(|item| match item {
                MenuItem::Action { label, .. } => (*label).to_owned(),
                MenuItem::Separator => "-".to_owned(),
            })
            .collect()
    }

    fn menu(name: &str) -> Vec<String> {
        menus()
            .iter()
            .find(|menu| menu.name == name)
            .map(labels)
            .unwrap_or_default()
    }

    /// Every action a menu dispatches, by name.
    fn listed() -> Vec<&'static str> {
        menus()
            .iter()
            .flat_map(|menu| menu.items.iter())
            .filter_map(|item| match item {
                MenuItem::Action { action, .. } => Some(action.name()),
                MenuItem::Separator => None,
            })
            .collect()
    }

    #[test]
    fn menus_are_in_title_bar_order() {
        let names: Vec<&str> = menus().iter().map(|menu| menu.name).collect();
        assert_eq!(names, ["File", "Edit", "View", "Go", "Help"]);
    }

    #[test]
    fn each_menu_offers_its_commands() {
        let mut file = vec![
            "New issue…",
            "-",
            "Connect to Jira…",
            "Verify connection",
            "Use Demo Workspace",
            "Sign out…",
            "-",
            "Settings…",
        ];
        // macOS offers Quit in its app menu instead.
        if !cfg!(target_os = "macos") {
            file.extend(["-", quit_title()]);
        }
        assert_eq!(menu("File"), file);
        assert_eq!(
            menu("Edit"),
            [
                "Save edit",
                "Submit comment",
                "-",
                "Copy issue link",
                "-",
                "Add or remove favourite",
                "Remove favourites Jira no longer has"
            ]
        );
        assert_eq!(
            menu("View"),
            [
                "Command palette…",
                "-",
                "Toggle sidebar",
                "Widen sidebar",
                "Narrow sidebar",
                "Widen side pane",
                "Narrow side pane",
                "Widen key column",
                "Narrow key column",
                "Widen status column",
                "Narrow status column",
                "Widen updated column",
                "Narrow updated column",
                "Reset layout",
                "-",
                "Close all tabs",
                "-",
                "Light theme",
                "Dark theme",
                "Follow system appearance",
                "-",
                "Refresh",
                "Full resync",
                "-",
                "Sort by key",
                "Sort by type",
                "Sort by summary",
                "Sort by status",
                "Sort by priority",
                "Sort by assignee",
                "Sort by updated",
                "Sort by own order",
                "-",
                "Assigned to me",
                "Unassigned issues",
                "Mark all as seen",
                "-",
                "Zoom timeline in",
                "Zoom timeline out",
                "Fit timeline",
                "Zoom to release",
                "Show today on timeline",
                "Focus timeline",
            ]
        );
        assert_eq!(
            menu("Go"),
            [
                "Quick lookup",
                "Content search",
                "Local filter",
                "Projects",
                "Tabs",
                "Notifications",
                "Mark all notifications read",
                "Toggle notifications for this view",
                "-",
                "Open selected issue",
                "Open in Hierarchy",
                "Open in Jira",
                "-",
                "New tab",
                "Close tab",
            ]
        );
        assert_eq!(
            menu("Help"),
            [
                "Connecting to Jira",
                "Keyboard shortcuts",
                "-",
                "About Rusty Jira"
            ]
        );
    }

    /// macOS puts About first in the app menu, named for the app.
    #[test]
    fn the_mac_app_menu_starts_with_about() {
        let menu = app_menu();
        assert_eq!(menu.name.as_ref(), "Rusty Jira");
        match menu.items.first() {
            Some(gpui::MenuItem::Action { name, action, .. }) => {
                assert_eq!(name.as_ref(), "About Rusty Jira");
                assert!(action.partial_eq(&OpenAbout));
            }
            _ => panic!("the app menu should start with About"),
        }
    }

    #[test]
    fn every_bound_action_is_in_a_menu() {
        let listed = listed();
        let missing: Vec<&str> = default_bindings()
            .iter()
            .map(|binding| binding.action.name())
            .filter(|name| !listed.contains(name) && !NOT_IN_MENUS.contains(name))
            .filter(|name| !(cfg!(target_os = "macos") && *name == "rusty_jira::Quit"))
            .collect();
        assert!(missing.is_empty(), "in no menu: {missing:?}");
    }

    /// Any action declared in `actions.rs`, bound or not, is in a menu or has a reason not to be.
    #[test]
    fn every_declared_action_is_in_a_menu() {
        let cx = TestAppContext::single();
        let declared: Vec<&'static str> = cx.update(|cx| {
            cx.all_action_names()
                .iter()
                .copied()
                .filter(|name| name.starts_with("rusty_jira::"))
                .collect()
        });
        assert!(declared.contains(&"rusty_jira::ConnectToJira"));
        let listed = listed();
        let missing: Vec<&str> = declared
            .into_iter()
            .filter(|name| !listed.contains(name) && !NOT_IN_MENUS.contains(name))
            .filter(|name| !(cfg!(target_os = "macos") && *name == "rusty_jira::Quit"))
            .collect();
        assert!(missing.is_empty(), "in no menu: {missing:?}");
    }

    #[test]
    fn separators_only_divide_items() {
        for menu in menus() {
            let labels = labels(&menu);
            assert_ne!(
                labels.first().map(String::as_str),
                Some("-"),
                "{}",
                menu.name
            );
            assert_ne!(
                labels.last().map(String::as_str),
                Some("-"),
                "{}",
                menu.name
            );
            assert!(
                !labels
                    .windows(2)
                    .any(|pair| pair[0] == "-" && pair[1] == "-"),
                "{}: {labels:?}",
                menu.name
            );
        }
    }

    #[test]
    fn the_native_menu_bar_mirrors_the_title_bar_menus() {
        let shown = menus();
        let native = native_menus();
        assert_eq!(native.len(), shown.len());
        for (native, shown) in native.iter().zip(&shown) {
            assert_eq!(native.name.as_ref(), shown.name);
            let names: Vec<String> = native
                .items
                .iter()
                .map(|item| match item {
                    gpui::MenuItem::Action { name, .. } => name.to_string(),
                    _ => "-".to_owned(),
                })
                .collect();
            assert_eq!(names, labels(shown), "{}", shown.name);
        }
    }
}
