//! Creating issues (#107): the create metadata a New issue form is built from, the checks a
//! new issue passes before it is sent, the draft kept per project, and what happens when Jira
//! does not say whether it created the issue.

use super::*;
use chrono::DateTime;
use rusty_jira_search::escape_jql_string;

/// How far back, in minutes, the search for an issue Jira may have created looks.
const RECONCILE_WINDOW_MINUTES: u32 = 15;

/// How much earlier than it was sent, by this device's clock, an issue found by that search
/// may have been created and still be taken for it, allowing for the clocks differing.
const RECONCILE_CLOCK_SKEW: chrono::Duration = chrono::Duration::minutes(2);

impl WorkspaceService {
    /// The issue types `project`'s issues can be created with.
    pub async fn create_issue_types(
        &self,
        project: &ProjectKey,
    ) -> Result<Vec<CreateIssueType>, JiraError> {
        let gateway = self.online_gateway("list issue types").await?;
        gateway.create_issue_types(project).await
    }

    /// The fields an issue of type `issue_type_id` in `project` can be created with.
    pub async fn create_fields(
        &self,
        project: &ProjectKey,
        issue_type_id: &str,
    ) -> Result<Vec<FieldMeta>, JiraError> {
        let gateway = self
            .online_gateway("list the fields of a new issue")
            .await?;
        gateway.create_fields(project, issue_type_id).await
    }

    /// Whether the user may create issues in `project`.
    pub async fn can_create_issues(&self, project: &ProjectKey) -> Result<bool, JiraError> {
        let gateway = self
            .online_gateway("check permission to create issues")
            .await?;
        gateway.can_create_issues(project).await
    }

    /// Creates an issue, `session` and `site_id` being the [`ConnectionSnapshot`]'s when the
    /// form was opened, so an issue started before the site changed is refused.
    ///
    /// The request is checked against its type's create fields first (every required field
    /// filled in, no field the type does not offer), and kept as the project's draft until
    /// Jira confirms it. Offline, only the draft is kept. Should Jira not say whether it
    /// created the issue, it is not sent again: the user's recent issues in the project are
    /// searched for it, and if none matches, the outcome is reported as unknown.
    pub async fn create_issue(
        &self,
        session: Generation,
        site_id: &SiteId,
        request: CreateIssueRequest,
    ) -> Result<Issue, JiraError> {
        let project = request.project_key.clone();
        let (tenant, policy, offline, gateway) =
            self.create_session(session, site_id, &project).await?;
        // Kept until Jira confirms the issue, so no failure loses what was typed.
        let draft = new_issue_draft(&request)?;
        if offline {
            self.storage.save_draft(tenant, policy, draft).await?;
            return Err(JiraError::Offline {
                operation: format!("create an issue in {project} (draft saved locally)"),
            });
        }
        let _ = self
            .storage
            .save_draft(tenant.clone(), policy, draft.clone())
            .await;
        let screen = match &request.issue_type_id {
            Some(id) => gateway.create_fields(&project, id).await?,
            // Without a type there is no screen, so no further field can be checked.
            None => Vec::new(),
        };
        request.check_fields(&screen)?;

        let sent_at = Utc::now();
        let created = match gateway.create_issue(request.clone()).await {
            Ok(created) => created,
            Err(JiraError::AmbiguousMutation(_)) => {
                warn!(project = %project, "Jira did not confirm a new issue; searching for it");
                created_recently(gateway.as_ref(), &request, sent_at)
                    .await
                    .ok_or_else(|| {
                        JiraError::AmbiguousMutation(format!(
                            "no matching issue has appeared in {project} yet, and the new issue is kept as a draft. Check {project} before submitting it again"
                        ))
                    })?
            }
            Err(other) => return Err(other),
        };
        let _ = self.storage.delete_draft(tenant.clone(), draft.id).await;
        self.cache_confirmed_issue(&tenant, policy, &created).await;
        Ok(created)
    }

    /// The new issue kept as a draft in `project`, under `parent` or at the top of the
    /// project, if any.
    pub async fn new_issue_draft(
        &self,
        project: &ProjectKey,
        parent: Option<&IssueKey>,
    ) -> Result<Option<CreateIssueRequest>, JiraError> {
        let tenant = self.active_tenant().await;
        let drafts = self
            .storage
            .list_drafts_for_issue(tenant, new_issue_draft_id(project, parent))
            .await?;
        Ok(drafts
            .into_iter()
            .find(|d| d.kind == DraftKind::NewIssue)
            .and_then(|d| serde_json::from_str(&d.payload_json).ok()))
    }

    /// Keeps `request` as the draft for its project and parent, replacing any earlier one,
    /// unless `session`
    /// and `site_id` are no longer the active ones. Nothing is kept under the `Disabled`
    /// cache policy.
    pub async fn save_new_issue_draft(
        &self,
        session: Generation,
        site_id: &SiteId,
        request: &CreateIssueRequest,
    ) -> Result<(), JiraError> {
        let (tenant, policy, ..) = self
            .create_session(session, site_id, &request.project_key)
            .await?;
        self.storage
            .save_draft(tenant, policy, new_issue_draft(request)?)
            .await
    }

    /// Discards the new issue draft in `project` under `parent`, or at the top of the project.
    pub async fn discard_new_issue_draft(
        &self,
        project: &ProjectKey,
        parent: Option<&IssueKey>,
    ) -> Result<(), JiraError> {
        let tenant = self.active_tenant().await;
        let id = new_issue_draft_id(project, parent);
        self.storage
            .delete_draft(tenant, DraftId::new(id.as_str()))
            .await
    }

    /// The active gateway, refusing `operation` offline.
    pub(super) async fn online_gateway(
        &self,
        operation: &str,
    ) -> Result<Arc<dyn JiraGateway>, JiraError> {
        let (_, _, offline, _, gateway) = self.session_parts().await;
        if offline {
            return Err(JiraError::Offline {
                operation: operation.to_owned(),
            });
        }
        Ok(gateway)
    }

    /// The active session's parts for creating an issue in `project`, refused unless `session`
    /// and `site_id` are still the active ones.
    async fn create_session(
        &self,
        session: Generation,
        site_id: &SiteId,
        project: &ProjectKey,
    ) -> Result<(TenantKey, CachePolicy, bool, Arc<dyn JiraGateway>), JiraError> {
        let s = self.session.read().await;
        if &s.site.site_id != site_id || Generation(s.site_changes) != session {
            warn!(project = %project, "refused a new issue started on a site that is no longer active");
            return Err(JiraError::WrongSiteForNewIssue {
                project_key: project.as_str().to_owned(),
            });
        }
        Ok((
            s.site.tenant_key(),
            s.site.cache_config.policy,
            s.offline,
            s.gateway.clone(),
        ))
    }
}

/// The id a new issue draft is stored under, in place of an issue's: one for the top of each
/// project, and one under each parent. It is never a real issue's id, so it cannot meet that
/// issue's edit or comment drafts.
fn new_issue_draft_id(project: &ProjectKey, parent: Option<&IssueKey>) -> IssueId {
    match parent {
        None => IssueId::new(format!("new-issue:{}", project.as_str())),
        Some(parent) => IssueId::new(format!(
            "new-issue:{}:{}",
            project.as_str(),
            parent.as_str()
        )),
    }
}

fn new_issue_draft(request: &CreateIssueRequest) -> Result<Draft, JiraError> {
    let id = new_issue_draft_id(&request.project_key, request.parent_key.as_ref());
    Ok(Draft {
        id: DraftId::new(id.as_str()),
        issue_id: id,
        issue_key: request
            .parent_key
            .clone()
            .unwrap_or_else(|| IssueKey::new(request.project_key.as_str())),
        kind: DraftKind::NewIssue,
        payload_json: serde_json::to_string(request)
            .map_err(|e| JiraError::Storage(e.to_string()))?,
        updated_at: Utc::now(),
    })
}

/// The issue `request` created, if a search for the user's issues created in its project in
/// the last few minutes finds one with the same summary, type and parent, created no earlier than it
/// was sent at `sent_at` (less [`RECONCILE_CLOCK_SKEW`]). Search lags behind creation, so
/// finding none says nothing either way.
async fn created_recently(
    gateway: &dyn JiraGateway,
    request: &CreateIssueRequest,
    sent_at: DateTime<Utc>,
) -> Option<Issue> {
    let jql = format!(
        "project = \"{}\" AND creator = currentUser() AND created >= -{RECONCILE_WINDOW_MINUTES}m ORDER BY created DESC",
        escape_jql_string(request.project_key.as_str())
    );
    let page = gateway
        .search(IssueQuery {
            max_results: 20,
            ..IssueQuery::for_jql(jql)
        })
        .await
        .inspect_err(|e| warn!(error = %e, "could not search for an unconfirmed new issue"))
        .ok()?;
    page.issues.into_iter().find(|issue| {
        let same_type = match &request.issue_type_id {
            Some(id) => &issue.issue_type.id == id,
            None => issue
                .issue_type
                .name
                .eq_ignore_ascii_case(&request.issue_type_name),
        };
        issue.summary == request.summary
            && same_type
            && issue.parent_key == request.parent_key
            && issue.created_at >= sent_at - RECONCILE_CLOCK_SKEW
    })
}
