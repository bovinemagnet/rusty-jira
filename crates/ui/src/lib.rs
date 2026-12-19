mod about;
pub mod actions;
pub mod adf_view;
pub mod already_running;
pub mod app_badge;
pub mod appearance;
pub mod column_layout;
pub mod command_palette;
pub mod favourites;
pub mod help;
pub mod hierarchy_view;
pub mod icons;
pub mod link_issue;
pub mod list_sort;
pub mod menus;
pub mod new_issue;
pub mod notification_alerts;
pub mod notification_schedule;
mod notification_sections;
pub mod open_tabs;
pub mod pane_layout;
pub mod releases_view;
#[cfg(test)]
mod source_scan;
#[cfg(test)]
mod stack_headroom_tests;
pub mod status_lights;
pub mod timeline_zoom;
pub mod tokens;
mod transition_prompt;
mod verify;
pub mod workspace;

pub use actions::register_keybindings;
pub use menus::set_app_menus;
pub use workspace::WorkspaceView;

/// The app's identifier: the Wayland app id, X11 `WM_CLASS` and Windows AppUserModelID, which
/// desktops use to group its window, find its desktop entry and attribute its notifications.
pub const APP_ID: &str = "io.github.bovinemagnet.RustyJira";

/// The app's name as the operating system shows it, as on its notifications.
pub const APP_NAME: &str = "Rusty Jira";

/// Sets the app's process-wide identity, which desktop notifications need. Called once at
/// start-up, before the window opens.
pub fn set_app_identity(cx: &mut gpui::App) {
    cx.set_app_identity(APP_ID, APP_NAME);
}
