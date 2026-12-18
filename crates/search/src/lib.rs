//! Unified Search Service: Quick Lookup, SQLite FTS5 Content Search, and Live JQL
//! (PRD Section 8).
//!
//! Never silently merges local cache results with live Jira results — each response
//! carries an explicit `DataSource` and `IndexCoverage`.

use chrono::{DateTime, Duration, Utc};
use rusty_jira_domain::*;
use rusty_jira_storage::{RawSearchMatch, SqliteStorage, TextMatch};
#[cfg(test)]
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

/// `keys` as a comma-separated list of quoted JQL values.
fn quoted_keys(keys: &[IssueKey]) -> String {
    keys.iter()
        .map(|k| format!("\"{}\"", escape_jql_string(k.as_str())))
        .collect::<Vec<_>>()
        .join(", ")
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

    /// Issues in any project but `key`.
    pub fn not_project(mut self, key: &ProjectKey) -> Self {
        self.clauses.push(format!(
            "project != \"{}\"",
            escape_jql_string(key.as_str())
        ));
        self
    }

    /// The issues with one of `keys`. The keys come from Jira's answers, so each is quoted.
    pub fn keys_in(mut self, keys: &[IssueKey]) -> Self {
        self.clauses.push(format!("key in ({})", quoted_keys(keys)));
        self
    }

    /// The issues whose parent is one of `keys`, each quoted.
    pub fn parents_in(mut self, keys: &[IssueKey]) -> Self {
        self.clauses
            .push(format!("parent in ({})", quoted_keys(keys)));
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

    /// Issues assigned to the signed-in user, or to nobody, as `filter` says; resolved issues
    /// are not left out, unlike [`Self::assigned_to_current_user`].
    pub fn assignee_filter(mut self, filter: AssigneeFilter) -> Self {
        match filter {
            AssigneeFilter::Anyone => {}
            AssigneeFilter::Me => self.clauses.push("assignee = currentUser()".to_owned()),
            AssigneeFilter::Unassigned => self.clauses.push("assignee IS EMPTY".to_owned()),
        }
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
        self.order_by = Some(order_by_clause(field, dir));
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

/// `ORDER BY` for `field` in `dir`, with the key as the stable tiebreak; repeating the key
/// when it is already the sort field would be redundant.
pub fn order_by_clause(field: SortField, dir: SortDirection) -> String {
    let f = match field {
        SortField::Updated => "updated",
        SortField::Created => "created",
        SortField::Priority => "priority",
        SortField::Key => "key",
        SortField::Status => "status",
        SortField::IssueType => "issuetype",
        SortField::Summary => "summary",
        SortField::Assignee => "assignee",
    };
    let d = match dir {
        SortDirection::Asc => "ASC",
        SortDirection::Desc => "DESC",
    };
    match field {
        SortField::Key => format!("ORDER BY key {d}"),
        _ => format!("ORDER BY {f} {d}, key ASC"),
    }
}

/// `jql` sorted by `field` in `dir` instead (#4): its trailing `ORDER BY` clause, if it has
/// one, is replaced, and otherwise one is added. `ORDER BY` inside quoted text or brackets is
/// left alone. `None` when the query cannot be read safely, with a quote left open or
/// unbalanced brackets, so it is not rewritten by guesswork.
pub fn replace_order_by(jql: &str, field: SortField, dir: SortDirection) -> Option<String> {
    let clause = order_by_clause(field, dir);
    let filter = match trailing_order_by(jql)? {
        Some(start) => &jql[..start],
        None => jql,
    }
    .trim();
    Some(if filter.is_empty() {
        clause
    } else {
        format!("{filter} {clause}")
    })
}

/// `jql` without its trailing `ORDER BY` clause, trimmed (#149). `ORDER BY` inside quoted text
/// or brackets is left alone. `None` when the query cannot be read safely, as for
/// [`replace_order_by`].
pub fn without_order_by(jql: &str) -> Option<&str> {
    Some(
        match trailing_order_by(jql)? {
            Some(start) => &jql[..start],
            None => jql,
        }
        .trim(),
    )
}

/// Where `jql`'s last `ORDER BY` outside quotes and brackets starts, if it has one; `None`
/// when a quote is left open or the brackets do not balance. Offsets are found in `jql`
/// itself, as lower-casing a copy can change its length.
fn trailing_order_by(jql: &str) -> Option<Option<usize>> {
    let mut found = None;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut previous: Option<char> = None;
    for (at, ch) in jql.char_indices() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == open {
                quote = None;
            }
        } else {
            match ch {
                '"' | '\'' => quote = Some(ch),
                '(' => depth += 1,
                ')' => depth = depth.checked_sub(1)?,
                _ => {
                    let starts_word = previous.is_none_or(|p| p.is_whitespace() || p == ')');
                    if depth == 0 && starts_word && order_by_at(&jql[at..]) {
                        found = Some(at);
                    }
                }
            }
        }
        previous = Some(ch);
    }
    (quote.is_none() && depth == 0).then_some(found)
}

/// Whether `rest` starts with the words `ORDER BY`, in any case and with any whitespace
/// between them, followed by whitespace or the end.
fn order_by_at(rest: &str) -> bool {
    let Some(after_order) = rest
        .get(..5)
        .filter(|word| word.eq_ignore_ascii_case("order"))
        .map(|_| &rest[5..])
    else {
        return false;
    };
    let after_space = after_order.trim_start();
    if after_space.len() == after_order.len() {
        return false;
    }
    after_space
        .get(..2)
        .filter(|word| word.eq_ignore_ascii_case("by"))
        .is_some_and(|_| {
            after_space[2..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
        })
}

/// Longest local search query, in characters; the rest is ignored. Jira caps summaries at
/// 255 characters, so a longer query is pasted text rather than something typed to find
/// an issue, and searching all of it holds the shared database connection for longer.
pub const MAX_QUERY_CHARS: usize = 256;

/// Most terms one FTS query combines; later terms are ignored. Every term must match, so
/// a few already narrow the results, while each extra term (a prefix query) adds index
/// work under the database lock: 1,000 terms held it for seconds.
pub const MAX_FTS_TERMS: usize = 16;

/// Cuts `query` to [`MAX_QUERY_CHARS`] characters, reporting whether anything was cut.
pub fn bound_query(query: &str) -> (&str, bool) {
    match query.char_indices().nth(MAX_QUERY_CHARS) {
        Some((end, _)) => (&query[..end], true),
        None => (query, false),
    }
}

/// Whether the search index's tokenizer keeps `c` inside a token. The migration uses
/// `unicode61 tokenchars '._-'`: letters, numbers (Unicode categories `L*` and `N*`),
/// private-use characters (`Co`) and `.`, `_` and `-` are token characters, and
/// everything else separates tokens. Rust's `is_alphanumeric` also accepts some
/// characters unicode61 treats as separators (combining marks, circled letters such as
/// `ⓐ`). FTS5 re-tokenises each quoted term, so a term mixing them with letters still
/// matches, as a phrase, but a term made only of them is empty and matches nothing.
fn is_token_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '.' | '_' | '-')
        || matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

/// A sanitised FTS5 `MATCH` expression, and whether the query was shortened to build it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtsQuery {
    pub expr: String,
    pub shortened: bool,
}

/// Builds a valid SQLite FTS5 `MATCH` expression from arbitrary user input.
///
/// The input is cut to [`MAX_QUERY_CHARS`], then split into terms wherever the index's
/// tokenizer would split it (see `is_token_char`), so `user@company` searches for
/// `user` and `company`. Every term must match, and only the first [`MAX_FTS_TERMS`] are
/// kept. Technical identifiers (`ARCH-124`, `com.example.Service`, `snake_case`) stay
/// whole, and quoting each term stops FTS5 reading operators or unbalanced syntax.
pub fn build_fts_query(raw: &str) -> Option<FtsQuery> {
    let (bounded, mut shortened) = bound_query(raw.trim());
    let mut terms = Vec::new();
    for term in bounded
        .split(|c| !is_token_char(c))
        .filter(|t| !t.is_empty())
    {
        if terms.len() == MAX_FTS_TERMS {
            shortened = true;
            break;
        }
        // Quote each term so hyphens (ARCH-124) aren't parsed as the FTS5 NOT operator,
        // and add a prefix wildcard `*` for incremental typing when it has 2+ characters.
        if term.len() >= 2 && !term.contains('.') {
            terms.push(format!("\"{term}\"*"));
        } else {
            terms.push(format!("\"{term}\""));
        }
    }

    if terms.is_empty() {
        None
    } else {
        Some(FtsQuery {
            expr: terms.join(" AND "),
            shortened,
        })
    }
}

/// The FTS5 `MATCH` expression [`build_fts_query`] builds, without the shortened flag.
pub fn sanitize_fts_query(raw: &str) -> Option<String> {
    build_fts_query(raw).map(|q| q.expr)
}

#[derive(Clone)]
pub struct SearchService {
    storage: SqliteStorage,
}

impl SearchService {
    pub fn new(storage: SqliteStorage) -> Self {
        Self { storage }
    }

    /// Quick lookup (Ctrl/Cmd+K), returning at most `limit` hits, each labelled with its
    /// source:
    /// 1. Searches local cached keys & titles (exact key first, prefix next).
    /// 2. If `query` looks like an exact Jira key (e.g. `ARCH-124`) and isn't found
    ///    locally, falls back to an authoritative server lookup via `JiraGateway`. The
    ///    live issue comes first, and the cached matches after it stay labelled as cached.
    pub async fn quick_lookup(
        &self,
        tenant: &TenantKey,
        query: &str,
        gateway: Option<&Arc<dyn JiraGateway>>,
        limit: usize,
    ) -> Result<Vec<QuickLookupHit>, JiraError> {
        let cached = |issues: Vec<Issue>| {
            issues
                .into_iter()
                .map(|issue| QuickLookupHit {
                    issue,
                    source: DataSource::LocalCache,
                })
                .collect::<Vec<_>>()
        };
        let q = query.trim();
        if limit == 0 {
            return Ok(Vec::new());
        }
        if q.is_empty() {
            let recent = self
                .storage
                .list_issues(tenant.clone(), None, None, limit, 0)
                .await?;
            return Ok(cached(recent));
        }

        let local = self
            .storage
            .quick_lookup_issues(tenant.clone(), q.to_owned(), limit)
            .await?;
        let exact_local = local.iter().any(|i| i.key.as_str().eq_ignore_ascii_case(q));
        let mut hits = cached(local);

        if !exact_local
            && is_valid_issue_key(q)
            && let Some(gw) = gateway
        {
            match gw.issue(q).await {
                Ok(remote_issue) => {
                    hits.insert(
                        0,
                        QuickLookupHit {
                            issue: remote_issue,
                            source: DataSource::LiveServer,
                        },
                    );
                    hits.truncate(limit);
                }
                // Rejected credentials must be shown, not hidden behind cached matches.
                Err(e @ (JiraError::Unauthorized(_) | JiraError::Forbidden(_))) => return Err(e),
                Err(_) => {}
            }
        }

        Ok(hits)
    }

    /// Local SQLite FTS5 content search (Ctrl/Cmd+Shift+F) with BM25 ranking,
    /// exact-key & summary boosts, grouped excerpts with comment provenance,
    /// and explicit index coverage + staleness metadata.
    ///
    /// Each storage read is awaited in turn, so dropping the search, as a newer one does,
    /// stops it at the read it is waiting for (ADR-011).
    pub async fn local_content_search(
        &self,
        tenant: &TenantKey,
        query: &str,
        filter: &SearchFilter,
        cache_config: &CacheConfig,
    ) -> Result<SearchResponse, JiraError> {
        let coverage = self
            .storage
            .index_coverage(tenant.clone(), cache_config.policy)
            .await?;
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

        let (trimmed, mut shortened) = bound_query(query.trim());
        if trimmed.is_empty() || cache_config.policy == CachePolicy::Disabled {
            return Ok(SearchResponse {
                query: trimmed.to_owned(),
                hits: Vec::new(),
                total_matched: 0,
                source: DataSource::LocalCache,
                coverage,
                stale,
                shortened,
            });
        }

        let limit = if filter.limit == 0 { 50 } else { filter.limit };
        // ADR-004: MetadataOnly keeps no descriptions or comments, so never serve them,
        // even if an index entry from a fuller policy has not been purged yet.
        let include_content = cache_config.policy != CachePolicy::MetadataOnly;
        let page = |text: TextMatch| {
            self.storage.search_page(
                tenant.clone(),
                text,
                trimmed.to_owned(),
                filter.clone(),
                include_content,
                limit,
            )
        };
        let literal = || TextMatch::Literal(trimmed.to_owned());

        let page = if filter.literal_substring {
            page(literal()).await?
        } else if let Some(fts) = build_fts_query(trimmed) {
            shortened |= fts.shortened;
            let fts_page = page(TextMatch::Fts(fts.expr)).await?;
            // Fall back to a literal identifier match if FTS finds nothing for punctuated symbols.
            if fts_page.total_issues == 0 && trimmed.chars().any(|c| matches!(c, '.' | ':' | '/')) {
                page(literal()).await?
            } else {
                fts_page
            }
        } else {
            page(literal()).await?
        };

        Ok(SearchResponse {
            query: trimmed.to_owned(),
            hits: group_ranked(page.matches),
            total_matched: page.total_issues,
            source: DataSource::LocalCache,
            coverage,
            stale,
            shortened,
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

/// Groups ranked documents into one hit per issue, keeping storage's order: issues in rank
/// order, and each issue's excerpts best first, so its best score is its first excerpt's.
fn group_ranked(ranked: Vec<RawSearchMatch>) -> Vec<SearchHit> {
    let mut hits: Vec<SearchHit> = Vec::new();
    for m in ranked {
        let excerpt = SearchExcerpt {
            field: m.source_type,
            source_id: m.source_id,
            snippet: m.snippet,
            author: m.author,
            updated_at: Some(m.doc_updated_at),
            score: m.score,
        };
        match hits.last_mut() {
            Some(hit) if hit.issue_id == m.issue_id => hit.excerpts.push(excerpt),
            _ => hits.push(SearchHit {
                issue_id: m.issue_id,
                issue_key: m.issue_key,
                project_key: m.project_key,
                summary: m.summary,
                status_name: m.status_name,
                status_category: m.status_category,
                updated_at: m.issue_updated_at,
                best_score: m.score,
                excerpts: vec![excerpt],
                source: DataSource::LocalCache,
            }),
        }
    }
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
    fn without_order_by_drops_only_the_trailing_clause() {
        assert_eq!(
            without_order_by("project = ARCH ORDER BY rank"),
            Some("project = ARCH")
        );
        assert_eq!(
            without_order_by("summary ~ \"order by\""),
            Some("summary ~ \"order by\"")
        );
        assert_eq!(without_order_by("summary ~ \"open"), None);
        assert_eq!(without_order_by("ORDER BY created"), Some(""));
    }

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

    /// Each column the issue list sorts by is named as JQL knows it, with the key as the
    /// tiebreak (#4).
    #[test]
    fn list_columns_sort_by_their_jql_field_with_the_key_as_tiebreak() {
        let order = |field, dir| JqlBuilder::new().order_by(field, dir).build();
        assert_eq!(
            order(SortField::IssueType, SortDirection::Asc),
            "ORDER BY issuetype ASC, key ASC"
        );
        assert_eq!(
            order(SortField::Summary, SortDirection::Desc),
            "ORDER BY summary DESC, key ASC"
        );
        assert_eq!(
            order(SortField::Assignee, SortDirection::Asc),
            "ORDER BY assignee ASC, key ASC"
        );
        assert_eq!(
            order(SortField::Status, SortDirection::Desc),
            "ORDER BY status DESC, key ASC"
        );
        assert_eq!(
            order(SortField::Key, SortDirection::Desc),
            "ORDER BY key DESC"
        );
    }

    fn by_summary(jql: &str) -> Option<String> {
        replace_order_by(jql, SortField::Summary, SortDirection::Asc)
    }

    #[test]
    fn a_query_without_an_order_gets_one() {
        assert_eq!(
            by_summary("project = ARCH").as_deref(),
            Some("project = ARCH ORDER BY summary ASC, key ASC")
        );
        assert_eq!(
            by_summary("  ").as_deref(),
            Some("ORDER BY summary ASC, key ASC")
        );
        assert_eq!(
            replace_order_by("project = ARCH", SortField::Key, SortDirection::Desc).as_deref(),
            Some("project = ARCH ORDER BY key DESC")
        );
    }

    #[test]
    fn a_trailing_order_is_replaced_whatever_its_case_and_fields() {
        for jql in [
            "project = ARCH ORDER BY created DESC",
            "project = ARCH order by created",
            "project = ARCH Order   By priority DESC, created ASC",
            "project = ARCH\nORDER\n  BY rank",
        ] {
            assert_eq!(
                by_summary(jql).as_deref(),
                Some("project = ARCH ORDER BY summary ASC, key ASC"),
                "{jql:?}"
            );
        }
        assert_eq!(
            by_summary("ORDER BY created DESC").as_deref(),
            Some("ORDER BY summary ASC, key ASC")
        );
        assert_eq!(
            by_summary("issue in linkedIssues(\"ARCH-1\") ORDER BY key").as_deref(),
            Some("issue in linkedIssues(\"ARCH-1\") ORDER BY summary ASC, key ASC")
        );
    }

    #[test]
    fn order_by_inside_quotes_brackets_or_words_is_left_alone() {
        for jql in [
            "summary ~ \"order by me\"",
            "summary ~ 'order by me'",
            "summary ~ \"say \\\"order by\\\" now\"",
            "labels = border",
            "labels in (\"order\", by)",
            "\"order by\" = x",
        ] {
            assert_eq!(
                by_summary(jql),
                Some(format!("{jql} ORDER BY summary ASC, key ASC")),
                "{jql:?}"
            );
        }
        // The quoted text stays as it was, and only the real clause goes.
        assert_eq!(
            by_summary("summary ~ \"order by me\" ORDER BY created").as_deref(),
            Some("summary ~ \"order by me\" ORDER BY summary ASC, key ASC")
        );
        // Text that lower-casing would lengthen does not shift where the clause is found.
        assert_eq!(
            by_summary("summary ~ \"İİİ\" ORDER BY created").as_deref(),
            Some("summary ~ \"İİİ\" ORDER BY summary ASC, key ASC")
        );
    }

    #[test]
    fn a_query_that_cannot_be_read_safely_is_not_rewritten() {
        for jql in [
            "summary ~ \"open",
            "summary ~ 'open",
            "project = ARCH AND (status = Done",
            "project = ARCH) ORDER BY created",
        ] {
            assert_eq!(by_summary(jql), None, "{jql:?}");
        }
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

    #[tokio::test]
    async fn exact_key_ranks_above_description_mention() {
        let storage = SqliteStorage::open_in_memory().expect("mem");
        let site = AccountSite {
            account_id: AccountId::new("a1"),
            site_id: SiteId::new("s1"),
            display_name: "Demo".into(),
            base_url: "https://example.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::Demo,
            cache_config: CacheConfig {
                policy: CachePolicy::FullSelectedProjects,
                ..CacheConfig::default()
            },
            created_at: Utc::now(),
        };
        let tenant = site.tenant_key();
        storage.upsert_account_site(site).await.expect("site");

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
        };

        storage
            .upsert_issues(
                tenant.clone(),
                CachePolicy::FullSelectedProjects,
                vec![
                    make("1", "ARCH-124", "Primary ticket", "Event integration"),
                    make(
                        "2",
                        "ARCH-200",
                        "Follow up",
                        "Depends on ARCH-124 for rollout",
                    ),
                ],
            )
            .await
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
            .await
            .expect("search");
        assert_eq!(resp.hits.len(), 2);
        assert_eq!(resp.hits[0].issue_key.as_str(), "ARCH-124");
    }

    proptest! {
        /// Replacing the order of a built query gives what building it with that order would,
        /// whatever text it searches for.
        #[test]
        fn replacing_a_built_querys_order_matches_building_it(text in ".*", status in ".*") {
            let base = || JqlBuilder::new()
                .project(&ProjectKey::new("ARCH"))
                .status(&status)
                .text_contains(&text);
            let built = base().order_by(SortField::Updated, SortDirection::Desc).build();
            let expected = base().order_by(SortField::Assignee, SortDirection::Desc).build();
            prop_assert_eq!(
                replace_order_by(&built, SortField::Assignee, SortDirection::Desc),
                Some(expected)
            );
        }
    }

    proptest! {
        #[test]
        fn arbitrary_input_never_breaks_fts_query(raw in ".*") {
            let storage = SqliteStorage::open_in_memory().expect("mem");
            let svc = SearchService::new(storage);
            let tenant = TenantKey::new("a", "s");
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let _ = runtime.block_on(svc.local_content_search(&tenant, &raw, &SearchFilter::default(), &CacheConfig::default()));
        }
    }
}
