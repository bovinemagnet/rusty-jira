//! Working out notifications from Jira (#32), which has no public API for its own notification
//! feed: the search that finds the issues to check, what an issue's changelog and comments say
//! happened, and how that is added to what is already recorded. Kept free of I/O so it can be
//! tested on its own; ADR-012 records the design.

use chrono::{DateTime, Duration, Utc};
use rusty_jira_adf::AdfDocument;
use rusty_jira_domain::{
    Comment, HistoryEntry, Issue, IssueNotification, NotificationCheckpoint, NotificationKind,
    UserAccountId, UserRef,
};
use std::collections::BTreeSet;

/// How far each check reaches back before the last one, in minutes, to catch changes that
/// Jira's search had not yet indexed then.
pub const OVERLAP_MINUTES: i64 = 5;
/// The furthest a check reaches back, in minutes: after a longer gap, older changes are not
/// reported.
pub const MAX_WINDOW_MINUTES: i64 = 24 * 60;

/// The search for issues the signed-in user is assigned to, reported or watches, changed in
/// the last `minutes` minutes by Jira's clock, newest first.
pub fn watch_jql(minutes: i64) -> String {
    format!(
        "(assignee = currentUser() OR reporter = currentUser() OR watcher = currentUser()) \
         AND updated >= -{minutes}m ORDER BY updated DESC"
    )
}

/// The search window, in minutes, for a check at `now` after the last complete check at
/// `checked_at`: the whole minutes since, rounded up, plus [`OVERLAP_MINUTES`], at most
/// [`MAX_WINDOW_MINUTES`].
pub fn window_minutes(checked_at: DateTime<Utc>, now: DateTime<Utc>) -> i64 {
    let seconds = (now - checked_at).num_seconds().max(0);
    let minutes = (seconds + 59) / 60;
    (minutes + OVERLAP_MINUTES).min(MAX_WINDOW_MINUTES)
}

/// Where to start looking at an issue's changes: the checkpoint less the overlap, or the
/// issue's newest recorded change when that is later, so overlapping checks do not repeat it.
pub fn cutoff(
    checkpoint: &NotificationCheckpoint,
    existing: Option<&IssueNotification>,
) -> DateTime<Utc> {
    let from_checkpoint = checkpoint.seen_through - Duration::minutes(OVERLAP_MINUTES);
    existing.map_or(from_checkpoint, |n| n.changed_at.max(from_checkpoint))
}

/// What someone else did to an issue after a cutoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub kinds: BTreeSet<NotificationKind>,
    /// Who made the newest change counted, when Jira names them.
    pub actor: Option<UserRef>,
    /// The newest status change, or the fields changed; never comment text.
    pub detail: Option<String>,
    pub changed_at: DateTime<Utc>,
}

/// What others did to `issue` after `after`, from its newest changelog entries and comments;
/// `None` when nothing. The user `me` is never notified of their own changes.
pub fn detect(
    issue: &Issue,
    history: &[HistoryEntry],
    comments: &[Comment],
    me: &UserAccountId,
    after: DateTime<Utc>,
) -> Option<Detected> {
    let by_me = |user: Option<&UserRef>| user.is_some_and(|u| &u.account_id == me);
    let mut kinds = BTreeSet::new();
    let mut newest: Option<(DateTime<Utc>, Option<UserRef>)> = None;
    let mut note = |when: DateTime<Utc>, actor: Option<&UserRef>| {
        if newest.as_ref().is_none_or(|(t, _)| when >= *t) {
            newest = Some((when, actor.cloned()));
        }
    };
    let mut status: Option<(DateTime<Utc>, String)> = None;
    let mut fields = BTreeSet::new();

    for entry in history {
        if entry.created_at <= after || by_me(entry.author.as_ref()) {
            continue;
        }
        for item in &entry.items {
            let is_me = |id: &Option<String>| id.as_deref() == Some(me.as_str());
            match item.field.as_str() {
                "assignee" if is_me(&item.to) => {
                    kinds.insert(NotificationKind::Assigned);
                }
                "assignee" if is_me(&item.from) => {
                    kinds.insert(NotificationKind::Unassigned);
                }
                "status" => {
                    kinds.insert(NotificationKind::StatusChanged);
                    let text = |v: &Option<String>| v.clone().unwrap_or_else(|| "none".into());
                    let detail = format!(
                        "Status: {} → {}",
                        text(&item.from_string),
                        text(&item.to_string)
                    );
                    if status.as_ref().is_none_or(|(t, _)| entry.created_at >= *t) {
                        status = Some((entry.created_at, detail));
                    }
                }
                field => {
                    if field == "description"
                        && mentions_in_text(item.to_string.as_deref(), me)
                        && !mentions_in_text(item.from_string.as_deref(), me)
                    {
                        kinds.insert(NotificationKind::Mentioned);
                    }
                    kinds.insert(NotificationKind::Updated);
                    fields.insert(field.to_owned());
                }
            }
        }
        note(entry.created_at, entry.author.as_ref());
    }

    for comment in comments {
        if comment.created_at <= after || by_me(Some(&comment.author)) {
            continue;
        }
        kinds.insert(NotificationKind::Commented);
        let mentioned = AdfDocument::from_value(comment.body_adf.clone()).is_ok_and(|doc| {
            doc.mentioned_account_ids()
                .iter()
                .any(|id| id == me.as_str())
        });
        if mentioned {
            kinds.insert(NotificationKind::Mentioned);
        }
        note(comment.created_at, Some(&comment.author));
    }

    // Jira records no changelog entry for an assignee set when the issue is created.
    if issue.created_at > after && by_me(issue.assignee.as_ref()) && !by_me(issue.reporter.as_ref())
    {
        kinds.insert(NotificationKind::Assigned);
        note(issue.created_at, issue.reporter.as_ref());
    }

    let (changed_at, actor) = newest?;
    let detail = status.map(|(_, detail)| detail).or_else(|| {
        (!fields.is_empty()).then(|| {
            let names: Vec<_> = fields.into_iter().collect();
            format!("Changed {}", names.join(", "))
        })
    });
    Some(Detected {
        kinds,
        actor,
        detail,
        changed_at,
    })
}

/// Whether changelog text mentions `me`. Jira writes a mention in a description's changelog
/// text as `[~accountid:…]`; this form is not documented, so a mention it misses is simply
/// not reported as one.
fn mentions_in_text(text: Option<&str>, me: &UserAccountId) -> bool {
    text.is_some_and(|t| t.contains(&format!("[~accountid:{}]", me.as_str())))
}

/// `issue`'s notification once `detected` is added: new and unread; added to an unread one;
/// or, when the user had read it, started again unread and marked as updated.
pub fn merge(
    existing: Option<&IssueNotification>,
    issue: &Issue,
    detected: Detected,
) -> IssueNotification {
    let fresh = |kinds, updated_since_read| IssueNotification {
        issue_key: issue.key.clone(),
        summary: issue.summary.clone(),
        kinds,
        actor_account_id: detected.actor.as_ref().map(|a| a.account_id.clone()),
        actor_name: detected.actor.as_ref().map(|a| a.display_name.clone()),
        detail: detected.detail.clone(),
        changed_at: detected.changed_at,
        read_at: None,
        updated_since_read,
    };
    match existing {
        None => fresh(detected.kinds.clone(), false),
        Some(read) if !read.is_unread() => fresh(detected.kinds.clone(), true),
        Some(unread) => {
            let mut kinds = unread.kinds.clone();
            kinds.extend(detected.kinds.iter().copied());
            if detected.changed_at >= unread.changed_at {
                fresh(kinds, unread.updated_since_read)
            } else {
                IssueNotification {
                    kinds,
                    summary: issue.summary.clone(),
                    ..unread.clone()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Duration, Utc};
    use rusty_jira_domain::*;
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T09:00:00Z")
            .expect("timestamp")
            .with_timezone(&Utc)
            + Duration::minutes(minute)
    }

    fn me() -> UserAccountId {
        UserAccountId::new("me")
    }

    fn user(id: &str) -> UserRef {
        UserRef {
            account_id: UserAccountId::new(id),
            display_name: format!("User {id}"),
            email_address: None,
            avatar_url: None,
        }
    }

    fn issue(created: i64) -> Issue {
        Issue {
            site_id: SiteId::new("site-1"),
            id: IssueId::new("10001"),
            key: IssueKey::new("ARCH-1"),
            project_id: ProjectId::new("10000"),
            project_key: ProjectKey::new("ARCH"),
            summary: "Outbox relay".into(),
            description_adf: None,
            status: Status {
                id: StatusId::new("3"),
                name: "In Progress".into(),
                category: StatusCategory::InProgress,
            },
            issue_type: IssueType {
                id: "1".into(),
                name: "Story".into(),
                subtask: false,
                hierarchy_level: Some(0),
            },
            priority: None,
            assignee: None,
            reporter: Some(user("ada")),
            labels: Vec::new(),
            fix_versions: Vec::new(),
            parent_key: None,
            due_date: None,
            created_at: at(created),
            updated_at: at(created),
            fetched_at: at(created),
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
            capabilities: IssueCapabilities::default(),
        }
    }

    fn change(
        minute: i64,
        by: &str,
        field: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> HistoryEntry {
        HistoryEntry {
            id: format!("{minute}-{field}"),
            author: Some(user(by)),
            created_at: at(minute),
            items: vec![HistoryItem {
                field: field.into(),
                from_string: from.map(|v| format!("{v} text")),
                to_string: to.map(|v| format!("{v} text")),
                from: from.map(str::to_owned),
                to: to.map(str::to_owned),
            }],
        }
    }

    fn comment(minute: i64, by: &str, mentions: &[&str]) -> Comment {
        let content: Vec<_> = mentions
            .iter()
            .map(|id| json!({ "type": "mention", "attrs": { "id": id, "text": "@someone" } }))
            .chain([json!({ "type": "text", "text": "hello" })])
            .collect();
        Comment {
            id: CommentId::new(format!("c{minute}")),
            issue_id: IssueId::new("10001"),
            author: user(by),
            body_adf: json!({
                "version": 1, "type": "doc",
                "content": [{ "type": "paragraph", "content": content }]
            }),
            created_at: at(minute),
            updated_at: at(minute),
            fetched_at: at(minute),
        }
    }

    fn kinds(list: &[NotificationKind]) -> BTreeSet<NotificationKind> {
        list.iter().copied().collect()
    }

    /// The search finds issues the user is assigned to, reported or watches, changed within
    /// the window, newest first, and the window is given in minutes relative to Jira's now, so
    /// the user's Jira time zone does not matter.
    #[test]
    fn the_watch_search_covers_assigned_reported_and_watched_issues_in_the_window() {
        assert_eq!(
            watch_jql(7),
            "(assignee = currentUser() OR reporter = currentUser() OR watcher = currentUser()) \
             AND updated >= -7m ORDER BY updated DESC"
        );
    }

    /// The window runs from the last complete check, rounded up to whole minutes, plus an
    /// overlap for Jira's search lag, and never reaches back further than a day.
    #[test]
    fn the_window_overlaps_the_last_check_and_is_at_most_a_day() {
        assert_eq!(window_minutes(at(0), at(1)), 1 + OVERLAP_MINUTES);
        assert_eq!(
            window_minutes(at(0), at(0) + Duration::seconds(61)),
            2 + OVERLAP_MINUTES
        );
        assert_eq!(window_minutes(at(0), at(0)), OVERLAP_MINUTES);
        assert_eq!(window_minutes(at(0), at(3 * 24 * 60)), MAX_WINDOW_MINUTES);
        // A device clock behind the last check still overlaps.
        assert_eq!(window_minutes(at(10), at(0)), OVERLAP_MINUTES);
    }

    /// Each kind of change is recognised: assignment to and from the user, a status change
    /// with its old and new status, another field, and a comment.
    #[test]
    fn changes_are_recognised_by_kind() {
        let found = detect(
            &issue(-100),
            &[
                change(1, "bo", "assignee", None, Some("me")),
                change(2, "bo", "status", Some("To Do"), Some("Done")),
                change(3, "bo", "priority", Some("Low"), Some("High")),
            ],
            &[comment(4, "bo", &[])],
            &me(),
            at(0),
        )
        .expect("activity");
        assert_eq!(
            found.kinds,
            kinds(&[
                NotificationKind::Assigned,
                NotificationKind::Commented,
                NotificationKind::StatusChanged,
                NotificationKind::Updated,
            ])
        );
        assert_eq!(
            found.detail.as_deref(),
            Some("Status: To Do text → Done text")
        );

        let away = detect(
            &issue(-100),
            &[change(1, "bo", "assignee", Some("me"), Some("cy"))],
            &[],
            &me(),
            at(0),
        )
        .expect("activity");
        assert_eq!(away.kinds, kinds(&[NotificationKind::Unassigned]));

        let other = detect(
            &issue(-100),
            &[change(1, "bo", "assignee", Some("cy"), Some("di"))],
            &[],
            &me(),
            at(0),
        )
        .expect("activity");
        assert_eq!(other.kinds, kinds(&[NotificationKind::Updated]));
        assert_eq!(other.detail.as_deref(), Some("Changed assignee"));
    }

    /// A comment or a description change that mentions the user is a mention. Description
    /// mentions are read from the changelog's text, where Jira writes them as
    /// `[~accountid:…]`, and count only when the old text did not already have them.
    #[test]
    fn mentions_in_comments_and_descriptions_are_recognised() {
        let found = detect(
            &issue(-100),
            &[],
            &[comment(1, "bo", &["me"]), comment(2, "bo", &["cy"])],
            &me(),
            at(0),
        )
        .expect("activity");
        assert_eq!(
            found.kinds,
            kinds(&[NotificationKind::Mentioned, NotificationKind::Commented])
        );

        let mut described = change(1, "bo", "description", None, None);
        described.items[0].from_string = Some("Old text".into());
        described.items[0].to_string = Some("Ask [~accountid:me] please".into());
        let found =
            detect(&issue(-100), &[described.clone()], &[], &me(), at(0)).expect("activity");
        assert_eq!(
            found.kinds,
            kinds(&[NotificationKind::Mentioned, NotificationKind::Updated])
        );

        described.items[0].from_string = Some("Ask [~accountid:me]".into());
        let found = detect(&issue(-100), &[described], &[], &me(), at(0)).expect("activity");
        assert_eq!(found.kinds, kinds(&[NotificationKind::Updated]));
    }

    /// The user's own changes and comments never notify them, and nor does anything at or
    /// before the cutoff.
    #[test]
    fn own_changes_and_changes_already_handled_are_ignored() {
        assert_eq!(
            detect(
                &issue(-100),
                &[change(1, "me", "status", Some("To Do"), Some("Done"))],
                &[comment(2, "me", &["me"])],
                &me(),
                at(0),
            ),
            None
        );
        assert_eq!(
            detect(
                &issue(-100),
                &[change(0, "bo", "status", Some("To Do"), Some("Done"))],
                &[comment(-5, "bo", &[])],
                &me(),
                at(0),
            ),
            None
        );
    }

    /// An issue created by someone else already assigned to the user has no changelog entry
    /// for the assignment, so its creation counts as assigning it.
    #[test]
    fn an_issue_created_already_assigned_to_the_user_is_an_assignment() {
        let mut created = issue(3);
        created.assignee = Some(user("me"));
        let found = detect(&created, &[], &[], &me(), at(0)).expect("activity");
        assert_eq!(found.kinds, kinds(&[NotificationKind::Assigned]));
        assert_eq!(
            found.actor.map(|a| a.account_id),
            Some(UserAccountId::new("ada"))
        );
        assert_eq!(found.changed_at, at(3));

        created.reporter = Some(user("me"));
        assert_eq!(
            detect(&created, &[], &[], &me(), at(0)),
            None,
            "my own issue"
        );
        let mut old = issue(-3);
        old.assignee = Some(user("me"));
        assert_eq!(
            detect(&old, &[], &[], &me(), at(0)),
            None,
            "created before the cutoff"
        );
    }

    /// The actor and time are those of the newest change counted.
    #[test]
    fn the_newest_change_names_the_actor_and_time() {
        let found = detect(
            &issue(-100),
            &[change(5, "cy", "labels", None, Some("x"))],
            &[comment(2, "bo", &[])],
            &me(),
            at(0),
        )
        .expect("activity");
        assert_eq!(
            found.actor.map(|a| a.account_id),
            Some(UserAccountId::new("cy"))
        );
        assert_eq!(found.changed_at, at(5));
    }

    fn detected(minute: i64, list: &[NotificationKind]) -> Detected {
        Detected {
            kinds: kinds(list),
            actor: Some(user("bo")),
            detail: Some("detail".into()),
            changed_at: at(minute),
        }
    }

    /// New activity makes a new unread notification; more activity while it is unread adds
    /// to it; activity after it was read starts it again, unread and marked as updated.
    #[test]
    fn activity_is_merged_into_the_issues_notification() {
        let first = merge(
            None,
            &issue(-100),
            detected(1, &[NotificationKind::Commented]),
        );
        assert!(first.is_unread() && !first.updated_since_read);
        assert_eq!(first.issue_key, IssueKey::new("ARCH-1"));
        assert_eq!(first.actor_name.as_deref(), Some("User bo"));

        let more = merge(
            Some(&first),
            &issue(-100),
            detected(2, &[NotificationKind::StatusChanged]),
        );
        assert_eq!(
            more.kinds,
            kinds(&[NotificationKind::Commented, NotificationKind::StatusChanged])
        );
        assert_eq!(more.changed_at, at(2));
        assert!(more.is_unread() && !more.updated_since_read);

        let read = IssueNotification {
            read_at: Some(at(3)),
            ..more
        };
        let again = merge(
            Some(&read),
            &issue(-100),
            detected(4, &[NotificationKind::Updated]),
        );
        assert_eq!(again.kinds, kinds(&[NotificationKind::Updated]));
        assert!(again.is_unread() && again.updated_since_read);
    }

    /// An issue's changes are looked at from the checkpoint less the overlap, or from its
    /// newest recorded change if that is later, so overlapping checks do not repeat it.
    #[test]
    fn the_cutoff_skips_what_was_already_recorded() {
        let checkpoint = NotificationCheckpoint {
            checked_at: at(100),
            seen_through: at(60),
        };
        assert_eq!(cutoff(&checkpoint, None), at(60 - OVERLAP_MINUTES));
        let recorded = merge(
            None,
            &issue(-100),
            detected(58, &[NotificationKind::Updated]),
        );
        assert_eq!(cutoff(&checkpoint, Some(&recorded)), at(58));
        let older = merge(
            None,
            &issue(-100),
            detected(10, &[NotificationKind::Updated]),
        );
        assert_eq!(cutoff(&checkpoint, Some(&older)), at(60 - OVERLAP_MINUTES));
    }
}
