//! Working out notifications from Jira (#32), which has no public API for its own notification
//! feed: the search that finds the issues to check, what an issue's changelog and comments say
//! happened, and how that is added to what is already recorded. Kept free of I/O so it can be
//! tested on its own; ADR-012 records the design.

use chrono::{DateTime, Duration, Utc};
use rusty_jira_adf::AdfDocument;
use rusty_jira_domain::{
    Comment, HistoryEntry, HistoryItem, Issue, IssueActivity, IssueNotification,
    NotificationCheckpoint, NotificationKind, NotificationSource, NotificationSources, OpenedIssue,
    Project, SavedView, UNKNOWN_TIME, UserAccountId, UserRef,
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

/// The search for one notification source (#149): its `filter`, in brackets so an `OR` in it
/// cannot reach past the window, changed in the last `minutes` minutes, newest first.
pub fn source_jql(filter: &str, minutes: i64) -> String {
    format!("({filter}) AND updated >= -{minutes}m ORDER BY updated DESC")
}

/// What to search for one enabled notification source: JQL without an `ORDER BY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceQuery {
    pub source: NotificationSource,
    pub filter: String,
}

/// The searches for the enabled `sources` that still exist, in the order enabled and at most
/// [`NotificationSources::MAX_ENABLED`] of them. A project counts while it is a listed
/// favourite; a saved view while it exists and its JQL can be read and is not empty.
pub fn source_queries(
    sources: &NotificationSources,
    projects: &[Project],
    views: &[SavedView],
) -> Vec<SourceQuery> {
    sources
        .enabled
        .iter()
        .take(NotificationSources::MAX_ENABLED)
        .filter_map(|enabled| {
            let filter = match &enabled.source {
                NotificationSource::ForYou => return None,
                NotificationSource::Project(key) => projects
                    .iter()
                    .find(|p| &p.key == key && p.is_listed_favourite())
                    .map(|p| format!("project = \"{}\"", p.key.as_str()))?,
                NotificationSource::SavedView(id) => {
                    saved_view_filter(views.iter().find(|v| &v.id == id)?)?
                }
            };
            Some(SourceQuery {
                source: enabled.source.clone(),
                filter,
            })
        })
        .collect()
}

/// The filter a check searches for the saved `view`: its JQL without its trailing `ORDER BY`.
/// `None` when the JQL cannot be read safely or holds nothing but an `ORDER BY`, so the view
/// cannot be searched as a source.
pub fn saved_view_filter(view: &SavedView) -> Option<String> {
    rusty_jira_search::without_order_by(&view.jql)
        .filter(|jql| !jql.is_empty())
        .map(str::to_owned)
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

/// The fields whose change counts as an update worth telling the user of, by Jira's field ID:
/// for a notification (#32), and for highlighting an issue in a list (#33). A new comment
/// counts too. Any other change, such as to its rank, labels or logged work, does not.
pub const UPDATE_FIELDS: [&str; 8] = [
    "status",
    "assignee",
    "priority",
    "summary",
    "description",
    "resolution",
    "fixVersions",
    "duedate",
];

/// Which of [`UPDATE_FIELDS`] `item` changed, if any. One without an ID goes by its name.
fn update_field(item: &HistoryItem) -> Option<&'static str> {
    let changed = item.field_id.as_ref().unwrap_or(&item.field);
    UPDATE_FIELDS.into_iter().find(|field| field == changed)
}

/// What is known of an issue opened as `known` says, once `activity` has been looked at for
/// updates by anyone but `me`. `None` when nothing was found but `activity` does not reach
/// back far enough to rule it out.
pub fn look_for_update(
    known: OpenedIssue,
    activity: &IssueActivity,
    me: &UserAccountId,
) -> Option<OpenedIssue> {
    let someone_else = |user: Option<&UserRef>| user.is_none_or(|u| &u.account_id != me);
    let updates = activity
        .history
        .iter()
        .filter(|entry| someone_else(entry.author.as_ref()))
        .filter(|entry| entry.items.iter().any(|item| update_field(item).is_some()))
        .map(|entry| entry.created_at);
    let comments = activity
        .comments
        .iter()
        .filter(|comment| someone_else(Some(&comment.author)))
        .map(|comment| comment.created_at);
    let since = known.checked_through.max(Some(known.seen_through));
    let changed_at = updates.chain(comments).filter(|at| Some(*at) > since).max();

    let seen_before = |at: DateTime<Utc>| at != UNKNOWN_TIME && Some(at) <= since;
    let history_settled =
        activity.history_complete || activity.history.iter().any(|e| seen_before(e.created_at));
    let comments_settled =
        activity.comments_complete || activity.comments.iter().any(|c| seen_before(c.created_at));
    (history_settled && comments_settled || changed_at.is_some()).then(|| {
        known.merged(OpenedIssue {
            checked_through: Some(activity.updated_at),
            changed_at,
            ..known
        })
    })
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
        let updates: Vec<_> = entry
            .items
            .iter()
            .filter_map(|item| Some((update_field(item)?, item)))
            .collect();
        if updates.is_empty() {
            continue;
        }
        for (field, item) in updates {
            let is_me = |id: &Option<String>| id.as_deref() == Some(me.as_str());
            match field {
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
                _ => {
                    if field == "description"
                        && mentions_in_text(item.to_string.as_deref(), me)
                        && !mentions_in_text(item.from_string.as_deref(), me)
                    {
                        kinds.insert(NotificationKind::Mentioned);
                    }
                    kinds.insert(NotificationKind::Updated);
                    fields.insert(item.field.clone());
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

    // An issue someone else created is news in itself. Jira records no changelog entry for an
    // assignee set when the issue is created, so that is read from the issue.
    if issue.created_at > after && !by_me(issue.reporter.as_ref()) {
        if by_me(issue.assignee.as_ref()) {
            kinds.insert(NotificationKind::Assigned);
        }
        kinds.insert(NotificationKind::Created);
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
/// or, when the user had read it, started again unread and marked as updated. `sources` are
/// the sources this check matched it through; they accumulate as the kinds do.
pub fn merge(
    existing: Option<&IssueNotification>,
    issue: &Issue,
    detected: Detected,
    sources: &BTreeSet<NotificationSource>,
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
        sources: sources.clone(),
    };
    match existing {
        None => fresh(detected.kinds.clone(), false),
        Some(read) if !read.is_unread() => fresh(detected.kinds.clone(), true),
        Some(unread) => {
            let mut kinds = unread.kinds.clone();
            kinds.extend(detected.kinds.iter().copied());
            let mut matched = unread.sources.clone();
            matched.extend(sources.iter().cloned());
            if detected.changed_at >= unread.changed_at {
                IssueNotification {
                    sources: matched,
                    ..fresh(kinds, unread.updated_since_read)
                }
            } else {
                IssueNotification {
                    kinds,
                    sources: matched,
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
                field_id: Some(field.into()),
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

    fn project(key: &str, favourite: bool) -> Project {
        Project {
            id: ProjectId::new(format!("id-{key}")),
            key: ProjectKey::new(key),
            name: key.into(),
            project_type_key: None,
            style: None,
            avatar_url: None,
            is_favourite: favourite,
            starred_in_jira: false,
        }
    }

    fn view(id: &str, jql: &str) -> SavedView {
        SavedView {
            id: SavedViewId::new(id),
            name: id.into(),
            jql: jql.into(),
            project_key: None,
            columns: Vec::new(),
            group_by: None,
            created_at: at(0),
        }
    }

    fn enabled(sources: &[NotificationSource]) -> NotificationSources {
        let mut all = NotificationSources::default();
        for source in sources {
            all.enable(source.clone()).expect("room for the source");
        }
        all
    }

    fn project_source(key: &str) -> NotificationSource {
        NotificationSource::Project(ProjectKey::new(key))
    }

    fn view_source(id: &str) -> NotificationSource {
        NotificationSource::SavedView(SavedViewId::new(id))
    }

    /// A source's filter is bracketed, so an `OR` in it cannot reach past the window.
    #[test]
    fn a_source_search_brackets_its_filter() {
        assert_eq!(
            source_jql("assignee = empty OR priority = High", 6),
            "(assignee = empty OR priority = High) AND updated >= -6m ORDER BY updated DESC"
        );
    }

    /// Only enabled sources that still exist are searched, in the order enabled.
    #[test]
    fn source_queries_cover_enabled_sources_that_still_exist() {
        let sources = enabled(&[
            project_source("ARCH"),
            project_source("CORE"),
            view_source("v1"),
            view_source("gone"),
            view_source("bad"),
        ]);
        let projects = [project("ARCH", true), project("CORE", false)];
        let views = [
            view("v1", "status = Open ORDER BY rank"),
            view("bad", "summary ~ \"open"),
            view("unused", "status = Done"),
        ];
        let queries = source_queries(&sources, &projects, &views);
        assert_eq!(
            queries,
            vec![
                SourceQuery {
                    source: project_source("ARCH"),
                    filter: "project = \"ARCH\"".into()
                },
                SourceQuery {
                    source: view_source("v1"),
                    filter: "status = Open".into()
                },
            ]
        );
    }

    /// A saved view's filter is its JQL without its `ORDER BY`; there is none when the JQL
    /// cannot be read safely or holds nothing but an `ORDER BY`.
    #[test]
    fn a_saved_views_filter_is_its_jql_without_order_by() {
        assert_eq!(
            saved_view_filter(&view("v1", "status = Open ORDER BY rank")).as_deref(),
            Some("status = Open")
        );
        assert_eq!(saved_view_filter(&view("bad", "summary ~ \"open")), None);
        assert_eq!(saved_view_filter(&view("sorted", "ORDER BY created")), None);
    }

    /// A view with nothing but an `ORDER BY` has no filter, so it is not searched.
    #[test]
    fn a_view_with_no_filter_is_not_searched() {
        let sources = enabled(&[view_source("v1")]);
        let views = [view("v1", "ORDER BY created")];
        assert!(source_queries(&sources, &[], &views).is_empty());
    }

    /// Stored preferences holding more than the cap are searched only up to it.
    #[test]
    fn source_queries_stop_at_the_cap() {
        let sources = NotificationSources {
            enabled: (0..NotificationSources::MAX_ENABLED + 3)
                .map(|n| EnabledSource {
                    source: view_source(&format!("v{n:02}")),
                    desktop_alerts: false,
                })
                .collect(),
        };
        let views: Vec<_> = (0..NotificationSources::MAX_ENABLED + 3)
            .map(|n| view(&format!("v{n:02}"), "status = Open"))
            .collect();
        let queries = source_queries(&sources, &[], &views);
        assert_eq!(queries.len(), NotificationSources::MAX_ENABLED);
        assert_eq!(queries[0].source, view_source("v00"));
    }

    /// Sources accumulate while the notification is unread and start again once it was read.
    #[test]
    fn sources_accumulate_while_unread_and_restart_after_reading() {
        let this_check: BTreeSet<_> = [project_source("ARCH")].into_iter().collect();
        let unread = merge(
            None,
            &issue(-100),
            detected(1, &[NotificationKind::Commented]),
            &for_you_only(),
        );
        let more = merge(
            Some(&unread),
            &issue(-100),
            detected(2, &[NotificationKind::Updated]),
            &this_check,
        );
        assert_eq!(
            more.sources,
            [NotificationSource::ForYou, project_source("ARCH")]
                .into_iter()
                .collect()
        );

        let read = IssueNotification {
            read_at: Some(at(3)),
            ..more
        };
        let again = merge(
            Some(&read),
            &issue(-100),
            detected(4, &[NotificationKind::Updated]),
            &[view_source("v1")].into_iter().collect(),
        );
        assert_eq!(again.sources, [view_source("v1")].into_iter().collect());
    }

    fn created_by(reporter: &str, assignee: Option<&str>) -> Issue {
        Issue {
            reporter: Some(user(reporter)),
            assignee: assignee.map(user),
            ..issue(10)
        }
    }

    /// An issue someone else created is a notification of its own, though nothing else has
    /// happened to it yet.
    #[test]
    fn an_issue_someone_else_created_is_reported_as_created() {
        let found = detect(&created_by("ada", None), &[], &[], &me(), at(0)).expect("created");
        assert_eq!(found.kinds, kinds(&[NotificationKind::Created]));
        assert_eq!(found.actor, Some(user("ada")));
        assert_eq!(found.changed_at, at(10));
        assert!(detect(&created_by("ada", None), &[], &[], &me(), at(10)).is_none());
    }

    #[test]
    fn an_issue_the_user_created_is_not_reported() {
        assert!(detect(&created_by("me", None), &[], &[], &me(), at(0)).is_none());
    }

    #[test]
    fn an_issue_created_assigned_to_the_user_is_assigned_and_created() {
        let found =
            detect(&created_by("ada", Some("me")), &[], &[], &me(), at(0)).expect("created");
        assert_eq!(
            found.kinds,
            kinds(&[NotificationKind::Assigned, NotificationKind::Created])
        );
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
    /// for the assignment, so its creation counts as assigning it, as well as creating it.
    #[test]
    fn an_issue_created_already_assigned_to_the_user_is_an_assignment() {
        let mut created = issue(3);
        created.assignee = Some(user("me"));
        let found = detect(&created, &[], &[], &me(), at(0)).expect("activity");
        assert_eq!(
            found.kinds,
            kinds(&[NotificationKind::Assigned, NotificationKind::Created])
        );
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
            &[change(5, "cy", "duedate", None, Some("x"))],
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

    /// The changes agreed to count (#33), and some of those that do not, as Jira names them.
    #[test]
    fn only_changes_that_count_as_updates_are_reported() {
        let found = |field: &str| {
            let history = [change(1, "bo", field, Some("a"), Some("b"))];
            detect(&issue(-100), &history, &[], &me(), at(0))
        };
        for field in [
            "status",
            "assignee",
            "priority",
            "summary",
            "description",
            "resolution",
            "fixVersions",
            "duedate",
        ] {
            assert!(found(field).is_some(), "{field}");
        }
        for field in [
            "customfield_10019",
            "watches",
            "labels",
            "components",
            "worklogId",
            "timespent",
            "timeestimate",
        ] {
            assert_eq!(found(field), None, "{field}");
        }
    }

    /// A change that does not count neither names the notification's actor and time, nor hides
    /// one that does in the same entry. Fields go by their ID, as their names differ from it.
    #[test]
    fn a_change_that_does_not_count_is_left_out_of_the_notification() {
        let mut release = change(1, "bo", "Fix Version", None, Some("1"));
        release.items[0].field_id = Some("fixVersions".into());
        release
            .items
            .extend(change(1, "bo", "labels", None, Some("x")).items);
        let rank = change(3, "cy", "Rank", None, None);
        let found = detect(&issue(-100), &[release, rank], &[], &me(), at(0)).expect("activity");
        assert_eq!(found.detail.as_deref(), Some("Changed Fix Version"));
        assert_eq!(found.changed_at, at(1));
        assert_eq!(
            found.actor.map(|a| a.account_id),
            Some(UserAccountId::new("bo"))
        );
    }

    /// An entry without a field ID, as in a cache from before it was kept, goes by its name.
    #[test]
    fn a_field_without_an_id_goes_by_its_name() {
        let mut unnamed = change(1, "bo", "status", None, Some("Done"));
        unnamed.items[0].field_id = None;
        assert!(detect(&issue(-100), &[unnamed], &[], &me(), at(0)).is_some());
    }

    /// All there is of an issue's activity, last changed at minute 50.
    fn activity(history: Vec<HistoryEntry>, comments: Vec<Comment>) -> IssueActivity {
        IssueActivity {
            issue: IssueId::new("10001"),
            updated_at: at(50),
            history,
            history_complete: true,
            comments,
            comments_complete: true,
        }
    }

    fn known(seen: i64, checked: Option<i64>, changed: Option<i64>) -> OpenedIssue {
        OpenedIssue {
            seen_through: at(seen),
            checked_through: checked.map(at),
            changed_at: changed.map(at),
        }
    }

    #[test]
    fn the_newest_update_by_someone_else_is_found() {
        let look = |history, comments| {
            look_for_update(known(10, None, None), &activity(history, comments), &me())
        };
        let status = |minute, by| change(minute, by, "status", None, Some("Done"));
        let labels = |minute, by| change(minute, by, "labels", None, Some("x"));
        let none = Some(known(10, Some(50), None));
        let found = |minute| Some(known(10, Some(50), Some(minute)));

        assert_eq!(look(vec![], vec![]), none);
        assert_eq!(
            look(vec![status(20, "me")], vec![comment(30, "me", &[])]),
            none
        );
        assert_eq!(look(vec![labels(20, "bo")], vec![]), none);
        assert_eq!(
            look(vec![status(10, "bo")], vec![comment(9, "bo", &[])]),
            none
        );
        // In either order, as Jira sends the newest first in some answers and last in others.
        let history = vec![status(40, "me"), status(30, "bo"), status(20, "bo")];
        assert_eq!(look(history, vec![comment(25, "bo", &[])]), found(30));
        let history = vec![status(20, "bo"), status(30, "bo"), labels(45, "bo")];
        assert_eq!(look(history, vec![comment(35, "bo", &[])]), found(35));
    }

    /// Where older entries may be missing, finding nothing settles it only if those read go
    /// back to what has been seen, or looked at, already.
    #[test]
    fn nothing_found_settles_nothing_unless_all_since_was_read() {
        let labels = |minute| change(minute, "bo", "labels", None, Some("x"));
        let look = |known, cut_history: bool, oldest_change, oldest_comment| {
            let mut activity = activity(
                vec![labels(40), labels(oldest_change)],
                vec![comment(40, "me", &[]), comment(oldest_comment, "me", &[])],
            );
            activity.history_complete = !cut_history;
            activity.comments_complete = cut_history;
            look_for_update(known, &activity, &me())
        };
        let (opened, none) = (known(10, None, None), Some(known(10, Some(50), None)));
        for cut_history in [true, false] {
            assert_eq!(look(opened, cut_history, 11, 11), None, "{cut_history}");
        }
        assert_eq!(look(opened, true, 10, 11), none);
        assert_eq!(look(opened, false, 11, 10), none);
        let looked_at = known(10, Some(20), None);
        assert_eq!(look(looked_at, true, 20, 21), none);
        assert_eq!(look(looked_at, true, 21, 21), None);

        // A comment whose time Jira sent unreadable says nothing of how far back they go.
        let mut undated = activity(vec![], vec![comment(40, "me", &[])]);
        undated.comments[0].created_at = UNKNOWN_TIME;
        undated.comments_complete = false;
        assert_eq!(look_for_update(opened, &undated, &me()), None);

        // Something found is enough, however little was read.
        let mut found = activity(vec![change(30, "bo", "status", None, None)], vec![]);
        found.history_complete = false;
        found.comments_complete = false;
        assert_eq!(
            look_for_update(opened, &found, &me()),
            Some(known(10, Some(50), Some(30)))
        );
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
            &for_you_only(),
        );
        assert!(first.is_unread() && !first.updated_since_read);
        assert_eq!(first.issue_key, IssueKey::new("ARCH-1"));
        assert_eq!(first.actor_name.as_deref(), Some("User bo"));

        let more = merge(
            Some(&first),
            &issue(-100),
            detected(2, &[NotificationKind::StatusChanged]),
            &for_you_only(),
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
            &for_you_only(),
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
            &for_you_only(),
        );
        assert_eq!(cutoff(&checkpoint, Some(&recorded)), at(58));
        let older = merge(
            None,
            &issue(-100),
            detected(10, &[NotificationKind::Updated]),
            &for_you_only(),
        );
        assert_eq!(cutoff(&checkpoint, Some(&older)), at(60 - OVERLAP_MINUTES));
    }
}
