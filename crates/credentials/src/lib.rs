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
            .map_err(|e| JiraError::Credential(format!("keyring init failed: {e}")))?;
        entry
            .set_password(secret.expose())
            .map_err(|e| JiraError::Credential(format!("failed to save secret to OS keyring: {e}")))
    }

    fn load(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
    ) -> Result<Option<SecretToken>, JiraError> {
        let key = entry_key(tenant, purpose);
        let entry = keyring::Entry::new(&self.service, &key)
            .map_err(|e| JiraError::Credential(format!("keyring init failed: {e}")))?;
        match entry.get_password() {
            Ok(val) => Ok(Some(SecretToken::new(val))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(JiraError::Credential(format!(
                "failed to read secret from OS keyring: {e}"
            ))),
        }
    }

    fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
        let key = entry_key(tenant, purpose);
        let entry = keyring::Entry::new(&self.service, &key)
            .map_err(|e| JiraError::Credential(format!("keyring init failed: {e}")))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(JiraError::Credential(format!(
                "failed to delete secret from OS keyring: {e}"
            ))),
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
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = input.to_owned();
    for marker in ["Basic ", "Bearer ", "ATATT3x"] {
        if let Some(idx) = out.find(marker) {
            out.truncate(idx);
            out.push_str("[REDACTED_CREDENTIAL]");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
