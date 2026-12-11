//! Which issues a list highlights as new (#33).

use crate::{Issue, IssueId, UNKNOWN_TIME};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The Settings › Appearance options for highlighting issues in lists (#33).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighlightSettings {
    /// Whether issues new to a list are highlighted.
    pub new_issues: bool,
    pub style: HighlightStyle,
    /// How many days after an issue was created it stops being highlighted, opened or not.
    /// `None` keeps it highlighted until it is opened or its list is marked as seen.
    pub clear_after_days: Option<u16>,
}

impl Default for HighlightSettings {
    fn default() -> Self {
        Self {
            new_issues: true,
            style: HighlightStyle::default(),
            clear_after_days: None,
        }
    }
}

/// How a highlighted row is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum HighlightStyle {
    #[default]
    TintAndMarker,
    MarkerOnly,
    TintOnly,
}

impl HighlightStyle {
    pub fn has_tint(self) -> bool {
        self != Self::MarkerOnly
    }

    pub fn has_marker(self) -> bool {
        self != Self::TintOnly
    }
}

/// What the user has seen of a list: when it was first viewed or last marked as seen, and
/// which of its issues they have opened, from any list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListSeen {
    /// `None` for a list that keeps no such time, in which nothing is new.
    pub since: Option<DateTime<Utc>>,
    pub opened: HashSet<IssueId>,
}

impl ListSeen {
    /// Whether `issue` is highlighted as new at `now`: created since the list was first viewed
    /// or marked as seen, and not opened. An issue whose creation time is not known never is.
    pub fn is_new(&self, issue: &Issue, settings: &HighlightSettings, now: DateTime<Utc>) -> bool {
        let created = issue.created_at;
        settings.new_issues
            && created != UNKNOWN_TIME
            && self.since.is_some_and(|since| created > since)
            && !self.opened.contains(&issue.id)
            && settings
                .clear_after_days
                .is_none_or(|days| now - created < Duration::days(days.into()))
    }
}

/// The time to keep for a list holding `issues` that has been seen as of `now`. It is never
/// before the newest of them was created: that is Jira's clock, which can be ahead of this
/// device's.
pub fn seen_as_of(now: DateTime<Utc>, issues: &[Issue]) -> DateTime<Utc> {
    issues
        .iter()
        .map(|issue| issue.created_at)
        .fold(now, DateTime::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        IssueKey, IssueType, ProjectId, ProjectKey, SiteId, Status, StatusCategory,
        WorkspacePreferences,
    };
    use std::collections::BTreeMap;

    fn at(hours: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
            + Duration::hours(hours)
    }

    fn issue(id: &str, created_at: DateTime<Utc>) -> Issue {
        Issue {
            site_id: SiteId::new("site"),
            id: IssueId::new(id),
            key: IssueKey::new(format!("ARCH-{id}")),
            project_id: ProjectId::new("1"),
            project_key: ProjectKey::new("ARCH"),
            summary: "Synthetic".into(),
            description_adf: None,
            status: Status {
                id: "1".into(),
                name: "To Do".into(),
                category: StatusCategory::ToDo,
            },
            issue_type: IssueType {
                id: "1".into(),
                name: "Task".into(),
                subtask: false,
                hierarchy_level: None,
            },
            priority: None,
            assignee: None,
            reporter: None,
            labels: Vec::new(),
            fix_versions: Vec::new(),
            parent_key: None,
            due_date: None,
            created_at,
            // A later change does not make an old issue new.
            updated_at: at(1000),
            fetched_at: at(1000),
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
        }
    }

    fn seen(since: Option<DateTime<Utc>>, opened: &[&str]) -> ListSeen {
        ListSeen {
            since,
            opened: opened.iter().map(|id| IssueId::new(*id)).collect(),
        }
    }

    #[test]
    fn an_issue_created_since_the_list_was_seen_is_new_until_it_is_opened() {
        let on = HighlightSettings::default();
        let list = seen(Some(at(10)), &[]);
        assert!(list.is_new(&issue("1", at(11)), &on, at(12)));
        assert!(!list.is_new(&issue("1", at(9)), &on, at(12)), "older");
        assert!(!list.is_new(&issue("1", at(10)), &on, at(12)), "as old");

        let opened = seen(Some(at(10)), &["1"]);
        assert!(!opened.is_new(&issue("1", at(11)), &on, at(12)), "opened");
        assert!(opened.is_new(&issue("2", at(11)), &on, at(12)), "another");
    }

    #[test]
    fn nothing_is_new_where_the_time_is_not_known() {
        let on = HighlightSettings::default();
        assert!(!seen(None, &[]).is_new(&issue("1", at(11)), &on, at(12)));
        let before_the_epoch = seen(Some(UNKNOWN_TIME - Duration::days(1)), &[]);
        assert!(!before_the_epoch.is_new(&issue("1", UNKNOWN_TIME), &on, at(12)));
    }

    #[test]
    fn the_settings_turn_new_off_and_clear_it_after_some_days() {
        let list = seen(Some(at(0)), &[]);
        let off = HighlightSettings {
            new_issues: false,
            ..HighlightSettings::default()
        };
        assert!(!list.is_new(&issue("1", at(1)), &off, at(2)));

        let week = HighlightSettings {
            clear_after_days: Some(7),
            ..HighlightSettings::default()
        };
        let created = issue("1", at(1));
        assert!(list.is_new(&created, &week, at(7 * 24)), "within 7 days");
        assert!(!list.is_new(&created, &week, at(1 + 7 * 24)), "7 days old");
        let on = HighlightSettings::default();
        assert!(list.is_new(&created, &on, at(1 + 7 * 24)), "no limit");
    }

    #[test]
    fn a_list_is_seen_as_of_now_or_its_newest_issue_if_jiras_clock_is_ahead() {
        let listed = [issue("1", at(3)), issue("2", at(13)), issue("3", at(5))];
        assert_eq!(seen_as_of(at(20), &listed), at(20));
        assert_eq!(seen_as_of(at(12), &listed), at(13));
        assert_eq!(seen_as_of(at(12), &[]), at(12));
    }

    /// Preferences saved before this setting, or by a version with only some of its options,
    /// highlight new issues with a tint and a marker.
    #[test]
    fn preferences_saved_without_highlights_load_the_defaults() {
        for saved in ["{}", r#"{"highlights":{}}"#] {
            let prefs: WorkspacePreferences = serde_json::from_str(saved).expect("old preferences");
            assert!(prefs.highlights.new_issues, "{saved}");
            assert_eq!(prefs.highlights.style, HighlightStyle::TintAndMarker);
            assert_eq!(prefs.highlights.clear_after_days, None);
        }
    }

    #[test]
    fn each_style_shows_at_least_one_signal() {
        let signals = |style: HighlightStyle| (style.has_tint(), style.has_marker());
        assert_eq!(signals(HighlightStyle::TintAndMarker), (true, true));
        assert_eq!(signals(HighlightStyle::MarkerOnly), (false, true));
        assert_eq!(signals(HighlightStyle::TintOnly), (true, false));
    }
}
