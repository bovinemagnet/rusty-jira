//! Application composition & use-case service layer (PRD Section 6, 9, 10, ADR-008).

use crate::cache_open::Persistence;
use crate::connection_check::{ConnectionCheck, PermissionReport, RequiredPermission};
use crate::demo::DemoJiraGateway;
use crate::keyring_calls::KeyringCalls;
use chrono::Utc;
use rusty_jira_adf::AdfDocument;
use rusty_jira_credentials::{CredentialPurpose, CredentialStore, SecretToken};
use rusty_jira_domain::*;
use rusty_jira_jira_cloud::{ATLASSIAN_API_GATEWAY, JiraAuth, JiraCloudClient, JiraCloudConfig};
use rusty_jira_mcp_client::{McpConfig, RovoMcpAdapter};
use rusty_jira_search::{JqlBuilder, SearchService};
use rusty_jira_storage::SqliteStorage;
use rusty_jira_sync::{SyncCoordinator, SyncOptions, SyncReport};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

mod boards;
mod favourites;
mod issue_updates;
mod links;
mod new_issues;
mod notification_checks;
mod open_tabs;
mod query_lists;
mod relatives;
mod seen_lists;
pub use favourites::{FavouriteIssues, FavouriteUnavailable};
pub use links::LinkResult;
use notification_checks::NotificationMemory;
pub use notification_checks::{CheckReport, NewActivity, NotificationCheck};
pub use open_tabs::SavedTabs;
pub use query_lists::{QueryListPage, QueryOrder};
pub use relatives::{
    CrossProjectRelatives, KEYS_PER_SEARCH, MAX_OTHER_PROJECT_CHILDREN, MAX_OTHER_PROJECT_PARENTS,
    MAX_RELATIVE_SEARCHES, MissingParent, ProjectHierarchy, RELATIVE_FIELDS, RELATIVES_TIME_LIMIT,
    RelativesLookup,
};
use seen_lists::SeenMemory;

#[derive(Debug, Clone)]
pub struct IssueDetailBundle {
    pub issue: Issue,
    pub comments: Vec<Comment>,
    pub transitions: Vec<Transition>,
    pub history: Vec<HistoryEntry>,
    pub drafts: Vec<Draft>,
    pub source: DataSource,
    /// Where `comments` came from: the cache when Jira's comment read failed.
    pub comments_source: DataSource,
    /// False when `comments` holds only part of the issue's comments.
    pub comments_complete: bool,
    /// Why the comments could not be read, when Jira's comment read failed and the cache could
    /// not stand in for it. The issue is still shown; `comments` is then empty and
    /// `comments_complete` false.
    pub comments_error: Option<JiraError>,
    /// False when `history` lacks entries: the newest ones when the changelog was cut off at
    /// its page bound (Jira lists the oldest first), or all of them when it could not be read
    /// or the issue came from the cache.
    pub history_complete: bool,
}

/// Marks a `next_page_token` that continues a list read from the cache: the rest is the
/// offset of the next cached row. Jira's tokens are opaque, so they never carry it.
const CACHE_PAGE_TOKEN_PREFIX: &str = "rusty-jira-cache-offset:";

/// Cached issues per page of an offline list.
const CACHE_PAGE_SIZE: usize = 200;

/// The cache offset a token from an offline list carries, or `None` for any other token.
fn cache_page_offset(token: &str) -> Option<usize> {
    token.strip_prefix(CACHE_PAGE_TOKEN_PREFIX)?.parse().ok()
}

/// Upper bound on comment pages read for one issue detail.
const MAX_COMMENT_PAGES: usize = 50;

/// Issues asked for per page of a project snapshot (Releases, Hierarchy). Jira may return
/// fewer; the snapshot follows its token either way.
const PROJECT_SNAPSHOT_PAGE_SIZE: u32 = 100;
/// Upper bound on pages read for one project snapshot, and with the page size on the cached
/// issues read offline.
const MAX_PROJECT_SNAPSHOT_PAGES: usize = 50;

/// A project's issues as read for Releases or Hierarchy.
#[derive(Debug, Clone)]
pub struct ProjectIssueSnapshot {
    pub issues: Vec<Issue>,
    /// When the issues were read from Jira, or offline the oldest stored fetch time.
    pub fetched_at: chrono::DateTime<Utc>,
    /// False when the read stopped at its bound before the end of the project, so `issues`
    /// holds only part of it.
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub struct ConnectionSnapshot {
    pub site: AccountSite,
    pub identity: UserIdentity,
    pub offline: bool,
    pub is_demo: bool,
    /// The session this snapshot belongs to. It changes on every connect, switch to the demo,
    /// sign-out and restore, so a write passes the session its issue was loaded under and is
    /// refused once the user has moved on, even to the same site with another account.
    pub session: Generation,
}

/// How long restoring the saved site at startup may take, retries included, before Jira is
/// treated as unreachable. The client alone could retry `/myself` for over a minute.
pub const RESTORE_TIME_LIMIT: Duration = Duration::from_secs(30);

/// How restoring the saved Jira site at startup ended ([`WorkspaceService::restore_saved_site`]).
#[derive(Debug, Clone)]
pub enum StartupOutcome {
    /// No live site is saved, or no sign-in is stored for it: the demo workspace stays.
    NothingToRestore,
    /// Signed back in to the saved site.
    Restored(ConnectionSnapshot),
    /// Jira could not answer (`error`), so the saved site opened offline from its cache.
    Offline {
        snapshot: ConnectionSnapshot,
        error: JiraError,
    },
    /// Jira rejected the saved sign-in for `site`: the demo workspace stays until the user signs
    /// in again. The cache is not shown in its place.
    SignInRejected { site: AccountSite, error: JiraError },
    /// `site` could not be opened, online or from its cache: the demo workspace stays.
    Unavailable { site: AccountSite, error: JiraError },
    /// The user changed site while the restore ran, so nothing was applied.
    Superseded,
}

/// Where the workspace starts once the saved site's sign-in has been checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupDecision {
    /// On the saved site, online.
    Live,
    /// On the saved site, offline, reading its cache.
    OfflineOnCachedSite,
    /// In the demo workspace, saying why the saved site could not be opened.
    Demo,
    /// In the demo workspace, asking the user to sign in again.
    AuthProblem,
}

/// The startup rule (#23): Jira rejecting the sign-in is always shown, never hidden behind the
/// cache. When Jira could not answer (unreachable, timed out, rate limited or a server error),
/// the saved site opens offline if its cache policy lets the cache stand in for Jira
/// ([`cached_reads_allowed`]). Anything else leaves the demo workspace, including an answer
/// that is not Jira's (a TLS failure, a refused request or an unreadable answer): something
/// did answer, so the cache would hide it.
fn startup_decision(verified: Result<(), &JiraError>, cache: &CacheConfig) -> StartupDecision {
    match verified {
        Ok(()) => StartupDecision::Live,
        Err(e) if is_rejected_access(e) => StartupDecision::AuthProblem,
        Err(e)
            if e.is_retryable_read()
                && cached_reads_allowed(cache.policy, cache.allow_offline_reads, true) =>
        {
            StartupDecision::OfflineOnCachedSite
        }
        Err(_) => StartupDecision::Demo,
    }
}

struct ActiveSession {
    site: AccountSite,
    identity: UserIdentity,
    gateway: Arc<dyn JiraGateway>,
    offline: bool,
    is_demo: bool,
    /// How many times the user has changed site (connected, switched to the demo or signed
    /// out) since bootstrap. The startup restore applies only while this is still zero.
    /// It is also the session's generation ([`ConnectionSnapshot::session`]): a write is
    /// refused unless it was started under the current value.
    site_changes: u64,
    /// Cancelled when the user leaves this session, which stops its syncs (#169).
    ended: CancellationToken,
}

impl ActiveSession {
    /// Ends this session, stopping its syncs, and starts the next one, whose generation it
    /// returns. Called with every change of site.
    fn start_next(&mut self) -> Generation {
        std::mem::take(&mut self.ended).cancel();
        self.site_changes += 1;
        Generation(self.site_changes)
    }
}

#[derive(Clone)]
pub struct WorkspaceService {
    storage: SqliteStorage,
    credentials: KeyringCalls,
    search: SearchService,
    sync: SyncCoordinator,
    session: Arc<RwLock<ActiveSession>>,
    /// Atlassian API gateway origin for OAuth 2.0 (3LO) sites.
    api_gateway: Arc<str>,
    /// The in-memory demo Jira, created once so demo edits survive switching sites.
    demo_gateway: Arc<dyn JiraGateway>,
    /// The live site [`Self::restore_saved_site`] opens: the most recently used one.
    site_to_restore: Option<AccountSite>,
    /// Held while a notification check runs, so checks never overlap.
    notification_check: Arc<tokio::sync::Mutex<()>>,
    /// Notifications kept in memory rather than stored (#32).
    notification_memory: Arc<std::sync::Mutex<NotificationMemory>>,
    /// What has been seen of each list, where that is kept in memory rather than stored (#33).
    seen_memory: Arc<std::sync::Mutex<SeenMemory>>,
    /// Whether the cache is saved to disk this session; signing in is refused when it is not.
    persistence: Persistence,
}

impl WorkspaceService {
    /// Boots the workspace service in the seeded Demo workspace, so every feature works
    /// immediately out of the box. Nothing is sent to Jira and the OS keyring is not read:
    /// the most recently used live site, if any, is only noted, and
    /// [`Self::restore_saved_site`] opens it once the window is showing (#23).
    pub async fn bootstrap(
        storage: SqliteStorage,
        credentials: Arc<dyn CredentialStore>,
    ) -> Result<Self, JiraError> {
        Self::bootstrap_with_api_gateway(storage, credentials, ATLASSIAN_API_GATEWAY).await
    }

    /// Same as [`Self::bootstrap`] but with an explicit Atlassian API gateway origin for
    /// OAuth 2.0 (3LO) sites. Production uses [`ATLASSIAN_API_GATEWAY`]; tests point it at
    /// a local mock server. The origin is never taken from persisted site data.
    pub async fn bootstrap_with_api_gateway(
        storage: SqliteStorage,
        credentials: Arc<dyn CredentialStore>,
        api_gateway: &str,
    ) -> Result<Self, JiraError> {
        let search = SearchService::new(storage.clone());
        let sync = SyncCoordinator::new(storage.clone());

        let demo_gateway: Arc<dyn JiraGateway> = Arc::new(DemoJiraGateway::seeded());
        let demo_identity = demo_gateway.myself().await?;
        let demo_site = Self::demo_site(&storage).await;
        storage.upsert_account_site(demo_site.clone()).await?;
        let sites = storage.sites_by_last_use().await?;
        // Content cached before MetadataOnly held to ADR-004 must not outlive an upgrade.
        for site in &sites {
            if site.cache_config.policy == CachePolicy::MetadataOnly {
                storage.purge_issue_content(site.tenant_key()).await?;
            }
        }
        let site_to_restore = sites.into_iter().find(|s| s.auth_mode != AuthMode::Demo);

        let service = Self {
            storage,
            credentials: KeyringCalls::new(credentials),
            search,
            sync,
            session: Arc::new(RwLock::new(ActiveSession {
                site: demo_site.clone(),
                identity: demo_identity,
                gateway: demo_gateway.clone(),
                offline: false,
                is_demo: true,
                site_changes: 0,
                ended: CancellationToken::new(),
            })),
            api_gateway: Arc::from(api_gateway),
            demo_gateway,
            site_to_restore,
            notification_check: Arc::default(),
            notification_memory: Arc::default(),
            seen_memory: Arc::default(),
            persistence: Persistence::default(),
        };

        // Seed demo projects, issues, comments, and default saved views into SQLite FTS5
        service.seed_demo_cache().await?;

        Ok(service)
    }

    /// Sets whether the cache is saved to disk this session. [`Self::bootstrap`] assumes
    /// [`Persistence::Encrypted`]; the composition root passes what the cache opening found.
    #[must_use]
    pub fn with_persistence(mut self, persistence: Persistence) -> Self {
        self.persistence = persistence;
        self
    }

    /// Whether the cache is saved to disk this session.
    pub fn persistence(&self) -> &Persistence {
        &self.persistence
    }

    /// The demo site record. A previously stored demo site keeps its cache settings and
    /// creation time, so returning to the demo workspace does not reset them. If the stored
    /// sites cannot be read, the defaults are used so the demo workspace still opens.
    async fn demo_site(storage: &SqliteStorage) -> AccountSite {
        let mut site = AccountSite {
            account_id: AccountId::new("demo-account"),
            site_id: SiteId::new("demo-site"),
            display_name: "Demo Workspace (Local)".into(),
            base_url: "https://demo.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::Demo,
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        };
        let tenant = site.tenant_key();
        match storage.list_account_sites().await {
            Ok(sites) => {
                if let Some(stored) = sites.into_iter().find(|s| s.tenant_key() == tenant) {
                    site.cache_config = stored.cache_config;
                    site.created_at = stored.created_at;
                }
            }
            Err(e) => warn!(error = %e, "could not read stored sites; using demo defaults"),
        }
        site
    }

    async fn seed_demo_cache(&self) -> Result<(), JiraError> {
        let (tenant, policy, gateway) = {
            let s = self.session.read().await;
            (
                s.site.tenant_key(),
                s.site.cache_config.policy,
                s.gateway.clone(),
            )
        };
        // Not the session's token: this asks only the built-in demo, and a seed cut short would
        // leave the demo without its saved views.
        let cancel = CancellationToken::new();
        let projects = self
            .sync
            .sync_projects(&tenant, policy, &gateway, &cancel)
            .await?;
        for proj in &projects {
            let _ = self
                .sync
                .sync_project(
                    &tenant,
                    policy,
                    &proj.key,
                    &gateway,
                    SyncOptions {
                        sync_comments: true,
                        full_reconcile: true,
                    },
                    &cancel,
                )
                .await;
        }
        if self
            .storage
            .list_saved_views(tenant.clone())
            .await?
            .is_empty()
        {
            let defaults = [
                (
                    "view-open-arch",
                    "Open Architecture",
                    "project = \"ARCH\" AND statusCategory != Done ORDER BY priority DESC",
                    Some(ProjectKey::new("ARCH")),
                ),
                (
                    "view-high-prio",
                    "High Priority Across Projects",
                    "priority IN (Highest, High) AND statusCategory != Done ORDER BY updated DESC",
                    None,
                ),
                (
                    "view-my-open",
                    "My Open Tickets",
                    "assignee = currentUser() AND resolution IS EMPTY ORDER BY updated DESC",
                    None,
                ),
            ];
            for (id, name, jql, pk) in defaults {
                let _ = self
                    .storage
                    .save_view(
                        tenant.clone(),
                        SavedView {
                            id: SavedViewId::new(id),
                            name: name.into(),
                            jql: jql.into(),
                            project_key: pk,
                            columns: vec![
                                "key".into(),
                                "summary".into(),
                                "status".into(),
                                "priority".into(),
                                "assignee".into(),
                                "updated".into(),
                            ],
                            group_by: None,
                            created_at: Utc::now(),
                        },
                    )
                    .await;
            }
            // Favourite issues (#3) are seeded with the saved views, when the demo is first
            // set up, so removing them is kept.
            for key in ["ARCH-119", "PLAT-77"].map(IssueKey::new) {
                self.storage
                    .set_favourite_issue(tenant.clone(), key, true)
                    .await?;
            }
        }
        Ok(())
    }

    /// The live site [`Self::restore_saved_site`] opens, if one is saved: the most recently
    /// used. Read from memory, so the UI can say what it is connecting to straight away.
    pub fn site_to_restore(&self) -> Option<&AccountSite> {
        self.site_to_restore.as_ref()
    }

    /// Opens the saved live site ([`Self::site_to_restore`]) after bootstrap, within
    /// [`RESTORE_TIME_LIMIT`]. See [`Self::restore_saved_site_within`].
    pub async fn restore_saved_site(&self) -> StartupOutcome {
        self.restore_saved_site_within(RESTORE_TIME_LIMIT).await
    }

    /// Opens the saved live site: checks its stored sign-in with `GET /myself`, giving up after
    /// `limit`, then follows [`startup_decision`]. Online, or offline on its cache when Jira
    /// could not answer, the site becomes the active session and is marked used. Otherwise the
    /// demo workspace stays and the outcome says why.
    ///
    /// Meant for startup: nothing is applied once the user has changed site since bootstrap,
    /// so a choice made while the restore ran always wins ([`StartupOutcome::Superseded`]).
    pub async fn restore_saved_site_within(&self, limit: Duration) -> StartupOutcome {
        let Some(site) = self.site_to_restore.clone() else {
            return StartupOutcome::NothingToRestore;
        };
        // Reading the keyring is not part of `limit`, which covers only Jira's answer.
        let client = match self.restored_client(&site).await {
            Ok(Some(client)) => client,
            Ok(None) => return StartupOutcome::NothingToRestore,
            Err(error) => {
                warn!(error = %error, "could not prepare the saved Jira site; staying in the demo");
                return self
                    .unless_superseded(StartupOutcome::Unavailable { site, error })
                    .await;
            }
        };

        let verified = match tokio::time::timeout(limit, client.myself()).await {
            Ok(result) => result,
            Err(_) => Err(JiraError::Transient {
                status: None,
                message: format!("no answer within {} s", limit.as_secs()),
            }),
        };
        let identity = match verified {
            Ok(identity) => identity,
            Err(error) => {
                warn!(error = %error, "could not verify restored Jira site online");
                match startup_decision(Err(&error), &site.cache_config) {
                    StartupDecision::OfflineOnCachedSite => {
                        return self
                            .open_restored_site(site, client, None, Some(error))
                            .await;
                    }
                    StartupDecision::AuthProblem => {
                        return self
                            .unless_superseded(StartupOutcome::SignInRejected { site, error })
                            .await;
                    }
                    StartupDecision::Live | StartupDecision::Demo => {
                        return self
                            .unless_superseded(StartupOutcome::Unavailable { site, error })
                            .await;
                    }
                }
            }
        };
        self.open_restored_site(site, client, Some(identity), None)
            .await
    }

    /// Makes the restored `site` the active session, online as `identity`, or offline (from
    /// its cache) when `identity` is `None` because Jira could not answer with `error`. Does
    /// nothing if the user has changed site since bootstrap.
    async fn open_restored_site(
        &self,
        site: AccountSite,
        client: Arc<dyn JiraGateway>,
        identity: Option<UserIdentity>,
        error: Option<JiraError>,
    ) -> StartupOutcome {
        let offline = identity.is_none();
        let identity = identity.unwrap_or_else(|| offline_identity(&site));
        let snapshot = {
            let mut guard = self.session.write().await;
            if guard.site_changes != 0 {
                return StartupOutcome::Superseded;
            }
            guard.site = site.clone();
            guard.identity = identity.clone();
            guard.gateway = client;
            guard.offline = offline;
            guard.is_demo = false;
            ConnectionSnapshot {
                site,
                identity,
                offline,
                is_demo: false,
                session: guard.start_next(),
            }
        };
        self.mark_site_used(snapshot.site.tenant_key()).await;
        match error {
            Some(error) => StartupOutcome::Offline { snapshot, error },
            None => StartupOutcome::Restored(snapshot),
        }
    }

    /// `outcome`, or [`StartupOutcome::Superseded`] if the user has changed site since
    /// bootstrap, so a late report about the saved site is not shown over their choice.
    async fn unless_superseded(&self, outcome: StartupOutcome) -> StartupOutcome {
        if self.session.read().await.site_changes != 0 {
            StartupOutcome::Superseded
        } else {
            outcome
        }
    }

    /// A Jira client for `site` with its stored sign-in, or `None` when none is stored.
    async fn restored_client(
        &self,
        site: &AccountSite,
    ) -> Result<Option<Arc<dyn JiraGateway>>, JiraError> {
        let tenant = site.tenant_key();
        let auth = match &site.auth_mode {
            AuthMode::PersonalApiToken { email } => {
                let Some(token) = self
                    .credentials
                    .load(tenant, CredentialPurpose::JiraApiToken)
                    .await?
                else {
                    return Ok(None);
                };
                JiraAuth::PersonalBasic {
                    email: email.clone(),
                    token,
                }
            }
            AuthMode::OAuth3lo { .. } => {
                let Some(token) = self
                    .credentials
                    .load(tenant, CredentialPurpose::JiraOAuthAccess)
                    .await?
                else {
                    return Ok(None);
                };
                JiraAuth::OAuthBearer {
                    access_token: token,
                }
            }
            AuthMode::Demo => return Ok(None),
        };

        let cfg = match &site.auth_mode {
            AuthMode::OAuth3lo { cloud_id } => JiraCloudConfig::for_oauth_cloud_id_at(
                site.site_id.clone(),
                &self.api_gateway,
                cloud_id,
            )?,
            _ => JiraCloudConfig::for_site(site.site_id.clone(), &site.base_url)?,
        };
        Ok(Some(Arc::new(JiraCloudClient::new(cfg, auth)?)))
    }

    /// Records that `tenant`'s site is in use now, so the next start restores it. Failing to
    /// record it only affects which site the next start opens, so it is logged, not returned.
    async fn mark_site_used(&self, tenant: TenantKey) {
        if let Err(e) = self.storage.mark_site_used(tenant, Utc::now()).await {
            warn!(error = %e, "could not record when the Jira site was last used");
        }
    }

    /// Connects to a live Jira Cloud site with a personal API token (FR-01).
    /// Verifies identity via `GET /myself`, saves token ONLY in OS keyring, and syncs projects.
    ///
    /// `cache_policy` is the policy the user picked for this connection, if any. The site's
    /// cache settings start from those stored for it, or from [`CacheConfig::default`] for a
    /// site not connected before, so another site's policy never carries over (ADR-004).
    pub async fn connect_personal_token(
        &self,
        site_url: &str,
        email: &str,
        api_token: SecretToken,
        cache_policy: Option<CachePolicy>,
    ) -> Result<ConnectionSnapshot, JiraError> {
        // Before any request or credential write: a token stored for a site that exists only
        // in memory would be orphaned on the next start.
        if matches!(self.persistence, Persistence::NotSaving(_)) {
            return Err(JiraError::NotSavingToDisk);
        }
        let PersonalTokenClient {
            client,
            site_url: clean_url,
            email: clean_email,
            host_id,
            site_id,
        } = personal_token_client(site_url, email, &api_token)?;

        // Authoritative verification before storing credentials
        let identity = client.myself().await?;
        let account_id = AccountId::new(identity.account_id.as_str());
        let tenant = TenantKey::new(account_id.clone(), site_id.clone());

        // Store secret exclusively in OS keyring (fails closed if keyring unavailable)
        self.credentials
            .store(tenant.clone(), CredentialPurpose::JiraApiToken, api_token)
            .await?;

        let stored_config = self
            .storage
            .list_account_sites()
            .await?
            .into_iter()
            .find(|s| s.tenant_key() == tenant)
            .map(|s| s.cache_config);
        let previous_policy = stored_config.as_ref().map(|c| c.policy);
        let mut cache_config = stored_config.unwrap_or_default();
        if let Some(policy) = cache_policy {
            cache_config.policy = policy;
        }
        let site = AccountSite {
            account_id,
            site_id,
            display_name: host_id,
            base_url: clean_url,
            cloud_id: None,
            auth_mode: AuthMode::PersonalApiToken { email: clean_email },
            cache_config,
            created_at: Utc::now(),
        };
        self.storage.upsert_account_site(site.clone()).await?;
        // Reconnecting a cached site with another policy must not keep what it disallows.
        if let Some(previous) = previous_policy
            && previous != site.cache_config.policy
        {
            self.purge_content_disallowed_by(&tenant, site.cache_config.policy)
                .await?;
            self.reset_checkpoints_if_raised(&tenant, previous, site.cache_config.policy)
                .await?;
        }

        let gateway: Arc<dyn JiraGateway> = Arc::new(client);
        let (session, ended) = {
            let mut guard = self.session.write().await;
            guard.site = site.clone();
            guard.identity = identity.clone();
            guard.gateway = gateway.clone();
            guard.offline = false;
            guard.is_demo = false;
            (guard.start_next(), guard.ended.clone())
        };
        self.mark_site_used(tenant.clone()).await;

        let _ = self
            .sync
            .sync_projects(&tenant, site.cache_config.policy, &gateway, &ended)
            .await;

        info!("connected to Jira Cloud");
        Ok(ConnectionSnapshot {
            site,
            identity,
            offline: false,
            is_demo: false,
            session,
        })
    }

    /// Checks a Jira Cloud site and personal API token without connecting to it.
    ///
    /// Applies the same input checks as [`Self::connect_personal_token`], confirms the
    /// credentials with `GET /myself`, then asks Jira which of the
    /// [`RequiredPermission`]s the user holds and how many projects they can see.
    /// Nothing is stored and the active session is left unchanged.
    ///
    /// Invalid input and failures of `GET /myself` (rejected token, forbidden, rate
    /// limited, unreachable) are returned as errors. Once the credentials are accepted,
    /// a failed permission or project check is reported inside the [`ConnectionCheck`].
    pub async fn verify_personal_token(
        &self,
        site_url: &str,
        email: &str,
        api_token: SecretToken,
    ) -> Result<ConnectionCheck, JiraError> {
        let target = personal_token_client(site_url, email, &api_token)?;
        // `/myself` is the only check that requires authentication, so it must come first.
        let identity = target.client.myself().await?;

        let keys = RequiredPermission::ALL.map(RequiredPermission::key);
        let (permissions, visible_projects) = tokio::join!(
            target.client.my_permissions(&keys),
            target.client.visible_project_count(),
        );
        let permissions = permissions
            .inspect_err(|e| warn!(error = %e, "could not check Jira permissions"))
            .map(|answers| PermissionReport::from_jira(&answers));
        let visible_projects = visible_projects
            .inspect_err(|e| warn!(error = %e, "could not count visible Jira projects"));

        Ok(ConnectionCheck {
            site_url: target.site_url,
            site_id: target.site_id,
            identity,
            permissions,
            visible_projects,
        })
    }

    /// Switches back to the built-in seeded demo workspace.
    pub async fn switch_to_demo(&self) -> Result<ConnectionSnapshot, JiraError> {
        let demo_gateway = self.demo_gateway.clone();
        let identity = demo_gateway.myself().await?;
        let site = Self::demo_site(&self.storage).await;
        self.storage.upsert_account_site(site.clone()).await?;
        let session = {
            let mut guard = self.session.write().await;
            guard.site = site.clone();
            guard.identity = identity.clone();
            guard.gateway = demo_gateway;
            guard.offline = false;
            guard.is_demo = true;
            guard.start_next()
        };
        self.seed_demo_cache().await?;
        Ok(ConnectionSnapshot {
            site,
            identity,
            offline: false,
            is_demo: true,
            session,
        })
    }

    pub async fn connection_snapshot(&self) -> ConnectionSnapshot {
        let s = self.session.read().await;
        ConnectionSnapshot {
            site: s.site.clone(),
            identity: s.identity.clone(),
            offline: s.offline,
            is_demo: s.is_demo,
            session: Generation(s.site_changes),
        }
    }

    /// What the active site's requests are doing, as it changes (#46), or `None` for the demo,
    /// which sends none. It follows the session it was asked for in, so it is asked for again
    /// after a change of site.
    pub async fn jira_status(&self) -> Option<watch::Receiver<JiraStatus>> {
        self.session.read().await.gateway.status()
    }

    pub async fn set_offline(&self, offline: bool) {
        let mut s = self.session.write().await;
        s.offline = offline;
    }

    pub async fn update_cache_config(&self, config: CacheConfig) -> Result<(), JiraError> {
        let (tenant, previous_policy) = {
            let mut s = self.session.write().await;
            let previous_policy = s.site.cache_config.policy;
            s.site.cache_config = config.clone();
            self.storage.upsert_account_site(s.site.clone()).await?;
            (s.site.tenant_key(), previous_policy)
        };
        self.purge_content_disallowed_by(&tenant, config.policy)
            .await?;
        self.reset_checkpoints_if_raised(&tenant, previous_policy, config.policy)
            .await
    }

    /// After a raise of the cache policy, makes the next sync of every project a full scan,
    /// so issues unchanged since the last (lower-policy) sync are fetched with what the new
    /// policy keeps rather than skipped by an incremental scan.
    async fn reset_checkpoints_if_raised(
        &self,
        tenant: &TenantKey,
        from: CachePolicy,
        to: CachePolicy,
    ) -> Result<(), JiraError> {
        if raises_policy(from, to) {
            self.storage.reset_sync_checkpoints(tenant.clone()).await?;
        }
        Ok(())
    }

    /// Purges the cached content that `policy` does not allow (ADR-004): everything for
    /// `Disabled`; descriptions, custom fields, comments and their search entries for
    /// `MetadataOnly`; nothing for `FullSelectedProjects`. Idempotent, so it runs whenever
    /// a tenant's policy is set, which covers every move to a lower policy.
    async fn purge_content_disallowed_by(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
    ) -> Result<(), JiraError> {
        match policy {
            CachePolicy::Disabled => self.storage.purge_tenant(tenant.clone(), false).await,
            CachePolicy::MetadataOnly => self.storage.purge_issue_content(tenant.clone()).await,
            CachePolicy::FullSelectedProjects => Ok(()),
        }
    }

    /// Clears OS credentials, local cache, FTS5 index, and drafts for the active site (FR-15).
    /// Purging a live site returns to the demo workspace; purging the demo reseeds it.
    ///
    /// Every step is attempted even if an earlier one fails, so a locked keyring never leaves
    /// the site's data on disk or the site active. The first failure is returned afterwards;
    /// a keyring failure says that the stored token may remain.
    pub async fn sign_out_and_purge(&self) -> Result<(), JiraError> {
        let (tenant, is_demo) = {
            let mut s = self.session.write().await;
            s.start_next();
            (s.site.tenant_key(), s.is_demo)
        };
        // Leave the site before purging it, so no new request reads or caches its data.
        let switched = if is_demo {
            Ok(())
        } else {
            self.switch_to_demo().await.map(|_| ())
        };
        let purged = self.storage.purge_tenant(tenant.clone(), !is_demo).await;
        let forgotten = self.credentials.purge_tenant(tenant).await.map_err(|e| {
            JiraError::Credential(format!(
                "local data was deleted, but the stored API token may remain in the OS \
                 keyring: {e}"
            ))
        });
        // Reseed so the demo workspace stays usable after its cache is purged.
        let reseeded = if is_demo {
            self.seed_demo_cache().await
        } else {
            Ok(())
        };
        switched.and(purged).and(forgotten).and(reseeded)
    }

    // -------------------------------------------------------------------------
    // Projects & Ticket Lists (FR-02, FR-03, FR-09)
    // -------------------------------------------------------------------------

    /// Lists the projects, as [`Self::list_projects_with_source`] does, without the source.
    pub async fn list_projects(&self) -> Result<Vec<Project>, JiraError> {
        self.list_projects_with_source()
            .await
            .map(|(projects, _)| projects)
    }

    /// Lists the projects from Jira, and says where the list came from. The cached list
    /// stands in when offline, or when Jira fails for a reason other than rejected access,
    /// but only where [`cached_reads_allowed`] permits it.
    pub async fn list_projects_with_source(&self) -> Result<(Vec<Project>, DataSource), JiraError> {
        self.read_project_list(true).await
    }

    /// Like [`Self::list_projects_with_source`], for a Refresh: names, new projects and Jira's
    /// stars are brought up to date, but no project is removed, as only a complete resync or
    /// start-up does that (#3).
    pub async fn refresh_project_list(&self) -> Result<(Vec<Project>, DataSource), JiraError> {
        self.read_project_list(false).await
    }

    /// The project list from Jira, stored as it is read, or from the cache offline or when
    /// Jira cannot be reached. With `evict`, a complete listing also removes the cached
    /// projects it no longer holds.
    async fn read_project_list(
        &self,
        evict: bool,
    ) -> Result<(Vec<Project>, DataSource), JiraError> {
        let (tenant, policy, offline, allow_offline, gateway, ended) = {
            let s = self.session.read().await;
            (
                s.site.tenant_key(),
                s.site.cache_config.policy,
                s.offline,
                s.site.cache_config.allow_offline_reads,
                s.gateway.clone(),
                s.ended.clone(),
            )
        };
        if offline {
            if !cached_reads_allowed(policy, allow_offline, true) {
                return Err(JiraError::Offline {
                    operation: "list projects (offline reads disabled by policy)".into(),
                });
            }
            return Ok((
                self.storage.list_projects(tenant).await?,
                DataSource::LocalCache,
            ));
        }

        let listing = if evict {
            self.sync
                .sync_projects(&tenant, policy, &gateway, &ended)
                .await
        } else {
            self.sync
                .refresh_projects(&tenant, policy, &gateway, &ended)
                .await
        };
        match listing {
            // `Disabled` stores nothing, so the live list is the only one there is.
            Ok(live) if policy == CachePolicy::Disabled => Ok((live, self.live_source().await)),
            // Stored projects carry the user's favourites and their order.
            Ok(_) => Ok((
                self.storage.list_projects(tenant).await?,
                self.live_source().await,
            )),
            Err(e) if is_rejected_access(&e) => Err(e),
            // The user has left the site: its cached list is no answer either.
            Err(JiraError::Cancelled) => Err(JiraError::Cancelled),
            Err(e) => {
                if cached_reads_allowed(policy, allow_offline, true) {
                    let cached = self.storage.list_projects(tenant).await?;
                    if !cached.is_empty() {
                        warn!(error = %e, "project list unavailable; showing the cached list");
                        return Ok((cached, DataSource::LocalCache));
                    }
                }
                Err(e)
            }
        }
    }

    /// Makes `project_key` one of the app's favourites, or not, and says whether it was stored:
    /// a project not stored on this device, as under the `Disabled` cache policy, keeps none.
    ///
    /// A `session` from before the site changed is refused with [`JiraError::WrongSite`], so
    /// the favourite is not kept for the site now active.
    pub async fn toggle_project_favourite(
        &self,
        session: Generation,
        project_key: &ProjectKey,
        favourite: bool,
    ) -> Result<bool, JiraError> {
        let tenant = self
            .local_write_tenant(session, project_key.as_str())
            .await?;
        self.storage
            .set_project_favourite(tenant, project_key.clone(), favourite)
            .await
    }

    pub async fn load_project_issues(
        &self,
        project_key: &ProjectKey,
        status_filter: Option<&str>,
        only_open: bool,
        sort: (SortField, SortDirection),
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        self.load_project_issues_with_type(
            project_key,
            status_filter,
            None,
            AssigneeFilter::Anyone,
            only_open,
            sort,
            next_page_token,
        )
        .await
    }

    /// Lists a project's issues, narrowed by the Status, Type and Assignee chips and the Open
    /// bugs preset (`only_open`), in the order `sort` gives.
    #[allow(clippy::too_many_arguments)]
    pub async fn load_project_issues_with_type(
        &self,
        project_key: &ProjectKey,
        status_filter: Option<&str>,
        issue_type_filter: Option<&str>,
        assignee: AssigneeFilter,
        only_open: bool,
        sort: (SortField, SortDirection),
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        let status = status_filter.filter(|s| !s.is_empty() && *s != "All");
        let issue_type = issue_type_filter.filter(|s| !s.is_empty() && *s != "All");
        let mut builder = JqlBuilder::new().project(project_key);
        if only_open {
            builder = builder.status_not_done();
        }
        if let Some(st) = status {
            builder = builder.status(st);
        }
        if let Some(it) = issue_type {
            builder = builder.issue_type(it);
        }
        let jql = builder
            .assignee_filter(assignee)
            .order_by(sort.0, sort.1)
            .build();
        let cached = |me: &UserAccountId| {
            Ok(CachedIssueQuery {
                project_key: Some(project_key.clone()),
                assignee: (assignee == AssigneeFilter::Me).then(|| me.clone()),
                unassigned: assignee == AssigneeFilter::Unassigned,
                status_name: status.map(str::to_owned),
                exclude_done: only_open,
                issue_type_name: issue_type.map(str::to_owned),
                sort,
            })
        };
        self.load_issue_list(&jql, cached, next_page_token).await
    }

    /// Loads project fix versions (for Releases screen §2.4) and project issues for progress counts.
    pub async fn load_project_versions(
        &self,
        project_key: &ProjectKey,
    ) -> Result<(Vec<ProjectVersion>, Vec<Issue>, chrono::DateTime<Utc>), JiraError> {
        let (versions, snapshot) = self.load_project_releases(project_key).await?;
        Ok((versions, snapshot.issues, snapshot.fetched_at))
    }

    /// Loads project fix versions and the project's issues for the Releases screen (§2.4).
    /// Offline, there are no versions and the issues come from the cache.
    pub async fn load_project_releases(
        &self,
        project_key: &ProjectKey,
    ) -> Result<(Vec<ProjectVersion>, ProjectIssueSnapshot), JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        if offline {
            let operation = format!("load versions for {project_key}");
            let snapshot = self
                .cached_project_issues(&tenant, project_key, policy, allow_offline, operation)
                .await?;
            return Ok((Vec::new(), snapshot));
        }

        let versions = gateway.versions(project_key).await?;
        let jql = JqlBuilder::new()
            .project(project_key)
            .order_by(SortField::Updated, SortDirection::Desc)
            .build();
        let snapshot = self
            .read_project_snapshot(&tenant, policy, gateway.as_ref(), jql)
            .await?;
        Ok((versions, snapshot))
    }

    /// Loads all issues in a project (bounded) for the Epic Hierarchy tree & graph (§2.5).
    pub async fn load_project_hierarchy_issues(
        &self,
        project_key: &ProjectKey,
    ) -> Result<(Vec<Issue>, chrono::DateTime<Utc>), JiraError> {
        let snapshot = self.load_project_hierarchy(project_key).await?;
        Ok((snapshot.issues, snapshot.fetched_at))
    }

    /// Loads a project's issues for the Epic Hierarchy tree and graph (§2.5), from the cache
    /// when offline.
    pub async fn load_project_hierarchy(
        &self,
        project_key: &ProjectKey,
    ) -> Result<ProjectIssueSnapshot, JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        self.hierarchy_snapshot(
            &tenant,
            policy,
            offline,
            allow_offline,
            gateway.as_ref(),
            project_key,
        )
        .await
    }

    /// [`Self::load_project_hierarchy`] for the session whose parts are given.
    async fn hierarchy_snapshot(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        offline: bool,
        allow_offline: bool,
        gateway: &dyn JiraGateway,
        project_key: &ProjectKey,
    ) -> Result<ProjectIssueSnapshot, JiraError> {
        if offline {
            let operation = format!("load hierarchy for {project_key}");
            return self
                .cached_project_issues(tenant, project_key, policy, allow_offline, operation)
                .await;
        }
        let jql = JqlBuilder::new()
            .project(project_key)
            .order_by(SortField::Key, SortDirection::Asc)
            .build();
        self.read_project_snapshot(tenant, policy, gateway, jql)
            .await
    }

    /// Reads every page of `jql` from Jira, following its token, and caches each page as it
    /// arrives. Stops after [`MAX_PROJECT_SNAPSHOT_PAGES`] and then reports the snapshot as
    /// incomplete.
    async fn read_project_snapshot(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        gateway: &dyn JiraGateway,
        jql: String,
    ) -> Result<ProjectIssueSnapshot, JiraError> {
        let mut issues = Vec::new();
        let mut next_page_token = None;
        for _ in 0..MAX_PROJECT_SNAPSHOT_PAGES {
            let mut query = IssueQuery::for_jql(jql.clone());
            query.max_results = PROJECT_SNAPSHOT_PAGE_SIZE;
            query.next_page_token = next_page_token.take();
            let page = gateway.search(query).await?;
            let _ = self
                .storage
                .upsert_issues(tenant.clone(), policy, page.issues.clone())
                .await;
            issues.extend(page.issues);
            if page.is_last || page.next_page_token.is_none() {
                return Ok(ProjectIssueSnapshot {
                    issues,
                    fetched_at: Utc::now(),
                    complete: true,
                });
            }
            next_page_token = page.next_page_token;
        }
        Ok(ProjectIssueSnapshot {
            issues,
            fetched_at: Utc::now(),
            complete: false,
        })
    }

    /// Offline, the cached issues of a project (bounded, and marked incomplete when more are
    /// cached) with the oldest time they were fetched.
    /// Refused as `operation` when the policy disallows cached reads or nothing is cached,
    /// as there is then no stored time to report.
    async fn cached_project_issues(
        &self,
        tenant: &TenantKey,
        project_key: &ProjectKey,
        policy: CachePolicy,
        allow_offline: bool,
        operation: String,
    ) -> Result<ProjectIssueSnapshot, JiraError> {
        if !cached_reads_allowed(policy, allow_offline, true) {
            return Err(JiraError::Offline { operation });
        }
        // One row past the bound tells whether the cache holds more than is shown.
        let limit = MAX_PROJECT_SNAPSHOT_PAGES * PROJECT_SNAPSHOT_PAGE_SIZE as usize;
        let mut cached = self
            .storage
            .list_issues(
                tenant.clone(),
                Some(project_key.clone()),
                None,
                limit + 1,
                0,
            )
            .await?;
        let complete = cached.len() <= limit;
        cached.truncate(limit);
        match cached_as_of(&cached) {
            Some(as_of) => Ok(ProjectIssueSnapshot {
                issues: cached,
                fetched_at: as_of,
                complete,
            }),
            None => Err(JiraError::Offline {
                operation: format!("{operation} (nothing cached)"),
            }),
        }
    }

    /// Lists the signed-in user's unresolved issues in the order `sort` gives.
    ///
    /// Offline, the cache has no resolution column, so "unresolved" is approximated as a status
    /// whose category is not Done. The two differ only for issues resolved without reaching a
    /// Done status, or in a Done status without a resolution.
    pub async fn load_my_work(
        &self,
        sort: (SortField, SortDirection),
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        let jql = JqlBuilder::new()
            .assigned_to_current_user()
            .order_by(sort.0, sort.1)
            .build();
        self.load_issue_list(
            &jql,
            |me| {
                Ok(CachedIssueQuery {
                    assignee: Some(me.clone()),
                    exclude_done: true,
                    sort,
                    ..CachedIssueQuery::default()
                })
            },
            next_page_token,
        )
        .await
    }

    /// Runs `jql` against Jira. Raw JQL is never evaluated against the cache, so offline this
    /// returns [`JiraError::Offline`]; lists that can be served offline have their own methods.
    pub async fn load_issues_by_jql(
        &self,
        jql: &str,
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        self.load_issue_list(
            jql,
            |_| {
                Err(JiraError::Offline {
                    operation: "search Jira with JQL".into(),
                })
            },
            next_page_token,
        )
        .await
    }

    /// Searches Jira with `jql` when online. Offline, when the policy allows cached reads, it
    /// lists the cached issues matching the query `cached_query` builds for the signed-in user,
    /// or returns that function's error when the list cannot be filtered locally.
    async fn load_issue_list(
        &self,
        jql: &str,
        cached_query: impl FnOnce(&UserAccountId) -> Result<CachedIssueQuery, JiraError>,
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        let ((tenant, policy, offline, allow_offline, gateway), me) =
            self.session_parts_with_user().await;
        if offline {
            if !cached_reads_allowed(policy, allow_offline, true) {
                return Err(JiraError::Offline {
                    operation: "load tickets".into(),
                });
            }
            // A Jira token cannot be continued from the cache: its position is opaque.
            let offset = match next_page_token.as_deref() {
                None => 0,
                Some(token) => cache_page_offset(token).ok_or_else(|| JiraError::Offline {
                    operation: "load more tickets from Jira".into(),
                })?,
            };
            let query = cached_query(&me)?;
            // One row past the page tells whether more cached issues match.
            let mut cached = self
                .storage
                .query_cached_issues(tenant, query, CACHE_PAGE_SIZE + 1, offset)
                .await?;
            let is_last = cached.len() <= CACHE_PAGE_SIZE;
            cached.truncate(CACHE_PAGE_SIZE);
            let next_offset = offset + cached.len();
            return Ok(IssuePage {
                issues: cached,
                next_page_token: (!is_last)
                    .then(|| format!("{CACHE_PAGE_TOKEN_PREFIX}{next_offset}")),
                is_last,
                total_approx: None,
                source: DataSource::LocalCache,
            });
        }
        if next_page_token
            .as_deref()
            .is_some_and(|t| cache_page_offset(t).is_some())
        {
            return Err(JiraError::Internal(
                "the next page belongs to a list read from the local cache; reload the list \
                 to continue from Jira"
                    .into(),
            ));
        }

        let mut query = IssueQuery::for_jql(jql);
        query.next_page_token = next_page_token;
        let page = gateway.search(query).await?;
        self.storage
            .upsert_issues(tenant, policy, page.issues.clone())
            .await?;
        Ok(page)
    }

    pub async fn parse_jql(&self, jql: &str) -> Result<JqlParseResult, JiraError> {
        let (_, _, offline, _, gateway) = self.session_parts().await;
        if offline {
            return Err(JiraError::Offline {
                operation: "validate JQL".into(),
            });
        }
        gateway.parse_jql(jql).await
    }

    // -------------------------------------------------------------------------
    // Issue Inspector & Mutations (FR-04, FR-05, FR-06, FR-07)
    // -------------------------------------------------------------------------

    pub async fn load_issue_detail(&self, key: &IssueKey) -> Result<IssueDetailBundle, JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;

        if offline {
            if !cached_reads_allowed(policy, allow_offline, true) {
                return Err(JiraError::Offline {
                    operation: format!("read {}", key),
                });
            }
            let issue = self
                .storage
                .get_issue_by_key(tenant.clone(), key.clone())
                .await?
                .ok_or_else(|| JiraError::NotFound(key.as_str().to_owned()))?;
            let comments = self
                .storage
                .list_comments(tenant.clone(), issue.id.clone())
                .await?;
            let drafts = self
                .storage
                .list_drafts_for_issue(tenant, issue.id.clone())
                .await?;
            return Ok(IssueDetailBundle {
                issue,
                comments,
                transitions: Vec::new(),
                history: Vec::new(),
                drafts,
                source: DataSource::LocalCache,
                comments_source: DataSource::LocalCache,
                comments_complete: true,
                comments_error: None,
                history_complete: false,
            });
        }

        let issue = gateway.issue(key.as_str()).await?;
        self.storage
            .upsert_issues(tenant.clone(), policy, vec![issue.clone()])
            .await?;
        self.storage
            .record_recent_issue(tenant.clone(), policy, issue.clone())
            .await?;

        // Fetch comments, transitions and history concurrently. Assignees are not read here:
        // the assignee picker searches for them with what is typed
        // ([`Self::search_assignable_users`]).
        let (comments_res, transitions_res, history_res) = tokio::join!(
            fetch_issue_comments(gateway.as_ref(), key.as_str()),
            gateway.transitions(key.as_str()),
            gateway.changelog(key.as_str()),
        );

        let source = self.live_source().await;
        let mut comments_complete = true;
        let mut comments_error = None;
        let (comments, comments_source) = match comments_res {
            Ok((mut fetched, complete)) => {
                comments_complete = complete;
                for c in &mut fetched {
                    c.issue_id = issue.id.clone();
                }
                // Only a complete list may replace the cached one.
                if complete {
                    let _ = self
                        .storage
                        .replace_issue_comments(
                            tenant.clone(),
                            policy,
                            issue.id.clone(),
                            issue.key.clone(),
                            issue.project_key.clone(),
                            fetched.clone(),
                        )
                        .await;
                }
                (fetched, source)
            }
            // Jira could not answer, so the cache may stand in for it, and says so.
            Err(e)
                if !is_rejected_access(&e) && cached_reads_allowed(policy, allow_offline, true) =>
            {
                warn!(error = %e, "comments unavailable; showing cached comments");
                (
                    self.storage
                        .list_comments(tenant.clone(), issue.id.clone())
                        .await?,
                    DataSource::LocalCache,
                )
            }
            // The issue itself was read, so it is shown with the comments' error rather than
            // failing as a whole; rejected access is surfaced, never masked by the cache.
            Err(e) => {
                warn!(error = %e, "comments unavailable");
                comments_complete = false;
                comments_error = Some(e);
                (Vec::new(), source)
            }
        };

        let transitions = transitions_res.unwrap_or_default();
        let (history, history_complete) = match history_res {
            Ok(history) => (history.entries, history.complete),
            Err(_) => (Vec::new(), false),
        };
        let drafts = self
            .storage
            .list_drafts_for_issue(tenant, issue.id.clone())
            .await?;

        Ok(IssueDetailBundle {
            issue,
            comments,
            transitions,
            history,
            drafts,
            source,
            comments_source,
            comments_complete,
            comments_error,
            history_complete,
        })
    }

    /// Searches the users assignable in `project_key` whose name or email matches `query`,
    /// with one request to Jira. The result is the first window Jira filtered, so it may not
    /// list every match; a longer query narrows it.
    pub async fn search_assignable_users(
        &self,
        project_key: &ProjectKey,
        query: &str,
    ) -> Result<Vec<UserRef>, JiraError> {
        let (_, _, offline, _, gateway) = self.session_parts().await;
        if offline {
            return Err(JiraError::Offline {
                operation: "search assignable users".into(),
            });
        }
        gateway
            .search_assignable_users(project_key, Some(query))
            .await
    }

    /// The priorities `key` may be set to, in Jira's order: the allowed values of `priority`
    /// on the issue's edit screen (`editmeta`). `None` when the edit screen has no priority,
    /// so it cannot be changed. Not read offline, where edits are not sent.
    pub async fn priority_choices(&self, key: &IssueKey) -> Result<Option<Vec<String>>, JiraError> {
        let (_, _, offline, _, gateway) = self.session_parts().await;
        if offline {
            return Err(JiraError::Offline {
                operation: format!("read the priorities of {key}"),
            });
        }
        let mut meta = gateway.edit_meta(key.as_str()).await?;
        Ok(meta
            .fields
            .remove("priority")
            .map(|field| field.allowed_values))
    }

    /// Saves changed fields to Jira with best-effort conflict detection (ADR-008)
    /// and refreshes the authoritative issue afterwards (PRD Section 7.2).
    ///
    /// `session` is the [`ConnectionSnapshot::session`] the baseline was loaded under.
    pub async fn save_issue_patch(
        &self,
        session: Generation,
        baseline: &Issue,
        patch: IssuePatch,
        force_overwrite: bool,
    ) -> Result<Issue, JiraError> {
        // Refused outright, even offline or when overwriting: such a patch can never be sent,
        // so it is not kept as a draft either.
        patch.check_custom_field_keys()?;
        let (tenant, policy, offline, gateway) = self
            .write_session(session, &baseline.site_id, &baseline.key)
            .await?;
        if offline {
            self.persist_edit_draft(&tenant, policy, baseline, &patch)
                .await?;
            return Err(JiraError::Offline {
                operation: format!("save edits to {} (draft retained locally)", baseline.key),
            });
        }
        if patch.is_empty() {
            return Ok(baseline.clone());
        }

        // Check the edit against the issue's current edit screen before writing; this
        // applies even to forced overwrites. Failures keep the draft and send nothing.
        // An assignee-only patch skips it: assignment does not use the edit screen.
        let edits_screen_fields = patch
            .changed_fields()
            .iter()
            .any(|field| field != "assignee");
        if edits_screen_fields {
            let checked = match gateway.edit_meta(baseline.key.as_str()).await {
                Ok(meta) => validate_against_edit_meta(&meta, &patch),
                Err(err) => Err(err),
            };
            if let Err(err) = checked {
                self.persist_edit_draft(&tenant, policy, baseline, &patch)
                    .await?;
                return Err(err);
            }
        }

        // Best-effort conflict detection before writing (PRD Section 7.5 & ADR-008)
        if !force_overwrite {
            let latest = gateway.issue(baseline.key.as_str()).await?;
            let mut conflicts = Vec::new();
            if patch.summary.is_some() && latest.summary != baseline.summary {
                conflicts.push("summary".to_owned());
            }
            if patch.description_adf.is_some() && latest.description_adf != baseline.description_adf
            {
                conflicts.push("description".to_owned());
            }
            if patch.priority_name.is_some()
                && latest.priority.as_ref().map(|p| &p.name)
                    != baseline.priority.as_ref().map(|p| &p.name)
            {
                conflicts.push("priority".to_owned());
            }
            if patch.labels.is_some() && latest.labels != baseline.labels {
                conflicts.push("labels".to_owned());
            }
            if patch.assignee_account_id.is_some()
                && latest.assignee.as_ref().map(|a| &a.account_id)
                    != baseline.assignee.as_ref().map(|a| &a.account_id)
            {
                conflicts.push("assignee".to_owned());
            }
            for key in patch.custom_fields.keys() {
                if latest.custom_fields.get(key) != baseline.custom_fields.get(key) {
                    conflicts.push(key.clone());
                }
            }
            if !conflicts.is_empty() {
                self.persist_edit_draft(&tenant, policy, baseline, &patch)
                    .await?;
                return Err(JiraError::Conflict {
                    message: "Another user updated these fields on Jira".into(),
                    fields: conflicts,
                });
            }
        }

        // Apply patch; retain draft if server rejects or times out
        if let Err(err) = gateway.update(baseline.key.as_str(), patch.clone()).await {
            let _ = self
                .persist_edit_draft(&tenant, policy, baseline, &patch)
                .await;
            return Err(err);
        }

        // Jira confirmed the edit, so nothing below may turn it into an error.
        let draft_id = DraftId::new(format!("edit:{}", baseline.id.as_str()));
        let _ = self.storage.delete_draft(tenant.clone(), draft_id).await;
        match gateway.issue(baseline.key.as_str()).await {
            Ok(refreshed) => {
                self.cache_confirmed_issue(&tenant, policy, &refreshed)
                    .await;
                Ok(refreshed)
            }
            Err(_) => {
                warn!(
                    issue_key = %baseline.key,
                    "edited issue could not be re-read; showing the saved values"
                );
                Ok(with_patch_applied(baseline, &patch))
            }
        }
    }

    /// Caches an issue re-read after a confirmed write. A cache failure is only
    /// logged: the write already succeeded and the next refresh repairs the cache.
    async fn cache_confirmed_issue(&self, tenant: &TenantKey, policy: CachePolicy, issue: &Issue) {
        if self
            .storage
            .upsert_issues(tenant.clone(), policy, vec![issue.clone()])
            .await
            .is_err()
        {
            warn!(issue_key = %issue.key, "could not cache issue after a confirmed write");
        }
    }

    /// Executes a validated workflow transition and refreshes authoritative issue state (FR-06).
    /// `session` is the [`ConnectionSnapshot::session`] the issue was loaded under.
    pub async fn execute_transition(
        &self,
        session: Generation,
        site_id: &SiteId,
        issue_key: &IssueKey,
        request: TransitionRequest,
    ) -> Result<Issue, JiraError> {
        let (tenant, policy, offline, gateway) =
            self.write_session(session, site_id, issue_key).await?;
        if offline {
            return Err(JiraError::Offline {
                operation: format!("transition {}", issue_key),
            });
        }
        // Re-fetch the currently available transitions (with fields) so a choice made
        // against a stale workflow state is never posted.
        let available = gateway.transitions(issue_key.as_str()).await?;
        let Some(chosen) = available.iter().find(|t| t.id == request.transition_id) else {
            return Err(JiraError::Validation {
                message: format!(
                    "Transition '{}' is no longer available for {}; refresh and choose again",
                    request.transition_id, issue_key
                ),
                field_errors: Default::default(),
            });
        };
        let to_status = chosen.to_status.clone();
        // Keep a copy to report if the issue cannot be re-read after the transition.
        // Without a cached one, read it now, while a failure still sends nothing.
        let cached = self
            .storage
            .get_issue_by_key(tenant.clone(), issue_key.clone())
            .await;
        let mut fallback = match cached {
            Ok(Some(cached)) => cached,
            _ => gateway.issue(issue_key.as_str()).await?,
        };
        gateway.transition(issue_key.as_str(), request).await?;

        // Jira confirmed the transition, so nothing below may turn it into an error.
        match gateway.issue(issue_key.as_str()).await {
            Ok(refreshed) => {
                self.cache_confirmed_issue(&tenant, policy, &refreshed)
                    .await;
                Ok(refreshed)
            }
            Err(_) => {
                warn!(
                    issue_key = %issue_key,
                    "transitioned issue could not be re-read; showing the new status"
                );
                fallback.status = to_status;
                Ok(fallback)
            }
        }
    }

    /// Adds a comment with draft retention on failure (FR-07). `session` is the
    /// [`ConnectionSnapshot::session`] the issue was loaded under.
    pub async fn add_comment(
        &self,
        session: Generation,
        issue: &Issue,
        plain_text: &str,
    ) -> Result<Comment, JiraError> {
        let trimmed = plain_text.trim();
        if trimmed.is_empty() {
            return Err(JiraError::Validation {
                message: "Comment text cannot be empty".into(),
                field_errors: Default::default(),
            });
        }
        let (tenant, policy, offline, gateway) = self
            .write_session(session, &issue.site_id, &issue.key)
            .await?;
        let draft_id = DraftId::new(format!("comment:{}", issue.id.as_str()));
        let draft = Draft {
            id: draft_id.clone(),
            issue_id: issue.id.clone(),
            issue_key: issue.key.clone(),
            kind: DraftKind::Comment,
            payload_json: serde_json::json!({ "text": trimmed }).to_string(),
            updated_at: Utc::now(),
        };

        if offline {
            self.storage.save_draft(tenant, policy, draft).await?;
            return Err(JiraError::Offline {
                operation: format!("add comment to {} (draft saved locally)", issue.key),
            });
        }

        // Persist draft before submit so any failure preserves the user's writing
        let _ = self.storage.save_draft(tenant.clone(), policy, draft).await;

        let body_adf = AdfDocument::from_plain_text(trimmed).into_value();
        let mut created = gateway.add_comment(issue.key.as_str(), body_adf).await?;
        created.issue_id = issue.id.clone();

        // Jira confirmed the comment: keeping the draft or reporting an error now
        // would invite a duplicate, so a cache failure is only logged.
        let _ = self.storage.delete_draft(tenant.clone(), draft_id).await;
        if self
            .storage
            .upsert_comment(
                tenant,
                policy,
                issue.key.clone(),
                issue.project_key.clone(),
                created.clone(),
            )
            .await
            .is_err()
        {
            warn!(issue_key = %issue.key, "could not cache comment after Jira accepted it");
        }
        Ok(created)
    }

    // -------------------------------------------------------------------------
    // Search (FR-08, FR-10)
    // -------------------------------------------------------------------------

    /// Quick lookup as issues with one overall source: `LiveServer` when Jira supplied a
    /// hit, otherwise `LocalCache`. [`Self::quick_lookup_hits`] labels each hit instead.
    pub async fn quick_lookup(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<(Vec<Issue>, DataSource), JiraError> {
        let hits = self.quick_lookup_hits(query, limit).await?;
        let source = if hits.iter().any(|h| h.source == DataSource::LiveServer) {
            DataSource::LiveServer
        } else {
            DataSource::LocalCache
        };
        Ok((hits.into_iter().map(|h| h.issue).collect(), source))
    }

    /// Quick lookup returning at most `limit` hits, each labelled cached or live.
    pub async fn quick_lookup_hits(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<QuickLookupHit>, JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        if offline && !cached_reads_allowed(policy, allow_offline, true) {
            return Err(JiraError::Offline {
                operation: "look up cached issues (offline reads disabled by policy)".into(),
            });
        }
        let gw_opt = if offline { None } else { Some(&gateway) };
        self.search
            .quick_lookup(&tenant, query, gw_opt, limit)
            .await
    }

    pub async fn local_content_search(
        &self,
        query: &str,
        filter: &SearchFilter,
    ) -> Result<SearchResponse, JiraError> {
        let (tenant, cache_config, offline) = {
            let s = self.session.read().await;
            (s.site.tenant_key(), s.site.cache_config.clone(), s.offline)
        };
        if offline
            && !cached_reads_allowed(cache_config.policy, cache_config.allow_offline_reads, true)
        {
            return Err(JiraError::Offline {
                operation: "search cached content (offline reads disabled by policy)".into(),
            });
        }
        self.search
            .local_content_search(&tenant, query, filter, &cache_config)
            .await
    }

    /// Syncs a project of the site of `session`, the one the project was listed under
    /// ([`ConnectionSnapshot::session`]). When the user has left that session, or leaves it
    /// while the sync runs, the sync stops with [`JiraError::Cancelled`]: the project's key is
    /// not sent to another site, and no more is asked of the site left (#169).
    pub async fn sync_project_now(
        &self,
        session: Generation,
        project_key: &ProjectKey,
        full_reconcile: bool,
    ) -> Result<SyncReport, JiraError> {
        let (tenant, policy, offline, gateway, ended) = {
            let s = self.session.read().await;
            if Generation(s.site_changes) != session {
                return Err(JiraError::Cancelled);
            }
            (
                s.site.tenant_key(),
                s.site.cache_config.policy,
                s.offline,
                s.gateway.clone(),
                s.ended.clone(),
            )
        };
        if offline {
            return Err(JiraError::Offline {
                operation: format!("sync project {}", project_key),
            });
        }
        self.sync
            .sync_project(
                &tenant,
                policy,
                project_key,
                &gateway,
                SyncOptions {
                    sync_comments: true,
                    full_reconcile,
                },
                &ended,
            )
            .await
    }

    /// The `keys` no longer in the active site's cache, as after a sync evicted them. Under
    /// `Disabled` nothing is cached, so absence proves nothing and none are returned.
    pub async fn issues_missing_from_cache(
        &self,
        keys: &[IssueKey],
    ) -> Result<Vec<IssueKey>, JiraError> {
        let (tenant, policy, _, _, _) = self.session_parts().await;
        if policy == CachePolicy::Disabled {
            return Ok(Vec::new());
        }
        let mut missing = Vec::new();
        for key in keys {
            if self
                .storage
                .get_issue_by_key(tenant.clone(), key.clone())
                .await?
                .is_none()
            {
                missing.push(key.clone());
            }
        }
        Ok(missing)
    }

    pub async fn index_coverage(&self) -> Result<IndexCoverage, JiraError> {
        let (tenant, policy, _, _, _) = self.session_parts().await;
        self.storage.index_coverage(tenant, policy).await
    }

    // -------------------------------------------------------------------------
    // Saved Views, Favourites, Recents, Preferences, Optional MCP
    // -------------------------------------------------------------------------

    pub async fn list_saved_views(&self) -> Result<Vec<SavedView>, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.list_saved_views(tenant).await
    }

    pub async fn save_view(
        &self,
        name: &str,
        jql: &str,
        project_key: Option<ProjectKey>,
    ) -> Result<SavedView, JiraError> {
        let tenant = self.active_tenant().await;
        let view = SavedView {
            id: SavedViewId::new(uuid::Uuid::new_v4().to_string()),
            name: name.trim().to_owned(),
            jql: jql.trim().to_owned(),
            project_key,
            columns: vec![
                "key".into(),
                "summary".into(),
                "status".into(),
                "priority".into(),
                "assignee".into(),
                "updated".into(),
            ],
            group_by: None,
            created_at: Utc::now(),
        };
        self.storage.save_view(tenant, view.clone()).await?;
        Ok(view)
    }

    pub async fn delete_saved_view(&self, id: &SavedViewId) -> Result<(), JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.delete_saved_view(tenant, id.clone()).await
    }

    pub async fn list_recent_issues(&self, limit: usize) -> Result<Vec<RecentIssue>, JiraError> {
        let (tenant, policy, offline, allow_offline, _) = self.session_parts().await;
        // Recents hold cached issue keys and summaries, so they follow the cache-read rule.
        if offline && !cached_reads_allowed(policy, allow_offline, true) {
            return Err(JiraError::Offline {
                operation: "list recent issues (offline reads disabled by policy)".into(),
            });
        }
        self.storage.list_recent_issues(tenant, limit).await
    }

    /// Makes `key` one of the app's favourites, or not, whatever it was, so a repeated request
    /// does not undo itself. Favourites are kept on this device only, so this works offline. A
    /// `session` from before the site changed is refused with [`JiraError::WrongSite`].
    pub async fn set_issue_favourite(
        &self,
        session: Generation,
        key: &IssueKey,
        favourite: bool,
    ) -> Result<(), JiraError> {
        let tenant = self.local_write_tenant(session, key.as_str()).await?;
        self.storage
            .set_favourite_issue(tenant, key.clone(), favourite)
            .await
    }

    pub async fn list_favourite_issues(&self) -> Result<Vec<IssueKey>, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.list_favourite_issues(tenant).await
    }

    /// The issues with `keys`, in that order, for the Recent and Favourites lists: at most the
    /// first [`KEYED_LIST_LIMIT`] of them.
    ///
    /// The cached issues are read in one query. Online, the rest are read with one bulk fetch
    /// ([`JiraGateway::issues_by_keys`]) and cached; nothing is read issue by issue. The page's
    /// source says where the issues came from: the cache, Jira, or both
    /// ([`DataSource::Mixed`]). Offline, only the cached issues are listed, under the
    /// cache-read policy.
    ///
    /// A key that neither the cache nor Jira returns (deleted, moved or no longer visible) is
    /// left out; the bulk fetch leaves such a key out rather than failing, as a `key in (…)`
    /// search would (#141). A failed read keeps the cached issues, labelled cached, unless Jira
    /// rejected the sign-in or access, or nothing was cached.
    pub async fn load_issues_by_keys(&self, keys: &[IssueKey]) -> Result<IssuePage, JiraError> {
        match self.read_keyed_issues(keys).await? {
            (page, KeyedLookup::Failed(e)) if page.issues.is_empty() => Err(e),
            (page, _) => Ok(page),
        }
    }

    /// [`Self::load_issues_by_keys`], saying what became of the keys not cached: a failed
    /// read is returned with the cached issues rather than as an error, unless Jira rejected
    /// the sign-in or access. When Jira could not return some issues, those it did return are
    /// listed, but the read counts as failed, since a key left out may still exist.
    async fn read_keyed_issues(
        &self,
        keys: &[IssueKey],
    ) -> Result<(IssuePage, KeyedLookup), JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        let keys = &keys[..keys.len().min(KEYED_LIST_LIMIT)];
        if offline && !cached_reads_allowed(policy, allow_offline, true) {
            return Err(JiraError::Offline {
                operation: "list recent or favourite issues (offline reads disabled by policy)"
                    .into(),
            });
        }
        let wanted = |key: &IssueKey| key.as_str().to_uppercase();
        let mut found: HashMap<String, Issue> = if policy == CachePolicy::Disabled {
            HashMap::new()
        } else {
            self.storage
                .get_issues_by_keys(tenant.clone(), keys.to_vec())
                .await?
                .into_iter()
                .map(|issue| (wanted(&issue.key), issue))
                .collect()
        };
        let cached = found.len();
        let missing: Vec<&IssueKey> = keys
            .iter()
            .filter(|k| !found.contains_key(&wanted(k)))
            .collect();

        let mut fetched = 0;
        let mut lookup = KeyedLookup::NotAsked;
        if !offline && !missing.is_empty() {
            let missing: Vec<IssueKey> = missing.into_iter().cloned().collect();
            match gateway.issues_by_keys(&missing).await {
                Ok(read) => {
                    let asked: HashSet<String> = missing.iter().map(wanted).collect();
                    let issues: Vec<Issue> = read
                        .issues
                        .into_iter()
                        .filter(|issue| asked.contains(&wanted(&issue.key)))
                        .collect();
                    self.storage
                        .upsert_issues(tenant.clone(), policy, issues.clone())
                        .await?;
                    fetched = issues.len();
                    found.extend(issues.into_iter().map(|issue| (wanted(&issue.key), issue)));
                    lookup = if read.unanswered == 0 {
                        KeyedLookup::Answered
                    } else {
                        warn!(
                            unanswered = read.unanswered,
                            "Jira could not return some issues"
                        );
                        KeyedLookup::Failed(JiraError::Transient {
                            status: None,
                            message: format!(
                                "Jira could not return {} of the issues",
                                read.unanswered
                            ),
                        })
                    };
                }
                Err(e) if is_rejected_access(&e) => return Err(e),
                Err(e) => {
                    warn!(error = %e, missing = missing.len(), "listing the cached issues only");
                    lookup = KeyedLookup::Failed(e);
                }
            }
        }

        let source = match (cached, fetched) {
            (_, 0) => DataSource::LocalCache,
            (0, _) => self.live_source().await,
            _ => DataSource::Mixed,
        };
        let issues = keys
            .iter()
            .filter_map(|k| found.remove(&wanted(k)))
            .collect();
        let page = IssuePage {
            issues,
            next_page_token: None,
            is_last: true,
            total_approx: None,
            source,
        };
        Ok((page, lookup))
    }

    /// The active tenant, for a change kept on this device only, such as a favourite: refused
    /// with [`JiraError::WrongSite`] naming `subject` when `session` is from before the site
    /// changed.
    async fn local_write_tenant(
        &self,
        session: Generation,
        subject: &str,
    ) -> Result<TenantKey, JiraError> {
        let s = self.session.read().await;
        if Generation(s.site_changes) != session {
            warn!(subject, "refused a favourite set before the site changed");
            return Err(JiraError::WrongSite {
                issue_key: subject.to_owned(),
            });
        }
        Ok(s.site.tenant_key())
    }

    pub async fn load_preferences(&self) -> Result<WorkspacePreferences, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.load_preferences(tenant).await
    }

    pub async fn save_preferences(&self, prefs: &WorkspacePreferences) -> Result<(), JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.save_preferences(tenant, prefs.clone()).await
    }

    /// Stores `view` as the view to reopen on start (#6), and for a project's view its project
    /// as the one the sidebar shows. A view opened in an earlier `session`, before the site
    /// changed, belongs to that site, so it is not stored for the one now active.
    pub async fn save_last_view(
        &self,
        session: Generation,
        view: rusty_jira_domain::LastView,
    ) -> Result<(), JiraError> {
        let Some(tenant) = self.tenant_of_session(session).await else {
            debug!("did not store a last view opened before the site changed");
            return Ok(());
        };
        self.storage
            .update_preferences(tenant, move |prefs| {
                if let rusty_jira_domain::LastView::Project { key, .. } = &view {
                    prefs.selected_project_key = Some(key.clone());
                }
                prefs.last_view = Some(view);
            })
            .await
    }

    /// Stores the Settings › Issue list options and the sorts they keep (#4), unless they were
    /// chosen in an earlier `session`, before the site changed: they belong to that site.
    pub async fn save_list_sorts(
        &self,
        session: Generation,
        settings: rusty_jira_domain::ListSortSettings,
        sorts: rusty_jira_domain::RememberedListSorts,
    ) -> Result<(), JiraError> {
        let Some(tenant) = self.tenant_of_session(session).await else {
            debug!("did not store list sorts chosen before the site changed");
            return Ok(());
        };
        self.storage
            .update_preferences(tenant, move |prefs| {
                prefs.list_sort = settings;
                prefs.list_sorts = sorts;
            })
            .await
    }

    /// The active tenant, while the site is still the one `session` belongs to.
    async fn tenant_of_session(&self, session: Generation) -> Option<TenantKey> {
        let s = self.session.read().await;
        (Generation(s.site_changes) == session).then(|| s.site.tenant_key())
    }

    /// Changes the active tenant's stored preferences with `edit`, keeping changes made to
    /// other fields meanwhile, as two settings changed at once would otherwise lose one (#6).
    pub async fn update_preferences(
        &self,
        edit: impl FnOnce(&mut WorkspacePreferences) + Send + 'static,
    ) -> Result<(), JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.update_preferences(tenant, edit).await
    }

    /// Stores the MCP settings of the active tenant (account and site). They apply to that
    /// tenant only, and signing out of it removes them.
    pub async fn configure_mcp(&self, config: McpConfig) -> Result<(), JiraError> {
        if config.enabled {
            config.validate()?;
        }
        let json = serde_json::to_string(&config)
            .map_err(|e| JiraError::Storage(format!("MCP settings: {e}")))?;
        let tenant = self.active_tenant().await;
        self.storage.save_mcp_settings(tenant, json).await
    }

    /// The active tenant's MCP settings: the defaults, with MCP disabled, until it stores its
    /// own. Settings that cannot be read are an error, never treated as enabled.
    pub async fn mcp_config(&self) -> Result<McpConfig, JiraError> {
        let tenant = self.active_tenant().await;
        match self.storage.load_mcp_settings(tenant).await? {
            Some(json) => serde_json::from_str(&json)
                .map_err(|e| JiraError::Storage(format!("MCP settings: {e}"))),
            None => Ok(McpConfig::default()),
        }
    }

    pub async fn semantic_search(
        &self,
        query: &str,
        project_scope: Option<&ProjectKey>,
    ) -> Result<Vec<SemanticSearchHit>, JiraError> {
        let adapter = RovoMcpAdapter::new(self.mcp_config().await?);
        adapter.semantic_search(query, project_scope).await
    }

    // -------------------------------------------------------------------------
    // Helpers
    // -------------------------------------------------------------------------

    async fn persist_edit_draft(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        baseline: &Issue,
        patch: &IssuePatch,
    ) -> Result<(), JiraError> {
        let draft = Draft {
            id: DraftId::new(format!("edit:{}", baseline.id.as_str())),
            issue_id: baseline.id.clone(),
            issue_key: baseline.key.clone(),
            kind: DraftKind::IssueEdit,
            payload_json: serde_json::to_string(patch)
                .map_err(|e| JiraError::Storage(e.to_string()))?,
            updated_at: Utc::now(),
        };
        self.storage.save_draft(tenant.clone(), policy, draft).await
    }

    /// The source of data just read from the active gateway.
    async fn live_source(&self) -> DataSource {
        if self.session.read().await.is_demo {
            DataSource::DemoSeed
        } else {
            DataSource::LiveServer
        }
    }

    async fn active_tenant(&self) -> TenantKey {
        self.session.read().await.site.tenant_key()
    }

    async fn session_parts(&self) -> (TenantKey, CachePolicy, bool, bool, Arc<dyn JiraGateway>) {
        let s = self.session.read().await;
        (
            s.site.tenant_key(),
            s.site.cache_config.policy,
            s.offline,
            s.site.cache_config.allow_offline_reads,
            s.gateway.clone(),
        )
    }

    /// The session parts a write to `key` needs, read under one lock so the gateway returned
    /// is the one checked. Refuses the write, before anything is sent or kept as a draft, if
    /// the issue was loaded from a site other than the active one, or under an earlier
    /// `session`: the user has since connected, signed out or switched, perhaps to the same
    /// site as another account or to another port on the same host.
    async fn write_session(
        &self,
        session: Generation,
        site_id: &SiteId,
        key: &IssueKey,
    ) -> Result<(TenantKey, CachePolicy, bool, Arc<dyn JiraGateway>), JiraError> {
        let s = self.session.read().await;
        if &s.site.site_id != site_id || Generation(s.site_changes) != session {
            warn!(issue_key = %key, "refused a write for an issue from a site that is no longer active");
            return Err(JiraError::WrongSite {
                issue_key: key.as_str().to_owned(),
            });
        }
        Ok((
            s.site.tenant_key(),
            s.site.cache_config.policy,
            s.offline,
            s.gateway.clone(),
        ))
    }

    /// [`Self::session_parts`] plus the signed-in user's account ID, read under the same lock.
    async fn session_parts_with_user(
        &self,
    ) -> (
        (TenantKey, CachePolicy, bool, bool, Arc<dyn JiraGateway>),
        UserAccountId,
    ) {
        let s = self.session.read().await;
        (
            (
                s.site.tenant_key(),
                s.site.cache_config.policy,
                s.offline,
                s.site.cache_config.allow_offline_reads,
                s.gateway.clone(),
            ),
            s.identity.account_id.clone(),
        )
    }
}

/// The most issues a Recent or Favourites list reads, so its cache query and its one search
/// for the issues not cached stay bounded.
pub(crate) const KEYED_LIST_LIMIT: usize = 100;

/// What became of the keys a keyed list did not find in the cache.
#[derive(Debug)]
enum KeyedLookup {
    /// Jira was not asked: every key was cached, or the workspace is offline.
    NotAsked,
    /// Jira answered; a key it left out it no longer has or shows.
    Answered,
    /// The read failed, or Jira could not return some issues, so a key not cached and not
    /// returned could not be read.
    Failed(JiraError),
}

/// The one rule for answering a read from the local cache (ADR-004). `Disabled` keeps no
/// cache. When Jira cannot answer (the session is offline, or a live read failed) the cache
/// stands in for it only if `allow_offline_reads` is set.
fn cached_reads_allowed(
    policy: CachePolicy,
    allow_offline_reads: bool,
    without_jira: bool,
) -> bool {
    policy != CachePolicy::Disabled && (!without_jira || allow_offline_reads)
}

/// Who is signed in to `site` while it is open offline, without `GET /myself`: its account,
/// under a neutral name. The account ID is what offline reads such as My Work use.
fn offline_identity(site: &AccountSite) -> UserIdentity {
    UserIdentity {
        account_id: UserAccountId::new(site.account_id.as_str()),
        display_name: "Signed-in user (offline)".into(),
        email_address: None,
        active: true,
        avatar_url: None,
    }
}

/// Jira rejected the credentials or the user's access. The cache must not hide this.
fn is_rejected_access(err: &JiraError) -> bool {
    matches!(err, JiraError::Unauthorized(_) | JiraError::Forbidden(_))
}

/// Whether `to` keeps content that `from` did not store.
fn raises_policy(from: CachePolicy, to: CachePolicy) -> bool {
    fn rank(policy: CachePolicy) -> u8 {
        match policy {
            CachePolicy::Disabled => 0,
            CachePolicy::MetadataOnly => 1,
            CachePolicy::FullSelectedProjects => 2,
        }
    }
    rank(to) > rank(from)
}

/// When the cached issues were fetched: the oldest stored fetch time, so a set of cached
/// issues is never presented as fresher than its stalest member.
fn cached_as_of(issues: &[Issue]) -> Option<chrono::DateTime<Utc>> {
    issues.iter().map(|i| i.fetched_at).min()
}

/// A Jira Cloud client for a personal API token, with the inputs it was built from.
struct PersonalTokenClient {
    client: JiraCloudClient,
    /// Site URL without surrounding whitespace or a trailing slash.
    site_url: String,
    email: String,
    /// Lower-cased host, also used as the site ID.
    host_id: String,
    site_id: SiteId,
}

/// Validates personal-token connection input and builds a client for it, without
/// contacting Jira. Shared by connecting and verifying so both accept the same input.
fn personal_token_client(
    site_url: &str,
    email: &str,
    api_token: &SecretToken,
) -> Result<PersonalTokenClient, JiraError> {
    let clean_url = site_url.trim().trim_end_matches('/').to_owned();
    let clean_email = email.trim().to_owned();
    if clean_email.is_empty() || api_token.is_empty() {
        return Err(JiraError::InvalidConfiguration(
            "Email and API token are required".into(),
        ));
    }

    let parsed = url::Url::parse(&clean_url)
        .map_err(|e| JiraError::InvalidConfiguration(format!("Invalid site URL: {e}")))?;
    let host_id = parsed
        .host_str()
        .ok_or_else(|| JiraError::InvalidConfiguration("URL missing host".into()))?
        .to_lowercase();
    let site_id = SiteId::new(host_id.clone());

    let cfg = JiraCloudConfig::for_site(site_id.clone(), &clean_url)?;
    let client = JiraCloudClient::new(
        cfg,
        JiraAuth::PersonalBasic {
            email: clean_email.clone(),
            token: api_token.clone(),
        },
    )?;
    Ok(PersonalTokenClient {
        client,
        site_url: clean_url,
        email: clean_email,
        host_id,
        site_id,
    })
}

/// Returns `baseline` with a patch Jira has confirmed, for when the issue cannot be
/// re-read. Details Jira did not echo (a new priority's id and icon, a new
/// assignee's display name) are unknown until the next refresh, so the account id
/// stands in for the name.
fn with_patch_applied(baseline: &Issue, patch: &IssuePatch) -> Issue {
    let mut issue = baseline.clone();
    if let Some(summary) = &patch.summary {
        issue.summary = summary.clone();
    }
    if let Some(description) = &patch.description_adf {
        issue.description_adf = Some(description.clone());
    }
    if let Some(name) = &patch.priority_name
        && issue.priority.as_ref().map(|p| &p.name) != Some(name)
    {
        issue.priority = Some(Priority {
            id: String::new(),
            name: name.clone(),
            icon_url: None,
        });
    }
    if let Some(labels) = &patch.labels {
        issue.labels = labels.clone();
    }
    match &patch.assignee_account_id {
        Some(None) => issue.assignee = None,
        Some(Some(account_id))
            if issue.assignee.as_ref().map(|a| &a.account_id) != Some(account_id) =>
        {
            issue.assignee = Some(UserRef {
                account_id: account_id.clone(),
                display_name: account_id.as_str().to_owned(),
                email_address: None,
                avatar_url: None,
            });
        }
        _ => {}
    }
    for (field, value) in &patch.custom_fields {
        issue.custom_fields.insert(field.clone(), value.clone());
    }
    issue
}

/// Rejects patch fields that are absent from `editmeta` (not editable for this user and
/// issue) or whose values fall outside the field's `allowedValues`. Assignee is exempt:
/// on its own it is written through `PUT /issue/{key}/assignee`, which needs *Assign
/// Issues* rather than the edit screen, and with other fields it goes in the same edit,
/// which Jira does not check against the edit screen. Allowed values are only enforced
/// where both the metadata and the patch value yield comparable names, so partial
/// metadata never blocks an edit.
fn validate_against_edit_meta(meta: &EditMeta, patch: &IssuePatch) -> Result<(), JiraError> {
    let mut field_errors = std::collections::BTreeMap::new();
    let mut check = |key: &str, value_names: Option<Vec<&str>>| {
        let Some(field) = meta.fields.get(key) else {
            field_errors.insert(
                key.to_owned(),
                "This field cannot be edited on this issue".to_owned(),
            );
            return;
        };
        if field.allowed_values.is_empty() {
            return;
        }
        if let Some(names) = value_names
            && let Some(bad) = names
                .into_iter()
                .find(|n| !field.allowed_values.iter().any(|a| a == n))
        {
            field_errors.insert(
                key.to_owned(),
                format!("'{bad}' is not an allowed value for {}", field.name),
            );
        }
    };

    if patch.summary.is_some() {
        check("summary", None);
    }
    if patch.description_adf.is_some() {
        check("description", None);
    }
    if let Some(priority) = &patch.priority_name {
        check("priority", Some(vec![priority.as_str()]));
    }
    if patch.labels.is_some() {
        check("labels", None);
    }
    for (key, value) in &patch.custom_fields {
        check(key, comparable_value_names(value));
    }

    if field_errors.is_empty() {
        Ok(())
    } else {
        Err(JiraError::Validation {
            message: "Some edits are not allowed for this issue; the draft has been kept".into(),
            field_errors,
        })
    }
}

/// Extracts option names from a field value (`"x"`, `{"value": "x"}`, `{"name": "x"}` or
/// an array of those). Returns `None` when any part is not comparable (e.g. id-only).
fn comparable_value_names(value: &serde_json::Value) -> Option<Vec<&str>> {
    fn name_of(v: &serde_json::Value) -> Option<&str> {
        v.as_str().or_else(|| {
            v.get("value")
                .or_else(|| v.get("name"))
                .and_then(serde_json::Value::as_str)
        })
    }
    match value {
        serde_json::Value::Array(items) => items.iter().map(name_of).collect(),
        other => name_of(other).map(|n| vec![n]),
    }
}

/// Reads an issue's comments page by page, oldest first, advancing by the number received.
/// Returns them with `true` when Jira reported the last page, or `false` when
/// [`MAX_COMMENT_PAGES`] stopped the traversal first. Any failed page fails the whole read.
async fn fetch_issue_comments(
    gateway: &dyn JiraGateway,
    key: &str,
) -> Result<(Vec<Comment>, bool), JiraError> {
    let mut comments = Vec::new();
    let mut start_at = 0u32;
    for _ in 0..MAX_COMMENT_PAGES {
        let page = gateway
            .comments(
                key,
                PageRequest {
                    start_at,
                    max_results: 100,
                    ..Default::default()
                },
            )
            .await?;
        let received = page.comments.len() as u32;
        comments.extend(page.comments);
        if page.is_last || received == 0 {
            return Ok((comments, true));
        }
        start_at = start_at.saturating_add(received);
    }
    Ok((comments, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_open::NotSavingReason;
    use rusty_jira_credentials::InMemoryCredentialStore;
    use rusty_jira_storage::TextMatch;

    #[tokio::test]
    async fn full_mvp_workflow_browse_edit_transition_comment_search_offline() {
        let storage = SqliteStorage::open_in_memory().expect("db");
        store_full_content_demo_site(&storage).await;
        let creds = Arc::new(InMemoryCredentialStore::new());
        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");

        // FR-02: list projects
        let projects = svc.list_projects().await.expect("projects");
        assert!(projects.iter().any(|p| p.key.as_str() == "ARCH"));

        // FR-03 & FR-04: load project issues and issue detail
        let page = svc
            .load_project_issues(
                &ProjectKey::new("ARCH"),
                None,
                false,
                (SortField::Updated, SortDirection::Desc),
                None,
            )
            .await
            .expect("issues");
        assert!(!page.issues.is_empty());

        let detail = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("detail");
        assert_eq!(detail.issue.key.as_str(), "ARCH-124");
        assert_eq!(detail.comments.len(), 2);

        // FR-05: edit summary & verify conflict detection
        let updated = svc
            .save_issue_patch(
                session(&svc).await,
                &detail.issue,
                IssuePatch {
                    summary: Some("Design event integration v2".into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .expect("save ok");
        assert_eq!(updated.summary, "Design event integration v2");

        // Stale baseline triggers conflict detection!
        let conflict = svc
            .save_issue_patch(
                session(&svc).await,
                &detail.issue,
                IssuePatch {
                    summary: Some("Conflicting summary".into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .expect_err("must detect conflict");
        assert!(matches!(conflict, JiraError::Conflict { .. }));

        // FR-06: workflow transition requires `resolution` for Done
        let missing_req = svc
            .execute_transition(
                session(&svc).await,
                &demo_tenant().site_id,
                &IssueKey::new("ARCH-124"),
                TransitionRequest {
                    transition_id: TransitionId::new("31"),
                    fields: Default::default(),
                    comment_adf: None,
                },
            )
            .await
            .expect_err("missing resolution");
        assert!(matches!(missing_req, JiraError::Validation { .. }));

        let transitioned = svc
            .execute_transition(
                session(&svc).await,
                &demo_tenant().site_id,
                &IssueKey::new("ARCH-124"),
                TransitionRequest {
                    transition_id: TransitionId::new("31"),
                    fields: std::collections::BTreeMap::from([(
                        "resolution".into(),
                        serde_json::json!({ "name": "Done" }),
                    )]),
                    comment_adf: None,
                },
            )
            .await
            .expect("transition ok");
        assert_eq!(transitioned.status.name, "Done");

        // FR-07 & FR-10: add comment and verify FTS5 content search finds it
        let comment = svc
            .add_comment(
                session(&svc).await,
                &transitioned,
                "Verified zero-copy flatbuffers serialization",
            )
            .await
            .expect("comment added");
        assert!(!comment.id.as_str().is_empty());

        let search_resp = svc
            .local_content_search("flatbuffers", &SearchFilter::default())
            .await
            .expect("fts search");
        assert_eq!(search_resp.hits.len(), 1);
        assert_eq!(search_resp.hits[0].issue_key.as_str(), "ARCH-124");

        // FR-12: offline reads work, offline writes are blocked and retain draft
        svc.set_offline(true).await;
        let offline_detail = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("cached offline read");
        assert_eq!(offline_detail.source, DataSource::LocalCache);

        let offline_comment = svc
            .add_comment(session(&svc).await, &transitioned, "Unsent offline comment")
            .await
            .expect_err("offline write blocked");
        assert!(matches!(offline_comment, JiraError::Offline { .. }));

        let detail_with_draft = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("detail with draft");
        assert!(
            detail_with_draft
                .drafts
                .iter()
                .any(|d| d.kind == DraftKind::Comment
                    && d.payload_json.contains("Unsent offline comment"))
        );

        // FR-15: purging the demo clears its local-only data, then reseeds the cache
        svc.sign_out_and_purge().await.expect("purge ok");
        let tenant = svc.active_tenant().await;
        assert!(
            svc.storage
                .list_drafts_for_issue(tenant, transitioned.id)
                .await
                .expect("drafts")
                .is_empty()
        );
        assert!(
            svc.list_recent_issues(10)
                .await
                .expect("recents")
                .is_empty()
        );
        let cov = svc.index_coverage().await.expect("coverage");
        assert!(cov.indexed_issues > 0);
    }

    // ---------------------------------------------------------------------
    // Helpers
    // ---------------------------------------------------------------------

    use crate::notifications::SourceQuery;
    use serde_json::{Value, json};
    use std::collections::BTreeSet;
    use std::time::Duration;
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    mod favourites_tests;
    mod issue_update_tests;
    mod keyed_fetch_tests;
    mod open_tabs_tests;
    mod query_list_tests;
    mod relatives_tests;
    mod seen_list_tests;
    mod status_tests;

    const LIVE_ACCOUNT: &str = "acc-live";
    const LIVE_KEY: &str = "ARCH-501";

    fn live_issue_json() -> Value {
        json!({
            "id": "50001",
            "key": LIVE_KEY,
            "fields": {
                "summary": "Live ticket",
                "project": { "id": "10001", "key": "ARCH" },
                "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "id": "10", "name": "Task", "subtask": false },
                "priority": { "id": "3", "name": "Medium" },
                "labels": []
            }
        })
    }

    async fn mount_live_handshake(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": LIVE_ACCOUNT,
                "displayName": "Live Developer"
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
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [live_issue_json()],
                "isLast": true
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(live_issue_json()))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "fields": {
                    "summary": { "name": "Summary", "required": true },
                    "description": { "name": "Description" },
                    "priority": {
                        "name": "Priority",
                        "allowedValues": [{ "name": "High" }, { "name": "Medium" }, { "name": "Low" }]
                    },
                    "labels": { "name": "Labels" },
                    "customfield_10050": { "name": "Team" },
                    "customfield_10051": { "name": "Story points" }
                }
            })))
            .mount(server)
            .await;
    }

    async fn demo_service() -> (
        WorkspaceService,
        SqliteStorage,
        Arc<InMemoryCredentialStore>,
    ) {
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        let svc = WorkspaceService::bootstrap(storage.clone(), creds.clone())
            .await
            .expect("bootstrap");
        (svc, storage, creds)
    }

    fn full_content_config() -> CacheConfig {
        CacheConfig {
            policy: CachePolicy::FullSelectedProjects,
            ..CacheConfig::default()
        }
    }

    /// Stores the demo site with `FullSelectedProjects` before bootstrap, as an install that
    /// chose it would have, so the seeded demo caches descriptions, comments and their
    /// search entries.
    async fn store_full_content_demo_site(storage: &SqliteStorage) {
        let mut site = WorkspaceService::demo_site(storage).await;
        site.cache_config = full_content_config();
        storage
            .upsert_account_site(site)
            .await
            .expect("full-content demo site");
    }

    /// A demo workspace whose stored cache policy is `FullSelectedProjects`.
    async fn full_content_demo_service() -> (
        WorkspaceService,
        SqliteStorage,
        Arc<InMemoryCredentialStore>,
    ) {
        let storage = SqliteStorage::open_in_memory().expect("db");
        store_full_content_demo_site(&storage).await;
        let creds = Arc::new(InMemoryCredentialStore::new());
        let svc = WorkspaceService::bootstrap(storage.clone(), creds.clone())
            .await
            .expect("bootstrap");
        (svc, storage, creds)
    }

    async fn connect_live(
        server: &MockServer,
    ) -> (
        WorkspaceService,
        SqliteStorage,
        Arc<InMemoryCredentialStore>,
        TenantKey,
    ) {
        connect_live_with(server, CachePolicy::default()).await
    }

    /// Boots a fresh demo workspace and connects it to `server` with `policy` picked for it.
    async fn connect_live_with(
        server: &MockServer,
        policy: CachePolicy,
    ) -> (
        WorkspaceService,
        SqliteStorage,
        Arc<InMemoryCredentialStore>,
        TenantKey,
    ) {
        let (svc, storage, creds) = demo_service().await;
        let snap = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("test-token"),
                Some(policy),
            )
            .await
            .expect("connect");
        let tenant = snap.site.tenant_key();
        (svc, storage, creds, tenant)
    }

    /// Loads the live baseline through the service so it is cached locally.
    async fn live_baseline(svc: &WorkspaceService) -> Issue {
        let page = svc
            .load_issues_by_jql("project = ARCH", None)
            .await
            .expect("live search");
        page.issues.into_iter().next().expect("one issue")
    }

    /// The site the mock Jira is connected as: its host, without the port.
    fn live_site() -> SiteId {
        SiteId::new("127.0.0.1")
    }

    fn live_site_record(uri: &str) -> AccountSite {
        AccountSite {
            account_id: AccountId::new(LIVE_ACCOUNT),
            site_id: SiteId::new("127.0.0.1"),
            display_name: "127.0.0.1".into(),
            base_url: uri.to_owned(),
            cloud_id: None,
            auth_mode: AuthMode::PersonalApiToken {
                email: "dev@example.com".into(),
            },
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        }
    }

    async fn request_count(server: &MockServer) -> usize {
        server.received_requests().await.unwrap_or_default().len()
    }

    /// Credential store whose OS backend is unavailable.
    struct UnavailableCredentialStore;

    impl CredentialStore for UnavailableCredentialStore {
        fn store(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
            _: &SecretToken,
        ) -> Result<(), JiraError> {
            Err(JiraError::Credential("secret service unavailable".into()))
        }
        fn load(
            &self,
            _: &TenantKey,
            _: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            Err(JiraError::Credential("secret service unavailable".into()))
        }
        fn delete(&self, _: &TenantKey, _: CredentialPurpose) -> Result<(), JiraError> {
            Err(JiraError::Credential("secret service unavailable".into()))
        }
    }

    // ---------------------------------------------------------------------
    // Bootstrap and restore
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn bootstrap_registers_seeded_demo_tenant() {
        let (svc, storage, _) = demo_service().await;
        let snap = svc.connection_snapshot().await;
        assert!(snap.is_demo);
        assert!(!snap.offline);
        assert_eq!(snap.site.site_id.as_str(), "demo-site");
        assert_eq!(snap.site.auth_mode, AuthMode::Demo);

        let sites = storage.list_account_sites().await.expect("sites");
        assert!(sites.iter().any(|s| s.site_id.as_str() == "demo-site"));
        assert_eq!(svc.list_saved_views().await.expect("views").len(), 3);
        assert!(svc.index_coverage().await.expect("coverage").indexed_issues > 0);

        // Re-bootstrapping the same database must not duplicate default views.
        let again = WorkspaceService::bootstrap(storage, Arc::new(InMemoryCredentialStore::new()))
            .await
            .expect("second bootstrap");
        assert_eq!(again.list_saved_views().await.expect("views").len(), 3);
    }

    #[tokio::test]
    async fn bootstrap_does_not_restore_live_site_without_credentials() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        storage
            .upsert_account_site(live_site_record(&server.uri()))
            .await
            .expect("seed site");

        let svc = WorkspaceService::bootstrap(storage, Arc::new(InMemoryCredentialStore::new()))
            .await
            .expect("bootstrap");
        assert!(matches!(
            svc.restore_saved_site().await,
            StartupOutcome::NothingToRestore
        ));
        assert!(svc.connection_snapshot().await.is_demo);
        server.verify().await;
    }

    #[tokio::test]
    async fn bootstrap_restores_live_site_when_credentials_exist() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let site = live_site_record(&server.uri());
        storage
            .upsert_account_site(site.clone())
            .await
            .expect("seed site");
        let creds = Arc::new(InMemoryCredentialStore::new());
        creds
            .store(
                &site.tenant_key(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("restored-token"),
            )
            .expect("seed credential");

        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");
        let StartupOutcome::Restored(restored) = svc.restore_saved_site().await else {
            panic!("the saved site should be restored online");
        };
        assert!(!restored.offline);
        let snap = svc.connection_snapshot().await;
        assert!(!snap.is_demo);
        assert!(!snap.offline);
        assert_eq!(snap.site.site_id.as_str(), "127.0.0.1");
        assert_eq!(snap.identity.display_name, "Live Developer");
    }

    #[tokio::test]
    async fn bootstrap_restores_oauth_site_through_the_api_gateway() {
        let gateway = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ex/jira/cloud-123/rest/api/3/myself"))
            .and(wiremock::matchers::header(
                "Authorization",
                "Bearer restored-access",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": LIVE_ACCOUNT,
                "displayName": "OAuth Developer"
            })))
            .expect(1)
            .mount(&gateway)
            .await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let site = AccountSite {
            cloud_id: Some("cloud-123".into()),
            auth_mode: AuthMode::OAuth3lo {
                cloud_id: "cloud-123".into(),
            },
            // The persisted site URL must not be used for OAuth requests.
            base_url: "https://example.atlassian.net".into(),
            ..live_site_record(&gateway.uri())
        };
        storage
            .upsert_account_site(site.clone())
            .await
            .expect("seed site");
        let creds = Arc::new(InMemoryCredentialStore::new());
        creds
            .store(
                &site.tenant_key(),
                CredentialPurpose::JiraOAuthAccess,
                &SecretToken::new("restored-access"),
            )
            .expect("seed credential");

        let svc = WorkspaceService::bootstrap_with_api_gateway(storage, creds, &gateway.uri())
            .await
            .expect("bootstrap");
        assert!(matches!(
            svc.restore_saved_site().await,
            StartupOutcome::Restored(_)
        ));
        let snap = svc.connection_snapshot().await;
        assert!(!snap.is_demo);
        assert_eq!(snap.identity.display_name, "OAuth Developer");
        assert!(matches!(snap.site.auth_mode, AuthMode::OAuth3lo { .. }));
        gateway.verify().await;
    }

    #[tokio::test]
    async fn bootstrap_stays_in_demo_when_restored_credentials_are_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let site = live_site_record(&server.uri());
        storage
            .upsert_account_site(site.clone())
            .await
            .expect("seed site");
        let creds = Arc::new(InMemoryCredentialStore::new());
        creds
            .store(
                &site.tenant_key(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("revoked-token"),
            )
            .expect("seed credential");

        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap still succeeds");
        let StartupOutcome::SignInRejected {
            site: rejected,
            error,
        } = svc.restore_saved_site().await
        else {
            panic!("a rejected sign-in should be reported, not hidden");
        };
        assert_eq!(rejected.tenant_key(), site.tenant_key());
        assert!(matches!(error, JiraError::Unauthorized(_)));
        assert!(svc.connection_snapshot().await.is_demo);
        server.verify().await;
    }

    // ---------------------------------------------------------------------
    // Startup restore (#23)
    // ---------------------------------------------------------------------

    /// Stores `site` and an API token for it, as a previous session would have.
    async fn save_site(
        storage: &SqliteStorage,
        creds: &InMemoryCredentialStore,
        site: &AccountSite,
    ) {
        storage
            .upsert_account_site(site.clone())
            .await
            .expect("seed site");
        creds
            .store(
                &site.tenant_key(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("saved-token"),
            )
            .expect("seed credential");
    }

    /// Answers `GET /myself` as `account`, named `name`, after `delay`.
    async fn mount_myself(server: &MockServer, account: &str, name: &str, delay: Duration) {
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "accountId": account, "displayName": name }))
                    .set_delay(delay),
            )
            .mount(server)
            .await;
    }

    /// An HTTP origin on which nothing listens, so requests to it fail to connect.
    fn unreachable_origin() -> String {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        format!("http://127.0.0.1:{port}")
    }

    fn unreachable() -> JiraError {
        JiraError::Transient {
            status: None,
            message: "connection refused".into(),
        }
    }

    fn cache(policy: CachePolicy, allow_offline_reads: bool) -> CacheConfig {
        CacheConfig {
            policy,
            allow_offline_reads,
            ..CacheConfig::default()
        }
    }

    #[test]
    fn startup_decision_follows_the_restore_and_the_cache_policy() {
        use StartupDecision::*;
        let offline_ok = cache(CachePolicy::MetadataOnly, true);
        let full = cache(CachePolicy::FullSelectedProjects, true);
        let no_offline = cache(CachePolicy::FullSelectedProjects, false);
        let disabled = cache(CachePolicy::Disabled, true);
        let refused = unreachable();
        let rate_limited = JiraError::RateLimited {
            retry_after_secs: Some(5),
        };
        let server_error = JiraError::Transient {
            status: Some(503),
            message: "unavailable".into(),
        };
        let unauthorized = JiraError::Unauthorized("expired".into());
        let forbidden = JiraError::Forbidden("revoked".into());
        let keyring = JiraError::Credential("locked".into());
        let not_found = JiraError::NotFound("site".into());
        let refused_request = JiraError::ClientError {
            status: 409,
            message: "conflict".into(),
        };
        let untrusted = JiraError::Tls("certificate".into());
        let unreadable = JiraError::UnreadableResponse("it is not valid JSON".into());

        let cases: [(Result<(), &JiraError>, &CacheConfig, StartupDecision); 16] = [
            (Ok(()), &offline_ok, Live),
            (Ok(()), &disabled, Live),
            (Err(&refused), &offline_ok, OfflineOnCachedSite),
            (Err(&refused), &full, OfflineOnCachedSite),
            (Err(&rate_limited), &offline_ok, OfflineOnCachedSite),
            (Err(&server_error), &offline_ok, OfflineOnCachedSite),
            (Err(&refused), &no_offline, Demo),
            (Err(&refused), &disabled, Demo),
            (Err(&unauthorized), &offline_ok, AuthProblem),
            (Err(&forbidden), &offline_ok, AuthProblem),
            (Err(&unauthorized), &no_offline, AuthProblem),
            (Err(&keyring), &offline_ok, Demo),
            (Err(&not_found), &offline_ok, Demo),
            (Err(&refused_request), &offline_ok, Demo),
            (Err(&untrusted), &offline_ok, Demo),
            (Err(&unreadable), &offline_ok, Demo),
        ];
        for (verified, config, expected) in cases {
            assert_eq!(
                startup_decision(verified, config),
                expected,
                "{verified:?} with {config:?}"
            );
        }
    }

    #[tokio::test]
    async fn bootstrap_returns_without_contacting_jira() {
        let server = MockServer::start().await;
        mount_myself(
            &server,
            LIVE_ACCOUNT,
            "Live Developer",
            Duration::from_secs(5),
        )
        .await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        let site = live_site_record(&server.uri());
        save_site(&storage, &creds, &site).await;

        let started = std::time::Instant::now();
        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");

        assert_eq!(
            request_count(&server).await,
            0,
            "bootstrap must not wait on Jira"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "bootstrap waited {:?}",
            started.elapsed()
        );
        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(
            svc.site_to_restore().map(AccountSite::tenant_key),
            Some(site.tenant_key())
        );
    }

    #[tokio::test]
    async fn bootstrap_without_a_saved_site_has_nothing_to_restore() {
        let (svc, _, _) = demo_service().await;
        assert!(svc.site_to_restore().is_none());
        assert!(matches!(
            svc.restore_saved_site().await,
            StartupOutcome::NothingToRestore
        ));
    }

    #[tokio::test]
    async fn unreachable_jira_starts_offline_on_the_cached_site() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, creds, tenant) = connect_live(&server).await;
        let connected = svc.connection_snapshot().await.site;
        drop(svc);
        // The site's address no longer answers, as with no network.
        storage
            .upsert_account_site(AccountSite {
                base_url: unreachable_origin(),
                ..connected
            })
            .await
            .expect("move the site");

        let restarted = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("restart");
        let outcome = restarted.restore_saved_site().await;
        let StartupOutcome::Offline { snapshot, error } = outcome else {
            panic!("an unreachable site with a usable cache should open offline: {outcome:?}");
        };
        assert!(error.is_retryable_read(), "{error:?}");
        assert!(snapshot.offline && !snapshot.is_demo);
        assert_eq!(snapshot.site.tenant_key(), tenant);
        assert_eq!(snapshot.identity.account_id.as_str(), LIVE_ACCOUNT);

        let session = restarted.connection_snapshot().await;
        assert!(session.offline && !session.is_demo);
        assert_eq!(session.site.tenant_key(), tenant);
        let (projects, source) = restarted
            .list_projects_with_source()
            .await
            .expect("cached projects");
        assert_eq!(source, DataSource::LocalCache);
        assert!(projects.iter().any(|p| p.key.as_str() == "ARCH"));
    }

    /// An `https://` origin whose listener answers in plaintext, so the TLS handshake fails.
    fn plaintext_tls_origin() -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // Read the client's greeting before answering and drain until it hangs up: a
                // socket closed with unread data is reset, and Windows then drops the reply
                // before the client reads it, so the client sees a reset, not a failed handshake.
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n");
                while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
            }
        });
        format!("https://{addr}")
    }

    /// A sign-in check answered with a page that is not Jira's, as from a captive portal or a
    /// proxy, is not an outage: something answered, so the cache does not stand in for Jira
    /// and the workspace stays in the demo, saying why (#145).
    #[tokio::test]
    async fn an_unreadable_sign_in_answer_is_reported_not_replaced_by_the_cache() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, creds, _) = connect_live(&server).await;
        drop(svc);
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<html><body>Sign in to the network</body></html>"),
            )
            .mount(&server)
            .await;

        let restarted = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("restart");
        let outcome = restarted.restore_saved_site().await;
        let StartupOutcome::Unavailable { error, .. } = &outcome else {
            panic!("an unreadable answer should be reported, not open the cache: {outcome:?}");
        };
        assert!(!error.is_retryable_read(), "{error:?}");
        assert!(restarted.connection_snapshot().await.is_demo);
    }

    #[tokio::test]
    async fn tls_failure_is_reported_not_replaced_by_the_cache() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, creds, _) = connect_live(&server).await;
        let connected = svc.connection_snapshot().await.site;
        drop(svc);
        // The site now presents something that is not a trusted TLS server, as behind an
        // intercepting proxy: this is not an outage, so the cache must not stand in for Jira.
        storage
            .upsert_account_site(AccountSite {
                base_url: plaintext_tls_origin(),
                ..connected
            })
            .await
            .expect("move the site");

        let restarted = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("restart");
        let outcome = restarted.restore_saved_site().await;
        assert!(
            matches!(
                outcome,
                StartupOutcome::Unavailable {
                    error: JiraError::Tls(_),
                    ..
                }
            ),
            "{outcome:?}"
        );
        assert!(restarted.connection_snapshot().await.is_demo);
    }

    #[tokio::test]
    async fn unreachable_jira_without_offline_reads_stays_in_the_demo_and_says_why() {
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        let site = AccountSite {
            cache_config: cache(CachePolicy::FullSelectedProjects, false),
            ..live_site_record(&unreachable_origin())
        };
        save_site(&storage, &creds, &site).await;

        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");
        let StartupOutcome::Unavailable {
            site: unavailable,
            error,
        } = svc.restore_saved_site().await
        else {
            panic!("the failure should be reported");
        };
        assert_eq!(unavailable.tenant_key(), site.tenant_key());
        assert!(error.is_retryable_read(), "{error:?}");
        assert!(svc.connection_snapshot().await.is_demo);
    }

    #[tokio::test]
    async fn forbidden_sign_in_is_reported_not_replaced_by_the_cache() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        save_site(&storage, &creds, &live_site_record(&server.uri())).await;

        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");
        let outcome = svc.restore_saved_site().await;
        assert!(
            matches!(
                outcome,
                StartupOutcome::SignInRejected {
                    error: JiraError::Forbidden(_),
                    ..
                }
            ),
            "{outcome:?}"
        );
        let session = svc.connection_snapshot().await;
        assert!(session.is_demo && !session.offline);
        server.verify().await;
    }

    #[tokio::test]
    async fn an_unavailable_keyring_at_startup_stays_in_the_demo_and_says_why() {
        let storage = SqliteStorage::open_in_memory().expect("db");
        storage
            .upsert_account_site(live_site_record(&unreachable_origin()))
            .await
            .expect("seed site");
        let svc = WorkspaceService::bootstrap(storage, Arc::new(UnavailableCredentialStore))
            .await
            .expect("bootstrap");
        let outcome = svc.restore_saved_site().await;
        assert!(
            matches!(
                outcome,
                StartupOutcome::Unavailable {
                    error: JiraError::Credential(_),
                    ..
                }
            ),
            "{outcome:?}"
        );
        assert!(svc.connection_snapshot().await.is_demo);
    }

    #[tokio::test]
    async fn a_restore_slower_than_its_limit_starts_offline() {
        let server = MockServer::start().await;
        mount_myself(
            &server,
            LIVE_ACCOUNT,
            "Live Developer",
            Duration::from_secs(10),
        )
        .await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        save_site(&storage, &creds, &live_site_record(&server.uri())).await;
        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");

        let started = std::time::Instant::now();
        let outcome = svc
            .restore_saved_site_within(Duration::from_millis(300))
            .await;

        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the restore ran for {:?}",
            started.elapsed()
        );
        assert!(
            matches!(outcome, StartupOutcome::Offline { .. }),
            "{outcome:?}"
        );
        assert!(svc.connection_snapshot().await.offline);
    }

    #[tokio::test]
    async fn the_most_recently_used_site_is_restored() {
        let older = MockServer::start().await;
        let recent = MockServer::start().await;
        mount_myself(&older, "acc-older", "Older Site User", Duration::ZERO).await;
        mount_myself(&recent, "acc-recent", "Recent Site User", Duration::ZERO).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        // The recently used site was created first, so restoring the oldest would pick it too;
        // the other site was created later, so ordering by creation alone would pick that one.
        let recent_site = AccountSite {
            account_id: AccountId::new("acc-recent"),
            created_at: Utc::now() - chrono::Duration::days(30),
            ..live_site_record(&recent.uri())
        };
        let older_site = AccountSite {
            account_id: AccountId::new("acc-older"),
            created_at: Utc::now() - chrono::Duration::days(1),
            ..live_site_record(&older.uri())
        };
        save_site(&storage, &creds, &recent_site).await;
        save_site(&storage, &creds, &older_site).await;
        storage
            .mark_site_used(
                older_site.tenant_key(),
                Utc::now() - chrono::Duration::hours(2),
            )
            .await
            .expect("mark used");
        storage
            .mark_site_used(
                recent_site.tenant_key(),
                Utc::now() - chrono::Duration::hours(1),
            )
            .await
            .expect("mark used");

        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");
        let StartupOutcome::Restored(snap) = svc.restore_saved_site().await else {
            panic!("the most recently used site should be restored");
        };
        assert_eq!(snap.identity.display_name, "Recent Site User");
        assert_eq!(request_count(&older).await, 0);
    }

    #[tokio::test]
    async fn connecting_makes_a_site_the_most_recently_used() {
        let first = MockServer::start().await;
        let second = MockServer::start().await;
        mount_myself(&first, "acc-first", "First User", Duration::ZERO).await;
        mount_myself(&second, "acc-second", "Second User", Duration::ZERO).await;
        let (svc, storage, creds) = demo_service().await;
        connect_to(&svc, &first).await;
        connect_to(&svc, &second).await;
        // Reconnecting keeps the site's creation time, so only its use moves it up.
        connect_to(&svc, &first).await;
        drop(svc);

        let restarted = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("restart");
        let StartupOutcome::Restored(snap) = restarted.restore_saved_site().await else {
            panic!("the last connected site should be restored");
        };
        assert_eq!(snap.identity.display_name, "First User");
    }

    #[tokio::test]
    async fn restoring_makes_a_site_the_most_recently_used() {
        let restored = MockServer::start().await;
        mount_myself(&restored, "acc-restored", "Restored User", Duration::ZERO).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        let site = AccountSite {
            account_id: AccountId::new("acc-restored"),
            created_at: Utc::now() - chrono::Duration::days(30),
            ..live_site_record(&restored.uri())
        };
        save_site(&storage, &creds, &site).await;
        let other = AccountSite {
            account_id: AccountId::new("acc-other"),
            created_at: Utc::now() - chrono::Duration::days(1),
            ..live_site_record(&unreachable_origin())
        };
        save_site(&storage, &creds, &other).await;
        storage
            .mark_site_used(site.tenant_key(), Utc::now() - chrono::Duration::hours(2))
            .await
            .expect("mark used");

        let svc = WorkspaceService::bootstrap(storage.clone(), creds)
            .await
            .expect("bootstrap");
        assert!(matches!(
            svc.restore_saved_site().await,
            StartupOutcome::Restored(_)
        ));

        // Used after the restored site's previous use, but before the restore.
        storage
            .mark_site_used(other.tenant_key(), Utc::now() - chrono::Duration::hours(1))
            .await
            .expect("mark used");
        assert_eq!(
            storage.sites_by_last_use().await.expect("sites")[0].tenant_key(),
            site.tenant_key()
        );
    }

    /// A file database, so a second connection can damage it as something outside the app
    /// would.
    fn file_storage(dir: &tempfile::TempDir) -> (SqliteStorage, std::path::PathBuf) {
        let path = dir.path().join("cache.db");
        (
            SqliteStorage::open_file(&path, &rusty_jira_storage::test_database_key()).expect("db"),
            path,
        )
    }

    fn corrupt_stored_time(path: &std::path::Path, sql: &str) {
        let conn = rusqlite::Connection::open(path).expect("second connection");
        let key = rusty_jira_storage::test_database_key().to_hex();
        conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", key.as_str()))
            .expect("apply the key");
        conn.execute(sql, []).expect("corrupt a stored time");
    }

    #[tokio::test]
    async fn a_saved_site_with_a_corrupt_time_neither_stops_start_up_nor_is_restored_first() {
        for column in ["last_used_at", "created_at"] {
            let healthy_server = MockServer::start().await;
            let damaged_server = MockServer::start().await;
            mount_myself(
                &healthy_server,
                "acc-healthy",
                "Healthy User",
                Duration::ZERO,
            )
            .await;
            mount_myself(
                &damaged_server,
                "acc-damaged",
                "Damaged User",
                Duration::ZERO,
            )
            .await;
            let dir = tempfile::tempdir().expect("tempdir");
            let (storage, path) = file_storage(&dir);
            let creds = Arc::new(InMemoryCredentialStore::new());
            // The damaged site is newer and was used more recently, so it would come first.
            let healthy = AccountSite {
                account_id: AccountId::new("acc-healthy"),
                created_at: Utc::now() - chrono::Duration::days(30),
                ..live_site_record(&healthy_server.uri())
            };
            let damaged = AccountSite {
                account_id: AccountId::new("acc-damaged"),
                created_at: Utc::now() - chrono::Duration::days(1),
                ..live_site_record(&damaged_server.uri())
            };
            for (site, hours) in [(&healthy, 2), (&damaged, 1)] {
                save_site(&storage, &creds, site).await;
                storage
                    .mark_site_used(
                        site.tenant_key(),
                        Utc::now() - chrono::Duration::hours(hours),
                    )
                    .await
                    .expect("mark used");
            }
            corrupt_stored_time(
                &path,
                &format!(
                    "UPDATE accounts_sites SET {column} = 'not-a-time' \
                     WHERE account_id = 'acc-damaged'"
                ),
            );

            let svc = WorkspaceService::bootstrap(storage, creds)
                .await
                .unwrap_or_else(|e| panic!("{column}: a damaged site stops start-up: {e:?}"));
            assert!(svc.connection_snapshot().await.is_demo, "{column}");
            let StartupOutcome::Restored(snap) = svc.restore_saved_site().await else {
                panic!("{column}: the healthy site should be restored");
            };
            assert_eq!(snap.identity.display_name, "Healthy User", "{column}");
            assert_eq!(request_count(&damaged_server).await, 0, "{column}");
        }
    }

    #[tokio::test]
    async fn reconnecting_to_a_site_with_a_corrupt_time_keeps_its_cache_policy() {
        let server = MockServer::start().await;
        mount_myself(&server, LIVE_ACCOUNT, "Live User", Duration::ZERO).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, path) = file_storage(&dir);
        let creds = Arc::new(InMemoryCredentialStore::new());
        let svc = WorkspaceService::bootstrap(storage.clone(), creds)
            .await
            .expect("bootstrap");
        storage
            .upsert_account_site(AccountSite {
                cache_config: full_content_config(),
                ..live_site_record(&server.uri())
            })
            .await
            .expect("stored site");
        corrupt_stored_time(
            &path,
            "UPDATE accounts_sites SET created_at = 'not-a-time', last_used_at = 'not-a-time' \
             WHERE account_id = 'acc-live'",
        );

        let snap = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("test-token"),
                None,
            )
            .await
            .expect("a damaged time on the stored site does not stop connecting");
        assert_eq!(
            snap.site.cache_config.policy,
            CachePolicy::FullSelectedProjects,
            "the stored site is still found, so its cache policy carries over"
        );
    }

    #[tokio::test]
    async fn a_demo_saved_view_with_a_corrupt_time_does_not_stop_start_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, path) = file_storage(&dir);
        let creds = Arc::new(InMemoryCredentialStore::new());
        drop(
            WorkspaceService::bootstrap(storage.clone(), creds.clone())
                .await
                .expect("first start"),
        );
        corrupt_stored_time(&path, "UPDATE saved_views SET created_at = 'not-a-time'");

        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("a damaged saved view does not stop start-up");
        assert_eq!(svc.list_saved_views().await.expect("views").len(), 3);
    }

    /// Starts restoring the saved site on another task, and waits until its `/myself` request
    /// has reached `server`.
    async fn restore_in_background(
        svc: &WorkspaceService,
        server: &MockServer,
    ) -> tokio::task::JoinHandle<StartupOutcome> {
        let restoring = svc.clone();
        let handle = tokio::spawn(async move { restoring.restore_saved_site().await });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while request_count(server).await == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the restore never started"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        handle
    }

    #[tokio::test]
    async fn choosing_the_demo_while_restoring_wins() {
        let server = MockServer::start().await;
        mount_myself(
            &server,
            LIVE_ACCOUNT,
            "Live Developer",
            Duration::from_millis(500),
        )
        .await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        save_site(&storage, &creds, &live_site_record(&server.uri())).await;
        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");

        let restoring = restore_in_background(&svc, &server).await;
        svc.switch_to_demo().await.expect("switch to demo");
        let outcome = restoring.await.expect("restore task");

        assert!(matches!(outcome, StartupOutcome::Superseded), "{outcome:?}");
        let session = svc.connection_snapshot().await;
        assert!(session.is_demo && !session.offline);
    }

    #[tokio::test]
    async fn connecting_to_another_site_while_restoring_wins() {
        let saved = MockServer::start().await;
        mount_myself(
            &saved,
            "acc-saved",
            "Saved User",
            Duration::from_millis(500),
        )
        .await;
        let other = MockServer::start().await;
        mount_live_handshake(&other).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(InMemoryCredentialStore::new());
        save_site(
            &storage,
            &creds,
            &AccountSite {
                account_id: AccountId::new("acc-saved"),
                ..live_site_record(&saved.uri())
            },
        )
        .await;
        let svc = WorkspaceService::bootstrap(storage, creds)
            .await
            .expect("bootstrap");

        let restoring = restore_in_background(&svc, &saved).await;
        connect_to(&svc, &other).await;
        let outcome = restoring.await.expect("restore task");

        assert!(matches!(outcome, StartupOutcome::Superseded), "{outcome:?}");
        let session = svc.connection_snapshot().await;
        assert_eq!(session.site.base_url, other.uri());
        assert_eq!(session.identity.display_name, "Live Developer");
    }

    // ---------------------------------------------------------------------
    // Start-up and site calls wait for storage without holding a thread (ADR-011)
    //
    // `#[tokio::test]` runs each test on a runtime with one thread, so a storage call that
    // blocked it would stop every other task, the test's included, until the held storage
    // gave up waiting.
    // ---------------------------------------------------------------------

    /// How long held storage waits for the test to release it before giving up, so a call
    /// that blocks the runtime's only thread fails the test rather than hanging it.
    const HANG_GUARD: Duration = Duration::from_secs(10);

    /// How many read connections a storage has (ADR-011).
    const READERS: usize = 4;

    /// A point that held storage calls wait at until the test opens it.
    struct StorageGate {
        open: std::sync::Mutex<bool>,
        opened: std::sync::Condvar,
        arrived: tokio::sync::watch::Sender<usize>,
        gave_up: std::sync::atomic::AtomicBool,
    }

    impl StorageGate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                open: std::sync::Mutex::new(false),
                opened: std::sync::Condvar::new(),
                arrived: tokio::sync::watch::Sender::new(0),
                gave_up: std::sync::atomic::AtomicBool::new(false),
            })
        }

        /// Arrives, then waits until the gate opens or the hang guard runs out.
        fn pass(&self) {
            self.arrived.send_modify(|n| *n += 1);
            let open = self.open.lock().expect("gate");
            let (_open, waited) = self
                .opened
                .wait_timeout_while(open, HANG_GUARD, |open| !*open)
                .expect("gate");
            if waited.timed_out() {
                self.gave_up
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }

        fn open(&self) {
            *self.open.lock().expect("gate") = true;
            self.opened.notify_all();
        }
    }

    /// Storage work held at a gate, through the storage's public async entry points.
    struct HeldStorage {
        gate: Arc<StorageGate>,
        held: Vec<tokio::task::JoinHandle<Result<(), JiraError>>>,
    }

    impl HeldStorage {
        /// Holds every read connection of `storage`.
        async fn readers(storage: &SqliteStorage) -> Self {
            Self::hold(READERS, |gate| Self::read_at(storage, gate)).await
        }

        /// Starts holding every read connection of `storage`, and returns once all but one
        /// are held. The last waits in line for a reader, so it takes the next one given
        /// back, ahead of any read that asks later.
        async fn readers_but_one(storage: &SqliteStorage) -> Self {
            let held = Self::start(READERS, |gate| Self::read_at(storage, gate));
            held.arrived(READERS - 1).await;
            held
        }

        /// Waits until all the work `self` started is held.
        async fn all_held(self) -> Self {
            self.arrived(self.held.len()).await;
            self
        }

        /// A read of `storage` that waits at `gate`.
        fn read_at(
            storage: &SqliteStorage,
            gate: Arc<StorageGate>,
        ) -> tokio::task::JoinHandle<Result<(), JiraError>> {
            let storage = storage.clone();
            tokio::spawn(async move {
                storage
                    .read(move |_| {
                        gate.pass();
                        Ok(())
                    })
                    .await
            })
        }

        /// Holds the writer of `storage`.
        async fn writer(storage: &SqliteStorage) -> Self {
            Self::hold(1, |gate| {
                let storage = storage.clone();
                tokio::spawn(async move {
                    storage
                        .write(move |_| {
                            gate.pass();
                            Ok(())
                        })
                        .await
                })
            })
            .await
        }

        async fn hold(
            count: usize,
            start: impl Fn(Arc<StorageGate>) -> tokio::task::JoinHandle<Result<(), JiraError>>,
        ) -> Self {
            let held = Self::start(count, start);
            held.arrived(count).await;
            held
        }

        /// Starts `count` pieces of storage work that wait at one gate.
        fn start(
            count: usize,
            start: impl Fn(Arc<StorageGate>) -> tokio::task::JoinHandle<Result<(), JiraError>>,
        ) -> Self {
            let gate = StorageGate::new();
            let held = (0..count).map(|_| start(Arc::clone(&gate))).collect();
            Self { gate, held }
        }

        /// Waits until `count` of the pieces of work have reached the gate.
        async fn arrived(&self, count: usize) {
            let mut arrived = self.gate.arrived.subscribe();
            tokio::time::timeout(HANG_GUARD, arrived.wait_for(|n| *n >= count))
                .await
                .expect("the storage is held")
                .expect("gate");
        }

        /// Opens the gate and waits for the held work to end. Fails if it gave up waiting,
        /// which means something held the runtime's only thread until then.
        async fn release(self) {
            self.gate.open();
            for held in self.held {
                held.await.expect("held task").expect("held storage call");
            }
            assert!(
                !self.gate.gave_up.load(std::sync::atomic::Ordering::SeqCst),
                "a storage call held the runtime's only thread until the held storage gave up"
            );
        }
    }

    /// Polls `future` once.
    async fn poll_once<F: std::future::Future + Unpin>(
        future: &mut F,
    ) -> std::task::Poll<F::Output> {
        std::future::poll_fn(|cx| std::task::Poll::Ready(std::pin::Pin::new(&mut *future).poll(cx)))
            .await
    }

    /// Asserts that another task runs to its end within the hang guard.
    async fn assert_other_tasks_run() {
        let other = tokio::time::timeout(HANG_GUARD, tokio::spawn(async { 8 }))
            .await
            .expect("another task runs while the call waits for storage");
        assert_eq!(other.expect("other task"), 8);
    }

    /// Asserts that `call`, which needs the storage `held` holds, waits for it without
    /// holding the runtime's only thread, and finishes once the storage is released.
    async fn waits_for_held_storage<F: std::future::Future + Unpin>(
        held: HeldStorage,
        mut call: F,
    ) -> F::Output {
        assert!(
            poll_once(&mut call).await.is_pending(),
            "the call waits for the held storage"
        );
        assert_other_tasks_run().await;
        held.release().await;
        tokio::time::timeout(HANG_GUARD, call)
            .await
            .expect("the call finishes once the storage is released")
    }

    #[tokio::test]
    async fn bootstrap_waits_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, _) = file_storage(&dir);
        let held = HeldStorage::readers(&storage).await;

        let booted = waits_for_held_storage(
            held,
            Box::pin(WorkspaceService::bootstrap(
                storage.clone(),
                Arc::new(InMemoryCredentialStore::new()),
            )),
        )
        .await
        .expect("bootstrap");
        assert!(booted.connection_snapshot().await.is_demo);
    }

    #[tokio::test]
    async fn switching_to_the_demo_waits_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, _) = file_storage(&dir);
        let svc =
            WorkspaceService::bootstrap(storage.clone(), Arc::new(InMemoryCredentialStore::new()))
                .await
                .expect("bootstrap");
        let held = HeldStorage::readers(&storage).await;

        let snap = waits_for_held_storage(held, Box::pin(svc.switch_to_demo()))
            .await
            .expect("switch to the demo");
        assert!(snap.is_demo);
    }

    #[tokio::test]
    async fn restoring_waits_for_a_held_write_without_holding_the_thread() {
        let server = MockServer::start().await;
        mount_myself(&server, LIVE_ACCOUNT, "Live Developer", Duration::ZERO).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, _) = file_storage(&dir);
        let creds = Arc::new(InMemoryCredentialStore::new());
        let site = live_site_record(&server.uri());
        save_site(&storage, &creds, &site).await;
        let svc = WorkspaceService::bootstrap(storage.clone(), creds)
            .await
            .expect("bootstrap");
        let held = HeldStorage::writer(&storage).await;

        let restoring = tokio::spawn({
            let svc = svc.clone();
            async move { svc.restore_saved_site().await }
        });
        // The session moves to the saved site just before the restore records its use.
        tokio::time::timeout(HANG_GUARD, async {
            while svc.connection_snapshot().await.is_demo {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the restore opens the saved site");
        assert!(
            !restoring.is_finished(),
            "the restore waits for the held writer to record the site's use"
        );
        assert_other_tasks_run().await;
        held.release().await;

        let outcome = tokio::time::timeout(HANG_GUARD, restoring)
            .await
            .expect("the restore finishes once the writer is released")
            .expect("restore task");
        assert!(
            matches!(outcome, StartupOutcome::Restored(_)),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn changing_the_cache_settings_waits_for_a_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, _) = file_storage(&dir);
        let svc =
            WorkspaceService::bootstrap(storage.clone(), Arc::new(InMemoryCredentialStore::new()))
                .await
                .expect("bootstrap");
        let mut config = svc.connection_snapshot().await.site.cache_config;
        config.allow_offline_reads = !config.allow_offline_reads;
        let held = HeldStorage::writer(&storage).await;

        waits_for_held_storage(held, Box::pin(svc.update_cache_config(config.clone())))
            .await
            .expect("update the cache settings");
        assert_eq!(svc.connection_snapshot().await.site.cache_config, config);
    }

    /// The last view is stored for the session it was opened in, with the project key kept
    /// in step for a project's view; a view opened before the site changed is not stored for
    /// the site now active (#6).
    #[tokio::test]
    async fn the_last_view_is_stored_only_for_its_own_session() {
        use rusty_jira_domain::{LastView, ProjectScreen};
        let (svc, _, _) = demo_service().await;
        let session = svc.connection_snapshot().await.session;
        let hierarchy = LastView::Project {
            key: ProjectKey::new("PLAT"),
            screen: ProjectScreen::Hierarchy,
        };
        svc.save_last_view(session, hierarchy.clone())
            .await
            .expect("store the last view");
        let stored = svc.load_preferences().await.expect("preferences");
        assert_eq!(stored.last_view, Some(hierarchy.clone()));
        assert_eq!(stored.selected_project_key, Some(ProjectKey::new("PLAT")));

        // My Work keeps the project the sidebar last showed.
        svc.save_last_view(session, LastView::MyWork)
            .await
            .expect("store My Work");
        let stored = svc.load_preferences().await.expect("preferences");
        assert_eq!(stored.last_view, Some(LastView::MyWork));
        assert_eq!(stored.selected_project_key, Some(ProjectKey::new("PLAT")));

        let mut earlier = session;
        earlier.0 = earlier.0.wrapping_sub(1);
        svc.save_last_view(earlier, hierarchy)
            .await
            .expect("a stale view is ignored, not an error");
        assert_eq!(
            svc.load_preferences().await.expect("preferences").last_view,
            Some(LastView::MyWork)
        );
    }

    /// The issue lists' sort settings and remembered sorts are stored together, and only for
    /// the session they were chosen in (#4).
    #[tokio::test]
    async fn list_sorts_are_stored_only_for_their_own_session() {
        let (svc, _, _) = demo_service().await;
        let session = svc.connection_snapshot().await.session;
        let settings = rusty_jira_domain::ListSortSettings {
            remember: rusty_jira_domain::RememberListSort::OneForAllLists,
            ..rusty_jira_domain::ListSortSettings::default()
        };
        let sorts = rusty_jira_domain::RememberedListSorts {
            all_lists: Some((SortField::Status, SortDirection::Desc)),
            ..rusty_jira_domain::RememberedListSorts::default()
        };
        svc.save_list_sorts(session, settings, sorts.clone())
            .await
            .expect("store the sorts");
        let stored = svc.load_preferences().await.expect("preferences");
        assert_eq!(
            (stored.list_sort, stored.list_sorts.clone()),
            (settings, sorts.clone())
        );

        let mut earlier = session;
        earlier.0 = earlier.0.wrapping_sub(1);
        svc.save_list_sorts(
            earlier,
            rusty_jira_domain::ListSortSettings::default(),
            rusty_jira_domain::RememberedListSorts::default(),
        )
        .await
        .expect("sorts from another site are ignored, not an error");
        let stored = svc.load_preferences().await.expect("preferences");
        assert_eq!((stored.list_sort, stored.list_sorts), (settings, sorts));
    }

    #[tokio::test]
    async fn preferences_wait_for_held_storage_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, _) = file_storage(&dir);
        let svc =
            WorkspaceService::bootstrap(storage.clone(), Arc::new(InMemoryCredentialStore::new()))
                .await
                .expect("bootstrap");
        let mut prefs = svc.load_preferences().await.expect("preferences");
        prefs.sidebar_collapsed = !prefs.sidebar_collapsed;

        let held = HeldStorage::writer(&storage).await;
        waits_for_held_storage(held, Box::pin(svc.save_preferences(&prefs)))
            .await
            .expect("save the preferences");
        let held = HeldStorage::readers(&storage).await;
        let loaded = waits_for_held_storage(held, Box::pin(svc.load_preferences()))
            .await
            .expect("load the preferences");
        assert_eq!(loaded, prefs);
    }

    // ---------------------------------------------------------------------
    // Project and list calls wait for storage without holding a thread (ADR-011)
    // ---------------------------------------------------------------------

    /// The demo workspace on a temporary-file database, whose reads and writes can overlap.
    async fn file_demo_service(dir: &tempfile::TempDir) -> (WorkspaceService, SqliteStorage) {
        let (storage, _) = file_storage(dir);
        let svc =
            WorkspaceService::bootstrap(storage.clone(), Arc::new(InMemoryCredentialStore::new()))
                .await
                .expect("bootstrap");
        (svc, storage)
    }

    fn arch() -> ProjectKey {
        ProjectKey::new("ARCH")
    }

    #[tokio::test]
    async fn the_cached_project_list_waits_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        svc.set_offline(true).await;
        let held = HeldStorage::readers(&storage).await;

        let (projects, source) =
            waits_for_held_storage(held, Box::pin(svc.list_projects_with_source()))
                .await
                .expect("projects");
        assert!(projects.iter().any(|p| p.key == arch()));
        assert_eq!(source, DataSource::LocalCache);
    }

    #[tokio::test]
    async fn marking_a_project_favourite_waits_for_a_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let now = session(&svc).await;
        let held = HeldStorage::writer(&storage).await;

        waits_for_held_storage(
            held,
            Box::pin(svc.toggle_project_favourite(now, &arch(), true)),
        )
        .await
        .expect("mark the project favourite");
        svc.set_offline(true).await;
        let projects = svc.list_projects().await.expect("projects");
        assert!(projects.iter().any(|p| p.key == arch() && p.is_favourite));
    }

    #[tokio::test]
    async fn a_cached_issue_list_waits_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        svc.set_offline(true).await;
        let held = HeldStorage::readers(&storage).await;

        let page = waits_for_held_storage(
            held,
            Box::pin(svc.load_project_issues(
                &arch(),
                None,
                false,
                (SortField::Updated, SortDirection::Desc),
                None,
            )),
        )
        .await
        .expect("cached issues");
        assert!(!page.issues.is_empty());
        assert_eq!(page.source, DataSource::LocalCache);
    }

    #[tokio::test]
    async fn caching_a_loaded_issue_list_waits_for_a_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let held = HeldStorage::writer(&storage).await;

        let page = waits_for_held_storage(
            held,
            Box::pin(svc.load_project_issues(
                &arch(),
                None,
                false,
                (SortField::Updated, SortDirection::Desc),
                None,
            )),
        )
        .await
        .expect("issues");
        assert!(!page.issues.is_empty());
    }

    #[tokio::test]
    async fn cached_releases_and_hierarchy_wait_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        svc.set_offline(true).await;

        let held = HeldStorage::readers(&storage).await;
        let (versions, releases) =
            waits_for_held_storage(held, Box::pin(svc.load_project_releases(&arch())))
                .await
                .expect("cached releases");
        assert!(versions.is_empty());
        assert!(!releases.issues.is_empty());

        let held = HeldStorage::readers(&storage).await;
        let hierarchy = waits_for_held_storage(held, Box::pin(svc.load_project_hierarchy(&arch())))
            .await
            .expect("cached hierarchy");
        assert!(!hierarchy.issues.is_empty());
    }

    #[tokio::test]
    async fn caching_a_project_snapshot_waits_for_a_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let held = HeldStorage::writer(&storage).await;

        let hierarchy = waits_for_held_storage(held, Box::pin(svc.load_project_hierarchy(&arch())))
            .await
            .expect("hierarchy");
        assert!(hierarchy.complete);
        assert!(!hierarchy.issues.is_empty());
    }

    #[tokio::test]
    async fn saved_views_wait_for_held_storage_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;

        let held = HeldStorage::writer(&storage).await;
        let view = waits_for_held_storage(
            held,
            Box::pin(svc.save_view("Mine", "assignee = currentUser()", None)),
        )
        .await
        .expect("save a view");

        let held = HeldStorage::readers(&storage).await;
        let views = waits_for_held_storage(held, Box::pin(svc.list_saved_views()))
            .await
            .expect("list the views");
        assert!(views.iter().any(|v| v.id == view.id));

        let held = HeldStorage::writer(&storage).await;
        waits_for_held_storage(held, Box::pin(svc.delete_saved_view(&view.id)))
            .await
            .expect("delete the view");
        let views = svc.list_saved_views().await.expect("list the views");
        assert!(!views.iter().any(|v| v.id == view.id));
    }

    #[tokio::test]
    async fn recent_issues_wait_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        svc.load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("open an issue");
        let held = HeldStorage::readers(&storage).await;

        let recents = waits_for_held_storage(held, Box::pin(svc.list_recent_issues(15)))
            .await
            .expect("recent issues");
        assert!(
            recents
                .iter()
                .any(|r| r.issue_key == IssueKey::new("ARCH-124"))
        );
    }

    #[tokio::test]
    async fn favourites_wait_for_held_storage_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let key = IssueKey::new("ARCH-124");
        let now = session(&svc).await;

        let held = HeldStorage::writer(&storage).await;
        waits_for_held_storage(held, Box::pin(svc.set_issue_favourite(now, &key, true)))
            .await
            .expect("mark the issue favourite");

        let held = HeldStorage::readers(&storage).await;
        let favourites = waits_for_held_storage(held, Box::pin(svc.list_favourite_issues()))
            .await
            .expect("favourite issues");
        assert_eq!(
            favourites.first(),
            Some(&key),
            "marked last, so listed first"
        );
    }

    #[tokio::test]
    async fn issues_listed_by_key_wait_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let key = IssueKey::new("ARCH-124");
        let held = HeldStorage::readers(&storage).await;

        let page = waits_for_held_storage(
            held,
            Box::pin(svc.load_issues_by_keys(std::slice::from_ref(&key))),
        )
        .await
        .expect("issues by key");
        assert_eq!(
            page.issues.iter().map(|i| &i.key).collect::<Vec<_>>(),
            vec![&key]
        );
        assert_eq!(page.source, DataSource::LocalCache);
    }

    // ---------------------------------------------------------------------
    // Issue detail, comment and draft calls wait for storage without holding a thread
    // (ADR-011)
    //
    // An operation that makes several storage calls is held at each in turn. The demo
    // gateway answers at once, so the call goes straight from one storage call to the next.
    // ---------------------------------------------------------------------

    /// Asserts that `call`, which needs the storage `held` holds, waits for it without
    /// holding the runtime's only thread, then releases it and leaves `call` to go on.
    async fn passes_held_storage<F: std::future::Future + Unpin>(held: HeldStorage, call: &mut F) {
        assert!(
            poll_once(call).await.is_pending(),
            "the call waits for the held storage"
        );
        assert_other_tasks_run().await;
        held.release().await;
    }

    /// Waits until every write queued so far has run, as writes run in the order queued.
    async fn queued_writes_done(storage: &SqliteStorage) {
        tokio::time::timeout(HANG_GUARD, storage.write(|_| Ok(())))
            .await
            .expect("the queued writes run")
            .expect("barrier write");
    }

    /// Lets the read `call` was waiting for run to its end, and returns once every reader is
    /// held again, which can only happen after that read has given its reader back. The
    /// last reader is taken in line before the call's read runs, so a read the call makes
    /// next waits behind it.
    async fn read_ended<F: std::future::Future + Unpin>(
        storage: &SqliteStorage,
        call: &mut F,
    ) -> HeldStorage {
        let held = HeldStorage::readers_but_one(storage).await;
        assert!(
            poll_once(call).await.is_pending(),
            "the call's read runs off the runtime's thread"
        );
        held.all_held().await
    }

    #[tokio::test]
    async fn opening_an_issue_waits_for_each_held_storage_call_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let key = IssueKey::new("ARCH-124");
        let mut opening = Box::pin(svc.load_issue_detail(&key));

        // Caching the issue, recording it as recent, and replacing its cached comments.
        for _ in 0..3 {
            passes_held_storage(HeldStorage::writer(&storage).await, &mut opening).await;
        }
        queued_writes_done(&storage).await;
        // Reading its drafts.
        let detail = waits_for_held_storage(HeldStorage::readers(&storage).await, opening)
            .await
            .expect("issue detail");

        assert_eq!(detail.issue.key, key);
        assert!(detail.comments_complete);
        let recents = svc.list_recent_issues(15).await.expect("recent issues");
        assert!(recents.iter().any(|r| r.issue_key == key));
    }

    #[tokio::test]
    async fn opening_an_issue_offline_waits_for_each_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let key = IssueKey::new("ARCH-124");
        svc.set_offline(true).await;
        let mut opening = Box::pin(svc.load_issue_detail(&key));

        // Reading the cached issue, then its comments, then its drafts.
        let mut held = HeldStorage::readers(&storage).await;
        for _ in 0..2 {
            passes_held_storage(held, &mut opening).await;
            held = read_ended(&storage, &mut opening).await;
        }
        let detail = waits_for_held_storage(held, opening)
            .await
            .expect("cached issue detail");

        assert_eq!(detail.issue.key, key);
        assert_eq!(detail.source, DataSource::LocalCache);
    }

    #[tokio::test]
    async fn saving_an_edit_waits_for_each_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let baseline = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("issue detail")
            .issue;
        let patch = IssuePatch {
            summary: Some("Saved while the writer was busy".into()),
            ..Default::default()
        };
        let session = session(&svc).await;
        let mut saving = Box::pin(svc.save_issue_patch(session, &baseline, patch, false));

        // Removing the edit's draft once Jira confirms it.
        passes_held_storage(HeldStorage::writer(&storage).await, &mut saving).await;
        // Caching the issue as Jira now has it.
        let saved = waits_for_held_storage(HeldStorage::writer(&storage).await, saving)
            .await
            .expect("saved");

        assert_eq!(saved.summary, "Saved while the writer was busy");
    }

    #[tokio::test]
    async fn a_transition_waits_for_each_held_storage_call_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let key = IssueKey::new("ARCH-124");
        let detail = svc.load_issue_detail(&key).await.expect("issue detail");
        let transition = detail
            .transitions
            .iter()
            .find(|t| t.required_fields().is_empty())
            .expect("a transition without required fields")
            .clone();
        let session = session(&svc).await;
        let site = detail.issue.site_id.clone();
        let mut transitioning = Box::pin(svc.execute_transition(
            session,
            &site,
            &key,
            TransitionRequest {
                transition_id: transition.id.clone(),
                fields: Default::default(),
                comment_adf: None,
            },
        ));

        // Reading the cached issue to fall back on. The writer is held before that read ends,
        // so the call cannot reach its write before it is held.
        passes_held_storage(HeldStorage::readers(&storage).await, &mut transitioning).await;
        let writer = HeldStorage::writer(&storage).await;
        read_ended(&storage, &mut transitioning)
            .await
            .release()
            .await;
        // Caching the issue as Jira now has it.
        let moved = waits_for_held_storage(writer, transitioning)
            .await
            .expect("transitioned");

        assert_eq!(moved.status.name, transition.to_status.name);
    }

    #[tokio::test]
    async fn adding_a_comment_waits_for_each_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let issue = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("issue detail")
            .issue;
        let session = session(&svc).await;
        let mut commenting = Box::pin(svc.add_comment(session, &issue, "Sent while busy"));

        // Keeping the draft before it is sent, then removing it once Jira confirms it.
        for _ in 0..2 {
            passes_held_storage(HeldStorage::writer(&storage).await, &mut commenting).await;
        }
        // Caching the new comment.
        let comment = waits_for_held_storage(HeldStorage::writer(&storage).await, commenting)
            .await
            .expect("comment added");

        assert!(!comment.id.as_str().is_empty());
    }

    #[tokio::test]
    async fn creating_an_issue_waits_for_each_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let (session, site) = (session(&svc).await, site_id(&svc).await);
        let request = new_issue("ARCH", "story", "Created while busy");
        let mut creating = Box::pin(svc.create_issue(session, &site, request));

        // Keeping the draft before it is sent, then removing it once Jira confirms it.
        for _ in 0..2 {
            passes_held_storage(HeldStorage::writer(&storage).await, &mut creating).await;
        }
        // Caching the new issue.
        let created = waits_for_held_storage(HeldStorage::writer(&storage).await, creating)
            .await
            .expect("created");

        assert_eq!(created.summary, "Created while busy");
        assert_eq!(
            svc.new_issue_draft(&arch(), None)
                .await
                .expect("read the draft"),
            None
        );
    }

    #[tokio::test]
    async fn offline_writes_keep_their_drafts_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let key = IssueKey::new("ARCH-124");
        let issue = svc
            .load_issue_detail(&key)
            .await
            .expect("issue detail")
            .issue;
        let (session, site) = (session(&svc).await, site_id(&svc).await);
        svc.set_offline(true).await;
        let patch = IssuePatch {
            summary: Some("Edited offline".into()),
            ..Default::default()
        };

        let edit = waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.save_issue_patch(session, &issue, patch, false)),
        )
        .await;
        assert!(matches!(edit, Err(JiraError::Offline { .. })), "{edit:?}");
        let comment = waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.add_comment(session, &issue, "Written offline")),
        )
        .await;
        assert!(
            matches!(comment, Err(JiraError::Offline { .. })),
            "{comment:?}"
        );
        let request = new_issue("ARCH", "story", "Created offline");
        let created = waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.create_issue(session, &site, request.clone())),
        )
        .await;
        assert!(
            matches!(created, Err(JiraError::Offline { .. })),
            "{created:?}"
        );

        let kinds: Vec<DraftKind> = svc
            .load_issue_detail(&key)
            .await
            .expect("cached issue detail")
            .drafts
            .into_iter()
            .map(|d| d.kind)
            .collect();
        assert!(kinds.contains(&DraftKind::IssueEdit), "{kinds:?}");
        assert!(kinds.contains(&DraftKind::Comment), "{kinds:?}");
        assert_eq!(
            svc.new_issue_draft(&arch(), None)
                .await
                .expect("read the draft"),
            Some(request)
        );
    }

    #[tokio::test]
    async fn new_issue_drafts_wait_for_held_storage_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let (session, site) = (session(&svc).await, site_id(&svc).await);
        let request = new_issue("ARCH", "task", "Half typed");

        waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.save_new_issue_draft(session, &site, &request)),
        )
        .await
        .expect("keep the draft");
        let kept = waits_for_held_storage(
            HeldStorage::readers(&storage).await,
            Box::pin(svc.new_issue_draft(&arch(), None)),
        )
        .await
        .expect("read the draft");
        assert_eq!(kept, Some(request));
        waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.discard_new_issue_draft(&arch(), None)),
        )
        .await
        .expect("discard the draft");
        assert_eq!(
            svc.new_issue_draft(&arch(), None)
                .await
                .expect("read the draft"),
            None
        );
    }

    /// A draft is saved by a queued write, which runs even when the call that queued it is
    /// dropped while the writer is busy, so what was typed is not lost.
    #[tokio::test]
    async fn a_draft_queued_behind_a_busy_writer_is_kept_when_its_caller_goes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let key = IssueKey::new("ARCH-124");
        let issue = svc
            .load_issue_detail(&key)
            .await
            .expect("issue detail")
            .issue;
        let (session, site) = (session(&svc).await, site_id(&svc).await);
        let request = new_issue("ARCH", "task", "Typed, then the form closed");
        let held = HeldStorage::writer(&storage).await;

        let mut keeping = Box::pin(svc.save_new_issue_draft(session, &site, &request));
        assert!(
            poll_once(&mut keeping).await.is_pending(),
            "the new issue draft is queued behind the held write"
        );
        drop(keeping);
        svc.set_offline(true).await;
        let mut commenting = Box::pin(svc.add_comment(session, &issue, "Typed on the train"));
        assert!(
            poll_once(&mut commenting).await.is_pending(),
            "the comment draft is queued behind the held write"
        );
        drop(commenting);
        held.release().await;
        queued_writes_done(&storage).await;

        assert_eq!(
            svc.new_issue_draft(&arch(), None)
                .await
                .expect("read the draft"),
            Some(request)
        );
        let drafts = svc
            .load_issue_detail(&key)
            .await
            .expect("cached issue detail")
            .drafts;
        assert!(
            drafts
                .iter()
                .any(|d| d.kind == DraftKind::Comment && d.payload_json.contains("on the train")),
            "{drafts:?}"
        );
    }

    // ---------------------------------------------------------------------
    // Search calls wait for storage without holding a thread (ADR-011)
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn quick_lookup_waits_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;

        // A blank query lists the cached issues; any other matches their keys and summaries.
        for query in ["", "ARCH"] {
            let held = HeldStorage::readers(&storage).await;
            let (issues, source) =
                waits_for_held_storage(held, Box::pin(svc.quick_lookup(query, 8)))
                    .await
                    .expect("quick lookup");
            assert!(!issues.is_empty(), "{query:?} finds cached issues");
            assert_eq!(source, DataSource::LocalCache);
        }
    }

    #[tokio::test]
    async fn a_content_search_waits_for_each_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let filter = SearchFilter::default();
        let mut searching = Box::pin(svc.local_content_search("ARCH-124", &filter));

        // Reading the index coverage, then the page of matches.
        let held = HeldStorage::readers(&storage).await;
        passes_held_storage(held, &mut searching).await;
        let held = read_ended(&storage, &mut searching).await;
        let found = waits_for_held_storage(held, searching)
            .await
            .expect("content search");

        assert_eq!(
            found.hits.first().map(|hit| hit.issue_key.as_str()),
            Some("ARCH-124")
        );
        assert!(found.coverage.indexed_issues > 0);
    }

    #[tokio::test]
    async fn a_content_search_falling_back_to_a_literal_match_waits_for_each_held_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let filter = SearchFilter::default();
        // A dotted identifier the index does not hold is looked for again as a substring.
        let mut searching = Box::pin(svc.local_content_search("no.such.Symbol", &filter));

        // Reading the index coverage, the page of index matches, then the literal page.
        let mut held = HeldStorage::readers(&storage).await;
        for _ in 0..2 {
            passes_held_storage(held, &mut searching).await;
            held = read_ended(&storage, &mut searching).await;
        }
        let found = waits_for_held_storage(held, searching)
            .await
            .expect("content search");

        assert!(found.hits.is_empty());
        assert_eq!(found.total_matched, 0);
    }

    #[tokio::test]
    async fn the_index_coverage_waits_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let held = HeldStorage::readers(&storage).await;

        let coverage = waits_for_held_storage(held, Box::pin(svc.index_coverage()))
            .await
            .expect("index coverage");
        assert!(coverage.indexed_issues > 0);
    }

    // ---------------------------------------------------------------------
    // Sync, notification and MCP settings calls wait for storage without holding a thread
    // (ADR-011)
    //
    // The sync crate holds each storage call of a project sync in turn; these hold the calls
    // the service makes around it.
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn listing_the_projects_waits_for_each_held_storage_call_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let mut listing = Box::pin(svc.list_projects_with_source());

        // Caching the listed projects, then evicting those no longer listed.
        for _ in 0..2 {
            passes_held_storage(HeldStorage::writer(&storage).await, &mut listing).await;
        }
        queued_writes_done(&storage).await;
        // Reading the stored projects, with the user's favourites.
        let (projects, source) =
            waits_for_held_storage(HeldStorage::readers(&storage).await, listing)
                .await
                .expect("projects");

        assert!(projects.iter().any(|p| p.key == arch()));
        assert_eq!(source, DataSource::DemoSeed, "the demo's live list");
    }

    #[tokio::test]
    async fn syncing_a_project_waits_for_a_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let held = HeldStorage::readers(&storage).await;

        let report = waits_for_held_storage(
            held,
            Box::pin(svc.sync_project_now(session(&svc).await, &arch(), false)),
        )
        .await
        .expect("sync");
        assert_eq!(report.scope, "project:ARCH");
    }

    #[tokio::test]
    async fn switching_to_the_demo_seeds_its_projects_waiting_for_each_held_storage_call() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let mut switching = Box::pin(svc.switch_to_demo());

        // Reading the stored sites. The writer is held before that read ends, so the call
        // cannot reach its write before it is held.
        passes_held_storage(HeldStorage::readers(&storage).await, &mut switching).await;
        let writer = HeldStorage::writer(&storage).await;
        read_ended(&storage, &mut switching).await.release().await;
        // Storing the demo site.
        passes_held_storage(writer, &mut switching).await;
        // Caching the demo projects, then evicting those no longer listed.
        for _ in 0..2 {
            passes_held_storage(HeldStorage::writer(&storage).await, &mut switching).await;
        }
        queued_writes_done(&storage).await;
        // Reading the first project's checkpoint.
        let snap = waits_for_held_storage(HeldStorage::readers(&storage).await, switching)
            .await
            .expect("switch to the demo");

        assert!(snap.is_demo);
        assert!(
            !storage
                .list_projects(snap.site.tenant_key())
                .await
                .expect("projects")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn raising_the_cache_policy_resets_the_checkpoints_waiting_for_each_held_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let site = svc.connection_snapshot().await.site;
        assert_eq!(site.cache_config.policy, CachePolicy::MetadataOnly);
        let scope = "project:ARCH";
        assert!(
            storage
                .get_sync_state(site.tenant_key(), scope.to_owned())
                .await
                .expect("checkpoint")
                .and_then(|s| s.watermark)
                .is_some(),
            "the demo seed leaves a checkpoint"
        );
        let config = CacheConfig {
            policy: CachePolicy::FullSelectedProjects,
            ..site.cache_config
        };
        let mut raising = Box::pin(svc.update_cache_config(config));

        // Storing the site's settings. Nothing is purged under the higher policy.
        passes_held_storage(HeldStorage::writer(&storage).await, &mut raising).await;
        // Resetting the checkpoints.
        waits_for_held_storage(HeldStorage::writer(&storage).await, raising)
            .await
            .expect("raise the cache policy");

        let state = storage
            .get_sync_state(site.tenant_key(), scope.to_owned())
            .await
            .expect("checkpoint")
            .expect("the record is kept");
        assert_eq!(state.watermark, None, "the next sync is a full scan");
    }

    // ---------------------------------------------------------------------
    // Purge and sign-out calls wait for storage without holding a thread (ADR-011)
    // ---------------------------------------------------------------------

    /// The demo workspace, with `FullSelectedProjects` stored for it, on a temporary-file
    /// database, so its seed caches comments and descriptions.
    async fn file_full_content_demo_service(
        dir: &tempfile::TempDir,
    ) -> (WorkspaceService, SqliteStorage) {
        let (storage, _) = file_storage(dir);
        store_full_content_demo_site(&storage).await;
        let svc =
            WorkspaceService::bootstrap(storage.clone(), Arc::new(InMemoryCredentialStore::new()))
                .await
                .expect("bootstrap");
        (svc, storage)
    }

    /// Counts the rows of `table`, through a pooled read.
    async fn rows_in(storage: &SqliteStorage, table: &'static str) -> i64 {
        storage
            .read(move |conn| {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .map_err(|e| JiraError::Storage(e.to_string()))
            })
            .await
            .expect("count rows")
    }

    #[tokio::test]
    async fn lowering_the_cache_policy_purges_waiting_for_each_held_write() {
        for lowered in [CachePolicy::MetadataOnly, CachePolicy::Disabled] {
            let dir = tempfile::tempdir().expect("tempdir");
            let (svc, storage) = file_full_content_demo_service(&dir).await;
            assert!(
                rows_in(&storage, "comments").await > 0,
                "the seed caches comments"
            );
            let config = CacheConfig {
                policy: lowered,
                ..svc.connection_snapshot().await.site.cache_config
            };
            let mut lowering = Box::pin(svc.update_cache_config(config));

            // Storing the site's settings.
            passes_held_storage(HeldStorage::writer(&storage).await, &mut lowering).await;
            // Purging what the lower policy does not allow.
            waits_for_held_storage(HeldStorage::writer(&storage).await, lowering)
                .await
                .expect("lower the cache policy");

            assert_eq!(rows_in(&storage, "comments").await, 0, "{lowered:?}");
            let issues = rows_in(&storage, "issues").await;
            match lowered {
                CachePolicy::Disabled => assert_eq!(issues, 0, "nothing is kept"),
                _ => assert!(issues > 0, "issue metadata is kept"),
            }
        }
    }

    #[tokio::test]
    async fn signing_out_purges_waiting_for_a_held_write_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_full_content_demo_service(&dir).await;
        assert!(
            rows_in(&storage, "comments").await > 0,
            "the seed caches comments"
        );
        let mut signing_out = Box::pin(svc.sign_out_and_purge());

        // Purging the demo site's cache; the keyring purge and the reseed follow.
        passes_held_storage(HeldStorage::writer(&storage).await, &mut signing_out).await;
        tokio::time::timeout(HANG_GUARD, signing_out)
            .await
            .expect("the sign-out finishes once the writer is released")
            .expect("sign out");

        assert!(svc.connection_snapshot().await.is_demo);
        assert!(
            rows_in(&storage, "issues").await > 0,
            "the demo is reseeded"
        );
    }

    #[tokio::test]
    async fn start_up_purges_metadata_only_sites_waiting_for_each_held_storage_call() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (storage, _) = file_storage(&dir);
        let mut booting = Box::pin(WorkspaceService::bootstrap(
            storage.clone(),
            Arc::new(InMemoryCredentialStore::new()),
        ));

        // Reading the stored sites for the demo's settings, then storing the demo site.
        passes_held_storage(HeldStorage::readers(&storage).await, &mut booting).await;
        let writer = HeldStorage::writer(&storage).await;
        read_ended(&storage, &mut booting).await.release().await;
        passes_held_storage(writer, &mut booting).await;
        // The demo site is stored, and its answer is waiting for the call, before the call
        // is polled again.
        queued_writes_done(&storage).await;
        // Reading the sites by last use. The writer is held before that read ends, so the
        // call cannot reach its purge before it is held.
        passes_held_storage(HeldStorage::readers(&storage).await, &mut booting).await;
        let writer = HeldStorage::writer(&storage).await;
        read_ended(&storage, &mut booting).await.release().await;
        // Purging the content `MetadataOnly` does not allow from the demo site, whose
        // default policy it is.
        passes_held_storage(writer, &mut booting).await;
        let svc = tokio::time::timeout(HANG_GUARD, booting)
            .await
            .expect("start-up finishes once the writer is released")
            .expect("bootstrap");

        assert!(svc.connection_snapshot().await.is_demo);
    }

    #[tokio::test]
    async fn issues_missing_from_the_cache_wait_for_each_held_read_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let gone = IssueKey::new("ARCH-9999");
        let keys = [IssueKey::new("ARCH-124"), gone.clone()];
        let mut checking = Box::pin(svc.issues_missing_from_cache(&keys));

        // Reading each key in turn.
        let held = HeldStorage::readers(&storage).await;
        passes_held_storage(held, &mut checking).await;
        let held = read_ended(&storage, &mut checking).await;
        let missing = waits_for_held_storage(held, checking)
            .await
            .expect("missing issues");

        assert_eq!(missing, vec![gone]);
    }

    #[tokio::test]
    async fn notifications_wait_for_each_held_storage_call_without_holding_the_thread() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        connect_to(&svc, &server).await;
        let tenant = svc.connection_snapshot().await.site.tenant_key();

        // The first check reads the checkpoint, then keeps what it found and where checking
        // starts. The writer is held before the read ends, so the call cannot reach its
        // write before it is held.
        let mut checking = Box::pin(svc.check_notifications());
        passes_held_storage(HeldStorage::readers(&storage).await, &mut checking).await;
        let writer = HeldStorage::writer(&storage).await;
        read_ended(&storage, &mut checking).await.release().await;
        passes_held_storage(writer, &mut checking).await;
        let report = waits_for_held_storage(HeldStorage::writer(&storage).await, checking).await;
        assert_eq!(
            report.result.expect("first check"),
            NotificationCheck::Checked { complete: true }
        );
        assert!(
            storage
                .notification_checkpoint(tenant.clone())
                .await
                .expect("checkpoint")
                .is_some()
        );
        storage
            .upsert_notifications(
                tenant,
                vec![IssueNotification {
                    read_at: None,
                    ..crate::demo::demo_notifications(Utc::now()).remove(0)
                }],
            )
            .await
            .expect("a notification");

        let listed = waits_for_held_storage(
            HeldStorage::readers(&storage).await,
            Box::pin(svc.notifications()),
        )
        .await
        .expect("notifications");
        let key = listed[0].issue_key.clone();
        waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.mark_notification_read(&key, true)),
        )
        .await
        .expect("mark read");
        assert!(!svc.notifications().await.expect("listed")[0].is_unread());
        svc.mark_notification_read(&key, false)
            .await
            .expect("mark unread");
        waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.mark_all_notifications_read()),
        )
        .await
        .expect("mark all read");
        assert!(!svc.notifications().await.expect("listed")[0].is_unread());
    }

    #[tokio::test]
    async fn mcp_settings_wait_for_held_storage_without_holding_the_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (svc, storage) = file_demo_service(&dir).await;
        let config = McpConfig {
            enabled: true,
            ..McpConfig::default()
        };

        waits_for_held_storage(
            HeldStorage::writer(&storage).await,
            Box::pin(svc.configure_mcp(config)),
        )
        .await
        .expect("configure MCP");
        let loaded = waits_for_held_storage(
            HeldStorage::readers(&storage).await,
            Box::pin(svc.mcp_config()),
        )
        .await
        .expect("MCP settings");
        assert!(loaded.enabled, "the stored settings are read back");
    }

    // ---------------------------------------------------------------------
    // Connect and sign-out
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn connect_rejects_missing_credentials_and_insecure_urls() {
        let (svc, storage, _) = demo_service().await;
        for (url, email, token) in [
            ("https://example.atlassian.net", "", "tok"),
            ("https://example.atlassian.net", "dev@example.com", ""),
            ("http://example.atlassian.net", "dev@example.com", "tok"),
            ("not a url", "dev@example.com", "tok"),
        ] {
            let err = svc
                .connect_personal_token(url, email, SecretToken::new(token), None)
                .await
                .expect_err("must be rejected");
            assert!(
                matches!(err, JiraError::InvalidConfiguration(_)),
                "{url:?}: {err:?}"
            );
        }
        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(storage.list_account_sites().await.expect("sites").len(), 1);
    }

    #[tokio::test]
    async fn connect_with_rejected_token_keeps_demo_session_and_stores_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let (svc, storage, creds) = demo_service().await;

        let err = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("wrong-token"),
                None,
            )
            .await
            .expect_err("rejected");
        assert!(matches!(err, JiraError::Unauthorized(_)));
        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(storage.list_account_sites().await.expect("sites").len(), 1);
        let would_be_tenant = TenantKey::new(LIVE_ACCOUNT, "127.0.0.1");
        assert!(
            creds
                .load(&would_be_tenant, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_service_reports_the_persistence_it_was_given() {
        let (svc, _, _) = demo_service().await;
        assert_eq!(svc.persistence(), &Persistence::Encrypted);
        let svc = svc.with_persistence(Persistence::NotSaving(NotSavingReason::KeyNotStored));
        assert_eq!(
            svc.persistence(),
            &Persistence::NotSaving(NotSavingReason::KeyNotStored)
        );
    }

    #[tokio::test]
    async fn signing_in_is_refused_while_not_saving() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, creds) = demo_service().await;
        let svc = svc.with_persistence(Persistence::NotSaving(
            NotSavingReason::CredentialStoreTimedOut,
        ));

        let err = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("token"),
                None,
            )
            .await
            .expect_err("refused");
        assert!(matches!(err, JiraError::NotSavingToDisk), "{err:?}");
        assert!(
            server
                .received_requests()
                .await
                .expect("recorded")
                .is_empty()
        );
        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(storage.list_account_sites().await.expect("sites").len(), 1);
        let would_be_tenant = TenantKey::new(LIVE_ACCOUNT, "127.0.0.1");
        assert!(
            creds
                .load(&would_be_tenant, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_none()
        );
    }

    #[tokio::test]
    async fn connect_fails_closed_when_credential_store_is_unavailable() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let svc =
            WorkspaceService::bootstrap(storage.clone(), Arc::new(UnavailableCredentialStore))
                .await
                .expect("bootstrap works without keyring");

        let err = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("test-token"),
                None,
            )
            .await
            .expect_err("must fail closed");
        assert!(matches!(err, JiraError::Credential(_)));
        assert!(svc.connection_snapshot().await.is_demo);
        assert!(
            storage
                .list_account_sites()
                .await
                .expect("sites")
                .iter()
                .all(|s| s.auth_mode == AuthMode::Demo),
            "no live site is persisted without a stored credential"
        );
    }

    #[tokio::test]
    async fn connect_swaps_gateway_to_live_site() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, creds, tenant) = connect_live(&server).await;

        let snap = svc.connection_snapshot().await;
        assert!(!snap.is_demo);
        assert_eq!(snap.identity.account_id.as_str(), LIVE_ACCOUNT);
        assert!(
            creds
                .load(&tenant, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_some()
        );

        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("live detail");
        assert_eq!(detail.source, DataSource::LiveServer);
        assert_eq!(detail.issue.summary, "Live ticket");

        // Demo-only tickets are no longer reachable once the live gateway is active.
        assert!(
            svc.load_issue_detail(&IssueKey::new("ARCH-124"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn sign_out_purges_live_credentials_and_cache_then_returns_to_demo() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, creds, tenant) = connect_live(&server).await;
        live_baseline(&svc).await;
        assert!(
            storage
                .get_issue_by_key(tenant.clone(), IssueKey::new(LIVE_KEY))
                .await
                .expect("lookup")
                .is_some()
        );

        svc.sign_out_and_purge().await.expect("sign out");

        assert!(
            creds
                .load(&tenant, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_none()
        );
        assert!(
            storage
                .get_issue_by_key(tenant.clone(), IssueKey::new(LIVE_KEY))
                .await
                .expect("lookup")
                .is_none()
        );
        assert!(
            storage
                .list_projects(tenant.clone())
                .await
                .expect("projects")
                .is_empty()
        );
        assert!(
            storage
                .list_account_sites()
                .await
                .expect("sites")
                .iter()
                .all(|s| s.site_id != tenant.site_id)
        );
        let snap = svc.connection_snapshot().await;
        assert!(snap.is_demo);
        assert!(
            svc.load_issue_detail(&IssueKey::new("ARCH-124"))
                .await
                .is_ok()
        );
    }

    /// Credential store that keeps tokens in memory but cannot delete them, as when the OS
    /// keyring locks after the site was connected.
    struct DeleteFailingCredentialStore(InMemoryCredentialStore);

    impl CredentialStore for DeleteFailingCredentialStore {
        fn store(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
            secret: &SecretToken,
        ) -> Result<(), JiraError> {
            self.0.store(tenant, purpose, secret)
        }
        fn load(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            self.0.load(tenant, purpose)
        }
        fn delete(&self, _: &TenantKey, _: CredentialPurpose) -> Result<(), JiraError> {
            Err(JiraError::Credential("secret service locked".into()))
        }
    }

    #[tokio::test]
    async fn sign_out_purges_local_data_even_when_the_keyring_cannot_delete_the_token() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let creds = Arc::new(DeleteFailingCredentialStore(InMemoryCredentialStore::new()));
        let svc = WorkspaceService::bootstrap(storage.clone(), creds)
            .await
            .expect("bootstrap");
        connect_to(&svc, &server).await;
        let tenant = svc.connection_snapshot().await.site.tenant_key();
        let issue = live_baseline(&svc).await;
        storage
            .save_draft(
                tenant.clone(),
                CachePolicy::FullSelectedProjects,
                Draft {
                    id: DraftId::new(format!("comment:{}", issue.id.as_str())),
                    issue_id: issue.id.clone(),
                    issue_key: issue.key.clone(),
                    kind: DraftKind::Comment,
                    payload_json: json!({ "text": "unsent" }).to_string(),
                    updated_at: Utc::now(),
                },
            )
            .await
            .expect("draft");

        let err = svc
            .sign_out_and_purge()
            .await
            .expect_err("the keyring failure is reported");

        let message = err.actionable_message();
        assert!(message.contains("may remain"), "{message}");
        assert!(
            storage
                .get_issue_by_key(tenant.clone(), issue.key)
                .await
                .expect("lookup")
                .is_none(),
            "the cached issue is purged"
        );
        assert!(
            storage
                .list_projects(tenant.clone())
                .await
                .expect("projects")
                .is_empty()
        );
        assert!(
            storage
                .list_drafts_for_issue(tenant.clone(), issue.id)
                .await
                .expect("drafts")
                .is_empty()
        );
        assert!(
            storage
                .list_account_sites()
                .await
                .expect("sites")
                .iter()
                .all(|s| s.site_id != tenant.site_id)
        );
        assert!(
            svc.connection_snapshot().await.is_demo,
            "the session still returns to the demo workspace"
        );
    }

    /// Waits until `server` has been asked for `path` `count` times.
    async fn wait_for_requests(server: &MockServer, path: &str, count: usize) {
        tokio::time::timeout(HANG_GUARD, async {
            while requests_for(server, path).await < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the request arrives");
    }

    /// Connects to `server` keeping full content, starts a sync of ARCH and returns it once
    /// `server` has been asked for `path`.
    async fn sync_until_request(
        server: &MockServer,
        path: &str,
    ) -> (
        WorkspaceService,
        tokio::task::JoinHandle<Result<SyncReport, JiraError>>,
    ) {
        let (svc, _, _, _) = connect_live_with(server, CachePolicy::FullSelectedProjects).await;
        let syncing = svc.clone();
        let started_in = session(&svc).await;
        let sync =
            tokio::spawn(async move { syncing.sync_project_now(started_in, &arch(), true).await });
        wait_for_requests(server, path, 1).await;
        (svc, sync)
    }

    /// Asserts that `sync` ends as cancelled without asking `server` for `path` again.
    async fn assert_sync_stopped(
        server: &MockServer,
        path: &str,
        sync: tokio::task::JoinHandle<Result<SyncReport, JiraError>>,
    ) {
        let result = tokio::time::timeout(HANG_GUARD, sync)
            .await
            .expect("the sync ends")
            .expect("join");
        assert_eq!(requests_for(server, path).await, 1, "{result:?}");
        assert!(matches!(result, Err(JiraError::Cancelled)), "{result:?}");
    }

    /// Signing out stops a sync that is reading comments, so the token signed out of is not
    /// used for the issues left (#169).
    #[tokio::test]
    async fn signing_out_stops_a_sync_reading_comments() {
        let server = MockServer::start().await;
        let issues: Vec<serde_json::Value> = (1..=3)
            .map(|n| {
                let mut issue = live_issue_json();
                issue["id"] = json!(n.to_string());
                issue["key"] = json!(format!("ARCH-{n}"));
                issue
            })
            .collect();
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "issues": issues, "isLast": true })),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(wiremock::matchers::path_regex("/comment$"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(
                        json!({ "comments": [], "total": 0, "startAt": 0, "maxResults": 50 }),
                    )
                    .set_delay(Duration::from_millis(300)),
            )
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        let (svc, sync) = sync_until_request(&server, "/comment").await;

        svc.sign_out_and_purge().await.expect("sign out");

        assert_sync_stopped(&server, "/comment", sync).await;
    }

    /// Leaving a site stops its sync from asking for the pages left (#169).
    #[tokio::test]
    async fn switching_site_stops_a_sync_between_pages() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({
                        "issues": [live_issue_json()],
                        "nextPageToken": "more"
                    }))
                    .set_delay(Duration::from_millis(300)),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        let (svc, sync) = sync_until_request(&server, "/search/jql").await;

        svc.switch_to_demo().await.expect("demo");

        assert_sync_stopped(&server, "/search/jql", sync).await;
    }

    /// A sync waiting to repeat a request Jira refused as one too many stops waiting, and
    /// never repeats it (#169).
    #[tokio::test]
    async fn switching_site_stops_a_sync_waiting_to_retry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
            .with_priority(1)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        let (svc, sync) = sync_until_request(&server, "/search/jql").await;

        svc.switch_to_demo().await.expect("demo");

        assert_sync_stopped(&server, "/search/jql", sync).await;
    }

    /// A project list cut short by leaving its site is not answered from that site's cache, as
    /// one Jira failed to give would be: the cached list could pass for Jira's (#169).
    #[tokio::test]
    async fn a_project_list_stopped_by_switching_site_is_not_read_from_the_cache() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        assert!(
            !storage
                .list_projects(tenant)
                .await
                .expect("cached")
                .is_empty()
        );
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .with_priority(1)
            .mount(&server)
            .await;
        let asked = requests_for(&server, "/project/search").await;
        let listing = svc.clone();
        let list = tokio::spawn(async move { listing.list_projects_with_source().await });
        wait_for_requests(&server, "/project/search", asked + 1).await;

        svc.switch_to_demo().await.expect("demo");

        let result = list.await.expect("join");
        assert!(matches!(result, Err(JiraError::Cancelled)), "{result:?}");
    }

    /// A sync started for a site the user has left asks nothing of the site now active (#169).
    #[tokio::test]
    async fn a_sync_for_a_site_left_is_not_run_on_the_next_one() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _) = demo_service().await;
        let in_the_demo = session(&svc).await;
        svc.connect_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
            None,
        )
        .await
        .expect("connect");

        let result = svc.sync_project_now(in_the_demo, &arch(), true).await;

        assert!(matches!(result, Err(JiraError::Cancelled)), "{result:?}");
        assert_eq!(requests_for(&server, "/search/jql").await, 0);
    }

    #[tokio::test]
    async fn a_read_answered_after_sign_out_does_not_cache_the_purged_site() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(live_issue_json())
                    .set_delay(Duration::from_millis(300)),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let reader = svc.clone();
        let read =
            tokio::spawn(async move { reader.load_issue_detail(&IssueKey::new(LIVE_KEY)).await });
        while requests_for(&server, LIVE_KEY).await == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        svc.sign_out_and_purge().await.expect("sign out");
        let _ = read.await;

        assert!(
            storage
                .get_issue_by_key(tenant.clone(), IssueKey::new(LIVE_KEY))
                .await
                .expect("lookup")
                .is_none(),
            "the late read cached the purged site's issue"
        );
        assert!(
            storage
                .list_projects(tenant.clone())
                .await
                .expect("projects")
                .is_empty()
        );
        assert!(
            storage
                .list_recent_issues(tenant.clone(), 10)
                .await
                .expect("recent")
                .is_empty()
        );
        assert_eq!(
            storage
                .index_coverage(tenant.clone(), CachePolicy::FullSelectedProjects)
                .await
                .expect("coverage")
                .indexed_issues,
            0,
            "the late read indexed the purged site's issue"
        );
    }

    // ---------------------------------------------------------------------
    // Writes are sent only to the site their issue came from
    // ---------------------------------------------------------------------

    /// Answers every write to `key` on `server` with success, so a write sent to the wrong
    /// site would go through rather than fail by chance.
    async fn accept_writes_to(server: &MockServer, key: &str) {
        let issue = json!({
            "id": "70001",
            "key": key,
            "fields": {
                "summary": "Live issue sharing a demo key",
                "project": { "id": "10001", "key": "ARCH" },
                "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "id": "10", "name": "Task", "subtask": false },
                "labels": []
            }
        });
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{key}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{key}/editmeta")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "fields": { "summary": { "name": "Summary" } }
            })))
            .mount(server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{key}")))
            .respond_with(ResponseTemplate::new(204))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/rest/api/3/issue/{key}/comment")))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "90001",
                "author": { "accountId": LIVE_ACCOUNT, "displayName": "Live Developer" },
                "body": { "type": "doc", "version": 1, "content": [] },
                "created": "2026-01-01T00:00:00.000+0000",
                "updated": "2026-01-01T00:00:00.000+0000"
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{key}/transitions")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "transitions": [{
                    "id": "21",
                    "name": "Start",
                    "to": { "id": "3", "name": "In Progress", "statusCategory": { "key": "indeterminate" } }
                }]
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/rest/api/3/issue/{key}/transitions")))
            .respond_with(ResponseTemplate::new(204))
            .mount(server)
            .await;
    }

    /// Requests `server` received that mention `key`.
    async fn requests_for(server: &MockServer, key: &str) -> usize {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path().contains(key))
            .count()
    }

    /// The session the service is in now, as the UI holds it after loading the workspace.
    async fn session(svc: &WorkspaceService) -> Generation {
        svc.connection_snapshot().await.session
    }

    fn is_wrong_site(result: &Result<impl std::fmt::Debug, JiraError>) -> bool {
        matches!(result, Err(JiraError::WrongSite { .. }))
    }

    #[tokio::test]
    async fn writes_for_an_issue_from_another_site_are_refused_without_contacting_jira() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let demo_key = "ARCH-124";
        accept_writes_to(&server, demo_key).await;
        let (svc, storage, _) = demo_service().await;
        let demo_issue = svc
            .load_issue_detail(&IssueKey::new(demo_key))
            .await
            .expect("demo detail")
            .issue;
        connect_to(&svc, &server).await;
        let live_tenant = svc.connection_snapshot().await.site.tenant_key();

        let patch = IssuePatch {
            summary: Some("Meant for the demo issue".into()),
            ..Default::default()
        };
        for force in [false, true] {
            let saved = svc
                .save_issue_patch(session(&svc).await, &demo_issue, patch.clone(), force)
                .await;
            assert!(is_wrong_site(&saved), "save (force {force}): {saved:?}");
        }
        let commented = svc
            .add_comment(session(&svc).await, &demo_issue, "Meant for the demo issue")
            .await;
        assert!(is_wrong_site(&commented), "comment: {commented:?}");
        let moved = svc
            .execute_transition(
                session(&svc).await,
                &demo_issue.site_id,
                &demo_issue.key,
                transition_request("21"),
            )
            .await;
        assert!(is_wrong_site(&moved), "transition: {moved:?}");

        // Offline, a refused write is not kept as a draft of the active site either.
        svc.set_offline(true).await;
        assert!(is_wrong_site(
            &svc.save_issue_patch(session(&svc).await, &demo_issue, patch.clone(), false)
                .await
        ));
        assert!(is_wrong_site(
            &svc.add_comment(session(&svc).await, &demo_issue, "Meant for the demo issue")
                .await
        ));

        assert_eq!(
            requests_for(&server, demo_key).await,
            0,
            "nothing about the demo issue reaches the live site"
        );
        assert!(
            storage
                .list_drafts_for_issue(live_tenant.clone(), demo_issue.id.clone())
                .await
                .expect("drafts")
                .is_empty(),
            "no draft is stored under the live site"
        );
        let message = JiraError::WrongSite {
            issue_key: demo_key.into(),
        }
        .actionable_message();
        assert!(message.contains(demo_key), "{message}");
        assert!(message.contains("nothing was sent"), "{message}");
    }

    #[tokio::test]
    async fn writes_for_a_live_issue_are_refused_after_returning_to_the_demo() {
        let (svc, _, _) = demo_service().await;
        let key = IssueKey::new("ARCH-124");
        let before = svc.load_issue_detail(&key).await.expect("detail");
        // The same key, as loaded from a live site the user has since left.
        let mut live_issue = before.issue.clone();
        live_issue.site_id = SiteId::new("example.atlassian.net");

        assert!(is_wrong_site(
            &svc.add_comment(session(&svc).await, &live_issue, "Meant for the live issue")
                .await
        ));
        assert!(is_wrong_site(
            &svc.save_issue_patch(
                session(&svc).await,
                &live_issue,
                IssuePatch {
                    summary: Some("Meant for the live issue".into()),
                    ..Default::default()
                },
                true,
            )
            .await
        ));
        assert!(is_wrong_site(
            &svc.execute_transition(
                session(&svc).await,
                &live_issue.site_id,
                &key,
                transition_request("21")
            )
            .await
        ));

        let after = svc.load_issue_detail(&key).await.expect("detail");
        assert_eq!(after.issue.summary, before.issue.summary);
        assert_eq!(after.issue.status, before.issue.status);
        assert_eq!(after.comments.len(), before.comments.len());
    }

    /// Mounts write endpoints for `key` on `server` that must never be called.
    async fn refuse_any_write_to(server: &MockServer, key: &str) {
        for (verb, route) in [
            ("PUT", format!("/rest/api/3/issue/{key}")),
            ("POST", format!("/rest/api/3/issue/{key}/comment")),
            ("POST", format!("/rest/api/3/issue/{key}/transitions")),
        ] {
            Mock::given(method(verb))
                .and(path(route))
                .respond_with(ResponseTemplate::new(204))
                .expect(0)
                .mount(server)
                .await;
        }
    }

    /// Sends a save (normal and forced), a comment and a transition for `issue` under
    /// `session`, and checks that each is refused as belonging to a site no longer active.
    async fn assert_every_write_refused(
        svc: &WorkspaceService,
        session: Generation,
        issue: &Issue,
    ) {
        let patch = IssuePatch {
            summary: Some("Meant for the previous session".into()),
            ..Default::default()
        };
        for force in [false, true] {
            let saved = svc
                .save_issue_patch(session, issue, patch.clone(), force)
                .await;
            assert!(is_wrong_site(&saved), "save (force {force}): {saved:?}");
        }
        let commented = svc
            .add_comment(session, issue, "Meant for the previous session")
            .await;
        assert!(is_wrong_site(&commented), "comment: {commented:?}");
        let moved = svc
            .execute_transition(
                session,
                &issue.site_id,
                &issue.key,
                transition_request("21"),
            )
            .await;
        assert!(is_wrong_site(&moved), "transition: {moved:?}");
    }

    #[tokio::test]
    async fn a_write_loaded_under_one_account_is_refused_after_signing_in_as_another() {
        let server = MockServer::start().await;
        // The first sign-in is account A; every later one is LIVE_ACCOUNT (account B).
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": "acc-first",
                "displayName": "First Developer"
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        let (svc, _, _) = demo_service().await;
        connect_to(&svc, &server).await;
        let under_a = svc.connection_snapshot().await;
        assert_eq!(under_a.site.account_id.as_str(), "acc-first");
        let issue = live_baseline(&svc).await;

        connect_to(&svc, &server).await;
        let under_b = svc.connection_snapshot().await;
        assert_eq!(under_b.site.account_id.as_str(), LIVE_ACCOUNT);
        assert_eq!(under_b.site.site_id, issue.site_id, "the same site");
        refuse_any_write_to(&server, LIVE_KEY).await;
        let before = requests_for(&server, LIVE_KEY).await;

        assert_every_write_refused(&svc, under_a.session, &issue).await;

        assert_eq!(
            requests_for(&server, LIVE_KEY).await,
            before,
            "nothing about the issue is sent as account B"
        );
        server.verify().await;
    }

    /// The port is not part of a site's ID: a Jira Cloud site is always on the default HTTPS
    /// port, and the ID keys the site's cache and its token in the OS keyring. Two sites that
    /// differ only by port are still different sessions, so a write loaded on one is refused
    /// on the other.
    #[tokio::test]
    async fn a_write_loaded_on_one_port_is_refused_after_connecting_to_another_port() {
        let first = MockServer::start().await;
        let second = MockServer::start().await;
        mount_live_handshake(&first).await;
        mount_live_handshake(&second).await;
        let (svc, _, _) = demo_service().await;
        connect_to(&svc, &first).await;
        let on_first = svc.connection_snapshot().await;
        let issue = live_baseline(&svc).await;

        connect_to(&svc, &second).await;
        let on_second = svc.connection_snapshot().await;
        assert_ne!(first.uri(), second.uri());
        assert_eq!(
            on_second.site.site_id, on_first.site.site_id,
            "the site ID is the host, without the port"
        );
        refuse_any_write_to(&second, LIVE_KEY).await;

        assert_every_write_refused(&svc, on_first.session, &issue).await;

        assert_eq!(
            requests_for(&second, LIVE_KEY).await,
            0,
            "nothing about the issue reaches the second port"
        );
        second.verify().await;
    }

    // ---------------------------------------------------------------------
    // Offline policy
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn offline_mode_blocks_every_write_without_contacting_jira() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        svc.set_offline(true).await;
        assert!(svc.connection_snapshot().await.offline);
        let before = request_count(&server).await;

        let patch = IssuePatch {
            summary: Some("Edited offline".into()),
            ..Default::default()
        };
        for force in [false, true] {
            assert!(matches!(
                svc.save_issue_patch(session(&svc).await, &baseline, patch.clone(), force)
                    .await,
                Err(JiraError::Offline { .. })
            ));
        }
        assert!(matches!(
            svc.execute_transition(
                session(&svc).await,
                &baseline.site_id,
                &baseline.key,
                TransitionRequest {
                    transition_id: TransitionId::new("21"),
                    fields: Default::default(),
                    comment_adf: None,
                },
            )
            .await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.add_comment(session(&svc).await, &baseline, "Offline comment")
                .await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.create_issue(
                session(&svc).await,
                &site_id(&svc).await,
                CreateIssueRequest {
                    project_key: ProjectKey::new("ARCH"),
                    issue_type_name: "Task".into(),
                    issue_type_id: None,
                    parent_key: None,
                    summary: "Offline".into(),
                    description_adf: None,
                    priority_name: None,
                    labels: Vec::new(),
                    fields: Default::default(),
                }
            )
            .await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.sync_project_now(session(&svc).await, &ProjectKey::new("ARCH"), true)
                .await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.parse_jql("project = ARCH").await,
            Err(JiraError::Offline { .. })
        ));

        assert_eq!(
            request_count(&server).await,
            before,
            "no request may reach Jira while offline"
        );

        let drafts = storage
            .list_drafts_for_issue(tenant.clone(), baseline.id.clone())
            .await
            .expect("drafts");
        assert!(
            drafts.iter().any(
                |d| d.kind == DraftKind::IssueEdit && d.payload_json.contains("Edited offline")
            )
        );
        assert!(
            drafts
                .iter()
                .any(|d| d.kind == DraftKind::Comment && d.payload_json.contains("Offline comment"))
        );
    }

    #[tokio::test]
    async fn offline_reads_are_refused_when_policy_disallows_them() {
        let (svc, _, _) = demo_service().await;
        let arch = ProjectKey::new("ARCH");
        svc.update_cache_config(CacheConfig {
            allow_offline_reads: false,
            ..CacheConfig::default()
        })
        .await
        .expect("config");
        svc.set_offline(true).await;

        assert!(matches!(
            svc.list_projects().await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.load_issue_detail(&IssueKey::new("ARCH-124")).await,
            Err(JiraError::Offline { .. })
        ));
        let updated_desc = (SortField::Updated, SortDirection::Desc);
        for res in [
            svc.load_project_issues(&arch, None, false, updated_desc, None)
                .await,
            svc.load_my_work(updated_desc, None).await,
            svc.load_issues_by_jql("project = ARCH", None).await,
        ] {
            match res {
                Err(JiraError::Offline { operation }) => assert_eq!(operation, "load tickets"),
                other => panic!("cached lists must be refused by the policy: {other:?}"),
            }
        }
        assert!(matches!(
            svc.load_project_versions(&arch).await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.load_project_hierarchy_issues(&arch).await,
            Err(JiraError::Offline { .. })
        ));
    }

    #[tokio::test]
    async fn offline_reads_serve_cache_when_policy_allows_them() {
        let (svc, _, _) = demo_service().await;
        let arch = ProjectKey::new("ARCH");
        svc.set_offline(true).await;

        assert!(
            !svc.list_projects()
                .await
                .expect("cached projects")
                .is_empty()
        );
        let page = svc
            .load_project_issues(
                &arch,
                None,
                false,
                (SortField::Updated, SortDirection::Desc),
                None,
            )
            .await
            .expect("cached issues");
        assert_eq!(page.source, DataSource::LocalCache);
        assert!(page.is_last && page.next_page_token.is_none());
        assert!(!page.issues.is_empty());
    }

    #[tokio::test]
    async fn disabling_cache_purges_index_and_blocks_offline_listing() {
        let (svc, _, _) = demo_service().await;
        svc.update_cache_config(CacheConfig {
            policy: CachePolicy::Disabled,
            ..CacheConfig::default()
        })
        .await
        .expect("disable cache");
        let coverage = svc.index_coverage().await.expect("coverage");
        assert_eq!(coverage.indexed_issues, 0);
        assert_eq!(coverage.indexed_comments, 0);

        svc.set_offline(true).await;
        for res in [
            svc.load_project_issues(
                &ProjectKey::new("ARCH"),
                None,
                false,
                (SortField::Updated, SortDirection::Desc),
                None,
            )
            .await,
            svc.load_my_work((SortField::Updated, SortDirection::Desc), None)
                .await,
            svc.load_issues_by_jql("project = ARCH", None).await,
        ] {
            match res {
                Err(JiraError::Offline { operation }) => assert_eq!(operation, "load tickets"),
                other => panic!("a disabled cache must not be listed: {other:?}"),
            }
        }
    }

    // ---------------------------------------------------------------------
    // One cache-read rule for every read path (issue #18)
    // ---------------------------------------------------------------------

    #[test]
    fn cached_reads_need_a_cache_and_offline_permission_when_jira_cannot_answer() {
        use CachePolicy::*;
        for policy in [MetadataOnly, FullSelectedProjects] {
            assert!(cached_reads_allowed(policy, false, false));
            assert!(cached_reads_allowed(policy, true, false));
            assert!(cached_reads_allowed(policy, true, true));
            assert!(!cached_reads_allowed(policy, false, true));
        }
        for (allow_offline, offline) in [(false, false), (true, false), (true, true)] {
            assert!(!cached_reads_allowed(Disabled, allow_offline, offline));
        }
    }

    async fn disallow_offline_reads(svc: &WorkspaceService, policy: CachePolicy) {
        svc.update_cache_config(CacheConfig {
            policy,
            allow_offline_reads: false,
            ..CacheConfig::default()
        })
        .await
        .expect("config");
    }

    #[tokio::test]
    async fn quick_lookup_hits_are_labelled_and_kept_within_the_limit() {
        let (svc, _, _) = demo_service().await;
        let hits = svc.quick_lookup_hits("ARCH", 2).await.expect("lookup");
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.source == DataSource::LocalCache));

        let (issues, source) = svc.quick_lookup("ARCH", 2).await.expect("lookup");
        assert_eq!(source, DataSource::LocalCache);
        let keys = |it: &mut dyn Iterator<Item = &Issue>| -> Vec<String> {
            it.map(|i| i.key.as_str().to_owned()).collect()
        };
        assert_eq!(
            keys(&mut issues.iter()),
            keys(&mut hits.iter().map(|h| &h.issue))
        );
    }

    #[tokio::test]
    async fn offline_lookup_and_content_search_are_refused_when_offline_reads_are_disallowed() {
        let (svc, _, _) = full_content_demo_service().await;
        disallow_offline_reads(&svc, CachePolicy::FullSelectedProjects).await;
        svc.set_offline(true).await;

        for query in ["", "ARCH-124", "event"] {
            match svc.quick_lookup(query, 8).await {
                Err(JiraError::Offline { .. }) => {}
                other => panic!("quick lookup {query:?} must be refused offline: {other:?}"),
            }
        }
        match svc
            .local_content_search("event", &SearchFilter::default())
            .await
        {
            Err(JiraError::Offline { .. }) => {}
            other => panic!("content search must be refused offline: {other:?}"),
        }
    }

    #[tokio::test]
    async fn no_project_reports_complete_comments_after_lowering_to_metadata_only() {
        let (svc, _, _) = full_content_demo_service().await;
        let before = svc.index_coverage().await.expect("coverage");
        assert!(
            before
                .project_states
                .iter()
                .any(|(_, st)| *st == ProjectIndexState::Complete),
            "the seeded Full demo starts with complete comment coverage"
        );

        svc.update_cache_config(CacheConfig::default())
            .await
            .expect("lower to MetadataOnly");
        let after = svc.index_coverage().await.expect("coverage");
        assert!(!after.comments_complete);
        assert!(
            after
                .project_states
                .iter()
                .all(|(_, st)| *st != ProjectIndexState::Complete),
            "MetadataOnly purged the comments: {:?}",
            after.project_states
        );
    }

    #[tokio::test]
    async fn offline_recent_issues_are_refused_when_offline_reads_are_disallowed() {
        let (svc, _, _) = demo_service().await;
        svc.load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("view an issue");
        assert!(
            !svc.list_recent_issues(10)
                .await
                .expect("recents")
                .is_empty()
        );
        disallow_offline_reads(&svc, CachePolicy::MetadataOnly).await;
        svc.set_offline(true).await;
        assert!(matches!(
            svc.list_recent_issues(10).await,
            Err(JiraError::Offline { .. })
        ));
    }

    /// Caches copies of the live issue as `keys`, under the session's policy, as earlier reads
    /// would have, and records each as viewed.
    async fn cache_viewed_issues(
        svc: &WorkspaceService,
        storage: &SqliteStorage,
        tenant: &TenantKey,
        keys: &[&str],
    ) {
        let template = live_baseline(svc).await;
        let (_, policy, _, _, _) = svc.session_parts().await;
        for (n, key) in keys.iter().enumerate() {
            let mut issue = template.clone();
            issue.key = IssueKey::new(*key);
            issue.id = IssueId::new(format!("{}", 70_000 + n));
            issue.summary = format!("Cached {key}");
            storage
                .upsert_issues(tenant.clone(), policy, vec![issue.clone()])
                .await
                .expect("cache the issue");
            storage
                .record_recent_issue(tenant.clone(), policy, issue.clone())
                .await
                .expect("record the view");
        }
    }

    fn page_keys(page: &IssuePage) -> Vec<String> {
        page.issues
            .iter()
            .map(|i| i.key.as_str().to_owned())
            .collect()
    }

    /// Requests sent to the mock Jira since `before` requests had been.
    async fn requests_since(server: &MockServer, before: usize) -> Vec<wiremock::Request> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .skip(before)
            .collect()
    }

    /// Answers every bulk fetch with the issues `keys`.
    async fn mount_bulk_fetch_answer(server: &MockServer, keys: &[usize]) {
        let issues: Vec<Value> = keys.iter().map(|&n| project_issue_json(n)).collect();
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/bulkfetch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": issues,
                "issueErrors": []
            })))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn recent_issues_in_the_cache_are_listed_without_asking_jira() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let keys: Vec<String> = (1..=10).map(|n| format!("ARCH-{n}")).collect();
        let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        cache_viewed_issues(&svc, &storage, &tenant, &key_refs).await;
        let recents: Vec<IssueKey> = svc
            .list_recent_issues(50)
            .await
            .expect("recents")
            .into_iter()
            .map(|r| r.issue_key)
            .filter(|k| k.as_str() != LIVE_KEY)
            .collect();
        assert_eq!(recents.len(), 10);

        let before = request_count(&server).await;
        let page = svc.load_issues_by_keys(&recents).await.expect("listed");

        assert!(
            requests_since(&server, before).await.is_empty(),
            "every issue was cached, so Jira is not asked"
        );
        assert_eq!(page.source, DataSource::LocalCache);
        assert_eq!(
            page_keys(&page),
            recents
                .iter()
                .map(|k| k.as_str().to_owned())
                .collect::<Vec<_>>(),
            "most recently viewed first"
        );
        assert!(page.is_last && page.next_page_token.is_none());
    }

    #[tokio::test]
    async fn only_the_missing_issues_are_fetched_in_one_bulk_fetch() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        cache_viewed_issues(&svc, &storage, &tenant, &["ARCH-1", "ARCH-2"]).await;
        mount_bulk_fetch_answer(&server, &[9]).await;
        let wanted = [
            IssueKey::new("ARCH-1"),
            IssueKey::new("ARCH-9"),
            IssueKey::new("AR\"CH-8"),
            IssueKey::new("ARCH-2"),
        ];

        let before = request_count(&server).await;
        let page = svc.load_issues_by_keys(&wanted).await.expect("listed");

        let sent = requests_since(&server, before).await;
        assert_eq!(sent.len(), 1, "one request for the issues not cached");
        assert_eq!(sent[0].url.path(), "/rest/api/3/issue/bulkfetch");
        let body: Value = serde_json::from_slice(&sent[0].body).expect("JSON body");
        assert_eq!(body["issueIdsOrKeys"], json!(["ARCH-9", "AR\"CH-8"]));
        assert_eq!(
            page_keys(&page),
            vec!["ARCH-1", "ARCH-9", "ARCH-2"],
            "in the order asked for; a key Jira did not return is left out"
        );
        assert_eq!(page.source, DataSource::Mixed);
        assert!(
            storage
                .get_issue_by_key(tenant, IssueKey::new("ARCH-9"))
                .await
                .expect("read")
                .is_some(),
            "the fetched issue is cached"
        );
    }

    #[tokio::test]
    async fn issues_none_of_which_were_cached_are_labelled_live() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_bulk_fetch_answer(&server, &[7, 9]).await;

        let before = request_count(&server).await;
        let page = svc
            .load_issues_by_keys(&[IssueKey::new("ARCH-9"), IssueKey::new("ARCH-7")])
            .await
            .expect("listed");

        assert_eq!(requests_since(&server, before).await.len(), 1);
        assert_eq!(page_keys(&page), vec!["ARCH-9", "ARCH-7"]);
        assert_eq!(page.source, DataSource::LiveServer);
    }

    /// A live workspace with ARCH-1 cached, whose bulk fetches Jira answers with `answer`.
    async fn keyed_list_with_fetch_answer(
        answer: ResponseTemplate,
    ) -> (MockServer, WorkspaceService) {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        cache_viewed_issues(&svc, &storage, &tenant, &["ARCH-1"]).await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue/bulkfetch"))
            .respond_with(answer)
            .mount(&server)
            .await;
        (server, svc)
    }

    #[tokio::test]
    async fn a_failed_fetch_keeps_the_cached_issues_labelled_cached() {
        let (_server, svc) = keyed_list_with_fetch_answer(ResponseTemplate::new(503)).await;

        let page = svc
            .load_issues_by_keys(&[IssueKey::new("ARCH-1"), IssueKey::new("ARCH-9")])
            .await
            .expect("listed");

        assert_eq!(page_keys(&page), vec!["ARCH-1"]);
        assert_eq!(page.source, DataSource::LocalCache);
    }

    #[tokio::test]
    async fn a_rejected_sign_in_is_not_hidden_by_the_cached_issues() {
        let (_server, svc) = keyed_list_with_fetch_answer(ResponseTemplate::new(401)).await;

        let rejected = svc
            .load_issues_by_keys(&[IssueKey::new("ARCH-1"), IssueKey::new("ARCH-9")])
            .await;

        assert!(
            matches!(rejected, Err(JiraError::Unauthorized(_))),
            "{rejected:?}"
        );
    }

    #[tokio::test]
    async fn offline_keyed_lists_read_only_the_cache_and_follow_the_policy() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        cache_viewed_issues(&svc, &storage, &tenant, &["ARCH-1"]).await;
        let wanted = [IssueKey::new("ARCH-9"), IssueKey::new("ARCH-1")];
        svc.set_offline(true).await;

        let before = request_count(&server).await;
        let page = svc.load_issues_by_keys(&wanted).await.expect("listed");
        assert!(requests_since(&server, before).await.is_empty());
        assert_eq!(page_keys(&page), vec!["ARCH-1"]);
        assert_eq!(page.source, DataSource::LocalCache);

        disallow_offline_reads(&svc, CachePolicy::MetadataOnly).await;
        assert!(matches!(
            svc.load_issues_by_keys(&wanted).await,
            Err(JiraError::Offline { .. })
        ));
    }

    #[tokio::test]
    async fn a_keyed_list_asks_for_at_most_its_bound_of_issues() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_bulk_fetch_answer(&server, &[1]).await;
        let wanted: Vec<IssueKey> = (1..=KEYED_LIST_LIMIT + 20)
            .map(|n| IssueKey::new(format!("ARCH-{n}")))
            .collect();

        let before = request_count(&server).await;
        svc.load_issues_by_keys(&wanted).await.expect("listed");

        let sent = requests_since(&server, before).await;
        assert_eq!(sent.len(), 1);
        let body: Value = serde_json::from_slice(&sent[0].body).expect("JSON body");
        let asked = body["issueIdsOrKeys"].as_array().expect("keys");
        assert_eq!(asked.len(), KEYED_LIST_LIMIT);
        assert_eq!(
            asked.last(),
            Some(&json!(format!("ARCH-{KEYED_LIST_LIMIT}")))
        );
    }

    #[tokio::test]
    async fn offline_reads_of_a_disabled_cache_are_refused() {
        let (svc, _, _) = demo_service().await;
        svc.update_cache_config(CacheConfig {
            policy: CachePolicy::Disabled,
            ..CacheConfig::default()
        })
        .await
        .expect("disable cache");
        svc.set_offline(true).await;

        assert!(matches!(
            svc.list_projects().await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.quick_lookup("", 8).await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.local_content_search("event", &SearchFilter::default())
                .await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.load_issue_detail(&IssueKey::new("ARCH-124")).await,
            Err(JiraError::Offline { .. })
        ));
    }

    /// Caches the live issue with one comment, then makes Jira's comment endpoint answer
    /// `response`.
    async fn live_issue_with_cached_comment(
        server: &MockServer,
        svc: &WorkspaceService,
        storage: &SqliteStorage,
        tenant: &TenantKey,
        response: ResponseTemplate,
    ) -> Comment {
        let issue = live_baseline(svc).await;
        let comment = Comment {
            id: CommentId::new("c-cached"),
            issue_id: issue.id.clone(),
            author: UserRef {
                account_id: UserAccountId::new("u-1"),
                display_name: "Alice".into(),
                email_address: None,
                avatar_url: None,
            },
            body_adf: AdfDocument::from_plain_text("cached note").into_value(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            fetched_at: Utc::now(),
        };
        storage
            .replace_issue_comments(
                tenant.clone(),
                CachePolicy::FullSelectedProjects,
                issue.id,
                issue.key,
                issue.project_key,
                std::slice::from_ref(&comment).to_vec(),
            )
            .await
            .expect("cache comment");
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/comment")))
            .respond_with(response)
            .mount(server)
            .await;
        comment
    }

    #[tokio::test]
    async fn failed_comment_fetch_falls_back_to_the_cache_only_when_allowed_and_says_so() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) =
            connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
        let cached = live_issue_with_cached_comment(
            &server,
            &svc,
            &storage,
            &tenant,
            ResponseTemplate::new(404),
        )
        .await;

        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("detail with cached comments");
        assert_eq!(detail.source, DataSource::LiveServer);
        assert_eq!(detail.comments_source, DataSource::LocalCache);
        assert_eq!(detail.comments, vec![cached]);

        // Without cached reads the issue is still shown, with the comments' own error (#18).
        disallow_offline_reads(&svc, CachePolicy::FullSelectedProjects).await;
        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("the issue loads when only its comments fail");
        assert_eq!(detail.issue.key.as_str(), LIVE_KEY);
        assert!(
            detail.comments.is_empty(),
            "the cache must not stand in when cached reads are not allowed"
        );
        assert!(!detail.comments_complete);
        assert!(matches!(
            detail.comments_error,
            Some(JiraError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn rejected_comment_fetch_is_surfaced_not_masked_by_the_cache() {
        for (status, unauthorised) in [(401, true), (403, false)] {
            let server = MockServer::start().await;
            mount_live_handshake(&server).await;
            let (svc, storage, _, tenant) =
                connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
            live_issue_with_cached_comment(
                &server,
                &svc,
                &storage,
                &tenant,
                ResponseTemplate::new(status),
            )
            .await;
            // The issue is shown, with the rejection as the comments' error and no cached
            // comments in their place (#18).
            let detail = svc
                .load_issue_detail(&IssueKey::new(LIVE_KEY))
                .await
                .unwrap_or_else(|e| panic!("HTTP {status} on comments failed the issue: {e:?}"));
            assert!(
                detail.comments.is_empty(),
                "HTTP {status} masked by the cache"
            );
            assert!(!detail.comments_complete);
            match detail.comments_error {
                Some(JiraError::Unauthorized(_)) if unauthorised => {}
                Some(JiraError::Forbidden(_)) if !unauthorised => {}
                other => panic!("HTTP {status} must be surfaced: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn live_comments_are_labelled_live() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/comment")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [], "startAt": 0, "maxResults": 100, "total": 0
            })))
            .mount(&server)
            .await;
        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("detail");
        assert_eq!(detail.comments_source, DataSource::LiveServer);
    }

    fn comment_json(id: usize) -> Value {
        json!({
            "id": id.to_string(),
            "author": { "accountId": "u-1", "displayName": "Ada Example" },
            "body": { "version": 1, "type": "doc", "content": [] },
            "created": "2026-01-02T03:04:05.000+0000",
            "updated": "2026-01-02T03:04:05.000+0000"
        })
    }

    #[tokio::test]
    async fn issue_detail_pages_through_every_comment() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) =
            connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
        // Jira caps the page below what was asked, so the next page starts at 100.
        for (start, ids) in [(0usize, 1..=100usize), (100, 101..=150)] {
            Mock::given(method("GET"))
                .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/comment")))
                .and(query_param("startAt", start.to_string()))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "comments": ids.map(comment_json).collect::<Vec<_>>(),
                    "startAt": start, "maxResults": 100, "total": 150
                })))
                .mount(&server)
                .await;
        }

        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("detail");

        assert_eq!(detail.comments.len(), 150, "both pages are returned");
        assert!(detail.comments_complete);
        assert_eq!(detail.comments.last().map(|c| c.id.as_str()), Some("150"));
        let cached = storage
            .list_comments(tenant.clone(), detail.issue.id.clone())
            .await
            .expect("cached comments");
        assert_eq!(cached.len(), 150, "a complete traversal replaces the cache");
    }

    /// Answers every assignable-user search with a full window of 50 users.
    async fn mount_full_assignee_windows(server: &MockServer) {
        let users: Vec<Value> = (0..50)
            .map(|n| json!({ "accountId": format!("acc-{n}"), "displayName": format!("Ada {n}") }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/rest/api/3/user/assignable/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!(users)))
            .mount(server)
            .await;
    }

    async fn assignee_requests(server: &MockServer) -> Vec<wiremock::Request> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.url.path().ends_with("/user/assignable/search"))
            .collect()
    }

    #[tokio::test]
    async fn opening_an_issue_reads_no_assignees() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_full_assignee_windows(&server).await;

        svc.load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("detail");

        // The assignee picker searches with what is typed when it opens (#20).
        assert_eq!(assignee_requests(&server).await.len(), 0);
    }

    #[tokio::test]
    async fn assignee_search_sends_the_typed_query_in_one_request() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_full_assignee_windows(&server).await;

        let users = svc
            .search_assignable_users(&ProjectKey::new("ARCH"), "ada")
            .await
            .expect("search");

        assert_eq!(users.len(), 50);
        let requests = assignee_requests(&server).await;
        assert_eq!(requests.len(), 1, "no page is fetched up front");
        let params: Vec<(String, String)> = requests[0]
            .url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(
            params.contains(&("query".into(), "ada".into())),
            "{params:?}"
        );
        assert!(
            params.contains(&("project".into(), "ARCH".into())),
            "{params:?}"
        );

        svc.set_offline(true).await;
        assert!(matches!(
            svc.search_assignable_users(&ProjectKey::new("ARCH"), "ada")
                .await,
            Err(JiraError::Offline { .. })
        ));
    }

    #[tokio::test]
    async fn issue_detail_says_whether_the_changelog_is_complete() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        let entry = json!({
            "id": "h-1",
            "created": "2026-01-02T03:04:05.000+0000",
            "items": [{ "field": "status", "fromString": "To Do", "toString": "Done" }]
        });
        let changelog = Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/changelog")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [entry.clone()], "total": 1, "isLast": true
            })))
            .mount_as_scoped(&server)
            .await;
        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("detail");
        assert_eq!(detail.history.len(), 1);
        assert!(detail.history_complete);
        drop(changelog);

        // A changelog that never reaches its last page is cut off, and says so.
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/changelog")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [entry], "total": 1_000_000, "isLast": false
            })))
            .mount(&server)
            .await;
        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("detail");
        assert!(!detail.history.is_empty());
        assert!(!detail.history_complete);
    }

    #[tokio::test]
    async fn issue_detail_reports_comments_cut_off_at_the_page_cap() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) =
            connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
        let issue = live_baseline(&svc).await;
        let cached = Comment {
            id: CommentId::new("c-cached"),
            issue_id: issue.id.clone(),
            author: UserRef {
                account_id: UserAccountId::new("u-1"),
                display_name: "Alice".into(),
                email_address: None,
                avatar_url: None,
            },
            body_adf: AdfDocument::from_plain_text("cached note").into_value(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            fetched_at: Utc::now(),
        };
        storage
            .replace_issue_comments(
                tenant.clone(),
                CachePolicy::FullSelectedProjects,
                issue.id.clone(),
                issue.key,
                issue.project_key,
                std::slice::from_ref(&cached).to_vec(),
            )
            .await
            .expect("cache comment");
        // A server that never reaches its stated total.
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/comment")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [comment_json(1)],
                "startAt": 0, "maxResults": 100, "total": 1_000_000
            })))
            .mount(&server)
            .await;

        let detail = svc
            .load_issue_detail(&IssueKey::new(LIVE_KEY))
            .await
            .expect("detail");

        assert!(!detail.comments_complete, "the cut-off is reported");
        let comment_reads = server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.url.path().ends_with("/comment"))
            .count();
        assert_eq!(comment_reads, MAX_COMMENT_PAGES);
        assert_eq!(
            storage
                .list_comments(tenant, issue.id)
                .await
                .expect("cached comments"),
            vec![cached],
            "a partial list never replaces the cache"
        );
    }

    /// Makes every later project listing answer `response`, overriding the handshake mock.
    async fn override_project_listing(server: &MockServer, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .respond_with(response)
            .with_priority(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn rejected_project_listing_is_surfaced_not_replaced_by_the_cache() {
        for (status, unauthorised) in [(401, true), (403, false)] {
            let server = MockServer::start().await;
            mount_live_handshake(&server).await;
            let (svc, storage, _, tenant) = connect_live(&server).await;
            assert!(
                !storage
                    .list_projects(tenant.clone())
                    .await
                    .expect("projects")
                    .is_empty(),
                "connecting cached the project list"
            );
            override_project_listing(&server, ResponseTemplate::new(status)).await;
            match svc.list_projects().await {
                Err(JiraError::Unauthorized(_)) if unauthorised => {}
                Err(JiraError::Forbidden(_)) if !unauthorised => {}
                other => panic!("HTTP {status} must be surfaced: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn failed_project_listing_serves_the_cache_marked_as_cached_only_when_allowed() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        let (live, source) = svc.list_projects_with_source().await.expect("live");
        assert_eq!(source, DataSource::LiveServer);

        override_project_listing(&server, ResponseTemplate::new(404)).await;
        let (cached, source) = svc.list_projects_with_source().await.expect("cached");
        assert_eq!(source, DataSource::LocalCache);
        assert_eq!(cached, live);

        disallow_offline_reads(&svc, CachePolicy::MetadataOnly).await;
        assert!(matches!(
            svc.list_projects().await,
            Err(JiraError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn disabled_cache_lists_the_live_projects() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live_with(&server, CachePolicy::Disabled).await;

        let (projects, source) = svc.list_projects_with_source().await.expect("projects");
        assert_eq!(source, DataSource::LiveServer);
        assert_eq!(
            projects.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(),
            vec!["ARCH"]
        );
        assert!(
            storage
                .list_projects(tenant)
                .await
                .expect("stored")
                .is_empty(),
            "Disabled stores nothing"
        );
    }

    /// The JQL of every issue search Jira received, in order.
    async fn searched_jqls(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == "/rest/api/3/search/jql")
            .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
            .filter_map(|body| body["jql"].as_str().map(str::to_owned))
            .collect()
    }

    async fn last_sync_was_full(server: &MockServer) -> bool {
        searched_jqls(server)
            .await
            .last()
            .is_some_and(|jql| !jql.contains("updated >="))
    }

    #[tokio::test]
    async fn raising_the_cache_policy_makes_the_next_sync_a_full_scan() {
        let arch = ProjectKey::new("ARCH");
        for lower in [CachePolicy::Disabled, CachePolicy::MetadataOnly] {
            let server = MockServer::start().await;
            mount_live_handshake(&server).await;
            let (svc, _, _, _) = connect_live_with(&server, lower).await;
            svc.sync_project_now(session(&svc).await, &arch, false)
                .await
                .expect("first sync");
            svc.sync_project_now(session(&svc).await, &arch, false)
                .await
                .expect("second sync");
            if lower == CachePolicy::MetadataOnly {
                assert!(
                    !last_sync_was_full(&server).await,
                    "a repeat sync under one policy is incremental"
                );
            }

            svc.update_cache_config(full_content_config())
                .await
                .expect("raise policy");
            svc.sync_project_now(session(&svc).await, &arch, false)
                .await
                .expect("sync after raise");
            assert!(
                last_sync_was_full(&server).await,
                "after raising {lower:?} to Full the sync must fetch every issue"
            );
        }
    }

    #[tokio::test]
    async fn reconnecting_with_a_higher_cache_policy_makes_the_next_sync_a_full_scan() {
        let arch = ProjectKey::new("ARCH");
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.sync_project_now(session(&svc).await, &arch, false)
            .await
            .expect("metadata sync");

        svc.connect_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
            Some(CachePolicy::FullSelectedProjects),
        )
        .await
        .expect("reconnect with Full");
        svc.sync_project_now(session(&svc).await, &arch, false)
            .await
            .expect("sync after raise");
        assert!(last_sync_was_full(&server).await);
    }

    fn project_issue_json(n: usize) -> Value {
        let mut issue = live_issue_json();
        issue["id"] = json!(format!("{}", 60_000 + n));
        issue["key"] = json!(format!("ARCH-{n}"));
        issue
    }

    /// Serves the ARCH versions and, for issue searches, a first page whose token leads to a
    /// second, last page.
    async fn mount_two_issue_pages(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/ARCH/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(body_partial_json(json!({ "nextPageToken": "page-2" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [project_issue_json(2)],
                "isLast": true
            })))
            .with_priority(1)
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [project_issue_json(1)],
                "nextPageToken": "page-2",
                "isLast": false
            })))
            .with_priority(2)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn releases_and_hierarchy_follow_every_page_of_project_issues() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_two_issue_pages(&server).await;
        let arch = ProjectKey::new("ARCH");

        let (_, issues, _) = svc.load_project_versions(&arch).await.expect("releases");
        assert_eq!(key_set(&issues), vec!["ARCH-1", "ARCH-2"]);
        let (_, snapshot) = svc.load_project_releases(&arch).await.expect("releases");
        assert_eq!(snapshot.issues.len(), 2);
        assert!(snapshot.complete);

        let (issues, _) = svc
            .load_project_hierarchy_issues(&arch)
            .await
            .expect("hierarchy");
        assert_eq!(key_set(&issues), vec!["ARCH-1", "ARCH-2"]);
        let snapshot = svc.load_project_hierarchy(&arch).await.expect("hierarchy");
        assert_eq!(snapshot.issues.len(), 2);
        assert!(snapshot.complete);
    }

    #[tokio::test]
    async fn releases_and_hierarchy_report_a_project_cut_off_at_the_page_cap() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/ARCH/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        // A search that always has another page.
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [project_issue_json(1)],
                "nextPageToken": "more",
                "isLast": false
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        let arch = ProjectKey::new("ARCH");
        let searches = || async {
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.url.path().ends_with("/search/jql"))
                .count()
        };

        let before = searches().await;
        let (_, snapshot) = svc.load_project_releases(&arch).await.expect("releases");
        assert!(!snapshot.complete, "the cut-off is reported");
        assert_eq!(searches().await - before, MAX_PROJECT_SNAPSHOT_PAGES);

        let before = searches().await;
        let snapshot = svc.load_project_hierarchy(&arch).await.expect("hierarchy");
        assert!(!snapshot.complete);
        assert_eq!(searches().await - before, MAX_PROJECT_SNAPSHOT_PAGES);
    }

    #[tokio::test]
    async fn offline_releases_and_hierarchy_read_past_500_cached_issues_and_report_the_cap() {
        let (svc, storage, _) = demo_service().await;
        let tenant = svc.active_tenant().await;
        let template = DemoJiraGateway::seeded()
            .issue("ARCH-124")
            .await
            .expect("demo issue");
        let cap = MAX_PROJECT_SNAPSHOT_PAGES * PROJECT_SNAPSHOT_PAGE_SIZE as usize;
        let cached: Vec<Issue> = (1..=cap + 1)
            .map(|n| {
                let mut issue = template.clone();
                issue.key = IssueKey::new(format!("BIG-{n}"));
                issue.id = IssueId::new(format!("big-{n}"));
                issue.project_key = ProjectKey::new("BIG");
                issue
            })
            .collect();
        storage
            .upsert_issues(tenant, CachePolicy::MetadataOnly, cached.to_vec())
            .await
            .expect("cache");
        svc.set_offline(true).await;
        let big = ProjectKey::new("BIG");

        let (_, issues, _) = svc.load_project_versions(&big).await.expect("releases");
        assert_eq!(issues.len(), cap, "more than 500 cached issues are read");
        let (_, snapshot) = svc.load_project_releases(&big).await.expect("releases");
        assert!(!snapshot.complete, "one more is cached than is shown");
        let snapshot = svc.load_project_hierarchy(&big).await.expect("hierarchy");
        assert_eq!(snapshot.issues.len(), cap);
        assert!(!snapshot.complete);
    }

    #[tokio::test]
    async fn offline_versions_and_hierarchy_carry_the_stored_fetch_time() {
        let (svc, storage, _) = demo_service().await;
        let tenant = svc.active_tenant().await;
        let older = chrono::DateTime::parse_from_rfc3339("2026-01-01T08:00:00Z")
            .expect("time")
            .with_timezone(&Utc);
        let newer = chrono::DateTime::parse_from_rfc3339("2026-01-02T08:00:00Z")
            .expect("time")
            .with_timezone(&Utc);
        let template = DemoJiraGateway::seeded()
            .issue("ARCH-124")
            .await
            .expect("demo issue");
        let cached = [("OLD-1", "9001", newer), ("OLD-2", "9002", older)].map(|(key, id, at)| {
            let mut issue = template.clone();
            issue.key = IssueKey::new(key);
            issue.id = IssueId::new(id);
            issue.project_key = ProjectKey::new("OLD");
            issue.fetched_at = at;
            issue
        });
        storage
            .upsert_issues(tenant, CachePolicy::MetadataOnly, cached.to_vec())
            .await
            .expect("cache");
        svc.set_offline(true).await;

        let old = ProjectKey::new("OLD");
        let (_, issues, fetched_at) = svc
            .load_project_versions(&old)
            .await
            .expect("offline versions");
        assert_eq!(issues.len(), 2);
        assert_eq!(fetched_at, older, "the oldest stored fetch time, not now");
        let (_, fetched_at) = svc
            .load_project_hierarchy_issues(&old)
            .await
            .expect("offline hierarchy");
        assert_eq!(fetched_at, older);

        let uncached = ProjectKey::new("NONE");
        assert!(matches!(
            svc.load_project_versions(&uncached).await,
            Err(JiraError::Offline { .. })
        ));
        assert!(matches!(
            svc.load_project_hierarchy_issues(&uncached).await,
            Err(JiraError::Offline { .. })
        ));
    }

    // ---------------------------------------------------------------------
    // Lowering the cache policy purges what it no longer allows (issue #17)
    // ---------------------------------------------------------------------

    /// Issue content cached for `tenant`: (descriptions, custom field maps, comments,
    /// description and comment search entries).
    async fn cached_content(
        storage: &SqliteStorage,
        tenant: &TenantKey,
    ) -> (usize, usize, usize, usize) {
        let issues = storage
            .list_issues(tenant.clone(), None, None, 10_000, 0)
            .await
            .expect("issues");
        let mut comments = 0;
        for i in &issues {
            comments += storage
                .list_comments(tenant.clone(), i.id.clone())
                .await
                .expect("comments")
                .len();
        }
        // Every search entry of the requested kind that belongs to a cached issue.
        let mut docs = 0;
        for kind in [SearchFieldKind::Description, SearchFieldKind::Comment] {
            let tenant = tenant.clone();
            let entries: i64 = storage
                .read(move |conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM search_documents d
                         JOIN issues i ON i.account_id = d.account_id
                                      AND i.site_id = d.site_id
                                      AND i.issue_id = d.issue_id
                         WHERE d.account_id = ?1 AND d.site_id = ?2 AND d.source_type = ?3",
                        rusqlite::params![
                            tenant.account_id.as_str(),
                            tenant.site_id.as_str(),
                            kind.as_str()
                        ],
                        |r| r.get(0),
                    )
                    .map_err(|e| JiraError::Storage(e.to_string()))
                })
                .await
                .expect("search entries");
            docs += usize::try_from(entries).expect("a count");
        }
        (
            issues
                .iter()
                .filter(|i| i.description_adf.is_some())
                .count(),
            issues
                .iter()
                .filter(|i| !i.custom_fields.is_empty())
                .count(),
            comments,
            docs,
        )
    }

    /// Gives the demo tenant a cached custom field and copies one issue with its
    /// description, custom field and comments into a second tenant.
    async fn seed_content_in_two_tenants(
        svc: &WorkspaceService,
        storage: &SqliteStorage,
    ) -> TenantKey {
        let demo = svc.active_tenant().await;
        let mut issue = storage
            .get_issue_by_key(demo.clone(), IssueKey::new("ARCH-124"))
            .await
            .expect("read")
            .expect("seeded issue");
        assert!(
            issue.description_adf.is_some(),
            "demo issue has a description"
        );
        issue
            .custom_fields
            .insert("customfield_10050".into(), json!({ "value": "Platform" }));
        let comments = storage
            .list_comments(demo.clone(), issue.id.clone())
            .await
            .expect("comments");
        assert!(!comments.is_empty(), "demo issue has comments");
        let full = CachePolicy::FullSelectedProjects;
        storage
            .upsert_issues(demo.clone(), full, vec![issue.clone()])
            .await
            .expect("demo custom field");

        let mut other = live_site_record("https://other.example.net");
        // The content below was cached under this policy.
        other.cache_config = full_content_config();
        storage
            .upsert_account_site(other.clone())
            .await
            .expect("other site");
        let other = other.tenant_key();
        storage
            .upsert_issues(other.clone(), full, vec![issue.clone()])
            .await
            .expect("other issue");
        storage
            .replace_issue_comments(
                other.clone(),
                full,
                issue.id,
                issue.key,
                issue.project_key,
                comments.to_vec(),
            )
            .await
            .expect("other comments");
        other
    }

    #[tokio::test]
    async fn downgrading_to_metadata_only_purges_content_but_keeps_metadata() {
        let (svc, storage, _) = full_content_demo_service().await;
        let other = seed_content_in_two_tenants(&svc, &storage).await;
        let demo = svc.active_tenant().await;
        let before = cached_content(&storage, &demo).await;
        assert!(before.0 > 0 && before.1 > 0 && before.2 > 0 && before.3 > 0);
        let other_before = cached_content(&storage, &other).await;
        let issues_before = all_cached(&svc).await;
        let projects_before = storage.list_projects(demo.clone()).await.expect("projects");

        svc.update_cache_config(CacheConfig {
            policy: CachePolicy::MetadataOnly,
            ..CacheConfig::default()
        })
        .await
        .expect("downgrade");

        assert_eq!(
            cached_content(&storage, &demo).await,
            (0, 0, 0, 0),
            "descriptions, custom fields, comments and their search entries must be purged"
        );
        let issues_after = all_cached(&svc).await;
        assert_eq!(key_set(&issues_after), key_set(&issues_before));
        let arch_124 = |issues: &[Issue]| {
            issues
                .iter()
                .find(|i| i.key.as_str() == "ARCH-124")
                .cloned()
                .expect("ARCH-124 cached")
        };
        let (kept, was) = (arch_124(&issues_after), arch_124(&issues_before));
        assert_eq!(kept.summary, was.summary);
        assert_eq!(kept.status, was.status);
        assert_eq!(kept.assignee, was.assignee);
        assert_eq!(kept.comment_count, was.comment_count);
        assert_eq!(
            storage.list_projects(demo.clone()).await.expect("projects"),
            projects_before
        );
        // Summaries stay searchable.
        let summary_hits = storage
            .search_page(
                demo,
                TextMatch::Literal(was.summary.clone()),
                String::new(),
                SearchFilter::default(),
                true,
                10,
            )
            .await
            .expect("summary search")
            .matches;
        assert!(summary_hits.iter().any(|m| m.issue_key == was.key));

        assert_eq!(
            cached_content(&storage, &other).await,
            other_before,
            "another tenant's content must be untouched"
        );
    }

    #[tokio::test]
    async fn keeping_or_raising_the_cache_policy_purges_nothing() {
        let (svc, storage, _) = full_content_demo_service().await;
        seed_content_in_two_tenants(&svc, &storage).await;
        let demo = svc.active_tenant().await;
        let full_content = cached_content(&storage, &demo).await;

        // Full -> Full (another setting changes) keeps all content.
        svc.update_cache_config(CacheConfig {
            max_age_hours: 1,
            ..full_content_config()
        })
        .await
        .expect("keep full");
        assert_eq!(cached_content(&storage, &demo).await, full_content);

        // MetadataOnly -> Full keeps the metadata that remained.
        svc.update_cache_config(CacheConfig {
            policy: CachePolicy::MetadataOnly,
            ..CacheConfig::default()
        })
        .await
        .expect("downgrade");
        let metadata = all_cached(&svc).await;
        let projects = storage.list_projects(demo.clone()).await.expect("projects");
        svc.update_cache_config(full_content_config())
            .await
            .expect("upgrade");
        assert_eq!(all_cached(&svc).await, metadata);
        assert_eq!(
            storage.list_projects(demo).await.expect("projects"),
            projects
        );
    }

    #[tokio::test]
    async fn reconnecting_with_metadata_only_purges_content_cached_under_full() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) =
            connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
        let _ = live_baseline(&svc).await;
        let issue = storage
            .get_issue_by_key(tenant.clone(), IssueKey::new(LIVE_KEY))
            .await
            .expect("read")
            .expect("cached live issue");
        let mut with_content = issue.clone();
        with_content.description_adf = Some(AdfDocument::from_plain_text("live body").into_value());
        with_content
            .custom_fields
            .insert("customfield_10050".into(), json!(3));
        storage
            .upsert_issues(
                tenant.clone(),
                CachePolicy::FullSelectedProjects,
                std::slice::from_ref(&with_content).to_vec(),
            )
            .await
            .expect("full content");
        let before = cached_content(&storage, &tenant).await;
        assert!(before.0 > 0 && before.1 > 0 && before.3 > 0);

        svc.connect_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
            Some(CachePolicy::MetadataOnly),
        )
        .await
        .expect("reconnect");

        assert_eq!(cached_content(&storage, &tenant).await, (0, 0, 0, 0));
        assert!(
            storage
                .get_issue_by_key(tenant, IssueKey::new(LIVE_KEY))
                .await
                .expect("read")
                .is_some(),
            "issue metadata remains"
        );
    }

    #[tokio::test]
    async fn reconnecting_with_disabled_purges_once_and_not_on_every_reconnect() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let _ = live_baseline(&svc).await;
        assert!(
            storage
                .get_issue_by_key(tenant.clone(), IssueKey::new(LIVE_KEY))
                .await
                .expect("read")
                .is_some()
        );
        let uri = server.uri();
        let reconnect = || {
            svc.connect_personal_token(
                &uri,
                "dev@example.com",
                SecretToken::new("test-token"),
                Some(CachePolicy::Disabled),
            )
        };

        // Full -> Disabled drops the cached issues.
        reconnect().await.expect("reconnect disabled");
        assert!(
            storage
                .get_issue_by_key(tenant.clone(), IssueKey::new(LIVE_KEY))
                .await
                .expect("read")
                .is_none(),
            "lowering the policy to Disabled must purge cached issues"
        );

        // Reconnecting without a policy change leaves the tenant alone.
        svc.set_issue_favourite(session(&svc).await, &IssueKey::new(LIVE_KEY), true)
            .await
            .expect("favourite");
        reconnect().await.expect("reconnect again");
        assert_eq!(
            storage
                .list_favourite_issues(tenant)
                .await
                .expect("favourites"),
            vec![IssueKey::new(LIVE_KEY)],
            "an unchanged policy must not purge on reconnect"
        );
    }

    #[tokio::test]
    async fn a_new_site_starts_from_the_default_policy_unless_one_is_picked() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        // The active demo is stored as FullSelectedProjects, as an older install may have it.
        let (svc, storage, _) = full_content_demo_service().await;
        assert_eq!(
            svc.connection_snapshot().await.site.cache_config.policy,
            CachePolicy::FullSelectedProjects
        );

        let snap = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("test-token"),
                None,
            )
            .await
            .expect("connect");

        assert_eq!(snap.site.cache_config, CacheConfig::default());
        let stored = storage
            .list_account_sites()
            .await
            .expect("sites")
            .into_iter()
            .find(|s| s.tenant_key() == snap.site.tenant_key())
            .expect("stored site");
        assert_eq!(stored.cache_config, CacheConfig::default());
    }

    #[tokio::test]
    async fn a_new_site_takes_the_policy_picked_for_it() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;

        let (svc, storage, _, tenant) =
            connect_live_with(&server, CachePolicy::FullSelectedProjects).await;

        assert_eq!(
            svc.connection_snapshot().await.site.cache_config.policy,
            CachePolicy::FullSelectedProjects
        );
        let stored = storage
            .list_account_sites()
            .await
            .expect("sites")
            .into_iter()
            .find(|s| s.tenant_key() == tenant)
            .expect("stored site");
        assert_eq!(
            stored.cache_config.policy,
            CachePolicy::FullSelectedProjects
        );
    }

    #[tokio::test]
    async fn reconnecting_without_picking_a_policy_keeps_the_stored_one_and_its_content() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) =
            connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
        let _ = live_baseline(&svc).await;
        let mut with_content = storage
            .get_issue_by_key(tenant.clone(), IssueKey::new(LIVE_KEY))
            .await
            .expect("read")
            .expect("cached live issue");
        with_content.description_adf = Some(AdfDocument::from_plain_text("live body").into_value());
        storage
            .upsert_issues(
                tenant.clone(),
                CachePolicy::FullSelectedProjects,
                std::slice::from_ref(&with_content).to_vec(),
            )
            .await
            .expect("full content");
        let before = cached_content(&storage, &tenant).await;
        assert!(before.0 > 0, "description cached");
        // The demo, now active, has the MetadataOnly default.
        svc.switch_to_demo().await.expect("demo");

        let snap = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("test-token"),
                None,
            )
            .await
            .expect("reconnect");

        assert_eq!(
            snap.site.cache_config.policy,
            CachePolicy::FullSelectedProjects
        );
        assert_eq!(
            cached_content(&storage, &tenant).await,
            before,
            "keeping the policy must not purge"
        );
    }

    #[tokio::test]
    async fn a_fresh_demo_keeps_no_issue_content_and_offers_metadata_only_to_new_sites() {
        // Settings shows the active site's policy, so a fresh demo must carry the
        // MetadataOnly default (#16).
        let (svc, storage, _) = demo_service().await;
        let snap = svc.connection_snapshot().await;
        assert!(snap.is_demo);
        assert_eq!(snap.site.cache_config.policy, CachePolicy::MetadataOnly);
        assert_eq!(cached_content(&storage, &demo_tenant()).await, (0, 0, 0, 0));
        assert!(
            !storage
                .list_issues(demo_tenant(), None, None, 10_000, 0)
                .await
                .expect("issues")
                .is_empty(),
            "issue metadata is still cached"
        );
    }

    #[tokio::test]
    async fn a_metadata_only_demo_still_shows_descriptions_and_comments_online() {
        let (svc, _, _) = demo_service().await;
        let detail = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("detail");
        assert!(detail.issue.description_adf.is_some(), "description");
        assert!(!detail.comments.is_empty(), "comments");
    }

    #[tokio::test]
    async fn a_stored_full_content_demo_policy_is_kept_on_bootstrap() {
        let (svc, storage, _) = full_content_demo_service().await;
        assert_eq!(
            svc.connection_snapshot().await.site.cache_config,
            full_content_config()
        );
        let (descriptions, _, comments, docs) = cached_content(&storage, &demo_tenant()).await;
        assert!(descriptions > 0 && comments > 0 && docs > 0);
    }

    #[tokio::test]
    async fn bootstrap_purges_content_left_in_a_metadata_only_tenant() {
        // Content cached before MetadataOnly kept no issue content must not survive.
        let (svc, storage, _) = full_content_demo_service().await;
        let other = seed_content_in_two_tenants(&svc, &storage).await;
        let mut site = storage
            .list_account_sites()
            .await
            .expect("sites")
            .into_iter()
            .find(|s| s.tenant_key() == other)
            .expect("other site");
        site.cache_config.policy = CachePolicy::MetadataOnly;
        storage
            .upsert_account_site(site.clone())
            .await
            .expect("metadata-only site");
        let demo = svc.active_tenant().await;
        let demo_before = cached_content(&storage, &demo).await;
        assert_ne!(cached_content(&storage, &other).await, (0, 0, 0, 0));

        let _again =
            WorkspaceService::bootstrap(storage.clone(), Arc::new(InMemoryCredentialStore::new()))
                .await
                .expect("second bootstrap");

        assert_eq!(cached_content(&storage, &other).await, (0, 0, 0, 0));
        assert!(
            storage
                .get_issue_by_key(other, IssueKey::new("ARCH-124"))
                .await
                .expect("read")
                .is_some(),
            "issue metadata remains"
        );
        assert_eq!(
            cached_content(&storage, &demo).await,
            demo_before,
            "a FullSelectedProjects tenant keeps its content"
        );
    }

    // ---------------------------------------------------------------------
    // Projects and issues gone from Jira are evicted (issue #22)
    // ---------------------------------------------------------------------

    async fn mount_project_listing(server: &MockServer, start_at: u32, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .and(wiremock::matchers::query_param(
                "startAt",
                start_at.to_string(),
            ))
            .respond_with(response)
            .mount(server)
            .await;
    }

    fn listing(projects: &[(&str, &str)], total: u32, is_last: bool) -> ResponseTemplate {
        let values: Vec<Value> = projects
            .iter()
            .map(|(id, key)| json!({ "id": id, "key": key, "name": format!("{key} project") }))
            .collect();
        ResponseTemplate::new(200).set_body_json(json!({
            "values": values,
            "startAt": 0,
            "total": total,
            "isLast": is_last
        }))
    }

    async fn cached_project_keys(storage: &SqliteStorage, tenant: &TenantKey) -> Vec<String> {
        let mut keys: Vec<String> = storage
            .list_projects(tenant.clone())
            .await
            .expect("projects")
            .into_iter()
            .map(|p| p.key.as_str().to_owned())
            .collect();
        keys.sort();
        keys
    }

    #[tokio::test]
    async fn project_missing_from_a_complete_listing_is_evicted_and_a_failed_one_evicts_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": LIVE_ACCOUNT,
                "displayName": "Live Developer"
            })))
            .mount(&server)
            .await;
        mount_project_listing(
            &server,
            0,
            listing(&[("10001", "ARCH"), ("10002", "OPS")], 2, true),
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [{
                    "id": "60001",
                    "key": "OPS-1",
                    "fields": {
                        "summary": "Rotate the quarantined certificates",
                        "project": { "id": "10002", "key": "OPS" },
                        "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                        "issuetype": { "id": "10", "name": "Task", "subtask": false },
                        "labels": []
                    }
                }],
                "isLast": true
            })))
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) =
            connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
        svc.sync_project_now(session(&svc).await, &ProjectKey::new("OPS"), false)
            .await
            .expect("sync OPS");
        assert_eq!(
            cached_project_keys(&storage, &tenant).await,
            vec!["ARCH", "OPS"]
        );
        let ops_issue = IssueKey::new("OPS-1");
        // Search entries for "quarantined", from every matching issue's documents.
        let quarantined = |storage: SqliteStorage| {
            let tenant = tenant.clone();
            async move {
                storage
                    .search_page(
                        tenant,
                        TextMatch::Fts("\"quarantined\"".to_owned()),
                        String::new(),
                        SearchFilter::default(),
                        true,
                        10,
                    )
                    .await
                    .expect("fts")
                    .matches
                    .len()
            }
        };
        assert_eq!(quarantined(storage.clone()).await, 1);

        // The second page of the listing fails: OPS's absence proves nothing.
        server.reset().await;
        mount_project_listing(&server, 0, listing(&[("10001", "ARCH")], 2, false)).await;
        mount_project_listing(&server, 1, ResponseTemplate::new(404)).await;
        let _ = svc.list_projects().await;
        assert_eq!(
            cached_project_keys(&storage, &tenant).await,
            vec!["ARCH", "OPS"]
        );
        assert!(
            storage
                .get_issue_by_key(tenant.clone(), ops_issue.clone())
                .await
                .expect("read")
                .is_some()
        );

        // A complete listing without OPS evicts it with its issues and search entries.
        server.reset().await;
        mount_project_listing(&server, 0, listing(&[("10001", "ARCH")], 1, true)).await;
        let listed = svc.list_projects().await.expect("projects");
        assert_eq!(listed.len(), 1);
        assert_eq!(cached_project_keys(&storage, &tenant).await, vec!["ARCH"]);
        assert!(
            storage
                .get_issue_by_key(tenant.clone(), ops_issue.clone())
                .await
                .expect("read")
                .is_none()
        );
        assert_eq!(quarantined(storage).await, 0);
    }

    // ---------------------------------------------------------------------
    // Offline issue lists honour their filters and sort (issue #7)
    // ---------------------------------------------------------------------

    /// Every issue in the demo tenant's cache.
    async fn all_cached(svc: &WorkspaceService) -> Vec<Issue> {
        let tenant = svc.active_tenant().await;
        svc.storage
            .list_issues(tenant, None, None, 10_000, 0)
            .await
            .expect("cached issues")
    }

    fn key_set<'a>(issues: impl IntoIterator<Item = &'a Issue>) -> Vec<String> {
        let mut keys: Vec<String> = issues
            .into_iter()
            .map(|i| i.key.as_str().to_owned())
            .collect();
        keys.sort();
        keys
    }

    fn key_number(issue: &Issue) -> u64 {
        issue
            .key
            .as_str()
            .rsplit('-')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn offline_my_work_lists_only_the_signed_in_users_unresolved_issues() {
        let (svc, storage, _) = demo_service().await;
        let snap = svc.connection_snapshot().await;
        let me = snap.identity.account_id.clone();
        assert_ne!(
            snap.site.account_id.as_str(),
            me.as_str(),
            "the tenant account is not the signed-in user in the demo"
        );
        let assigned_to_me = |i: &Issue| i.assignee.as_ref().is_some_and(|a| a.account_id == me);

        // Make sure the cache holds a resolved issue of mine as well as other people's issues.
        let cached = all_cached(&svc).await;
        let mut resolved_mine = cached
            .iter()
            .find(|i| assigned_to_me(i) && i.status.category != StatusCategory::Done)
            .cloned()
            .expect("an open issue assigned to me");
        resolved_mine.id = IssueId::new("my-done-1");
        resolved_mine.key = IssueKey::new("ARCH-9001");
        resolved_mine.status = Status {
            id: StatusId::new("5"),
            name: "Done".into(),
            category: StatusCategory::Done,
        };
        storage
            .upsert_issues(
                snap.site.tenant_key(),
                snap.site.cache_config.policy,
                vec![resolved_mine],
            )
            .await
            .expect("seed resolved issue");
        let cached = all_cached(&svc).await;
        assert!(cached.iter().any(|i| !assigned_to_me(i)));
        assert!(
            cached
                .iter()
                .any(|i| assigned_to_me(i) && i.status.category == StatusCategory::Done)
        );
        let expected = key_set(
            cached
                .iter()
                .filter(|i| assigned_to_me(i) && i.status.category != StatusCategory::Done),
        );
        assert!(!expected.is_empty());

        svc.set_offline(true).await;
        let page = svc
            .load_my_work((SortField::Updated, SortDirection::Desc), None)
            .await
            .expect("offline my work");

        assert_eq!(page.source, DataSource::LocalCache);
        assert_eq!(key_set(&page.issues), expected);
    }

    /// My Work lists in the order the issue list chose, from Jira and from the cache (#4).
    #[tokio::test]
    async fn my_work_lists_in_the_chosen_order_online_and_offline() {
        let (svc, _, _) = demo_service().await;
        let summaries = |page: &IssuePage| -> Vec<String> {
            page.issues
                .iter()
                .map(|i| i.summary.to_lowercase())
                .collect()
        };
        let online = svc
            .load_my_work((SortField::Summary, SortDirection::Asc), None)
            .await
            .expect("my work");
        assert!(online.issues.len() > 2);
        let mut ascending = summaries(&online);
        ascending.sort();
        assert_eq!(summaries(&online), ascending);

        svc.set_offline(true).await;
        let offline = svc
            .load_my_work((SortField::Summary, SortDirection::Desc), None)
            .await
            .expect("offline my work");
        assert_eq!(offline.source, DataSource::LocalCache);
        // The cache leaves out Done issues, so only the order is compared.
        let mut descending = summaries(&offline);
        assert!(descending.len() > 2);
        descending.sort_by(|a, b| b.cmp(a));
        assert_eq!(summaries(&offline), descending);
    }

    #[tokio::test]
    async fn offline_project_list_honours_status_type_and_preset_filters() {
        let (svc, _, _) = demo_service().await;
        let arch = ProjectKey::new("ARCH");
        let cached: Vec<Issue> = all_cached(&svc)
            .await
            .into_iter()
            .filter(|i| i.project_key == arch)
            .collect();
        svc.set_offline(true).await;

        // (status chip, type chip, only open (Open bugs preset), expected predicate)
        type Case<'a> = (Option<&'a str>, Option<&'a str>, bool, fn(&Issue) -> bool);
        let cases: [Case; 4] = [
            (Some("in progress"), None, false, |i| {
                i.status.name.eq_ignore_ascii_case("In Progress")
            }),
            (None, Some("story"), false, |i| {
                i.issue_type.name.eq_ignore_ascii_case("Story")
            }),
            (None, Some("Bug"), true, |i| {
                i.issue_type.name.eq_ignore_ascii_case("Bug")
                    && i.status.category != StatusCategory::Done
            }),
            (None, None, true, |i| {
                i.status.category != StatusCategory::Done
            }),
        ];
        for (status, issue_type, only_open, matches) in cases {
            let context = format!("status {status:?}, type {issue_type:?}, open {only_open}");
            let expected = key_set(cached.iter().filter(|i| matches(i)));
            assert!(!expected.is_empty(), "{context}: some cached issues match");
            assert!(
                cached.iter().any(|i| !matches(i)),
                "{context}: some cached issues do not match"
            );

            let page = svc
                .load_project_issues_with_type(
                    &arch,
                    status,
                    issue_type,
                    AssigneeFilter::Anyone,
                    only_open,
                    (SortField::Updated, SortDirection::Desc),
                    None,
                )
                .await
                .expect("offline project list");

            assert_eq!(key_set(&page.issues), expected, "{context}");
        }
    }

    /// The Assignee chip (#5) adds its clause to a project list's JQL with `AND`, after the
    /// preset, Status and Type, and keeps the sort; "Me" does not leave out resolved issues.
    #[tokio::test]
    async fn the_assignee_chip_is_sent_to_jira_with_the_other_filters() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live_with(&server, CachePolicy::MetadataOnly).await;
        let arch = ProjectKey::new("ARCH");
        let by_key = (SortField::Key, SortDirection::Asc);

        let cases = [
            (
                AssigneeFilter::Me,
                Some("In Progress"),
                None,
                false,
                "project = \"ARCH\" AND status = \"In Progress\" AND assignee = currentUser() \
                 ORDER BY key ASC",
            ),
            (
                AssigneeFilter::Unassigned,
                None,
                Some("Bug"),
                true,
                "project = \"ARCH\" AND statusCategory != Done AND issuetype = \"Bug\" \
                 AND assignee IS EMPTY ORDER BY key ASC",
            ),
            (
                AssigneeFilter::Anyone,
                None,
                None,
                false,
                "project = \"ARCH\" ORDER BY key ASC",
            ),
        ];
        for (assignee, status, issue_type, only_open, expected) in cases {
            svc.load_project_issues_with_type(
                &arch, status, issue_type, assignee, only_open, by_key, None,
            )
            .await
            .expect("project list");
            assert_eq!(
                searched_jqls(&server).await.last().map(String::as_str),
                Some(expected),
                "{assignee:?}"
            );
        }
    }

    /// Offline, the Assignee chip filters the cached issues by the signed-in user's account, so
    /// the list never shows other people's issues as the user's own (#5).
    #[tokio::test]
    async fn offline_project_list_honours_the_assignee_chip() {
        let (svc, _, _) = demo_service().await;
        let me = svc.connection_snapshot().await.identity.account_id;
        let arch = ProjectKey::new("ARCH");
        let cached: Vec<Issue> = all_cached(&svc)
            .await
            .into_iter()
            .filter(|i| i.project_key == arch)
            .collect();
        svc.set_offline(true).await;

        let assignee = |i: &Issue| i.assignee.as_ref().map(|a| a.account_id.clone());
        type Case = (AssigneeFilter, Option<&'static str>, bool);
        let cases: [Case; 3] = [
            (AssigneeFilter::Me, None, false),
            (AssigneeFilter::Me, None, true),
            (AssigneeFilter::Unassigned, None, false),
        ];
        for (filter, status, only_open) in cases {
            let matches = |i: &Issue| {
                let whose = match filter {
                    AssigneeFilter::Me => assignee(i) == Some(me.clone()),
                    AssigneeFilter::Unassigned => i.assignee.is_none(),
                    AssigneeFilter::Anyone => true,
                };
                whose && (!only_open || i.status.category != StatusCategory::Done)
            };
            let expected = key_set(cached.iter().filter(|i| matches(i)));
            let context = format!("{filter:?}, open {only_open}");
            assert!(!expected.is_empty(), "{context}: some cached issues match");

            let page = svc
                .load_project_issues_with_type(
                    &arch,
                    status,
                    None,
                    filter,
                    only_open,
                    (SortField::Updated, SortDirection::Desc),
                    None,
                )
                .await
                .expect("offline project list");

            assert_eq!(page.source, DataSource::LocalCache);
            assert_eq!(key_set(&page.issues), expected, "{context}");
        }
    }

    /// Caches `count` issues in project BIG for the demo tenant.
    async fn cache_big_project(svc: &WorkspaceService, storage: &SqliteStorage, count: usize) {
        let tenant = svc.active_tenant().await;
        let template = DemoJiraGateway::seeded()
            .issue("ARCH-124")
            .await
            .expect("demo issue");
        let cached: Vec<Issue> = (1..=count)
            .map(|n| {
                let mut issue = template.clone();
                issue.key = IssueKey::new(format!("BIG-{n}"));
                issue.id = IssueId::new(format!("big-{n}"));
                issue.project_key = ProjectKey::new("BIG");
                issue
            })
            .collect();
        storage
            .upsert_issues(tenant, CachePolicy::MetadataOnly, cached.to_vec())
            .await
            .expect("cache");
    }

    #[tokio::test]
    async fn offline_list_pages_the_cache_and_says_when_more_remain() {
        let (svc, storage, _) = demo_service().await;
        cache_big_project(&svc, &storage, 250).await;
        svc.set_offline(true).await;
        let big = ProjectKey::new("BIG");
        let sort = (SortField::Key, SortDirection::Asc);

        let first = svc
            .load_project_issues(&big, None, false, sort, None)
            .await
            .expect("first page");
        assert_eq!(first.issues.len(), 200);
        assert!(!first.is_last, "50 more matching issues are cached");
        let token = first.next_page_token.clone().expect("a token for the rest");

        let second = svc
            .load_project_issues(&big, None, false, sort, Some(token))
            .await
            .expect("second page");
        assert_eq!(second.issues.len(), 50);
        assert!(second.is_last);
        assert_eq!(second.next_page_token, None);
        assert_eq!(second.source, DataSource::LocalCache);

        let all = key_set(first.issues.iter().chain(&second.issues));
        assert_eq!(all.len(), 250);
        assert_eq!(
            all,
            key_set(
                &all_cached(&svc)
                    .await
                    .into_iter()
                    .filter(|i| i.project_key == big)
                    .collect::<Vec<_>>()
            )
        );
    }

    #[tokio::test]
    async fn offline_list_refuses_a_jira_token_rather_than_restarting() {
        let (svc, storage, _) = demo_service().await;
        cache_big_project(&svc, &storage, 3).await;
        svc.set_offline(true).await;
        let res = svc
            .load_project_issues(
                &ProjectKey::new("BIG"),
                None,
                false,
                (SortField::Key, SortDirection::Asc),
                Some("opaque-jira-token".into()),
            )
            .await;
        assert!(
            matches!(res, Err(JiraError::Offline { .. })),
            "a Jira page cannot be continued from the cache: {res:?}"
        );
    }

    #[tokio::test]
    async fn a_cache_token_is_never_sent_to_jira() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        let before = request_count(&server).await;
        let res = svc
            .load_project_issues(
                &ProjectKey::new("ARCH"),
                None,
                false,
                (SortField::Key, SortDirection::Asc),
                Some(format!("{CACHE_PAGE_TOKEN_PREFIX}200")),
            )
            .await;
        assert!(res.is_err(), "a cached page cannot be continued from Jira");
        assert_eq!(request_count(&server).await, before);
    }

    #[tokio::test]
    async fn offline_project_list_honours_the_sort() {
        let (svc, _, _) = demo_service().await;
        let arch = ProjectKey::new("ARCH");
        let cached: Vec<Issue> = all_cached(&svc)
            .await
            .into_iter()
            .filter(|i| i.project_key == arch)
            .collect();
        let mut by_key = cached.clone();
        by_key.sort_by_key(key_number);
        let by_key: Vec<String> = by_key.iter().map(|i| i.key.as_str().to_owned()).collect();
        svc.set_offline(true).await;

        let load = |dir| svc.load_project_issues(&arch, None, false, (SortField::Key, dir), None);
        let keys = |page: IssuePage| -> Vec<String> {
            page.issues
                .iter()
                .map(|i| i.key.as_str().to_owned())
                .collect()
        };
        let newest_first = keys(
            svc.load_project_issues(
                &arch,
                None,
                false,
                (SortField::Updated, SortDirection::Desc),
                None,
            )
            .await
            .expect("updated order"),
        );
        assert_ne!(
            newest_first, by_key,
            "the default order differs from key order"
        );

        assert_eq!(
            keys(load(SortDirection::Asc).await.expect("key asc")),
            by_key
        );
        let mut descending = by_key.clone();
        descending.reverse();
        assert_eq!(
            keys(load(SortDirection::Desc).await.expect("key desc")),
            descending
        );

        for field in [SortField::Priority, SortField::Status] {
            let res = svc
                .load_project_issues(&arch, None, false, (field, SortDirection::Asc), None)
                .await;
            assert!(
                matches!(res, Err(JiraError::Offline { .. })),
                "{field:?} sort cannot be applied to the cache: {res:?}"
            );
        }
    }

    #[tokio::test]
    async fn offline_saved_view_or_custom_jql_needs_a_connection() {
        let (svc, _, _) = demo_service().await;
        assert!(!all_cached(&svc).await.is_empty());
        svc.set_offline(true).await;

        let res = svc
            .load_issues_by_jql("labels = backend ORDER BY updated DESC", None)
            .await;

        match res {
            Err(JiraError::Offline { operation }) => {
                assert_eq!(operation, "search Jira with JQL");
            }
            other => panic!("raw JQL must not be served from the cache: {other:?}"),
        }
    }

    #[tokio::test]
    async fn offline_live_content_search_needs_a_connection() {
        let (svc, _, _) = demo_service().await;
        let arch = ProjectKey::new("ARCH");
        assert!(all_cached(&svc).await.iter().any(|i| i.project_key == arch));
        svc.set_offline(true).await;

        let jql = JqlBuilder::new()
            .text_contains("no issue contains this text")
            .project(&arch)
            .order_by(SortField::Updated, SortDirection::Desc)
            .build();
        let res = svc.load_issues_by_jql(&jql, None).await;

        assert!(
            matches!(res, Err(JiraError::Offline { .. })),
            "live search must not list cached issues regardless of the text: {res:?}"
        );
    }

    // ---------------------------------------------------------------------
    // Edit conflict detection and draft retention (ADR-008)
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn conflict_reports_only_fields_changed_on_server_and_keeps_draft() {
        let (svc, storage, _) = demo_service().await;
        let tenant = svc.active_tenant().await;
        let stale = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("detail")
            .issue;

        // Another user changes the priority.
        svc.save_issue_patch(
            session(&svc).await,
            &stale,
            IssuePatch {
                priority_name: Some("Low".into()),
                ..Default::default()
            },
            false,
        )
        .await
        .expect("other user's edit");

        let patch = IssuePatch {
            summary: Some("My summary".into()),
            priority_name: Some("Highest".into()),
            ..Default::default()
        };
        match svc
            .save_issue_patch(session(&svc).await, &stale, patch.clone(), false)
            .await
        {
            Err(JiraError::Conflict { fields, .. }) => {
                assert_eq!(fields, vec!["priority".to_owned()]);
            }
            other => panic!("expected conflict, got {other:?}"),
        }
        let drafts = storage
            .list_drafts_for_issue(tenant.clone(), stale.id.clone())
            .await
            .expect("drafts");
        assert!(
            drafts
                .iter()
                .any(|d| d.kind == DraftKind::IssueEdit && d.payload_json.contains("My summary"))
        );

        // Explicit overwrite applies the draft and clears it.
        let saved = svc
            .save_issue_patch(session(&svc).await, &stale, patch, true)
            .await
            .expect("forced save");
        assert_eq!(saved.summary, "My summary");
        assert_eq!(saved.priority.map(|p| p.name).as_deref(), Some("Highest"));
        assert!(
            storage
                .list_drafts_for_issue(tenant, stale.id)
                .await
                .expect("drafts")
                .iter()
                .all(|d| d.kind != DraftKind::IssueEdit)
        );
    }

    #[tokio::test]
    async fn server_change_to_unedited_field_is_not_a_conflict() {
        let (svc, _, _) = demo_service().await;
        let stale = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("detail")
            .issue;
        svc.save_issue_patch(
            session(&svc).await,
            &stale,
            IssuePatch {
                labels: Some(vec!["changed-elsewhere".into()]),
                ..Default::default()
            },
            false,
        )
        .await
        .expect("other user's edit");

        let saved = svc
            .save_issue_patch(
                session(&svc).await,
                &stale,
                IssuePatch {
                    summary: Some("Only summary".into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .expect("no overlap, no conflict");
        assert_eq!(saved.summary, "Only summary");
        assert_eq!(saved.labels, vec!["changed-elsewhere".to_owned()]);
    }

    #[tokio::test]
    async fn assignee_and_custom_field_changes_on_server_are_conflicts() {
        let server = MockServer::start().await;
        let mut latest = live_issue_json();
        latest["fields"]["assignee"] = json!({ "accountId": "acc-other", "displayName": "Other" });
        latest["fields"]["customfield_10050"] = json!({ "value": "Changed elsewhere" });
        latest["fields"]["customfield_10051"] = json!(5);
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(latest))
            .with_priority(1)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .and(wiremock::matchers::body_json(
                json!({ "fields": { "customfield_10051": 8 } }),
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/assignee")))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let mut baseline = live_baseline(&svc).await;
        baseline
            .custom_fields
            .insert("customfield_10050".into(), json!({ "value": "Original" }));
        baseline
            .custom_fields
            .insert("customfield_10051".into(), json!(5));

        let patch = IssuePatch {
            assignee_account_id: Some(Some(UserAccountId::new("acc-me"))),
            custom_fields: std::collections::BTreeMap::from([
                ("customfield_10050".into(), json!({ "value": "Mine" })),
                ("customfield_10051".into(), json!(8)),
            ]),
            ..Default::default()
        };
        match svc
            .save_issue_patch(session(&svc).await, &baseline, patch, false)
            .await
        {
            Err(JiraError::Conflict { fields, .. }) => {
                assert_eq!(
                    fields,
                    vec!["assignee".to_owned(), "customfield_10050".to_owned()]
                );
            }
            other => panic!("expected conflict, got {other:?}"),
        }
        assert!(
            storage
                .list_drafts_for_issue(tenant.clone(), baseline.id.clone())
                .await
                .expect("drafts")
                .iter()
                .any(|d| d.kind == DraftKind::IssueEdit && d.payload_json.contains("Mine")),
            "draft is kept on conflict"
        );

        // A custom field unchanged on the server is not a conflict.
        let only_unchanged = IssuePatch {
            custom_fields: std::collections::BTreeMap::from([(
                "customfield_10051".into(),
                json!(8),
            )]),
            ..Default::default()
        };
        svc.save_issue_patch(session(&svc).await, &baseline, only_unchanged, false)
            .await
            .expect("no overlap with server changes");
        server.verify().await;
    }

    #[tokio::test]
    async fn a_patch_naming_a_system_field_as_a_custom_field_is_refused_before_anything_is_sent() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        for (http_method, endpoint) in [
            ("PUT", format!("/rest/api/3/issue/{LIVE_KEY}")),
            ("PUT", format!("/rest/api/3/issue/{LIVE_KEY}/assignee")),
            ("POST", format!("/rest/api/3/issue/{LIVE_KEY}/transitions")),
            ("GET", format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")),
        ] {
            Mock::given(method(http_method))
                .and(path(endpoint))
                .respond_with(ResponseTemplate::new(204))
                .with_priority(1)
                .expect(0)
                .mount(&server)
                .await;
        }
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        // `summary` would skip the conflict check, a lone `assignee` the edit screen check,
        // and `status` the workflow; none is a custom field.
        for (reserved, force_overwrite) in [
            ("summary", false),
            ("summary", true),
            ("assignee", false),
            ("status", true),
        ] {
            let patch = IssuePatch {
                custom_fields: std::collections::BTreeMap::from([
                    (reserved.to_owned(), json!("sneaked in")),
                    ("customfield_10051".to_owned(), json!(8)),
                ]),
                ..Default::default()
            };
            match svc
                .save_issue_patch(session(&svc).await, &baseline, patch, force_overwrite)
                .await
            {
                Err(JiraError::Validation { field_errors, .. }) => {
                    assert_eq!(
                        field_errors.keys().collect::<Vec<_>>(),
                        vec![reserved],
                        "only the reserved key is reported"
                    );
                }
                other => panic!("{reserved:?} must be refused, got {other:?}"),
            }
        }
        assert!(
            storage
                .list_drafts_for_issue(tenant.clone(), baseline.id.clone())
                .await
                .expect("drafts")
                .is_empty(),
            "a patch that can never be sent is not kept as a draft"
        );
        server.verify().await;
    }

    async fn mount_restrictive_editmeta(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "fields": {
                    "summary": { "name": "Summary", "required": true },
                    "priority": {
                        "name": "Priority",
                        "allowedValues": [{ "name": "High" }, { "name": "Medium" }]
                    },
                    "customfield_10060": {
                        "name": "Colour",
                        "allowedValues": [{ "id": "1", "value": "Red" }, { "id": "2", "value": "Blue" }]
                    }
                }
            })))
            .with_priority(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn edits_are_checked_against_editmeta_before_any_write() {
        let server = MockServer::start().await;
        mount_restrictive_editmeta(&server).await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .and(wiremock::matchers::body_json(json!({
                "fields": { "priority": { "name": "High" }, "customfield_10060": { "value": "Blue" } }
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(204))
            .with_priority(10)
            .expect(0)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        let rejected = [
            (
                IssuePatch {
                    labels: Some(vec!["not-on-screen".into()]),
                    ..Default::default()
                },
                "labels",
            ),
            (
                IssuePatch {
                    priority_name: Some("Urgent".into()),
                    ..Default::default()
                },
                "priority",
            ),
            (
                IssuePatch {
                    custom_fields: std::collections::BTreeMap::from([(
                        "customfield_10060".into(),
                        json!({ "value": "Green" }),
                    )]),
                    ..Default::default()
                },
                "customfield_10060",
            ),
        ];
        for (patch, field) in rejected {
            for force in [false, true] {
                match svc
                    .save_issue_patch(session(&svc).await, &baseline, patch.clone(), force)
                    .await
                {
                    Err(JiraError::Validation { field_errors, .. }) => {
                        assert!(
                            field_errors.contains_key(field),
                            "{field}: {field_errors:?}"
                        );
                    }
                    other => panic!("{field} (force={force}): expected validation, got {other:?}"),
                }
            }
        }
        assert!(
            storage
                .list_drafts_for_issue(tenant.clone(), baseline.id.clone())
                .await
                .expect("drafts")
                .iter()
                .any(|d| d.kind == DraftKind::IssueEdit && d.payload_json.contains("Green")),
            "the rejected draft is kept"
        );

        // Allowed values and editable fields go through.
        svc.save_issue_patch(
            session(&svc).await,
            &baseline,
            IssuePatch {
                priority_name: Some("High".into()),
                custom_fields: std::collections::BTreeMap::from([(
                    "customfield_10060".into(),
                    json!({ "value": "Blue" }),
                )]),
                ..Default::default()
            },
            false,
        )
        .await
        .expect("valid edit");
        server.verify().await;
    }

    #[tokio::test]
    async fn priority_choices_are_the_sites_editmeta_allowed_values() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "fields": {
                    "priority": {
                        "name": "Priority",
                        "allowedValues": [
                            { "id": "10", "name": "P0 - Drop everything" },
                            { "id": "11", "name": "P1" },
                            { "id": "12", "name": "Whenever" }
                        ]
                    }
                }
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;

        let choices = svc
            .priority_choices(&IssueKey::new(LIVE_KEY))
            .await
            .expect("editmeta read");

        assert_eq!(
            choices,
            Some(vec![
                "P0 - Drop everything".to_owned(),
                "P1".to_owned(),
                "Whenever".to_owned()
            ]),
            "in Jira's order"
        );
    }

    #[tokio::test]
    async fn priority_choices_are_none_when_priority_is_not_editable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "fields": { "summary": { "name": "Summary", "required": true } }
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;

        let choices = svc
            .priority_choices(&IssueKey::new(LIVE_KEY))
            .await
            .expect("editmeta read");

        assert_eq!(choices, None);
    }

    #[tokio::test]
    async fn priority_choices_are_not_read_offline() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "fields": {} })))
            .with_priority(1)
            .expect(0)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.set_offline(true).await;

        let err = svc
            .priority_choices(&IssueKey::new(LIVE_KEY))
            .await
            .expect_err("offline");

        assert!(matches!(err, JiraError::Offline { .. }), "{err:?}");
        server.verify().await;
    }

    #[tokio::test]
    async fn edit_fails_closed_when_editmeta_cannot_be_read() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")))
            .respond_with(ResponseTemplate::new(403))
            .with_priority(1)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        let err = svc
            .save_issue_patch(
                session(&svc).await,
                &baseline,
                IssuePatch {
                    summary: Some("Unverified edit".into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .expect_err("no editmeta, no write");
        assert!(matches!(err, JiraError::Forbidden(_)), "{err:?}");
        assert!(
            storage
                .list_drafts_for_issue(tenant, baseline.id)
                .await
                .expect("drafts")
                .iter()
                .any(|d| d.kind == DraftKind::IssueEdit && d.payload_json.contains("Unverified"))
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn assignee_only_edit_does_not_depend_on_editmeta() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/editmeta")))
            .respond_with(ResponseTemplate::new(403))
            .with_priority(1)
            .expect(0)
            .mount(&server)
            .await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/assignee")))
            .and(wiremock::matchers::body_json(
                json!({ "accountId": "acc-me" }),
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let (svc, _, _, _) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        // Assignment uses PUT /assignee (Assign Issues permission), not the edit screen.
        svc.save_issue_patch(
            session(&svc).await,
            &baseline,
            IssuePatch {
                assignee_account_id: Some(Some(UserAccountId::new("acc-me"))),
                ..Default::default()
            },
            false,
        )
        .await
        .expect("assign without edit permission");
        server.verify().await;
    }

    #[tokio::test]
    async fn empty_patch_returns_baseline_without_contacting_jira() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;
        let before = request_count(&server).await;

        let unchanged = svc
            .save_issue_patch(session(&svc).await, &baseline, IssuePatch::default(), false)
            .await
            .expect("no-op");
        assert_eq!(unchanged, baseline);
        assert_eq!(request_count(&server).await, before);
    }

    #[tokio::test]
    async fn rejected_write_is_sent_once_and_draft_is_retained() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        let err = svc
            .save_issue_patch(
                session(&svc).await,
                &baseline,
                IssuePatch {
                    summary: Some("Keep me".into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .expect_err("server failure");
        // A 503 on a write leaves its outcome unknown (issue #11).
        assert!(matches!(err, JiraError::AmbiguousMutation(_)), "{err:?}");
        assert!(
            storage
                .list_drafts_for_issue(tenant, baseline.id)
                .await
                .expect("drafts")
                .iter()
                .any(|d| d.kind == DraftKind::IssueEdit && d.payload_json.contains("Keep me"))
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn ambiguous_write_timeout_is_not_retried_and_draft_is_retained() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(204).set_delay(Duration::from_secs(2)))
            .expect(1)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        // Swap in a client with a short timeout so the write times out quickly.
        let cfg = JiraCloudConfig::for_site(tenant.site_id.clone(), &server.uri())
            .expect("cfg")
            .with_request_timeout(Duration::from_millis(300));
        let fast = JiraCloudClient::new(
            cfg,
            JiraAuth::PersonalBasic {
                email: "dev@example.com".into(),
                token: SecretToken::new("test-token"),
            },
        )
        .expect("client");
        svc.session.write().await.gateway = Arc::new(fast);

        let err = svc
            .save_issue_patch(
                session(&svc).await,
                &baseline,
                IssuePatch {
                    summary: Some("Maybe applied".into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .expect_err("ambiguous");
        assert!(matches!(err, JiraError::AmbiguousMutation(_)));
        assert!(
            storage
                .list_drafts_for_issue(tenant, baseline.id).await
                .expect("drafts")
                .iter()
                .any(|d| d.kind == DraftKind::IssueEdit && d.payload_json.contains("Maybe applied"))
        );
        server.verify().await;
    }

    // ---------------------------------------------------------------------
    // Workflow transitions
    // ---------------------------------------------------------------------

    fn transition_request(id: &str) -> TransitionRequest {
        TransitionRequest {
            transition_id: TransitionId::new(id),
            fields: Default::default(),
            comment_adf: None,
        }
    }

    #[tokio::test]
    async fn transition_is_refetched_and_stale_choice_is_rejected_without_posting() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/transitions")))
            .and(wiremock::matchers::query_param("expand", "transitions.fields"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "transitions": [{
                    "id": "21",
                    "name": "In Progress",
                    "to": { "id": "3", "name": "In Progress", "statusCategory": { "key": "indeterminate" } }
                }]
            })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/transitions")))
            .and(wiremock::matchers::body_partial_json(
                json!({ "transition": { "id": "21" } }),
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/transitions")))
            .and(wiremock::matchers::body_partial_json(
                json!({ "transition": { "id": "31" } }),
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&server)
            .await;
        let (svc, _, _, _) = connect_live(&server).await;
        let key = IssueKey::new(LIVE_KEY);

        // "Done" (31) was offered earlier but has since disappeared from the workflow.
        match svc
            .execute_transition(
                session(&svc).await,
                &live_site(),
                &key,
                transition_request("31"),
            )
            .await
        {
            Err(JiraError::Validation { message, .. }) => {
                assert!(message.contains("no longer available"), "{message}");
            }
            other => panic!("expected a stale-transition validation error, got {other:?}"),
        }

        svc.execute_transition(
            session(&svc).await,
            &live_site(),
            &key,
            transition_request("21"),
        )
        .await
        .expect("still-available transition is posted");
        server.verify().await;
    }

    // ---------------------------------------------------------------------
    // Comments
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn comment_validation_and_draft_cleared_after_success() {
        let (svc, storage, _) = demo_service().await;
        let tenant = svc.active_tenant().await;
        let issue = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("detail")
            .issue;

        assert!(matches!(
            svc.add_comment(session(&svc).await, &issue, "   \n ").await,
            Err(JiraError::Validation { .. })
        ));

        let comment = svc
            .add_comment(session(&svc).await, &issue, "  Looks good  ")
            .await
            .expect("comment");
        assert_eq!(comment.issue_id, issue.id);
        assert!(
            storage
                .list_drafts_for_issue(tenant, issue.id)
                .await
                .expect("drafts")
                .iter()
                .all(|d| d.kind != DraftKind::Comment)
        );
    }

    #[tokio::test]
    async fn failed_comment_is_sent_once_and_draft_is_retained() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("POST"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/comment")))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;

        assert!(
            svc.add_comment(session(&svc).await, &baseline, "Unsent reply")
                .await
                .is_err()
        );
        assert!(
            storage
                .list_drafts_for_issue(tenant, baseline.id)
                .await
                .expect("drafts")
                .iter()
                .any(|d| d.kind == DraftKind::Comment && d.payload_json.contains("Unsent reply"))
        );
        server.verify().await;
    }

    // ---------------------------------------------------------------------
    // Writes Jira confirmed stay successful when local follow-up work fails
    // ---------------------------------------------------------------------

    /// The live issue as Jira might return it after being recreated under the same
    /// key. Caching it collides with the stored copy's key, so the upsert fails.
    fn live_issue_json_with_new_id() -> Value {
        let mut issue = live_issue_json();
        issue["id"] = json!("50999");
        issue
    }

    /// Makes every later `GET issue/{LIVE_KEY}` answer `response`, overriding the
    /// handshake mock.
    async fn override_issue_read(server: &MockServer, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(response)
            .with_priority(1)
            .mount(server)
            .await;
    }

    async fn mount_transition_21(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/transitions")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "transitions": [{
                    "id": "21",
                    "name": "Start",
                    "to": { "id": "3", "name": "In Progress", "statusCategory": { "key": "indeterminate" } }
                }]
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/transitions")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(server)
            .await;
    }

    async fn has_draft(
        storage: &SqliteStorage,
        tenant: &TenantKey,
        issue: &Issue,
        kind: DraftKind,
    ) -> bool {
        storage
            .list_drafts_for_issue(tenant.clone(), issue.id.clone())
            .await
            .expect("drafts")
            .iter()
            .any(|d| d.kind == kind)
    }

    #[tokio::test]
    async fn confirmed_patch_is_applied_to_the_baseline_when_jira_cannot_be_reread() {
        let mut baseline = DemoJiraGateway::seeded()
            .issue("ARCH-124")
            .await
            .expect("seeded issue");
        baseline.priority = Some(Priority {
            id: "3".into(),
            name: "Medium".into(),
            icon_url: Some("https://example.test/medium.svg".into()),
        });
        let untouched = baseline.clone();

        let same_priority = with_patch_applied(
            &baseline,
            &IssuePatch {
                priority_name: Some("Medium".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            same_priority, untouched,
            "an unchanged value keeps its details"
        );

        let mut custom_fields = std::collections::BTreeMap::new();
        custom_fields.insert("customfield_10050".to_owned(), json!("Platform"));
        let patched = with_patch_applied(
            &baseline,
            &IssuePatch {
                summary: Some("Renamed".into()),
                description_adf: Some(json!({ "type": "doc", "version": 1, "content": [] })),
                priority_name: Some("High".into()),
                labels: Some(vec!["backend".into()]),
                assignee_account_id: Some(Some(UserAccountId::new("acc-new"))),
                custom_fields,
            },
        );
        assert_eq!(patched.summary, "Renamed");
        assert_eq!(
            patched.description_adf,
            Some(json!({ "type": "doc", "version": 1, "content": [] }))
        );
        assert_eq!(
            patched.priority.as_ref().map(|p| p.name.as_str()),
            Some("High")
        );
        assert_eq!(patched.labels, vec!["backend".to_owned()]);
        assert_eq!(
            patched.assignee.as_ref().map(|a| a.account_id.as_str()),
            Some("acc-new")
        );
        assert_eq!(
            patched.custom_fields.get("customfield_10050"),
            Some(&json!("Platform"))
        );
        assert_eq!(patched.key, baseline.key);
        assert_eq!(patched.status, baseline.status);

        let unassigned = with_patch_applied(
            &baseline,
            &IssuePatch {
                assignee_account_id: Some(None),
                ..Default::default()
            },
        );
        assert_eq!(unassigned.assignee, None);
    }

    #[tokio::test]
    async fn posted_comment_is_a_success_and_clears_the_draft_even_if_caching_fails() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("POST"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}/comment")))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "70001",
                "body": { "type": "doc", "version": 1, "content": [] },
                "created": "2026-12-07T10:00:00.000+0000",
                "updated": "2026-12-07T10:00:00.000+0000"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        // The issue has left the cache since it was opened, so the cached comment
        // has no parent row and the local write fails after Jira accepted it.
        let mut issue = live_baseline(&svc).await;
        issue.id = IssueId::new("50404");

        let comment = svc
            .add_comment(session(&svc).await, &issue, "Posted once")
            .await
            .expect("Jira accepted the comment");
        assert_eq!(comment.id.as_str(), "70001");
        assert!(!has_draft(&storage, &tenant, &issue, DraftKind::Comment).await);
        server.verify().await;
    }

    #[tokio::test]
    async fn saved_edit_is_a_success_when_the_refresh_afterwards_fails() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;
        let patch = IssuePatch {
            summary: Some("Renamed".into()),
            ..Default::default()
        };
        // A draft left by an earlier failed attempt is settled by this save.
        svc.persist_edit_draft(
            &tenant,
            CachePolicy::FullSelectedProjects,
            &baseline,
            &patch,
        )
        .await
        .expect("draft");
        override_issue_read(&server, ResponseTemplate::new(404)).await;

        let saved = svc
            .save_issue_patch(session(&svc).await, &baseline, patch, true)
            .await
            .expect("Jira accepted the edit");
        assert_eq!(saved.key, baseline.key);
        assert_eq!(saved.summary, "Renamed");
        assert!(!has_draft(&storage, &tenant, &baseline, DraftKind::IssueEdit).await);
        server.verify().await;
    }

    #[tokio::test]
    async fn saved_edit_is_a_success_when_caching_the_refreshed_issue_fails() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("PUT"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let (svc, _, _, _) = connect_live(&server).await;
        let baseline = live_baseline(&svc).await;
        override_issue_read(
            &server,
            ResponseTemplate::new(200).set_body_json(live_issue_json_with_new_id()),
        )
        .await;

        let saved = svc
            .save_issue_patch(
                session(&svc).await,
                &baseline,
                IssuePatch {
                    summary: Some("Renamed".into()),
                    ..Default::default()
                },
                true,
            )
            .await
            .expect("Jira accepted the edit");
        assert_eq!(
            saved.id.as_str(),
            "50999",
            "the refreshed issue is returned"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn transition_is_a_success_when_the_refresh_afterwards_fails() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_transition_21(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        live_baseline(&svc).await;
        override_issue_read(&server, ResponseTemplate::new(404)).await;

        let moved = svc
            .execute_transition(
                session(&svc).await,
                &live_site(),
                &IssueKey::new(LIVE_KEY),
                transition_request("21"),
            )
            .await
            .expect("Jira accepted the transition");
        assert_eq!(moved.key.as_str(), LIVE_KEY);
        assert_eq!(moved.status.name, "In Progress");
        server.verify().await;
    }

    #[tokio::test]
    async fn uncached_transition_is_a_success_when_the_refresh_afterwards_fails() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_transition_21(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        // Nothing is cached: the issue can be read once, then no longer.
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(live_issue_json()))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{LIVE_KEY}")))
            .respond_with(ResponseTemplate::new(404))
            .with_priority(2)
            .mount(&server)
            .await;

        let moved = svc
            .execute_transition(
                session(&svc).await,
                &live_site(),
                &IssueKey::new(LIVE_KEY),
                transition_request("21"),
            )
            .await
            .expect("Jira accepted the transition");
        assert_eq!(moved.key.as_str(), LIVE_KEY);
        assert_eq!(moved.status.name, "In Progress");
        server.verify().await;
    }

    #[tokio::test]
    async fn transition_is_a_success_when_caching_the_refreshed_issue_fails() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_transition_21(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        live_baseline(&svc).await;
        override_issue_read(
            &server,
            ResponseTemplate::new(200).set_body_json(live_issue_json_with_new_id()),
        )
        .await;

        let moved = svc
            .execute_transition(
                session(&svc).await,
                &live_site(),
                &IssueKey::new(LIVE_KEY),
                transition_request("21"),
            )
            .await
            .expect("Jira accepted the transition");
        assert_eq!(
            moved.id.as_str(),
            "50999",
            "the refreshed issue is returned"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn created_issue_is_a_success_when_caching_it_fails() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({ "id": "50999", "key": LIVE_KEY })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let (svc, _, _, _) = connect_live(&server).await;
        live_baseline(&svc).await;
        override_issue_read(
            &server,
            ResponseTemplate::new(200).set_body_json(live_issue_json_with_new_id()),
        )
        .await;

        let created = svc
            .create_issue(
                session(&svc).await,
                &site_id(&svc).await,
                CreateIssueRequest {
                    project_key: ProjectKey::new("ARCH"),
                    issue_type_name: "Task".into(),
                    issue_type_id: None,
                    parent_key: None,
                    summary: "Live ticket".into(),
                    description_adf: None,
                    priority_name: None,
                    labels: Vec::new(),
                    fields: Default::default(),
                },
            )
            .await
            .expect("Jira created the issue");
        assert_eq!(created.key.as_str(), LIVE_KEY);
        server.verify().await;
    }

    // ---------------------------------------------------------------------
    // Creating issues (#107)
    // ---------------------------------------------------------------------

    fn new_issue(project: &str, type_id: &str, summary: &str) -> CreateIssueRequest {
        CreateIssueRequest {
            project_key: ProjectKey::new(project),
            issue_type_name: String::new(),
            issue_type_id: Some(type_id.into()),
            parent_key: None,
            summary: summary.into(),
            description_adf: None,
            priority_name: None,
            labels: Vec::new(),
            fields: Default::default(),
        }
    }

    async fn site_id(svc: &WorkspaceService) -> SiteId {
        svc.connection_snapshot().await.site.site_id
    }

    /// A new issue is checked against its type's create screen before anything is sent: a
    /// required field left empty or a field the type does not offer is refused, by field.
    #[tokio::test]
    async fn a_new_issue_is_checked_against_its_types_fields() {
        let (svc, _, _) = demo_service().await;
        let site = site_id(&svc).await;
        let mut bug = new_issue("ARCH", "bug", "Login fails");
        let Err(JiraError::Validation { field_errors, .. }) = svc
            .create_issue(session(&svc).await, &site, bug.clone())
            .await
        else {
            panic!("a bug needs a priority");
        };
        assert!(field_errors.contains_key("priority"), "{field_errors:?}");

        bug.priority_name = Some("High".into());
        let mut sneaky = bug.clone();
        sneaky.fields.insert("customfield_99999".into(), json!("x"));
        let Err(JiraError::Validation { field_errors, .. }) =
            svc.create_issue(session(&svc).await, &site, sneaky).await
        else {
            panic!("a field the type does not offer is refused");
        };
        assert!(field_errors.contains_key("customfield_99999"));

        let created = svc
            .create_issue(session(&svc).await, &site, bug)
            .await
            .expect("created");
        assert_eq!(created.issue_type.name, "Bug");
        assert_eq!(created.summary, "Login fails");
    }

    /// Without a type id there is nothing to check `fields` against, so any are refused.
    #[tokio::test]
    async fn a_new_issue_without_a_type_id_sets_no_extra_fields() {
        let (svc, _, _) = demo_service().await;
        let mut request = new_issue("ARCH", "task", "Untyped");
        request.issue_type_id = None;
        request.issue_type_name = "Task".into();
        request
            .fields
            .insert("customfield_10010".into(), json!("x"));
        let result = svc
            .create_issue(session(&svc).await, &site_id(&svc).await, request)
            .await;
        assert!(
            matches!(&result, Err(JiraError::Validation { field_errors, .. }) if field_errors.contains_key("customfield_10010")),
            "{result:?}"
        );
    }

    /// A new issue started before the site changed is refused, and nothing reaches the new
    /// site.
    #[tokio::test]
    async fn a_new_issue_from_an_earlier_session_is_refused() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _) = demo_service().await;
        let demo_session = session(&svc).await;
        let demo_site = site_id(&svc).await;
        connect_to(&svc, &server).await;
        let before = request_count(&server).await;

        let result = svc
            .create_issue(demo_session, &demo_site, new_issue("ARCH", "task", "Stray"))
            .await;
        assert!(
            matches!(&result, Err(JiraError::WrongSiteForNewIssue { project_key }) if project_key == "ARCH"),
            "{result:?}"
        );
        assert_eq!(request_count(&server).await, before, "nothing was sent");
        let message = JiraError::WrongSiteForNewIssue {
            project_key: "ARCH".into(),
        }
        .actionable_message();
        assert!(message.contains("nothing was sent"), "{message}");
    }

    /// Offline, a new issue is not sent but kept as the project's draft, which can be read
    /// back, replaced and discarded.
    #[tokio::test]
    async fn an_offline_new_issue_is_kept_as_a_draft() {
        let (svc, _, _) = full_content_demo_service().await;
        let site = site_id(&svc).await;
        let arch = ProjectKey::new("ARCH");
        assert_eq!(
            svc.new_issue_draft(&arch, None).await.expect("none yet"),
            None
        );
        svc.set_offline(true).await;
        let request = new_issue("ARCH", "story", "Typed on the train");
        let result = svc
            .create_issue(session(&svc).await, &site, request.clone())
            .await;
        assert!(
            matches!(result, Err(JiraError::Offline { .. })),
            "{result:?}"
        );
        assert_eq!(
            svc.new_issue_draft(&arch, None).await.expect("draft"),
            Some(request.clone())
        );
        assert_eq!(
            svc.new_issue_draft(&ProjectKey::new("PLAT"), None)
                .await
                .expect("other project"),
            None,
            "drafts are kept per project"
        );

        svc.set_offline(false).await;
        svc.create_issue(session(&svc).await, &site, request)
            .await
            .expect("created once online");
        assert_eq!(
            svc.new_issue_draft(&arch, None).await.expect("read"),
            None,
            "a created issue's draft is removed"
        );

        let typed = new_issue("ARCH", "task", "Half typed");
        svc.save_new_issue_draft(session(&svc).await, &site, &typed)
            .await
            .expect("save");
        assert!(
            svc.save_new_issue_draft(Generation(u64::MAX), &site, &typed)
                .await
                .is_err(),
            "a draft from an earlier session is not kept"
        );
        assert_eq!(
            svc.new_issue_draft(&arch, None).await.expect("read"),
            Some(typed)
        );
        svc.discard_new_issue_draft(&arch, None)
            .await
            .expect("discard");
        assert_eq!(svc.new_issue_draft(&arch, None).await.expect("read"), None);
    }

    /// The draft is kept before anything else is asked of Jira, so it survives a failure to
    /// read the type's fields, or a check the request fails.
    #[tokio::test]
    async fn a_new_issue_is_kept_as_a_draft_before_its_fields_are_read() {
        let (svc, _, _) = demo_service().await;
        let request = new_issue("ARCH", "nope", "Unknown type");
        let result = svc
            .create_issue(session(&svc).await, &site_id(&svc).await, request.clone())
            .await;
        assert!(matches!(result, Err(JiraError::NotFound(_))), "{result:?}");
        assert_eq!(
            svc.new_issue_draft(&ProjectKey::new("ARCH"), None)
                .await
                .expect("draft"),
            Some(request)
        );
    }

    /// Answers `POST /issue` with a gateway timeout, which leaves it unknown whether Jira
    /// created the issue, and `search` with `found` for the reconciling search, which asks for
    /// the user's recent issues in the project.
    fn blocks_type() -> IssueLinkType {
        IssueLinkType {
            id: "10000".into(),
            name: "Blocks".into(),
            inward: "is blocked by".into(),
            outward: "blocks".into(),
        }
    }

    /// "ARCH-1 blocks ARCH-2".
    fn arch_1_blocks_arch_2() -> NewIssueLink {
        NewIssueLink {
            issue_key: IssueKey::new("ARCH-1"),
            link_type: blocks_type(),
            direction: LinkDirection::Outward,
            other_key: IssueKey::new("ARCH-2"),
        }
    }

    /// `key` on a mock site, listing a Blocks link to ARCH-2 on its `side`
    /// (`outwardIssue` for "blocks"), or none.
    fn issue_with_link_json(key: &str, side: Option<&str>) -> Value {
        let links = match side {
            Some(side) => json!([{
                "id": "20001",
                "type": { "id": "10000", "inward": "is blocked by", "outward": "blocks" },
                side: { "key": "ARCH-2" }
            }]),
            None => json!([]),
        };
        json!({
            "id": "40001",
            "key": key,
            "fields": {
                "summary": "Linked",
                "project": { "id": "10001", "key": "ARCH" },
                "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "id": "10", "name": "Task", "subtask": false },
                "labels": [],
                "issuelinks": links
            }
        })
    }

    /// A live site answering the link with `status`, whose ARCH-1 lists a link on `side`.
    async fn live_link_site(status: u16, side: Option<&str>) -> (MockServer, WorkspaceService) {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issueLink"))
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(issue_with_link_json("ARCH-1", side)),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        let (svc, _, _, _) = connect_live(&server).await;
        (server, svc)
    }

    /// A link is refused, before anything is sent, offline, from an earlier session, and
    /// from an issue to itself.
    #[tokio::test]
    async fn a_link_is_refused_before_sending_when_it_cannot_be_made() {
        let (svc, _, _) = demo_service().await;
        let site = site_id(&svc).await;
        let link = NewIssueLink {
            issue_key: IssueKey::new("ARCH-124"),
            other_key: IssueKey::new("ARCH-118"),
            ..arch_1_blocks_arch_2()
        };
        let earlier = svc
            .link_issue(Generation(u64::MAX), &site, link.clone())
            .await;
        assert!(
            matches!(earlier, Err(JiraError::WrongSite { .. })),
            "{earlier:?}"
        );
        let to_itself = svc
            .link_issue(
                session(&svc).await,
                &site,
                NewIssueLink {
                    other_key: IssueKey::new("ARCH-124"),
                    ..link.clone()
                },
            )
            .await;
        assert!(
            matches!(to_itself, Err(JiraError::Validation { .. })),
            "{to_itself:?}"
        );
        svc.set_offline(true).await;
        let offline = svc.link_issue(session(&svc).await, &site, link).await;
        assert!(
            matches!(offline, Err(JiraError::Offline { .. })),
            "{offline:?}"
        );
    }

    /// Boards are listed for the project asked about, and offline nothing is asked (#29).
    #[tokio::test]
    async fn boards_are_listed_for_a_project_and_refused_offline() {
        let (svc, _, _) = demo_service().await;
        let boards = svc.project_boards(&ProjectKey::new("ARCH")).await;
        assert_eq!(
            boards
                .expect("boards")
                .iter()
                .map(|b| b.id)
                .collect::<Vec<_>>(),
            vec![84, 92]
        );
        let none = svc.project_boards(&ProjectKey::new("PLAT")).await;
        assert_eq!(none.expect("boards"), Vec::new());

        svc.set_offline(true).await;
        let offline = svc.project_boards(&ProjectKey::new("ARCH")).await;
        assert!(
            matches!(offline, Err(JiraError::Offline { .. })),
            "{offline:?}"
        );
    }

    /// A link Jira confirms is read back on both issues, cached on this device, and reported
    /// as shown.
    #[tokio::test]
    async fn a_link_is_read_back_on_both_issues() {
        let (svc, storage, _) = demo_service().await;
        let types = svc.link_types().await.expect("types");
        let link = NewIssueLink {
            issue_key: IssueKey::new("ARCH-126"),
            link_type: types
                .into_iter()
                .find(|t| t.name == "Blocks")
                .expect("Blocks"),
            direction: LinkDirection::Outward,
            other_key: IssueKey::new("ARCH-112"),
        };
        let result = svc
            .link_issue(session(&svc).await, &site_id(&svc).await, link)
            .await
            .expect("linked");
        assert_eq!(result.shown, LinkFound::AsAsked);
        let issue = result.issue.expect("re-read");
        assert!(
            issue
                .links
                .iter()
                .any(|l| l.target_key.as_str() == "ARCH-112")
        );
        let other = result.other.expect("other re-read");
        assert!(
            other
                .links
                .iter()
                .any(|l| l.target_key.as_str() == "ARCH-126")
        );
        let tenant = svc.active_tenant().await;
        for (on, to) in [("ARCH-126", "ARCH-112"), ("ARCH-112", "ARCH-126")] {
            let cached = storage
                .get_issue_by_key(tenant.clone(), IssueKey::new(on))
                .await
                .expect("lookup")
                .expect("cached");
            assert!(
                cached.links.iter().any(|l| l.target_key.as_str() == to),
                "{on} is cached with its link to {to}"
            );
        }
    }

    /// When Jira does not confirm a link, it is not sent again: the issue's links are read,
    /// and a link found there is taken as made.
    #[tokio::test]
    async fn an_ambiguous_link_found_on_the_issue_is_made() {
        let (server, svc) = live_link_site(504, Some("outwardIssue")).await;
        let result = svc
            .link_issue(
                session(&svc).await,
                &site_id(&svc).await,
                arch_1_blocks_arch_2(),
            )
            .await
            .expect("found");
        assert_eq!(result.shown, LinkFound::AsAsked);
        server.verify().await;
    }

    /// A link Jira did not confirm and the issue does not show stays unknown.
    #[tokio::test]
    async fn an_ambiguous_link_not_found_says_to_check_first() {
        let (server, svc) = live_link_site(504, None).await;
        let result = svc
            .link_issue(
                session(&svc).await,
                &site_id(&svc).await,
                arch_1_blocks_arch_2(),
            )
            .await;
        let Err(JiraError::AmbiguousMutation(why)) = result else {
            panic!("{result:?}");
        };
        assert!(
            why.contains("ARCH-1") && why.contains("before linking"),
            "{why}"
        );
        server.verify().await;
    }

    /// Should Jira record a link the other way round from the one asked for, the result
    /// says so, rather than that it was made as asked.
    #[tokio::test]
    async fn a_link_recorded_the_other_way_round_is_reported() {
        let (_server, svc) = live_link_site(201, Some("inwardIssue")).await;
        let result = svc
            .link_issue(
                session(&svc).await,
                &site_id(&svc).await,
                arch_1_blocks_arch_2(),
            )
            .await
            .expect("confirmed");
        assert_eq!(result.shown, LinkFound::Reversed);
    }

    async fn mount_ambiguous_create(server: &MockServer, found: Value) {
        Mock::given(method("POST"))
            .and(path("/rest/api/3/issue"))
            .respond_with(ResponseTemplate::new(504))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(wiremock::matchers::body_string_contains(
                "creator = currentUser()",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [found],
                "isLast": true
            })))
            .with_priority(1)
            .expect(1)
            .mount(server)
            .await;
    }

    /// An issue the reconciling search finds, created just now.
    fn reconciled_issue_json(summary: &str, type_id: &str) -> Value {
        json!({
            "id": "50777",
            "key": "ARCH-777",
            "fields": {
                "created": jira_time(Utc::now()),
                "summary": summary,
                "project": { "id": "10001", "key": "ARCH" },
                "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "id": type_id, "name": "Task", "subtask": false },
                "labels": []
            }
        })
    }

    /// A child issue's draft is kept apart from its project's, and from another parent's, so
    /// neither shows in the other's form, and discarding one leaves the others.
    #[tokio::test]
    async fn a_child_issues_draft_is_kept_apart_from_its_projects() {
        let (svc, _, _) = full_content_demo_service().await;
        let site = site_id(&svc).await;
        let arch = ProjectKey::new("ARCH");
        let epic = IssueKey::new("ARCH-125");
        let story = IssueKey::new("ARCH-124");
        let top = new_issue("ARCH", "story", "At the top");
        let child = CreateIssueRequest {
            parent_key: Some(epic.clone()),
            ..new_issue("ARCH", "story", "Under the epic")
        };
        for request in [&top, &child] {
            svc.save_new_issue_draft(session(&svc).await, &site, request)
                .await
                .expect("kept");
        }
        assert_eq!(
            svc.new_issue_draft(&arch, None).await.expect("read"),
            Some(top.clone())
        );
        assert_eq!(
            svc.new_issue_draft(&arch, Some(&epic)).await.expect("read"),
            Some(child)
        );
        assert_eq!(
            svc.new_issue_draft(&arch, Some(&story))
                .await
                .expect("read"),
            None
        );

        svc.discard_new_issue_draft(&arch, Some(&epic))
            .await
            .expect("discarded");
        assert_eq!(
            svc.new_issue_draft(&arch, Some(&epic)).await.expect("read"),
            None
        );
        assert_eq!(
            svc.new_issue_draft(&arch, None).await.expect("read"),
            Some(top)
        );
    }

    /// An issue found by the search with the same parent is taken for a child issue Jira
    /// did not confirm.
    #[tokio::test]
    async fn an_ambiguous_child_create_finds_the_child_jira_created() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let mut child = reconciled_issue_json("Created once", "10");
        child["fields"]["parent"] = json!({ "key": "ARCH-1" });
        mount_ambiguous_create(&server, child).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_create_fields(&server).await;

        let request = CreateIssueRequest {
            parent_key: Some(IssueKey::new("ARCH-1")),
            ..new_issue("ARCH", "10", "Created once")
        };
        let created = svc
            .create_issue(session(&svc).await, &site_id(&svc).await, request)
            .await
            .expect("the child Jira created is found");
        assert_eq!(created.parent_key, Some(IssueKey::new("ARCH-1")));
    }

    /// An issue found by the search is not taken for a child issue unless it has the same
    /// parent.
    #[tokio::test]
    async fn an_ambiguous_child_create_needs_the_same_parent() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_ambiguous_create(&server, reconciled_issue_json("Created once", "10")).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_create_fields(&server).await;

        let request = CreateIssueRequest {
            parent_key: Some(IssueKey::new("ARCH-1")),
            ..new_issue("ARCH", "10", "Created once")
        };
        let result = svc
            .create_issue(session(&svc).await, &site_id(&svc).await, request)
            .await;
        assert!(
            matches!(result, Err(JiraError::AmbiguousMutation(_))),
            "{result:?}"
        );
    }

    /// When Jira does not say whether it created the issue, the create is not sent again: a
    /// search for the user's recent issues in the project finds the one it did create.
    #[tokio::test]
    async fn an_ambiguous_create_finds_the_issue_jira_created() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_ambiguous_create(&server, reconciled_issue_json("Created once", "10")).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_create_fields(&server).await;

        let created = svc
            .create_issue(
                session(&svc).await,
                &site_id(&svc).await,
                new_issue("ARCH", "10", "Created once"),
            )
            .await
            .expect("the issue Jira created is found");
        assert_eq!(created.key.as_str(), "ARCH-777");
        server.verify().await;
    }

    /// A found issue whose creation time cannot be read is not taken for the one sent: it
    /// cannot be shown to be no older than the request (#24). The outcome stays unknown.
    #[tokio::test]
    async fn an_ambiguous_create_does_not_take_an_issue_of_unknown_age() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let mut found = reconciled_issue_json("Created once", "10");
        found["fields"]["created"] = json!("garbage");
        mount_ambiguous_create(&server, found).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_create_fields(&server).await;

        let result = svc
            .create_issue(
                session(&svc).await,
                &site_id(&svc).await,
                new_issue("ARCH", "10", "Created once"),
            )
            .await;
        assert!(
            matches!(result, Err(JiraError::AmbiguousMutation(_))),
            "{result:?}"
        );
    }

    /// When the search finds no matching issue, the outcome stays unknown: nothing is sent
    /// again, the draft is kept and the user is told to check before submitting again.
    #[tokio::test]
    async fn an_ambiguous_create_not_found_keeps_the_draft_and_says_so() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_ambiguous_create(&server, reconciled_issue_json("Something else", "10")).await;
        let (svc, _, _, _) = connect_live_with(&server, CachePolicy::FullSelectedProjects).await;
        mount_create_fields(&server).await;

        let request = new_issue("ARCH", "10", "Maybe created");
        let result = svc
            .create_issue(session(&svc).await, &site_id(&svc).await, request.clone())
            .await;
        let Err(JiraError::AmbiguousMutation(message)) = &result else {
            panic!("the outcome is unknown: {result:?}");
        };
        assert!(message.contains("ARCH"), "{message}");
        assert_eq!(
            svc.new_issue_draft(&ProjectKey::new("ARCH"), None)
                .await
                .expect("draft"),
            Some(request)
        );
        server.verify().await;
    }

    /// An issue with the same summary and type that the user created before this one was sent
    /// is not taken for it: the outcome stays unknown.
    #[tokio::test]
    async fn an_ambiguous_create_does_not_take_an_older_identical_issue_for_it() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let mut older = reconciled_issue_json("Created once", "10");
        older["fields"]["created"] = json!(
            (Utc::now() - chrono::Duration::hours(1))
                .format("%Y-%m-%dT%H:%M:%S%.3f%z")
                .to_string()
        );
        mount_ambiguous_create(&server, older).await;
        let (svc, _, _, _) = connect_live(&server).await;
        mount_create_fields(&server).await;

        let result = svc
            .create_issue(
                session(&svc).await,
                &site_id(&svc).await,
                new_issue("ARCH", "10", "Created once"),
            )
            .await;
        assert!(
            matches!(result, Err(JiraError::AmbiguousMutation(_))),
            "{result:?}"
        );
        server.verify().await;
    }

    /// Create fields for type `10` in ARCH: only the summary is required.
    async fn mount_create_fields(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/createmeta/ARCH/issuetypes/10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "startAt": 0, "maxResults": 50, "total": 3,
                "fields": [
                    { "fieldId": "project", "name": "Project", "required": true },
                    { "fieldId": "issuetype", "name": "Issue type", "required": true },
                    { "fieldId": "summary", "name": "Summary", "required": true }
                ]
            })))
            .mount(server)
            .await;
    }

    // ---------------------------------------------------------------------
    // Demo workspace survives connecting to a real site
    // ---------------------------------------------------------------------

    fn demo_tenant() -> TenantKey {
        TenantKey::new("demo-account", "demo-site")
    }

    /// Seeded demo content as stored locally, reduced to fields that do not depend on
    /// the wall clock (the demo gateway stamps its data relative to `Utc::now()`).
    #[derive(Debug, PartialEq)]
    struct DemoContent {
        projects: Vec<(String, String)>,
        issues: Vec<(String, String, String)>,
        comments: Vec<(String, String, String)>,
        saved_views: Vec<(String, String, String)>,
        indexed_issues: u64,
        indexed_comments: u64,
        projects_indexed: Vec<String>,
        project_states: Vec<(ProjectKey, ProjectIndexState)>,
        comments_complete: bool,
    }

    async fn demo_content(storage: &SqliteStorage) -> DemoContent {
        let tenant = demo_tenant();
        let mut projects: Vec<_> = storage
            .list_projects(tenant.clone())
            .await
            .expect("projects")
            .into_iter()
            .map(|p| (p.key.as_str().to_owned(), p.name))
            .collect();
        projects.sort();
        let mut issue_rows = storage
            .list_issues(tenant.clone(), None, None, 10_000, 0)
            .await
            .expect("issues");
        issue_rows.sort_by(|a, b| a.key.as_str().cmp(b.key.as_str()));
        let mut comments = Vec::new();
        for issue in &issue_rows {
            for c in storage
                .list_comments(tenant.clone(), issue.id.clone())
                .await
                .expect("comments")
            {
                comments.push((
                    issue.key.as_str().to_owned(),
                    c.id.as_str().to_owned(),
                    c.body_adf.to_string(),
                ));
            }
        }
        comments.sort();
        let issues = issue_rows
            .into_iter()
            .map(|i| (i.key.as_str().to_owned(), i.summary, i.status.name))
            .collect();
        let mut saved_views: Vec<_> = storage
            .list_saved_views(tenant.clone())
            .await
            .expect("views")
            .into_iter()
            .map(|v| (v.id.as_str().to_owned(), v.name, v.jql))
            .collect();
        saved_views.sort();
        let cov = storage
            .index_coverage(tenant.clone(), CachePolicy::FullSelectedProjects)
            .await
            .expect("coverage");
        DemoContent {
            projects,
            issues,
            comments,
            saved_views,
            indexed_issues: cov.indexed_issues,
            indexed_comments: cov.indexed_comments,
            projects_indexed: cov.projects_indexed,
            project_states: cov.project_states,
            comments_complete: cov.comments_complete,
        }
    }

    /// Choices the user made while in the demo workspace.
    #[derive(Debug, PartialEq)]
    struct DemoUserState {
        saved_view_names: Vec<String>,
        favourite_projects: Vec<String>,
        favourite_issues: Vec<IssueKey>,
        recent_issues: Vec<IssueKey>,
        drafts: Vec<(DraftKind, String)>,
        preferences: WorkspacePreferences,
        cache_config: CacheConfig,
    }

    async fn demo_user_state(storage: &SqliteStorage) -> DemoUserState {
        let tenant = demo_tenant();
        let mut saved_view_names: Vec<_> = storage
            .list_saved_views(tenant.clone())
            .await
            .expect("views")
            .into_iter()
            .map(|v| v.name)
            .collect();
        saved_view_names.sort();
        let favourite_projects = storage
            .list_projects(tenant.clone())
            .await
            .expect("projects")
            .into_iter()
            .filter(|p| p.is_favourite)
            .map(|p| p.key.as_str().to_owned())
            .collect();
        let arch_124 = storage
            .get_issue_by_key(tenant.clone(), IssueKey::new("ARCH-124"))
            .await
            .expect("lookup")
            .expect("ARCH-124 cached");
        let drafts = storage
            .list_drafts_for_issue(tenant.clone(), arch_124.id)
            .await
            .expect("drafts")
            .into_iter()
            .map(|d| (d.kind, d.payload_json))
            .collect();
        let cache_config = storage
            .list_account_sites()
            .await
            .expect("sites")
            .into_iter()
            .find(|s| s.tenant_key() == tenant)
            .expect("demo site stored")
            .cache_config;
        DemoUserState {
            saved_view_names,
            favourite_projects,
            favourite_issues: storage
                .list_favourite_issues(tenant.clone())
                .await
                .expect("favs"),
            recent_issues: storage
                .list_recent_issues(tenant.clone(), 50)
                .await
                .expect("recents")
                .into_iter()
                .map(|r| r.issue_key)
                .collect(),
            drafts,
            preferences: storage.load_preferences(tenant).await.expect("prefs"),
            cache_config,
        }
    }

    fn custom_demo_cache_config() -> CacheConfig {
        CacheConfig {
            max_age_hours: 24,
            background_sync_secs: 900,
            ..CacheConfig::default()
        }
    }

    fn custom_preferences() -> WorkspacePreferences {
        WorkspacePreferences {
            animate_activity_light: false,
            status_desktop_alerts: true,
            density: ListDensity::Comfortable,
            zebra_stripes: rusty_jira_domain::ZebraStripes::Strong,
            highlights: rusty_jira_domain::HighlightSettings {
                new_issues: false,
                updated_issues: false,
                ..rusty_jira_domain::HighlightSettings::default()
            },
            theme: ThemePreference::Light,
            sidebar_collapsed: true,
            open_tab_keys: vec![IssueKey::new("ARCH-124")],
            active_tab_key: Some(IssueKey::new("ARCH-124")),
            pinned_tab_keys: vec![IssueKey::new("ARCH-124")],
            selected_project_key: Some(ProjectKey::new("ARCH")),
            pane_widths: PaneWidths {
                sidebar: 300,
                issue_panel: 640,
                ..PaneWidths::default()
            },
            layout: rusty_jira_domain::LayoutSettings::default(),
            notifications: rusty_jira_domain::NotificationSettings::default(),
            notification_sources: rusty_jira_domain::NotificationSources::default(),
            last_view: Some(rusty_jira_domain::LastView::MyWork),
            list_sort: rusty_jira_domain::ListSortSettings {
                remember: rusty_jira_domain::RememberListSort::OneForAllLists,
                ..rusty_jira_domain::ListSortSettings::default()
            },
            list_sorts: rusty_jira_domain::RememberedListSorts {
                all_lists: Some((SortField::Summary, SortDirection::Desc)),
                ..rusty_jira_domain::RememberedListSorts::default()
            },
            column_widths: rusty_jira_domain::ColumnWidths {
                key: 120,
                status: 0,
                updated: 60,
            },
        }
    }

    /// Makes every kind of user-owned change the demo workspace supports.
    async fn customise_demo(svc: &WorkspaceService) {
        assert!(svc.connection_snapshot().await.is_demo);
        svc.save_view(
            "My demo view",
            "project = ARCH",
            Some(ProjectKey::new("ARCH")),
        )
        .await
        .expect("save view");
        svc.toggle_project_favourite(session(svc).await, &ProjectKey::new("INT"), true)
            .await
            .expect("favourite project");
        let arch_124 = svc
            .load_issue_detail(&IssueKey::new("ARCH-124"))
            .await
            .expect("detail records a recent issue")
            .issue;
        svc.set_issue_favourite(session(svc).await, &IssueKey::new("ARCH-124"), true)
            .await
            .expect("favourite issue");
        svc.set_offline(true).await;
        assert!(matches!(
            svc.add_comment(
                session(svc).await,
                &arch_124,
                "Demo draft kept across sites"
            )
            .await,
            Err(JiraError::Offline { .. })
        ));
        svc.set_offline(false).await;
        svc.save_preferences(&custom_preferences())
            .await
            .expect("prefs");
        svc.update_cache_config(custom_demo_cache_config())
            .await
            .expect("cache config");
    }

    async fn connect_to(svc: &WorkspaceService, server: &MockServer) {
        let snap = svc
            .connect_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("test-token"),
                None,
            )
            .await
            .expect("connect");
        assert!(!snap.is_demo);
    }

    #[tokio::test]
    async fn seeded_demo_data_survives_connecting_to_a_live_site() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _) = full_content_demo_service().await;
        let before = demo_content(&storage).await;
        assert!(!before.projects.is_empty());
        assert!(!before.issues.is_empty());
        assert!(!before.comments.is_empty());
        assert_eq!(before.saved_views.len(), 3);
        assert!(before.indexed_issues > 0);

        connect_to(&svc, &server).await;
        assert_eq!(
            demo_content(&storage).await,
            before,
            "demo rows stay stored while the live site is active"
        );

        let snap = svc.switch_to_demo().await.expect("switch back");
        assert!(snap.is_demo);
        assert_eq!(demo_content(&storage).await, before);
        assert_eq!(
            svc.list_projects().await.expect("projects").len(),
            before.projects.len()
        );
        assert_eq!(svc.list_saved_views().await.expect("views").len(), 3);
        assert_eq!(
            svc.index_coverage().await.expect("coverage").indexed_issues,
            before.indexed_issues
        );
        assert!(
            svc.load_issue_detail(&IssueKey::new("ARCH-124"))
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn user_owned_demo_state_survives_switching_and_live_sign_out() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _) = demo_service().await;
        customise_demo(&svc).await;
        let before = demo_user_state(&storage).await;
        assert_eq!(before.saved_view_names.len(), 4);
        assert!(before.favourite_projects.contains(&"INT".to_owned()));
        // ARCH-124 marked by the test, ahead of the demo's own favourites.
        assert_eq!(
            before.favourite_issues,
            ["ARCH-124", "PLAT-77", "ARCH-119"].map(IssueKey::new)
        );
        assert!(before.recent_issues.contains(&IssueKey::new("ARCH-124")));
        assert_eq!(before.drafts.len(), 1);
        assert_eq!(before.preferences, custom_preferences());
        assert_eq!(before.cache_config, custom_demo_cache_config());

        connect_to(&svc, &server).await;
        let snap = svc.switch_to_demo().await.expect("switch back");
        assert_eq!(demo_user_state(&storage).await, before);
        assert_eq!(snap.site.cache_config, custom_demo_cache_config());
        assert_eq!(
            svc.load_preferences().await.expect("prefs"),
            custom_preferences()
        );

        connect_to(&svc, &server).await;
        svc.sign_out_and_purge().await.expect("live sign out");
        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(demo_user_state(&storage).await, before);
        assert_eq!(
            svc.connection_snapshot().await.site.cache_config,
            custom_demo_cache_config()
        );
    }

    #[tokio::test]
    async fn demo_data_and_user_state_survive_an_app_restart_with_a_live_site() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, creds) = demo_service().await;
        customise_demo(&svc).await;
        let content_before = demo_content(&storage).await;
        let state_before = demo_user_state(&storage).await;
        connect_to(&svc, &server).await;
        drop(svc);

        // Restart: same database and keyring, so the live site is restored.
        let restarted = WorkspaceService::bootstrap(storage.clone(), creds)
            .await
            .expect("restart");
        restarted.restore_saved_site().await;
        assert!(!restarted.connection_snapshot().await.is_demo);
        assert_eq!(demo_user_state(&storage).await, state_before);

        let snap = restarted.switch_to_demo().await.expect("switch back");
        assert_eq!(snap.site.cache_config, custom_demo_cache_config());
        assert_eq!(demo_content(&storage).await, content_before);
        assert_eq!(demo_user_state(&storage).await, state_before);
    }

    #[tokio::test]
    async fn demo_edits_survive_switching_within_a_session() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _) = full_content_demo_service().await;
        let key = IssueKey::new("ARCH-124");
        let issue = svc.load_issue_detail(&key).await.expect("detail").issue;
        svc.add_comment(
            session(&svc).await,
            &issue,
            "Demo note that must survive switching",
        )
        .await
        .expect("comment");
        let done = svc
            .execute_transition(
                session(&svc).await,
                &demo_tenant().site_id,
                &key,
                TransitionRequest {
                    transition_id: TransitionId::new("31"),
                    fields: std::collections::BTreeMap::from([(
                        "resolution".into(),
                        json!({ "name": "Done" }),
                    )]),
                    comment_adf: None,
                },
            )
            .await
            .expect("transition");
        assert_eq!(done.status.name, "Done");

        connect_to(&svc, &server).await;
        svc.switch_to_demo().await.expect("switch back");

        // The cache is checked first: loading the detail rewrites it from the gateway.
        let tenant = demo_tenant();
        let cached = storage
            .get_issue_by_key(tenant.clone(), key.clone())
            .await
            .expect("lookup")
            .expect("cached");
        assert_eq!(cached.status.name, "Done", "cached status");
        assert!(
            storage
                .list_comments(tenant, cached.id)
                .await
                .expect("comments")
                .iter()
                .any(|c| c.body_adf.to_string().contains("must survive switching")),
            "cached comment"
        );

        let detail = svc.load_issue_detail(&key).await.expect("detail");
        assert_eq!(detail.issue.status.name, "Done", "gateway status");
        assert!(
            detail
                .comments
                .iter()
                .any(|c| c.body_adf.to_string().contains("must survive switching")),
            "gateway comment"
        );
    }

    #[tokio::test]
    async fn purging_the_demo_workspace_reseeds_it() {
        let (svc, storage, _) = demo_service().await;
        let before = demo_content(&storage).await;

        svc.sign_out_and_purge().await.expect("demo purge");

        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(demo_content(&storage).await, before);
        assert_eq!(
            svc.list_projects().await.expect("projects").len(),
            before.projects.len()
        );
        assert_eq!(svc.list_saved_views().await.expect("views").len(), 3);
        assert_eq!(
            svc.index_coverage().await.expect("coverage").indexed_issues,
            before.indexed_issues
        );
    }

    // ---------------------------------------------------------------------
    // Optional MCP
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn enabling_mcp_for_one_tenant_does_not_enable_it_for_another() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _) = demo_service().await;
        svc.configure_mcp(McpConfig {
            enabled: true,
            ..McpConfig::default()
        })
        .await
        .expect("enable MCP for the demo workspace");
        assert!(svc.mcp_config().await.expect("demo settings").enabled);

        svc.connect_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
            None,
        )
        .await
        .expect("connect");
        assert!(
            !svc.mcp_config().await.expect("live settings").enabled,
            "the live site has its own MCP settings"
        );
        match svc.semantic_search("events", None).await {
            Err(JiraError::InvalidConfiguration(msg)) => {
                assert!(msg.contains("disabled"), "{msg}");
            }
            other => panic!("MCP must be disabled on the live site, got {other:?}"),
        }

        svc.switch_to_demo().await.expect("back to demo");
        assert!(
            svc.mcp_config().await.expect("demo settings").enabled,
            "the demo workspace keeps its own opt-in"
        );
    }

    #[tokio::test]
    async fn unreadable_stored_mcp_settings_are_an_error_not_enabled() {
        let (svc, storage, _) = demo_service().await;
        let tenant = svc.connection_snapshot().await.site.tenant_key();
        storage
            .save_mcp_settings(tenant, "{\"enabled\": true, \"endpoint\":".to_owned())
            .await
            .expect("store damaged settings");

        assert!(matches!(svc.mcp_config().await, Err(JiraError::Storage(_))));
        assert!(matches!(
            svc.semantic_search("events", None).await,
            Err(JiraError::Storage(_))
        ));
    }

    #[tokio::test]
    async fn a_stored_endpoint_other_than_rovos_is_refused_at_use() {
        let (svc, storage, _) = demo_service().await;
        let tenant = svc.connection_snapshot().await.site.tenant_key();
        let stored = McpConfig {
            enabled: true,
            endpoint: "https://mcp.example.com/v2/mcp".into(),
            ..McpConfig::default()
        };
        storage
            .save_mcp_settings(
                tenant,
                serde_json::to_string(&stored)
                    .expect("settings json")
                    .to_owned(),
            )
            .await
            .expect("store settings");

        match svc.semantic_search("events", None).await {
            Err(JiraError::InvalidConfiguration(msg)) => {
                assert!(msg.contains("documented Rovo MCP endpoint"), "{msg}");
            }
            other => panic!("another endpoint must be refused, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn signing_out_withdraws_the_tenants_mcp_opt_in() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.configure_mcp(McpConfig {
            enabled: true,
            ..McpConfig::default()
        })
        .await
        .expect("enable MCP for the live site");

        svc.sign_out_and_purge().await.expect("sign out");
        svc.connect_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
            None,
        )
        .await
        .expect("connect again");
        assert!(!svc.mcp_config().await.expect("live settings").enabled);
    }

    #[tokio::test]
    async fn semantic_search_is_disabled_by_default_and_config_is_validated() {
        let (svc, _, _) = demo_service().await;
        assert!(matches!(
            svc.semantic_search("events", None).await,
            Err(JiraError::InvalidConfiguration(_))
        ));

        let insecure = McpConfig {
            enabled: true,
            endpoint: "http://mcp.example.com/v2/mcp".into(),
            ..McpConfig::default()
        };
        assert!(matches!(
            svc.configure_mcp(insecure).await,
            Err(JiraError::InvalidConfiguration(_))
        ));

        svc.configure_mcp(McpConfig {
            enabled: true,
            ..McpConfig::default()
        })
        .await
        .expect("valid config");
        // Still no results. The exact error depends on whether `rusty-jira-mcp-client`
        // was compiled with its `mcp` feature (Cargo feature unification can switch it
        // on from another crate), so branch on the flag the adapter itself was built with.
        let result = svc.semantic_search("events", None).await;
        if rusty_jira_mcp_client::MCP_FEATURE_ENABLED {
            assert!(
                matches!(result, Err(JiraError::Unauthorized(_))),
                "with `mcp` the stub needs an OAuth session: {result:?}"
            );
        } else {
            match result {
                Err(JiraError::InvalidConfiguration(msg)) => {
                    assert!(msg.contains("--features mcp"), "{msg}");
                }
                other => panic!("without `mcp` a rebuild is required, got {other:?}"),
            }
        }
    }

    // ---------------------------------------------------------------------
    // Connection verification (verify before connecting)
    // ---------------------------------------------------------------------

    /// Answers `GET /mypermissions` granting exactly `granted`, reporting every other
    /// checked permission as refused.
    async fn mount_permissions(server: &MockServer, granted: &[RequiredPermission]) {
        let mut permissions = serde_json::Map::new();
        for p in RequiredPermission::ALL {
            permissions.insert(
                p.key().to_owned(),
                json!({ "key": p.key(), "havePermission": granted.contains(&p) }),
            );
        }
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .and(wiremock::matchers::query_param(
                "permissions",
                "BROWSE_PROJECTS,CREATE_ISSUES,EDIT_ISSUES,TRANSITION_ISSUES,ASSIGN_ISSUES,ADD_COMMENTS",
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "permissions": permissions })),
            )
            .mount(server)
            .await;
    }

    async fn verify(svc: &WorkspaceService, server: &MockServer) -> ConnectionCheck {
        svc.verify_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
        )
        .await
        .expect("verify")
    }

    /// Asserts a verification left no trace: still in the demo workspace, no live site
    /// stored, no credential saved, and only the three read-only checks sent to Jira.
    async fn assert_verify_changed_nothing(
        svc: &WorkspaceService,
        storage: &SqliteStorage,
        creds: &InMemoryCredentialStore,
        server: &MockServer,
    ) {
        let snap = svc.connection_snapshot().await;
        assert!(snap.is_demo);
        assert_eq!(snap.site.site_id.as_str(), "demo-site");
        assert_eq!(storage.list_account_sites().await.expect("sites").len(), 1);
        let would_be_tenant = TenantKey::new(LIVE_ACCOUNT, "127.0.0.1");
        for purpose in [
            CredentialPurpose::JiraApiToken,
            CredentialPurpose::JiraOAuthAccess,
        ] {
            assert!(
                creds
                    .load(&would_be_tenant, purpose)
                    .expect("load")
                    .is_none()
            );
        }
        let mut sent: Vec<String> = server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .map(|r| format!("{} {}", r.method, r.url.path()))
            .collect();
        // Credentials are confirmed first; the other two checks run concurrently.
        sent[1..].sort();
        assert_eq!(
            sent,
            vec![
                "GET /rest/api/3/myself",
                "GET /rest/api/3/mypermissions",
                "GET /rest/api/3/project/search",
            ]
        );
    }

    #[tokio::test]
    async fn verify_reports_full_access_without_connecting() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_permissions(&server, &RequiredPermission::ALL).await;
        let (svc, storage, creds) = demo_service().await;

        let check = verify(&svc, &server).await;

        assert_eq!(check.site_url, server.uri());
        assert_eq!(check.site_id.as_str(), "127.0.0.1");
        assert_eq!(check.identity.account_id.as_str(), LIVE_ACCOUNT);
        assert_eq!(check.identity.display_name, "Live Developer");
        assert_eq!(check.visible_projects.as_ref().ok(), Some(&Some(1)));
        let report = check.permissions.as_ref().expect("permissions checked");
        assert!(report.can_read);
        assert!(report.can_write);
        assert!(report.missing.is_empty());
        assert_eq!(
            report
                .grants
                .iter()
                .map(|g| (g.permission, g.granted))
                .collect::<Vec<_>>(),
            RequiredPermission::ALL.map(|p| (p, true)).to_vec()
        );
        assert_verify_changed_nothing(&svc, &storage, &creds, &server).await;
    }

    #[tokio::test]
    async fn verify_with_browse_only_is_read_only_and_lists_what_is_missing() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_permissions(&server, &[RequiredPermission::BrowseProjects]).await;
        let (svc, storage, creds) = demo_service().await;

        let check = verify(&svc, &server).await;

        let report = check.permissions.as_ref().expect("permissions checked");
        assert!(report.can_read);
        assert!(!report.can_write);
        assert_eq!(
            report.missing,
            vec![
                RequiredPermission::CreateIssues,
                RequiredPermission::EditIssues,
                RequiredPermission::TransitionIssues,
                RequiredPermission::AssignIssues,
                RequiredPermission::AddComments,
            ]
        );
        assert_verify_changed_nothing(&svc, &storage, &creds, &server).await;
    }

    #[tokio::test]
    async fn verify_without_browse_permission_cannot_read() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        mount_permissions(&server, &[RequiredPermission::EditIssues]).await;
        let (svc, _, _) = demo_service().await;

        let check = verify(&svc, &server).await;

        let report = check.permissions.as_ref().expect("permissions checked");
        assert!(!report.can_read);
        assert!(!report.can_write);
        assert_eq!(
            report.missing.first(),
            Some(&RequiredPermission::BrowseProjects)
        );
    }

    #[tokio::test]
    async fn verify_with_rejected_token_fails_before_checking_permissions() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        mount_permissions(&server, &RequiredPermission::ALL).await;
        let (svc, storage, _) = demo_service().await;

        let err = svc
            .verify_personal_token(
                &server.uri(),
                "dev@example.com",
                SecretToken::new("wrong-token"),
            )
            .await
            .expect_err("rejected");

        assert!(matches!(err, JiraError::Unauthorized(_)), "{err:?}");
        assert_eq!(request_count(&server).await, 1, "only /myself is called");
        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(storage.list_account_sites().await.expect("sites").len(), 1);
    }

    #[tokio::test]
    async fn verify_rejects_missing_credentials_and_insecure_urls_without_a_request() {
        let (svc, storage, _) = demo_service().await;
        for (url, email, token) in [
            ("https://example.atlassian.net", "", "tok"),
            ("https://example.atlassian.net", "dev@example.com", ""),
            // `.invalid` never resolves, so a validation regression cannot reach a real host.
            ("http://jira.example.invalid", "dev@example.com", "tok"),
            ("not a url", "dev@example.com", "tok"),
        ] {
            let err = svc
                .verify_personal_token(url, email, SecretToken::new(token))
                .await
                .expect_err("must be rejected");
            assert!(
                matches!(err, JiraError::InvalidConfiguration(_)),
                "{url:?}: {err:?}"
            );
        }
        assert!(svc.connection_snapshot().await.is_demo);
        assert_eq!(storage.list_account_sites().await.expect("sites").len(), 1);
    }

    #[tokio::test]
    async fn verify_returns_identity_when_permissions_cannot_be_checked() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/mypermissions"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let (svc, storage, creds) = demo_service().await;

        let check = verify(&svc, &server).await;

        assert_eq!(check.identity.account_id.as_str(), LIVE_ACCOUNT);
        assert!(
            matches!(check.permissions, Err(JiraError::Forbidden(_))),
            "{:?}",
            check.permissions
        );
        assert_eq!(check.visible_projects.as_ref().ok(), Some(&Some(1)));
        assert_verify_changed_nothing(&svc, &storage, &creds, &server).await;
    }

    #[tokio::test]
    async fn verify_returns_permissions_when_projects_cannot_be_counted() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/myself"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "accountId": LIVE_ACCOUNT,
                "displayName": "Live Developer"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/project/search"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        mount_permissions(&server, &RequiredPermission::ALL).await;
        let (svc, _, _) = demo_service().await;

        let check = verify(&svc, &server).await;

        assert!(
            matches!(check.visible_projects, Err(JiraError::NotFound(_))),
            "{:?}",
            check.visible_projects
        );
        assert!(check.permissions.as_ref().expect("checked").can_write);
    }

    #[tokio::test]
    async fn issues_missing_from_the_cache_are_named_except_under_disabled() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        let cached = live_baseline(&svc).await.key;
        let removed = IssueKey::new("ARCH-999");

        let missing = svc
            .issues_missing_from_cache(&[cached.clone(), removed.clone()])
            .await
            .expect("cache read");
        assert_eq!(missing, vec![removed.clone()]);

        svc.update_cache_config(CacheConfig {
            policy: CachePolicy::Disabled,
            ..CacheConfig::default()
        })
        .await
        .expect("config");
        assert!(
            svc.issues_missing_from_cache(&[cached, removed])
                .await
                .expect("cache read")
                .is_empty(),
            "nothing is cached under Disabled, so nothing counts as removed"
        );
    }

    // ---------------------------------------------------------------------
    // Keyring calls off the async workers (ADR-011, #90)
    // ---------------------------------------------------------------------

    /// How long a held keyring call waits before giving up on the test. Only reached when
    /// the call blocked the thread the test needed to open the gate.
    const KEYRING_GATE_PATIENCE: Duration = Duration::from_secs(2);

    /// Holds credential-store calls, once armed, until the test opens it, as the OS keyring
    /// does while it waits to be unlocked.
    #[derive(Default)]
    struct KeyringGate {
        armed: std::sync::atomic::AtomicBool,
        open: std::sync::Mutex<bool>,
        opened: std::sync::Condvar,
        entered: tokio::sync::Notify,
        gave_up: std::sync::atomic::AtomicBool,
    }

    impl KeyringGate {
        fn arm(&self) {
            self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        /// Waits, if armed, until the gate opens or [`KEYRING_GATE_PATIENCE`] runs out.
        fn pass(&self) {
            if !self.armed.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            self.entered.notify_one();
            let open = self.open.lock().expect("gate lock");
            let (_open, waited) = self
                .opened
                .wait_timeout_while(open, KEYRING_GATE_PATIENCE, |open| !*open)
                .expect("gate lock");
            if waited.timed_out() {
                self.gave_up
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }

        fn release(&self) {
            *self.open.lock().expect("gate lock") = true;
            self.opened.notify_all();
        }

        fn gave_up(&self) -> bool {
            self.gave_up.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// In-memory credential store whose calls wait at a [`KeyringGate`].
    struct GatedCredentialStore {
        inner: InMemoryCredentialStore,
        gate: Arc<KeyringGate>,
    }

    impl CredentialStore for GatedCredentialStore {
        fn store(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
            secret: &SecretToken,
        ) -> Result<(), JiraError> {
            self.gate.pass();
            self.inner.store(tenant, purpose, secret)
        }
        fn load(
            &self,
            tenant: &TenantKey,
            purpose: CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            self.gate.pass();
            self.inner.load(tenant, purpose)
        }
        fn delete(&self, tenant: &TenantKey, purpose: CredentialPurpose) -> Result<(), JiraError> {
            self.gate.pass();
            self.inner.delete(tenant, purpose)
        }
    }

    /// A demo service on a gated credential store, with the gate not yet armed.
    async fn gated_keyring_service(
        storage: SqliteStorage,
    ) -> (
        WorkspaceService,
        Arc<GatedCredentialStore>,
        Arc<KeyringGate>,
    ) {
        let gate = Arc::new(KeyringGate::default());
        let creds = Arc::new(GatedCredentialStore {
            inner: InMemoryCredentialStore::new(),
            gate: gate.clone(),
        });
        let svc = WorkspaceService::bootstrap(storage, creds.clone())
            .await
            .expect("bootstrap");
        (svc, creds, gate)
    }

    /// Runs `call` with the keyring held, on the test's current-thread runtime, and checks
    /// that this task still ran while the keyring call waited: a keyring call made on the
    /// runtime's only thread would block it until the gate gave up.
    async fn run_with_keyring_held<T: Send + 'static>(
        gate: &KeyringGate,
        call: impl std::future::Future<Output = T> + Send + 'static,
    ) -> T {
        gate.arm();
        let task = tokio::spawn(call);
        tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
            .await
            .expect("the service call reached the keyring");
        let ran_while_held = !gate.gave_up();
        gate.release();
        let output = task.await.expect("service call");
        assert!(
            ran_while_held,
            "other async work waited for the keyring call to finish"
        );
        output
    }

    #[tokio::test]
    async fn restoring_the_saved_site_reads_the_keyring_off_the_async_workers() {
        let server = MockServer::start().await;
        mount_myself(&server, LIVE_ACCOUNT, "Live Developer", Duration::ZERO).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let site = live_site_record(&server.uri());
        storage
            .upsert_account_site(site.clone())
            .await
            .expect("seed site");
        let (svc, creds, gate) = gated_keyring_service(storage).await;
        creds
            .inner
            .store(
                &site.tenant_key(),
                CredentialPurpose::JiraApiToken,
                &SecretToken::new("saved-token"),
            )
            .expect("seed credential");

        let outcome = run_with_keyring_held(&gate, async move {
            svc.restore_saved_site_within(Duration::from_secs(5)).await
        })
        .await;

        assert!(
            matches!(outcome, StartupOutcome::Restored(_)),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn connecting_stores_the_token_off_the_async_workers() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let (svc, creds, gate) = gated_keyring_service(storage).await;
        let url = server.uri();

        let snap = run_with_keyring_held(&gate, async move {
            svc.connect_personal_token(
                &url,
                "dev@example.com",
                SecretToken::new("test-token"),
                None,
            )
            .await
        })
        .await
        .expect("connect");

        let stored = creds
            .inner
            .load(&snap.site.tenant_key(), CredentialPurpose::JiraApiToken)
            .expect("load")
            .expect("token stored");
        assert_eq!(stored.expose(), "test-token");
    }

    #[tokio::test]
    async fn signing_out_forgets_the_token_off_the_async_workers() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let storage = SqliteStorage::open_in_memory().expect("db");
        let (svc, creds, gate) = gated_keyring_service(storage).await;
        connect_to(&svc, &server).await;
        let tenant = svc.connection_snapshot().await.site.tenant_key();

        let signing_out = svc.clone();
        run_with_keyring_held(&gate, async move { signing_out.sign_out_and_purge().await })
            .await
            .expect("sign out");

        assert!(
            creds
                .inner
                .load(&tenant, CredentialPurpose::JiraApiToken)
                .expect("load")
                .is_none(),
            "the token is forgotten"
        );
        assert!(svc.connection_snapshot().await.is_demo);
    }

    // ---------------------------------------------------------------------
    // Notifications (#32)
    // ---------------------------------------------------------------------

    /// Jira's form of `when`, as its REST API writes times.
    fn jira_time(when: chrono::DateTime<Utc>) -> String {
        when.format("%Y-%m-%dT%H:%M:%S%.3f+0000").to_string()
    }

    /// An issue as the watch search returns it, changed `when`.
    fn watched_issue_json(key: &str, when: chrono::DateTime<Utc>) -> Value {
        json!({
            "id": format!("9{}", key.trim_start_matches("ARCH-")),
            "key": key,
            "fields": {
                "summary": format!("Watched {key}"),
                "reporter": { "accountId": "bo", "displayName": "Bo Example" },
                "created": "2026-01-01T00:00:00.000+0000",
                "updated": jira_time(when)
            }
        })
    }

    /// Answers the watch search with `keys`, all changed `when`.
    async fn mount_watch_search(server: &MockServer, keys: &[&str], when: chrono::DateTime<Utc>) {
        let issues: Vec<Value> = keys.iter().map(|k| watched_issue_json(k, when)).collect();
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(wiremock::matchers::body_string_contains(
                "watcher = currentUser()",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": issues, "isLast": true
            })))
            .with_priority(1)
            .mount(server)
            .await;
    }

    /// Answers `key`'s changelog and comments: `by` assigned it to the signed-in user and
    /// commented mentioning them, `when`.
    async fn mount_activity(server: &MockServer, key: &str, by: &str, when: chrono::DateTime<Utc>) {
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{key}/changelog")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{
                    "id": "1",
                    "author": { "accountId": by, "displayName": "Someone" },
                    "created": jira_time(when),
                    "items": [{ "field": "assignee", "from": null, "to": LIVE_ACCOUNT,
                                "fromString": null, "toString": "Live Developer" }]
                }],
                "startAt": 0, "maxResults": 100, "total": 1, "isLast": true
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{key}/comment")))
            .and(query_param("orderBy", "-created"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [{
                    "id": "7",
                    "author": { "accountId": by, "displayName": "Someone" },
                    "body": { "version": 1, "type": "doc", "content": [{ "type": "paragraph",
                        "content": [{ "type": "mention", "attrs": { "id": LIVE_ACCOUNT } }] }] },
                    "created": jira_time(when),
                    "updated": jira_time(when)
                }],
                "startAt": 0, "total": 1, "maxResults": 20
            })))
            .mount(server)
            .await;
    }

    /// Activity whose time Jira sent unreadable is not reported, and an issue whose update
    /// time is unreadable does not move the check's position forward, which could skip
    /// changes made since (#24). Before, such times were read as "now".
    #[tokio::test]
    async fn activity_with_unreadable_times_is_not_reported_or_counted_as_seen() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("first check");
        let before = storage
            .notification_checkpoint(tenant.clone())
            .await
            .expect("cp")
            .expect("a checkpoint");

        // ARCH-7's update time is unreadable; ARCH-8 changed now, but the comment and history
        // entry on it have unreadable times.
        let mut issue = watched_issue_json("ARCH-7", Utc::now());
        issue["fields"]["updated"] = json!("garbage");
        let changed_at = Utc::now();
        let changed = watched_issue_json("ARCH-8", changed_at);
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(wiremock::matchers::body_string_contains(
                "watcher = currentUser()",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [issue, changed], "isLast": true
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        mount_activity(&server, "ARCH-7", "bo", Utc::now()).await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-8/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{
                    "id": "1",
                    "author": { "accountId": "bo", "displayName": "Someone" },
                    "created": "garbage",
                    "items": [{ "field": "assignee", "from": null, "to": LIVE_ACCOUNT,
                                "fromString": null, "toString": "Live Developer" }]
                }],
                "startAt": 0, "maxResults": 100, "total": 1, "isLast": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-8/comment"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [{
                    "id": "7",
                    "author": { "accountId": "bo", "displayName": "Someone" },
                    "body": { "version": 1, "type": "doc", "content": [{ "type": "paragraph",
                        "content": [{ "type": "mention", "attrs": { "id": LIVE_ACCOUNT } }] }] },
                    "created": "garbage",
                    "updated": "garbage"
                }],
                "startAt": 0, "total": 1, "maxResults": 20
            })))
            .mount(&server)
            .await;

        let check = svc.check_notifications().await;
        assert_eq!(
            check.result.expect("second check"),
            NotificationCheck::Checked { complete: true }
        );
        assert!(check.activity.is_empty(), "reported: {:?}", check.activity);
        let after = storage
            .notification_checkpoint(tenant)
            .await
            .expect("cp")
            .expect("a checkpoint");
        // The position moves to ARCH-8's change, as Jira wrote it, and no further.
        let changed_at = chrono::DateTime::parse_from_rfc3339(
            &changed_at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        )
        .expect("time")
        .with_timezone(&Utc);
        assert_eq!(after.seen_through, changed_at.max(before.seen_through));
    }

    /// The first check only marks where checking starts. The next reports what someone else
    /// did to an issue the user is involved in, and a later check overlapping the same window
    /// does not report it again, so it stays read once read.
    #[tokio::test]
    async fn notification_checks_report_others_changes_once() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;

        let first = svc.check_notifications().await;
        assert_eq!(
            first.result.expect("first check"),
            NotificationCheck::Checked { complete: true }
        );
        assert!(first.activity.is_empty());
        assert!(
            storage
                .notification_checkpoint(tenant)
                .await
                .expect("cp")
                .is_some()
        );

        let now = Utc::now();
        mount_watch_search(&server, &["ARCH-7"], now).await;
        mount_activity(&server, "ARCH-7", "bo", now).await;
        let second = svc.check_notifications().await;
        assert_eq!(
            second.result.expect("second check"),
            NotificationCheck::Checked { complete: true }
        );
        let found: Vec<_> = second
            .activity
            .iter()
            .map(|a| (a.notification.issue_key.clone(), a.kinds.clone()))
            .collect();
        assert_eq!(
            found,
            vec![(
                IssueKey::new("ARCH-7"),
                [
                    NotificationKind::Assigned,
                    NotificationKind::Mentioned,
                    NotificationKind::Commented
                ]
                .into_iter()
                .collect()
            )]
        );
        let listed = svc.notifications().await.expect("listed");
        assert_eq!(listed.len(), 1);
        let n = &listed[0];
        assert_eq!(n.issue_key, IssueKey::new("ARCH-7"));
        assert!(n.is_unread());
        assert_eq!(
            n.kinds,
            [
                NotificationKind::Assigned,
                NotificationKind::Mentioned,
                NotificationKind::Commented
            ]
            .into_iter()
            .collect()
        );

        svc.mark_notification_read(&IssueKey::new("ARCH-7"), true)
            .await
            .expect("read");
        let third = svc.check_notifications().await;
        assert_eq!(
            third.result.expect("third check"),
            NotificationCheck::Checked { complete: true }
        );
        assert!(third.activity.is_empty());
        assert!(!svc.notifications().await.expect("listed")[0].is_unread());
    }

    /// A check reports only what it found itself: an unread notification gathers every kind,
    /// but the activity names just the new ones, so an alert says what is new.
    #[tokio::test]
    async fn a_check_reports_only_the_kinds_it_found() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let earlier = Utc::now() - chrono::Duration::seconds(30);
        mount_watch_search(&server, &["ARCH-7"], earlier).await;
        mount_activity(&server, "ARCH-7", "bo", earlier).await;
        svc.check_notifications()
            .await
            .result
            .expect("second check");

        server.reset().await;
        let now = Utc::now();
        mount_watch_search(&server, &["ARCH-7"], now).await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-7/changelog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{
                    "id": "2",
                    "author": { "accountId": "bo", "displayName": "Someone" },
                    "created": jira_time(now),
                    "items": [{ "field": "status", "from": "1", "to": "3",
                                "fromString": "To Do", "toString": "In Progress" }]
                }],
                "startAt": 0, "maxResults": 100, "total": 1, "isLast": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-7/comment"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [], "startAt": 0, "total": 0, "maxResults": 20
            })))
            .mount(&server)
            .await;

        let third = svc.check_notifications().await;
        third.result.expect("third check");
        assert_eq!(third.activity.len(), 1);
        let activity = &third.activity[0];
        assert_eq!(
            activity.kinds,
            [NotificationKind::StatusChanged].into_iter().collect()
        );
        assert!(
            activity
                .notification
                .kinds
                .contains(&NotificationKind::Commented)
        );
        assert!(
            activity
                .notification
                .kinds
                .contains(&NotificationKind::StatusChanged)
        );
    }

    /// The watch search asks only for the fields a check needs, so it never replaces cached
    /// issues or reads descriptions and comments it does not use, and it is never cached.
    #[tokio::test]
    async fn the_watch_search_asks_for_few_fields() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        mount_watch_search(&server, &[], Utc::now()).await;
        svc.check_notifications().await.result.expect("check");

        let requests = server.received_requests().await.unwrap_or_default();
        let watch = requests
            .iter()
            .rev()
            .find(|r| String::from_utf8_lossy(&r.body).contains("watcher = currentUser()"))
            .expect("the watch search was sent");
        let body: Value = serde_json::from_slice(&watch.body).expect("json body");
        let fields: Vec<&str> = body["fields"]
            .as_array()
            .expect("fields")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            fields,
            vec!["summary", "assignee", "reporter", "created", "updated"]
        );
    }

    /// The user's own changes never notify them.
    #[tokio::test]
    async fn own_changes_are_not_notified() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let now = Utc::now();
        mount_watch_search(&server, &["ARCH-7"], now).await;
        mount_activity(&server, "ARCH-7", LIVE_ACCOUNT, now).await;
        let own = svc.check_notifications().await;
        assert_eq!(
            own.result.expect("check"),
            NotificationCheck::Checked { complete: true }
        );
        assert!(own.activity.is_empty());
        assert!(svc.notifications().await.expect("listed").is_empty());
    }

    /// An issue the user can no longer see is skipped without stopping the check. A rate limit
    /// stops it: what was found is kept, the checkpoint stays, and the error says when to try
    /// again.
    #[tokio::test]
    async fn a_hidden_issue_is_skipped_and_a_rate_limit_stops_the_check() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let before = storage
            .notification_checkpoint(tenant.clone())
            .await
            .expect("cp");

        let now = Utc::now();
        mount_watch_search(&server, &["ARCH-7", "ARCH-8", "ARCH-9"], now).await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-7/changelog"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        mount_activity(&server, "ARCH-8", "bo", now).await;
        Mock::given(method("GET"))
            .and(path("/rest/api/3/issue/ARCH-9/changelog"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .mount(&server)
            .await;

        let report = svc.check_notifications().await;
        let err = report.result.expect_err("rate limited");
        assert!(matches!(err, JiraError::RateLimited { .. }), "{err:?}");
        // What was found before the rate limit is reported, so it can still raise an alert:
        // the next check will not find it again.
        let reported: Vec<_> = report
            .activity
            .iter()
            .map(|a| a.notification.issue_key.clone())
            .collect();
        assert_eq!(reported, vec![IssueKey::new("ARCH-8")]);
        let keys: Vec<IssueKey> = svc
            .notifications()
            .await
            .expect("listed")
            .into_iter()
            .map(|n| n.issue_key)
            .collect();
        assert_eq!(keys, vec![IssueKey::new("ARCH-8")]);
        assert_eq!(
            storage.notification_checkpoint(tenant).await.expect("cp"),
            before
        );
    }

    // -- Notification sources (#149) ---------------------------------------

    /// Matches a search whose JQL contains `fragment`.
    fn search_with(fragment: &'static str) -> impl wiremock::Match {
        move |request: &wiremock::Request| {
            serde_json::from_slice::<Value>(&request.body)
                .ok()
                .and_then(|body| body["jql"].as_str().map(|jql| jql.contains(fragment)))
                .unwrap_or(false)
        }
    }

    /// Answers the searches whose JQL contains `fragment` with `keys`, changed `when`, and with
    /// `page`'s fields added to the answer.
    async fn mount_source_search(
        server: &MockServer,
        fragment: &'static str,
        keys: &[&str],
        when: chrono::DateTime<Utc>,
        page: Value,
    ) {
        let issues: Vec<Value> = keys.iter().map(|k| watched_issue_json(k, when)).collect();
        let mut body = json!({ "issues": issues, "isLast": true });
        if let (Some(extra), Some(map)) = (page.as_object(), body.as_object_mut()) {
            map.extend(extra.clone());
        }
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(search_with(fragment))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .with_priority(1)
            .mount(server)
            .await;
    }

    /// Answers `key`'s changelog with a status change by `by` and its comments with none,
    /// each read `reads` times at most.
    async fn mount_status_change(
        server: &MockServer,
        key: &str,
        by: &str,
        when: chrono::DateTime<Utc>,
        reads: u64,
    ) {
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{key}/changelog")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{
                    "id": "1",
                    "author": { "accountId": by, "displayName": "Someone" },
                    "created": jira_time(when),
                    "items": [{ "field": "status", "from": "1", "to": "3",
                                "fromString": "To Do", "toString": "Done" }]
                }],
                "startAt": 0, "maxResults": 100, "total": 1, "isLast": true
            })))
            .expect(reads)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/rest/api/3/issue/{key}/comment")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "comments": [], "startAt": 0, "total": 0, "maxResults": 20
            })))
            .expect(reads)
            .mount(server)
            .await;
    }

    fn arch_source() -> SourceQuery {
        SourceQuery {
            source: NotificationSource::Project(ProjectKey::new("ARCH")),
            filter: "project = \"ARCH\"".into(),
        }
    }

    fn view_source() -> SourceQuery {
        SourceQuery {
            source: NotificationSource::SavedView(SavedViewId::new("v1")),
            filter: "status = Done".into(),
        }
    }

    /// Searches sent to Jira among `requests`.
    fn searches_in(requests: &[wiremock::Request]) -> usize {
        requests
            .iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/rest/api/3/search/jql")
            .count()
    }

    /// Sources worked out under a session that has since changed, as when the user connects
    /// again while a check is on its way, may belong to another site: none is searched, and the
    /// "For you" check runs as usual.
    #[tokio::test]
    async fn sources_from_an_earlier_session_are_not_searched() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let earlier = session(&svc).await;
        svc.connect_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
            Some(CachePolicy::default()),
        )
        .await
        .expect("connect again");
        assert_ne!(session(&svc).await, earlier, "a new session");
        let before = searches_in(&server.received_requests().await.unwrap_or_default());
        mount_watch_search(&server, &[], Utc::now()).await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(search_with("(project = \"ARCH\") AND updated >="))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "issues": [], "isLast": true })),
            )
            .expect(0)
            .with_priority(1)
            .mount(&server)
            .await;

        let report = svc
            .check_notifications_with(earlier, vec![arch_source()])
            .await;
        assert_eq!(
            report.result.expect("check"),
            NotificationCheck::Checked { complete: true }
        );
        let after = searches_in(&server.received_requests().await.unwrap_or_default());
        assert_eq!(after - before, 1, "only the watch search");
        server.verify().await;
    }

    /// With no sources a check sends what it always did: the one watch search.
    #[tokio::test]
    async fn with_no_sources_a_check_sends_what_it_did_before() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let searches = |requests: &[wiremock::Request]| {
            requests
                .iter()
                .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/rest/api/3/search/jql")
                .count()
        };
        let before = searches(&server.received_requests().await.unwrap_or_default());
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(search_with("watcher = currentUser()"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "issues": [], "isLast": true })),
            )
            .expect(1)
            .with_priority(1)
            .mount(&server)
            .await;
        let report = svc
            .check_notifications_with(session(&svc).await, Vec::new())
            .await;
        assert_eq!(
            report.result.expect("check"),
            NotificationCheck::Checked { complete: true }
        );
        assert!(report.skipped_sources.is_empty());
        // The handshake answers any search, so count them: exactly the one watch search.
        let after = searches(&server.received_requests().await.unwrap_or_default());
        assert_eq!(after - before, 1, "searches sent by the check");
        server.verify().await;
    }

    /// A change in a favourite project is notified under that source.
    #[tokio::test]
    async fn a_favourite_projects_change_is_notified_under_its_source() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let now = Utc::now();
        mount_watch_search(&server, &[], now).await;
        mount_source_search(
            &server,
            "(project = \"ARCH\") AND updated >=",
            &["ARCH-7"],
            now,
            json!({}),
        )
        .await;
        mount_status_change(&server, "ARCH-7", "bo", now, 1).await;

        let report = svc
            .check_notifications_with(session(&svc).await, vec![arch_source()])
            .await;
        report.result.expect("check");
        let project: BTreeSet<NotificationSource> =
            [NotificationSource::Project(ProjectKey::new("ARCH"))].into();
        assert_eq!(report.activity.len(), 1);
        assert_eq!(report.activity[0].sources, project);
        let stored = svc.notifications().await.expect("listed");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].sources, project);
        server.verify().await;
    }

    /// An issue two searches find is read once and notified once, under both sources.
    #[tokio::test]
    async fn an_issue_found_by_two_searches_is_notified_once() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let now = Utc::now();
        mount_watch_search(&server, &["ARCH-7"], now).await;
        mount_source_search(
            &server,
            "(project = \"ARCH\") AND updated >=",
            &["ARCH-7"],
            now,
            json!({}),
        )
        .await;
        mount_status_change(&server, "ARCH-7", "bo", now, 1).await;

        let report = svc
            .check_notifications_with(session(&svc).await, vec![arch_source()])
            .await;
        report.result.expect("check");
        let both: BTreeSet<NotificationSource> = [
            NotificationSource::ForYou,
            NotificationSource::Project(ProjectKey::new("ARCH")),
        ]
        .into();
        let stored = svc.notifications().await.expect("listed");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].sources, both);
        assert_eq!(report.activity.len(), 1);
        assert_eq!(report.activity[0].sources, both);
        server.verify().await;
    }

    /// The user's own change in a source is not notified.
    #[tokio::test]
    async fn the_users_own_change_in_a_source_is_not_notified() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let now = Utc::now();
        mount_watch_search(&server, &[], now).await;
        mount_source_search(
            &server,
            "(project = \"ARCH\") AND updated >=",
            &["ARCH-7"],
            now,
            json!({}),
        )
        .await;
        mount_status_change(&server, "ARCH-7", LIVE_ACCOUNT, now, 1).await;

        let report = svc
            .check_notifications_with(session(&svc).await, vec![arch_source()])
            .await;
        report.result.expect("check");
        assert!(report.activity.is_empty());
        assert!(svc.notifications().await.expect("listed").is_empty());
    }

    /// A source Jira refuses is skipped: the check completes and the checkpoint moves on.
    #[tokio::test]
    async fn a_source_jira_refuses_is_skipped_and_the_check_completes() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let before = storage
            .notification_checkpoint(tenant.clone())
            .await
            .expect("cp")
            .expect("a checkpoint");
        mount_watch_search(&server, &[], Utc::now()).await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(search_with("(status = Done) AND updated >="))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "errorMessages": ["Error in the JQL Query"], "errors": {}
            })))
            .with_priority(1)
            .mount(&server)
            .await;

        let report = svc
            .check_notifications_with(session(&svc).await, vec![view_source()])
            .await;
        assert_eq!(
            report.result.expect("check"),
            NotificationCheck::Checked { complete: true }
        );
        assert_eq!(
            report.skipped_sources,
            vec![NotificationSource::SavedView(SavedViewId::new("v1"))]
        );
        let after = storage
            .notification_checkpoint(tenant)
            .await
            .expect("cp")
            .expect("a checkpoint");
        assert!(after.checked_at > before.checked_at);
    }

    /// A source with more matches than one page does not hold the checkpoint back.
    #[tokio::test]
    async fn a_busy_source_does_not_hold_back_the_checkpoint() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.check_notifications().await.result.expect("baseline");
        let now = Utc::now();
        mount_watch_search(&server, &[], now).await;
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            .and(search_with("(project = \"ARCH\") AND updated >="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [], "isLast": false, "nextPageToken": "more"
            })))
            .expect(1)
            .with_priority(1)
            .mount(&server)
            .await;

        let report = svc
            .check_notifications_with(session(&svc).await, vec![arch_source()])
            .await;
        assert_eq!(
            report.result.expect("check"),
            NotificationCheck::Checked { complete: true }
        );
        server.verify().await;
    }

    /// With the cache policy `Disabled`, notifications are kept in memory only.
    #[tokio::test]
    async fn with_the_cache_disabled_notifications_are_kept_in_memory() {
        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, storage, _, tenant) = connect_live_with(&server, CachePolicy::Disabled).await;
        svc.check_notifications().await.result.expect("baseline");
        let now = Utc::now();
        mount_watch_search(&server, &["ARCH-7"], now).await;
        mount_activity(&server, "ARCH-7", "bo", now).await;
        svc.check_notifications().await.result.expect("check");

        assert_eq!(svc.notifications().await.expect("listed").len(), 1);
        assert!(
            storage
                .notifications(tenant.clone())
                .await
                .expect("stored")
                .is_empty()
        );
        assert_eq!(
            storage.notification_checkpoint(tenant).await.expect("cp"),
            None
        );
    }

    /// Checks do not run offline or in the demo workspace. The demo shows a few synthetic
    /// notifications, which can be read.
    #[tokio::test]
    async fn checks_skip_offline_and_the_demo_shows_synthetic_notifications() {
        let (svc, _, _) = demo_service().await;
        assert_eq!(
            svc.check_notifications().await.result.expect("demo"),
            NotificationCheck::Skipped
        );
        let demo = svc.notifications().await.expect("demo notifications");
        assert!(demo.len() >= 3);
        assert!(demo.iter().all(IssueNotification::is_unread));
        svc.mark_all_notifications_read().await.expect("read all");
        assert!(
            svc.notifications()
                .await
                .expect("listed")
                .iter()
                .all(|n| !n.is_unread())
        );

        let server = MockServer::start().await;
        mount_live_handshake(&server).await;
        let (svc, _, _, _) = connect_live(&server).await;
        svc.set_offline(true).await;
        let before = request_count(&server).await;
        assert_eq!(
            svc.check_notifications().await.result.expect("offline"),
            NotificationCheck::Skipped
        );
        assert_eq!(request_count(&server).await, before);
    }
}
