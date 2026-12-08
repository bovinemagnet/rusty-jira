//! Saved views and typed JQL queries sorted by the issue list's headings (#4). The query's
//! `ORDER BY` is replaced only when it can be found safely, and Jira checks the result before
//! the first page is read; otherwise the query is read as written and the reason is given.
//! The saved view itself is never changed.

use super::WorkspaceService;
use rusty_jira_domain::{IssuePage, JiraError, SortDirection, SortField};
use rusty_jira_search::replace_order_by;

/// How a query list was ordered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryOrder {
    /// By the query's own `ORDER BY`, as no other sort was asked for.
    Own,
    /// In the sort asked for, in place of the query's own `ORDER BY`.
    Sorted,
    /// By the query's own `ORDER BY`, as the sort asked for could not be applied; why, in words.
    KeptOwn(String),
}

/// A page of a query list, and how it was ordered.
#[derive(Debug, Clone)]
pub struct QueryListPage {
    pub page: IssuePage,
    pub order: QueryOrder,
}

impl WorkspaceService {
    /// Reads a page of `jql`, sorted by `sort` in place of its own `ORDER BY` when one is given.
    /// Before the first page, Jira checks the re-sorted query; a later page trusts that check,
    /// so the caller asks for it with the same sort only when the first page was
    /// [`QueryOrder::Sorted`].
    pub async fn load_query_list(
        &self,
        jql: &str,
        sort: Option<(SortField, SortDirection)>,
        next_page_token: Option<String>,
    ) -> Result<QueryListPage, JiraError> {
        let Some((field, direction)) = sort else {
            return self
                .query_as_written(jql, QueryOrder::Own, next_page_token)
                .await;
        };
        let Some(sorted) = replace_order_by(jql, field, direction) else {
            let why = "Its ORDER BY could not be found safely, as a quote or bracket is left \
                       open, so it keeps its own order.";
            return self
                .query_as_written(jql, QueryOrder::KeptOwn(why.into()), next_page_token)
                .await;
        };
        if next_page_token.is_none() {
            // Offline, or when the check itself fails, the search says what is wrong.
            if let Ok(parsed) = self.parse_jql(&sorted).await
                && !parsed.valid
            {
                let why = format!(
                    "Jira did not accept it in that order ({}), so it keeps its own order.",
                    parsed.errors.join(" ")
                );
                return self
                    .query_as_written(jql, QueryOrder::KeptOwn(why), next_page_token)
                    .await;
            }
        }
        let page = self.load_issues_by_jql(&sorted, next_page_token).await?;
        Ok(QueryListPage {
            page,
            order: QueryOrder::Sorted,
        })
    }

    async fn query_as_written(
        &self,
        jql: &str,
        order: QueryOrder,
        next_page_token: Option<String>,
    ) -> Result<QueryListPage, JiraError> {
        let page = self.load_issues_by_jql(jql, next_page_token).await?;
        Ok(QueryListPage { page, order })
    }
}
