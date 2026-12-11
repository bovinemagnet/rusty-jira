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

use chrono::{DateTime, Duration, Utc};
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

/// Days after which an incremental project sync also runs a complete membership scan, to
/// evict issues deleted or moved out since the last one (ADR-008).
pub const RECONCILE_INTERVAL_DAYS: i64 = 7;

/// Bounds the pages one traversal fetches, for memory and work per cycle.
const MAX_PAGES_PER_SYNC: usize = 200;

/// Issues asked for per page of a membership scan. Jira returns the most issues per page
/// when only the ID is requested, and may return fewer than asked; pagination follows its
/// token either way.
const MEMBERSHIP_PAGE_SIZE: u32 = 1000;

/// Where an incremental scan's `updated` window starts: the overlap before the watermark.
/// A watermark later than `now` means the clock stepped back since it was recorded; it is
/// clamped to `now`, so the window still reaches back the whole overlap instead of
/// collapsing to nothing.
fn incremental_window_start(watermark: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    watermark.min(now) - Duration::minutes(WATERMARK_OVERLAP_MINS)
}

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
    /// True when the page cap stopped the traversal before the end of the project: the
    /// issues fetched are kept, but the cache does not cover the whole project.
    pub truncated: bool,
}

/// Jira's answer to `request`, or [`JiraError::Cancelled`] as soon as `cancel` is cancelled.
/// The request is then dropped where it is, even waiting to be sent again after a rate limit,
/// so nothing more is sent. Only for reads: a write dropped part-way may have been made.
async fn unless_cancelled<T>(
    cancel: &CancellationToken,
    request: impl Future<Output = Result<T, JiraError>>,
) -> Result<T, JiraError> {
    cancel
        .run_until_cancelled(request)
        .await
        .unwrap_or(Err(JiraError::Cancelled))
}

/// Lists every project Jira gives access to, page by page, and says whether the listing is
/// complete: absence from it is proof of removal only when the server marked the last page
/// and the listing holds as many projects as any total it reported. Anything less, such as
/// an empty page that was not marked last, is inconclusive.
async fn list_all_projects(
    gateway: &Arc<dyn JiraGateway>,
    cancel: &CancellationToken,
) -> Result<(Vec<Project>, bool), JiraError> {
    let mut all = Vec::new();
    let mut start_at = 0u32;
    let mut reached_last_page = false;
    let mut reported_total = None;
    loop {
        let request = gateway.projects(PageRequest {
            cursor: None,
            start_at,
            max_results: 50,
            query: None,
        });
        let page = unless_cancelled(cancel, request).await?;
        let count = page.projects.len() as u32;
        all.extend(page.projects);
        reported_total = page.total.or(reported_total);
        if page.is_last {
            reached_last_page = true;
            break;
        }
        if count == 0 {
            break;
        }
        start_at = start_at.saturating_add(count);
    }
    let distinct = all.iter().map(|p| &p.id).collect::<HashSet<_>>().len();
    let complete =
        reached_last_page && reported_total.is_none_or(|total| distinct == total as usize);
    Ok((all, complete))
}

#[derive(Clone)]
pub struct SyncCoordinator {
    storage: SqliteStorage,
}

impl SyncCoordinator {
    pub fn new(storage: SqliteStorage) -> Self {
        Self { storage }
    }

    /// Syncs all accessible projects for the tenant. When the listing is complete, cached
    /// projects missing from it are evicted with their issues and related data; a failed or
    /// partial listing evicts nothing.
    pub async fn sync_projects(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        gateway: &Arc<dyn JiraGateway>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Project>, JiraError> {
        let (all, complete) = list_all_projects(gateway, cancel).await?;
        self.storage
            .upsert_projects(tenant.clone(), policy, all.clone())
            .await?;
        if complete {
            let evicted = self
                .storage
                .evict_projects_missing_from(tenant.clone(), all.clone())
                .await?;
            if evicted > 0 {
                info!(evicted, "evicted projects no longer listed by Jira");
            }
        } else {
            warn!(
                listed = all.len(),
                "project listing incomplete; no projects evicted"
            );
        }
        Ok(all)
    }

    /// Lists all accessible projects and stores them, updating their names and Jira stars and
    /// adding new ones, but evicts nothing, as an incremental refresh should not (#3).
    pub async fn refresh_projects(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        gateway: &Arc<dyn JiraGateway>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Project>, JiraError> {
        let (all, _) = list_all_projects(gateway, cancel).await?;
        self.storage
            .upsert_projects(tenant.clone(), policy, all.clone())
            .await?;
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
        // `Disabled` caches nothing, so it keeps no checkpoint either: every scan is full,
        // and no watermark is left to make a later scan under a caching policy skip issues.
        let keeps_checkpoint = policy != CachePolicy::Disabled;
        let prev_state = if keeps_checkpoint {
            self.storage
                .get_sync_state(tenant.clone(), scope.clone())
                .await?
        } else {
            None
        };
        let sync_started_at = Utc::now();

        let use_incremental =
            !options.full_reconcile && prev_state.as_ref().and_then(|s| s.watermark).is_some();
        let mut builder = JqlBuilder::new().project(project_key);
        if use_incremental && let Some(wm) = prev_state.as_ref().and_then(|s| s.watermark) {
            builder = builder.updated_since(
                incremental_window_start(wm, sync_started_at),
                sync_started_at,
            );
        }
        // Oldest first, so a traversal cut off at the page cap has committed every issue up to
        // the last one it reached, and the next run can resume from there.
        let jql = builder
            .order_by(SortField::Updated, SortDirection::Asc)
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
        // Set when the page cap stops the traversal while the server still had more pages.
        let mut truncated = false;

        let traverse_result: Result<(), JiraError> = async {
            loop {
                let mut query = IssueQuery::for_jql(jql.clone());
                query.next_page_token = next_token.clone();
                query.max_results = 50;

                let page = unless_cancelled(cancel, gateway.search(query)).await?;
                pages_fetched += 1;

                // Deduplicate by immutable issue ID within the traversal
                let mut batch = Vec::with_capacity(page.issues.len());
                for issue in page.issues {
                    if seen_ids.insert(issue.id.clone()) {
                        batch.push(issue);
                    }
                }

                self.storage
                    .upsert_issues(tenant.clone(), policy, batch.clone())
                    .await?;
                synced_issues.extend(batch);

                if page.is_last || page.next_page_token.is_none() {
                    break;
                }
                if pages_fetched >= MAX_PAGES_PER_SYNC {
                    truncated = true;
                    break;
                }
                next_token = page.next_page_token;
            }
            Ok(())
        }
        .await;

        if let Err(err) = traverse_result {
            if matches!(err, JiraError::Cancelled) {
                // A superseded or user-cancelled sync is not a failure: keep the previous
                // checkpoint (and any genuine earlier error) exactly as it was.
                debug!(scope = %scope, "project sync cancelled; checkpoint unchanged");
                return Err(err);
            }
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
            if keeps_checkpoint {
                let _ = self
                    .storage
                    .upsert_sync_state(tenant.clone(), failed_state)
                    .await;
            }
            return Err(err);
        }

        // Only reconcile and evict missing issues on a COMPLETE membership traversal (PRD
        // Section 9: never treat incomplete or failed scans as deletion proof). A full scan is
        // one; an incremental run adds a key-only scan of the project once the last
        // reconcile is RECONCILE_INTERVAL_DAYS old, or was never recorded.
        let reconcile_due = use_incremental
            && !truncated
            && self
                .storage
                .last_reconciled_at(tenant.clone(), scope.clone())
                .await?
                .is_none_or(|at| sync_started_at - at >= Duration::days(RECONCILE_INTERVAL_DAYS));
        let mut reconciled = false;
        let issues_evicted = if !use_incremental && !truncated {
            reconciled = true;
            self.storage
                .reconcile_project_membership(tenant.clone(), project_key.clone(), seen_ids)
                .await?
        } else if reconcile_due {
            match self.scan_membership(project_key, gateway, cancel).await {
                Ok(Some(live_ids)) => {
                    reconciled = true;
                    self.storage
                        .reconcile_project_membership(tenant.clone(), project_key.clone(), live_ids)
                        .await?
                }
                Ok(None) => {
                    warn!(scope = %scope, "membership scan stopped at the page cap; nothing evicted");
                    0
                }
                Err(JiraError::Cancelled) => {
                    debug!(scope = %scope, "membership scan cancelled; checkpoint unchanged");
                    return Err(JiraError::Cancelled);
                }
                // The delta itself is committed; the reconcile stays due and runs next time.
                Err(err) => {
                    warn!(scope = %scope, error = %err, "membership scan failed; nothing evicted");
                    0
                }
            }
        } else {
            0
        };

        // Backfill paginated comments if policy allows. Comment coverage is sticky: an
        // incremental run only refreshes updated issues, so it cannot restore comments a
        // previous run missed. When coverage was left partial, backfill every cached issue,
        // unless the page cap cut this run short: it then fetches comments only for the issues
        // it reached, and the backfill waits for a run that reaches the end.
        let fetch_comments = options.sync_comments && policy == CachePolicy::FullSelectedProjects;
        let prev_comments_complete = prev_state.as_ref().is_some_and(|s| s.comments_complete);
        let backfill_all_cached =
            fetch_comments && use_incremental && !prev_comments_complete && !truncated;
        let cached_issues;
        let comment_targets: &[Issue] = if backfill_all_cached {
            cached_issues = self.cached_project_issues(tenant, project_key).await?;
            &cached_issues
        } else {
            &synced_issues
        };
        let mut comments_synced = 0usize;
        let mut run_comments_ok = fetch_comments;
        if fetch_comments {
            for issue in comment_targets {
                // A cancelled backfill, like a cancelled traversal, leaves the checkpoint as
                // it was: the issues committed so far are simply read again next time.
                if cancel.is_cancelled() {
                    debug!(scope = %scope, "comment backfill cancelled; checkpoint unchanged");
                    return Err(JiraError::Cancelled);
                }
                match self
                    .sync_issue_comments(tenant, policy, issue, gateway, cancel)
                    .await
                {
                    Ok(count) => comments_synced += count,
                    Err(JiraError::Cancelled) => {
                        debug!(scope = %scope, "comment backfill cancelled; checkpoint unchanged");
                        return Err(JiraError::Cancelled);
                    }
                    Err(e) => {
                        warn!(issue = %issue.key, error = %e, "comment backfill partial failure");
                        run_comments_ok = false;
                    }
                }
            }
        }
        // Only a pass that fetched comments for every issue in scope may mark coverage
        // complete; any other pass can at most preserve the previous state.
        let covered_every_issue = !truncated && (!use_incremental || backfill_all_cached);
        let comments_complete = run_comments_ok && (covered_every_issue || prev_comments_complete);

        let (indexed_issues, indexed_comments) = self
            .storage
            .project_index_counts(tenant.clone(), project_key.clone())
            .await?;
        let completed_at = Utc::now();
        let new_state = if truncated {
            // The traversal ran oldest first, so every issue updated before the newest one it
            // committed is cached. The checkpoint moves up to that issue, never past it and
            // never back, so the next run resumes there; the run is not recorded as completed
            // and the gap shows in coverage.
            let prev_watermark = prev_state.as_ref().and_then(|s| s.watermark);
            // A time at or after the start cannot be a position reached (an unreadable
            // `updated` is the earliest time, not "now", since #24, but a clock ahead of ours
            // could still give one), so it is ignored: a lower watermark only costs a re-read.
            let newest_committed = synced_issues
                .iter()
                .map(|i| i.updated_at)
                .filter(|at| *at < sync_started_at)
                .max();
            warn!(
                scope = %scope,
                pages = pages_fetched,
                "project sync stopped at the page cap; resuming from the last committed issue"
            );
            SyncState {
                scope: scope.clone(),
                watermark: prev_watermark.max(newest_committed),
                last_completed_at: prev_state.as_ref().and_then(|s| s.last_completed_at),
                indexed_issues,
                indexed_comments,
                comments_complete: false,
                last_error: Some(format!(
                    "Sync stopped after {MAX_PAGES_PER_SYNC} pages before reaching the end; \
                     the local cache does not cover the whole project."
                )),
            }
        } else {
            SyncState {
                scope: scope.clone(),
                watermark: Some(sync_started_at),
                last_completed_at: Some(completed_at),
                indexed_issues,
                indexed_comments,
                comments_complete,
                last_error: None,
            }
        };
        if keeps_checkpoint {
            self.storage
                .upsert_sync_state(tenant.clone(), new_state)
                .await?;
            if reconciled {
                self.storage
                    .record_reconciled_at(tenant.clone(), scope.clone(), sync_started_at)
                    .await?;
            }
        }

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
            truncated,
        })
    }

    /// Lists the IDs of every issue in a project on the server, requesting nothing else.
    /// Returns `None` when the page cap stops the scan first: an incomplete membership is no
    /// proof of deletion. The sparse results are never stored.
    async fn scan_membership(
        &self,
        project_key: &ProjectKey,
        gateway: &Arc<dyn JiraGateway>,
        cancel: &CancellationToken,
    ) -> Result<Option<HashSet<IssueId>>, JiraError> {
        // Key order keeps pages stable while issues are updated during the scan.
        let jql = JqlBuilder::new()
            .project(project_key)
            .order_by(SortField::Key, SortDirection::Asc)
            .build();
        let mut live_ids = HashSet::new();
        let mut next_token: Option<String> = None;
        for _ in 0..MAX_PAGES_PER_SYNC {
            let mut query = IssueQuery::for_jql(jql.clone());
            query.fields = vec!["id".into()];
            query.max_results = MEMBERSHIP_PAGE_SIZE;
            query.next_page_token = next_token.take();
            let page = unless_cancelled(cancel, gateway.search(query)).await?;
            live_ids.extend(page.issues.into_iter().map(|issue| issue.id));
            if page.is_last || page.next_page_token.is_none() {
                return Ok(Some(live_ids));
            }
            next_token = page.next_page_token;
        }
        Ok(None)
    }

    /// Reads every cached issue of a project, page by page, for a full comment backfill.
    async fn cached_project_issues(
        &self,
        tenant: &TenantKey,
        project_key: &ProjectKey,
    ) -> Result<Vec<Issue>, JiraError> {
        const PAGE: usize = 500;
        let mut all = Vec::new();
        loop {
            let page = self
                .storage
                .list_issues(
                    tenant.clone(),
                    Some(project_key.clone()),
                    None,
                    PAGE,
                    all.len(),
                )
                .await?;
            let count = page.len();
            all.extend(page);
            if count < PAGE {
                return Ok(all);
            }
        }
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
            let request = gateway.comments(
                issue.key.as_str(),
                PageRequest {
                    cursor: None,
                    start_at,
                    max_results: 50,
                    query: None,
                },
            );
            let page = unless_cancelled(cancel, request).await?;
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
        self.storage
            .replace_issue_comments(
                tenant.clone(),
                policy,
                issue.id.clone(),
                issue.key.clone(),
                issue.project_key.clone(),
                all_comments,
            )
            .await?;
        Ok(total)
    }
}

#[cfg(test)]
mod coordinator_tests;
