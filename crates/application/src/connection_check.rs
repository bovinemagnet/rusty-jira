//! Result of checking a Jira destination before connecting to it.

use rusty_jira_domain::{JiraError, SiteId, UserIdentity};

/// A Jira permission the workspace relies on, checked before connecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequiredPermission {
    BrowseProjects,
    CreateIssues,
    EditIssues,
    TransitionIssues,
    AssignIssues,
    AddComments,
}

impl RequiredPermission {
    /// Every checked permission, in the stable order reports use.
    pub const ALL: [Self; 6] = [
        Self::BrowseProjects,
        Self::CreateIssues,
        Self::EditIssues,
        Self::TransitionIssues,
        Self::AssignIssues,
        Self::AddComments,
    ];

    /// The Jira permission key, as sent to `GET /mypermissions`.
    pub fn key(self) -> &'static str {
        match self {
            Self::BrowseProjects => "BROWSE_PROJECTS",
            Self::CreateIssues => "CREATE_ISSUES",
            Self::EditIssues => "EDIT_ISSUES",
            Self::TransitionIssues => "TRANSITION_ISSUES",
            Self::AssignIssues => "ASSIGN_ISSUES",
            Self::AddComments => "ADD_COMMENTS",
        }
    }

    /// The permission's name as Jira administrators see it.
    pub fn label(self) -> &'static str {
        match self {
            Self::BrowseProjects => "Browse projects",
            Self::CreateIssues => "Create issues",
            Self::EditIssues => "Edit issues",
            Self::TransitionIssues => "Transition issues",
            Self::AssignIssues => "Assign issues",
            Self::AddComments => "Add comments",
        }
    }
}

/// Whether the user holds one checked permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionGrant {
    pub permission: RequiredPermission,
    pub granted: bool,
}

/// The user's checked permissions, evaluated in Jira's global context.
///
/// A project permission counts as held when the user has it in at least one project,
/// so it may still be refused for particular projects or issues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionReport {
    /// One entry per [`RequiredPermission::ALL`], in that order.
    pub grants: Vec<PermissionGrant>,
    /// The user can browse projects, so issues can be listed and read.
    pub can_read: bool,
    /// Every checked permission is held, so all editing features can be used.
    pub can_write: bool,
    /// Checked permissions the user lacks, in [`RequiredPermission::ALL`] order.
    pub missing: Vec<RequiredPermission>,
}

impl PermissionReport {
    /// Builds the report from Jira's answers; a permission Jira did not report is not held.
    pub(crate) fn from_jira(answers: &[(String, bool)]) -> Self {
        let grants: Vec<PermissionGrant> = RequiredPermission::ALL
            .into_iter()
            .map(|permission| PermissionGrant {
                permission,
                granted: answers
                    .iter()
                    .any(|(key, granted)| *granted && key == permission.key()),
            })
            .collect();
        let missing: Vec<RequiredPermission> = grants
            .iter()
            .filter(|g| !g.granted)
            .map(|g| g.permission)
            .collect();
        let can_read = !missing.contains(&RequiredPermission::BrowseProjects);
        Self {
            can_read,
            can_write: missing.is_empty(),
            grants,
            missing,
        }
    }
}

/// Outcome of verifying a Jira site and personal API token without connecting.
///
/// Returned only once Jira has accepted the credentials (`GET /myself`). The permission
/// and project checks that follow can fail on their own; each then holds the error
/// instead of a result, and the identity is still reported.
#[derive(Debug, Clone)]
pub struct ConnectionCheck {
    /// Normalised site URL that was checked.
    pub site_url: String,
    pub site_id: SiteId,
    /// The account the token belongs to.
    pub identity: UserIdentity,
    /// The user's permissions, or why they could not be checked.
    pub permissions: Result<PermissionReport, JiraError>,
    /// Number of projects the user can see (`None` when Jira did not report a count),
    /// or why it could not be counted.
    pub visible_projects: Result<Option<u32>, JiraError>,
}
