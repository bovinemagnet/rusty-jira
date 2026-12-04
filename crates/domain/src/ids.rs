use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! opaque_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

opaque_id!(AccountId);
opaque_id!(SiteId);
opaque_id!(ProjectId);
opaque_id!(ProjectKey);
opaque_id!(IssueId);
opaque_id!(IssueKey);
opaque_id!(CommentId);
opaque_id!(StatusId);
opaque_id!(TransitionId);
opaque_id!(UserAccountId);
opaque_id!(SavedViewId);
opaque_id!(DraftId);

/// Composite tenant partition key: every local table, cache entry, index row,
/// draft and credential is strictly partitioned by `(account_id, site_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TenantKey {
    pub account_id: AccountId,
    pub site_id: SiteId,
}

impl TenantKey {
    pub fn new(account_id: impl Into<AccountId>, site_id: impl Into<SiteId>) -> Self {
        Self {
            account_id: account_id.into(),
            site_id: site_id.into(),
        }
    }
}

/// Validates whether a string resembles a Jira issue key such as `ARCH-124`.
pub fn is_valid_issue_key(input: &str) -> bool {
    let trimmed = input.trim();
    let Some((project, number)) = trimmed.split_once('-') else {
        return false;
    };
    if project.is_empty() || number.is_empty() {
        return false;
    }
    let mut chars = project.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    let num_ok = number.chars().all(|c| c.is_ascii_digit());
    first_ok && rest_ok && num_ok
}

/// Monotonic generation tag used to discard stale async UI responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Generation(pub u64);

impl Generation {
    pub fn bump(&mut self) -> Self {
        self.0 = self.0.wrapping_add(1);
        *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_key_validation() {
        assert!(is_valid_issue_key("ARCH-124"));
        assert!(is_valid_issue_key("P1-1"));
        assert!(is_valid_issue_key("CORE_2-999"));
        assert!(!is_valid_issue_key("123-456"));
        assert!(!is_valid_issue_key("ARCH"));
        assert!(!is_valid_issue_key("ARCH-"));
        assert!(!is_valid_issue_key("-12"));
        assert!(!is_valid_issue_key("ARCH-12a"));
    }
}
