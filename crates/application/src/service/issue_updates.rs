//! Finding which opened issues others have changed since, so that a list can highlight them
//! (#33). Only issues whose `updated_at` moved are asked about, in one bounded request, and
//! what is found is kept, so each change is asked about once.

use super::{IssueDetailBundle, WorkspaceService};
use crate::notifications::look_for_update;
use chrono::{DateTime, Utc};
use rusty_jira_domain::{
    Generation, Issue, IssueActivity, IssueId, JiraError, MAX_ACTIVITY_ISSUES, OpenedIssue,
    UNKNOWN_TIME, UserAccountId,
};
use std::collections::HashMap;

impl IssueDetailBundle {
    /// The last of the issue's changes that is shown, by Jira's clock: a change after it has
    /// not been seen.
    pub fn seen_through(&self) -> DateTime<Utc> {
        let history = self.history.iter().map(|entry| entry.created_at);
        let comments = self.comments.iter().map(|comment| comment.created_at);
        let last = history
            .chain(comments)
            .fold(self.issue.updated_at, DateTime::max);
        if last == UNKNOWN_TIME {
            Utc::now()
        } else {
            last
        }
    }
}

impl WorkspaceService {
    /// Looks at what others did to those of `issues`, just listed, that the user has opened
    /// and that changed since, and returns what is now known of them. At most
    /// [`MAX_ACTIVITY_ISSUES`] are looked at, the most recently changed first; the rest are
    /// left for the next time. Nothing is asked offline. Stops with
    /// [`JiraError::Cancelled`] when the user leaves `session`'s site.
    pub async fn find_updates(
        &self,
        session: Generation,
        issues: &[Issue],
    ) -> Result<HashMap<IssueId, OpenedIssue>, JiraError> {
        let (gateway, me, offline, ended) = {
            let s = self.session.read().await;
            if Generation(s.site_changes) != session {
                return Err(JiraError::Cancelled);
            }
            (
                s.gateway.clone(),
                s.identity.account_id.clone(),
                s.offline,
                s.ended.clone(),
            )
        };
        if offline {
            return Ok(HashMap::new());
        }
        let ids = issues.iter().map(|issue| issue.id.clone()).collect();
        let opened = self.opened_issues(session, ids).await?;
        let mut moved: Vec<&Issue> = issues
            .iter()
            .filter(|issue| {
                opened.get(&issue.id).is_some_and(|known| {
                    issue.updated_at > known.seen_through
                        && Some(issue.updated_at) > known.checked_through
                })
            })
            .collect();
        moved.sort_by_key(|issue| std::cmp::Reverse(issue.updated_at));
        moved.truncate(MAX_ACTIVITY_ISSUES);
        if moved.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<IssueId> = moved.iter().map(|issue| issue.id.clone()).collect();
        // The session is not held meanwhile, or leaving it would wait for Jira.
        let activity = tokio::select! {
            biased;
            () = ended.cancelled() => return Err(JiraError::Cancelled),
            read = gateway.recent_activity(&ids) => read?,
        };
        self.look_for_updates(session, &me, &activity).await
    }

    /// Records what `activity` says others did to the issues the user has opened, and returns
    /// what is now known of them.
    pub(super) async fn look_for_updates(
        &self,
        session: Generation,
        me: &UserAccountId,
        activity: &[IssueActivity],
    ) -> Result<HashMap<IssueId, OpenedIssue>, JiraError> {
        let ids = activity.iter().map(|read| read.issue.clone()).collect();
        let opened = self.opened_issues(session, ids).await?;
        let found: HashMap<IssueId, OpenedIssue> = activity
            .iter()
            .filter_map(|read| {
                let known = look_for_update(*opened.get(&read.issue)?, read, me)?;
                Some((read.issue.clone(), known))
            })
            .collect();
        if !found.is_empty() {
            self.record_issue_checks(session, found.clone()).await?;
        }
        Ok(found)
    }
}
