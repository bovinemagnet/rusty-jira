//! Notification checks (#32): finding what others changed on the issues the signed-in user is
//! involved in, and keeping the result. The rules are the pure functions in
//! [`crate::notifications`]; ADR-012 records the design.

use super::*;
use crate::demo::demo_notifications;
use crate::notifications::{
    SourceQuery, cutoff, detect, merge, source_jql, watch_jql, window_minutes,
};
use chrono::DateTime;
use std::collections::{BTreeMap, BTreeSet};

/// How one notification check went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationCheck {
    /// Not run: the demo workspace, offline, or a check already under way.
    Skipped,
    /// Ran. `complete` says whether every changed issue was looked at; only then does the
    /// checkpoint move on.
    Checked { complete: bool },
}

/// What one notification check found and kept, and how it ended. A check stopped by a
/// failure still reports what it kept before stopping, as the next check will not find it
/// again.
#[derive(Debug, Clone)]
pub struct CheckReport {
    /// The activity the check kept, one per issue.
    pub activity: Vec<NewActivity>,
    pub result: Result<NotificationCheck, JiraError>,
    /// The sources whose search Jira refused this check, in the order they were given, for
    /// example a saved view whose JQL is no longer valid. The check went on without them.
    pub skipped_sources: Vec<NotificationSource>,
}

/// New activity on one issue, found by one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewActivity {
    /// The issue's notification, with every kind gathered since it was last read.
    pub notification: IssueNotification,
    /// The kinds this check found, for saying what is new.
    pub kinds: BTreeSet<NotificationKind>,
    /// The sources this check matched the issue by.
    pub sources: BTreeSet<NotificationSource>,
}

/// Issues per page of the watch search.
const WATCH_PAGE_SIZE: u32 = 50;
/// Pages of the watch search one check reads at most.
const MAX_WATCH_PAGES: usize = 4;
/// Issues in the one page of a source's search. Further matches are not reported, and do not
/// hold the check back (ADR-012).
const SOURCE_PAGE_SIZE: u32 = 20;
/// The newest comments read per changed issue.
const COMMENTS_PER_ISSUE: u32 = 20;
/// The fields the watch search asks for: enough to recognise an issue and its changes.
const WATCH_FIELDS: [&str; 5] = ["summary", "assignee", "reporter", "created", "updated"];

/// Notifications kept in memory: the demo workspace's, and a site's whose cache policy is
/// `Disabled`. They belong to one session and are forgotten when it changes.
#[derive(Default)]
pub(super) struct NotificationMemory {
    session: Option<Generation>,
    notifications: Vec<IssueNotification>,
    checkpoint: Option<NotificationCheckpoint>,
}

/// The parts of the session a notification call needs, read under one lock.
struct Parts {
    session: Generation,
    tenant: TenantKey,
    in_memory: bool,
    is_demo: bool,
    offline: bool,
    gateway: Arc<dyn JiraGateway>,
    me: UserAccountId,
}

impl WorkspaceService {
    /// Checks Jira for changes by others to the issues the signed-in user is assigned to,
    /// reported or watches, since the last complete check, and records them. The first check
    /// on a site only marks where checking starts. Nothing is sent offline, in the demo
    /// workspace or while another check runs. A rate limit or failure stops the check: what
    /// was found is kept and reported with the error, and the next check covers the same window.
    pub async fn check_notifications(&self) -> CheckReport {
        let session = self.notification_parts().await.session;
        self.check_notifications_with(session, Vec::new()).await
    }

    /// As [`Self::check_notifications`], also searching each of `sources` (one page each, over
    /// the same window) for changes by others. An issue found by several searches is read and
    /// kept once. A source Jira refuses is skipped and named in the report; any other failure
    /// stops the check. `sources` were worked out under `session`
    /// ([`ConnectionSnapshot::session`]); if the session has changed since, they may belong to
    /// another site, so none is searched and only the "For you" check runs.
    pub async fn check_notifications_with(
        &self,
        session: Generation,
        sources: Vec<SourceQuery>,
    ) -> CheckReport {
        let mut activity = Vec::new();
        let mut skipped_sources = Vec::new();
        let result = self
            .run_notification_check(session, &sources, &mut activity, &mut skipped_sources)
            .await;
        CheckReport {
            activity,
            result,
            skipped_sources,
        }
    }

    /// Runs a check, setting `kept` to the activity it stored and `skipped` to the sources
    /// Jira refused.
    async fn run_notification_check(
        &self,
        session: Generation,
        sources: &[SourceQuery],
        kept: &mut Vec<NewActivity>,
        skipped: &mut Vec<NotificationSource>,
    ) -> Result<NotificationCheck, JiraError> {
        let Ok(_running) = self.notification_check.try_lock() else {
            return Ok(NotificationCheck::Skipped);
        };
        let parts = self.notification_parts().await;
        if parts.is_demo || parts.offline {
            return Ok(NotificationCheck::Skipped);
        }
        // Sources worked out for another session may name another site's projects and views.
        let sources = if parts.session == session {
            sources
        } else {
            &[]
        };
        let now = Utc::now();
        let Some(checkpoint) = self.stored_checkpoint(&parts).await? else {
            let start = NotificationCheckpoint {
                checked_at: now,
                seen_through: now,
            };
            self.keep_check(&parts, &[], Some(start)).await?;
            return Ok(NotificationCheck::Checked { complete: true });
        };
        let existing: HashMap<IssueKey, IssueNotification> = self
            .listed_notifications(&parts)
            .await?
            .into_iter()
            .map(|n| (n.issue_key.clone(), n))
            .collect();

        let window = window_minutes(checkpoint.checked_at, now);
        let mut query = IssueQuery {
            jql: watch_jql(window),
            next_page_token: None,
            max_results: WATCH_PAGE_SIZE,
            fields: WATCH_FIELDS.iter().map(|f| (*f).to_owned()).collect(),
            reconcile_issues: Vec::new(),
        };
        // Each changed issue once, with the searches that found it.
        let mut matched: BTreeMap<IssueKey, (Issue, BTreeSet<NotificationSource>)> =
            BTreeMap::new();
        let mut complete = false;
        for _ in 0..MAX_WATCH_PAGES {
            let page = parts.gateway.search(query.clone()).await?;
            for issue in page.issues {
                matched
                    .entry(issue.key.clone())
                    .or_insert_with(|| (issue, BTreeSet::new()))
                    .1
                    .insert(NotificationSource::ForYou);
            }
            match page.next_page_token {
                Some(token) if !page.is_last => query.next_page_token = Some(token),
                _ => {
                    complete = true;
                    break;
                }
            }
        }
        for source in sources {
            let search = IssueQuery {
                jql: source_jql(&source.filter, window),
                next_page_token: None,
                max_results: SOURCE_PAGE_SIZE,
                fields: WATCH_FIELDS.iter().map(|f| (*f).to_owned()).collect(),
                reconcile_issues: Vec::new(),
            };
            match parts.gateway.search(search).await {
                Ok(page) => {
                    for issue in page.issues {
                        matched
                            .entry(issue.key.clone())
                            .or_insert_with(|| (issue, BTreeSet::new()))
                            .1
                            .insert(source.source.clone());
                    }
                }
                Err(JiraError::Validation { .. } | JiraError::ClientError { status: 400, .. }) => {
                    // Not the source's name or JQL: either may be private.
                    warn!("a notification source's search was refused and is skipped");
                    skipped.push(source.source.clone());
                }
                Err(error) => return Err(error),
            }
        }

        let mut found = Vec::new();
        let mut read = Vec::new();
        let mut seen_through: DateTime<Utc> = checkpoint.seen_through;
        let mut failure = None;
        for (issue, found_by) in matched.values() {
            let prior = existing.get(&issue.key);
            let after = cutoff(&checkpoint, prior);
            if issue.updated_at > after {
                let key = issue.key.as_str();
                let activity = async {
                    let history = parts.gateway.recent_changelog(key).await?;
                    let comments = parts
                        .gateway
                        .recent_comments(key, COMMENTS_PER_ISSUE)
                        .await?;
                    Ok::<_, JiraError>((history, comments))
                }
                .await;
                match activity {
                    Ok((history, comments)) => {
                        if let Some(detected) = detect(issue, &history, &comments, &parts.me, after)
                        {
                            let kinds = detected.kinds.clone();
                            found.push(NewActivity {
                                notification: merge(prior, issue, detected, found_by),
                                kinds,
                                sources: found_by.clone(),
                            });
                        }
                        read.push(IssueActivity {
                            issue: issue.id.clone(),
                            updated_at: issue.updated_at,
                            history,
                            // The gateway gives only the newest, and does not say if that is all.
                            history_complete: false,
                            comments_complete: comments.len() < COMMENTS_PER_ISSUE as usize,
                            comments,
                        });
                    }
                    // An issue the user can no longer see is skipped, not retried forever.
                    Err(JiraError::Forbidden(_) | JiraError::NotFound(_)) => {}
                    Err(error) => {
                        complete = false;
                        failure = Some(error);
                        break;
                    }
                }
            }
            seen_through = seen_through.max(issue.updated_at);
        }

        let next = complete.then_some(NotificationCheckpoint {
            checked_at: now,
            seen_through,
        });
        let notifications: Vec<IssueNotification> =
            found.iter().map(|a| a.notification.clone()).collect();
        if self.keep_check(&parts, &notifications, next).await? {
            *kept = found;
        }
        // The lists highlight the same changes (#33), which need not be read again for them.
        if let Err(error) = self.look_for_updates(parts.session, &parts.me, &read).await {
            warn!(%error, "what a notification check read was not kept for the lists");
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(NotificationCheck::Checked { complete }),
        }
    }

    /// The signed-in user's notifications, newest change first.
    pub async fn notifications(&self) -> Result<Vec<IssueNotification>, JiraError> {
        let parts = self.notification_parts().await;
        let mut listed = self.listed_notifications(&parts).await?;
        listed.sort_by_key(|n| std::cmp::Reverse(n.changed_at));
        Ok(listed)
    }

    /// Marks the notification for `key` read, or unread.
    pub async fn mark_notification_read(
        &self,
        key: &IssueKey,
        read: bool,
    ) -> Result<(), JiraError> {
        let parts = self.notification_parts().await;
        let read_at = read.then(Utc::now);
        if parts.in_memory {
            return self.with_memory(&parts, |memory| {
                for n in memory
                    .notifications
                    .iter_mut()
                    .filter(|n| &n.issue_key == key)
                {
                    n.read_at = read_at;
                }
            });
        }
        self.storage
            .set_notification_read(parts.tenant, key.clone(), read_at)
            .await
    }

    /// Marks every notification read.
    pub async fn mark_all_notifications_read(&self) -> Result<(), JiraError> {
        let parts = self.notification_parts().await;
        let now = Utc::now();
        if parts.in_memory {
            return self.with_memory(&parts, |memory| {
                for n in memory.notifications.iter_mut().filter(|n| n.is_unread()) {
                    n.read_at = Some(now);
                }
            });
        }
        self.storage
            .mark_all_notifications_read(parts.tenant, now)
            .await
    }

    async fn notification_parts(&self) -> Parts {
        let s = self.session.read().await;
        Parts {
            session: Generation(s.site_changes),
            tenant: s.site.tenant_key(),
            in_memory: s.is_demo || s.site.cache_config.policy == CachePolicy::Disabled,
            is_demo: s.is_demo,
            offline: s.offline,
            gateway: s.gateway.clone(),
            me: s.identity.account_id.clone(),
        }
    }

    async fn listed_notifications(
        &self,
        parts: &Parts,
    ) -> Result<Vec<IssueNotification>, JiraError> {
        if parts.in_memory {
            self.with_memory(parts, |memory| memory.notifications.clone())
        } else {
            self.storage.notifications(parts.tenant.clone()).await
        }
    }

    async fn stored_checkpoint(
        &self,
        parts: &Parts,
    ) -> Result<Option<NotificationCheckpoint>, JiraError> {
        if parts.in_memory {
            self.with_memory(parts, |memory| memory.checkpoint)
        } else {
            self.storage
                .notification_checkpoint(parts.tenant.clone())
                .await
        }
    }

    /// Keeps a check's `found` notifications and, after a complete check, its `checkpoint`,
    /// unless the session has changed since the check started: its site may have been signed
    /// out of and purged meanwhile. The session is held while writing, so it cannot change
    /// part-way. Says whether they were kept.
    async fn keep_check(
        &self,
        parts: &Parts,
        found: &[IssueNotification],
        checkpoint: Option<NotificationCheckpoint>,
    ) -> Result<bool, JiraError> {
        let session = self.session.read().await;
        if Generation(session.site_changes) != parts.session {
            return Ok(false);
        }
        if parts.in_memory {
            self.with_memory(parts, |memory| {
                for n in found {
                    memory
                        .notifications
                        .retain(|kept| kept.issue_key != n.issue_key);
                    memory.notifications.push(n.clone());
                }
                if checkpoint.is_some() {
                    memory.checkpoint = checkpoint;
                }
            })?;
            return Ok(true);
        }
        self.storage
            .upsert_notifications(parts.tenant.clone(), found.to_vec())
            .await?;
        if let Some(checkpoint) = checkpoint {
            self.storage
                .save_notification_checkpoint(parts.tenant.clone(), checkpoint)
                .await?;
        }
        Ok(true)
    }

    /// Runs `f` on the in-memory notifications of `parts`'s session, starting them afresh
    /// (with the demo's synthetic ones in the demo workspace) when the session has changed.
    fn with_memory<R>(
        &self,
        parts: &Parts,
        f: impl FnOnce(&mut NotificationMemory) -> R,
    ) -> Result<R, JiraError> {
        let mut memory = self
            .notification_memory
            .lock()
            .map_err(|_| JiraError::Storage("notifications in memory are unavailable".into()))?;
        if memory.session != Some(parts.session) {
            *memory = NotificationMemory {
                session: Some(parts.session),
                notifications: if parts.is_demo {
                    demo_notifications(Utc::now())
                } else {
                    Vec::new()
                },
                checkpoint: None,
            };
        }
        Ok(f(&mut memory))
    }
}
