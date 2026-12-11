//! Workspace UI design tokens, semantic maps, and data-derived copy formatters
//! (docs/design/2026-12-04-workspace-ui-design.md §1 & §3).

use chrono::{DateTime, FixedOffset, Local, NaiveDate, Offset, TimeZone, Utc};
use gpui::{Hsla, Rgba, rgb, rgba};
use rusty_jira_domain::*;

/// Colour tokens from Workspace UI Design Spec §1.1 (dark) and §1.2 (light).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Whether these are the dark-theme tokens; selects the matching semantic maps (§1.3).
    pub dark: bool,
    pub bg_window: Rgba,
    pub bg_chrome: Rgba,
    pub bg_list: Rgba,
    /// Every other row of a long list, by how strongly Settings › Appearance stripes them.
    pub bg_list_alt_subtle: Rgba,
    pub bg_list_alt_strong: Rgba,
    /// A row new to its list, and the marker on it.
    pub bg_new: Rgba,
    pub new_text: Rgba,
    /// A row someone else changed since it was opened, and the marker on it.
    pub bg_updated: Rgba,
    pub updated_text: Rgba,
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
            dark: true,
            bg_window: rgb(0x0F1012),
            bg_chrome: rgb(0x121316),
            bg_list: rgb(0x15171A),
            bg_list_alt_subtle: rgb(0x111316),
            bg_list_alt_strong: rgb(0x0C0D10),
            bg_new: rgb(0x0A1E20),
            new_text: rgb(0x5CC8D0),
            bg_updated: rgb(0x221C0A),
            updated_text: rgb(0xE0BC4C),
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

    /// Light-theme tokens from §1.2: the same roles as §1.1, tuned so every rendered text pair
    /// reaches 4.5:1 and every meaningful graphic 3:1. The rust accent is a deeper shade so it
    /// works as issue-key text on `bg.selected` and under white button labels.
    pub fn light() -> Self {
        Self {
            dark: false,
            bg_window: rgb(0xF6F7F9),
            bg_chrome: rgb(0xEFF1F4),
            bg_list: rgb(0xFFFFFF),
            bg_list_alt_subtle: rgb(0xFAFBFC),
            bg_list_alt_strong: rgb(0xF5F7F9),
            bg_new: rgb(0xE2F8FC),
            new_text: rgb(0x0B6670),
            bg_updated: rgb(0xFEFAD9),
            updated_text: rgb(0x6F5500),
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
            accent: rgb(0xAD4E1A),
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
            danger: rgb(0xBA2E22),
            match_bg: rgb(0xFCE5CF),
            match_text: rgb(0x6A3007),
            overlay_backdrop: Hsla::from(rgba(0x0F121866)),
            graph_tree_line: rgb(0x808894),
            epic_bg: rgb(0xF3EEFB),
            epic_border: rgb(0xC7B2E8),
            epic_text: rgb(0x6941B0),
        }
    }

    pub fn for_mode(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }
}

/// The background of the row at `position`, from the top of its list. A selected row always
/// looks selected, and any other row with a `tint` is drawn in it. With stripes on, other rows alternate between `bg.list` and the stripe in every
/// list, so stripes look the same whatever the list sits on; with them off, a row keeps
/// `plain`, its list's own background.
pub fn row_background(
    position: usize,
    selected: bool,
    tint: Option<Rgba>,
    plain: Rgba,
    stripes: ZebraStripes,
    pal: &Palette,
) -> Rgba {
    if let (false, Some(tint)) = (selected, tint) {
        return tint;
    }
    let stripe = match stripes {
        _ if selected => return pal.bg_selected,
        ZebraStripes::Off => return plain,
        ZebraStripes::Subtle => pal.bg_list_alt_subtle,
        ZebraStripes::Strong => pal.bg_list_alt_strong,
    };
    if position % 2 == 1 {
        stripe
    } else {
        pal.bg_list
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PillColors {
    pub dot: Rgba,
    pub text: Rgba,
    pub bg: Rgba,
}

/// §1.3 Semantic map for StatusCategory (status colour follows category; label is actual status name).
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

/// §1.3 Semantic map for ProjectVersion state.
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

/// §1.3 Semantic colour for issue type (stroke icons, 3:1 on list, inspector and card surfaces).
pub fn issue_type_color(type_name: &str, subtask: bool, dark: bool) -> Rgba {
    let kind = if subtask {
        "sub-task".to_owned()
    } else {
        type_name.to_ascii_lowercase()
    };
    match (kind.as_str(), dark) {
        ("epic", true) => rgb(0xB48EF0),
        ("story", true) => rgb(0x4CB57A),
        ("task", true) => rgb(0x5A9BF6),
        ("bug", true) => rgb(0xF06A5A),
        (_, true) => rgb(0x8B949E),
        ("epic", false) => rgb(0x8250DF),
        ("story", false) => rgb(0x2B8A56),
        ("task", false) => rgb(0x286AD4),
        ("bug", false) => rgb(0xBA2E22),
        (_, false) => rgb(0x6E7781),
    }
}

/// §1.3 Semantic colour for priority (stroke icons, 3:1 on list, inspector and card surfaces).
pub fn priority_color(priority_name: &str, dark: bool) -> Rgba {
    let level = match priority_name.to_ascii_lowercase().as_str() {
        "highest" | "blocker" | "critical" => 0,
        "high" | "major" => 1,
        "medium" => 2,
        _ => 3,
    };
    match (level, dark) {
        (0, true) => rgb(0xF06A5A),
        (1, true) => rgb(0xF0954A),
        (2, true) => rgb(0xD9B24A),
        (_, true) => rgb(0x6EA8FE),
        (0, false) => rgb(0xBA2E22),
        (1, false) => rgb(0xC96C1D),
        (2, false) => rgb(0x9A6700),
        (_, false) => rgb(0x3B78E7),
    }
}

/// Deterministic project initial tile colours (warm rust, slate blue, forest green, plum),
/// returned as `(background, initial)`.
pub fn project_tile_colors(key: &str, dark: bool) -> (Rgba, Rgba) {
    let hash = key.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as usize)
    });
    match (hash % 4, dark) {
        (0, true) => (rgb(0x3A2A1E), rgb(0xF3B48A)),
        (1, true) => (rgb(0x1D2B3F), rgb(0x9EC5FF)),
        (2, true) => (rgb(0x1E2E25), rgb(0x8FD8AE)),
        (_, true) => (rgb(0x2E2240), rgb(0xD9B8FA)),
        (0, false) => (rgb(0xFBE3D3), rgb(0x8A3A0E)),
        (1, false) => (rgb(0xDDE9FC), rgb(0x1C4E9E)),
        (2, false) => (rgb(0xDDF2E5), rgb(0x1B633C)),
        (_, false) => (rgb(0xEDE3FA), rgb(0x5B2E9E)),
    }
}

/// Deterministic avatar background for user display names; initials use `text.primary` or
/// `text.strong` on it.
pub fn user_avatar_bg(name: &str, dark: bool) -> Rgba {
    let hash = name.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(33).wrapping_add(b as usize)
    });
    match (hash % 4, dark) {
        (0, true) => rgb(0x2B3A55),
        (1, true) => rgb(0x2D4236),
        (2, true) => rgb(0x3B2D4D),
        (_, true) => rgb(0x4A3524),
        (0, false) => rgb(0xD6E2F5),
        (1, false) => rgb(0xD5EBDD),
        (2, false) => rgb(0xE4D9F3),
        (_, false) => rgb(0xF3DDCB),
    }
}

/// Text colour for inline `code` spans in rendered ADF, drawn on `bg.hover`.
pub fn code_text_color(dark: bool) -> Rgba {
    if dark { rgb(0xE9C9A8) } else { rgb(0x8A3A0E) }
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

/// The system's offset from UTC at `at`. It is taken for that instant, so a time on the other
/// side of a daylight saving change is shown with the offset in force then.
pub fn local_offset(at: DateTime<Utc>) -> FixedOffset {
    Local.offset_from_utc_datetime(&at.naive_utc()).fix()
}

/// The time of day of `ts` at `offset`, as `HH:MM`.
pub fn format_clock_time(ts: DateTime<Utc>, offset: FixedOffset) -> String {
    ts.with_timezone(&offset).format("%H:%M").to_string()
}

/// The calendar date of `ts` at `offset`.
pub fn local_date(ts: DateTime<Utc>, offset: FixedOffset) -> NaiveDate {
    ts.with_timezone(&offset).date_naive()
}

/// §3 Relative age copy:
/// under 1m `now`; under 1h `{m}m`; under 1d `{h}h`; under 7d `{d}d`; under 8w `{w}w`; else `{d} {Mon}`.
/// An older date is the one in the system's time zone. An unknown time is `–`.
pub fn format_relative_age(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    format_relative_age_at(ts, now, local_offset(ts))
}

/// [`format_relative_age`], with an older date taken at `offset`.
pub fn format_relative_age_at(
    ts: DateTime<Utc>,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> String {
    if ts == UNKNOWN_TIME {
        return "–".to_owned();
    }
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
        ts.with_timezone(&offset).format("%-d %b").to_string()
    }
}

/// When an issue last changed, as the inspector says it: `Updated 3h ago`, or that the time is
/// unknown.
pub fn format_updated_ago(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if ts == UNKNOWN_TIME {
        return "Update time unknown".to_owned();
    }
    format!("Updated {} ago", format_relative_age(ts, now))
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
/// The fetch time is shown in the system's time zone.
pub fn format_freshness(
    source: DataSource,
    fetched_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> String {
    format_freshness_at(source, fetched_at, now, local_offset(fetched_at))
}

/// [`format_freshness`], with the fetch time shown at `offset`.
pub fn format_freshness_at(
    source: DataSource,
    fetched_at: DateTime<Utc>,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> String {
    match source {
        DataSource::LiveServer => format!(
            "Fresh from server · {}",
            format_clock_time(fetched_at, offset)
        ),
        DataSource::LocalCache => format!(
            "Cached · {} old",
            format_relative_age_at(fetched_at, now, offset)
        ),
        DataSource::DemoSeed => "Demo data".to_owned(),
        DataSource::Mixed => format!(
            "Partly cached · oldest {} old",
            format_relative_age(fetched_at, now)
        ),
    }
}

/// What an issue list says about where its rows came from, when not all of them were just
/// read from Jira (or the demo data); `None` when they were.
pub fn list_source_note(source: DataSource) -> Option<&'static str> {
    match source {
        DataSource::LiveServer | DataSource::DemoSeed => None,
        DataSource::LocalCache => Some("From this device's cache; may be out of date"),
        DataSource::Mixed => Some("Partly from this device's cache; may be out of date"),
    }
}

/// What Releases or Hierarchy says when it holds only the first `count` of a project's issues.
pub fn incomplete_snapshot_note(count: usize) -> String {
    format!("Showing the first {count} issues only: the project has more than were read.")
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
pub(crate) mod tests {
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

    /// A time Jira did not give, or that could not be read, is shown as unknown rather than
    /// as a date in 1970 (#24).
    #[test]
    fn an_unknown_time_has_no_age() {
        let now = Utc::now();
        assert_eq!(format_relative_age(UNKNOWN_TIME, now), "–");
        let offset = FixedOffset::east_opt(0).expect("offset");
        assert_eq!(format_relative_age_at(UNKNOWN_TIME, now, offset), "–");
        assert_eq!(format_updated_ago(UNKNOWN_TIME, now), "Update time unknown");
        assert_eq!(
            format_updated_ago(now - Duration::hours(3), now),
            "Updated 3h ago"
        );
    }

    fn at(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn hours(h: i32) -> FixedOffset {
        FixedOffset::east_opt(h * 3600).unwrap()
    }

    #[test]
    fn a_utc_time_is_shown_at_the_local_offset() {
        let midnight = at("2026-12-07T00:00:00Z");
        assert_eq!(format_clock_time(midnight, hours(10)), "10:00");
        assert_eq!(format_clock_time(midnight, hours(-5)), "19:00");
        assert_eq!(
            format_freshness_at(DataSource::LiveServer, midnight, midnight, hours(10)),
            "Fresh from server · 10:00"
        );
    }

    #[test]
    fn an_older_age_names_the_local_date() {
        let evening = at("2026-10-01T20:00:00Z");
        let now = at("2026-12-07T00:00:00Z");
        assert_eq!(format_relative_age_at(evening, now, hours(10)), "2 Oct");
        assert_eq!(format_relative_age_at(evening, now, hours(0)), "1 Oct");
        assert_eq!(
            format_freshness_at(DataSource::LocalCache, evening, now, hours(10)),
            "Cached · 2 Oct old"
        );
    }

    #[test]
    fn the_local_date_of_an_instant_follows_the_offset() {
        let evening = at("2026-12-06T20:00:00Z");
        assert_eq!(
            local_date(evening, hours(10)),
            NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()
        );
        assert_eq!(
            local_date(evening, hours(0)),
            NaiveDate::from_ymd_opt(2026, 12, 6).unwrap()
        );
    }

    #[test]
    fn a_list_says_when_its_rows_came_from_the_cache() {
        assert_eq!(list_source_note(DataSource::LiveServer), None);
        assert_eq!(list_source_note(DataSource::DemoSeed), None);
        let cached = list_source_note(DataSource::LocalCache).unwrap_or_default();
        assert!(cached.contains("cache"), "{cached}");
        let mixed = list_source_note(DataSource::Mixed).unwrap_or_default();
        assert!(
            mixed.contains("Partly") && mixed.contains("cache"),
            "{mixed}"
        );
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

    /// WCAG 2.x relative luminance of an opaque sRGB colour.
    fn relative_luminance(colour: Rgba) -> f32 {
        let linear = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(colour.r) + 0.7152 * linear(colour.g) + 0.0722 * linear(colour.b)
    }

    /// WCAG 2.x contrast ratio between two opaque colours, from 1.0 to 21.0.
    pub(crate) fn contrast_ratio(a: Rgba, b: Rgba) -> f32 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn contrast_ratio_matches_wcag_reference_values() {
        assert!((contrast_ratio(rgb(0x000000), rgb(0xFFFFFF)) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(rgb(0x777777), rgb(0xFFFFFF)) - 4.48).abs() < 0.01);
        assert!((contrast_ratio(rgb(0xFFFFFF), rgb(0xFFFFFF)) - 1.0).abs() < 0.001);
    }

    /// WCAG 1.4.3 minimum for normal-size text. Only the 21 px issue summary counts as large
    /// text, and it uses `text.strong`, which clears 4.5:1 anyway, so one minimum covers all.
    const TEXT: f32 = 4.5;
    /// WCAG 1.4.11 minimum for meaningful graphics: status dots, icons, focus ring, selection bar.
    const GRAPHIC: f32 = 3.0;

    /// A foreground drawn on a background in the running UI, with the minimum it must reach.
    struct Pair {
        name: String,
        fg: Rgba,
        bg: Rgba,
        min: f32,
    }

    fn pair(name: impl Into<String>, fg: Rgba, bg: Rgba, min: f32) -> Pair {
        Pair {
            name: name.into(),
            fg,
            bg,
            min,
        }
    }

    /// Surfaces that carry body text: panes, chrome, raised cards, inputs and row states.
    fn text_surfaces(p: &Palette) -> [(&'static str, Rgba); 13] {
        [
            ("bg.chrome", p.bg_chrome),
            ("bg.list", p.bg_list),
            ("bg.list.alt.subtle", p.bg_list_alt_subtle),
            ("bg.list.alt.strong", p.bg_list_alt_strong),
            ("bg.new", p.bg_new),
            ("bg.updated", p.bg_updated),
            ("bg.inspector", p.bg_inspector),
            ("bg.raised", p.bg_raised),
            ("bg.input", p.bg_input),
            ("bg.selected", p.bg_selected),
            ("bg.hover", p.bg_hover),
            ("bg.tab_bar", p.bg_tab_bar),
            ("bg.status_bar", p.bg_status_bar),
        ]
    }

    /// Surfaces an issue-type or priority icon is drawn on (list rows, inspector, cards).
    fn icon_surfaces(p: &Palette) -> [(&'static str, Rgba); 9] {
        [
            ("bg.list", p.bg_list),
            ("bg.list.alt.subtle", p.bg_list_alt_subtle),
            ("bg.list.alt.strong", p.bg_list_alt_strong),
            ("bg.new", p.bg_new),
            ("bg.updated", p.bg_updated),
            ("bg.selected", p.bg_selected),
            ("bg.inspector", p.bg_inspector),
            ("bg.raised", p.bg_raised),
            ("bg.chrome", p.bg_chrome),
        ]
    }

    /// Palette token pairs that are actually rendered together (§1.1, §1.2).
    fn token_pairs(p: &Palette) -> Vec<Pair> {
        let mut pairs = Vec::new();
        for (surface, bg) in text_surfaces(p) {
            for (token, fg) in [
                ("text.primary", p.text_primary),
                ("text.strong", p.text_strong),
                ("text.secondary", p.text_secondary),
                ("text.muted", p.text_muted),
                ("text.caption", p.text_caption),
            ] {
                pairs.push(pair(format!("{token} on {surface}"), fg, bg, TEXT));
            }
        }
        // Issue keys, links and the active pane title are drawn in the accent at 12–13 px.
        for (surface, bg) in [
            ("bg.list", p.bg_list),
            ("bg.list.alt.subtle", p.bg_list_alt_subtle),
            ("bg.list.alt.strong", p.bg_list_alt_strong),
            ("bg.selected", p.bg_selected),
            ("bg.inspector", p.bg_inspector),
            ("bg.raised", p.bg_raised),
            ("bg.input", p.bg_input),
        ] {
            pairs.push(pair(
                format!("accent text on {surface}"),
                p.accent,
                bg,
                TEXT,
            ));
            // Selection bar, focus ring and selected outlines.
            pairs.push(pair(
                format!("accent ring on {surface}"),
                p.accent,
                bg,
                GRAPHIC,
            ));
        }
        // The NEW and UPDATED markers, also on rows that are selected or not tinted.
        for (token, fg, tint) in [
            ("new.text", p.new_text, p.bg_new),
            ("updated.text", p.updated_text, p.bg_updated),
        ] {
            for (surface, bg) in [
                ("its tint", tint),
                ("bg.list", p.bg_list),
                ("bg.list.alt.subtle", p.bg_list_alt_subtle),
                ("bg.list.alt.strong", p.bg_list_alt_strong),
                ("bg.selected", p.bg_selected),
            ] {
                pairs.push(pair(format!("{token} on {surface}"), fg, bg, TEXT));
            }
        }
        pairs.push(pair("accent.on on accent", p.accent_on, p.accent, TEXT));
        pairs.push(pair(
            "text.secondary on bg.kbd",
            p.text_secondary,
            p.bg_kbd,
            TEXT,
        ));
        // Status bar, settings coverage, release timing and inline messages.
        for (surface, bg) in [
            ("bg.status_bar", p.bg_status_bar),
            ("bg.list", p.bg_list),
            ("bg.list.alt.subtle", p.bg_list_alt_subtle),
            ("bg.list.alt.strong", p.bg_list_alt_strong),
            ("bg.selected", p.bg_selected),
            ("bg.inspector", p.bg_inspector),
            ("bg.raised", p.bg_raised),
            ("bg.input", p.bg_input),
        ] {
            for (token, fg) in [
                ("info.text", p.info_text),
                ("success.text", p.success_text),
                ("warning.text", p.warning_text),
                ("danger", p.danger),
            ] {
                pairs.push(pair(format!("{token} on {surface}"), fg, bg, TEXT));
            }
            for (token, fg) in [
                ("success", p.success),
                ("info", p.info),
                ("warning", p.warning),
                ("danger", p.danger),
            ] {
                pairs.push(pair(format!("{token} dot on {surface}"), fg, bg, GRAPHIC));
            }
        }
        pairs.push(pair(
            "warning.text on warning.bg",
            p.warning_text,
            p.warning_bg,
            TEXT,
        ));
        pairs.push(pair(
            "success.text on success.bg",
            p.success_text,
            p.success_bg,
            TEXT,
        ));
        pairs.push(pair("info.text on info.bg", p.info_text, p.info_bg, TEXT));
        pairs.push(pair(
            "match.text on match.bg",
            p.match_text,
            p.match_bg,
            TEXT,
        ));
        pairs.push(pair("epic.text on epic.bg", p.epic_text, p.epic_bg, TEXT));
        // Hierarchy graph: structure lines and blocking arrows.
        pairs.push(pair(
            "graph tree line on bg.graph",
            p.graph_tree_line,
            p.bg_graph,
            GRAPHIC,
        ));
        pairs.push(pair(
            "warning arrow on bg.graph",
            p.warning,
            p.bg_graph,
            GRAPHIC,
        ));
        pairs
    }

    /// Semantic-map pairs (§1.3) resolved for the palette's mode.
    fn semantic_map_pairs(p: &Palette) -> Vec<Pair> {
        let mut pairs = Vec::new();
        let pills = [
            (
                "status ToDo",
                status_pill_colors(StatusCategory::ToDo, p.dark),
            ),
            (
                "status InProgress",
                status_pill_colors(StatusCategory::InProgress, p.dark),
            ),
            (
                "status Done",
                status_pill_colors(StatusCategory::Done, p.dark),
            ),
            (
                "version Unreleased",
                version_state_colors(VersionState::Unreleased, p.dark),
            ),
            (
                "version Overdue",
                version_state_colors(VersionState::Overdue, p.dark),
            ),
            (
                "version Released",
                version_state_colors(VersionState::Released, p.dark),
            ),
            (
                "version Archived",
                version_state_colors(VersionState::Archived, p.dark),
            ),
        ];
        for (name, pill) in pills {
            pairs.push(pair(
                format!("{name} text on pill"),
                pill.text,
                pill.bg,
                TEXT,
            ));
            pairs.push(pair(
                format!("{name} dot on pill"),
                pill.dot,
                pill.bg,
                GRAPHIC,
            ));
            // Quick lookup, content search, hierarchy cards and release rows draw the status
            // label and dot straight on the row, without the pill background.
            for (surface, bg) in [
                ("bg.list", p.bg_list),
                ("bg.list.alt.subtle", p.bg_list_alt_subtle),
                ("bg.list.alt.strong", p.bg_list_alt_strong),
                ("bg.selected", p.bg_selected),
                ("bg.inspector", p.bg_inspector),
                ("bg.raised", p.bg_raised),
                ("bg.input", p.bg_input),
                ("bg.graph", p.bg_graph),
            ] {
                pairs.push(pair(
                    format!("{name} text on {surface}"),
                    pill.text,
                    bg,
                    TEXT,
                ));
                pairs.push(pair(
                    format!("{name} dot on {surface}"),
                    pill.dot,
                    bg,
                    GRAPHIC,
                ));
            }
        }
        for (surface, bg) in icon_surfaces(p) {
            for (type_name, subtask) in [
                ("Epic", false),
                ("Story", false),
                ("Task", false),
                ("Bug", false),
                ("Sub-task", true),
            ] {
                let colour = issue_type_color(type_name, subtask, p.dark);
                pairs.push(pair(
                    format!("{type_name} icon on {surface}"),
                    colour,
                    bg,
                    GRAPHIC,
                ));
            }
            for priority in ["Highest", "High", "Medium", "Low"] {
                let colour = priority_color(priority, p.dark);
                pairs.push(pair(
                    format!("{priority} priority on {surface}"),
                    colour,
                    bg,
                    GRAPHIC,
                ));
            }
        }
        for key in ["ARCH", "PLAT", "WEB", "OPS", "DATA", "MOB", "SEC", "API"] {
            let (bg, fg) = project_tile_colors(key, p.dark);
            pairs.push(pair(format!("{key} tile initial"), fg, bg, TEXT));
        }
        for name in [
            "Ada Byron",
            "Grace Hopper",
            "Alan Turing",
            "Edsger Dijkstra",
            "Barbara Liskov",
        ] {
            let bg = user_avatar_bg(name, p.dark);
            pairs.push(pair(
                format!("text.primary on {name} avatar"),
                p.text_primary,
                bg,
                TEXT,
            ));
            pairs.push(pair(
                format!("text.strong on {name} avatar"),
                p.text_strong,
                bg,
                TEXT,
            ));
        }
        pairs.push(pair(
            "ADF code on bg.hover",
            code_text_color(p.dark),
            p.bg_hover,
            TEXT,
        ));
        pairs
    }

    /// Every pair below its minimum, formatted with the measured ratio.
    fn failures(pairs: &[Pair]) -> Vec<String> {
        pairs
            .iter()
            .filter_map(|pair| {
                let ratio = contrast_ratio(pair.fg, pair.bg);
                (ratio < pair.min).then(|| format!("{}: {ratio:.2} < {}", pair.name, pair.min))
            })
            .collect()
    }

    /// Pairs in the frozen dark palette (§1.1) that miss their minimum. They are reported for a
    /// design decision rather than fixed here, because the dark tokens are exact spec values.
    const KNOWN_DARK_SHORTFALLS: &[&str] = &[
        // `#4A5059` on `#111214` measures 2.31:1.
        "graph tree line on bg.graph",
    ];

    #[test]
    fn light_palette_meets_contrast_minimums() {
        let failed = failures(&token_pairs(&Palette::light()));
        assert!(
            failed.is_empty(),
            "light palette contrast failures:\n{}",
            failed.join("\n")
        );
    }

    #[test]
    fn dark_palette_meets_contrast_minimums_apart_from_reported_shortfalls() {
        let failed = failures(&token_pairs(&Palette::dark()));
        let unexpected: Vec<_> = failed
            .iter()
            .filter(|f| {
                !KNOWN_DARK_SHORTFALLS
                    .iter()
                    .any(|known| f.starts_with(known))
            })
            .collect();
        assert!(
            unexpected.is_empty(),
            "dark palette contrast failures:\n{failed:#?}"
        );
    }

    #[test]
    fn light_semantic_maps_meet_contrast_minimums() {
        let failed = failures(&semantic_map_pairs(&Palette::light()));
        assert!(
            failed.is_empty(),
            "light semantic map failures:\n{}",
            failed.join("\n")
        );
    }

    #[test]
    fn dark_semantic_maps_meet_contrast_minimums() {
        let failed = failures(&semantic_map_pairs(&Palette::dark()));
        assert!(
            failed.is_empty(),
            "dark semantic map failures:\n{}",
            failed.join("\n")
        );
    }

    /// CIE L*, from 0 (black) to 100 (white): equal steps look about equally large, which a
    /// contrast ratio between two near-black or near-white colours does not show.
    fn lightness(colour: Rgba) -> f32 {
        let y = relative_luminance(colour);
        if y > 0.008856 {
            116.0 * y.cbrt() - 16.0
        } else {
            903.3 * y
        }
    }

    /// Stripes can be told from plain rows, and strong ones from subtle ones, without being
    /// taken for a selected or hovered row (#34).
    #[test]
    fn stripes_show_on_the_list_but_do_not_look_selected() {
        // About the smallest step seen between two large areas side by side.
        const VISIBLE: f32 = 1.2;
        for p in [Palette::dark(), Palette::light()] {
            let apart = |a: Rgba, b: Rgba| (lightness(a) - lightness(b)).abs();
            let subtle = apart(p.bg_list, p.bg_list_alt_subtle);
            let strong = apart(p.bg_list, p.bg_list_alt_strong);
            let theme = if p.dark { "dark" } else { "light" };
            assert!(subtle >= VISIBLE, "{theme} subtle: {subtle}");
            assert!(strong >= subtle + VISIBLE, "{theme} strong: {strong}");
            for stripe in [p.bg_list_alt_subtle, p.bg_list_alt_strong] {
                let hover = apart(stripe, p.bg_hover);
                let selected = apart(stripe, p.bg_selected);
                assert!(hover >= VISIBLE, "{theme} hover: {hover}");
                assert!(selected >= 2.0 * VISIBLE, "{theme} selected: {selected}");
            }
            // A release's issues sit on the inspector, where a stripe can all but match the
            // pane, so there each row is outlined.
            let outline = apart(p.border_row, p.bg_inspector);
            assert!(outline >= VISIBLE, "{theme} outline: {outline}");
            // Content search results sit on a dialog, without an outline.
            for stripe in [p.bg_list_alt_subtle, p.bg_list_alt_strong] {
                let dialog = apart(stripe, p.bg_input);
                assert!(dialog >= VISIBLE, "{theme} dialog: {dialog}");
            }
        }
    }

    /// How far apart two colours look, in hue and strength as well as lightness: the distance
    /// between them in CIELAB.
    fn colour_distance(a: Rgba, b: Rgba) -> f32 {
        let lab = |colour: Rgba| {
            let linear = |c: f32| {
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            let (r, g, b) = (linear(colour.r), linear(colour.g), linear(colour.b));
            let f = |t: f32| {
                if t > 0.008856 {
                    t.cbrt()
                } else {
                    7.787 * t + 16.0 / 116.0
                }
            };
            let x = f((0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047);
            let y = f(0.2126 * r + 0.7152 * g + 0.0722 * b);
            let z = f((0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883);
            [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
        };
        let (a, b) = (lab(a), lab(b));
        (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
    }

    /// A row new to its list, or updated, stands out from the other and from plain, striped,
    /// hovered and selected rows, and hides none of the pills drawn on it (#33). Nor does
    /// either look like the accent or a warning.
    #[test]
    fn each_tint_is_told_from_every_other_row_and_the_pills_on_it() {
        // Well over the 2.3 or so that is just noticeable side by side.
        const DISTINCT: f32 = 6.0;
        for p in [Palette::dark(), Palette::light()] {
            let theme = if p.dark { "dark" } else { "light" };
            let mut others = vec![
                ("bg.list", p.bg_list),
                ("bg.list.alt.subtle", p.bg_list_alt_subtle),
                ("bg.list.alt.strong", p.bg_list_alt_strong),
                ("bg.hover", p.bg_hover),
                ("bg.selected", p.bg_selected),
                ("accent", p.accent),
                ("warning.bg", p.warning_bg),
            ];
            for (name, category) in [
                ("to do pill", StatusCategory::ToDo),
                ("in progress pill", StatusCategory::InProgress),
                ("done pill", StatusCategory::Done),
            ] {
                others.push((name, status_pill_colors(category, p.dark).bg));
            }
            for (tint, colour) in [("new", p.bg_new), ("updated", p.bg_updated)] {
                for (name, other) in &others {
                    let apart = colour_distance(colour, *other);
                    assert!(apart >= DISTINCT, "{theme} {tint}, {name}: {apart}");
                }
            }
            for (name, a, b) in [
                ("tints", p.bg_new, p.bg_updated),
                ("markers", p.new_text, p.updated_text),
                ("updated marker and accent", p.updated_text, p.accent),
            ] {
                let apart = colour_distance(a, b);
                assert!(apart >= DISTINCT, "{theme} {name}: {apart}");
            }
        }
    }

    #[test]
    fn a_tinted_row_keeps_its_tint_unless_it_is_selected() {
        let p = Palette::dark();
        for stripes in [
            ZebraStripes::Off,
            ZebraStripes::Subtle,
            ZebraStripes::Strong,
        ] {
            for position in [0, 1] {
                let row = |selected| {
                    row_background(position, selected, Some(p.bg_new), p.bg_list, stripes, &p)
                };
                assert_eq!(row(false), p.bg_new, "{stripes:?}, row {position}");
                assert_eq!(row(true), p.bg_selected, "{stripes:?}, row {position}");
            }
        }
    }

    #[test]
    fn every_other_row_is_striped_unless_it_is_selected() {
        for p in [Palette::dark(), Palette::light()] {
            let plain = p.bg_raised;
            let row = |position, selected, stripes| {
                row_background(position, selected, None, plain, stripes, &p)
            };
            for (stripes, alternate) in [
                (ZebraStripes::Subtle, p.bg_list_alt_subtle),
                (ZebraStripes::Strong, p.bg_list_alt_strong),
            ] {
                assert_eq!(row(0, false, stripes), p.bg_list, "{stripes:?}");
                assert_eq!(row(1, false, stripes), alternate, "{stripes:?}");
                assert_eq!(row(2, false, stripes), p.bg_list, "{stripes:?}");
                assert_eq!(row(3, false, stripes), alternate, "{stripes:?}");
            }
            for position in [0, 1] {
                assert_eq!(row(position, false, ZebraStripes::Off), plain);
                for stripes in [
                    ZebraStripes::Off,
                    ZebraStripes::Subtle,
                    ZebraStripes::Strong,
                ] {
                    assert_eq!(row(position, true, stripes), p.bg_selected, "{stripes:?}");
                }
            }
        }
    }

    /// A tinted chip follows its theme's polarity: dark text on a pale chip in the light theme,
    /// pale text on a dark chip in the dark theme. A map that ignores the mode fails this even
    /// when its own pair happens to contrast well.
    #[test]
    fn tinted_chips_follow_the_theme_polarity() {
        for p in [Palette::dark(), Palette::light()] {
            let page_is_dark = relative_luminance(p.bg_list) < relative_luminance(p.text_primary);
            let mut chips: Vec<(String, Rgba, Rgba)> = Vec::new();
            for key in ["ARCH", "PLAT", "WEB", "OPS"] {
                let (bg, fg) = project_tile_colors(key, p.dark);
                chips.push((format!("{key} tile"), fg, bg));
            }
            for name in [
                "Ada Byron",
                "Grace Hopper",
                "Alan Turing",
                "Edsger Dijkstra",
            ] {
                chips.push((
                    format!("{name} avatar"),
                    p.text_primary,
                    user_avatar_bg(name, p.dark),
                ));
            }
            for category in [
                StatusCategory::ToDo,
                StatusCategory::InProgress,
                StatusCategory::Done,
            ] {
                let pill = status_pill_colors(category, p.dark);
                chips.push((format!("{category:?} pill"), pill.text, pill.bg));
            }
            for (name, fg, bg) in chips {
                let chip_is_dark = relative_luminance(bg) < relative_luminance(fg);
                assert_eq!(
                    chip_is_dark,
                    page_is_dark,
                    "{name} should match the {} theme",
                    if p.dark { "dark" } else { "light" }
                );
            }
        }
    }
}
