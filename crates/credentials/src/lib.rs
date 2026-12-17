//! OS secret storage abstraction and secret redaction (PRD Section 7.4 & 12, ADR-003).
//!
//! Guarantees:
//! - Secrets are wrapped in `SecretToken` (`secrecy::SecretString`) whose `Debug`
//!   and `Display` always emit `[REDACTED]`.
//! - `OsKeyringStore` stores secrets exclusively in the OS keychain/secret-service
//!   and fails closed if the backend is unavailable.
//! - Keys are strictly partitioned by `(account_id, site_id, purpose)` so multiple
//!   sites or MCP vs REST credentials never collide. Each part is escaped, so a `:` inside
//!   an ID cannot make two credentials share a key; entries stored under the earlier,
//!   unescaped key are still read, and move to the new key when next stored.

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

/// The keyring key for a credential: `site:account:purpose`, with `%` and `:` in the site
/// and account escaped as `%25` and `%3A`. No escaped part contains a `:` and the escaping is
/// reversible, so different tenants or purposes never share a key. Parts without either
/// character are unchanged, so their entries keep the key they had before escaping.
fn entry_key(tenant: &TenantKey, purpose: CredentialPurpose) -> String {
    format!(
        "{}:{}:{}",
        escape_key_part(tenant.site_id.as_str()),
        escape_key_part(tenant.account_id.as_str()),
        purpose.as_str()
    )
}

fn escape_key_part(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    for c in part.chars() {
        match c {
            '%' => out.push_str("%25"),
            ':' => out.push_str("%3A"),
            _ => out.push(c),
        }
    }
    out
}

/// The unescaped key an earlier release used for this credential, when it differs from
/// [`entry_key`] and can only belong to this tenant and purpose.
///
/// That is when the account ID contains a `:` (Atlassian account IDs often do) and the site ID
/// does not (site IDs are host names). The site then runs to the first `:` and the purpose
/// follows the last one, so the old key names one credential. It also has more than three
/// `:`-separated parts, so it is never the current key of any other credential. Without a `:`
/// in the account the old key equals the current one, and with one in the site ID the old key
/// is ambiguous, so neither has a fallback.
fn legacy_entry_key(tenant: &TenantKey, purpose: CredentialPurpose) -> Option<String> {
    let site = tenant.site_id.as_str();
    let account = tenant.account_id.as_str();
    (account.contains(':') && !site.contains(':'))
        .then(|| format!("{site}:{account}:{}", purpose.as_str()))
}

/// The app-wide slot that holds the cache database key as 64 hex digits. It has no `:`, so it
/// can never equal a tenant entry key, and no tenant purge or sign-out touches it.
const CACHE_KEY_ENTRY: &str = "cache-database-key";

/// Secrets held under raw keys, which [`CredentialStore`] implementations share so the key
/// format and the fallback to the old format live in one place.
trait SecretSlots {
    fn read(&self, key: &str) -> Result<Option<SecretToken>, JiraError>;
    fn write(&self, key: &str, secret: &SecretToken) -> Result<(), JiraError>;
    /// Removing a missing entry is not an error.
    fn remove(&self, key: &str) -> Result<(), JiraError>;
}

/// Stores under the current key, then removes any entry under the old key, so the
/// credential is not left behind under a key that later reads would no longer prefer.
fn store_slot(
    slots: &impl SecretSlots,
    tenant: &TenantKey,
    purpose: CredentialPurpose,
    secret: &SecretToken,
) -> Result<(), JiraError> {
    slots.write(&entry_key(tenant, purpose), secret)?;
    match legacy_entry_key(tenant, purpose) {
        Some(legacy) => slots.remove(&legacy),
        None => Ok(()),
    }
}

/// Reads the current key, falling back to the old key. Reading never writes: an old entry
/// moves to the current key the next time the credential is stored.
fn load_slot(
    slots: &impl SecretSlots,
    tenant: &TenantKey,
    purpose: CredentialPurpose,
) -> Result<Option<SecretToken>, JiraError> {
    if let Some(secret) = slots.read(&entry_key(tenant, purpose))? {
        return Ok(Some(secret));
    }
    match legacy_entry_key(tenant, purpose) {
        Some(legacy) => slots.read(&legacy),
        None => Ok(None),
    }
}

/// Removes the credential under both the current and the old key.
fn delete_slot(
    slots: &impl SecretSlots,
    tenant: &TenantKey,
    purpose: CredentialPurpose,
) -> Result<(), JiraError> {
    slots.remove(&entry_key(tenant, purpose))?;
    match legacy_entry_key(tenant, purpose) {
        Some(legacy) => slots.remove(&legacy),
        None => Ok(()),
    }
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

    /// Reads the app-wide cache database key, as 64 hex digits, or `None` if none is stored.
    ///
    /// The default reports the slot as unsupported, so a store that does not hold the key fails
    /// closed rather than appearing empty.
    fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError> {
        Err(JiraError::Credential(
            "this credential store cannot hold the cache key".to_owned(),
        ))
    }

    /// Stores the app-wide cache database key, as 64 hex digits. Sign-out and tenant purges
    /// leave it in place. The default reports the slot as unsupported.
    fn store_cache_key(&self, _key_hex: &SecretToken) -> Result<(), JiraError> {
        Err(JiraError::Credential(
            "this credential store cannot hold the cache key".to_owned(),
        ))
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

impl OsKeyringStore {
    fn entry(&self, key: &str) -> Result<keyring::Entry, JiraError> {
        keyring::Entry::new(&self.service, key)
            .map_err(|e| keyring_failure("keyring init failed", &e))
    }
}

impl SecretSlots for OsKeyringStore {
    fn read(&self, key: &str) -> Result<Option<SecretToken>, JiraError> {
        match self.entry(key)?.get_password() {
            Ok(val) => Ok(Some(SecretToken::new(val))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(keyring_failure("failed to read secret from OS keyring", &e)),
        }
    }

    fn write(&self, key: &str, secret: &SecretToken) -> Result<(), JiraError> {
        self.entry(key)?
            .set_password(secret.expose())
            .map_err(|e| keyring_failure("failed to save secret to OS keyring", &e))
    }

    fn remove(&self, key: &str) -> Result<(), JiraError> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keyring_failure(
                "failed to delete secret from OS keyring",
                &e,
            )),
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
        store_slot(self, tenant, purpose, secret)
    }

    fn load(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
    ) -> Result<Option<SecretToken>, JiraError> {
        load_slot(self, tenant, purpose)
    }

    fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
        delete_slot(self, tenant, purpose)
    }
    fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError> {
        self.read(CACHE_KEY_ENTRY)
    }

    fn store_cache_key(&self, key_hex: &SecretToken) -> Result<(), JiraError> {
        self.write(CACHE_KEY_ENTRY, key_hex)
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

impl SecretSlots for InMemoryCredentialStore {
    fn read(&self, key: &str) -> Result<Option<SecretToken>, JiraError> {
        let guard = self
            .entries
            .read()
            .map_err(|_| JiraError::Credential("in-memory lock poisoned".to_owned()))?;
        Ok(guard.get(key).cloned())
    }

    fn write(&self, key: &str, secret: &SecretToken) -> Result<(), JiraError> {
        let mut guard = self
            .entries
            .write()
            .map_err(|_| JiraError::Credential("in-memory lock poisoned".to_owned()))?;
        guard.insert(key.to_owned(), secret.clone());
        Ok(())
    }

    fn remove(&self, key: &str) -> Result<(), JiraError> {
        let mut guard = self
            .entries
            .write()
            .map_err(|_| JiraError::Credential("in-memory lock poisoned".to_owned()))?;
        guard.remove(key);
        Ok(())
    }
}

impl CredentialStore for InMemoryCredentialStore {
    fn store(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
        secret: &SecretToken,
    ) -> Result<(), JiraError> {
        store_slot(self, tenant, purpose, secret)
    }

    fn load(
        &self,
        tenant: &TenantKey,
        purpose: CredentialPurpose,
    ) -> Result<Option<SecretToken>, JiraError> {
        load_slot(self, tenant, purpose)
    }

    fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
        delete_slot(self, tenant, purpose)
    }
    fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError> {
        self.read(CACHE_KEY_ENTRY)
    }

    fn store_cache_key(&self, key_hex: &SecretToken) -> Result<(), JiraError> {
        self.write(CACHE_KEY_ENTRY, key_hex)
    }
}

const REDACTED_CREDENTIAL: &str = "[REDACTED_CREDENTIAL]";

/// Sanitises untrusted text, such as an error body from Jira or a proxy in front of it, before
/// it is logged or shown: everything from the first credential on is replaced with
/// `[REDACTED_CREDENTIAL]`.
///
/// A credential is a `Basic` or `Bearer` scheme followed by spaces or tabs and a token (the
/// scheme matched case-insensitively, as HTTP auth schemes are), an Atlassian API token
/// (`ATATT3x…`), or a JSON Web Token (`eyJ…` with at least two dot-separated parts). After
/// `Basic`, a word in lower-case letters, or capitalised, is prose ("Basic authentication
/// is…"), not base64 credentials, so it is left alone. After `Bearer` any word counts as a
/// token, so prose such as "Bearer token has expired" is hidden too.
pub fn redact_sensitive_text(input: &str) -> String {
    let text = input.as_bytes();
    // Every match starts at an ASCII byte, which is always a `char` boundary.
    match (0..text.len()).find(|&i| credential_starts_at(text, i)) {
        Some(idx) => format!("{}{REDACTED_CREDENTIAL}", &input[..idx]),
        None => input.to_owned(),
    }
}

fn credential_starts_at(text: &[u8], i: usize) -> bool {
    let rest = &text[i..];
    starts_with_ignoring_case(rest, b"atatt3x")
        || is_json_web_token(rest)
        || scheme_credential(text, i, b"basic", |token| {
            let base64 = token
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                .count();
            // A word, capitalised or not, is prose; base64 mixes cases, digits and symbols.
            base64 > 0 && token[1..base64].iter().any(|b| !b.is_ascii_lowercase())
        })
        || scheme_credential(text, i, b"bearer", |token| !token.is_empty())
}

fn starts_with_ignoring_case(text: &[u8], prefix: &[u8]) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// Whether `scheme` starts a word at `i` and is followed by spaces or tabs and a token that
/// `is_credential` accepts.
fn scheme_credential(
    text: &[u8],
    i: usize,
    scheme: &[u8],
    is_credential: impl Fn(&[u8]) -> bool,
) -> bool {
    let starts_word = i == 0 || !text[i - 1].is_ascii_alphanumeric();
    if !starts_word || !starts_with_ignoring_case(&text[i..], scheme) {
        return false;
    }
    let after = &text[i + scheme.len()..];
    let gap = after
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    let token = &after[gap..];
    let token_len = token
        .iter()
        .take_while(|b| !b.is_ascii_whitespace())
        .count();
    gap > 0 && is_credential(&token[..token_len])
}

/// Whether `text` starts with a JSON Web Token: base64url segments joined by dots, the first
/// starting `eyJ` (the encoding of `{"`).
fn is_json_web_token(text: &[u8]) -> bool {
    let segment = |part: &[u8]| {
        part.iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            .count()
    };
    if !text.starts_with(b"eyJ") {
        return false;
    }
    let header = segment(text);
    text.get(header) == Some(&b'.') && segment(&text[header + 1..]) > 0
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

    const ALL_PURPOSES: [CredentialPurpose; 4] = [
        CredentialPurpose::JiraApiToken,
        CredentialPurpose::JiraOAuthAccess,
        CredentialPurpose::JiraOAuthRefresh,
        CredentialPurpose::RovoMcpToken,
    ];

    /// Real account IDs carry a colon (`557058:...`), so this is the common stored case.
    const LEGACY_KEY: &str = "acme.example.net:557058:private-account:jira_api_token";

    fn legacy_tenant() -> TenantKey {
        TenantKey::new("557058:private-account", "acme.example.net")
    }

    /// Puts a secret straight under `key`, as an earlier release stored it.
    fn seed(store: &InMemoryCredentialStore, key: &str, secret: &str) {
        store
            .entries
            .write()
            .expect("lock")
            .insert(key.to_owned(), SecretToken::new(secret));
    }

    fn stored_keys(store: &InMemoryCredentialStore) -> Vec<String> {
        let mut keys: Vec<String> = store
            .entries
            .read()
            .expect("lock")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn different_tenants_and_purposes_never_share_a_keyring_key() {
        let tenants = [
            ("acme.example.net", "acc-1"),
            ("acme.example.net", "557058:private-account"),
            // The separator inside a part must not move the boundaries between parts.
            ("a:b", "c"),
            ("a", "b:c"),
            ("a", "b:c:jira_api_token"),
            // Nor may the escape character itself, or an already escaped separator.
            ("acme.example.net", "x:y"),
            ("acme.example.net", "x%3Ay"),
            ("acme.example.net", "x%253Ay"),
            ("acme.example.net", "x%y"),
            ("acme.example.net", "%"),
            ("acme.example.net", ""),
            ("", "acme.example.net"),
        ];
        let mut seen = HashMap::new();
        for (site, account) in tenants {
            for purpose in ALL_PURPOSES {
                let key = entry_key(&TenantKey::new(account, site), purpose);
                if let Some(earlier) = seen.insert(key.clone(), (site, account, purpose)) {
                    panic!(
                        "{key:?} names both {earlier:?} and {:?}",
                        (site, account, purpose)
                    );
                }
            }
        }
    }

    #[test]
    fn keys_without_separators_keep_their_existing_format() {
        assert_eq!(
            entry_key(
                &TenantKey::new("acc-1", "acme.example.net"),
                CredentialPurpose::JiraApiToken
            ),
            "acme.example.net:acc-1:jira_api_token"
        );
    }

    #[test]
    fn a_credential_stored_under_the_old_key_format_is_still_readable() {
        let store = InMemoryCredentialStore::new();
        seed(&store, LEGACY_KEY, "old-token");
        let loaded = store
            .load(&legacy_tenant(), CredentialPurpose::JiraApiToken)
            .expect("load")
            .expect("the old entry is found");
        assert_eq!(loaded.expose(), "old-token");
    }

    #[test]
    fn storing_a_credential_moves_it_off_the_old_key() {
        let store = InMemoryCredentialStore::new();
        seed(&store, LEGACY_KEY, "old-token");
        store
            .store(
                &legacy_tenant(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("new-token"),
            )
            .expect("store");
        let keys = stored_keys(&store);
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert_ne!(keys[0], LEGACY_KEY, "the old entry must be replaced");
        assert_eq!(
            store
                .load(&legacy_tenant(), CredentialPurpose::JiraApiToken)
                .expect("load")
                .expect("present")
                .expose(),
            "new-token"
        );
    }

    #[test]
    fn signing_out_removes_credentials_stored_under_the_old_key() {
        let store = InMemoryCredentialStore::new();
        seed(&store, LEGACY_KEY, "old-token");
        store.purge_tenant(&legacy_tenant()).expect("purge");
        assert!(stored_keys(&store).is_empty());
    }

    #[test]
    fn the_old_key_fallback_never_reads_another_tenants_entry() {
        let store = InMemoryCredentialStore::new();
        let colon = TenantKey::new("x:y", "acme.example.net");
        store
            .store(
                &colon,
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("colon-token"),
            )
            .expect("store");
        // An account whose ID spells out the escaped colon must not find that entry.
        for lookalike in ["x%3Ay", "x%3Ay:z"] {
            let other = TenantKey::new(lookalike, "acme.example.net");
            assert!(
                store
                    .load(&other, CredentialPurpose::JiraApiToken)
                    .expect("load")
                    .is_none(),
                "{lookalike:?} read another tenant's credential"
            );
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
    fn redacts_credentials_separated_by_tabs() {
        for raw in [
            "Authorization:\tBearer\tsecret-access-token",
            "Authorization: Basic\tdXNlcjpzZWNyZXQ=",
            "failed: bearer \t secret-access-token",
        ] {
            let redacted = redact_sensitive_text(raw);
            assert!(
                !redacted.contains("secret-access-token") && !redacted.contains("dXNlcjpzZWNyZXQ"),
                "{raw:?} -> {redacted:?}"
            );
            assert!(redacted.ends_with("[REDACTED_CREDENTIAL]"), "{redacted:?}");
        }
    }

    #[test]
    fn redacts_json_web_tokens_without_a_scheme() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.c2lnbmF0dXJl";
        for raw in [
            format!("token={jwt}"),
            format!("rejected {jwt} after expiry"),
            format!("access_token\t{jwt}"),
        ] {
            let redacted = redact_sensitive_text(&raw);
            assert!(
                !redacted.contains("eyJzdWIiOiJ4In0"),
                "{raw:?} -> {redacted:?}"
            );
            assert!(redacted.contains("[REDACTED_CREDENTIAL]"), "{redacted:?}");
        }
    }

    #[test]
    fn ordinary_text_about_authentication_is_left_alone() {
        for clean in [
            "Basic authentication with passwords is deprecated. See the deprecation notice.",
            "Use basic auth or an API token.",
            "Basic Authentication has been disabled on this instance.",
            "The key eyJ is not a token.",
        ] {
            assert_eq!(redact_sensitive_text(clean), clean);
        }
        // Any word after "Bearer" is treated as a token ("BEARER abc" must be hidden), so
        // prose like this is over-redacted: hiding too much is the safe side.
        assert_eq!(
            redact_sensitive_text("Bearer token has expired"),
            "[REDACTED_CREDENTIAL]"
        );
    }

    #[test]
    fn the_cache_key_round_trips() {
        let store = InMemoryCredentialStore::new();
        assert!(store.load_cache_key().expect("load").is_none());

        store
            .store_cache_key(&SecretToken::new("ab".repeat(32)))
            .expect("store");
        store
            .store_cache_key(&SecretToken::new("cd".repeat(32)))
            .expect("overwrite");
        assert_eq!(
            store
                .load_cache_key()
                .expect("load")
                .expect("present")
                .expose(),
            "cd".repeat(32)
        );
    }

    #[test]
    fn the_cache_key_is_separate_from_every_tenant_slot() {
        let store = InMemoryCredentialStore::new();
        let tenant = TenantKey::new("acc-1", "site-a");
        for purpose in [
            CredentialPurpose::JiraApiToken,
            CredentialPurpose::JiraOAuthAccess,
            CredentialPurpose::JiraOAuthRefresh,
            CredentialPurpose::RovoMcpToken,
        ] {
            store
                .store(&tenant, purpose, &SecretToken::new("tenant-secret"))
                .expect("store");
        }
        assert!(store.load_cache_key().expect("load").is_none());
    }

    #[test]
    fn purging_a_tenant_keeps_the_cache_key() {
        let store = InMemoryCredentialStore::new();
        let tenant = TenantKey::new("acc-1", "site-a");
        store
            .store(
                &tenant,
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("t"),
            )
            .expect("store");
        store
            .store_cache_key(&SecretToken::new("ef".repeat(32)))
            .expect("store key");

        store.purge_tenant(&tenant).expect("purge");

        assert_eq!(
            store
                .load_cache_key()
                .expect("load")
                .expect("kept")
                .expose(),
            "ef".repeat(32)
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

    /// Keyring entries that share one map, so an entry written under one key can be read
    /// through another `Entry` for the same key, as with a real keyring.
    #[derive(Default)]
    struct SharedKeyring(std::sync::Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>>);

    struct SharedItem {
        key: String,
        map: std::sync::Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>>,
    }

    impl keyring::credential::CredentialApi for SharedItem {
        fn set_secret(&self, secret: &[u8]) -> keyring::Result<()> {
            let mut map = self.map.lock().expect("lock");
            map.insert(self.key.clone(), secret.to_vec());
            Ok(())
        }
        fn get_secret(&self) -> keyring::Result<Vec<u8>> {
            let map = self.map.lock().expect("lock");
            map.get(&self.key).cloned().ok_or(keyring::Error::NoEntry)
        }
        fn delete_credential(&self) -> keyring::Result<()> {
            let mut map = self.map.lock().expect("lock");
            map.remove(&self.key)
                .map(|_| ())
                .ok_or(keyring::Error::NoEntry)
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl keyring::credential::CredentialBuilderApi for SharedKeyring {
        fn build(
            &self,
            _target: Option<&str>,
            _service: &str,
            user: &str,
        ) -> keyring::Result<Box<keyring::credential::Credential>> {
            Ok(Box::new(SharedItem {
                key: user.to_owned(),
                map: std::sync::Arc::clone(&self.0),
            }))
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

        // A keyring entry under the old, unescaped key is read, moved by the next store and
        // removed by a purge.
        let keyring = SharedKeyring::default();
        let map = std::sync::Arc::clone(&keyring.0);
        keyring::set_default_credential_builder(Box::new(keyring));
        keyring::Entry::new("rusty-jira-test", LEGACY_KEY)
            .expect("entry")
            .set_password("old-token")
            .expect("seed the old entry");
        let tenant_with_colon = legacy_tenant();
        assert_eq!(
            store
                .load(&tenant_with_colon, purpose)
                .expect("load")
                .expect("old entry read")
                .expose(),
            "old-token"
        );
        store
            .store(&tenant_with_colon, purpose, &SecretToken::new("new-token"))
            .expect("store");
        let keys: Vec<String> = map.lock().expect("lock").keys().cloned().collect();
        assert_eq!(keys, vec![entry_key(&tenant_with_colon, purpose)]);
        map.lock()
            .expect("lock")
            .insert(LEGACY_KEY.to_owned(), b"old-token".to_vec());
        store.purge_tenant(&tenant_with_colon).expect("purge");
        assert!(map.lock().expect("lock").is_empty());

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
