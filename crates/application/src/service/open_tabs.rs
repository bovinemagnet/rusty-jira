//! The issue tabs kept between sessions (#55): storing them for the session they were open
//! in, and reading them back at start-up in one keyed read, which says which tabs to drop.

use super::{KeyedLookup, WorkspaceService};
use rusty_jira_domain::{Generation, Issue, IssueKey, JiraError};
use std::collections::HashSet;
use tracing::debug;

/// The saved tabs' issues, as read back at start-up.
#[derive(Debug, Clone, Default)]
pub struct SavedTabs {
    /// The issues found, cached or in Jira, in the order asked.
    pub found: Vec<Issue>,
    /// The tabs to drop: Jira answered without them (deleted, or no longer shown to this
    /// account), or offline, they are not cached. A tab neither found nor dropped could not
    /// be checked, as when the read failed, and is kept.
    pub dropped: Vec<IssueKey>,
}

impl WorkspaceService {
    /// Stores `keys`, in tab order, the `active` tab and those `pinned` as the tabs to reopen,
    /// for the session they were open in; tabs open before the site changed are not stored for
    /// the site now active. Other preferences changed meanwhile are kept (#6).
    pub async fn save_open_tabs(
        &self,
        session: Generation,
        keys: Vec<IssueKey>,
        active: Option<IssueKey>,
        pinned: Vec<IssueKey>,
    ) -> Result<(), JiraError> {
        let tenant = {
            let s = self.session.read().await;
            if Generation(s.site_changes) != session {
                debug!("did not store tabs opened before the site changed");
                return Ok(());
            }
            s.site.tenant_key()
        };
        self.storage
            .update_preferences(tenant, move |prefs| {
                prefs.open_tab_keys = keys;
                prefs.active_tab_key = active;
                prefs.pinned_tab_keys = pinned;
            })
            .await
    }

    /// Reads the issues of the saved tabs `keys` for start-up, as Recent and Favourites are
    /// read: from the cache, with one bulk fetch for the rest. Only a rejected sign-in or
    /// access, a refused offline read, or a local cache failure is an error.
    pub async fn read_saved_tabs(&self, keys: &[IssueKey]) -> Result<SavedTabs, JiraError> {
        let (page, lookup) = self.read_keyed_issues(keys).await?;
        let found: HashSet<String> = page
            .issues
            .iter()
            .map(|issue| issue.key.as_str().to_uppercase())
            .collect();
        // Jira answered, or offline, could not be asked: what was not found cannot be read.
        let dropped = match lookup {
            KeyedLookup::Answered | KeyedLookup::NotAsked => keys
                .iter()
                .filter(|key| !found.contains(&key.as_str().to_uppercase()))
                .cloned()
                .collect(),
            KeyedLookup::Failed(_) => Vec::new(),
        };
        Ok(SavedTabs {
            found: page.issues,
            dropped,
        })
    }
}
