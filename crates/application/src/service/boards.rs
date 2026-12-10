//! The boards of a project (#29), listed so they can be opened in a browser.

use super::WorkspaceService;
use rusty_jira_domain::{Board, JiraError, ProjectKey};

impl WorkspaceService {
    /// The Jira Software boards that show `project`'s issues, asked of Jira each time. Offline,
    /// nothing is asked.
    pub async fn project_boards(&self, project: &ProjectKey) -> Result<Vec<Board>, JiraError> {
        let gateway = self.online_gateway("list boards").await?;
        gateway.boards(project).await
    }
}
