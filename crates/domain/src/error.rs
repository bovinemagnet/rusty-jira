use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error, Clone, Serialize, Deserialize)]
pub enum JiraError {
    #[error("Authentication failed: {0}")]
    Unauthorized(String),

    #[error("Permission denied: {0}")]
    Forbidden(String),

    #[error("Resource unavailable or not found: {0}")]
    NotFound(String),

    #[error("Validation error: {message}")]
    Validation {
        message: String,
        field_errors: BTreeMap<String, String>,
    },

    #[error("Rate limited by Jira; retry after {retry_after_secs:?}s")]
    RateLimited { retry_after_secs: Option<u64> },

    #[error("Conflict detected on {fields:?}: {message}")]
    Conflict {
        message: String,
        fields: Vec<String>,
    },

    #[error("Temporary server error ({status:?}): {message}")]
    Transient {
        status: Option<u16>,
        message: String,
    },

    /// Any other 4xx answer: Jira understood the request and refused it, so repeating the same
    /// request will not help and it is never retried.
    #[error("Jira refused the request (HTTP {status}): {message}")]
    ClientError { status: u16, message: String },

    /// The secure (TLS) connection to Jira could not be set up, for example because the site's
    /// certificate was not accepted. Nothing was sent, and repeating the request will not help.
    #[error("Secure connection to Jira failed: {0}")]
    Tls(String),

    /// Jira's answer was larger than the client will read, so it was abandoned part way.
    /// Repeating the same request would get the same answer, so it is never retried.
    #[error("Jira's response was larger than the {limit_bytes}-byte limit")]
    ResponseTooLarge { limit_bytes: u64 },

    /// Something answered a read, but not with what Jira sends: not JSON, or not in the shape
    /// asked for, as from a proxy, a network sign-in page or the wrong address. Something did
    /// answer, so this is not a network failure, and repeating the request would get the same
    /// answer, so it is never retried. The message says what was wrong, never what was sent.
    #[error("Jira's response could not be read: {0}")]
    UnreadableResponse(String),

    #[error(
        "Jira may have applied the change, but the outcome is unknown; refresh before retrying: {0}"
    )]
    AmbiguousMutation(String),

    #[error("Offline: '{operation}' requires an online connection to Jira")]
    Offline { operation: String },

    #[error("Invalid configuration: {0}")]
    InvalidConfiguration(String),

    #[error("Credential store error: {0}")]
    Credential(String),

    #[error("Storage error: {0}")]
    Storage(String),

    /// Another running copy of Rusty Jira holds the lock on this data directory, so the cache
    /// database was not opened (ADR-010).
    #[error("Rusty Jira is already running with the data directory {data_dir}")]
    AlreadyRunning { data_dir: String },

    /// The cache file is not a database with the key it was opened with (SQLite's
    /// `SQLITE_NOTADB`): it was written with another key, is not encrypted, or is damaged.
    #[error("The local cache cannot be read with its key")]
    CacheUnreadable,

    /// The cache is held in memory only this session, because the credential store could not
    /// give its key or the cache from an earlier version could not be converted. Signing in
    /// would store a token for a site that is not saved to disk.
    #[error("Rusty Jira is not saving to disk this session, so it cannot sign in")]
    NotSavingToDisk,

    #[error("Operation cancelled")]
    Cancelled,

    /// A write for an issue loaded from a site other than the one now signed in to, or loaded
    /// before the user last connected, signed out or switched (perhaps to the same site as
    /// another account). It is refused before anything is sent, so it can never reach the same
    /// key on another site or be sent as another account.
    #[error("{issue_key} belongs to a Jira site that is no longer active")]
    WrongSite { issue_key: String },

    /// A new issue started on a site, or in a session, that is no longer the active one. It is
    /// refused before anything is sent, as [`Self::WrongSite`] is for an existing issue.
    #[error("the new {project_key} issue was started on a Jira site that is no longer active")]
    WrongSiteForNewIssue { project_key: String },

    #[error("Internal error: {0}")]
    Internal(String),
}

impl JiraError {
    /// Returns an actionable, user-facing summary with safe guidance (no secrets).
    pub fn actionable_message(&self) -> String {
        match self {
            Self::Unauthorized(msg) => format!(
                "Authentication rejected ({msg}). Open Settings to verify your site URL, email, and API token."
            ),
            Self::Forbidden(msg) => {
                format!("You do not have permission for this operation ({msg}).")
            }
            Self::NotFound(res) => format!(
                "'{res}' could not be accessed. It may have been moved, restricted, or deleted."
            ),
            Self::Validation {
                message,
                field_errors,
            } => {
                if field_errors.is_empty() {
                    format!("Jira rejected the input: {message}")
                } else {
                    let details = field_errors
                        .iter()
                        .map(|(k, v)| format!("{k}: {v}"))
                        .collect::<Vec<_>>()
                        .join("; ");
                    format!("Validation failed ({message}): {details}")
                }
            }
            Self::RateLimited { retry_after_secs } => match retry_after_secs {
                Some(s) => format!("Jira rate limit reached. Try again in {s}s."),
                None => "Jira rate limit reached. Backing off automatically.".to_owned(),
            },
            Self::Conflict { message, fields } => format!(
                "Server changed while editing ({}): {message}. Reload or merge before saving.",
                fields.join(", ")
            ),
            Self::Transient { status, message } => match status {
                Some(code) => format!("Jira returned HTTP {code}: {message}. Please try again."),
                None => format!("Network error contacting Jira: {message}."),
            },
            Self::ClientError { status, message } => format!(
                "Jira refused the request (HTTP {status}): {message}. Repeating it will not help; refresh and check what was asked."
            ),
            Self::Tls(msg) => format!(
                "Could not set up a secure connection to Jira ({msg}). Nothing was sent. Check the site address; a proxy, firewall or sign-in page on this network may be intercepting HTTPS."
            ),
            Self::ResponseTooLarge { limit_bytes } => format!(
                "Jira sent more data than this app will read (over {} MiB), so it was not loaded. Repeating the request will not help; try a narrower query.",
                limit_bytes / (1024 * 1024)
            ),
            Self::UnreadableResponse(msg) => format!(
                "Jira's answer could not be read ({msg}). Something answered, but not as Jira does, so repeating the request will not help. Check the site address; a proxy or a sign-in page on this network may be answering in Jira's place."
            ),
            Self::AmbiguousMutation(msg) => format!(
                "Jira may have applied the change, but the outcome is unknown ({msg}). Refresh the ticket to check whether it was applied before retrying."
            ),
            Self::Offline { operation } => format!(
                "You are currently offline. '{operation}' is disabled until connection is restored. Cached reads remain available."
            ),
            Self::InvalidConfiguration(msg) => format!("Configuration error: {msg}"),
            Self::Credential(msg) => format!(
                "OS credential store unavailable ({msg}). Check your system keyring/keychain."
            ),
            Self::Storage(msg) => format!("Local cache error: {msg}"),
            Self::AlreadyRunning { data_dir } => format!(
                "Rusty Jira is already running with the data directory {data_dir}. Switch to its window instead of starting another copy."
            ),
            Self::CacheUnreadable => "The local cache cannot be read with its key.".to_owned(),
            Self::NotSavingToDisk => "Rusty Jira is not saving to disk this session, so it cannot sign in. The status bar shows why.".to_owned(),
            Self::Cancelled => "Request cancelled.".to_owned(),
            Self::WrongSite { issue_key } => format!(
                "{issue_key} was loaded from a Jira site you are no longer signed in to, so nothing was sent. Open it again from the current site."
            ),
            Self::WrongSiteForNewIssue { project_key } => format!(
                "The new {project_key} issue was started on a Jira site you are no longer signed in to, so nothing was sent. Start it again on the current site."
            ),
            Self::Internal(msg) => format!("Unexpected error: {msg}"),
        }
    }

    /// True if the error indicates an idempotent read may be safely retried.
    pub fn is_retryable_read(&self) -> bool {
        matches!(self, Self::RateLimited { .. } | Self::Transient { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rate_limits_and_transient_failures_are_retryable_reads() {
        assert!(
            JiraError::RateLimited {
                retry_after_secs: Some(3)
            }
            .is_retryable_read()
        );
        assert!(
            JiraError::Transient {
                status: Some(503),
                message: "unavailable".into()
            }
            .is_retryable_read()
        );
        for err in [
            JiraError::Unauthorized("x".into()),
            JiraError::Forbidden("x".into()),
            JiraError::NotFound("x".into()),
            JiraError::AmbiguousMutation("x".into()),
            JiraError::ClientError {
                status: 409,
                message: "x".into(),
            },
            JiraError::Tls("x".into()),
            JiraError::ResponseTooLarge { limit_bytes: 1024 },
            JiraError::UnreadableResponse("x".into()),
            JiraError::Conflict {
                message: "x".into(),
                fields: Vec::new(),
            },
            JiraError::Cancelled,
            JiraError::Storage("x".into()),
        ] {
            assert!(!err.is_retryable_read(), "{err:?} must not be retried");
        }
    }

    /// Start-up shows this when the saved site answered with something other than Jira (#145).
    #[test]
    fn an_unreadable_answer_says_something_other_than_jira_answered() {
        let message =
            JiraError::UnreadableResponse("it is not valid JSON".into()).actionable_message();
        assert!(message.contains("not as Jira does"), "{message}");
        assert!(message.contains("Check the site address"), "{message}");
        assert!(message.contains("it is not valid JSON"), "{message}");
    }

    #[test]
    fn actionable_message_lists_validation_field_errors() {
        let mut field_errors = BTreeMap::new();
        field_errors.insert("summary".to_owned(), "required".to_owned());
        field_errors.insert("priority".to_owned(), "invalid".to_owned());
        let msg = JiraError::Validation {
            message: "bad input".into(),
            field_errors,
        }
        .actionable_message();
        assert_eq!(
            msg,
            "Validation failed (bad input): priority: invalid; summary: required"
        );

        let plain = JiraError::Validation {
            message: "bad input".into(),
            field_errors: BTreeMap::new(),
        }
        .actionable_message();
        assert_eq!(plain, "Jira rejected the input: bad input");
    }

    #[test]
    fn actionable_message_distinguishes_rate_limit_and_transient_variants() {
        assert_eq!(
            JiraError::RateLimited {
                retry_after_secs: Some(7)
            }
            .actionable_message(),
            "Jira rate limit reached. Try again in 7s."
        );
        assert!(
            JiraError::RateLimited {
                retry_after_secs: None
            }
            .actionable_message()
            .contains("Backing off")
        );
        assert!(
            JiraError::Transient {
                status: Some(502),
                message: "bad gateway".into()
            }
            .actionable_message()
            .contains("HTTP 502")
        );
        assert!(
            JiraError::Transient {
                status: None,
                message: "reset".into()
            }
            .actionable_message()
            .starts_with("Network error")
        );
    }

    /// Another running copy holds the data directory: the message says so and names the
    /// directory, and the error is not a retryable read.
    #[test]
    fn already_running_names_the_data_directory() {
        let err = JiraError::AlreadyRunning {
            data_dir: "/home/user/.local/share/rusty-jira".into(),
        };
        let msg = err.actionable_message();
        assert!(msg.contains("already running"), "{msg}");
        assert!(msg.contains("/home/user/.local/share/rusty-jira"), "{msg}");
        assert!(!err.is_retryable_read());
    }

    /// The cache file is not a database with its key: the message says so, and the error is
    /// not a retryable read.
    #[test]
    fn an_unreadable_cache_says_it_cannot_be_read_with_its_key() {
        let err = JiraError::CacheUnreadable;
        assert_eq!(
            err.actionable_message(),
            "The local cache cannot be read with its key."
        );
        assert!(!err.is_retryable_read());
    }

    /// While the cache is not saved, signing in is refused, and the message points to the
    /// status bar for why, since there is more than one reason (#35).
    #[test]
    fn not_saving_to_disk_says_the_status_bar_shows_why() {
        let err = JiraError::NotSavingToDisk;
        assert_eq!(
            err.actionable_message(),
            "Rusty Jira is not saving to disk this session, so it cannot sign in. The status bar shows why."
        );
        assert!(!err.is_retryable_read());
    }

    #[test]
    fn ambiguous_mutation_message_asks_for_refresh_before_retry() {
        let msg = JiraError::AmbiguousMutation("timeout".into()).actionable_message();
        assert!(msg.contains("Refresh"));
        assert!(msg.contains("before retrying"));
    }

    #[test]
    fn ambiguous_mutation_does_not_claim_a_timeout_or_invite_a_blind_retry() {
        // Ambiguity also arises from 5xx responses, dropped connections and
        // undecodable success bodies, so neither text may blame a timeout.
        let err = JiraError::AmbiguousMutation("HTTP 502 from issue/ARCH-1".into());
        for text in [err.to_string(), err.actionable_message()] {
            assert!(!text.contains("timed out"), "{text}");
            assert!(!text.contains("Please try again"), "{text}");
            assert!(text.contains("may have"), "{text}");
        }
    }
}
