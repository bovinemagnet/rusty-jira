//! Credential-store calls made from async code (ADR-011).
//!
//! [`CredentialStore`] is synchronous, and the OS keyring behind it can block for seconds,
//! for example over D-Bus while the keyring waits to be unlocked. [`KeyringCalls`] runs each
//! call on Tokio's blocking pool, so it never holds an async worker, and runs at most one
//! at a time.

use rusty_jira_credentials::{CredentialPurpose, CredentialStore, SecretToken};
use rusty_jira_domain::{JiraError, TenantKey};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// The application's one way to call the credential store from async code.
///
/// A call that has started is not cancelled: if its caller goes away, the call still
/// finishes and its result is dropped. A dropped [`SecretToken`] zeroes itself.
#[derive(Clone)]
pub(crate) struct KeyringCalls {
    store: Arc<dyn CredentialStore>,
    one_at_a_time: Arc<Semaphore>,
}

impl KeyringCalls {
    pub(crate) fn new(store: Arc<dyn CredentialStore>) -> Self {
        Self {
            store,
            one_at_a_time: Arc::new(Semaphore::new(1)),
        }
    }

    /// [`CredentialStore::load`], off the async workers.
    pub(crate) async fn load(
        &self,
        tenant: TenantKey,
        purpose: CredentialPurpose,
    ) -> Result<Option<SecretToken>, JiraError> {
        self.run(move |store| store.load(&tenant, purpose)).await
    }

    /// [`CredentialStore::store`], off the async workers.
    pub(crate) async fn store(
        &self,
        tenant: TenantKey,
        purpose: CredentialPurpose,
        secret: SecretToken,
    ) -> Result<(), JiraError> {
        self.run(move |store| store.store(&tenant, purpose, &secret))
            .await
    }

    /// [`CredentialStore::purge_tenant`], off the async workers, as one call.
    pub(crate) async fn purge_tenant(&self, tenant: TenantKey) -> Result<(), JiraError> {
        self.run(move |store| store.purge_tenant(&tenant)).await
    }

    /// Runs `call` on the blocking pool once no other keyring call is running, so two unlock
    /// prompts never compete. The turn is taken before a thread is, and moves into the
    /// blocking job, so a caller that goes away does not end the turn while its call runs.
    async fn run<T, F>(&self, call: F) -> Result<T, JiraError>
    where
        T: Send + 'static,
        F: FnOnce(&dyn CredentialStore) -> Result<T, JiraError> + Send + 'static,
    {
        let turn = Arc::clone(&self.one_at_a_time)
            .acquire_owned()
            .await
            .map_err(|_| {
                JiraError::Credential("the OS credential store is no longer available".into())
            })?;
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            call(store.as_ref())
        })
        .await
        // Fail closed. The join error is not shown: a panic message could carry anything.
        .unwrap_or_else(|_| {
            Err(JiraError::Credential(
                "the OS credential store call stopped before it finished".into(),
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_jira_credentials::InMemoryCredentialStore;
    use rusty_jira_domain::{AccountId, SiteId};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    fn tenant() -> TenantKey {
        TenantKey::new(
            AccountId::new("acc-1"),
            SiteId::new("example.atlassian.net"),
        )
    }

    /// In-memory store whose calls each take a while, recording how many ran at once.
    #[derive(Default)]
    struct CountingStore {
        inner: InMemoryCredentialStore,
        running: AtomicUsize,
        most_at_once: AtomicUsize,
    }

    impl CountingStore {
        fn call<T>(&self, call: impl FnOnce() -> T) -> T {
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_at_once.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(50));
            let out = call();
            self.running.fetch_sub(1, Ordering::SeqCst);
            out
        }
    }

    impl CredentialStore for CountingStore {
        fn store(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
            secret: &SecretToken,
        ) -> Result<(), JiraError> {
            self.call(|| self.inner.store(tenant, purpose, secret))
        }
        fn load(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            self.call(|| self.inner.load(tenant, purpose))
        }
        fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
            self.call(|| self.inner.delete(tenant, purpose))
        }
    }

    #[tokio::test]
    async fn keyring_calls_run_one_at_a_time_across_clones() {
        let store = Arc::new(CountingStore::default());
        let calls = KeyringCalls::new(store.clone());
        let other = calls.clone();

        let (a, b, c, d) = tokio::join!(
            calls.load(tenant(), CredentialPurpose::JiraApiToken),
            other.store(
                tenant(),
                CredentialPurpose::JiraApiToken,
                SecretToken::new("token")
            ),
            calls.purge_tenant(tenant()),
            other.load(tenant(), CredentialPurpose::JiraOAuthAccess),
        );
        a.expect("load");
        b.expect("store");
        c.expect("purge");
        d.expect("load");

        assert_eq!(store.most_at_once.load(Ordering::SeqCst), 1);
    }

    /// In-memory store whose calls wait until the test opens the gate.
    #[derive(Default)]
    struct GatedStore {
        inner: InMemoryCredentialStore,
        open: Mutex<bool>,
        opened: Condvar,
        entered: tokio::sync::Notify,
        entries: AtomicUsize,
        gave_up: AtomicBool,
    }

    impl GatedStore {
        fn pass(&self) {
            self.entries.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            let open = self.open.lock().expect("gate lock");
            let (_open, waited) = self
                .opened
                .wait_timeout_while(open, Duration::from_secs(5), |open| !*open)
                .expect("gate lock");
            if waited.timed_out() {
                self.gave_up.store(true, Ordering::SeqCst);
            }
        }

        fn release(&self) {
            *self.open.lock().expect("gate lock") = true;
            self.opened.notify_all();
        }
    }

    impl CredentialStore for GatedStore {
        fn store(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
            secret: &SecretToken,
        ) -> Result<(), JiraError> {
            self.pass();
            self.inner.store(tenant, purpose, secret)
        }
        fn load(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            self.pass();
            self.inner.load(tenant, purpose)
        }
        fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
            self.pass();
            self.inner.delete(tenant, purpose)
        }
    }

    #[tokio::test]
    async fn a_started_call_finishes_and_holds_its_turn_after_its_caller_goes_away() {
        let store = Arc::new(GatedStore::default());
        let calls = KeyringCalls::new(store.clone());

        let storing = tokio::spawn({
            let calls = calls.clone();
            async move {
                calls
                    .store(
                        tenant(),
                        CredentialPurpose::JiraApiToken,
                        SecretToken::new("kept"),
                    )
                    .await
            }
        });
        store.entered.notified().await;
        storing.abort();
        assert!(storing.await.is_err_and(|e| e.is_cancelled()));

        let loading = tokio::spawn({
            let calls = calls.clone();
            async move { calls.load(tenant(), CredentialPurpose::JiraApiToken).await }
        });
        let next_started =
            tokio::time::timeout(Duration::from_millis(200), store.entered.notified()).await;
        assert!(
            next_started.is_err(),
            "the next call started while the abandoned one was still running"
        );
        assert_eq!(store.entries.load(Ordering::SeqCst), 1);

        store.release();
        let loaded = loading
            .await
            .expect("load task")
            .expect("load")
            .expect("the abandoned store finished before the load ran");
        assert_eq!(loaded.expose(), "kept");
        assert!(!store.gave_up.load(Ordering::SeqCst));
    }

    /// In-memory store whose first `load` panics, as a crashing keyring backend might.
    #[derive(Default)]
    struct PanicsOnceStore {
        inner: InMemoryCredentialStore,
        panicked: AtomicBool,
    }

    impl CredentialStore for PanicsOnceStore {
        fn store(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
            secret: &SecretToken,
        ) -> Result<(), JiraError> {
            self.inner.store(tenant, purpose, secret)
        }
        fn load(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            if !self.panicked.swap(true, Ordering::SeqCst) {
                panic!("keyring backend crashed");
            }
            self.inner.load(tenant, purpose)
        }
        fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
            self.inner.delete(tenant, purpose)
        }
    }

    #[tokio::test]
    async fn a_call_that_panics_fails_closed_and_frees_the_turn() {
        let calls = KeyringCalls::new(Arc::new(PanicsOnceStore::default()));

        let crashed = calls.load(tenant(), CredentialPurpose::JiraApiToken).await;
        assert!(
            matches!(crashed, Err(JiraError::Credential(_))),
            "{crashed:?}"
        );

        let next = tokio::time::timeout(
            Duration::from_secs(5),
            calls.load(tenant(), CredentialPurpose::JiraApiToken),
        )
        .await
        .expect("the next call gets its turn");
        assert!(next.expect("load").is_none());
    }
}
