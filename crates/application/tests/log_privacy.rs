//! Logs must not carry personal information: no display names, site hosts or request URLs.
//!
//! Each test records what the service logs through a thread-local subscriber, so tests
//! running in parallel do not see each other's output.

use chrono::Utc;
use rusty_jira_application::{StartupOutcome, WorkspaceService};
use rusty_jira_credentials::{
    CredentialPurpose, CredentialStore, InMemoryCredentialStore, SecretToken,
};
use rusty_jira_domain::*;
use rusty_jira_storage::SqliteStorage;
use serde_json::json;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::EnvFilter;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DISPLAY_NAME: &str = "Log Privacy Tester";

/// Everything written by the subscriber installed with [`capture_logs`].
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn text(&self) -> String {
        let buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&buffer).into_owned()
    }
}

impl io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Records the events `filter` (an `EnvFilter` directive such as `info`) lets through, on
/// this thread until the guard is dropped.
fn capture_logs(filter: &str) -> (CapturedLogs, DefaultGuard) {
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_env_filter(EnvFilter::new(filter))
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (logs, guard)
}

async fn mount_live_site(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/rest/api/3/myself"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "accountId": "557058:log-privacy",
            "displayName": DISPLAY_NAME
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rest/api/3/project/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{ "id": "10001", "key": "ARCH", "name": "Architecture" }],
            "isLast": true
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn connecting_logs_no_display_name_or_site_host_at_info() {
    let server = MockServer::start().await;
    mount_live_site(&server).await;
    let svc = WorkspaceService::bootstrap(
        SqliteStorage::open_in_memory().expect("db"),
        Arc::new(InMemoryCredentialStore::new()),
    )
    .await
    .expect("bootstrap");

    // `info` is the desktop app's default filter.
    let (logs, _guard) = capture_logs("info");
    svc.connect_personal_token(
        &server.uri(),
        "dev@example.com",
        SecretToken::new("synthetic-token"),
        None,
    )
    .await
    .expect("connect");

    let text = logs.text();
    assert!(text.contains("connected to Jira Cloud"), "{text}");
    assert!(!text.contains(DISPLAY_NAME), "display name logged: {text}");
    assert!(!text.contains("127.0.0.1"), "site host logged: {text}");
}

#[tokio::test]
async fn a_transport_error_is_logged_without_the_site_url() {
    // Nothing listens on the port, so restoring the site fails before reaching Jira.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port")
        .port();
    let storage = SqliteStorage::open_in_memory().expect("db");
    let site = AccountSite {
        account_id: AccountId::new("557058:log-privacy"),
        site_id: SiteId::new("127.0.0.1"),
        display_name: "127.0.0.1".into(),
        base_url: format!("http://127.0.0.1:{port}"),
        cloud_id: None,
        auth_mode: AuthMode::PersonalApiToken {
            email: "dev@example.com".into(),
        },
        cache_config: CacheConfig::default(),
        created_at: Utc::now(),
    };
    storage
        .upsert_account_site(site.clone())
        .await
        .expect("seed site");
    let creds = Arc::new(InMemoryCredentialStore::new());
    creds
        .store(
            &site.tenant_key(),
            CredentialPurpose::JiraApiToken,
            &SecretToken::new("synthetic-token"),
        )
        .expect("seed credential");

    // Every level of Rusty Jira's own logs; the HTTP stack's debug and trace output is
    // off unless chosen with RUST_LOG.
    let (logs, _guard) = capture_logs("rusty_jira=trace");
    let svc = WorkspaceService::bootstrap(storage, creds)
        .await
        .expect("bootstrap");
    // With offline reads allowed, the site opens offline from its cache.
    let outcome = svc.restore_saved_site().await;
    assert!(
        matches!(outcome, StartupOutcome::Offline { .. }),
        "{outcome:?}"
    );

    let text = logs.text();
    assert!(
        text.contains("could not verify restored Jira site"),
        "{text}"
    );
    assert!(!text.contains("127.0.0.1"), "site host logged: {text}");
    assert!(
        !text.contains(&format!(":{port}")),
        "site port logged: {text}"
    );
    assert!(!text.contains("rest/api"), "request URL logged: {text}");
}
