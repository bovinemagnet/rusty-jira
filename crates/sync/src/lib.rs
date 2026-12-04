//! Synchronization coordinator and incremental refresh engine (PRD Section 9 & ADR-008).
//!
//! Lifecycle:
//! 1. Fetch projects (paginated).
//! 2. Fetch visible / selected project issues via enhanced cursor-based JQL search.
//! 3. Overlapping incremental refresh window (5-minute overlap) to tolerate clock skew
//!    and Jira search index lag; checkpoints advance ONLY after committed traversal.
//! 4. Paginated comment backfill per issue (independent of issue `updated_at`).
//! 5. Periodic complete-membership reconciliation: evicts unavailable issues and updates
//!    SQLite FTS5 atomically ONLY when a full traversal succeeds without error or cancellation.

use chrono::{Duration, Utc};
use rusty_jira_domain::*;
use rusty_jira_search::JqlBuilder;
use rusty_jira_storage::SqliteStorage;
use std::collections::HashSet;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Overlap window subtracted from last watermark during incremental sync to handle
/// server clock granularity and indexing lag.
const WATERMARK_OVERLAP_MINS: i64 = 5;

#[derive(Debug, Clone, Copy)]
pub struct SyncOptions {
    pub sync_comments: bool,
    pub full_reconcile: bool,
}

#[derive(Debug, Clone)]
pub struct SyncReport {
    pub scope: String,
    pub projects_synced: usize,
    pub issues_synced: usize,
    pub comments_synced: usize,
    pub issues_evicted: usize,
    pub completed_at: chrono::DateTime<Utc>,
}

#[derive(Clone)]
pub struct SyncCoordinator {
    storage: SqliteStorage,
}

impl SyncCoordinator {
    pub fn new(storage: SqliteStorage) -> Self {
        Self { storage }
    }

    /// Syncs all accessible projects for the tenant.
    pub async fn sync_projects(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        gateway: &Arc<dyn JiraGateway>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Project>, JiraError> {
        let mut all = Vec::new();
        let mut start_at = 0u32;

        loop {
            if cancel.is_cancelled() {
                return Err(JiraError::Cancelled);
            }
            let page = gateway
                .projects(PageRequest {
                    cursor: None,
                    start_at,
                    max_results: 50,
                    query: None,
                })
                .await?;
            let count = page.projects.len() as u32;
            all.extend(page.projects);
            if page.is_last || count == 0 {
                break;
            }
            start_at = start_at.saturating_add(count);
        }

        self.storage.upsert_projects(tenant, policy, &all)?;
        Ok(all)
    }

    /// Runs an incremental (or initial full) sync for a single project, optionally
    /// backfilling paginated comments and reconciling membership on full scans.
    pub async fn sync_project(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        project_key: &ProjectKey,
        gateway: &Arc<dyn JiraGateway>,
        options: SyncOptions,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, JiraError> {
        let scope = format!("project:{}", project_key.as_str());
        let prev_state = self.storage.get_sync_state(tenant, &scope)?;
        let sync_started_at = Utc::now();

        let use_incremental =
            !options.full_reconcile && prev_state.as_ref().and_then(|s| s.watermark).is_some();
        let mut builder = JqlBuilder::new().project(project_key);
        if use_incremental && let Some(wm) = prev_state.as_ref().and_then(|s| s.watermark) {
            let overlap_since = wm - Duration::minutes(WATERMARK_OVERLAP_MINS);
            builder = builder.updated_since_rfc3339(&overlap_since);
        }
        let jql = builder
            .order_by(SortField::Updated, SortDirection::Desc)
            .build();

        debug!(
            scope = %scope,
            %jql,
            full_reconcile = options.full_reconcile,
            "starting project sync"
        );

        let mut next_token: Option<String> = None;
        let mut seen_ids: HashSet<IssueId> = HashSet::new();
        let mut synced_issues: Vec<Issue> = Vec::new();
        let mut pages_fetched = 0usize;
        const MAX_PAGES_PER_SYNC: usize = 200; // bounded memory/work per cycle

        let traverse_result: Result<(), JiraError> = async {
            loop {
                if cancel.is_cancelled() {
                    return Err(JiraError::Cancelled);
                }
                let mut query = IssueQuery::for_jql(jql.clone());
                query.next_page_token = next_token.clone();
                query.max_results = 50;

                let page = gateway.search(query).await?;
                pages_fetched += 1;

                // Deduplicate by immutable issue ID within the traversal
                let mut batch = Vec::with_capacity(page.issues.len());
                for issue in page.issues {
                    if seen_ids.insert(issue.id.clone()) {
                        batch.push(issue);
                    }
                }

                self.storage.upsert_issues(tenant, policy, &batch)?;
                synced_issues.extend(batch);

                if page.is_last
                    || page.next_page_token.is_none()
                    || pages_fetched >= MAX_PAGES_PER_SYNC
                {
                    break;
                }
                next_token = page.next_page_token;
            }
            Ok(())
        }
        .await;

        if let Err(err) = traverse_result {
            warn!(scope = %scope, error = %err, "project sync interrupted; watermark NOT advanced");
            let mut failed_state = prev_state.unwrap_or(SyncState {
                scope: scope.clone(),
                watermark: None,
                last_completed_at: None,
                indexed_issues: 0,
                indexed_comments: 0,
                comments_complete: false,
                last_error: None,
            });
            failed_state.last_error = Some(err.actionable_message());
            let _ = self.storage.upsert_sync_state(tenant, &failed_state);
            return Err(err);
        }

        // Only reconcile and evict missing issues on a COMPLETE non-incremental traversal
        // (PRD Section 9: never treat incomplete or failed scans as deletion proof).
        let issues_evicted = if !use_incremental && pages_fetched < MAX_PAGES_PER_SYNC {
            self.storage
                .reconcile_project_membership(tenant, project_key, &seen_ids)?
        } else {
            0
        };

        // Backfill paginated comments for synced issues if policy allows
        let mut comments_synced = 0usize;
        let mut comments_complete = true;
        if options.sync_comments && policy == CachePolicy::FullSelectedProjects {
            for issue in &synced_issues {
                if cancel.is_cancelled() {
                    comments_complete = false;
                    break;
                }
                match self
                    .sync_issue_comments(tenant, policy, issue, gateway, cancel)
                    .await
                {
                    Ok(count) => comments_synced += count,
                    Err(e) => {
                        warn!(issue = %issue.key, error = %e, "comment backfill partial failure");
                        comments_complete = false;
                    }
                }
            }
        } else {
            comments_complete = false;
        }

        let coverage = self.storage.index_coverage(tenant, policy)?;
        let completed_at = Utc::now();
        let new_state = SyncState {
            scope: scope.clone(),
            watermark: Some(sync_started_at),
            last_completed_at: Some(completed_at),
            indexed_issues: coverage.indexed_issues,
            indexed_comments: coverage.indexed_comments,
            comments_complete,
            last_error: None,
        };
        self.storage.upsert_sync_state(tenant, &new_state)?;

        info!(
            scope = %scope,
            issues = synced_issues.len(),
            comments = comments_synced,
            evicted = issues_evicted,
            "completed project sync"
        );

        Ok(SyncReport {
            scope,
            projects_synced: 1,
            issues_synced: synced_issues.len(),
            comments_synced,
            issues_evicted,
            completed_at,
        })
    }

    /// Paginates and replaces comments for a single issue so comment edits and deletions
    /// are faithfully reflected in local cache and FTS5.
    pub async fn sync_issue_comments(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        issue: &Issue,
        gateway: &Arc<dyn JiraGateway>,
        cancel: &CancellationToken,
    ) -> Result<usize, JiraError> {
        let mut all_comments = Vec::new();
        let mut start_at = 0u32;

        loop {
            if cancel.is_cancelled() {
                return Err(JiraError::Cancelled);
            }
            let page = gateway
                .comments(
                    issue.key.as_str(),
                    PageRequest {
                        cursor: None,
                        start_at,
                        max_results: 50,
                        query: None,
                    },
                )
                .await?;
            let count = page.comments.len() as u32;
            for mut c in page.comments {
                // Ensure comment uses immutable issue_id
                c.issue_id = issue.id.clone();
                all_comments.push(c);
            }
            if page.is_last || count == 0 {
                break;
            }
            start_at = start_at.saturating_add(count);
        }

        let total = all_comments.len();
        self.storage.replace_issue_comments(
            tenant,
            policy,
            &issue.id,
            &issue.key,
            &issue.project_key,
            &all_comments,
        )?;
        Ok(total)
    }
}
