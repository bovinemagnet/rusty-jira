//! Unified Search Service: Quick Lookup, SQLite FTS5 Content Search, and Live JQL
//! (PRD Section 8).
//!
//! Never silently merges local cache results with live Jira results — each response
//! carries an explicit `DataSource` and `IndexCoverage`.

use chrono::{DateTime, Duration, Utc};
use rusty_jira_domain::*;
use rusty_jira_storage::{RawSearchMatch, SqliteStorage};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Escapes a string literal for safe embedding inside a Jira JQL double-quoted value.
pub fn escape_jql_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' | '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Builds deterministic JQL queries without forcing users to hand-write JQL for ordinary filters.
#[derive(Debug, Default, Clone)]
pub struct JqlBuilder {
    clauses: Vec<String>,
    order_by: Option<String>,
}

impl JqlBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn project(mut self, key: &ProjectKey) -> Self {
        self.clauses
            .push(format!("project = \"{}\"", escape_jql_string(key.as_str())));
        self
    }

    pub fn status(mut self, status_name: &str) -> Self {
        self.clauses
            .push(format!("status = \"{}\"", escape_jql_string(status_name)));
        self
    }

    pub fn status_not_done(mut self) -> Self {
        self.clauses.push("statusCategory != Done".to_owned());
        self
    }

    pub fn assigned_to_current_user(mut self) -> Self {
        self.clauses
            .push("assignee = currentUser() AND resolution IS EMPTY".to_owned());
        self
    }

    pub fn assignee_account_id(mut self, account_id: &UserAccountId) -> Self {
        self.clauses.push(format!(
            "assignee = \"{}\"",
            escape_jql_string(account_id.as_str())
        ));
        self
    }

    pub fn issue_type(mut self, name: &str) -> Self {
        self.clauses
            .push(format!("issuetype = \"{}\"", escape_jql_string(name)));
        self
    }

    pub fn text_contains(mut self, text: &str) -> Self {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            self.clauses
                .push(format!("text ~ \"{}\"", escape_jql_string(trimmed)));
        }
        self
    }

    /// Restricts results to issues updated at or after `since`, expressed relative to `now`.
    ///
    /// Jira reads absolute JQL dates in the searching user's configured time zone, not UTC,
    /// so an absolute literal would shift the window by the user's offset. A relative period
    /// (`"-Nm"`, quoted so it is not read as epoch milliseconds) is time-zone independent.
    /// Partial minutes round up so the window never starts later than `since`.
    pub fn updated_since(mut self, since: DateTime<Utc>, now: DateTime<Utc>) -> Self {
        let elapsed_ms = (now - since).num_milliseconds().max(0);
        let minutes = elapsed_ms.saturating_add(59_999) / 60_000;
        self.clauses.push(format!("updated >= \"-{minutes}m\""));
        self
    }

    pub fn order_by(mut self, field: SortField, dir: SortDirection) -> Self {
        let f = match field {
            SortField::Updated => "updated",
            SortField::Created => "created",
            SortField::Priority => "priority",
            SortField::Key => "key",
            SortField::Status => "status",
        };
        let d = match dir {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        };
        // `key` is the stable tiebreak; repeating it when it is already the sort field is redundant.
        self.order_by = Some(match field {
            SortField::Key => format!("ORDER BY key {d}"),
            _ => format!("ORDER BY {f} {d}, key ASC"),
        });
        self
    }

    pub fn build(self) -> String {
        let where_part = self.clauses.join(" AND ");
        match (where_part.is_empty(), self.order_by) {
            (true, Some(ord)) => ord,
            (true, None) => "ORDER BY updated DESC, key ASC".to_owned(),
            (false, Some(ord)) => format!("{where_part} {ord}"),
            (false, None) => format!("{where_part} ORDER BY updated DESC, key ASC"),
        }
    }
}

/// Sanitizes arbitrary user search input into a valid SQLite FTS5 `MATCH` expression.
/// Preserves technical identifiers (`ARCH-124`, `com.example.Service`, `NullPointerException`,
/// `spring.graphql`) and prevents FTS5 syntax errors from unmatched quotes or operators.
pub fn sanitize_fts_query(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut terms = Vec::new();
    for token in trimmed.split_whitespace() {
        let cleaned: String = token
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        // Quote each token so hyphens (ARCH-124) aren't parsed as FTS5 NOT operator,
        // and add prefix wildcard `*` for interactive incremental typing when length >= 2.
        let escaped = cleaned.replace('"', "\"\"");
        if cleaned.len() >= 2 && !cleaned.contains('.') {
            terms.push(format!("\"{escaped}\"*"));
        } else {
            terms.push(format!("\"{escaped}\""));
        }
    }

    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" AND "))
    }
}

#[derive(Clone)]
pub struct SearchService {
    storage: SqliteStorage,
}

impl SearchService {
    pub fn new(storage: SqliteStorage) -> Self {
        Self { storage }
    }

    /// Quick lookup (Ctrl/Cmd+K):
    /// 1. Searches local cached keys & titles (exact key first, prefix next).
    /// 2. If `query` looks like an exact Jira key (e.g. `ARCH-124`) and isn't found
    ///    locally, falls back to an authoritative server lookup via `JiraGateway`.
    pub async fn quick_lookup(
        &self,
        tenant: &TenantKey,
        query: &str,
        gateway: Option<&Arc<dyn JiraGateway>>,
        limit: usize,
    ) -> Result<(Vec<Issue>, DataSource), JiraError> {
        let q = query.trim();
        if q.is_empty() {
            let recent = self.storage.list_issues(tenant, None, None, limit, 0)?;
            return Ok((recent, DataSource::LocalCache));
        }

        let mut local = self.storage.quick_lookup_issues(tenant, q, limit)?;
        let exact_local = local.iter().any(|i| i.key.as_str().eq_ignore_ascii_case(q));

        if !exact_local
            && is_valid_issue_key(q)
            && let Some(gw) = gateway
        {
            match gw.issue(q).await {
                Ok(remote_issue) => {
                    local.insert(0, remote_issue);
                    return Ok((local, DataSource::LiveServer));
                }
                // Rejected credentials must be shown, not hidden behind cached matches.
                Err(e @ (JiraError::Unauthorized(_) | JiraError::Forbidden(_))) => return Err(e),
                Err(_) => {}
            }
        }

        Ok((local, DataSource::LocalCache))
    }

    /// Local SQLite FTS5 content search (Ctrl/Cmd+Shift+F) with BM25 ranking,
    /// exact-key & summary boosts, grouped excerpts with comment provenance,
    /// and explicit index coverage + staleness metadata.
    pub fn local_content_search(
        &self,
        tenant: &TenantKey,
        query: &str,
        filter: &SearchFilter,
        cache_config: &CacheConfig,
    ) -> Result<SearchResponse, JiraError> {
        let coverage = self.storage.index_coverage(tenant, cache_config.policy)?;
        // A search within one project is as fresh as that project's last sync; any other
        // search is as fresh as the stalest synced project.
        let synced_at = match &filter.project_key {
            Some(key) => coverage
                .project_sync_times
                .iter()
                .find(|(k, _)| k == key)
                .and_then(|(_, at)| *at),
            None => coverage.last_sync_at,
        };
        let stale = synced_at.is_none_or(|ts| {
            Utc::now() - ts > Duration::hours(i64::from(cache_config.max_age_hours))
        });

        let trimmed = query.trim();
        if trimmed.is_empty() || cache_config.policy == CachePolicy::Disabled {
            return Ok(SearchResponse {
                query: trimmed.to_owned(),
                hits: Vec::new(),
                total_matched: 0,
                source: DataSource::LocalCache,
                coverage,
                stale,
            });
        }

        let limit = if filter.limit == 0 { 50 } else { filter.limit };
        let raw_fetch = (limit + filter.offset).saturating_mul(4).max(100);

        let mut raw_matches = if filter.literal_substring {
            self.storage
                .search_literal(tenant, trimmed, filter, raw_fetch)?
        } else if let Some(fts_expr) = sanitize_fts_query(trimmed) {
            let mut fts_hits = self
                .storage
                .search_fts(tenant, &fts_expr, filter, raw_fetch)?;
            // Fallback to literal identifier match if FTS returns nothing for punctuated symbols
            if fts_hits.is_empty() && trimmed.chars().any(|c| matches!(c, '.' | ':' | '/')) {
                fts_hits = self
                    .storage
                    .search_literal(tenant, trimmed, filter, raw_fetch)?;
            }
            fts_hits
        } else {
            self.storage
                .search_literal(tenant, trimmed, filter, raw_fetch)?
        };
        if cache_config.policy == CachePolicy::MetadataOnly {
            // ADR-004: MetadataOnly keeps no descriptions or comments, so never serve them,
            // even if an index entry from a fuller policy has not been purged yet.
            raw_matches.retain(|m| {
                matches!(
                    m.source_type,
                    SearchFieldKind::Key | SearchFieldKind::Summary
                )
            });
        }

        let grouped = group_and_rank(raw_matches, trimmed);
        let total_matched = grouped.len();
        let page_hits = grouped
            .into_iter()
            .skip(filter.offset)
            .take(limit)
            .collect();

        Ok(SearchResponse {
            query: trimmed.to_owned(),
            hits: page_hits,
            total_matched,
            source: DataSource::LocalCache,
            coverage,
            stale,
        })
    }

    /// Live JQL search directly against Jira Cloud REST v3 (`POST /search/jql`).
    pub async fn live_jql_search(
        &self,
        gateway: &Arc<dyn JiraGateway>,
        jql: &str,
        next_page_token: Option<String>,
        max_results: u32,
    ) -> Result<IssuePage, JiraError> {
        let mut query = IssueQuery::for_jql(jql);
        query.next_page_token = next_page_token;
        query.max_results = max_results;
        gateway.search(query).await
    }
}

fn group_and_rank(raw_matches: Vec<RawSearchMatch>, query: &str) -> Vec<SearchHit> {
    let q_upper = query.to_ascii_uppercase();
    let mut by_issue: BTreeMap<String, SearchHit> = BTreeMap::new();

    for m in raw_matches {
        // SQLite BM25 returns negative values where more negative = better.
        // Invert to positive score and apply domain boosts (exact key > summary > description > comment).
        let base_score = (-m.raw_rank).max(0.1);
        let field_boost = match m.source_type {
            SearchFieldKind::Key => {
                if m.issue_key.as_str().to_ascii_uppercase() == q_upper {
                    100.0
                } else {
                    20.0
                }
            }
            SearchFieldKind::Summary => 8.0,
            SearchFieldKind::Description => 2.5,
            SearchFieldKind::Comment => 1.5,
        };
        let score = base_score * field_boost;

        let excerpt = SearchExcerpt {
            field: m.source_type,
            source_id: m.source_id,
            snippet: m.snippet,
            author: m.author,
            updated_at: Some(m.doc_updated_at),
            score,
        };

        let entry = by_issue
            .entry(m.issue_id.as_str().to_owned())
            .or_insert_with(|| SearchHit {
                issue_id: m.issue_id,
                issue_key: m.issue_key,
                project_key: m.project_key,
                summary: m.summary,
                status_name: m.status_name,
                status_category: m.status_category,
                updated_at: m.issue_updated_at,
                best_score: score,
                excerpts: Vec::new(),
                source: DataSource::LocalCache,
            });

        if score > entry.best_score {
            entry.best_score = score;
        }
        entry.excerpts.push(excerpt);
    }

    let mut hits: Vec<SearchHit> = by_issue.into_values().collect();
    for hit in &mut hits {
        hit.excerpts.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    hits.sort_by(|a, b| {
        b.best_score
            .partial_cmp(&a.best_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    hits
}

#[cfg(test)]
mod service_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use rusty_jira_adf::AdfDocument;

    #[test]
    fn jql_escaping_and_builder() {
        let jql = JqlBuilder::new()
            .project(&ProjectKey::new("ARCH"))
            .status_not_done()
            .text_contains("quote \"test\" \\ slash")
            .order_by(SortField::Updated, SortDirection::Desc)
            .build();
        assert!(jql.contains("project = \"ARCH\""));
        assert!(jql.contains("statusCategory != Done"));
        assert!(jql.contains("text ~ \"quote \\\"test\\\" \\\\ slash\""));
        assert!(jql.ends_with("ORDER BY updated DESC, key ASC"));
    }

    #[test]
    fn fts_sanitization_preserves_technical_identifiers() {
        assert_eq!(
            sanitize_fts_query("ARCH-124"),
            Some("\"ARCH-124\"*".to_owned())
        );
        assert_eq!(
            sanitize_fts_query("com.example.Service NullPointerException"),
            Some("\"com.example.Service\" AND \"NullPointerException\"*".to_owned())
        );
        assert_eq!(sanitize_fts_query("   \"\"\"   "), None);
    }

    #[test]
    fn exact_key_ranks_above_description_mention() {
        let storage = SqliteStorage::open_in_memory().expect("mem");
        let site = AccountSite {
            account_id: AccountId::new("a1"),
            site_id: SiteId::new("s1"),
            display_name: "Demo".into(),
            base_url: "https://example.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::Demo,
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        };
        storage.upsert_account_site(&site).expect("site");
        let tenant = site.tenant_key();

        let now = Utc::now();
        let make = |id: &str, key: &str, sum: &str, desc: &str| Issue {
            site_id: SiteId::new("s1"),
            id: IssueId::new(id),
            key: IssueKey::new(key),
            project_id: ProjectId::new("p1"),
            project_key: ProjectKey::new("ARCH"),
            summary: sum.into(),
            description_adf: Some(AdfDocument::from_plain_text(desc).into_value()),
            status: Status {
                id: StatusId::new("1"),
                name: "Open".into(),
                category: StatusCategory::ToDo,
            },
            issue_type: IssueType {
                id: "1".into(),
                name: "Task".into(),
                subtask: false,
                hierarchy_level: None,
            },
            priority: None,
            assignee: None,
            reporter: None,
            labels: Vec::new(),
            fix_versions: Vec::new(),
            parent_key: None,
            due_date: None,
            created_at: now,
            updated_at: now,
            fetched_at: now,
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
            capabilities: IssueCapabilities::default(),
        };

        storage
            .upsert_issues(
                &tenant,
                CachePolicy::FullSelectedProjects,
                &[
                    make("1", "ARCH-124", "Primary ticket", "Event integration"),
                    make(
                        "2",
                        "ARCH-200",
                        "Follow up",
                        "Depends on ARCH-124 for rollout",
                    ),
                ],
            )
            .expect("upsert");

        let svc = SearchService::new(storage);
        let resp = svc
            .local_content_search(
                &tenant,
                "ARCH-124",
                &SearchFilter::default(),
                &CacheConfig {
                    policy: CachePolicy::FullSelectedProjects,
                    ..CacheConfig::default()
                },
            )
            .expect("search");
        assert_eq!(resp.hits.len(), 2);
        assert_eq!(resp.hits[0].issue_key.as_str(), "ARCH-124");
    }

    proptest! {
        #[test]
        fn arbitrary_input_never_breaks_fts_query(raw in ".*") {
            let storage = SqliteStorage::open_in_memory().expect("mem");
            let svc = SearchService::new(storage);
            let tenant = TenantKey::new("a", "s");
            let _ = svc.local_content_search(&tenant, &raw, &SearchFilter::default(), &CacheConfig::default());
        }
    }
}
