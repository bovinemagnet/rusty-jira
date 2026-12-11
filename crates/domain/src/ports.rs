use crate::error::JiraError;
use crate::ids::*;
use crate::jira_pages::Board;
use crate::jira_status::JiraStatus;
use crate::models::*;
use async_trait::async_trait;
use tokio::sync::watch;

/// The most issues one [`JiraGateway::recent_activity`] asks about: Jira's limit for a bulk
/// fetch with changelogs or comments is 100, and a page of an issue list holds 50.
pub const MAX_ACTIVITY_ISSUES: usize = 50;

/// Authoritative remote Jira REST v3 gateway port (PRD Section 10).
#[async_trait]
pub trait JiraGateway: Send + Sync {
    /// What this gateway's requests are doing, as it changes (#46). By default `None`, for a
    /// gateway that sends none.
    fn status(&self) -> Option<watch::Receiver<JiraStatus>> {
        None
    }
    async fn myself(&self) -> Result<UserIdentity, JiraError>;
    async fn projects(&self, page: PageRequest) -> Result<ProjectPage, JiraError>;
    async fn versions(&self, project_key: &ProjectKey) -> Result<Vec<ProjectVersion>, JiraError>;
    async fn search(&self, query: IssueQuery) -> Result<IssuePage, JiraError>;
    /// The issues with `keys`, at most 100, with the fields an issue list shows. Unlike a
    /// `key in (…)` search, a key Jira does not have or show is left out rather than failing
    /// the whole read (#141).
    async fn issues_by_keys(&self, keys: &[IssueKey]) -> Result<KeyedIssues, JiraError>;
    async fn issue(&self, id_or_key: &str) -> Result<Issue, JiraError>;
    async fn edit_meta(&self, id_or_key: &str) -> Result<EditMeta, JiraError>;
    async fn update(&self, id_or_key: &str, patch: IssuePatch) -> Result<(), JiraError>;
    async fn assign(
        &self,
        id_or_key: &str,
        account_id: Option<&UserAccountId>,
    ) -> Result<(), JiraError>;
    async fn transitions(&self, id_or_key: &str) -> Result<Vec<Transition>, JiraError>;
    async fn transition(
        &self,
        id_or_key: &str,
        request: TransitionRequest,
    ) -> Result<(), JiraError>;
    async fn comments(&self, id_or_key: &str, page: PageRequest) -> Result<CommentPage, JiraError>;
    async fn add_comment(
        &self,
        id_or_key: &str,
        body_adf: serde_json::Value,
    ) -> Result<Comment, JiraError>;
    async fn changelog(&self, id_or_key: &str) -> Result<IssueHistory, JiraError>;
    /// The issue's newest changelog entries, oldest first, read in as few requests as the
    /// gateway can manage, for checks that only need recent activity. Entries without a time
    /// are left out. By default, the whole changelog.
    async fn recent_changelog(&self, id_or_key: &str) -> Result<Vec<HistoryEntry>, JiraError> {
        Ok(self.changelog(id_or_key).await?.entries)
    }
    /// The issue's newest comments, newest first, at most `max`. By default, the newest of
    /// the first page.
    async fn recent_comments(&self, id_or_key: &str, max: u32) -> Result<Vec<Comment>, JiraError> {
        let page = self
            .comments(
                id_or_key,
                PageRequest {
                    max_results: max,
                    ..PageRequest::default()
                },
            )
            .await?;
        let mut comments = page.comments;
        comments.sort_by_key(|c| std::cmp::Reverse(c.created_at));
        comments.truncate(max as usize);
        Ok(comments)
    }
    /// The newest changes and comments of `issues`, at most [`MAX_ACTIVITY_ISSUES`]. An issue
    /// Jira does not have or show is left out. By default, read issue by issue.
    async fn recent_activity(&self, issues: &[IssueId]) -> Result<Vec<IssueActivity>, JiraError> {
        let mut activity = Vec::new();
        for id in issues {
            let updated_at = match self.issue(id.as_str()).await {
                Ok(issue) => issue.updated_at,
                Err(JiraError::Forbidden(_) | JiraError::NotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            let history = self.changelog(id.as_str()).await?;
            let comments = self.comments(id.as_str(), PageRequest::default()).await?;
            activity.push(IssueActivity {
                issue: id.clone(),
                updated_at,
                history: history.entries,
                history_complete: history.complete,
                comments: comments.comments,
                comments_complete: comments.is_last,
            });
        }
        Ok(activity)
    }
    async fn assignable_users(
        &self,
        project_key: &ProjectKey,
        query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError>;
    /// One request for the first window of users assignable in `project_key` whose name or
    /// email matches `query`. Jira filters each window after reading it, so the result may hold
    /// fewer users than exist; a narrower query finds the rest.
    async fn search_assignable_users(
        &self,
        project_key: &ProjectKey,
        query: Option<&str>,
    ) -> Result<Vec<UserRef>, JiraError>;
    async fn parse_jql(&self, jql: &str) -> Result<JqlParseResult, JiraError>;
    async fn create_issue(&self, request: CreateIssueRequest) -> Result<Issue, JiraError>;
    /// The issue types `project`'s issues can be created with.
    async fn create_issue_types(
        &self,
        project: &ProjectKey,
    ) -> Result<Vec<CreateIssueType>, JiraError>;
    /// The fields an issue of type `issue_type_id` in `project` can be created with. A field
    /// Jira fills by default is not reported as required.
    async fn create_fields(
        &self,
        project: &ProjectKey,
        issue_type_id: &str,
    ) -> Result<Vec<FieldMeta>, JiraError>;
    /// Whether the user may create issues in `project` (`CREATE_ISSUES`).
    async fn can_create_issues(&self, project: &ProjectKey) -> Result<bool, JiraError>;
    /// The site's issue link types.
    async fn link_types(&self) -> Result<Vec<IssueLinkType>, JiraError>;
    /// Links two issues. `Ok` means Jira confirmed it, which it also does for a link that
    /// already exists.
    async fn link_issues(&self, link: &NewIssueLink) -> Result<(), JiraError>;
    /// Whether the user may link issues in `project` (`LINK_ISSUES`).
    async fn can_link_issues(&self, project: &ProjectKey) -> Result<bool, JiraError>;
    /// The Jira Software boards that show `project`'s issues and that the user may see, by name.
    async fn boards(&self, project: &ProjectKey) -> Result<Vec<Board>, JiraError>;
}

/// Optional semantic search adapter port (Atlassian Rovo MCP — PRD Section 11).
#[async_trait]
pub trait SemanticSearchPort: Send + Sync {
    fn is_enabled(&self) -> bool;
    async fn discover_tools(&self) -> Result<Vec<String>, JiraError>;
    async fn semantic_search(
        &self,
        query: &str,
        project_scope: Option<&ProjectKey>,
    ) -> Result<Vec<SemanticSearchHit>, JiraError>;
}
