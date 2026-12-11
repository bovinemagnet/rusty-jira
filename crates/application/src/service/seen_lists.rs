//! What the user has seen of each issue list, so that issues new to it can be highlighted
//! (#33). It is stored for the site and account, or kept in memory for the session where the
//! cache policy is `Disabled`.

use super::{ActiveSession, WorkspaceService};
use chrono::{DateTime, Utc};
use rusty_jira_domain::{
    CachePolicy, Generation, Issue, IssueId, JiraError, ListSeen, TenantKey, seen_as_of,
};
use std::collections::{HashMap, HashSet};
use tokio::sync::RwLockReadGuard;

/// What has been seen in a session whose cache policy is `Disabled`, forgotten when it changes.
#[derive(Default)]
pub(super) struct SeenMemory {
    session: Option<Generation>,
    lists: HashMap<String, DateTime<Utc>>,
    opened: HashSet<IssueId>,
}

/// The session a call was made for, held so that it cannot end part-way through a write.
struct Seen<'a> {
    _held: RwLockReadGuard<'a, ActiveSession>,
    tenant: TenantKey,
    policy: CachePolicy,
}

impl Seen<'_> {
    fn in_memory(&self) -> bool {
        self.policy == CachePolicy::Disabled
    }
}

impl WorkspaceService {
    /// What the user has seen of `list`, and which of `issues`, just read from it, they have
    /// opened. The first time a list is viewed it counts as seen, with nothing new in it.
    /// Says nothing has been seen of it if `session` has ended.
    pub async fn view_list(
        &self,
        session: Generation,
        list: &str,
        issues: &[Issue],
    ) -> Result<ListSeen, JiraError> {
        let Some(held) = self.hold_session(session).await else {
            return Ok(ListSeen::default());
        };
        let first_seen = seen_as_of(Utc::now(), issues);
        let ids = issues.iter().map(|issue| issue.id.clone());
        if held.in_memory() {
            return self.with_seen_memory(session, |memory| ListSeen {
                since: Some(*memory.lists.entry(list.to_owned()).or_insert(first_seen)),
                opened: ids.filter(|id| memory.opened.contains(id)).collect(),
            });
        }
        let mut seen = self
            .storage
            .list_seen(held.tenant.clone(), list.to_owned(), ids.collect())
            .await?;
        if seen.since.is_none() {
            self.storage
                .start_list(
                    held.tenant.clone(),
                    held.policy,
                    list.to_owned(),
                    first_seen,
                )
                .await?;
            seen.since = Some(first_seen);
        }
        Ok(seen)
    }

    /// Records that the user has seen everything in `list` as of `at`. Does nothing if
    /// `session` has ended.
    pub async fn mark_list_seen(
        &self,
        session: Generation,
        list: &str,
        at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        let Some(held) = self.hold_session(session).await else {
            return Ok(());
        };
        if held.in_memory() {
            return self.with_seen_memory(session, |memory| {
                memory.lists.insert(list.to_owned(), at);
            });
        }
        self.storage
            .mark_list_seen(held.tenant.clone(), held.policy, list.to_owned(), at)
            .await
    }

    /// Records that the user opened `issue`, so no list highlights it as new. Does nothing if
    /// `session` has ended.
    pub async fn mark_issue_seen(
        &self,
        session: Generation,
        issue: IssueId,
    ) -> Result<(), JiraError> {
        let Some(held) = self.hold_session(session).await else {
            return Ok(());
        };
        if held.in_memory() {
            return self.with_seen_memory(session, |memory| {
                memory.opened.insert(issue);
            });
        }
        self.storage
            .mark_issue_seen(held.tenant.clone(), held.policy, issue, Utc::now())
            .await
    }

    /// The active session, held, if it is still `session`: its site may have been signed out
    /// of and purged since.
    async fn hold_session(&self, session: Generation) -> Option<Seen<'_>> {
        let held = self.session.read().await;
        (Generation(held.site_changes) == session).then(|| Seen {
            tenant: held.site.tenant_key(),
            policy: held.site.cache_config.policy,
            _held: held,
        })
    }

    /// Runs `f` on what `session` keeps in memory, starting afresh when the session changed.
    fn with_seen_memory<R>(
        &self,
        session: Generation,
        f: impl FnOnce(&mut SeenMemory) -> R,
    ) -> Result<R, JiraError> {
        let mut memory = self
            .seen_memory
            .lock()
            .map_err(|_| JiraError::Storage("what was seen of each list is unavailable".into()))?;
        if memory.session != Some(session) {
            *memory = SeenMemory {
                session: Some(session),
                ..SeenMemory::default()
            };
        }
        Ok(f(&mut memory))
    }
}
