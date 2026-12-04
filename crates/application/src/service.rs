//! Application composition & use-case service layer (PRD Section 6, 9, 10, ADR-008).

use crate::demo::DemoJiraGateway;
use chrono::Utc;
use rusty_jira_adf::AdfDocument;
use rusty_jira_credentials::{CredentialPurpose, CredentialStore, SecretToken};
use rusty_jira_domain::*;
use rusty_jira_jira_cloud::{JiraAuth, JiraCloudClient, JiraCloudConfig};
use rusty_jira_mcp_client::{McpConfig, RovoMcpAdapter};
use rusty_jira_search::{JqlBuilder, SearchService};
use rusty_jira_storage::SqliteStorage;
use rusty_jira_sync::{SyncCoordinator, SyncOptions, SyncReport};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

#[derive(Debug, Clone)]
pub struct IssueDetailBundle {
    pub issue: Issue,
    pub comments: Vec<Comment>,
    pub transitions: Vec<Transition>,
    pub history: Vec<HistoryEntry>,
    pub assignable_users: Vec<UserRef>,
    pub drafts: Vec<Draft>,
    pub source: DataSource,
}

#[derive(Debug, Clone)]
pub struct ConnectionSnapshot {
    pub site: AccountSite,
    pub identity: UserIdentity,
    pub offline: bool,
    pub is_demo: bool,
}

struct ActiveSession {
    site: AccountSite,
    identity: UserIdentity,
    gateway: Arc<dyn JiraGateway>,
    offline: bool,
    is_demo: bool,
}

#[derive(Clone)]
pub struct WorkspaceService {
    storage: SqliteStorage,
    credentials: Arc<dyn CredentialStore>,
    search: SearchService,
    sync: SyncCoordinator,
    mcp: Arc<RwLock<RovoMcpAdapter>>,
    session: Arc<RwLock<ActiveSession>>,
}

impl WorkspaceService {
    /// Boots the workspace service, restoring a previously saved Jira Cloud site
    /// if credentials exist in OS keyring, or starting cleanly in the seeded Demo
    /// workspace so every feature works immediately out of the box.
    pub async fn bootstrap(
        storage: SqliteStorage,
        credentials: Arc<dyn CredentialStore>,
    ) -> Result<Self, JiraError> {
        let search = SearchService::new(storage.clone());
        let sync = SyncCoordinator::new(storage.clone());

        let demo_gateway: Arc<dyn JiraGateway> = Arc::new(DemoJiraGateway::seeded());
        let demo_identity = demo_gateway.myself().await?;
        let demo_site = AccountSite {
            account_id: AccountId::new("demo-account"),
            site_id: SiteId::new("demo-site"),
            display_name: "Demo Workspace (Local)".into(),
            base_url: "https://demo.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::Demo,
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        };
        storage.upsert_account_site(&demo_site)?;

        let service = Self {
            storage,
            credentials,
            search,
            sync,
            mcp: Arc::new(RwLock::new(RovoMcpAdapter::disabled())),
            session: Arc::new(RwLock::new(ActiveSession {
                site: demo_site.clone(),
                identity: demo_identity,
                gateway: demo_gateway,
                offline: false,
                is_demo: true,
            })),
        };

        // Seed demo projects, issues, comments, and default saved views into SQLite FTS5
        service.seed_demo_cache().await?;

        // Attempt to restore a persisted live Jira Cloud site if present in storage + OS keyring
        if let Ok(sites) = service.storage.list_account_sites()
            && let Some(live_site) = sites.into_iter().find(|s| s.auth_mode != AuthMode::Demo)
        {
            let _ = service.try_restore_live_site(live_site).await;
        }

        Ok(service)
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
        if self.storage.list_saved_views(&tenant)?.is_empty() {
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
                let _ = self.storage.save_view(
                    &tenant,
                    &SavedView {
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
                );
            }
        }
        Ok(())
    }

    async fn try_restore_live_site(&self, site: AccountSite) -> Result<(), JiraError> {
        let tenant = site.tenant_key();
        let auth = match &site.auth_mode {
            AuthMode::PersonalApiToken { email } => {
                let Some(token) = self
                    .credentials
                    .load(&tenant, CredentialPurpose::JiraApiToken)?
                else {
                    return Ok(());
                };
                JiraAuth::PersonalBasic {
                    email: email.clone(),
                    token,
                }
            }
            AuthMode::OAuth3lo { .. } => {
                let Some(token) = self
                    .credentials
                    .load(&tenant, CredentialPurpose::JiraOAuthAccess)?
                else {
                    return Ok(());
                };
                JiraAuth::OAuthBearer {
                    access_token: token,
                }
            }
            AuthMode::Demo => return Ok(()),
        };

        let cfg = match &site.auth_mode {
            AuthMode::OAuth3lo { cloud_id } => {
                JiraCloudConfig::for_oauth_cloud_id(site.site_id.clone(), cloud_id)?
            }
            _ => JiraCloudConfig::for_site(site.site_id.clone(), &site.base_url)?,
        };
        let client: Arc<dyn JiraGateway> = Arc::new(JiraCloudClient::new(cfg, auth)?);

        match client.myself().await {
            Ok(identity) => {
                let mut guard = self.session.write().await;
                guard.site = site;
                guard.identity = identity;
                guard.gateway = client;
                guard.offline = false;
                guard.is_demo = false;
                Ok(())
            }
            Err(e) => {
                warn!(error = %e, "could not verify restored Jira site online; falling back to offline/demo");
                Ok(())
            }
        }
    }

    /// Connects to a live Jira Cloud site with a personal API token (FR-01).
    /// Verifies identity via `GET /myself`, saves token ONLY in OS keyring, and syncs projects.
    pub async fn connect_personal_token(
        &self,
        site_url: &str,
        email: &str,
        api_token: SecretToken,
        cache_config: CacheConfig,
    ) -> Result<ConnectionSnapshot, JiraError> {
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

        // Authoritative verification before storing credentials
        let identity = client.myself().await?;
        let account_id = AccountId::new(identity.account_id.as_str());
        let tenant = TenantKey::new(account_id.clone(), site_id.clone());

        // Store secret exclusively in OS keyring (fails closed if keyring unavailable)
        self.credentials
            .store(&tenant, CredentialPurpose::JiraApiToken, &api_token)?;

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
        self.storage.upsert_account_site(&site)?;

        let gateway: Arc<dyn JiraGateway> = Arc::new(client);
        {
            let mut guard = self.session.write().await;
            guard.site = site.clone();
            guard.identity = identity.clone();
            guard.gateway = gateway.clone();
            guard.offline = false;
            guard.is_demo = false;
        }

        let cancel = CancellationToken::new();
        let _ = self
            .sync
            .sync_projects(&tenant, site.cache_config.policy, &gateway, &cancel)
            .await;

        info!(site = %site.display_name, user = %identity.display_name, "connected to Jira Cloud");
        Ok(ConnectionSnapshot {
            site,
            identity,
            offline: false,
            is_demo: false,
        })
    }

    /// Switches back to the built-in seeded demo workspace.
    pub async fn switch_to_demo(&self) -> Result<ConnectionSnapshot, JiraError> {
        let demo_gateway: Arc<dyn JiraGateway> = Arc::new(DemoJiraGateway::seeded());
        let identity = demo_gateway.myself().await?;
        let site = AccountSite {
            account_id: AccountId::new("demo-account"),
            site_id: SiteId::new("demo-site"),
            display_name: "Demo Workspace (Local)".into(),
            base_url: "https://demo.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::Demo,
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        };
        self.storage.upsert_account_site(&site)?;
        {
            let mut guard = self.session.write().await;
            guard.site = site.clone();
            guard.identity = identity.clone();
            guard.gateway = demo_gateway;
            guard.offline = false;
            guard.is_demo = true;
        }
        self.seed_demo_cache().await?;
        Ok(ConnectionSnapshot {
            site,
            identity,
            offline: false,
            is_demo: true,
        })
    }

    pub async fn connection_snapshot(&self) -> ConnectionSnapshot {
        let s = self.session.read().await;
        ConnectionSnapshot {
            site: s.site.clone(),
            identity: s.identity.clone(),
            offline: s.offline,
            is_demo: s.is_demo,
        }
    }

    pub async fn set_offline(&self, offline: bool) {
        let mut s = self.session.write().await;
        s.offline = offline;
    }

    pub async fn update_cache_config(&self, config: CacheConfig) -> Result<(), JiraError> {
        let tenant = {
            let mut s = self.session.write().await;
            s.site.cache_config = config.clone();
            self.storage.upsert_account_site(&s.site)?;
            s.site.tenant_key()
        };
        if config.policy == CachePolicy::Disabled {
            self.storage.purge_tenant(&tenant, false)?;
        }
        Ok(())
    }

    /// Clears OS credentials, local cache, FTS5 index, and drafts for the active site (FR-15).
    pub async fn sign_out_and_purge(&self) -> Result<(), JiraError> {
        let (tenant, is_demo) = {
            let s = self.session.read().await;
            (s.site.tenant_key(), s.is_demo)
        };
        self.credentials.purge_tenant(&tenant)?;
        self.storage.purge_tenant(&tenant, !is_demo)?;
        if !is_demo {
            let _ = self.switch_to_demo().await?;
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Projects & Ticket Lists (FR-02, FR-03, FR-09)
    // -------------------------------------------------------------------------

    pub async fn list_projects(&self) -> Result<Vec<Project>, JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        if offline {
            if !allow_offline {
                return Err(JiraError::Offline {
                    operation: "list projects (offline reads disabled by policy)".into(),
                });
            }
            return self.storage.list_projects(&tenant);
        }

        let cancel = CancellationToken::new();
        match self
            .sync
            .sync_projects(&tenant, policy, &gateway, &cancel)
            .await
        {
            Ok(_) => self.storage.list_projects(&tenant),
            Err(e) => {
                if allow_offline {
                    let cached = self.storage.list_projects(&tenant)?;
                    if !cached.is_empty() {
                        return Ok(cached);
                    }
                }
                Err(e)
            }
        }
    }

    pub async fn toggle_project_favourite(
        &self,
        project_key: &ProjectKey,
        favourite: bool,
    ) -> Result<(), JiraError> {
        let tenant = self.active_tenant().await;
        self.storage
            .set_project_favourite(&tenant, project_key, favourite)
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
            only_open,
            sort,
            next_page_token,
        )
        .await
    }

    pub async fn load_project_issues_with_type(
        &self,
        project_key: &ProjectKey,
        status_filter: Option<&str>,
        issue_type_filter: Option<&str>,
        only_open: bool,
        sort: (SortField, SortDirection),
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        let mut builder = JqlBuilder::new().project(project_key);
        if only_open {
            builder = builder.status_not_done();
        }
        if let Some(st) = status_filter.filter(|s| !s.is_empty() && *s != "All") {
            builder = builder.status(st);
        }
        if let Some(it) = issue_type_filter.filter(|s| !s.is_empty() && *s != "All") {
            builder = builder.issue_type(it);
        }
        let jql = builder.order_by(sort.0, sort.1).build();
        self.load_issues_by_jql(&jql, Some(project_key), next_page_token)
            .await
    }

    /// Loads project fix versions (for Releases screen §2.4) and project issues for progress counts.
    pub async fn load_project_versions(
        &self,
        project_key: &ProjectKey,
    ) -> Result<(Vec<ProjectVersion>, Vec<Issue>, chrono::DateTime<Utc>), JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        if offline {
            if !allow_offline {
                return Err(JiraError::Offline {
                    operation: format!("load versions for {project_key}"),
                });
            }
            let cached = self
                .storage
                .list_issues(&tenant, Some(project_key), None, 500, 0)?;
            return Ok((Vec::new(), cached, Utc::now()));
        }

        let versions = gateway.versions(project_key).await?;
        let jql = JqlBuilder::new()
            .project(project_key)
            .order_by(SortField::Updated, SortDirection::Desc)
            .build();
        let mut query = IssueQuery::for_jql(jql);
        query.max_results = 200;
        let page = gateway.search(query).await?;
        let _ = self.storage.upsert_issues(&tenant, policy, &page.issues);
        Ok((versions, page.issues, Utc::now()))
    }

    /// Loads all issues in a project (bounded) for the Epic Hierarchy tree & graph (§2.5).
    pub async fn load_project_hierarchy_issues(
        &self,
        project_key: &ProjectKey,
    ) -> Result<(Vec<Issue>, chrono::DateTime<Utc>), JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        if offline {
            if !allow_offline {
                return Err(JiraError::Offline {
                    operation: format!("load hierarchy for {project_key}"),
                });
            }
            let cached = self
                .storage
                .list_issues(&tenant, Some(project_key), None, 500, 0)?;
            return Ok((cached, Utc::now()));
        }
        let jql = JqlBuilder::new()
            .project(project_key)
            .order_by(SortField::Key, SortDirection::Asc)
            .build();
        let mut query = IssueQuery::for_jql(jql);
        query.max_results = 200;
        let page = gateway.search(query).await?;
        let _ = self.storage.upsert_issues(&tenant, policy, &page.issues);
        Ok((page.issues, Utc::now()))
    }

    pub async fn load_my_work(
        &self,
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        let jql = JqlBuilder::new()
            .assigned_to_current_user()
            .order_by(SortField::Updated, SortDirection::Desc)
            .build();
        self.load_issues_by_jql(&jql, None, next_page_token).await
    }

    pub async fn load_issues_by_jql(
        &self,
        jql: &str,
        fallback_project: Option<&ProjectKey>,
        next_page_token: Option<String>,
    ) -> Result<IssuePage, JiraError> {
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        if offline {
            if !allow_offline || policy == CachePolicy::Disabled {
                return Err(JiraError::Offline {
                    operation: "load tickets".into(),
                });
            }
            let cached = self
                .storage
                .list_issues(&tenant, fallback_project, None, 200, 0)?;
            return Ok(IssuePage {
                issues: cached,
                next_page_token: None,
                is_last: true,
                total_approx: None,
                source: DataSource::LocalCache,
            });
        }

        let mut query = IssueQuery::for_jql(jql);
        query.next_page_token = next_page_token;
        let page = gateway.search(query).await?;
        self.storage.upsert_issues(&tenant, policy, &page.issues)?;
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
            if !allow_offline {
                return Err(JiraError::Offline {
                    operation: format!("read {}", key),
                });
            }
            let issue = self
                .storage
                .get_issue_by_key(&tenant, key)?
                .ok_or_else(|| JiraError::NotFound(key.as_str().to_owned()))?;
            let comments = self.storage.list_comments(&tenant, &issue.id)?;
            let drafts = self.storage.list_drafts_for_issue(&tenant, &issue.id)?;
            return Ok(IssueDetailBundle {
                issue,
                comments,
                transitions: Vec::new(),
                history: Vec::new(),
                assignable_users: Vec::new(),
                drafts,
                source: DataSource::LocalCache,
            });
        }

        let issue = gateway.issue(key.as_str()).await?;
        self.storage
            .upsert_issues(&tenant, policy, std::slice::from_ref(&issue))?;
        self.storage.record_recent_issue(&tenant, policy, &issue)?;

        // Fetch comments, transitions, history, and assignable users concurrently
        let (comments_res, transitions_res, history_res, users_res) = tokio::join!(
            gateway.comments(
                key.as_str(),
                PageRequest {
                    max_results: 100,
                    ..Default::default()
                }
            ),
            gateway.transitions(key.as_str()),
            gateway.changelog(key.as_str()),
            gateway.assignable_users(&issue.project_key, None),
        );

        let comments = match comments_res {
            Ok(mut page) => {
                for c in &mut page.comments {
                    c.issue_id = issue.id.clone();
                }
                if page.is_last {
                    let _ = self.storage.replace_issue_comments(
                        &tenant,
                        policy,
                        &issue.id,
                        &issue.key,
                        &issue.project_key,
                        &page.comments,
                    );
                }
                page.comments
            }
            Err(_) => self.storage.list_comments(&tenant, &issue.id)?,
        };

        let transitions = transitions_res.unwrap_or_default();
        let history = history_res.unwrap_or_default();
        let assignable_users = users_res.unwrap_or_default();
        let drafts = self.storage.list_drafts_for_issue(&tenant, &issue.id)?;

        let source = if self.session.read().await.is_demo {
            DataSource::DemoSeed
        } else {
            DataSource::LiveServer
        };

        Ok(IssueDetailBundle {
            issue,
            comments,
            transitions,
            history,
            assignable_users,
            drafts,
            source,
        })
    }

    /// Saves changed fields to Jira with best-effort conflict detection (ADR-008)
    /// and refreshes the authoritative issue afterwards (PRD Section 7.2).
    pub async fn save_issue_patch(
        &self,
        baseline: &Issue,
        patch: IssuePatch,
        force_overwrite: bool,
    ) -> Result<Issue, JiraError> {
        let (tenant, policy, offline, _, gateway) = self.session_parts().await;
        if offline {
            self.persist_edit_draft(&tenant, policy, baseline, &patch)?;
            return Err(JiraError::Offline {
                operation: format!("save edits to {} (draft retained locally)", baseline.key),
            });
        }
        if patch.is_empty() {
            return Ok(baseline.clone());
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
            if !conflicts.is_empty() {
                self.persist_edit_draft(&tenant, policy, baseline, &patch)?;
                return Err(JiraError::Conflict {
                    message: "Another user updated these fields on Jira".into(),
                    fields: conflicts,
                });
            }
        }

        // Apply patch; retain draft if server rejects or times out
        if let Err(err) = gateway.update(baseline.key.as_str(), patch.clone()).await {
            let _ = self.persist_edit_draft(&tenant, policy, baseline, &patch);
            return Err(err);
        }

        // Always refresh authoritative server state after mutation
        let refreshed = gateway.issue(baseline.key.as_str()).await?;
        self.storage
            .upsert_issues(&tenant, policy, std::slice::from_ref(&refreshed))?;
        let draft_id = DraftId::new(format!("edit:{}", baseline.id.as_str()));
        let _ = self.storage.delete_draft(&tenant, &draft_id);
        Ok(refreshed)
    }

    /// Executes a validated workflow transition and refreshes authoritative issue state (FR-06).
    pub async fn execute_transition(
        &self,
        issue_key: &IssueKey,
        request: TransitionRequest,
    ) -> Result<Issue, JiraError> {
        let (tenant, policy, offline, _, gateway) = self.session_parts().await;
        if offline {
            return Err(JiraError::Offline {
                operation: format!("transition {}", issue_key),
            });
        }
        gateway.transition(issue_key.as_str(), request).await?;
        let refreshed = gateway.issue(issue_key.as_str()).await?;
        self.storage
            .upsert_issues(&tenant, policy, std::slice::from_ref(&refreshed))?;
        Ok(refreshed)
    }

    /// Adds a comment with draft retention on failure (FR-07).
    pub async fn add_comment(&self, issue: &Issue, plain_text: &str) -> Result<Comment, JiraError> {
        let trimmed = plain_text.trim();
        if trimmed.is_empty() {
            return Err(JiraError::Validation {
                message: "Comment text cannot be empty".into(),
                field_errors: Default::default(),
            });
        }
        let (tenant, policy, offline, _, gateway) = self.session_parts().await;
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
            self.storage.save_draft(&tenant, policy, &draft)?;
            return Err(JiraError::Offline {
                operation: format!("add comment to {} (draft saved locally)", issue.key),
            });
        }

        // Persist draft before submit so any failure preserves the user's writing
        let _ = self.storage.save_draft(&tenant, policy, &draft);

        let body_adf = AdfDocument::from_plain_text(trimmed).into_value();
        let mut created = gateway.add_comment(issue.key.as_str(), body_adf).await?;
        created.issue_id = issue.id.clone();

        self.storage
            .upsert_comment(&tenant, policy, &issue.key, &issue.project_key, &created)?;
        let _ = self.storage.delete_draft(&tenant, &draft_id);
        Ok(created)
    }

    pub async fn create_issue(&self, request: CreateIssueRequest) -> Result<Issue, JiraError> {
        let (tenant, policy, offline, _, gateway) = self.session_parts().await;
        if offline {
            return Err(JiraError::Offline {
                operation: "create issue".into(),
            });
        }
        let created = gateway.create_issue(request).await?;
        self.storage
            .upsert_issues(&tenant, policy, std::slice::from_ref(&created))?;
        Ok(created)
    }

    // -------------------------------------------------------------------------
    // Search (FR-08, FR-10)
    // -------------------------------------------------------------------------

    pub async fn quick_lookup(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<(Vec<Issue>, DataSource), JiraError> {
        let (tenant, _, offline, _, gateway) = self.session_parts().await;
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
        let (tenant, cache_config) = {
            let s = self.session.read().await;
            (s.site.tenant_key(), s.site.cache_config.clone())
        };
        self.search
            .local_content_search(&tenant, query, filter, &cache_config)
    }

    pub async fn sync_project_now(
        &self,
        project_key: &ProjectKey,
        full_reconcile: bool,
    ) -> Result<SyncReport, JiraError> {
        let (tenant, policy, offline, _, gateway) = self.session_parts().await;
        if offline {
            return Err(JiraError::Offline {
                operation: format!("sync project {}", project_key),
            });
        }
        let cancel = CancellationToken::new();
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
                &cancel,
            )
            .await
    }

    pub async fn index_coverage(&self) -> Result<IndexCoverage, JiraError> {
        let (tenant, policy, _, _, _) = self.session_parts().await;
        self.storage.index_coverage(&tenant, policy)
    }

    // -------------------------------------------------------------------------
    // Saved Views, Favourites, Recents, Preferences, Optional MCP
    // -------------------------------------------------------------------------

    pub async fn list_saved_views(&self) -> Result<Vec<SavedView>, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.list_saved_views(&tenant)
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
        self.storage.save_view(&tenant, &view)?;
        Ok(view)
    }

    pub async fn delete_saved_view(&self, id: &SavedViewId) -> Result<(), JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.delete_saved_view(&tenant, id)
    }

    pub async fn list_recent_issues(&self, limit: usize) -> Result<Vec<RecentIssue>, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.list_recent_issues(&tenant, limit)
    }

    pub async fn toggle_favourite_issue(&self, key: &IssueKey) -> Result<bool, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.toggle_favourite_issue(&tenant, key)
    }

    pub async fn list_favourite_issues(&self) -> Result<Vec<IssueKey>, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.list_favourite_issues(&tenant)
    }

    pub async fn load_preferences(&self) -> Result<WorkspacePreferences, JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.load_preferences(&tenant)
    }

    pub async fn save_preferences(&self, prefs: &WorkspacePreferences) -> Result<(), JiraError> {
        let tenant = self.active_tenant().await;
        self.storage.save_preferences(&tenant, prefs)
    }

    pub async fn configure_mcp(&self, config: McpConfig) -> Result<(), JiraError> {
        if config.enabled {
            config.validate()?;
        }
        let mut guard = self.mcp.write().await;
        *guard = RovoMcpAdapter::new(config);
        Ok(())
    }

    pub async fn semantic_search(
        &self,
        query: &str,
        project_scope: Option<&ProjectKey>,
    ) -> Result<Vec<SemanticSearchHit>, JiraError> {
        let guard = self.mcp.read().await;
        guard.semantic_search(query, project_scope).await
    }

    // -------------------------------------------------------------------------
    // Helpers
    // -------------------------------------------------------------------------

    fn persist_edit_draft(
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
        self.storage.save_draft(tenant, policy, &draft)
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_jira_credentials::InMemoryCredentialStore;

    #[tokio::test]
    async fn full_mvp_workflow_browse_edit_transition_comment_search_offline() {
        let storage = SqliteStorage::open_in_memory().expect("db");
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
            .add_comment(&transitioned, "Unsent offline comment")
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

        // FR-15: purge clears local cache
        svc.sign_out_and_purge().await.expect("purge ok");
        let cov = svc.index_coverage().await.expect("coverage");
        assert_eq!(cov.indexed_issues, 0);
    }
}
