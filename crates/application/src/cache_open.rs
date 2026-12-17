//! Opening the cache at start-up (#35): reading the database key from the credential store,
//! then creating, converting, or opening the encrypted cache with it, or keeping the cache in
//! memory only when there is no key to use or a plaintext cache could not be converted.
//!
//! [`open_cache`] runs before the window opens. It needs no GPUI, so it is tested headlessly.

use crate::RESTORE_TIME_LIMIT;
use rusty_jira_credentials::{CredentialStore, SecretToken};
use rusty_jira_domain::JiraError;
use rusty_jira_storage::{
    CacheFileState, ConversionError, DataDirLock, DatabaseKey, SqliteStorage,
    convert_plaintext_cache, inspect_cache_file, lock_dir_of, plaintext_saved_tenants,
    recover_interrupted_conversion, remove_cache_files,
};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

/// How long start-up waits for the credential store to hand over the cache key, long enough
/// to answer a keyring unlock prompt. It covers the whole exchange: reading the key and, when
/// there is none, generating, storing and reading it back.
pub const CACHE_KEY_TIME_LIMIT: Duration = RESTORE_TIME_LIMIT;

/// Whether this session keeps the cache on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Persistence {
    /// The cache is on disk, encrypted with the key held in the credential store.
    #[default]
    Encrypted,
    /// The cache is in memory only, and nothing is kept after quitting.
    NotSaving(NotSavingReason),
}

/// Why the cache is kept in memory only this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSavingReason {
    /// The credential store failed when asked for the cache key.
    CredentialStoreUnavailable,
    /// The credential store did not hand over the cache key within the time limit.
    CredentialStoreTimedOut,
    /// No cache key was stored, and a new one could not be stored and read back.
    KeyNotStored,
    /// The plaintext cache an earlier version left could not be converted to an encrypted
    /// one, for a reason that does not show it is damaged, such as a full disk or a
    /// permission error. It is left as it was, and converted at a later start.
    CacheNotConverted,
}

impl NotSavingReason {
    /// A plain sentence for the UI saying what went wrong.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::CredentialStoreUnavailable => {
                "The system's credential store could not be reached."
            }
            Self::CredentialStoreTimedOut => {
                "The system's credential store did not answer in time."
            }
            Self::KeyNotStored => {
                "The cache key could not be saved in the system's credential store."
            }
            Self::CacheNotConverted => {
                "The cache from an earlier version could not be converted to an encrypted one."
            }
        }
    }
}

/// The cache start-up opened, and whether it is kept on disk.
pub struct OpenedCache {
    /// The cache: encrypted on disk, or in memory when [`Self::persistence`] says so. Either
    /// way it holds the data-directory lock until its last clone is dropped.
    pub storage: SqliteStorage,
    /// Whether the cache is kept on disk.
    pub persistence: Persistence,
}

/// Opens the cache at `db_path` for this run of the app (#35).
///
/// It first locks the directory that holds `db_path`, so a second copy of the app stops with
/// [`JiraError::AlreadyRunning`] before it asks the credential store for anything. It then
/// reads the cache key from `credentials`, generating and storing one if none (or a malformed
/// one) is stored, all within `time_limit`. Without a key it touches no file, a plaintext
/// cache included, and opens an in-memory cache, saying why in [`OpenedCache::persistence`].
///
/// With a key, it finishes a conversion an earlier run left unfinished, then:
/// - creates an encrypted cache where there is none;
/// - converts a plaintext cache, left by a release before the cache was encrypted, to an
///   encrypted one. A failure that leaves the plaintext intact removes nothing: the session
///   runs on an in-memory cache ([`NotSavingReason::CacheNotConverted`]) and a later start
///   tries again. Only a plaintext proven bad ([`ConversionError::PlaintextBad`]) is reset:
///   its saved sites are read, its files overwritten and removed, then the sites'
///   credentials purged, before a new cache is created;
/// - opens an encrypted cache, replacing it with a new one only if it cannot be read with
///   the key ([`JiraError::CacheUnreadable`]).
///
/// Any other failure is returned, and nothing is removed.
pub async fn open_cache(
    db_path: &Path,
    credentials: Arc<dyn CredentialStore>,
    time_limit: Duration,
) -> Result<OpenedCache, JiraError> {
    open_cache_with(db_path, credentials, time_limit, convert_plaintext_cache).await
}

/// [`open_cache`], with `convert` converting a plaintext cache, so that tests can make the
/// conversion fail.
async fn open_cache_with(
    db_path: &Path,
    credentials: Arc<dyn CredentialStore>,
    time_limit: Duration,
    convert: fn(&Path, &DatabaseKey) -> Result<(), ConversionError>,
) -> Result<OpenedCache, JiraError> {
    let lock = lock_dir_of(db_path)?;
    let key = match exchange_key_within(Arc::clone(&credentials), time_limit).await? {
        Ok(key) => key,
        Err(reason) => return not_saving(reason, &lock),
    };
    let path = db_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        open_with_key(&path, &key, &lock, credentials.as_ref(), convert)
    })
    .await
    // The join error is not shown: a panic message could carry anything.
    .unwrap_or_else(|_| {
        Err(JiraError::Storage(
            "opening the cache stopped before it finished".to_owned(),
        ))
    })
}

/// An in-memory cache for this session, holding `lock`, because of `reason`.
fn not_saving(reason: NotSavingReason, lock: &DataDirLock) -> Result<OpenedCache, JiraError> {
    info!(?reason, "keeping the cache in memory only for this session");
    Ok(OpenedCache {
        storage: SqliteStorage::open_in_memory_holding(lock)?,
        persistence: Persistence::NotSaving(reason),
    })
}

/// The encrypted cache at `path`, opened with `key` while `lock` is held.
fn encrypted(path: &Path, key: &DatabaseKey, lock: &DataDirLock) -> Result<OpenedCache, JiraError> {
    Ok(OpenedCache {
        storage: SqliteStorage::open_locked(path, key, lock)?,
        persistence: Persistence::Encrypted,
    })
}

/// Runs [`exchange_key`] on the blocking pool, giving up after `time_limit`. A call that has
/// started is not cancelled: if it finishes later, its result is dropped.
///
/// The outer `Err` is a failure to generate a key; the inner one why there is no key to use.
async fn exchange_key_within(
    credentials: Arc<dyn CredentialStore>,
    time_limit: Duration,
) -> Result<Result<DatabaseKey, NotSavingReason>, JiraError> {
    let exchange = tokio::task::spawn_blocking(move || exchange_key(credentials.as_ref()));
    match tokio::time::timeout(time_limit, exchange).await {
        Err(_) => Ok(Err(NotSavingReason::CredentialStoreTimedOut)),
        // Fail closed when the call panicked. The join error is not shown: a panic message
        // could carry anything.
        Ok(Err(_)) => Ok(Err(NotSavingReason::CredentialStoreUnavailable)),
        Ok(Ok(outcome)) => outcome,
    }
}

/// Reads the cache key from `credentials`. When none, or a malformed one, is stored, it
/// generates a key, stores it and reads it back to check that it was kept.
fn exchange_key(
    credentials: &dyn CredentialStore,
) -> Result<Result<DatabaseKey, NotSavingReason>, JiraError> {
    let Ok(stored) = credentials.load_cache_key() else {
        return Ok(Err(NotSavingReason::CredentialStoreUnavailable));
    };
    if let Some(key) = stored.and_then(|hex| DatabaseKey::from_hex(hex.expose())) {
        return Ok(Ok(key));
    }
    let key = DatabaseKey::generate()?;
    let hex = key.to_hex();
    if credentials
        .store_cache_key(&SecretToken::new(hex.as_str()))
        .is_err()
    {
        return Ok(Err(NotSavingReason::KeyNotStored));
    }
    Ok(match credentials.load_cache_key() {
        Ok(Some(read_back)) if read_back.expose() == hex.as_str() => Ok(key),
        _ => Err(NotSavingReason::KeyNotStored),
    })
}

/// Opens the cache at `path` with `key`, as [`open_cache`] describes, while `lock` is held.
fn open_with_key(
    path: &Path,
    key: &DatabaseKey,
    lock: &DataDirLock,
    credentials: &dyn CredentialStore,
    convert: fn(&Path, &DatabaseKey) -> Result<(), ConversionError>,
) -> Result<OpenedCache, JiraError> {
    if recover_interrupted_conversion(path)? {
        warn!("finished converting the cache to an encrypted one after an interruption");
    }
    match inspect_cache_file(path)? {
        CacheFileState::Missing => encrypted(path, key, lock),
        CacheFileState::Plaintext => match convert(path, key) {
            Ok(()) => {
                info!("converted the plaintext cache to an encrypted one");
                encrypted(path, key, lock)
            }
            // Nothing shows the plaintext is bad, and none of it was overwritten: it is kept,
            // with its sites and their tokens, for a later start to convert.
            Err(ConversionError::Environmental(e)) => {
                warn!(error = %e, "the plaintext cache could not be converted this time");
                not_saving(NotSavingReason::CacheNotConverted, lock)
            }
            // The verified copy was kept after the plaintext was touched: it is now the only
            // good copy. A failure to put it in place is returned, so the copy is kept for
            // the next start, rather than reset.
            Err(ConversionError::CopyIsOnlyGood(e)) => {
                if recover_interrupted_conversion(path)? {
                    warn!(
                        error = %e,
                        "finished converting the cache to an encrypted one after a failed step"
                    );
                    encrypted(path, key, lock)
                } else {
                    warn!(error = %e, "the plaintext cache could not be converted this time");
                    not_saving(NotSavingReason::CacheNotConverted, lock)
                }
            }
            Err(ConversionError::PlaintextBad(e)) => {
                warn!(error = %e, "the plaintext cache is damaged and cannot be converted");
                reset_unconvertible_cache(path, credentials)?;
                encrypted(path, key, lock)
            }
        },
        CacheFileState::Other => match SqliteStorage::open_locked(path, key, lock) {
            Err(JiraError::CacheUnreadable) => {
                remove_unreadable_cache(path)?;
                encrypted(path, key, lock)
            }
            opened => opened.map(|storage| OpenedCache {
                storage,
                persistence: Persistence::Encrypted,
            }),
        },
    }
}

/// Resets the damaged plaintext cache at `path`: reads its saved sites, removes any encrypted
/// copy beside it, overwrites and removes the plaintext, and only then purges the sites'
/// credentials, so none is left behind. The copy goes first, so a reset that stops part-way
/// never leaves an unverified copy beside a missing cache for the next start to put in place. A cache that cannot be removed returns the error with
/// every credential kept, so its sites are never left without their tokens.
fn reset_unconvertible_cache(
    path: &Path,
    credentials: &dyn CredentialStore,
) -> Result<(), JiraError> {
    let tenants = plaintext_saved_tenants(path);
    if tenants.is_err() {
        warn!("the saved sites' stored credentials could not all be found to remove");
    }
    remove_encrypted_copy(path)?;
    remove_cache_files(path)?;
    for tenant in tenants.unwrap_or_default() {
        if credentials.purge_tenant(&tenant).is_err() {
            warn!("a saved site's stored credentials could not be removed");
        }
    }
    warn!("reset the cache: it was replaced with a new, empty encrypted one");
    Ok(())
}

/// Removes any encrypted copy beside the cache at `path`, then the cache, which cannot be
/// read with the key, so a new cache can be created there. The copy goes first, as in
/// [`reset_unconvertible_cache`].
fn remove_unreadable_cache(path: &Path) -> Result<(), JiraError> {
    remove_encrypted_copy(path)?;
    remove_cache_files(path)?;
    warn!(
        "the cache could not be read with its key, so it was replaced with a new, empty encrypted one"
    );
    Ok(())
}

/// Removes the encrypted copy a conversion writes beside the cache at `path`, and any journal
/// SQLite left beside that, so that a later start cannot put a stale copy in place of the new
/// cache. They are encrypted, so they are not overwritten first.
fn remove_encrypted_copy(path: &Path) -> Result<(), JiraError> {
    for suffix in [
        ".encrypting",
        ".encrypting-journal",
        ".encrypting-wal",
        ".encrypting-shm",
    ] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match std::fs::remove_file(PathBuf::from(name)) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(JiraError::Storage(format!(
                    "remove an unfinished encrypted cache: {e}"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rusty_jira_credentials::{CredentialPurpose, InMemoryCredentialStore, SecretToken};
    use rusty_jira_domain::{
        AccountId, AccountSite, AuthMode, CacheConfig, Draft, DraftId, DraftKind, IssueId,
        IssueKey, SiteId, TenantKey,
    };
    use rusty_jira_storage::{
        CacheFileState, DataDirLock, convert_plaintext_cache, inspect_cache_file,
        open_plaintext_file_for_tests,
    };

    use std::sync::atomic::{AtomicBool, Ordering};

    const LIMIT: Duration = Duration::from_millis(200);

    fn site() -> AccountSite {
        AccountSite {
            account_id: AccountId::new("acc-1"),
            site_id: SiteId::new("example.atlassian.net"),
            display_name: "Example".into(),
            base_url: "https://example.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::PersonalApiToken {
                email: "dev@example.com".into(),
            },
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        }
    }

    fn tenant() -> TenantKey {
        site().tenant_key()
    }

    fn draft() -> Draft {
        Draft {
            id: DraftId::new("comment:10001"),
            issue_id: IssueId::new("10001"),
            issue_key: IssueKey::new("DEMO-1"),
            kind: DraftKind::Comment,
            payload_json: r#"{"text":"a kept draft"}"#.into(),
            updated_at: Utc::now(),
        }
    }

    /// Writes a plaintext cache at `path`, as 0.1.0 did, holding [`site`] and [`draft`].
    async fn plaintext_cache_with_site_and_draft(path: &Path) {
        let storage = open_plaintext_file_for_tests(path).expect("a plaintext cache");
        storage
            .upsert_account_site(site())
            .await
            .expect("save the site");
        storage
            .save_draft(tenant(), CacheConfig::default().policy, draft())
            .await
            .expect("save the draft");
        assert_eq!(
            storage
                .list_drafts_for_issue(tenant(), IssueId::new("10001"))
                .await
                .expect("drafts")
                .len(),
            1,
            "the plaintext cache holds the draft"
        );
    }

    async fn saved_sites(storage: &SqliteStorage) -> Vec<TenantKey> {
        storage
            .list_account_sites()
            .await
            .expect("sites")
            .iter()
            .map(AccountSite::tenant_key)
            .collect()
    }

    fn stored_key(store: &dyn CredentialStore) -> Option<String> {
        store
            .load_cache_key()
            .expect("load the cache key")
            .map(|key| key.expose().to_owned())
    }

    fn is_key_hex(hex: &str) -> bool {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    fn encrypting(dir: &Path) -> PathBuf {
        dir.join("cache.db.encrypting")
    }

    /// Every call fails as an unreachable credential store does.
    struct FailingStore;

    fn unreachable_store() -> JiraError {
        JiraError::Credential("the credential store is unreachable".into())
    }

    impl CredentialStore for FailingStore {
        fn store(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
            _: &SecretToken,
        ) -> Result<(), JiraError> {
            Err(unreachable_store())
        }
        fn load(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            Err(unreachable_store())
        }
        fn delete(&self, _: &TenantKey, _: CredentialPurpose) -> Result<(), JiraError> {
            Err(unreachable_store())
        }
        fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError> {
            Err(unreachable_store())
        }
        fn store_cache_key(&self, _: &SecretToken) -> Result<(), JiraError> {
            Err(unreachable_store())
        }
    }

    /// Reading the cache key takes far longer than [`LIMIT`], as a keyring waiting to be
    /// unlocked does, then finds none; storing one fails.
    struct SlowStore;

    impl CredentialStore for SlowStore {
        fn store(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
            _: &SecretToken,
        ) -> Result<(), JiraError> {
            Err(unreachable_store())
        }
        fn load(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            Err(unreachable_store())
        }
        fn delete(&self, _: &TenantKey, _: CredentialPurpose) -> Result<(), JiraError> {
            Err(unreachable_store())
        }
        fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError> {
            std::thread::sleep(Duration::from_secs(1));
            Ok(None)
        }
        fn store_cache_key(&self, _: &SecretToken) -> Result<(), JiraError> {
            Err(unreachable_store())
        }
    }

    /// Holds no cache key, and cannot store one.
    struct NoStoreStore;

    impl CredentialStore for NoStoreStore {
        fn store(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
            _: &SecretToken,
        ) -> Result<(), JiraError> {
            Err(unreachable_store())
        }
        fn load(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            Ok(None)
        }
        fn delete(&self, _: &TenantKey, _: CredentialPurpose) -> Result<(), JiraError> {
            Ok(())
        }
        fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError> {
            Ok(None)
        }
        fn store_cache_key(&self, _: &SecretToken) -> Result<(), JiraError> {
            Err(JiraError::Credential("the key could not be saved".into()))
        }
    }

    /// Records that it was asked anything, then panics. A panic alone would not show, since
    /// the key exchange runs on the blocking pool and a panic there is taken for an
    /// unavailable store.
    #[derive(Default)]
    struct PanickingStore {
        asked: AtomicBool,
    }

    impl PanickingStore {
        fn ask(&self, what: &str) -> ! {
            self.asked.store(true, Ordering::SeqCst);
            panic!("the credential store was asked {what}")
        }
    }

    impl CredentialStore for PanickingStore {
        fn store(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
            _: &SecretToken,
        ) -> Result<(), JiraError> {
            self.ask("to store a token")
        }
        fn load(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            self.ask("for a token")
        }
        fn delete(&self, _: &TenantKey, _: CredentialPurpose) -> Result<(), JiraError> {
            self.ask("to delete a token")
        }
        fn load_cache_key(&self) -> Result<Option<SecretToken>, JiraError> {
            self.ask("for the cache key")
        }
        fn store_cache_key(&self, _: &SecretToken) -> Result<(), JiraError> {
            self.ask("to store the cache key")
        }
    }

    /// A conversion that finds the plaintext damaged, after failing to remove the partial
    /// encrypted copy it left beside it.
    fn conversion_finding_the_plaintext_bad(
        path: &Path,
        _: &DatabaseKey,
    ) -> Result<(), ConversionError> {
        std::fs::write(encrypting_beside(path), b"half an encrypted copy").expect("a partial copy");
        Err(ConversionError::PlaintextBad(JiraError::Storage(
            "simulated damaged plaintext".into(),
        )))
    }

    /// A conversion that fails before touching anything, as a full disk does while the copy
    /// is written.
    fn conversion_failing_early(_: &Path, _: &DatabaseKey) -> Result<(), ConversionError> {
        Err(ConversionError::Environmental(JiraError::Storage(
            "simulated full disk".into(),
        )))
    }

    /// A conversion that fails after its copy was verified but before any byte of the
    /// plaintext was overwritten, as a failure to sync the copy or to open the plaintext for
    /// writing does: both files are left (C1).
    fn conversion_failing_before_shredding(
        path: &Path,
        _: &DatabaseKey,
    ) -> Result<(), ConversionError> {
        std::fs::write(encrypting_beside(path), b"a verified copy").expect("a verified copy");
        Err(ConversionError::Environmental(JiraError::Storage(
            "simulated failure to open the plaintext for writing".into(),
        )))
    }

    /// A conversion that reports a failure after overwriting had begun, though the plaintext
    /// is intact and there is no copy to put in place.
    fn conversion_failing_with_no_copy(_: &Path, _: &DatabaseKey) -> Result<(), ConversionError> {
        Err(ConversionError::CopyIsOnlyGood(JiraError::Storage(
            "simulated failure with no copy left".into(),
        )))
    }

    fn encrypting_beside(path: &Path) -> PathBuf {
        let mut copy = path.as_os_str().to_owned();
        copy.push(".encrypting");
        PathBuf::from(copy)
    }

    /// A conversion that fails after its copy was verified and the plaintext removed, so the
    /// verified copy is the only one left.
    fn conversion_failing_after_shredding(
        path: &Path,
        key: &DatabaseKey,
    ) -> Result<(), ConversionError> {
        convert_plaintext_cache(path, key).expect("convert");
        let mut copy = path.as_os_str().to_owned();
        copy.push(".encrypting");
        std::fs::rename(path, PathBuf::from(copy)).expect("move the copy back");
        Err(ConversionError::CopyIsOnlyGood(JiraError::Storage(
            "simulated failure to rename".into(),
        )))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_first_start_creates_a_key_and_an_encrypted_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let store = Arc::new(InMemoryCredentialStore::new());

        let opened = open_cache(&path, store.clone(), LIMIT).await.expect("open");
        assert_eq!(opened.persistence, Persistence::Encrypted);
        drop(opened);

        let key = stored_key(store.as_ref()).expect("a key is stored");
        assert!(
            is_key_hex(&key),
            "the stored key is 64 lower-case hex digits"
        );
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Other
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_start_reuses_the_stored_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let store = Arc::new(InMemoryCredentialStore::new());

        let first = open_cache(&path, store.clone(), LIMIT).await.expect("open");
        first
            .storage
            .upsert_account_site(site())
            .await
            .expect("save the site");
        drop(first);
        let key = stored_key(store.as_ref());

        let second = open_cache(&path, store.clone(), LIMIT)
            .await
            .expect("open again");
        assert_eq!(second.persistence, Persistence::Encrypted);
        assert_eq!(saved_sites(&second.storage).await, vec![tenant()]);
        assert_eq!(stored_key(store.as_ref()), key, "the key is not replaced");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unavailable_credential_store_writes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");

        let opened = open_cache(&path, Arc::new(FailingStore), LIMIT)
            .await
            .expect("open");

        assert_eq!(
            opened.persistence,
            Persistence::NotSaving(NotSavingReason::CredentialStoreUnavailable)
        );
        assert!(!path.exists(), "no cache file is written");
        // The cache still works, in memory.
        opened
            .storage
            .upsert_account_site(site())
            .await
            .expect("save the site in memory");
        assert!(!path.exists(), "no cache file is written");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_credential_store_times_out_and_leaves_a_plaintext_cache_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        let before = std::fs::read(&path).expect("plaintext bytes");

        let opened = open_cache(&path, Arc::new(SlowStore), LIMIT)
            .await
            .expect("open");

        assert_eq!(
            opened.persistence,
            Persistence::NotSaving(NotSavingReason::CredentialStoreTimedOut)
        );
        assert!(saved_sites(&opened.storage).await.is_empty());
        drop(opened);
        assert_eq!(
            std::fs::read(&path).expect("plaintext bytes"),
            before,
            "the plaintext cache is left as it was"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_plaintext_cache_is_converted_on_the_first_encrypted_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;

        let opened = open_cache(&path, Arc::new(InMemoryCredentialStore::new()), LIMIT)
            .await
            .expect("open");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        assert_eq!(saved_sites(&opened.storage).await, vec![tenant()]);
        let drafts = opened
            .storage
            .list_drafts_for_issue(tenant(), IssueId::new("10001"))
            .await
            .expect("drafts");
        assert_eq!(
            drafts.iter().map(|d| &d.payload_json).collect::<Vec<_>>(),
            vec![&draft().payload_json],
            "the draft is kept"
        );
        drop(opened);
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Other,
            "no plaintext is left"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_damaged_plaintext_cache_is_reset_and_its_sites_credentials_purged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        let store = Arc::new(InMemoryCredentialStore::new());
        store
            .store(
                &tenant(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("a-jira-token"),
            )
            .expect("store the token");

        let opened = open_cache_with(
            &path,
            store.clone(),
            LIMIT,
            conversion_finding_the_plaintext_bad,
        )
        .await
        .expect("open");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        assert!(
            saved_sites(&opened.storage).await.is_empty(),
            "the new cache is empty"
        );
        drop(opened);
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Other,
            "no plaintext is left"
        );
        assert!(!encrypting(dir.path()).exists(), "no partial copy is left");
        assert!(
            store
                .load(&tenant(), CredentialPurpose::JiraApiToken)
                .expect("load the token")
                .is_none(),
            "the old cache's site's token is purged"
        );
        assert!(
            stored_key(store.as_ref()).is_some_and(|key| is_key_hex(&key)),
            "the cache key is kept"
        );
    }

    fn store_with_a_token() -> Arc<InMemoryCredentialStore> {
        let store = Arc::new(InMemoryCredentialStore::new());
        store
            .store(
                &tenant(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("a-jira-token"),
            )
            .expect("store the token");
        store
    }

    fn holds_the_token(store: &dyn CredentialStore) -> bool {
        store
            .load(&tenant(), CredentialPurpose::JiraApiToken)
            .expect("load the token")
            .is_some()
    }

    /// Opens the cache with `convert` and checks that the session does not save to disk
    /// because the cache was not converted, and that nothing was removed: the plaintext is as
    /// it was, and the site's token and the cache key are kept (ruling R22).
    async fn assert_not_converted_and_nothing_removed(
        convert: fn(&Path, &DatabaseKey) -> Result<(), ConversionError>,
    ) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        let before = std::fs::read(&path).expect("plaintext bytes");
        let store = store_with_a_token();

        let opened = open_cache_with(&path, store.clone(), LIMIT, convert)
            .await
            .expect("open");

        assert_eq!(
            opened.persistence,
            Persistence::NotSaving(NotSavingReason::CacheNotConverted)
        );
        assert!(
            saved_sites(&opened.storage).await.is_empty(),
            "the session runs in memory"
        );
        drop(opened);
        assert_eq!(
            std::fs::read(&path).expect("plaintext bytes"),
            before,
            "the plaintext cache is left as it was"
        );
        assert!(holds_the_token(store.as_ref()), "the site's token is kept");
        assert!(
            stored_key(store.as_ref()).is_some(),
            "the cache key is kept"
        );
        dir
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_conversion_failing_for_another_reason_keeps_the_plaintext_and_does_not_save() {
        assert_not_converted_and_nothing_removed(conversion_failing_early).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_conversion_failing_before_shredding_keeps_both_files_and_the_tokens() {
        let dir =
            assert_not_converted_and_nothing_removed(conversion_failing_before_shredding).await;
        assert_eq!(
            std::fs::read(encrypting(dir.path())).expect("the verified copy is kept"),
            b"a verified copy"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_conversion_whose_copy_cannot_be_put_in_place_does_not_reset() {
        assert_not_converted_and_nothing_removed(conversion_failing_with_no_copy).await;
    }

    /// Makes the file at `path` read-only and returns a guard that restores its permissions
    /// when dropped, or `None` when it can still be opened for writing, as it can by root.
    fn read_only(path: &Path) -> Option<RestorePermissions> {
        let permissions = std::fs::metadata(path).expect("metadata").permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(path, read_only).expect("make the file read-only");
        let guard = RestorePermissions {
            path: path.to_path_buf(),
            permissions,
        };
        if std::fs::OpenOptions::new().write(true).open(path).is_ok() {
            eprintln!("skipped: {} is still writable", path.display());
            return None;
        }
        Some(guard)
    }

    struct RestorePermissions {
        path: PathBuf,
        permissions: std::fs::Permissions,
    }

    impl Drop for RestorePermissions {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.path, self.permissions.clone());
        }
    }

    /// Switches the cache at `path` out of WAL mode, so that SQLite can still read it once it
    /// is read-only.
    fn without_wal(path: &Path) {
        rusqlite::Connection::open(path)
            .expect("a connection")
            .pragma_update(None, "journal_mode", "DELETE")
            .expect("leave WAL mode");
    }

    /// End to end with the real converter: a plaintext cache that cannot be overwritten, as
    /// after a permission error, is kept with its sites and tokens and the session does not
    /// save; the next start, with the error gone, converts it (C1, ruling R22).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cache_that_cannot_be_converted_now_is_converted_at_a_later_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        without_wal(&path);
        let before = std::fs::read(&path).expect("plaintext bytes");
        let store = store_with_a_token();
        let Some(writable_again) = read_only(&path) else {
            return;
        };

        let opened = open_cache(&path, store.clone(), LIMIT).await.expect("open");

        assert_eq!(
            opened.persistence,
            Persistence::NotSaving(NotSavingReason::CacheNotConverted)
        );
        drop(opened);
        assert_eq!(std::fs::read(&path).expect("plaintext bytes"), before);
        assert!(holds_the_token(store.as_ref()), "the site's token is kept");

        drop(writable_again);
        let opened = open_cache(&path, store.clone(), LIMIT)
            .await
            .expect("open again");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        assert_eq!(saved_sites(&opened.storage).await, vec![tenant()]);
        let drafts = opened
            .storage
            .list_drafts_for_issue(tenant(), IssueId::new("10001"))
            .await
            .expect("drafts");
        assert_eq!(drafts.len(), 1, "the draft is kept");
        drop(opened);
        assert!(holds_the_token(store.as_ref()), "the site's token is kept");
        assert!(!encrypting(dir.path()).exists());
        assert_eq!(
            inspect_cache_file(&path).expect("inspect"),
            CacheFileState::Other
        );
    }

    /// A reset reads the saved sites, removes the cache files and only then purges the sites'
    /// tokens, so that a cache that cannot be removed never leaves its sites without tokens.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reset_that_cannot_remove_the_cache_keeps_the_tokens() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        without_wal(&path);
        let store = store_with_a_token();
        let Some(_writable_again) = read_only(&path) else {
            return;
        };

        assert!(reset_unconvertible_cache(&path, store.as_ref()).is_err());

        assert!(path.exists(), "the cache could not be removed");
        assert!(holds_the_token(store.as_ref()), "the site's token is kept");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_conversion_that_fails_after_its_copy_is_verified_keeps_the_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        let store = Arc::new(InMemoryCredentialStore::new());
        store
            .store(
                &tenant(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("a-jira-token"),
            )
            .expect("store the token");

        let opened = open_cache_with(
            &path,
            store.clone(),
            LIMIT,
            conversion_failing_after_shredding,
        )
        .await
        .expect("open");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        assert_eq!(saved_sites(&opened.storage).await, vec![tenant()]);
        drop(opened);
        assert!(
            !encrypting(dir.path()).exists(),
            "the copy was put in place"
        );
        assert!(
            store
                .load(&tenant(), CredentialPurpose::JiraApiToken)
                .expect("load the token")
                .is_some(),
            "the site's token is kept"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_conversion_interrupted_after_its_copy_is_verified_is_finished_at_the_next_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        let store = Arc::new(InMemoryCredentialStore::new());
        let key = DatabaseKey::generate().expect("a key");
        store
            .store_cache_key(&SecretToken::new(key.to_hex().as_str()))
            .expect("store the key");
        {
            let _lock = DataDirLock::acquire(dir.path()).expect("lock");
            // As a crash after the plaintext was removed would leave it.
            let _ = conversion_failing_after_shredding(&path, &key);
        }

        let opened = open_cache(&path, store, LIMIT).await.expect("open");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        assert_eq!(saved_sites(&opened.storage).await, vec![tenant()]);
        drop(opened);
        assert!(
            !encrypting(dir.path()).exists(),
            "the copy was put in place"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cache_written_with_another_key_is_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let key_a = DatabaseKey::generate().expect("key A");
        {
            let storage = SqliteStorage::open_file(&path, &key_a).expect("an encrypted cache");
            storage
                .upsert_account_site(site())
                .await
                .expect("save the site");
        }
        let key_b = DatabaseKey::generate().expect("key B");
        let store = Arc::new(InMemoryCredentialStore::new());
        store
            .store_cache_key(&SecretToken::new(key_b.to_hex().as_str()))
            .expect("store key B");

        let opened = open_cache(&path, store.clone(), LIMIT).await.expect("open");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        assert!(
            saved_sites(&opened.storage).await.is_empty(),
            "the new cache is empty"
        );
        drop(opened);
        let reopened = SqliteStorage::open_file(&path, &key_b).expect("opens with key B");
        assert!(saved_sites(&reopened).await.is_empty());
        assert_eq!(
            stored_key(store.as_ref()).as_deref(),
            Some(key_b.to_hex().as_str()),
            "the stored key is kept, and no new one is written"
        );
    }

    /// With no key stored, a new one is made, so an encrypted cache already there, written
    /// with a key since lost, cannot be read: it is replaced with a new cache encrypted with
    /// the new key.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_encrypted_cache_with_no_stored_key_is_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        {
            let storage = SqliteStorage::open_file(&path, &DatabaseKey::generate().expect("a key"))
                .expect("an encrypted cache");
            storage
                .upsert_account_site(site())
                .await
                .expect("save the site");
        }
        let store = Arc::new(InMemoryCredentialStore::new());

        let opened = open_cache(&path, store.clone(), LIMIT).await.expect("open");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        assert!(
            saved_sites(&opened.storage).await.is_empty(),
            "the new cache is empty"
        );
        drop(opened);
        let key = stored_key(store.as_ref()).expect("a new key is stored");
        let key = DatabaseKey::from_hex(&key).expect("a valid key");
        let reopened = SqliteStorage::open_file(&path, &key).expect("opens with the new key");
        assert!(saved_sites(&reopened).await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_malformed_stored_key_is_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let store = Arc::new(InMemoryCredentialStore::new());
        store
            .store_cache_key(&SecretToken::new("not-a-key"))
            .expect("store a malformed key");

        let opened = open_cache(&path, store.clone(), LIMIT).await.expect("open");

        assert_eq!(opened.persistence, Persistence::Encrypted);
        let key = stored_key(store.as_ref()).expect("a key is stored");
        assert!(is_key_hex(&key), "a valid key replaced the malformed one");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_stored_key_and_storing_fails_leaves_an_encrypted_cache_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        drop(
            SqliteStorage::open_file(&path, &DatabaseKey::generate().expect("a key"))
                .expect("an encrypted cache"),
        );
        let before = std::fs::read(&path).expect("encrypted bytes");

        let opened = open_cache(&path, Arc::new(NoStoreStore), LIMIT)
            .await
            .expect("open");

        assert_eq!(
            opened.persistence,
            Persistence::NotSaving(NotSavingReason::KeyNotStored)
        );
        drop(opened);
        assert_eq!(
            std::fs::read(&path).expect("encrypted bytes"),
            before,
            "the encrypted cache is left as it was"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_copy_stops_before_asking_for_the_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        let _first_copy = DataDirLock::acquire(dir.path()).expect("lock");

        let store = Arc::new(PanickingStore::default());

        let opened = open_cache(&path, store.clone(), LIMIT).await;

        assert!(matches!(opened, Err(JiraError::AlreadyRunning { .. })));
        assert!(
            !store.asked.load(Ordering::SeqCst),
            "the credential store was asked before the lock was taken"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unavailable_credential_store_leaves_a_plaintext_cache_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        plaintext_cache_with_site_and_draft(&path).await;
        let before = std::fs::read(&path).expect("plaintext bytes");

        let opened = open_cache(&path, Arc::new(FailingStore), LIMIT)
            .await
            .expect("open");

        assert_eq!(
            opened.persistence,
            Persistence::NotSaving(NotSavingReason::CredentialStoreUnavailable)
        );
        assert!(saved_sites(&opened.storage).await.is_empty());
        drop(opened);
        assert_eq!(
            std::fs::read(&path).expect("plaintext bytes"),
            before,
            "the plaintext cache is left as it was"
        );
        for companion in ["cache.db-wal", "cache.db-shm", "cache.db.encrypting"] {
            assert!(!dir.path().join(companion).exists(), "{companion} appeared");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_open_failing_for_another_reason_removes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        std::fs::create_dir(&path).expect("a directory where the cache should be");
        std::fs::write(path.join("kept"), b"kept").expect("a file inside it");

        let opened = open_cache(&path, Arc::new(InMemoryCredentialStore::new()), LIMIT).await;

        assert!(matches!(opened, Err(JiraError::Storage(_))));
        assert!(path.join("kept").exists(), "nothing is removed");
    }

    #[test]
    fn a_failed_conversion_reset_removes_a_leftover_encrypted_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        std::fs::write(&path, b"SQLite format 3\0 but damaged").expect("a damaged plaintext");
        std::fs::write(encrypting(dir.path()), b"a stale copy").expect("a stale copy");

        reset_unconvertible_cache(&path, &InMemoryCredentialStore::new()).expect("reset");

        assert!(!path.exists());
        assert!(!encrypting(dir.path()).exists(), "no stale copy is left");
    }

    #[test]
    fn replacing_an_unreadable_cache_removes_a_leftover_encrypted_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        std::fs::write(&path, b"not a database with this key").expect("an unreadable cache");
        std::fs::write(encrypting(dir.path()), b"a stale copy").expect("a stale copy");

        remove_unreadable_cache(&path).expect("remove");

        assert!(!path.exists());
        assert!(!encrypting(dir.path()).exists(), "no stale copy is left");
    }

    /// A reset removes the encrypted copy before the cache, so a reset that stops part-way
    /// can never leave a copy that was never verified beside a missing cache, which the next
    /// start would put in place.
    #[test]
    fn a_reset_that_stops_part_way_has_already_removed_the_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        std::fs::write(&path, b"SQLite format 3\0 but damaged").expect("a damaged plaintext");
        std::fs::write(encrypting(dir.path()), b"an unverified copy").expect("a copy");
        // A `-wal` that cannot be overwritten stops the reset part-way.
        std::fs::create_dir(dir.path().join("cache.db-wal")).expect("an unremovable -wal");

        assert!(reset_unconvertible_cache(&path, &InMemoryCredentialStore::new()).is_err());

        assert!(!encrypting(dir.path()).exists(), "the copy went first");
    }

    #[test]
    fn replacing_an_unreadable_cache_that_stops_part_way_has_already_removed_the_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.db");
        std::fs::write(&path, b"not a database with this key").expect("an unreadable cache");
        std::fs::write(encrypting(dir.path()), b"a stale copy").expect("a stale copy");
        std::fs::create_dir(dir.path().join("cache.db-wal")).expect("an unremovable -wal");

        assert!(remove_unreadable_cache(&path).is_err());

        assert!(!encrypting(dir.path()).exists(), "the copy went first");
    }

    #[test]
    fn every_reason_describes_itself() {
        for reason in [
            NotSavingReason::CredentialStoreUnavailable,
            NotSavingReason::CredentialStoreTimedOut,
            NotSavingReason::KeyNotStored,
        ] {
            let text = reason.describe();
            assert!(text.ends_with('.'), "{text}");
            assert!(text.contains("credential store"), "{text}");
        }
        assert_eq!(
            NotSavingReason::CacheNotConverted.describe(),
            "The cache from an earlier version could not be converted to an encrypted one."
        );
        assert_eq!(Persistence::default(), Persistence::Encrypted);
        assert_eq!(CACHE_KEY_TIME_LIMIT, RESTORE_TIME_LIMIT);
    }
}
