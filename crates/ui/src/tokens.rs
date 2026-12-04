//! Workspace UI design tokens, semantic maps, and data-derived copy formatters
//! (docs/design/2026-12-04-workspace-ui-design.md §1 & §3).

use chrono::{DateTime, Utc};
use gpui::{Hsla, Rgba, rgb, rgba};
use rusty_jira_domain::*;

/// Exact colour tokens from Workspace UI Design Spec §1.1 (dark-first with light fallback).
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg_window: Rgba,
    pub bg_chrome: Rgba,
    pub bg_list: Rgba,
    pub bg_inspector: Rgba,
    pub bg_graph: Rgba,
    pub bg_graph_dot: Rgba,
    pub bg_raised: Rgba,
    pub bg_input: Rgba,
    pub bg_selected: Rgba,
    pub bg_hover: Rgba,
    pub bg_tab_bar: Rgba,
    pub bg_status_bar: Rgba,
    pub bg_kbd: Rgba,
    pub border: Rgba,
    pub border_row: Rgba,
    pub border_control: Rgba,
    pub text_primary: Rgba,
    pub text_strong: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub text_caption: Rgba,
    pub accent: Rgba,
    pub accent_on: Rgba,
    pub warning: Rgba,
    pub warning_text: Rgba,
    pub warning_bg: Rgba,
    pub warning_border: Rgba,
    pub success: Rgba,
    pub success_text: Rgba,
    pub success_bg: Rgba,
    pub info: Rgba,
    pub info_text: Rgba,
    pub info_bg: Rgba,
    pub danger: Rgba,
    pub match_bg: Rgba,
    pub match_text: Rgba,
    pub overlay_backdrop: Hsla,
    pub graph_tree_line: Rgba,
    pub epic_bg: Rgba,
    pub epic_border: Rgba,
    pub epic_text: Rgba,
}

impl Palette {
    /// Exact dark-theme tokens from §1.1.
    pub fn dark() -> Self {
        Self {
            bg_window: rgb(0x0F1012),
            bg_chrome: rgb(0x121316),
            bg_list: rgb(0x15171A),
            bg_inspector: rgb(0x131417),
            bg_graph: rgb(0x111214),
            bg_graph_dot: rgb(0x23262B),
            bg_raised: rgb(0x16181B),
            bg_input: rgb(0x17191C),
            bg_selected: rgb(0x20242A),
            bg_hover: rgb(0x1C1F23),
            bg_tab_bar: rgb(0x101113),
            bg_status_bar: rgb(0x101113),
            bg_kbd: rgb(0x181A1D),
            border: rgb(0x24272C),
            border_row: rgb(0x1E2125),
            border_control: rgb(0x2A2E34),
            text_primary: rgb(0xE6E7E9),
            text_strong: rgb(0xF4F5F6),
            text_secondary: rgb(0xC5CAD0),
            text_muted: rgb(0x9AA1A9),
            text_caption: rgb(0x8A9199),
            accent: rgb(0xF08A4B),
            accent_on: rgb(0x1A0E06),
            warning: rgb(0xF0954A),
            warning_text: rgb(0xF6C08F),
            warning_bg: rgb(0x33240F),
            warning_border: rgb(0x4A3A22),
            success: rgb(0x4CB57A),
            success_text: rgb(0x8FD8AE),
            success_bg: rgb(0x16291F),
            info: rgb(0x5A9BF6),
            info_text: rgb(0x9EC5FF),
            info_bg: rgb(0x17243A),
            danger: rgb(0xF06A5A),
            match_bg: rgb(0x4A2E19),
            match_text: rgb(0xFFD2B0),
            overlay_backdrop: Hsla::from(rgba(0x0607089E)),
            graph_tree_line: rgb(0x4A5059),
            epic_bg: rgb(0x1E1828),
            epic_border: rgb(0x4B3A66),
            epic_text: rgb(0xD9B8FA),
        }
    }

    /// Companion light theme preserving the same rust accent and contrast ratios.
    pub fn light() -> Self {
        Self {
            bg_window: rgb(0xF6F7F9),
            bg_chrome: rgb(0xEFF1F4),
            bg_list: rgb(0xFFFFFF),
            bg_inspector: rgb(0xFAFAFB),
            bg_graph: rgb(0xF4F5F7),
            bg_graph_dot: rgb(0xD4D8DF),
            bg_raised: rgb(0xF2F4F7),
            bg_input: rgb(0xFFFFFF),
            bg_selected: rgb(0xE9EDF3),
            bg_hover: rgb(0xF1F3F6),
            bg_tab_bar: rgb(0xEBEEF2),
            bg_status_bar: rgb(0xEBEEF2),
            bg_kbd: rgb(0xE6E9EE),
            border: rgb(0xD8DCE3),
            border_row: rgb(0xE7EAEF),
            border_control: rgb(0xC7CDD7),
            text_primary: rgb(0x1B1F24),
            text_strong: rgb(0x0D1014),
            text_secondary: rgb(0x3B434E),
            text_muted: rgb(0x57606A),
            text_caption: rgb(0x636C76),
            accent: rgb(0xD96B27),
            accent_on: rgb(0xFFFFFF),
            warning: rgb(0xC96C1D),
            warning_text: rgb(0x8C450A),
            warning_bg: rgb(0xFDF1E3),
            warning_border: rgb(0xE8C29B),
            success: rgb(0x2B8A56),
            success_text: rgb(0x1B633C),
            success_bg: rgb(0xE6F5EC),
            info: rgb(0x286AD4),
            info_text: rgb(0x1C4E9E),
            info_bg: rgb(0xE7F0FD),
            danger: rgb(0xCF3B2E),
            match_bg: rgb(0xFCE5CF),
            match_text: rgb(0x6A3007),
            overlay_backdrop: Hsla::from(rgba(0x0F121866)),
            graph_tree_line: rgb(0x9AA2AE),
            epic_bg: rgb(0xF3EEFB),
            epic_border: rgb(0xC7B2E8),
            epic_text: rgb(0x6941B0),
        }
    }

    pub fn for_mode(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PillColors {
    pub dot: Rgba,
    pub text: Rgba,
    pub bg: Rgba,
}

/// §1.2 Semantic map for StatusCategory (status colour follows category; label is actual status name).
pub fn status_pill_colors(category: StatusCategory, dark: bool) -> PillColors {
    if dark {
        match category {
            StatusCategory::ToDo | StatusCategory::Unknown => PillColors {
                dot: rgb(0x8B949E),
                text: rgb(0xC9CED4),
                bg: rgb(0x23262B),
            },
            StatusCategory::InProgress => PillColors {
                dot: rgb(0x5A9BF6),
                text: rgb(0x9EC5FF),
                bg: rgb(0x17243A),
            },
            StatusCategory::Done => PillColors {
                dot: rgb(0x4CB57A),
                text: rgb(0x8FD8AE),
                bg: rgb(0x16291F),
            },
        }
    } else {
        match category {
            StatusCategory::ToDo | StatusCategory::Unknown => PillColors {
                dot: rgb(0x6E7781),
                text: rgb(0x424A53),
                bg: rgb(0xEAEEF2),
            },
            StatusCategory::InProgress => PillColors {
                dot: rgb(0x286AD4),
                text: rgb(0x1C4E9E),
                bg: rgb(0xE7F0FD),
            },
            StatusCategory::Done => PillColors {
                dot: rgb(0x2B8A56),
                text: rgb(0x1B633C),
                bg: rgb(0xE6F5EC),
            },
        }
    }
}

/// §1.2 Semantic map for ProjectVersion state.
pub fn version_state_colors(state: VersionState, dark: bool) -> PillColors {
    if dark {
        match state {
            VersionState::Unreleased => PillColors {
                dot: rgb(0x5A9BF6),
                text: rgb(0x9EC5FF),
                bg: rgb(0x17243A),
            },
            VersionState::Overdue => PillColors {
                dot: rgb(0xF0954A),
                text: rgb(0xF6C08F),
                bg: rgb(0x33240F),
            },
            VersionState::Released => PillColors {
                dot: rgb(0x4CB57A),
                text: rgb(0x8FD8AE),
                bg: rgb(0x16291F),
            },
            VersionState::Archived => PillColors {
                dot: rgb(0x8B949E),
                text: rgb(0xC9CED4),
                bg: rgb(0x23262B),
            },
        }
    } else {
        match state {
            VersionState::Unreleased => PillColors {
                dot: rgb(0x286AD4),
                text: rgb(0x1C4E9E),
                bg: rgb(0xE7F0FD),
            },
            VersionState::Overdue => PillColors {
                dot: rgb(0xC96C1D),
                text: rgb(0x8C450A),
                bg: rgb(0xFDF1E3),
            },
            VersionState::Released => PillColors {
                dot: rgb(0x2B8A56),
                text: rgb(0x1B633C),
                bg: rgb(0xE6F5EC),
            },
            VersionState::Archived => PillColors {
                dot: rgb(0x6E7781),
                text: rgb(0x424A53),
                bg: rgb(0xEAEEF2),
            },
        }
    }
}

/// §1.2 Semantic colour for issue type.
pub fn issue_type_color(type_name: &str, subtask: bool) -> Rgba {
    if subtask {
        return rgb(0x8B949E);
    }
    match type_name.to_ascii_lowercase().as_str() {
        "epic" => rgb(0xB48EF0),
        "story" => rgb(0x4CB57A),
        "task" => rgb(0x5A9BF6),
        "bug" => rgb(0xF06A5A),
        _ => rgb(0x8B949E),
    }
}

/// §1.2 Semantic colour for priority.
pub fn priority_color(priority_name: &str) -> Rgba {
    match priority_name.to_ascii_lowercase().as_str() {
        "highest" | "blocker" | "critical" => rgb(0xF06A5A),
        "high" | "major" => rgb(0xF0954A),
        "medium" => rgb(0xD9B24A),
        _ => rgb(0x6EA8FE),
    }
}

/// Deterministic project initial tile colours (warm rust, slate blue, forest green, plum).
pub fn project_tile_colors(key: &str) -> (Rgba, Rgba) {
    let hash = key.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as usize)
    });
    match hash % 4 {
        0 => (rgb(0x3A2A1E), rgb(0xF3B48A)),
        1 => (rgb(0x1D2B3F), rgb(0x9EC5FF)),
        2 => (rgb(0x1E2E25), rgb(0x8FD8AE)),
        _ => (rgb(0x2E2240), rgb(0xD9B8FA)),
    }
}

/// Deterministic avatar pill background for assignee/user display names.
pub fn user_avatar_bg(name: &str) -> Rgba {
    let hash = name.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(33).wrapping_add(b as usize)
    });
    match hash % 4 {
        0 => rgb(0x2B3A55),
        1 => rgb(0x2D4236),
        2 => rgb(0x3B2D4D),
        _ => rgb(0x4A3524),
    }
}

pub fn user_initials(name: &str) -> String {
    let mut parts = name.split_whitespace();
    let first = parts.next().and_then(|s| s.chars().next());
    let second = parts.next().and_then(|s| s.chars().next());
    match (first, second) {
        (Some(a), Some(b)) => format!("{}{}", a.to_ascii_uppercase(), b.to_ascii_uppercase()),
        (Some(a), None) => a.to_ascii_uppercase().to_string(),
        _ => "?".to_owned(),
    }
}

/// §3 Relative age copy:
/// under 1m `now`; under 1h `{m}m`; under 1d `{h}h`; under 7d `{d}d`; under 8w `{w}w`; else `{d} {Mon}`.
pub fn format_relative_age(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - ts).num_seconds().max(0);
    if secs < 60 {
        "now".to_owned()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else if secs < 7 * 86_400 {
        format!("{}d", secs / 86_400)
    } else if secs < 56 * 86_400 {
        format!("{}w", secs / (7 * 86_400))
    } else {
        ts.format("%-d %b").to_string()
    }
}

/// §3 Loaded-results summary copy.
pub fn format_loaded_summary(loaded: usize, total_approx: Option<u32>, has_more: bool) -> String {
    if let Some(total) = total_approx {
        format!("{loaded} of {total} loaded")
    } else if has_more {
        format!("{loaded} loaded · more on server")
    } else {
        format!("{loaded} loaded · all results")
    }
}

/// §3 Freshness copy for Inspector & overlays.
pub fn format_freshness(
    source: DataSource,
    fetched_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> String {
    match source {
        DataSource::LiveServer => format!("Fresh from server · {}", fetched_at.format("%H:%M")),
        DataSource::LocalCache => format!("Cached · {} old", format_relative_age(fetched_at, now)),
        DataSource::DemoSeed => "Demo data".to_owned(),
    }
}

/// §3 Per-project index state copy.
pub fn format_project_index_state(key: &ProjectKey, state: ProjectIndexState) -> String {
    match state {
        ProjectIndexState::Complete => format!("{key} full"),
        ProjectIndexState::CommentsPartial => format!("{key} comments partial"),
        ProjectIndexState::SyncFailed => format!("{key} sync failed"),
    }
}

pub fn format_cache_policy(policy: CachePolicy) -> &'static str {
    match policy {
        CachePolicy::Disabled => "Disabled",
        CachePolicy::MetadataOnly => "Metadata only",
        CachePolicy::FullSelectedProjects => "Full content · selected projects",
    }
}

pub fn host_from_url(base_url: &str) -> String {
    base_url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn relative_age_matches_spec_rules() {
        let now = Utc::now();
        assert_eq!(format_relative_age(now - Duration::seconds(20), now), "now");
        assert_eq!(format_relative_age(now - Duration::minutes(12), now), "12m");
        assert_eq!(format_relative_age(now - Duration::hours(3), now), "3h");
        assert_eq!(format_relative_age(now - Duration::days(4), now), "4d");
        assert_eq!(format_relative_age(now - Duration::days(21), now), "3w");
    }

    #[test]
    fn loaded_summary_matches_spec_rules() {
        assert_eq!(
            format_loaded_summary(50, None, true),
            "50 loaded · more on server"
        );
        assert_eq!(
            format_loaded_summary(12, None, false),
            "12 loaded · all results"
        );
        assert_eq!(
            format_loaded_summary(50, Some(128), true),
            "50 of 128 loaded"
        );
    }
}
