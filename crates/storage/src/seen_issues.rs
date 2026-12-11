//! What the user has seen of each issue list (#33): when a list was first viewed or last
//! marked as seen, which cached issues they have opened, and which of those others have
//! changed since.

use super::*;

impl SqliteStorage {
    /// What the tenant has seen of `list`, and which of `issues` they have opened.
    pub async fn list_seen(
        &self,
        tenant: TenantKey,
        list: String,
        issues: Vec<IssueId>,
    ) -> Result<ListSeen, JiraError> {
        self.read(move |conn| {
            Ok(ListSeen {
                since: read_list_view(conn, &tenant, &list)?,
                opened: read_opened_issues(conn, &tenant, &issues)?,
            })
        })
        .await
    }

    /// Records that the tenant first viewed `list` at `at`, unless it was viewed before. Under
    /// `Disabled` nothing is recorded.
    pub async fn start_list(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        list: String,
        at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_list_view(tx, &tenant, policy, &list, at, "NOTHING"))
            .await
    }

    /// Records that the tenant has seen everything in `list` as of `at`. Under `Disabled`
    /// nothing is recorded.
    pub async fn mark_list_seen(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        list: String,
        at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| {
            let replace = "UPDATE SET seen_at = excluded.seen_at";
            write_list_view(tx, &tenant, policy, &list, at, replace)
        })
        .await
    }

    /// What is known of those of `issues` the tenant has opened.
    pub async fn opened_issues(
        &self,
        tenant: TenantKey,
        issues: Vec<IssueId>,
    ) -> Result<HashMap<IssueId, OpenedIssue>, JiraError> {
        self.read(move |conn| read_opened_issues(conn, &tenant, &issues))
            .await
    }

    /// Records that the tenant opened `issue` when its last change was at `seen_through`.
    /// Under `Disabled`, or if the issue is not cached, nothing is recorded.
    pub async fn mark_issue_seen(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        issue: IssueId,
        seen_through: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| {
            if policy_in_force(tx, &tenant, policy)? == CachePolicy::Disabled {
                return Ok(());
            }
            let held = read_opened_issue(tx, &tenant, &issue)?;
            let seen = OpenedIssue::new(seen_through);
            let known = held.map_or(seen, |held| held.merged(seen));
            write_opened_issue(tx, &tenant, &issue, known)
        })
        .await
    }

    /// Adds what looking at the changes to issues the tenant has opened `found`. Under
    /// `Disabled`, and for an issue no longer recorded as opened, nothing is recorded.
    pub async fn record_issue_checks(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        found: HashMap<IssueId, OpenedIssue>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| {
            if policy_in_force(tx, &tenant, policy)? == CachePolicy::Disabled {
                return Ok(());
            }
            for (issue, found) in &found {
                if let Some(held) = read_opened_issue(tx, &tenant, issue)? {
                    write_opened_issue(tx, &tenant, issue, held.merged(*found))?;
                }
            }
            Ok(())
        })
        .await
    }
}

fn read_list_view(
    conn: &Connection,
    tenant: &TenantKey,
    list: &str,
) -> Result<Option<DateTime<Utc>>, JiraError> {
    conn.query_row(
        "SELECT seen_at FROM list_views WHERE account_id = ?1 AND site_id = ?2 AND list = ?3",
        params![tenant.account_id.as_str(), tenant.site_id.as_str(), list],
        |row| time_at(row, 0),
    )
    .optional()
    .map_err(read_err)
}

fn read_opened_issues(
    conn: &Connection,
    tenant: &TenantKey,
    issues: &[IssueId],
) -> Result<HashMap<IssueId, OpenedIssue>, JiraError> {
    let mut opened = HashMap::new();
    for issue in issues {
        if let Some(known) = read_opened_issue(conn, tenant, issue)? {
            opened.insert(issue.clone(), known);
        }
    }
    Ok(opened)
}

fn read_opened_issue(
    conn: &Connection,
    tenant: &TenantKey,
    issue: &IssueId,
) -> Result<Option<OpenedIssue>, JiraError> {
    conn.prepare_cached(
        "SELECT seen_at, checked_through, changed_at FROM seen_issues
         WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
    )
    .map_err(read_err)?
    .query_row(
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue.as_str()
        ],
        |row| {
            Ok(OpenedIssue {
                seen_through: time_at(row, 0)?,
                checked_through: opt_time_at(row, 1)?,
                changed_at: opt_time_at(row, 2)?,
            })
        },
    )
    .optional()
    .map_err(read_err)
}

/// Stores when `list` was seen; `on_conflict` says what to do if it has a time already.
fn write_list_view(
    conn: &Connection,
    tenant: &TenantKey,
    policy: CachePolicy,
    list: &str,
    at: DateTime<Utc>,
    on_conflict: &'static str,
) -> Result<(), JiraError> {
    if policy_in_force(conn, tenant, policy)? == CachePolicy::Disabled {
        return Ok(());
    }
    conn.execute(
        &format!(
            "INSERT INTO list_views (account_id, site_id, list, seen_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_id, site_id, list) DO {on_conflict}"
        ),
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            list,
            at.to_rfc3339()
        ],
    )
    .map(|_| ())
    .map_err(|e| JiraError::Storage(format!("record a list as seen: {e}")))
}

fn write_opened_issue(
    conn: &Connection,
    tenant: &TenantKey,
    issue: &IssueId,
    known: OpenedIssue,
) -> Result<(), JiraError> {
    // Selected from the cached issues, so one evicted meanwhile is left out, not an error.
    conn.execute(
        "INSERT INTO seen_issues
             (account_id, site_id, issue_id, seen_at, checked_through, changed_at)
         SELECT account_id, site_id, issue_id, ?4, ?5, ?6 FROM issues
         WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3
         ON CONFLICT(account_id, site_id, issue_id) DO UPDATE SET
             seen_at = excluded.seen_at,
             checked_through = excluded.checked_through,
             changed_at = excluded.changed_at",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue.as_str(),
            known.seen_through.to_rfc3339(),
            known.checked_through.map(|at| at.to_rfc3339()),
            known.changed_at.map(|at| at.to_rfc3339())
        ],
    )
    .map(|_| ())
    .map_err(|e| JiraError::Storage(format!("record an issue as seen: {e}")))
}
