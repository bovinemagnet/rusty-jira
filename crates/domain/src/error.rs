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

    #[error("Request outcome uncertain after timeout; refresh before retrying: {0}")]
    AmbiguousMutation(String),

    #[error("Offline: '{operation}' requires an online connection to Jira")]
    Offline { operation: String },

    #[error("Invalid configuration: {0}")]
    InvalidConfiguration(String),

    #[error("Credential store error: {0}")]
    Credential(String),

    #[error("Storage error: {0}")]
    Storage(String),

    #[error("Operation cancelled")]
    Cancelled,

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
                Some(s) => format!("Jira rate limit reached. Retrying in {s}s."),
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
            Self::AmbiguousMutation(msg) => format!(
                "Mutation timed out ({msg}). Refresh the ticket to verify whether Jira applied the change before retrying."
            ),
            Self::Offline { operation } => format!(
                "You are currently offline. '{operation}' is disabled until connection is restored. Cached reads remain available."
            ),
            Self::InvalidConfiguration(msg) => format!("Configuration error: {msg}"),
            Self::Credential(msg) => format!(
                "OS credential store unavailable ({msg}). Check your system keyring/keychain."
            ),
            Self::Storage(msg) => format!("Local cache error: {msg}"),
            Self::Cancelled => "Request cancelled.".to_owned(),
            Self::Internal(msg) => format!("Unexpected error: {msg}"),
        }
    }

    /// True if the error indicates an idempotent read may be safely retried.
    pub fn is_retryable_read(&self) -> bool {
        matches!(self, Self::RateLimited { .. } | Self::Transient { .. })
    }
}
