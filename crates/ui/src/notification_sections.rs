//! The notifications panel's sections (#149): one per source, "For you" first, then favourite
//! projects, then saved searches. Kept free of GPUI so it can be tested on its own; the
//! workspace draws the sections and moves through their entries.

use rusty_jira_domain::{IssueNotification, NotificationSource};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

/// The notifications shown under one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section<'a> {
    pub source: NotificationSource,
    pub items: Vec<&'a IssueNotification>,
}

/// One line of the panel, in the order the keyboard moves through them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelEntry<'a> {
    Header(NotificationSource),
    Row(&'a IssueNotification),
}

/// Groups the notifications `shown` (what the kind filter leaves) by their section, in the
/// panel's source order. Within a section the unread come first, then the newest.
pub fn sections<'a>(shown: &[&'a IssueNotification]) -> Vec<Section<'a>> {
    let mut grouped: BTreeMap<NotificationSource, Vec<&'a IssueNotification>> = BTreeMap::new();
    for &n in shown {
        grouped.entry(n.section()).or_default().push(n);
    }
    grouped
        .into_iter()
        .map(|(source, mut items)| {
            // Stable, so notifications alike in both keep the order they came in.
            items.sort_by_key(|n| (!n.is_unread(), Reverse(n.changed_at)));
            Section { source, items }
        })
        .collect()
}

/// The panel's lines: each section's header, then its rows unless it is collapsed. A single
/// section has no header, and so cannot be collapsed.
pub fn entries<'a>(
    sections: &[Section<'a>],
    collapsed: &HashSet<NotificationSource>,
) -> Vec<PanelEntry<'a>> {
    let headed = sections.len() > 1;
    let mut entries = Vec::new();
    for section in sections {
        if headed {
            entries.push(PanelEntry::Header(section.source.clone()));
            if collapsed.contains(&section.source) {
                continue;
            }
        }
        entries.extend(section.items.iter().map(|&n| PanelEntry::Row(n)));
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use rusty_jira_domain::{IssueKey, NotificationKind, ProjectKey, SavedViewId};
    use std::collections::BTreeSet;

    fn project(key: &str) -> NotificationSource {
        NotificationSource::Project(ProjectKey::new(key))
    }

    fn view(id: &str) -> NotificationSource {
        NotificationSource::SavedView(SavedViewId::new(id))
    }

    /// A notification for `key`, changed `minutes_ago`, unread unless `read`.
    fn notification(
        key: &str,
        minutes_ago: i64,
        read: bool,
        sources: &[NotificationSource],
    ) -> IssueNotification {
        let now = Utc::now();
        IssueNotification {
            issue_key: IssueKey::new(key),
            summary: format!("Summary of {key}"),
            kinds: BTreeSet::from([NotificationKind::Commented]),
            actor_account_id: None,
            actor_name: None,
            detail: None,
            changed_at: now - Duration::minutes(minutes_ago),
            read_at: read.then_some(now),
            updated_since_read: false,
            sources: sources.iter().cloned().collect(),
        }
    }

    fn keys(items: &[&IssueNotification]) -> Vec<String> {
        items
            .iter()
            .map(|n| n.issue_key.as_str().to_owned())
            .collect()
    }

    fn lines(entries: &[PanelEntry<'_>]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                PanelEntry::Header(NotificationSource::ForYou) => "[For you]".to_owned(),
                PanelEntry::Header(NotificationSource::Project(key)) => format!("[{key}]"),
                PanelEntry::Header(NotificationSource::SavedView(id)) => format!("[{id}]"),
                PanelEntry::Row(n) => n.issue_key.as_str().to_owned(),
            })
            .collect()
    }

    #[test]
    fn sections_follow_panel_order_with_unread_first() {
        let all = [
            notification("CORE-3", 5, false, &[view("v1")]),
            notification("ARCH-1", 1, true, &[NotificationSource::ForYou]),
            notification("CORE-1", 2, false, &[project("CORE")]),
            notification("ARCH-2", 30, false, &[NotificationSource::ForYou]),
            notification("ARCH-3", 10, false, &[NotificationSource::ForYou]),
            notification("ARCH-9", 3, false, &[project("ARCH")]),
        ];
        let shown: Vec<&IssueNotification> = all.iter().collect();

        let sections = sections(&shown);

        let sources: Vec<NotificationSource> = sections.iter().map(|s| s.source.clone()).collect();
        assert_eq!(
            sources,
            vec![
                NotificationSource::ForYou,
                project("ARCH"),
                project("CORE"),
                view("v1"),
            ]
        );
        assert_eq!(
            keys(&sections[0].items),
            vec!["ARCH-3", "ARCH-2", "ARCH-1"],
            "unread first, newest first among them"
        );
        assert_eq!(keys(&sections[1].items), vec!["ARCH-9"]);
        assert_eq!(keys(&sections[2].items), vec!["CORE-1"]);
        assert_eq!(keys(&sections[3].items), vec!["CORE-3"]);
    }

    #[test]
    fn an_issue_from_two_sources_appears_once_in_the_first() {
        let all = [
            notification("CORE-7", 1, false, &[view("v1"), project("CORE")]),
            notification("CORE-8", 2, false, &[view("v1")]),
        ];
        let shown: Vec<&IssueNotification> = all.iter().collect();

        let sections = sections(&shown);

        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].source, project("CORE"));
        assert_eq!(keys(&sections[0].items), vec!["CORE-7"]);
        assert_eq!(sections[1].source, view("v1"));
        assert_eq!(keys(&sections[1].items), vec!["CORE-8"]);
    }

    #[test]
    fn one_section_has_no_header() {
        let all = [
            notification("ARCH-1", 1, false, &[NotificationSource::ForYou]),
            notification("ARCH-2", 2, false, &[]),
        ];
        let shown: Vec<&IssueNotification> = all.iter().collect();
        let sections = sections(&shown);

        assert_eq!(
            lines(&entries(&sections, &HashSet::new())),
            vec!["ARCH-1", "ARCH-2"]
        );
        // A section collapsed while others were shown still lists its rows on its own, as
        // it has no header to expand it from.
        let collapsed = HashSet::from([NotificationSource::ForYou]);
        assert_eq!(
            lines(&entries(&sections, &collapsed)),
            vec!["ARCH-1", "ARCH-2"]
        );
    }

    #[test]
    fn a_collapsed_section_keeps_its_header_only() {
        let all = [
            notification("ARCH-1", 1, false, &[NotificationSource::ForYou]),
            notification("CORE-1", 2, false, &[project("CORE")]),
            notification("CORE-2", 3, false, &[project("CORE")]),
            notification("CORE-3", 4, false, &[view("v1")]),
        ];
        let shown: Vec<&IssueNotification> = all.iter().collect();
        let sections = sections(&shown);

        assert_eq!(
            lines(&entries(&sections, &HashSet::new())),
            vec![
                "[For you]",
                "ARCH-1",
                "[CORE]",
                "CORE-1",
                "CORE-2",
                "[v1]",
                "CORE-3",
            ]
        );
        let collapsed = HashSet::from([project("CORE")]);
        assert_eq!(
            lines(&entries(&sections, &collapsed)),
            vec!["[For you]", "ARCH-1", "[CORE]", "[v1]", "CORE-3",]
        );
    }
}
