//! Shows the unread count on the app's icon (#150): on the Dock on macOS, and on Linux through
//! the launcher API that Ubuntu's dock, Dash to Dock and KDE Plasma's task manager follow.
//! Windows has none yet: its taskbar overlay needs `unsafe` code, which the workspace forbids.

use rusty_jira_ui::app_badge::AppBadge;

/// This platform's way of showing a count on the app's icon, or `None` where there is none.
pub fn platform_badge() -> Option<Box<dyn AppBadge>> {
    #[cfg(target_os = "macos")]
    return Some(Box::new(macos::DockBadge));
    #[cfg(target_os = "linux")]
    return linux::LauncherBadge::start().map(|badge| Box::new(badge) as Box<dyn AppBadge>);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    None
}

#[cfg(target_os = "macos")]
mod macos {
    use super::AppBadge;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{MainThreadMarker, NSString};

    /// The badge on the app's Dock icon.
    pub struct DockBadge;

    impl AppBadge for DockBadge {
        fn show(&self, count: usize) {
            // GPUI runs the workspace on the main thread, the only one AppKit may be used on.
            let Some(main_thread) = MainThreadMarker::new() else {
                tracing::warn!("the Dock badge can only be set on the main thread");
                return;
            };
            let label = label(count).map(|label| NSString::from_str(&label));
            NSApplication::sharedApplication(main_thread)
                .dockTile()
                .setBadgeLabel(label.as_deref());
        }
    }

    /// The badge's text, as on the bell: none at zero, and `99+` over 99.
    fn label(count: usize) -> Option<String> {
        match count {
            0 => None,
            1..=99 => Some(count.to_string()),
            _ => Some("99+".to_owned()),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::label;

        #[test]
        fn the_dock_label_matches_the_bell_and_clears_at_zero() {
            assert_eq!(label(0), None);
            assert_eq!(label(1).as_deref(), Some("1"));
            assert_eq!(label(99).as_deref(), Some("99"));
            assert_eq!(label(100).as_deref(), Some("99+"));
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::AppBadge;
    use rusty_jira_ui::APP_ID;
    use std::collections::HashMap;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use zbus::blocking::Connection;
    use zbus::zvariant::Value;

    /// The object the updates are sent from. Docks tell apps apart by the desktop entry named
    /// in each update, not by this path.
    const PATH: &str = "/io/github/bovinemagnet/RustyJira";
    const INTERFACE: &str = "com.canonical.Unity.LauncherEntry";

    /// Sends counts to the thread that tells the desktop's dock, so a slow session bus never
    /// holds up the window.
    pub struct LauncherBadge(Sender<usize>);

    impl LauncherBadge {
        /// Starts the thread, or returns `None` if it cannot start.
        pub fn start() -> Option<Self> {
            let (counts, received) = channel();
            std::thread::Builder::new()
                .name("rusty-jira-app-badge".to_owned())
                .spawn(move || {
                    if let Err(error) = send_updates(&received) {
                        tracing::info!(%error, "the app icon cannot show the unread count");
                    }
                })
                .inspect_err(|error| tracing::warn!(%error, "the app badge thread did not start"))
                .ok()?;
            Some(Self(counts))
        }
    }

    impl AppBadge for LauncherBadge {
        fn show(&self, count: usize) {
            // The thread has ended if there is no session bus; then there is no dock to tell.
            let _ = self.0.send(count);
        }
    }

    /// Announces each count on the session bus until the app closes. One connection is kept
    /// open throughout, so a dock can tell from it when the app has gone.
    fn send_updates(counts: &Receiver<usize>) -> zbus::Result<()> {
        let bus = Connection::session()?;
        for count in counts {
            bus.emit_signal(None::<&str>, PATH, INTERFACE, "Update", &update(count))?;
        }
        Ok(())
    }

    /// The `Update` signal's body: the app's desktop entry and what its icon shows.
    fn update(count: usize) -> (String, HashMap<&'static str, Value<'static>>) {
        let shown = i64::try_from(count).unwrap_or(i64::MAX);
        (
            format!("application://{APP_ID}.desktop"),
            HashMap::from([
                ("count", Value::from(shown)),
                ("count-visible", Value::from(count > 0)),
            ]),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use zbus::zvariant::DynamicType;

        #[test]
        fn an_update_names_the_desktop_entry_and_hides_the_count_at_zero() {
            let (app, shown) = update(3);
            assert_eq!(
                app,
                "application://io.github.bovinemagnet.RustyJira.desktop"
            );
            assert_eq!(shown["count"], Value::I64(3));
            assert_eq!(shown["count-visible"], Value::Bool(true));
            assert_eq!(update(0).1["count-visible"], Value::Bool(false));
            assert_eq!(update(3).signature().to_string(), "(sa{sv})");
        }
    }
}
