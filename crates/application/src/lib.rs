pub mod connection_check;
pub mod demo;
mod keyring_calls;
pub mod notifications;
pub mod service;

pub use connection_check::{
    ConnectionCheck, PermissionGrant, PermissionReport, RequiredPermission,
};
pub use demo::DemoJiraGateway;
pub use rusty_jira_sync::SyncReport;
pub use service::{
    CheckReport, ConnectionSnapshot, IssueDetailBundle, LinkResult, NewActivity, NotificationCheck,
    ProjectIssueSnapshot, RESTORE_TIME_LIMIT, StartupOutcome, WorkspaceService,
};
