//! The Favourites list (#3): the favourite issues found, in the cache or in Jira, and those
//! that could not be, with the reason, so none of them silently disappears.

use super::{KEYED_LIST_LIMIT, KeyedLookup, WorkspaceService};
use rusty_jira_domain::{IssueKey, IssuePage, JiraError};
use std::collections::HashSet;

/// Why a favourite issue is not listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FavouriteUnavailable {
    /// Jira answered without it: deleted, moved, or no longer visible to this account.
    NotReturned,
    /// Not cached, and Jira could not be read: offline, the read failed, or Jira could not
    /// return it.
    NotRead,
}

/// The Favourites list: the issues found, then each favourite that was not, latest marked
/// first.
#[derive(Debug, Clone)]
pub struct FavouriteIssues {
    pub page: IssuePage,
    pub unavailable: Vec<(IssueKey, FavouriteUnavailable)>,
}

impl WorkspaceService {
    /// The favourite issues, at most the first [`KEYED_LIST_LIMIT`], read as
    /// [`Self::load_issues_by_keys`] reads them. Unlike that list, a failed read is not an
    /// error even with nothing cached: each favourite not found is named instead, with the
    /// reason. Only a rejected sign-in or access, a refused offline read, or a local cache
    /// failure is an error.
    pub async fn load_favourite_issues(&self) -> Result<FavouriteIssues, JiraError> {
        let keys = self.list_favourite_issues().await?;
        let keys = &keys[..keys.len().min(KEYED_LIST_LIMIT)];
        let (page, lookup) = self.read_keyed_issues(keys).await?;
        let reason = match lookup {
            KeyedLookup::Answered => FavouriteUnavailable::NotReturned,
            KeyedLookup::NotAsked | KeyedLookup::Failed(_) => FavouriteUnavailable::NotRead,
        };
        let listed: HashSet<String> = page
            .issues
            .iter()
            .map(|issue| issue.key.as_str().to_uppercase())
            .collect();
        let unavailable = keys
            .iter()
            .filter(|key| !listed.contains(&key.as_str().to_uppercase()))
            .map(|key| (key.clone(), reason))
            .collect();
        Ok(FavouriteIssues { page, unavailable })
    }
}
