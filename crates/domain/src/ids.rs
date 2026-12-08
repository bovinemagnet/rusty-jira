use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! opaque_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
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
opaque_id!(
    /// A Jira site, identified by its host name in lower case (`acme.atlassian.net`).
    ///
    /// The port and path are not part of it, so two sites on one host that differ only by
    /// port or path share an ID, and with it their cache and keyring entries. This is
    /// deliberate (#48): Jira Cloud sites always use the default HTTPS port, and the ID keys
    /// stored rows and credentials. Writes are still kept apart, because the service refuses
    /// a write loaded under an earlier session.
    SiteId
);
opaque_id!(ProjectId);
opaque_id!(ProjectKey);
opaque_id!(IssueId);
opaque_id!(IssueKey);

impl IssueKey {
    /// The project the key names, the part before its `-` (`ARCH` in `ARCH-124`), if it has
    /// one.
    pub fn project_key(&self) -> Option<ProjectKey> {
        let (project, number) = self.0.split_once('-')?;
        (!project.is_empty() && !number.is_empty()).then(|| ProjectKey::new(project))
    }
}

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

    #[test]
    fn issue_key_validation_trims_surrounding_whitespace() {
        assert!(is_valid_issue_key("  ARCH-124\t"));
        assert!(is_valid_issue_key("\nARCH-1\n"));
    }

    #[test]
    fn issue_key_validation_rejects_malformed_inputs() {
        for input in [
            "",
            "   ",
            "-",
            "ARCH-1-2",
            "ARCH--1",
            "AR CH-1",
            "ARCH- 1",
            "ARCH-+1",
            "ARCH-1.0",
            "_ARCH-1",
            "ARCH.X-1",
            "ÄRCH-1",
            "ARCH-١٢",
            "ARCH 124",
            "project = ARCH",
        ] {
            assert!(!is_valid_issue_key(input), "{input:?} must be rejected");
        }
    }

    #[test]
    fn issue_key_validation_is_case_insensitive_for_project_part() {
        // Quick lookup accepts lower-case typing; the server canonicalises the key.
        assert!(is_valid_issue_key("arch-124"));
        assert!(is_valid_issue_key("Arch-7"));
    }

    #[test]
    fn an_issue_key_names_its_project() {
        assert_eq!(
            IssueKey::new("ARCH-124").project_key(),
            Some(ProjectKey::new("ARCH"))
        );
        assert_eq!(
            IssueKey::new("CORE_2-9").project_key(),
            Some(ProjectKey::new("CORE_2"))
        );
        for malformed in ["ARCH", "-12", "ARCH-", ""] {
            assert_eq!(
                IssueKey::new(malformed).project_key(),
                None,
                "{malformed:?}"
            );
        }
    }

    #[test]
    fn opaque_ids_preserve_value_and_display_verbatim() {
        let key = IssueKey::new("ARCH-124");
        assert_eq!(key.as_str(), "ARCH-124");
        assert_eq!(key.to_string(), "ARCH-124");
        assert_eq!(IssueKey::from("ARCH-124"), key);
        assert_eq!(IssueKey::from(String::from("ARCH-124")), key);
        // No normalisation: identifiers are compared exactly.
        assert_ne!(IssueKey::new("arch-124"), key);
        assert_ne!(IssueKey::new(" ARCH-124"), key);
    }

    #[test]
    fn opaque_ids_serialise_transparently_as_plain_strings() {
        let id = AccountId::new("557058:abc-123");
        let json = serde_json::to_string(&id).expect("serialise");
        assert_eq!(json, "\"557058:abc-123\"");
        let back: AccountId = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, id);
        assert!(serde_json::from_str::<AccountId>("42").is_err());
        assert!(serde_json::from_str::<AccountId>("{\"0\":\"x\"}").is_err());
    }

    #[test]
    fn tenant_key_requires_both_account_and_site_to_match() {
        use std::collections::HashSet;

        let a_s1 = TenantKey::new("acc-a", "site-1");
        let a_s2 = TenantKey::new("acc-a", "site-2");
        let b_s1 = TenantKey::new("acc-b", "site-1");
        assert_eq!(a_s1, TenantKey::new("acc-a", "site-1"));
        assert_ne!(a_s1, a_s2);
        assert_ne!(a_s1, b_s1);

        let set: HashSet<TenantKey> = [a_s1.clone(), a_s2, b_s1, a_s1].into_iter().collect();
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn tenant_key_does_not_confuse_account_and_site_positions() {
        assert_ne!(TenantKey::new("x", "y"), TenantKey::new("y", "x"));
    }

    #[test]
    fn generation_bump_is_monotonic_and_returns_new_value() {
        let mut generation = Generation::default();
        assert_eq!(generation, Generation(0));
        let first = generation.bump();
        assert_eq!(first, Generation(1));
        assert_eq!(generation, first);
        let second = generation.bump();
        assert!(second > first);
        // A stale response tagged with `first` no longer matches the current generation.
        assert_ne!(first, generation);
    }

    #[test]
    fn generation_bump_wraps_without_panicking() {
        let mut generation = Generation(u64::MAX);
        assert_eq!(generation.bump(), Generation(0));
    }
}
