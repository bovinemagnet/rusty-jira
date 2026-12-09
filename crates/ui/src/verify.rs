//! What the Settings form shows after checking a Jira destination with Verify.
//!
//! The check itself is [`WorkspaceService::verify_personal_token`]; this module turns its result
//! into plain copy. Error text is written here rather than taken from the error, so nothing Jira
//! sent back (and never the token) is shown.
//!
//! [`WorkspaceService::verify_personal_token`]: rusty_jira_application::WorkspaceService::verify_personal_token

use rusty_jira_application::{ConnectionCheck, RequiredPermission};
use rusty_jira_domain::JiraError;

/// How the checked permissions add up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Readiness {
    /// Every checked permission is held.
    Ready,
    /// Projects can be browsed, but some changes cannot be made.
    Limited,
    /// Projects cannot be browsed, so nothing can be listed.
    Blocked,
    /// Jira did not say which permissions are held.
    Unknown,
}

/// One checked permission, as a row of the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PermissionRow {
    pub permission: RequiredPermission,
    pub granted: bool,
}

/// The result of Verify, as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VerifyOutcome {
    /// The credentials were not accepted, or Jira could not be reached.
    Failed(String),
    /// Jira accepted the credentials.
    Checked {
        /// `Signed in as {name}`.
        signed_in_as: String,
        /// How many projects the account can see, or that the count is unavailable.
        projects: String,
        /// One row per checked permission; empty when they could not be checked.
        permissions: Vec<PermissionRow>,
        readiness: Readiness,
        /// What the permissions allow, or why they are unknown.
        summary: String,
    },
}

/// Shown under every checked result: Jira answers for the account's projects as a whole.
pub(crate) const PERMISSION_SCOPE_NOTE: &str = "Permissions are checked across your projects: \
     each counts as held when you have it in at least one project, and may still differ for \
     particular projects or issues.";

/// Plain copy for a failed check. Only configuration messages, which Rusty Jira writes itself,
/// are shown as they are.
pub(crate) fn error_message(error: &JiraError) -> String {
    match error {
        JiraError::InvalidConfiguration(message) => message.clone(),
        JiraError::Unauthorized(_) => "Jira rejected the sign-in (401). Check the email and API \
             token: both must belong to the same Atlassian account, and the token must not have \
             expired or been revoked."
            .into(),
        JiraError::Forbidden(_) => "Jira refused access (403): this account does not have access \
             to the site. Ask your Jira administrator."
            .into(),
        JiraError::RateLimited { .. } => {
            "Jira is limiting requests (429). Wait a moment, then try again shortly.".into()
        }
        JiraError::Transient { .. } | JiraError::AmbiguousMutation(_) => {
            "Could not reach Jira: a network or server error. Check the site address and your \
             connection, then try again."
                .into()
        }
        JiraError::NotFound(_) => {
            "Jira was not found at that address (404). Check the site address.".into()
        }
        JiraError::ClientError { status, .. } => format!(
            "Jira refused the request (HTTP {status}). Repeating it will not help; check the \
             site address."
        ),
        JiraError::UnreadableResponse(_) => "Something answered at that address, but not as \
             Jira does. Check the site address; a proxy or a network sign-in page may be \
             answering in Jira's place."
            .into(),
        JiraError::Tls(_) => "Could not set up a secure connection to Jira: the site's \
             certificate was not accepted or the TLS handshake failed. Check the site address; \
             a proxy, firewall or network sign-in page may be intercepting HTTPS."
            .into(),
        _ => "The connection could not be verified. Check the site address, email and API token."
            .into(),
    }
}

/// What Verify shows for `result`.
pub(crate) fn describe(result: &Result<ConnectionCheck, JiraError>) -> VerifyOutcome {
    let check = match result {
        Ok(check) => check,
        Err(error) => return VerifyOutcome::Failed(error_message(error)),
    };
    let projects = match check.visible_projects {
        Ok(Some(1)) => "1 project visible".to_owned(),
        Ok(Some(count)) => format!("{count} projects visible"),
        Ok(None) | Err(_) => "Project count unavailable".to_owned(),
    };
    let (permissions, readiness, summary) = match &check.permissions {
        Ok(report) => {
            let rows = report
                .grants
                .iter()
                .map(|grant| PermissionRow {
                    permission: grant.permission,
                    granted: grant.granted,
                })
                .collect();
            let missing = report
                .missing
                .iter()
                .map(|p| p.label())
                .collect::<Vec<_>>()
                .join(", ");
            let (readiness, summary) = if !report.can_read {
                (
                    Readiness::Blocked,
                    "Cannot browse projects — ask your Jira admin".to_owned(),
                )
            } else if report.can_write {
                (Readiness::Ready, "Ready: can read and edit".to_owned())
            } else if report.grants.iter().all(|grant| {
                grant.permission == RequiredPermission::BrowseProjects || !grant.granted
            }) {
                (Readiness::Limited, format!("Read-only: missing {missing}"))
            } else {
                (
                    Readiness::Limited,
                    format!("Can read and make some changes: missing {missing}"),
                )
            };
            (rows, readiness, summary)
        }
        Err(error) => (
            Vec::new(),
            Readiness::Unknown,
            format!("Permissions could not be checked. {}", error_message(error)),
        ),
    };
    VerifyOutcome::Checked {
        signed_in_as: format!("Signed in as {}", check.identity.display_name),
        projects,
        permissions,
        readiness,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_jira_application::{PermissionGrant, PermissionReport};
    use rusty_jira_domain::{SiteId, UserAccountId, UserIdentity};

    fn report(granted: &[RequiredPermission]) -> PermissionReport {
        let grants: Vec<PermissionGrant> = RequiredPermission::ALL
            .into_iter()
            .map(|permission| PermissionGrant {
                permission,
                granted: granted.contains(&permission),
            })
            .collect();
        let missing: Vec<RequiredPermission> = RequiredPermission::ALL
            .into_iter()
            .filter(|p| !granted.contains(p))
            .collect();
        PermissionReport {
            can_read: granted.contains(&RequiredPermission::BrowseProjects),
            can_write: missing.is_empty(),
            grants,
            missing,
        }
    }

    fn check(
        permissions: Result<PermissionReport, JiraError>,
        visible_projects: Result<Option<u32>, JiraError>,
    ) -> Result<ConnectionCheck, JiraError> {
        Ok(ConnectionCheck {
            site_url: "https://example.atlassian.net".into(),
            site_id: SiteId::new("example.atlassian.net"),
            identity: UserIdentity {
                account_id: UserAccountId::new("acc-1"),
                display_name: "Ada Byron".into(),
                email_address: None,
                active: true,
                avatar_url: None,
            },
            permissions,
            visible_projects,
        })
    }

    fn checked(outcome: VerifyOutcome) -> (String, String, Vec<PermissionRow>, Readiness, String) {
        match outcome {
            VerifyOutcome::Checked {
                signed_in_as,
                projects,
                permissions,
                readiness,
                summary,
            } => (signed_in_as, projects, permissions, readiness, summary),
            VerifyOutcome::Failed(message) => panic!("expected a checked result, got {message:?}"),
        }
    }

    #[test]
    fn full_access_is_ready_with_a_granted_row_per_permission() {
        let (signed_in_as, projects, rows, readiness, summary) = checked(describe(&check(
            Ok(report(&RequiredPermission::ALL)),
            Ok(Some(3)),
        )));
        assert_eq!(signed_in_as, "Signed in as Ada Byron");
        assert_eq!(projects, "3 projects visible");
        assert_eq!(
            rows,
            RequiredPermission::ALL
                .map(|permission| PermissionRow {
                    permission,
                    granted: true
                })
                .to_vec()
        );
        assert_eq!(readiness, Readiness::Ready);
        assert_eq!(summary, "Ready: can read and edit");
    }

    #[test]
    fn browse_only_is_read_only_and_names_what_is_missing() {
        let (_, _, rows, readiness, summary) = checked(describe(&check(
            Ok(report(&[RequiredPermission::BrowseProjects])),
            Ok(Some(1)),
        )));
        assert_eq!(readiness, Readiness::Limited);
        assert_eq!(
            summary,
            "Read-only: missing Create issues, Edit issues, Transition issues, Assign issues, \
             Add comments"
        );
        assert!(rows[0].granted);
        assert!(rows[1..].iter().all(|row| !row.granted));
    }

    #[test]
    fn some_write_permissions_can_make_some_changes() {
        let mut granted = RequiredPermission::ALL.to_vec();
        granted.retain(|p| *p != RequiredPermission::AssignIssues);
        let (_, _, _, readiness, summary) =
            checked(describe(&check(Ok(report(&granted)), Ok(Some(1)))));
        assert_eq!(readiness, Readiness::Limited);
        assert_eq!(
            summary,
            "Can read and make some changes: missing Assign issues"
        );
    }

    #[test]
    fn without_browse_projects_nothing_can_be_listed() {
        let (_, _, _, readiness, summary) = checked(describe(&check(
            Ok(report(&[RequiredPermission::EditIssues])),
            Ok(Some(0)),
        )));
        assert_eq!(readiness, Readiness::Blocked);
        assert_eq!(summary, "Cannot browse projects — ask your Jira admin");
    }

    #[test]
    fn project_count_reads_naturally_and_says_when_it_is_unavailable() {
        let projects = |visible| checked(describe(&check(Ok(report(&[])), visible))).1;
        assert_eq!(projects(Ok(Some(1))), "1 project visible");
        assert_eq!(projects(Ok(Some(0))), "0 projects visible");
        assert_eq!(projects(Ok(None)), "Project count unavailable");
        assert_eq!(
            projects(Err(JiraError::Forbidden("nope".into()))),
            "Project count unavailable"
        );
    }

    #[test]
    fn permissions_that_could_not_be_checked_are_reported_as_unknown() {
        let (signed_in_as, _, rows, readiness, summary) = checked(describe(&check(
            Err(JiraError::Forbidden("server detail".into())),
            Ok(Some(2)),
        )));
        assert_eq!(signed_in_as, "Signed in as Ada Byron");
        assert!(rows.is_empty());
        assert_eq!(readiness, Readiness::Unknown);
        assert!(
            summary.starts_with("Permissions could not be checked"),
            "{summary}"
        );
        assert!(!summary.contains("server detail"), "{summary}");
    }

    #[test]
    fn the_scope_note_says_permissions_may_differ_per_project_and_issue() {
        assert!(PERMISSION_SCOPE_NOTE.contains("at least one project"));
        assert!(PERMISSION_SCOPE_NOTE.contains("particular projects or issues"));
    }

    #[test]
    fn errors_map_to_plain_copy_without_server_detail() {
        let cases = [
            (
                JiraError::Unauthorized("secret-token-123 server text".into()),
                "Check the email and API token",
            ),
            (
                JiraError::Forbidden("secret-token-123".into()),
                "account does not have access",
            ),
            (
                JiraError::RateLimited {
                    retry_after_secs: Some(7),
                },
                "try again shortly",
            ),
            (
                JiraError::Transient {
                    status: None,
                    message: "secret-token-123 reset".into(),
                },
                "network or server error",
            ),
            (
                JiraError::Transient {
                    status: Some(502),
                    message: "secret-token-123".into(),
                },
                "network or server error",
            ),
            (
                JiraError::NotFound("secret-token-123".into()),
                "Check the site address",
            ),
            (
                JiraError::Tls("secret-token-123".into()),
                "secure connection",
            ),
            (
                JiraError::ClientError {
                    status: 405,
                    message: "secret-token-123".into(),
                },
                "Jira refused the request (HTTP 405)",
            ),
            (
                JiraError::UnreadableResponse("secret-token-123".into()),
                "not as Jira does",
            ),
        ];
        for (error, expected) in cases {
            let message = error_message(&error);
            assert!(message.contains(expected), "{error:?}: {message}");
            assert!(
                !message.contains("secret-token-123"),
                "{error:?}: {message}"
            );
        }
        assert!(error_message(&JiraError::Unauthorized(String::new())).contains("401"));
        assert!(error_message(&JiraError::Forbidden(String::new())).contains("403"));
        assert!(
            error_message(&JiraError::RateLimited {
                retry_after_secs: None
            })
            .contains("429")
        );
    }

    #[test]
    fn configuration_errors_show_their_own_message() {
        let error = JiraError::InvalidConfiguration("Jira site URL must use HTTPS".into());
        assert_eq!(error_message(&error), "Jira site URL must use HTTPS");
        assert_eq!(
            describe(&Err(error)),
            VerifyOutcome::Failed("Jira site URL must use HTTPS".into())
        );
    }
}
