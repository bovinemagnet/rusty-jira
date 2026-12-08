//! Linking issues (#107): the site's link types, permission to link, and a link made from one
//! issue to another. Jira's answer to a link carries nothing, so the issues are read back to
//! show the link, and to find it when Jira does not say whether it was made.

use super::*;
use std::collections::BTreeMap;

/// What linking two issues did, once Jira confirmed it.
#[derive(Debug, Clone)]
pub struct LinkResult {
    /// The issue the link was made on, read back, unless that failed.
    pub issue: Option<Issue>,
    /// The other issue, read back, unless that failed.
    pub other: Option<Issue>,
    /// Whether the issue read back shows the link as asked, the other way round, or not yet.
    pub shown: LinkFound,
}

impl WorkspaceService {
    /// The site's issue link types.
    pub async fn link_types(&self) -> Result<Vec<IssueLinkType>, JiraError> {
        let gateway = self.online_gateway("list link types").await?;
        gateway.link_types().await
    }

    /// Whether the user may link issues in `project`.
    pub async fn can_link_issues(&self, project: &ProjectKey) -> Result<bool, JiraError> {
        let gateway = self
            .online_gateway("check permission to link issues")
            .await?;
        gateway.can_link_issues(project).await
    }

    /// Links `link.issue_key` to `link.other_key`, `session` and `site_id` being those the
    /// issue was loaded under, so a link started before the site changed is refused. Offline,
    /// and from an issue to itself, nothing is sent.
    ///
    /// Jira's answer carries nothing, so both issues are read back and cached, and the result
    /// says whether the issue shows the link as asked. Should Jira not say whether it made the
    /// link, it is not sent again: the issue's links are read, and if the link is not there,
    /// the outcome is reported as unknown.
    pub async fn link_issue(
        &self,
        session: Generation,
        site_id: &SiteId,
        link: NewIssueLink,
    ) -> Result<LinkResult, JiraError> {
        let (tenant, policy, offline, gateway) = self
            .write_session(session, site_id, &link.issue_key)
            .await?;
        if offline {
            return Err(JiraError::Offline {
                operation: format!("link {} to {}", link.issue_key, link.other_key),
            });
        }
        if link.issue_key == link.other_key {
            return Err(JiraError::Validation {
                message: "An issue cannot be linked to itself".into(),
                field_errors: BTreeMap::from([(
                    "issue".to_owned(),
                    format!("Choose an issue other than {}", link.issue_key),
                )]),
            });
        }
        let reread = |key: IssueKey| {
            let gateway = gateway.clone();
            async move {
                gateway
                    .issue(key.as_str())
                    .await
                    .inspect_err(|e| warn!(issue_key = %key, error = %e, "could not read a linked issue back"))
                    .ok()
            }
        };
        let issue = match gateway.link_issues(&link).await {
            Ok(()) => reread(link.issue_key.clone()).await,
            Err(JiraError::AmbiguousMutation(_)) => {
                warn!(issue_key = %link.issue_key, "Jira did not confirm a link; reading the issue's links");
                let issue = reread(link.issue_key.clone()).await;
                if issue
                    .as_ref()
                    .is_none_or(|i| link.found_in(&i.links) == LinkFound::Missing)
                {
                    return Err(JiraError::AmbiguousMutation(format!(
                        "{} does not show the link to {} yet. Check {} before linking again",
                        link.issue_key, link.other_key, link.issue_key
                    )));
                }
                issue
            }
            Err(other) => return Err(other),
        };
        let other = reread(link.other_key.clone()).await;
        for read in issue.iter().chain(other.iter()) {
            self.cache_confirmed_issue(&tenant, policy, read).await;
        }
        let shown = issue
            .as_ref()
            .map_or(LinkFound::Missing, |i| link.found_in(&i.links));
        if shown == LinkFound::Reversed {
            warn!(issue_key = %link.issue_key, "Jira recorded a link the other way round");
        }
        Ok(LinkResult {
            issue,
            other,
            shown,
        })
    }
}
