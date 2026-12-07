//! OS secret storage abstraction and secret redaction (PRD Section 7.4 & 12, ADR-003).
//!
//! Guarantees:
//! - Secrets are wrapped in `SecretToken` (`secrecy::SecretString`) whose `Debug`
//!   and `Display` always emit `[REDACTED]`.
//! - `OsKeyringStore` stores secrets exclusively in the OS keychain/secret-service
//!   and fails closed if the backend is unavailable.
//! - Keys are strictly partitioned by `(account_id, site_id, purpose)` so multiple
//!   sites or MCP vs REST credentials never collide.

use rusty_jira_domain::{JiraError, TenantKey};
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashMap;
use std::fmt;
use std::sync::RwLock;

const SERVICE_NAME: &str = "rusty-jira";

/// Redacted secret wrapper that zeroes memory on drop and never prints raw contents.
#[derive(Clone)]
pub struct SecretToken(SecretString);

impl SecretToken {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(SecretString::from(raw.into()))
    }

    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }

    pub fn is_empty(&self) -> bool {
        self.0.expose_secret().is_empty()
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

impl fmt::Display for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialPurpose {
    JiraApiToken,
    JiraOAuthAccess,
    JiraOAuthRefresh,
    RovoMcpToken,
}

impl CredentialPurpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::JiraApiToken => "jira_api_token",
            Self::JiraOAuthAccess => "jira_oauth_access",
            Self::JiraOAuthRefresh => "jira_oauth_refresh",
            Self::RovoMcpToken => "rovo_mcp_token",
        }
    }
}

fn entry_key(tenant: &TenantKey, purpose: CredentialPurpose) -> String {
    format!(
        "{}:{}:{}",
        tenant.site_id.as_str(),
        tenant.account_id.as_str(),
        purpose.as_str()
    )
}

/// A credential error for a failed keyring call, described by `context`.
///
/// An ambiguous match is counted rather than listed: the keyring lists each matching item
/// with its attributes, which carry the entry key and so the site and account ID.
fn keyring_failure(context: &str, e: &keyring::Error) -> JiraError {
    match e {
        keyring::Error::Ambiguous(items) => JiraError::Credential(format!(
            "{context}: the entry is matched by {} credentials",
            items.len()
        )),
        _ => JiraError::Credential(format!("{context}: {e}")),
    }
}

/// Port for OS-backed credential persistence.
pub trait CredentialStore: Send + Sync {
    fn store(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
        secret: &SecretToken,
    ) -> Result<(), JiraError>;

    fn load(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
    ) -> Result<Option<SecretToken>, JiraError>;

    fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError>;

    /// Removes all known credential slots for a tenant on explicit sign-out/purge (FR-15).
    fn purge_tenant(&self, tenant: &TenantKey) -> Result<(), JiraError> {
        for purpose in [
            CredentialPurpose::JiraApiToken,
            CredentialPurpose::JiraOAuthAccess,
            CredentialPurpose::JiraOAuthRefresh,
            CredentialPurpose::RovoMcpToken,
        ] {
            self.delete(tenant, purpose)?;
        }
        Ok(())
    }
}

/// Production OS keychain / secret-service backend. Fails closed when unavailable.
#[derive(Debug, Default)]
pub struct OsKeyringStore {
    service: String,
}

impl OsKeyringStore {
    pub fn new() -> Self {
        Self {
            service: SERVICE_NAME.to_owned(),
        }
    }

    pub fn with_service(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }
}

impl CredentialStore for OsKeyringStore {
    fn store(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
        secret: &SecretToken,
    ) -> Result<(), JiraError> {
        let key = entry_key(tenant, purpose);
        let entry = keyring::Entry::new(&self.service, &key)
            .map_err(|e| keyring_failure("keyring init failed", &e))?;
        entry
            .set_password(secret.expose())
            .map_err(|e| keyring_failure("failed to save secret to OS keyring", &e))
    }

    fn load(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
    ) -> Result<Option<SecretToken>, JiraError> {
        let key = entry_key(tenant, purpose);
        let entry = keyring::Entry::new(&self.service, &key)
            .map_err(|e| keyring_failure("keyring init failed", &e))?;
        match entry.get_password() {
            Ok(val) => Ok(Some(SecretToken::new(val))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(keyring_failure("failed to read secret from OS keyring", &e)),
        }
    }

    fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
        let key = entry_key(tenant, purpose);
        let entry = keyring::Entry::new(&self.service, &key)
            .map_err(|e| keyring_failure("keyring init failed", &e))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keyring_failure(
                "failed to delete secret from OS keyring",
                &e,
            )),
        }
    }
}

/// Ephemeral in-memory credential store for automated tests and non-persistent demo mode.
#[derive(Debug, Default)]
pub struct InMemoryCredentialStore {
    entries: RwLock<HashMap<String, SecretToken>>,
}

impl InMemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for InMemoryCredentialStore {
    fn store(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
        secret: &SecretToken,
    ) -> Result<(), JiraError> {
        let key = entry_key(tenant, purpose);
        let mut guard = self
            .entries
            .write()
            .map_err(|_| JiraError::Credential("in-memory lock poisoned".to_owned()))?;
        guard.insert(key, secret.clone());
        Ok(())
    }

    fn load(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
    ) -> Result<Option<SecretToken>, JiraError> {
        let key = entry_key(tenant, purpose);
        let guard = self
            .entries
            .read()
            .map_err(|_| JiraError::Credential("in-memory lock poisoned".to_owned()))?;
        Ok(guard.get(&key).cloned())
    }

    fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
        let key = entry_key(tenant, purpose);
        let mut guard = self
            .entries
            .write()
            .map_err(|_| JiraError::Credential("in-memory lock poisoned".to_owned()))?;
        guard.remove(&key);
        Ok(())
    }
}

/// Sanitizes arbitrary text before logging to strip accidental bearer/basic auth headers.
/// Markers are matched case-insensitively (HTTP auth schemes are case-insensitive).
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = input.to_owned();
    for marker in ["basic ", "bearer ", "atatt3x"] {
        // ASCII lowercasing keeps byte offsets identical, so `idx` is valid in `out`.
        if let Some(idx) = out.to_ascii_lowercase().find(marker) {
            out.truncate(idx);
            out.push_str("[REDACTED_CREDENTIAL]");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keyring item that describes itself with its entry key, as the Linux secret-service
    /// backend's credentials do in `Debug`.
    struct DescribedItem {
        username: String,
    }

    impl keyring::credential::CredentialApi for DescribedItem {
        fn set_secret(&self, _: &[u8]) -> keyring::Result<()> {
            Ok(())
        }
        fn get_secret(&self) -> keyring::Result<Vec<u8>> {
            Err(keyring::Error::NoEntry)
        }
        fn delete_credential(&self) -> keyring::Result<()> {
            Ok(())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn debug_fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "DescribedItem {{ username: {:?} }}", self.username)
        }
    }

    #[test]
    fn an_ambiguous_keyring_match_is_reported_without_the_entry_key() {
        let key = entry_key(
            &TenantKey::new("557058:private-account", "acme.example.net"),
            CredentialPurpose::JiraApiToken,
        );
        let items: Vec<Box<keyring::credential::Credential>> = vec![
            Box::new(DescribedItem {
                username: key.clone(),
            }),
            Box::new(DescribedItem { username: key }),
        ];
        let message = keyring_failure(
            "failed to read secret from OS keyring",
            &keyring::Error::Ambiguous(items),
        )
        .to_string();
        assert!(message.contains("2"), "{message}");
        for leaked in ["private-account", "acme.example.net"] {
            assert!(!message.contains(leaked), "{leaked} in {message:?}");
        }
    }

    #[test]
    fn secret_token_never_leaks_in_debug_or_display() {
        let tok = SecretToken::new("ATATT3x-super-secret-token-value");
        let debug_str = format!("{tok:?}");
        let display_str = format!("{tok}");
        assert!(!debug_str.contains("super-secret"));
        assert!(!display_str.contains("super-secret"));
        assert_eq!(display_str, "[REDACTED]");
    }

    #[test]
    fn tenant_isolation_and_purge() {
        let store = InMemoryCredentialStore::new();
        let t1 = TenantKey::new("acc-1", "site-a");
        let t2 = TenantKey::new("acc-2", "site-b");

        store
            .store(
                &t1,
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("tok-a"),
            )
            .expect("store t1");
        store
            .store(
                &t2,
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("tok-b"),
            )
            .expect("store t2");

        assert_eq!(
            store
                .load(&t1, CredentialPurpose::JiraApiToken)
                .expect("load")
                .expect("present")
                .expose(),
            "tok-a"
        );

        store.purge_tenant(&t1).expect("purge t1");
        assert!(
            store
                .load(&t1, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_none()
        );
        assert!(
            store
                .load(&t2, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_some()
        );
    }

    #[test]
    fn redacts_auth_headers() {
        let msg = "Authorization: Basic dXNlcjpwYXNz failed";
        let redacted = redact_sensitive_text(msg);
        assert!(!redacted.contains("dXNlcjpwYXNz"));
        assert!(redacted.contains("[REDACTED_CREDENTIAL]"));
    }

    #[test]
    fn redacts_bearer_tokens_and_atlassian_api_tokens() {
        let bearer = redact_sensitive_text("request failed: Bearer eyJhbGciOi.secret");
        assert_eq!(bearer, "request failed: [REDACTED_CREDENTIAL]");

        let api_token = redact_sensitive_text("token=ATATT3xFfGF0-secret-suffix");
        assert!(!api_token.contains("secret-suffix"));

        let clean = "GET /rest/api/3/myself returned 401";
        assert_eq!(redact_sensitive_text(clean), clean);
    }

    #[test]
    fn redaction_markers_are_case_insensitive() {
        for raw in [
            "failed: bearer eyJ-lower-secret",
            "failed: BEARER eyJ-upper-secret",
            "Authorization: basic dXNlcjpwYXNz-secret",
            "token=atatt3x-lower-secret",
        ] {
            let redacted = redact_sensitive_text(raw);
            assert!(!redacted.contains("secret"), "{raw:?} -> {redacted:?}");
            assert!(redacted.ends_with("[REDACTED_CREDENTIAL]"));
        }
        // Multi-byte text before the marker must not disturb the cut position.
        assert_eq!(
            redact_sensitive_text("Échec: BEARER abc"),
            "Échec: [REDACTED_CREDENTIAL]"
        );
    }

    #[test]
    fn store_load_delete_round_trip() {
        let store = InMemoryCredentialStore::new();
        let tenant = TenantKey::new("acc-1", "site-a");
        let purpose = CredentialPurpose::JiraApiToken;

        assert!(store.load(&tenant, purpose).expect("load").is_none());

        store
            .store(&tenant, purpose, &SecretToken::new("first"))
            .expect("store");
        store
            .store(&tenant, purpose, &SecretToken::new("second"))
            .expect("overwrite");
        assert_eq!(
            store
                .load(&tenant, purpose)
                .expect("load")
                .expect("present")
                .expose(),
            "second"
        );

        store.delete(&tenant, purpose).expect("delete");
        assert!(store.load(&tenant, purpose).expect("load").is_none());
        store
            .delete(&tenant, purpose)
            .expect("deleting a missing secret is not an error");
    }

    #[test]
    fn purposes_are_isolated_and_purge_clears_every_slot() {
        let store = InMemoryCredentialStore::new();
        let tenant = TenantKey::new("acc-1", "site-a");
        let purposes = [
            CredentialPurpose::JiraApiToken,
            CredentialPurpose::JiraOAuthAccess,
            CredentialPurpose::JiraOAuthRefresh,
            CredentialPurpose::RovoMcpToken,
        ];
        for (i, purpose) in purposes.iter().enumerate() {
            store
                .store(&tenant, *purpose, &SecretToken::new(format!("tok-{i}")))
                .expect("store");
        }
        for (i, purpose) in purposes.iter().enumerate() {
            assert_eq!(
                store
                    .load(&tenant, *purpose)
                    .expect("load")
                    .expect("present")
                    .expose(),
                format!("tok-{i}")
            );
        }

        // Same account on another site must not see these secrets.
        let other_site = TenantKey::new("acc-1", "site-b");
        assert!(
            store
                .load(&other_site, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_none()
        );

        store.purge_tenant(&tenant).expect("purge");
        for purpose in purposes {
            assert!(store.load(&tenant, purpose).expect("load").is_none());
        }
    }

    #[test]
    fn in_memory_store_debug_output_never_contains_secrets() {
        let store = InMemoryCredentialStore::new();
        store
            .store(
                &TenantKey::new("acc-1", "site-a"),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("ATATT3x-in-memory-secret"),
            )
            .expect("store");
        let rendered = format!("{store:?}");
        assert!(!rendered.contains("in-memory-secret"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn secret_token_reports_emptiness_without_exposing_value() {
        assert!(SecretToken::new("").is_empty());
        let tok = SecretToken::new("value");
        assert!(!tok.is_empty());
        assert_eq!(format!("{:?}", tok.clone()), "SecretToken([REDACTED])");
    }

    /// Credential store whose backend is always unavailable.
    struct UnavailableStore;

    impl CredentialStore for UnavailableStore {
        fn store(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
            _: &SecretToken,
        ) -> Result<(), JiraError> {
            Err(JiraError::Credential("unavailable".into()))
        }
        fn load(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            Err(JiraError::Credential("unavailable".into()))
        }
        fn delete(&self, _: &TenantKey, _: CredentialPurpose) -> Result<(), JiraError> {
            Err(JiraError::Credential("unavailable".into()))
        }
    }

    #[test]
    fn purge_reports_failure_when_backend_is_unavailable() {
        let err = UnavailableStore
            .purge_tenant(&TenantKey::new("acc-1", "site-a"))
            .expect_err("purge must not claim success");
        assert!(matches!(err, JiraError::Credential(_)));
    }

    /// Builds mock keyring credentials that always fail with `NoStorageAccess`,
    /// as a locked or missing OS secret service would.
    struct LockedKeyringBuilder;

    impl keyring::credential::CredentialBuilderApi for LockedKeyringBuilder {
        fn build(
            &self,
            _target: Option<&str>,
            _service: &str,
            _user: &str,
        ) -> keyring::Result<Box<keyring::credential::Credential>> {
            let credential = keyring::mock::MockCredential::default();
            credential.set_error(keyring::Error::NoStorageAccess(Box::new(
                std::io::Error::other("secret service locked"),
            )));
            Ok(Box::new(credential))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// Fails to create any keyring entry at all.
    struct MissingKeyringBuilder;

    impl keyring::credential::CredentialBuilderApi for MissingKeyringBuilder {
        fn build(
            &self,
            _target: Option<&str>,
            _service: &str,
            _user: &str,
        ) -> keyring::Result<Box<keyring::credential::Credential>> {
            Err(keyring::Error::PlatformFailure(Box::new(
                std::io::Error::other("no secret service"),
            )))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// The keyring default builder is process-global, so every `OsKeyringStore`
    /// assertion lives in this single test and the real OS keyring is never touched.
    #[test]
    fn os_keyring_store_maps_missing_entries_and_fails_closed() {
        let tenant = TenantKey::new("acc-test", "site-test");
        let purpose = CredentialPurpose::JiraApiToken;
        let secret = SecretToken::new("never-persisted");

        // Healthy (mock) backend: a missing entry is `None`, deleting it is a no-op.
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let store = OsKeyringStore::with_service("rusty-jira-test");
        assert!(store.load(&tenant, purpose).expect("load").is_none());
        store.delete(&tenant, purpose).expect("delete missing");
        store.purge_tenant(&tenant).expect("purge missing");
        store.store(&tenant, purpose, &secret).expect("store");

        // Locked backend: every operation fails closed with a credential error;
        // a read failure is never reported as "no credential".
        keyring::set_default_credential_builder(Box::new(LockedKeyringBuilder));
        assert!(matches!(
            store.store(&tenant, purpose, &secret),
            Err(JiraError::Credential(_))
        ));
        assert!(matches!(
            store.load(&tenant, purpose),
            Err(JiraError::Credential(_))
        ));
        assert!(matches!(
            store.delete(&tenant, purpose),
            Err(JiraError::Credential(_))
        ));
        assert!(matches!(
            store.purge_tenant(&tenant),
            Err(JiraError::Credential(_))
        ));

        // Backend cannot be initialised at all.
        keyring::set_default_credential_builder(Box::new(MissingKeyringBuilder));
        for result in [
            store.store(&tenant, purpose, &secret).map(|_| ()),
            store.load(&tenant, purpose).map(|_| ()),
            store.delete(&tenant, purpose),
        ] {
            match result {
                Err(JiraError::Credential(msg)) => {
                    assert!(msg.contains("keyring init failed"));
                    assert!(!msg.contains("never-persisted"));
                }
                other => panic!("expected credential error, got {other:?}"),
            }
        }

        // Leave the process on the mock backend for safety.
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    }
}
