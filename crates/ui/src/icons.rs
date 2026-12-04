//! Crisp stroke-only GPUI vector icons (zero emoji — Workspace UI Design Spec §1).
//!
//! Every icon is painted on a 24×24 coordinate grid scaled to the requested size
//! using `gpui::canvas` and `gpui::PathBuilder`.

use crate::tokens::{issue_type_color, priority_color};
use gpui::{AnyElement, IntoElement, PathBuilder, Rgba, Styled, canvas, point, px};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeIcon {
    Search,
    ContentSearch,
    Sync,
    Settings,
    User,
    Clock,
    Star,
    Filter,
    ChevronRight,
    ChevronDown,
    List,
    Hierarchy,
    Tag,
    Globe,
    Folder,
    Warning,
    TypeEpic,
    TypeStory,
    TypeTask,
    TypeBug,
    TypeSubtask,
    PrioHighest,
    PrioHigh,
    PrioMedium,
    PrioLow,
    /// Three bars: the application menu button.
    Menu,
    /// A tick: a check that passed.
    Check,
    /// A cross: a check that failed.
    Cross,
}

pub fn stroke_icon(icon: StrokeIcon, size: f32, color: Rgba) -> AnyElement {
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let s = size / 24.0;
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let pt = |x: f32, y: f32| point(px(ox + x * s), px(oy + y * s));

            let stroke_w = match icon {
                StrokeIcon::PrioHighest
                | StrokeIcon::PrioHigh
                | StrokeIcon::PrioMedium
                | StrokeIcon::PrioLow
                | StrokeIcon::ChevronRight
                | StrokeIcon::ChevronDown => px((2.4 * s).max(1.4)),
                _ => px((2.0 * s).max(1.2)),
            };

            let mut b = PathBuilder::stroke(stroke_w);
            match icon {
                StrokeIcon::Search => {
                    // Octagonal lens + handle
                    b.move_to(pt(11.0, 4.0));
                    b.line_to(pt(15.9, 6.1));
                    b.line_to(pt(18.0, 11.0));
                    b.line_to(pt(15.9, 15.9));
                    b.line_to(pt(11.0, 18.0));
                    b.line_to(pt(6.1, 15.9));
                    b.line_to(pt(4.0, 11.0));
                    b.line_to(pt(6.1, 6.1));
                    b.close();
                    b.move_to(pt(16.2, 16.2));
                    b.line_to(pt(20.5, 20.5));
                }
                StrokeIcon::ContentSearch => {
                    b.move_to(pt(4.0, 6.0));
                    b.line_to(pt(20.0, 6.0));
                    b.move_to(pt(4.0, 12.0));
                    b.line_to(pt(13.0, 12.0));
                    b.move_to(pt(4.0, 18.0));
                    b.line_to(pt(10.0, 18.0));
                    b.move_to(pt(17.0, 13.0));
                    b.line_to(pt(19.5, 14.5));
                    b.line_to(pt(19.5, 17.5));
                    b.line_to(pt(17.0, 19.0));
                    b.line_to(pt(14.5, 17.5));
                    b.line_to(pt(14.5, 14.5));
                    b.close();
                    b.move_to(pt(19.2, 18.2));
                    b.line_to(pt(21.5, 20.5));
                }
                StrokeIcon::Sync => {
                    b.move_to(pt(4.0, 11.0));
                    b.line_to(pt(6.5, 6.0));
                    b.line_to(pt(12.0, 4.0));
                    b.line_to(pt(18.0, 6.0));
                    b.line_to(pt(20.0, 8.5));
                    b.move_to(pt(20.0, 3.5));
                    b.line_to(pt(20.0, 8.5));
                    b.line_to(pt(15.0, 8.5));
                    b.move_to(pt(20.0, 13.0));
                    b.line_to(pt(17.5, 18.0));
                    b.line_to(pt(12.0, 20.0));
                    b.line_to(pt(6.0, 18.0));
                    b.line_to(pt(4.0, 15.5));
                    b.move_to(pt(4.0, 20.5));
                    b.line_to(pt(4.0, 15.5));
                    b.line_to(pt(9.0, 15.5));
                }
                StrokeIcon::Settings => {
                    // Inner hexagon + outer ring ticks
                    b.move_to(pt(12.0, 8.5));
                    b.line_to(pt(15.0, 10.2));
                    b.line_to(pt(15.0, 13.8));
                    b.line_to(pt(12.0, 15.5));
                    b.line_to(pt(9.0, 13.8));
                    b.line_to(pt(9.0, 10.2));
                    b.close();
                    b.move_to(pt(12.0, 3.0));
                    b.line_to(pt(12.0, 5.5));
                    b.move_to(pt(12.0, 18.5));
                    b.line_to(pt(12.0, 21.0));
                    b.move_to(pt(3.0, 12.0));
                    b.line_to(pt(5.5, 12.0));
                    b.move_to(pt(18.5, 12.0));
                    b.line_to(pt(21.0, 12.0));
                    b.move_to(pt(5.6, 5.6));
                    b.line_to(pt(7.4, 7.4));
                    b.move_to(pt(16.6, 16.6));
                    b.line_to(pt(18.4, 18.4));
                    b.move_to(pt(18.4, 5.6));
                    b.line_to(pt(16.6, 7.4));
                    b.move_to(pt(7.4, 16.6));
                    b.line_to(pt(5.6, 18.4));
                }
                StrokeIcon::User => {
                    b.move_to(pt(12.0, 4.0));
                    b.line_to(pt(15.0, 5.8));
                    b.line_to(pt(15.0, 9.2));
                    b.line_to(pt(12.0, 11.0));
                    b.line_to(pt(9.0, 9.2));
                    b.line_to(pt(9.0, 5.8));
                    b.close();
                    b.move_to(pt(4.5, 20.5));
                    b.line_to(pt(6.5, 15.5));
                    b.line_to(pt(12.0, 14.0));
                    b.line_to(pt(17.5, 15.5));
                    b.line_to(pt(19.5, 20.5));
                }
                StrokeIcon::Clock => {
                    b.move_to(pt(12.0, 3.5));
                    b.line_to(pt(18.0, 6.0));
                    b.line_to(pt(20.5, 12.0));
                    b.line_to(pt(18.0, 18.0));
                    b.line_to(pt(12.0, 20.5));
                    b.line_to(pt(6.0, 18.0));
                    b.line_to(pt(3.5, 12.0));
                    b.line_to(pt(6.0, 6.0));
                    b.close();
                    b.move_to(pt(12.0, 7.0));
                    b.line_to(pt(12.0, 12.0));
                    b.line_to(pt(15.5, 14.0));
                }
                StrokeIcon::Star => {
                    b.move_to(pt(12.0, 3.0));
                    b.line_to(pt(14.8, 8.7));
                    b.line_to(pt(21.0, 9.6));
                    b.line_to(pt(16.5, 14.0));
                    b.line_to(pt(17.5, 20.2));
                    b.line_to(pt(12.0, 17.3));
                    b.line_to(pt(6.5, 20.2));
                    b.line_to(pt(7.5, 14.0));
                    b.line_to(pt(3.0, 9.6));
                    b.line_to(pt(9.2, 8.7));
                    b.close();
                }
                StrokeIcon::Filter => {
                    b.move_to(pt(3.0, 5.0));
                    b.line_to(pt(21.0, 5.0));
                    b.line_to(pt(14.0, 13.0));
                    b.line_to(pt(14.0, 19.0));
                    b.line_to(pt(10.0, 21.0));
                    b.line_to(pt(10.0, 13.0));
                    b.close();
                }
                StrokeIcon::ChevronRight => {
                    b.move_to(pt(9.0, 6.0));
                    b.line_to(pt(15.0, 12.0));
                    b.line_to(pt(9.0, 18.0));
                }
                StrokeIcon::ChevronDown => {
                    b.move_to(pt(6.0, 9.0));
                    b.line_to(pt(12.0, 15.0));
                    b.line_to(pt(18.0, 9.0));
                }
                StrokeIcon::List => {
                    b.move_to(pt(8.0, 6.0));
                    b.line_to(pt(20.0, 6.0));
                    b.move_to(pt(8.0, 12.0));
                    b.line_to(pt(20.0, 12.0));
                    b.move_to(pt(8.0, 18.0));
                    b.line_to(pt(20.0, 18.0));
                    b.move_to(pt(3.5, 6.0));
                    b.line_to(pt(5.0, 6.0));
                    b.move_to(pt(3.5, 12.0));
                    b.line_to(pt(5.0, 12.0));
                    b.move_to(pt(3.5, 18.0));
                    b.line_to(pt(5.0, 18.0));
                }
                StrokeIcon::Hierarchy => {
                    // Top box
                    b.move_to(pt(9.0, 3.0));
                    b.line_to(pt(15.0, 3.0));
                    b.line_to(pt(15.0, 8.0));
                    b.line_to(pt(9.0, 8.0));
                    b.close();
                    // Left box
                    b.move_to(pt(3.0, 16.0));
                    b.line_to(pt(9.0, 16.0));
                    b.line_to(pt(9.0, 21.0));
                    b.line_to(pt(3.0, 21.0));
                    b.close();
                    // Right box
                    b.move_to(pt(15.0, 16.0));
                    b.line_to(pt(21.0, 16.0));
                    b.line_to(pt(21.0, 21.0));
                    b.line_to(pt(15.0, 21.0));
                    b.close();
                    // Connector bus
                    b.move_to(pt(12.0, 8.0));
                    b.line_to(pt(12.0, 12.0));
                    b.move_to(pt(6.0, 16.0));
                    b.line_to(pt(6.0, 12.0));
                    b.line_to(pt(18.0, 12.0));
                    b.line_to(pt(18.0, 16.0));
                }
                StrokeIcon::Tag => {
                    b.move_to(pt(20.0, 12.0));
                    b.line_to(pt(12.0, 20.0));
                    b.line_to(pt(3.0, 11.0));
                    b.line_to(pt(3.0, 3.0));
                    b.line_to(pt(11.0, 3.0));
                    b.close();
                    b.move_to(pt(7.5, 7.0));
                    b.line_to(pt(8.5, 8.0));
                }
                StrokeIcon::Globe => {
                    b.move_to(pt(12.0, 3.0));
                    b.line_to(pt(18.5, 5.5));
                    b.line_to(pt(21.0, 12.0));
                    b.line_to(pt(18.5, 18.5));
                    b.line_to(pt(12.0, 21.0));
                    b.line_to(pt(5.5, 18.5));
                    b.line_to(pt(3.0, 12.0));
                    b.line_to(pt(5.5, 5.5));
                    b.close();
                    b.move_to(pt(3.0, 12.0));
                    b.line_to(pt(21.0, 12.0));
                    b.move_to(pt(12.0, 3.0));
                    b.line_to(pt(12.0, 21.0));
                }
                StrokeIcon::Folder => {
                    b.move_to(pt(3.0, 6.0));
                    b.line_to(pt(9.5, 6.0));
                    b.line_to(pt(11.5, 8.5));
                    b.line_to(pt(21.0, 8.5));
                    b.line_to(pt(21.0, 19.0));
                    b.line_to(pt(3.0, 19.0));
                    b.close();
                }
                StrokeIcon::Warning => {
                    b.move_to(pt(12.0, 3.0));
                    b.line_to(pt(22.0, 20.5));
                    b.line_to(pt(2.0, 20.5));
                    b.close();
                    b.move_to(pt(12.0, 10.0));
                    b.line_to(pt(12.0, 14.5));
                    b.move_to(pt(12.0, 17.5));
                    b.line_to(pt(12.0, 18.5));
                }
                StrokeIcon::TypeEpic => {
                    // Lightning bolt (§1.3)
                    b.move_to(pt(13.0, 2.0));
                    b.line_to(pt(4.0, 14.0));
                    b.line_to(pt(11.0, 14.0));
                    b.line_to(pt(10.0, 22.0));
                    b.line_to(pt(19.0, 10.0));
                    b.line_to(pt(12.0, 10.0));
                    b.close();
                }
                StrokeIcon::TypeStory => {
                    // Bookmark (§1.3)
                    b.move_to(pt(6.0, 3.0));
                    b.line_to(pt(18.0, 3.0));
                    b.line_to(pt(18.0, 21.0));
                    b.line_to(pt(12.0, 17.0));
                    b.line_to(pt(6.0, 21.0));
                    b.close();
                }
                StrokeIcon::TypeTask => {
                    // Checked square (§1.3)
                    b.move_to(pt(4.0, 4.0));
                    b.line_to(pt(20.0, 4.0));
                    b.line_to(pt(20.0, 20.0));
                    b.line_to(pt(4.0, 20.0));
                    b.close();
                    b.move_to(pt(8.0, 12.0));
                    b.line_to(pt(11.0, 15.0));
                    b.line_to(pt(16.0, 9.0));
                }
                StrokeIcon::TypeBug => {
                    // Circle with exclamation mark (§1.3)
                    b.move_to(pt(12.0, 3.0));
                    b.line_to(pt(18.3, 5.7));
                    b.line_to(pt(21.0, 12.0));
                    b.line_to(pt(18.3, 18.3));
                    b.line_to(pt(12.0, 21.0));
                    b.line_to(pt(5.7, 18.3));
                    b.line_to(pt(3.0, 12.0));
                    b.line_to(pt(5.7, 5.7));
                    b.close();
                    b.move_to(pt(12.0, 8.0));
                    b.line_to(pt(12.0, 13.0));
                    b.move_to(pt(12.0, 16.0));
                    b.line_to(pt(12.0, 17.2));
                }
                StrokeIcon::TypeSubtask => {
                    // Plain square (§1.3)
                    b.move_to(pt(6.0, 6.0));
                    b.line_to(pt(18.0, 6.0));
                    b.line_to(pt(18.0, 18.0));
                    b.line_to(pt(6.0, 18.0));
                    b.close();
                }
                StrokeIcon::PrioHighest => {
                    // Double chevron up (§1.3)
                    b.move_to(pt(6.0, 12.0));
                    b.line_to(pt(12.0, 6.0));
                    b.line_to(pt(18.0, 12.0));
                    b.move_to(pt(6.0, 18.0));
                    b.line_to(pt(12.0, 12.0));
                    b.line_to(pt(18.0, 18.0));
                }
                StrokeIcon::PrioHigh => {
                    // Chevron up (§1.3)
                    b.move_to(pt(6.0, 15.0));
                    b.line_to(pt(12.0, 9.0));
                    b.line_to(pt(18.0, 15.0));
                }
                StrokeIcon::PrioMedium => {
                    // Equals (§1.3)
                    b.move_to(pt(5.0, 9.5));
                    b.line_to(pt(19.0, 9.5));
                    b.move_to(pt(5.0, 14.5));
                    b.line_to(pt(19.0, 14.5));
                }
                StrokeIcon::PrioLow => {
                    // Chevron down (§1.3)
                    b.move_to(pt(6.0, 9.0));
                    b.line_to(pt(12.0, 15.0));
                    b.line_to(pt(18.0, 9.0));
                }
                StrokeIcon::Menu => {
                    b.move_to(pt(4.0, 6.0));
                    b.line_to(pt(20.0, 6.0));
                    b.move_to(pt(4.0, 12.0));
                    b.line_to(pt(20.0, 12.0));
                    b.move_to(pt(4.0, 18.0));
                    b.line_to(pt(20.0, 18.0));
                }
                StrokeIcon::Check => {
                    b.move_to(pt(5.0, 12.5));
                    b.line_to(pt(10.0, 17.5));
                    b.line_to(pt(19.0, 6.5));
                }
                StrokeIcon::Cross => {
                    b.move_to(pt(6.0, 6.0));
                    b.line_to(pt(18.0, 18.0));
                    b.move_to(pt(18.0, 6.0));
                    b.line_to(pt(6.0, 18.0));
                }
            }

            if let Ok(path) = b.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(size))
    .h(px(size))
    .flex_shrink_0()
    .into_any_element()
}

pub fn issue_type_icon(type_name: &str, subtask: bool, size: f32, dark: bool) -> AnyElement {
    let icon = if subtask {
        StrokeIcon::TypeSubtask
    } else {
        match type_name.to_ascii_lowercase().as_str() {
            "epic" => StrokeIcon::TypeEpic,
            "story" => StrokeIcon::TypeStory,
            "task" => StrokeIcon::TypeTask,
            "bug" => StrokeIcon::TypeBug,
            _ => StrokeIcon::TypeSubtask,
        }
    };
    stroke_icon(icon, size, issue_type_color(type_name, subtask, dark))
}

pub fn priority_icon(priority_name: &str, size: f32, dark: bool) -> AnyElement {
    let icon = match priority_name.to_ascii_lowercase().as_str() {
        "highest" | "blocker" | "critical" => StrokeIcon::PrioHighest,
        "high" | "major" => StrokeIcon::PrioHigh,
        "medium" => StrokeIcon::PrioMedium,
        _ => StrokeIcon::PrioLow,
    };
    stroke_icon(icon, size, priority_color(priority_name, dark))
}
