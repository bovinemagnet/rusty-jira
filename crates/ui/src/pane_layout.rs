//! The widths of the resizable panes (#21): their limits, how stored widths are fitted to the
//! window, and how a drag, a key or a reset changes them. Kept free of GPUI so it can be tested
//! on its own.

use rusty_jira_domain::{LayoutSettings, PaneWidths, SidebarWidth};

/// The icon rail's width; it is not resizable.
pub const RAIL_WIDTH: f32 = 52.0;
/// The narrowest the projects sidebar can be made.
pub const SIDEBAR_MIN: f32 = 180.0;
/// The widest the projects sidebar can be made.
pub const SIDEBAR_MAX: f32 = 480.0;
/// The narrowest the pane between the sidebar and the side pane gives way to: the issue list,
/// the Releases timeline and list, or the Hierarchy graph.
pub const MIDDLE_MIN: f32 = 360.0;
/// How far one press of a widen or narrow key moves a divider.
pub const STEP: f32 = 40.0;
/// The width a collapsed pane is drawn at: a strip holding just its divider, wide enough to
/// keep the divider inside the window and clear of its neighbour's.
pub const COLLAPSED_WIDTH: f32 = 6.0;

/// The screens whose panes can be resized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Issues,
    Releases,
    Hierarchy,
}

/// A resizable pane: the projects sidebar, shared by every screen, or the screen's side pane
/// (the issue panel, the Release Detail pane or the Hierarchy tree).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Sidebar,
    Side,
}

/// The narrowest and widest a pane may be, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub min: f32,
    pub max: f32,
}

impl Limits {
    fn clamp(self, width: f32) -> f32 {
        width.clamp(self.min, self.max.max(self.min))
    }
}

/// `pane`'s limits on `screen` in a window `window_width` pixels wide.
pub fn limits(pane: Pane, screen: Screen, window_width: f32) -> Limits {
    match (pane, screen) {
        (Pane::Sidebar, _) => Limits {
            min: SIDEBAR_MIN,
            max: SIDEBAR_MAX,
        },
        (Pane::Side, Screen::Issues) => Limits {
            min: 400.0,
            max: (window_width * 0.7).max(400.0),
        },
        (Pane::Side, Screen::Releases) => Limits {
            min: 360.0,
            max: 800.0,
        },
        (Pane::Side, Screen::Hierarchy) => Limits {
            min: 260.0,
            max: 700.0,
        },
    }
}

/// The widths the panes are drawn at; `None` for a hidden pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fitted {
    pub sidebar: Option<f32>,
    pub side: Option<f32>,
}

/// The pane between the sidebar and the side pane takes what the others leave.
pub fn middle_width(fitted: &Fitted, window_width: f32) -> f32 {
    (window_width - RAIL_WIDTH - fitted.sidebar.unwrap_or(0.0) - fitted.side.unwrap_or(0.0))
        .max(0.0)
}

/// Whether `pane` on `screen` has been collapsed, which is stored as a width of 0.
pub fn is_collapsed(widths: &PaneWidths, pane: Pane, screen: Screen) -> bool {
    stored(widths, pane, screen) <= 0.0
}

/// The stored width of `pane` on `screen`.
fn stored(widths: &PaneWidths, pane: Pane, screen: Screen) -> f32 {
    (match (pane, screen) {
        (Pane::Sidebar, _) => widths.sidebar,
        (Pane::Side, Screen::Issues) => widths.issue_panel,
        (Pane::Side, Screen::Releases) => widths.release_detail,
        (Pane::Side, Screen::Hierarchy) => widths.hierarchy_tree,
    }) as f32
}

/// `widths` with `pane` on `screen` set to `width`.
fn with_width(widths: &PaneWidths, pane: Pane, screen: Screen, width: f32) -> PaneWidths {
    let width = width.round().max(0.0) as u32;
    let mut widths = *widths;
    match (pane, screen) {
        (Pane::Sidebar, _) => widths.sidebar = width,
        (Pane::Side, Screen::Issues) => widths.issue_panel = width,
        (Pane::Side, Screen::Releases) => widths.release_detail = width,
        (Pane::Side, Screen::Hierarchy) => widths.hierarchy_tree = width,
    }
    widths
}

/// The widths to draw `screen`'s panes at in a window `window_width` pixels wide: the stored
/// widths within each pane's limits. When the window cannot fit them, the middle pane gives
/// way first, down to [`MIDDLE_MIN`], then the side pane and then the sidebar, each down to its
/// minimum. A window narrower than every minimum together is shared out in proportion to them.
pub fn fit(
    widths: &PaneWidths,
    screen: Screen,
    window_width: f32,
    sidebar_shown: bool,
    side_shown: bool,
) -> Fitted {
    let available = (window_width - RAIL_WIDTH).max(0.0);
    let pane = |shown: bool, pane: Pane| {
        shown.then(|| {
            if is_collapsed(widths, pane, screen) {
                return (COLLAPSED_WIDTH, COLLAPSED_WIDTH);
            }
            let limits = limits(pane, screen, window_width);
            (limits.clamp(stored(widths, pane, screen)), limits.min)
        })
    };
    let sidebar = pane(sidebar_shown, Pane::Sidebar);
    let side = pane(side_shown, Pane::Side);
    let width = |p: Option<(f32, f32)>| p.map_or(0.0, |(w, _)| w);
    let min = |p: Option<(f32, f32)>| p.map_or(0.0, |(_, m)| m);

    let minimums = min(sidebar) + min(side) + MIDDLE_MIN;
    if available < minimums {
        let share = available / minimums;
        return Fitted {
            sidebar: sidebar.map(|(_, m)| m * share),
            side: side.map(|(_, m)| m * share),
        };
    }
    let mut over = width(sidebar) + width(side) + MIDDLE_MIN - available;
    let mut give = |p: Option<(f32, f32)>| {
        p.map(|(w, m)| {
            let given = over.max(0.0).min(w - m);
            over -= given;
            w - given
        })
    };
    let side = give(side);
    let sidebar = give(sidebar);
    Fitted { sidebar, side }
}

/// Where the panes' row runs, in window coordinates: from the icon rail's right edge to the
/// window's right edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Row {
    pub left: f32,
    pub right: f32,
}

/// `widths` after `pane`'s divider is dragged to `pointer_x`. The sidebar and the Hierarchy
/// tree grow from their left edge, the issue panel and Release Detail from the window's right
/// edge. The width stops at the pane's limits and at what the window leaves it, so what is
/// stored is what is shown. With `collapse`, a pane dragged past its minimum collapses instead.
pub fn dragged(
    widths: &PaneWidths,
    pane: Pane,
    screen: Screen,
    pointer_x: f32,
    row: Row,
    sidebar_shown: bool,
    collapse: bool,
) -> PaneWidths {
    let sidebar = if sidebar_shown {
        fit(widths, screen, row.right, true, true)
            .sidebar
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let width = match (pane, screen) {
        (Pane::Sidebar, _) => pointer_x - row.left,
        (Pane::Side, Screen::Hierarchy) => pointer_x - row.left - sidebar,
        (Pane::Side, _) => row.right - pointer_x,
    };
    let min = limits(pane, screen, row.right).min;
    let width = if width < min {
        if collapse { 0.0 } else { min }
    } else {
        width
    };
    set_shown(widths, pane, screen, width, row.right, sidebar_shown)
}

/// `widths` with `pane` widened by `by` pixels (narrowed when negative), as one key press does.
/// A collapsed pane opens at its minimum. With `collapse`, narrowing a pane already at its
/// minimum collapses it, as a drag past the minimum does.
pub fn stepped(
    widths: &PaneWidths,
    pane: Pane,
    screen: Screen,
    by: f32,
    window_width: f32,
    sidebar_shown: bool,
    collapse: bool,
) -> PaneWidths {
    let min = limits(pane, screen, window_width).min;
    if is_collapsed(widths, pane, screen) {
        let width = if by > 0.0 { min } else { 0.0 };
        return set_shown(widths, pane, screen, width, window_width, sidebar_shown);
    }
    let shown = fit(widths, screen, window_width, sidebar_shown, true);
    let now = match pane {
        Pane::Sidebar => shown.sidebar,
        Pane::Side => shown.side,
    }
    .unwrap_or_else(|| stored(widths, pane, screen));
    let width = if collapse && by < 0.0 && now <= min {
        0.0
    } else {
        (now + by).max(min)
    };
    set_shown(widths, pane, screen, width, window_width, sidebar_shown)
}

/// `widths` with `pane` set to `width`, then to the width the window actually shows it at. A
/// width of 0 collapses the pane.
fn set_shown(
    widths: &PaneWidths,
    pane: Pane,
    screen: Screen,
    width: f32,
    window_width: f32,
    sidebar_shown: bool,
) -> PaneWidths {
    if width <= 0.0 {
        return with_width(widths, pane, screen, 0.0);
    }
    let wanted = with_width(widths, pane, screen, width.max(0.0));
    let shown = fit(&wanted, screen, window_width, sidebar_shown, true);
    let width = match pane {
        Pane::Sidebar => shown.sidebar,
        Pane::Side => shown.side,
    }
    .unwrap_or(width);
    with_width(widths, pane, screen, width)
}

/// `widths` with `pane` on `screen` back at its default width.
pub fn reset(widths: &PaneWidths, pane: Pane, screen: Screen) -> PaneWidths {
    with_width(
        widths,
        pane,
        screen,
        stored(&PaneWidths::default(), pane, screen),
    )
}

/// `widths` with every collapsed pane opened at its default width.
pub fn expanded(widths: &PaneWidths) -> PaneWidths {
    let defaults = PaneWidths::default();
    let open = |width: u32, default: u32| if width == 0 { default } else { width };
    PaneWidths {
        sidebar: open(widths.sidebar, defaults.sidebar),
        issue_panel: open(widths.issue_panel, defaults.issue_panel),
        release_detail: open(widths.release_detail, defaults.release_detail),
        hierarchy_tree: open(widths.hierarchy_tree, defaults.hierarchy_tree),
        sidebar_issues: open(widths.sidebar_issues, defaults.sidebar_issues),
        sidebar_releases: open(widths.sidebar_releases, defaults.sidebar_releases),
        sidebar_hierarchy: open(widths.sidebar_hierarchy, defaults.sidebar_hierarchy),
    }
}

/// `screen`'s own sidebar width, used when each screen has one.
fn screen_sidebar(widths: &mut PaneWidths, screen: Screen) -> &mut u32 {
    match screen {
        Screen::Issues => &mut widths.sidebar_issues,
        Screen::Releases => &mut widths.sidebar_releases,
        Screen::Hierarchy => &mut widths.sidebar_hierarchy,
    }
}

/// The widths `screen` is drawn with. With a sidebar width per screen, `sidebar` holds the
/// screen's own; the functions above then work on it as on the shared one.
pub fn for_screen(widths: &PaneWidths, layout: &LayoutSettings, screen: Screen) -> PaneWidths {
    let mut shown = *widths;
    if layout.sidebar_width == SidebarWidth::PerScreen {
        shown.sidebar = *screen_sidebar(&mut shown, screen);
    }
    shown
}

/// `stored` updated with `shown`, the widths `screen` is drawn with after a change, the
/// inverse of [`for_screen`].
pub fn store(
    stored: &PaneWidths,
    shown: &PaneWidths,
    layout: &LayoutSettings,
    screen: Screen,
) -> PaneWidths {
    let mut widths = *shown;
    if layout.sidebar_width == SidebarWidth::PerScreen {
        *screen_sidebar(&mut widths, screen) = shown.sidebar;
        widths.sidebar = stored.sidebar;
    }
    widths
}

/// `widths` once the sidebar is set to `setting` while `screen` is shown, keeping the sidebar
/// as it is on screen: every screen starts at the shared width, or the shown screen's width
/// becomes the shared one.
pub fn with_sidebar_width(
    widths: &PaneWidths,
    setting: SidebarWidth,
    screen: Screen,
) -> PaneWidths {
    let mut widths = *widths;
    match setting {
        SidebarWidth::PerScreen => {
            widths.sidebar_issues = widths.sidebar;
            widths.sidebar_releases = widths.sidebar;
            widths.sidebar_hierarchy = widths.sidebar;
        }
        SidebarWidth::SameOnEveryScreen => widths.sidebar = *screen_sidebar(&mut widths, screen),
    }
    widths
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_jira_domain::{LayoutSettings, PaneWidths, SidebarWidth};

    fn defaults() -> PaneWidths {
        PaneWidths::default()
    }

    /// A wide window shows the stored widths as they are, and the middle pane takes the rest.
    #[test]
    fn a_wide_window_shows_the_stored_widths() {
        for (screen, side) in [
            (Screen::Issues, 560.0),
            (Screen::Releases, 520.0),
            (Screen::Hierarchy, 380.0),
        ] {
            let fitted = fit(&defaults(), screen, 1600.0, true, true);
            assert_eq!(fitted.sidebar, Some(232.0), "{screen:?}");
            assert_eq!(fitted.side, Some(side), "{screen:?}");
        }
    }

    /// Hidden panes take no width.
    #[test]
    fn hidden_panes_have_no_width() {
        let fitted = fit(&defaults(), Screen::Releases, 1600.0, false, false);
        assert_eq!(
            fitted,
            Fitted {
                sidebar: None,
                side: None
            }
        );
    }

    /// Stored widths outside a pane's limits are brought within them.
    #[test]
    fn stored_widths_are_kept_within_each_panes_limits() {
        let tiny = PaneWidths {
            sidebar: 10,
            issue_panel: 10,
            release_detail: 10,
            hierarchy_tree: 10,
            ..PaneWidths::default()
        };
        let huge = PaneWidths {
            sidebar: 5000,
            issue_panel: 5000,
            release_detail: 5000,
            hierarchy_tree: 5000,
            ..PaneWidths::default()
        };
        for screen in [Screen::Issues, Screen::Releases, Screen::Hierarchy] {
            let side = limits(Pane::Side, screen, 4000.0);
            let fitted = fit(&tiny, screen, 4000.0, true, true);
            assert_eq!(fitted.sidebar, Some(SIDEBAR_MIN), "{screen:?}");
            assert_eq!(fitted.side, Some(side.min), "{screen:?}");
            let fitted = fit(&huge, screen, 4000.0, true, true);
            assert_eq!(fitted.sidebar, Some(SIDEBAR_MAX), "{screen:?}");
            assert_eq!(fitted.side, Some(side.max), "{screen:?}");
        }
    }

    /// The issue panel may take at most 70% of the window.
    #[test]
    fn the_issue_panel_takes_at_most_seventy_percent_of_the_window() {
        let limits = limits(Pane::Side, Screen::Issues, 2000.0);
        assert_eq!((limits.min, limits.max), (400.0, 1400.0));
    }

    /// As the window narrows, the middle pane gives way first, down to its minimum; then the
    /// side pane, then the sidebar, each down to its own minimum.
    #[test]
    fn a_narrowing_window_takes_width_from_the_middle_pane_first() {
        let w = defaults();
        // 52 rail + 232 sidebar + 360 middle + 560 panel = 1204: everything still fits.
        let fitted = fit(&w, Screen::Issues, 1204.0, true, true);
        assert_eq!((fitted.sidebar, fitted.side), (Some(232.0), Some(560.0)));
        // 100 px narrower: the issue panel gives the 100 px.
        let fitted = fit(&w, Screen::Issues, 1104.0, true, true);
        assert_eq!((fitted.sidebar, fitted.side), (Some(232.0), Some(460.0)));
        // Narrower still: the panel stops at 400 and the sidebar gives way.
        let fitted = fit(&w, Screen::Issues, 1000.0, true, true);
        assert_eq!((fitted.sidebar, fitted.side), (Some(188.0), Some(400.0)));
        assert_eq!(middle_width(&fitted, 1000.0), MIDDLE_MIN);
    }

    /// A window narrower than every minimum together shares its width out in proportion to the
    /// minimums, so no pane is squeezed to nothing and nothing scrolls sideways.
    #[test]
    fn a_window_narrower_than_every_minimum_shares_its_width_by_the_minimums() {
        let fitted = fit(&defaults(), Screen::Issues, 52.0 + 470.0, true, true);
        // Minimums 180 + 360 + 400 = 940, and 470 is half that.
        assert_eq!((fitted.sidebar, fitted.side), (Some(90.0), Some(200.0)));
        assert_eq!(middle_width(&fitted, 522.0), 180.0);

        let fitted = fit(&defaults(), Screen::Hierarchy, 0.0, true, true);
        assert_eq!((fitted.sidebar, fitted.side), (Some(0.0), Some(0.0)));
    }

    /// Dragging a divider gives the pane the width up to the pointer, from the pane's own edge:
    /// the sidebar and Hierarchy tree from their left edge, the issue panel and Release Detail
    /// from the window's right edge.
    #[test]
    fn dragging_a_divider_sizes_the_pane_up_to_the_pointer() {
        let row = Row {
            left: 52.0,
            right: 1652.0,
        };
        let w = defaults();
        let sidebar = dragged(&w, Pane::Sidebar, Screen::Issues, 352.0, row, true, false);
        assert_eq!(sidebar.sidebar, 300);
        let panel = dragged(&w, Pane::Side, Screen::Issues, 1000.0, row, true, false);
        assert_eq!(panel.issue_panel, 652);
        let detail = dragged(&w, Pane::Side, Screen::Releases, 1000.0, row, true, false);
        assert_eq!(detail.release_detail, 652);
        // The tree starts after the 232 px sidebar, or at the row's left edge without it.
        let tree = dragged(&w, Pane::Side, Screen::Hierarchy, 784.0, row, true, false);
        assert_eq!(tree.hierarchy_tree, 500);
        let tree = dragged(&w, Pane::Side, Screen::Hierarchy, 552.0, row, false, false);
        assert_eq!(tree.hierarchy_tree, 500);
        // Only the dragged pane changes.
        assert_eq!(
            PaneWidths {
                issue_panel: w.issue_panel,
                ..panel
            },
            w
        );
    }

    /// A drag stops at the pane's limits, and at the width the window leaves it once the
    /// middle pane is at its minimum, so what is stored is what is shown.
    #[test]
    fn a_drag_stops_at_the_limits_and_at_the_middle_panes_minimum() {
        let row = Row {
            left: 52.0,
            right: 1652.0,
        };
        let w = defaults();
        assert_eq!(
            dragged(&w, Pane::Sidebar, Screen::Issues, 60.0, row, true, false).sidebar,
            180
        );
        assert_eq!(
            dragged(&w, Pane::Side, Screen::Releases, 0.0, row, true, false).release_detail,
            800
        );
        // 1600 wide row: 232 sidebar + 360 middle leave the issue panel at most 1008, though
        // 70% of the 1652 px window would allow 1156.
        assert_eq!(
            dragged(&w, Pane::Side, Screen::Issues, 100.0, row, true, false).issue_panel,
            1008
        );
    }

    /// The keyboard widens or narrows a pane by a step, within the same limits.
    #[test]
    fn stepping_widens_and_narrows_within_the_limits() {
        let w = defaults();
        let wider = stepped(&w, Pane::Side, Screen::Issues, STEP, 1600.0, true, false);
        assert_eq!(wider.issue_panel, 600);
        let narrower = stepped(
            &w,
            Pane::Sidebar,
            Screen::Issues,
            -STEP,
            1600.0,
            true,
            false,
        );
        assert_eq!(narrower.sidebar, 192);
        let floor = stepped(
            &narrower,
            Pane::Sidebar,
            Screen::Issues,
            -STEP,
            1600.0,
            true,
            false,
        );
        assert_eq!(floor.sidebar, 180);
        let tree = stepped(&w, Pane::Side, Screen::Hierarchy, STEP, 1600.0, true, false);
        assert_eq!(tree.hierarchy_tree, 420);
    }

    /// Resetting a pane restores its default width and leaves the others alone.
    #[test]
    fn resetting_a_pane_restores_its_default_width() {
        let custom = PaneWidths {
            sidebar: 300,
            issue_panel: 700,
            release_detail: 700,
            hierarchy_tree: 600,
            ..PaneWidths::default()
        };
        let reset = reset(&custom, Pane::Side, Screen::Releases);
        assert_eq!(
            reset,
            PaneWidths {
                release_detail: 520,
                ..custom
            }
        );
        assert_eq!(
            super::reset(&custom, Pane::Sidebar, Screen::Hierarchy).sidebar,
            232
        );
    }

    fn per_screen() -> LayoutSettings {
        LayoutSettings {
            sidebar_width: SidebarWidth::PerScreen,
            ..LayoutSettings::default()
        }
    }

    /// With one sidebar width, every screen draws the shared width and a change to it is
    /// shared. With a width per screen, each screen draws and changes only its own.
    #[test]
    fn each_screen_uses_its_own_sidebar_width_only_when_set_per_screen() {
        let stored = PaneWidths {
            sidebar: 300,
            sidebar_issues: 200,
            sidebar_releases: 400,
            sidebar_hierarchy: 250,
            ..defaults()
        };
        let shared = LayoutSettings::default();
        for screen in [Screen::Issues, Screen::Releases, Screen::Hierarchy] {
            assert_eq!(for_screen(&stored, &shared, screen).sidebar, 300);
        }
        assert_eq!(
            for_screen(&stored, &per_screen(), Screen::Issues).sidebar,
            200
        );
        assert_eq!(
            for_screen(&stored, &per_screen(), Screen::Releases).sidebar,
            400
        );
        assert_eq!(
            for_screen(&stored, &per_screen(), Screen::Hierarchy).sidebar,
            250
        );

        let drawn = PaneWidths {
            sidebar: 350,
            release_detail: 600,
            ..for_screen(&stored, &per_screen(), Screen::Releases)
        };
        assert_eq!(
            store(&stored, &drawn, &per_screen(), Screen::Releases),
            PaneWidths {
                sidebar_releases: 350,
                release_detail: 600,
                ..stored
            }
        );
        let drawn = PaneWidths {
            sidebar: 350,
            ..for_screen(&stored, &shared, Screen::Releases)
        };
        assert_eq!(
            store(&stored, &drawn, &shared, Screen::Releases),
            PaneWidths {
                sidebar: 350,
                ..stored
            }
        );
    }

    /// Switching to a width per screen starts every screen at the shared width, so nothing
    /// moves; switching back takes the shown screen's width as the shared one.
    #[test]
    fn switching_the_sidebar_setting_keeps_the_width_on_screen() {
        let stored = PaneWidths {
            sidebar: 300,
            sidebar_issues: 200,
            sidebar_releases: 400,
            sidebar_hierarchy: 250,
            ..defaults()
        };
        let apart = with_sidebar_width(&stored, SidebarWidth::PerScreen, Screen::Releases);
        assert_eq!(
            (
                apart.sidebar_issues,
                apart.sidebar_releases,
                apart.sidebar_hierarchy
            ),
            (300, 300, 300)
        );
        let together =
            with_sidebar_width(&stored, SidebarWidth::SameOnEveryScreen, Screen::Releases);
        assert_eq!(together.sidebar, 400);
    }

    /// With collapsing on, a pane dragged past its minimum collapses to a strip just wide
    /// enough for its divider, and dragging back past the minimum opens it again. With it off
    /// the pane stops at its minimum.
    #[test]
    fn a_drag_past_the_minimum_collapses_the_pane_only_when_collapsing_is_on() {
        let row = Row {
            left: 52.0,
            right: 1652.0,
        };
        let w = defaults();
        let panel = dragged(&w, Pane::Side, Screen::Issues, 1400.0, row, true, true);
        assert_eq!(panel.issue_panel, 0);
        assert!(is_collapsed(&panel, Pane::Side, Screen::Issues));
        let fitted = fit(&panel, Screen::Issues, 1652.0, true, true);
        assert_eq!(fitted.side, Some(COLLAPSED_WIDTH));
        assert_eq!(
            middle_width(&fitted, 1652.0),
            1652.0 - 52.0 - 232.0 - COLLAPSED_WIDTH
        );
        let reopened = dragged(&panel, Pane::Side, Screen::Issues, 1100.0, row, true, true);
        assert_eq!(reopened.issue_panel, 552);

        let sidebar = dragged(&w, Pane::Sidebar, Screen::Issues, 100.0, row, true, true);
        assert_eq!(sidebar.sidebar, 0);
        assert_eq!(
            dragged(&w, Pane::Sidebar, Screen::Issues, 100.0, row, true, false).sidebar,
            180
        );
        assert_eq!(
            dragged(&w, Pane::Side, Screen::Issues, 1640.0, row, true, false).issue_panel,
            400
        );

        // The Hierarchy tree is measured from the collapsed sidebar's strip.
        let tree = dragged(
            &sidebar,
            Pane::Side,
            Screen::Hierarchy,
            52.0 + COLLAPSED_WIDTH + 300.0,
            row,
            true,
            true,
        );
        assert_eq!(tree.hierarchy_tree, 300);
    }

    /// With collapsing on, narrowing a pane already at its minimum collapses it, so the
    /// keyboard can do what a drag does; widening a collapsed pane opens it at its minimum.
    #[test]
    fn narrowing_at_the_minimum_collapses_the_pane_only_when_collapsing_is_on() {
        let at_min = PaneWidths {
            hierarchy_tree: 260,
            ..defaults()
        };
        let kept = stepped(
            &at_min,
            Pane::Side,
            Screen::Hierarchy,
            -STEP,
            1600.0,
            true,
            false,
        );
        assert_eq!(kept.hierarchy_tree, 260);
        let collapsed = stepped(
            &at_min,
            Pane::Side,
            Screen::Hierarchy,
            -STEP,
            1600.0,
            true,
            true,
        );
        assert_eq!(collapsed.hierarchy_tree, 0);
        let still = stepped(
            &collapsed,
            Pane::Side,
            Screen::Hierarchy,
            -STEP,
            1600.0,
            true,
            true,
        );
        assert_eq!(still.hierarchy_tree, 0);
        let opened = stepped(
            &collapsed,
            Pane::Side,
            Screen::Hierarchy,
            STEP,
            1600.0,
            true,
            true,
        );
        assert_eq!(opened.hierarchy_tree, 260);
        // Above the minimum a step only narrows.
        let narrower = stepped(
            &defaults(),
            Pane::Sidebar,
            Screen::Issues,
            -STEP,
            1600.0,
            true,
            true,
        );
        assert_eq!(narrower.sidebar, 192);
    }

    /// Turning collapsing off opens every collapsed pane at its default width.
    #[test]
    fn expanding_gives_collapsed_panes_their_default_width() {
        let collapsed = PaneWidths {
            sidebar: 0,
            issue_panel: 0,
            release_detail: 700,
            sidebar_releases: 0,
            ..defaults()
        };
        assert_eq!(
            expanded(&collapsed),
            PaneWidths {
                release_detail: 700,
                ..defaults()
            }
        );
    }
}
