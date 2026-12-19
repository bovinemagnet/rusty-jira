//! The unread count on the app's dock or taskbar icon (#150). The workspace decides the count;
//! `desktop` supplies the platform's way of showing it.

/// Shows a count on the app's icon.
pub trait AppBadge {
    /// Shows `count` on the icon, or clears it at zero. Called on the main thread, and only
    /// when the count changes. Best effort: a platform that cannot show it does nothing.
    fn show(&self, count: usize);
}
