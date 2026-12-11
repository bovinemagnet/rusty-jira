//! Which issues a list highlights as new or updated (#33).

use crate::{Issue, IssueId, UNKNOWN_TIME};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The Settings › Appearance options for highlighting issues in lists (#33).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighlightSettings {
    /// Whether issues new to a list are highlighted.
    pub new_issues: bool,
    /// Whether issues others have changed since the user opened them are highlighted.
    pub updated_issues: bool,
    pub style: HighlightStyle,
    /// How many days after an issue was created, or changed, it stops being highlighted,
    /// opened or not. `None` keeps it highlighted until it is opened or its list is marked as
    /// seen.
    pub clear_after_days: Option<u16>,
}

impl Default for HighlightSettings {
    fn default() -> Self {
        Self {
            new_issues: true,
            updated_issues: true,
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

/// Why a list highlights an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Highlight {
    /// Created since the list was seen, and never opened.
    New,
    /// Changed by someone else since it was opened.
    Updated,
}

/// What is known of an issue the user has opened. The times are Jira's, so this device's clock
/// does not matter, and each only ever moves forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenedIssue {
    /// The last of the issue's changes there was when the user last opened it.
    pub seen_through: DateTime<Utc>,
    /// The issue's `updated_at` when its changes were last looked at.
    pub checked_through: Option<DateTime<Utc>>,
    /// When someone else last made a change that counts, as far as has been looked.
    pub changed_at: Option<DateTime<Utc>>,
}

impl OpenedIssue {
    /// An issue opened when its last change was at `seen_through`, not looked at since.
    pub fn new(seen_through: DateTime<Utc>) -> Self {
        Self {
            seen_through,
            checked_through: None,
            changed_at: None,
        }
    }

    /// What is known from both `self` and `other`, read at different times.
    pub fn merged(self, other: Self) -> Self {
        Self {
            seen_through: self.seen_through.max(other.seen_through),
            checked_through: self.checked_through.max(other.checked_through),
            changed_at: self.changed_at.max(other.changed_at),
        }
    }
}

/// What the user has seen of a list: when it was first viewed or last marked as seen, and
/// which of its issues they have opened, from any list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListSeen {
    /// `None` for a list that keeps no such time, in which nothing is highlighted.
    pub since: Option<DateTime<Utc>>,
    pub opened: HashMap<IssueId, OpenedIssue>,
}

impl ListSeen {
    /// Why `issue` is highlighted at `now`, if it is. It is new if it was created since the
    /// list was first viewed or marked as seen, and has not been opened; updated if someone
    /// else changed it since then and since it was opened. A time that is not known never
    /// counts.
    pub fn highlight(
        &self,
        issue: &Issue,
        settings: &HighlightSettings,
        now: DateTime<Utc>,
    ) -> Option<Highlight> {
        let since = self.since?;
        let (highlight, on, at) = match self.opened.get(&issue.id) {
            None => (Highlight::New, settings.new_issues, issue.created_at),
            Some(opened) => (
                Highlight::Updated,
                settings.updated_issues,
                opened.changed_at.filter(|at| *at > opened.seen_through)?,
            ),
        };
        let recent = settings
            .clear_after_days
            .is_none_or(|days| now - at < Duration::days(days.into()));
        (on && at != UNKNOWN_TIME && at > since && recent).then_some(highlight)
    }

    /// Takes in what is known of opened issues, from another read.
    pub fn take_opened(&mut self, opened: HashMap<IssueId, OpenedIssue>) {
        for (id, known) in opened {
            self.opened
                .entry(id)
                .and_modify(|held| *held = held.merged(known))
                .or_insert(known);
        }
    }
}

/// The time to keep for a list holding `issues` that has been seen as of `now`. It is never
/// before the newest of them was created or changed: that is Jira's clock, which can be ahead
/// of this device's.
pub fn seen_as_of(now: DateTime<Utc>, issues: &[Issue]) -> DateTime<Utc> {
    issues
        .iter()
        .map(|issue| issue.created_at.max(issue.updated_at))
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
            updated_at: created_at,
            fetched_at: created_at,
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
        }
    }

    /// A list last seen at `since`, with `opened` opened long before anything else happened.
    fn seen(since: Option<DateTime<Utc>>, opened: &[&str]) -> ListSeen {
        ListSeen {
            since,
            opened: opened
                .iter()
                .map(|id| (IssueId::new(*id), OpenedIssue::new(at(-1000))))
                .collect(),
        }
    }

    /// A list last seen at `since` whose issue 1 was opened at `opened` and changed by someone
    /// else at `changed`.
    fn changed(since: i64, opened: i64, changed: i64) -> ListSeen {
        let mut list = seen(Some(at(since)), &[]);
        let issue = OpenedIssue {
            checked_through: Some(at(changed)),
            changed_at: Some(at(changed)),
            ..OpenedIssue::new(at(opened))
        };
        list.opened.insert(IssueId::new("1"), issue);
        list
    }

    impl ListSeen {
        fn is_new(&self, issue: &Issue, settings: &HighlightSettings, now: DateTime<Utc>) -> bool {
            self.highlight(issue, settings, now) == Some(Highlight::New)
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

        // A later change does not make an old issue new.
        let mut old = issue("1", at(9));
        old.updated_at = at(11);
        assert_eq!(list.highlight(&old, &on, at(12)), None);
    }

    #[test]
    fn an_issue_others_changed_since_it_was_opened_is_updated_until_it_is_seen_again() {
        let on = HighlightSettings::default();
        let issue = issue("1", at(0));
        let highlight = |list: ListSeen| list.highlight(&issue, &on, at(20));
        assert_eq!(highlight(changed(5, 10, 12)), Some(Highlight::Updated));
        assert_eq!(highlight(changed(5, 12, 12)), None, "opened with it made");
        assert_eq!(highlight(changed(5, 13, 12)), None, "opened after it");
        assert_eq!(highlight(changed(12, 10, 12)), None, "the list was seen");
        let mut no_time = changed(5, 10, 12);
        no_time.since = None;
        assert_eq!(highlight(no_time), None, "a list without a time");
    }

    /// A newer `updated_at` alone says nothing of who changed what (#33).
    #[test]
    fn an_issue_that_moved_is_not_updated_until_its_changes_are_known() {
        let on = HighlightSettings::default();
        let mut moved = issue("1", at(0));
        moved.updated_at = at(12);
        let mut list = seen(Some(at(5)), &["1"]);
        assert_eq!(list.highlight(&moved, &on, at(20)), None, "not looked at");
        list.opened
            .get_mut(&moved.id)
            .expect("opened")
            .checked_through = Some(at(12));
        assert_eq!(list.highlight(&moved, &on, at(20)), None, "nothing counts");
        let never_opened = seen(Some(at(5)), &[]);
        assert_eq!(never_opened.highlight(&moved, &on, at(20)), None);
    }

    #[test]
    fn what_is_known_of_an_opened_issue_only_moves_forward() {
        let known = |seen: i64, checked: Option<i64>, changed: Option<i64>| OpenedIssue {
            seen_through: at(seen),
            checked_through: checked.map(at),
            changed_at: changed.map(at),
        };
        let merged = known(3, Some(2), None).merged(known(1, Some(5), Some(4)));
        assert_eq!(merged, known(3, Some(5), Some(4)));
        assert_eq!(
            known(1, Some(5), Some(4)).merged(known(3, None, None)),
            merged
        );

        let mut list = seen(Some(at(0)), &[]);
        let id = |id: &str| IssueId::new(id);
        list.opened.insert(id("1"), known(3, Some(2), None));
        list.opened.insert(id("2"), known(1, None, None));
        list.take_opened(HashMap::from([
            (id("1"), known(1, Some(5), Some(4))),
            (id("3"), known(7, None, None)),
        ]));
        let expected = HashMap::from([
            (id("1"), merged),
            (id("2"), known(1, None, None)),
            (id("3"), known(7, None, None)),
        ]);
        assert_eq!(list.opened, expected);
    }

    #[test]
    fn nothing_is_new_where_the_time_is_not_known() {
        let on = HighlightSettings::default();
        assert!(!seen(None, &[]).is_new(&issue("1", at(11)), &on, at(12)));
        let before_the_epoch = seen(Some(UNKNOWN_TIME - Duration::days(1)), &[]);
        assert!(!before_the_epoch.is_new(&issue("1", UNKNOWN_TIME), &on, at(12)));
    }

    #[test]
    fn the_settings_turn_each_off_and_clear_both_after_some_days() {
        let list = seen(Some(at(0)), &[]);
        let new = issue("1", at(1));
        let updated = changed(0, 1, 2);
        let highlights = |new_issues, updated_issues| {
            let settings = HighlightSettings {
                new_issues,
                updated_issues,
                ..HighlightSettings::default()
            };
            [&list, &updated].map(|list| list.highlight(&new, &settings, at(3)))
        };
        let (n, u) = (Some(Highlight::New), Some(Highlight::Updated));
        assert_eq!(highlights(true, true), [n, u]);
        assert_eq!(highlights(false, true), [None, u]);
        assert_eq!(highlights(true, false), [n, None]);

        let week = HighlightSettings {
            clear_after_days: Some(7),
            ..HighlightSettings::default()
        };
        let created = issue("1", at(1));
        assert!(list.is_new(&created, &week, at(7 * 24)), "within 7 days");
        assert!(!list.is_new(&created, &week, at(1 + 7 * 24)), "7 days old");
        let on = HighlightSettings::default();
        assert!(list.is_new(&created, &on, at(1 + 7 * 24)), "no limit");

        // An update is as old as the change, not the issue.
        let updated = |settings, now| updated.highlight(&created, settings, now);
        assert_eq!(updated(&week, at(1 + 7 * 24)), u, "within 7 days");
        assert_eq!(updated(&week, at(2 + 7 * 24)), None, "7 days old");
        assert_eq!(updated(&on, at(2 + 7 * 24)), u, "no limit");
    }

    #[test]
    fn a_list_is_seen_as_of_now_or_its_newest_issue_if_jiras_clock_is_ahead() {
        let listed = [issue("1", at(3)), issue("2", at(13)), issue("3", at(5))];
        assert_eq!(seen_as_of(at(20), &listed), at(20));
        assert_eq!(seen_as_of(at(12), &listed), at(13));
        assert_eq!(seen_as_of(at(12), &[]), at(12));
        let mut changed = issue("1", at(3));
        changed.updated_at = at(14);
        assert_eq!(seen_as_of(at(12), &[changed]), at(14));
    }

    /// Preferences saved before this setting, or by a version with only some of its options,
    /// highlight new issues with a tint and a marker.
    #[test]
    fn preferences_saved_without_highlights_load_the_defaults() {
        for saved in [
            "{}",
            r#"{"highlights":{}}"#,
            r#"{"highlights":{"new_issues":true}}"#,
        ] {
            let prefs: WorkspacePreferences = serde_json::from_str(saved).expect("old preferences");
            assert!(prefs.highlights.new_issues, "{saved}");
            assert!(prefs.highlights.updated_issues, "{saved}");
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
