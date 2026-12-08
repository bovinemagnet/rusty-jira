//! The issues in other projects that a project's hierarchy refers to (#124): the parents its
//! issues name that it did not load, the epics above those parents that are not epics, and the
//! children of its epics that live elsewhere.
//!
//! They are read after the project's own issues, in the same request, with at most two
//! bounded searches (more only for long lists), asking only for the fields the hierarchy
//! shows. A failure of either is reported with the result and never fails the hierarchy.
//! They are not cached: they belong to other projects, the cache replaces every column of an
//! issue it stores, and these reads leave out the description and comments a full read of
//! that project may have cached. Offline, only what other reads have cached is used.

use super::*;
use std::collections::{BTreeMap, VecDeque};

/// The fields a hierarchy row, graph card and dependency panel show for an issue from another
/// project. The description, comments and other content are not read.
pub const RELATIVE_FIELDS: [&str; 7] = [
    "summary",
    "status",
    "issuetype",
    "parent",
    "project",
    "assignee",
    "issuelinks",
];

/// Most keys one `key in` or `parent in` search names.
pub const KEYS_PER_SEARCH: usize = 50;

/// Most parents in other projects, and epics above them, looked up for one hierarchy; the
/// rest are named only.
pub const MAX_OTHER_PROJECT_PARENTS: usize = 100;

/// Most children in other projects shown for one hierarchy.
pub const MAX_OTHER_PROJECT_CHILDREN: usize = 200;

/// Most requests each of the two lookups makes, pages and retries of smaller lists included.
pub const MAX_RELATIVE_SEARCHES: usize = 8;

/// Most issues asked for in one page of a lookup.
const RELATIVES_PAGE_SIZE: u32 = 100;

/// How long the hierarchy waits for both lookups, retries included, before showing the
/// project's own issues without them.
pub const RELATIVES_TIME_LIMIT: Duration = Duration::from_secs(20);

/// A project's issues for the Epic Hierarchy (§2.5), with the issues in other projects they
/// refer to.
#[derive(Debug, Clone)]
pub struct ProjectHierarchy {
    pub project: ProjectIssueSnapshot,
    pub relatives: CrossProjectRelatives,
}

/// The issues in other projects a hierarchy refers to, and what could not be found.
#[derive(Debug, Clone, Default)]
pub struct CrossProjectRelatives {
    /// Parents of the project's issues, and children of its epics, from other projects, each
    /// once.
    pub issues: Vec<Issue>,
    /// The parents in other projects that the project's issues name and that are not in
    /// `issues`, with why.
    pub missing_parents: BTreeMap<IssueKey, MissingParent>,
    /// How the parents' lookup went.
    pub parents: RelativesLookup,
    /// How the children's lookup went.
    pub children: RelativesLookup,
    /// Offline, when the relatives were read from the cache: the oldest time any of them was
    /// fetched, or `None` when none was cached. `None` online.
    pub cached_as_of: Option<chrono::DateTime<Utc>>,
    /// Whether the relatives were read from the cache, offline.
    pub from_cache: bool,
}

/// Why a parent in another project is not among the relatives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingParent {
    /// Jira's answer to a search for it did not include it: it may have been deleted or moved,
    /// or the user may not be allowed to see it.
    NotFound,
    /// Jira refused a search naming only this key, as it may for a key it does not have or the
    /// user cannot see. Not taken as proof either way.
    Refused,
    /// Not looked up: there were more parents than the hierarchy looks up.
    OverLimit,
    /// The lookup failed before it was found.
    LookupFailed,
    /// Offline, and not in the cache.
    NotCached,
}

/// How one of the two lookups went.
#[derive(Debug, Clone, Default)]
pub enum RelativesLookup {
    /// There was nothing to look up.
    #[default]
    NotNeeded,
    /// Everything asked for was looked up.
    Complete,
    /// The lookup stopped at its bound, so more may exist.
    Capped,
    /// The lookup failed; what was found before is kept.
    Failed(JiraError),
}

impl WorkspaceService {
    /// Loads a project's issues for the Epic Hierarchy (§2.5), then the issues in other
    /// projects they refer to, waiting at most [`RELATIVES_TIME_LIMIT`] for those.
    pub async fn load_project_hierarchy_with_relatives(
        &self,
        project_key: &ProjectKey,
    ) -> Result<ProjectHierarchy, JiraError> {
        self.load_project_hierarchy_with_relatives_within(project_key, RELATIVES_TIME_LIMIT)
            .await
    }

    /// [`Self::load_project_hierarchy_with_relatives`], waiting at most `limit` for the
    /// relatives. Only a failure to load the project's own issues is an error.
    pub async fn load_project_hierarchy_with_relatives_within(
        &self,
        project_key: &ProjectKey,
        limit: Duration,
    ) -> Result<ProjectHierarchy, JiraError> {
        // One session for both reads, so the relatives are never asked of another site.
        let (tenant, policy, offline, allow_offline, gateway) = self.session_parts().await;
        let project = self
            .hierarchy_snapshot(
                &tenant,
                policy,
                offline,
                allow_offline,
                gateway.as_ref(),
                project_key,
            )
            .await?;
        let relatives = if offline {
            self.cached_relatives(&tenant, project_key, &project.issues)
                .await
        } else {
            fetch_relatives(gateway.as_ref(), project_key, &project.issues, limit).await
        };
        Ok(ProjectHierarchy { project, relatives })
    }

    /// Offline, the relatives of `issues` that other reads have cached.
    async fn cached_relatives(
        &self,
        tenant: &TenantKey,
        project_key: &ProjectKey,
        issues: &[Issue],
    ) -> CrossProjectRelatives {
        let wanted = wanted_parents(issues);
        let epics = epic_keys(issues);
        let mut relatives = CrossProjectRelatives {
            from_cache: true,
            ..CrossProjectRelatives::default()
        };
        if !wanted.is_empty() {
            let (asked, over) = wanted.split_at(wanted.len().min(MAX_OTHER_PROJECT_PARENTS));
            relatives.parents = if over.is_empty() {
                RelativesLookup::Complete
            } else {
                RelativesLookup::Capped
            };
            relatives
                .missing_parents
                .extend(over.iter().map(|k| (k.clone(), MissingParent::OverLimit)));
            match self.cached_parents(tenant, project_key, asked).await {
                Ok((found, not_cached)) => {
                    relatives.missing_parents.extend(
                        not_cached
                            .into_iter()
                            .map(|k| (k, MissingParent::NotCached)),
                    );
                    relatives.issues.extend(found);
                }
                Err(e) => {
                    relatives.missing_parents.extend(
                        asked
                            .iter()
                            .map(|k| (k.clone(), MissingParent::LookupFailed)),
                    );
                    relatives.parents = RelativesLookup::Failed(e);
                }
            }
        }
        if !epics.is_empty() {
            match self
                .storage
                .cached_children(
                    tenant.clone(),
                    epics,
                    project_key.clone(),
                    MAX_OTHER_PROJECT_CHILDREN + 1,
                )
                .await
            {
                Ok(mut children) => {
                    relatives.children = if children.len() > MAX_OTHER_PROJECT_CHILDREN {
                        RelativesLookup::Capped
                    } else {
                        RelativesLookup::Complete
                    };
                    children.truncate(MAX_OTHER_PROJECT_CHILDREN);
                    add_unseen(&mut relatives.issues, children);
                }
                Err(e) => relatives.children = RelativesLookup::Failed(e),
            }
        }
        relatives.cached_as_of = cached_as_of(&relatives.issues);
        relatives
    }
}

/// Offline, the cached issues among `asked`, and the cached epics above those that are not
/// epics, as [`lookup_parents`] finds them online, with the keys not cached.
impl WorkspaceService {
    async fn cached_parents(
        &self,
        tenant: &TenantKey,
        project_key: &ProjectKey,
        asked: &[IssueKey],
    ) -> Result<(Vec<Issue>, Vec<IssueKey>), JiraError> {
        let mut found = only_asked(
            self.storage
                .get_issues_by_keys(tenant.clone(), asked.to_vec())
                .await?,
            asked,
        );
        let above = epics_above(&found, project_key);
        let room = MAX_OTHER_PROJECT_PARENTS.saturating_sub(asked.len());
        let above = &above[..above.len().min(room)];
        if !above.is_empty() {
            let more = self
                .storage
                .get_issues_by_keys(tenant.clone(), above.to_vec())
                .await?;
            add_unseen(&mut found, only_asked(more, above));
        }
        let not_cached = asked
            .iter()
            .chain(above)
            .filter(|key| !found.iter().any(|i| same_key(&i.key, key)))
            .cloned()
            .collect();
        Ok((found, not_cached))
    }
}

/// Looks up the relatives of `project_key`'s `issues` in Jira, both lookups at once, for at
/// most `limit`.
async fn fetch_relatives(
    gateway: &dyn JiraGateway,
    project_key: &ProjectKey,
    issues: &[Issue],
    limit: Duration,
) -> CrossProjectRelatives {
    let wanted = wanted_parents(issues);
    let epics = epic_keys(issues);
    let lookups = async {
        tokio::join!(
            lookup_parents(gateway, project_key, &wanted),
            lookup_children(gateway, project_key, &epics)
        )
    };
    match tokio::time::timeout(limit, lookups).await {
        Ok(((parents, missing_parents, parents_outcome), (children, children_outcome))) => {
            let mut issues = parents;
            add_unseen(&mut issues, children);
            CrossProjectRelatives {
                issues,
                missing_parents,
                parents: parents_outcome,
                children: children_outcome,
                cached_as_of: None,
                from_cache: false,
            }
        }
        Err(_) => {
            warn!(
                limit_secs = limit.as_secs(),
                "issues in other projects were not loaded in time"
            );
            let timed_out = || {
                RelativesLookup::Failed(JiraError::Transient {
                    status: None,
                    message: format!("no answer within {} s", limit.as_secs()),
                })
            };
            CrossProjectRelatives {
                issues: Vec::new(),
                missing_parents: wanted
                    .iter()
                    .map(|k| (k.clone(), MissingParent::LookupFailed))
                    .collect(),
                parents: if wanted.is_empty() {
                    RelativesLookup::NotNeeded
                } else {
                    timed_out()
                },
                children: if epics.is_empty() {
                    RelativesLookup::NotNeeded
                } else {
                    timed_out()
                },
                cached_as_of: None,
                from_cache: false,
            }
        }
    }
}

/// The parents that `issues` other than epics name, that are not among them and whose key
/// names another project than the issue's, each once, in the order first named. An epic's
/// parent has no place in the three-level tree, and a parent in the issue's own project that
/// was not loaded is not known to be elsewhere.
fn wanted_parents(issues: &[Issue]) -> Vec<IssueKey> {
    let loaded: HashSet<String> = issues.iter().map(|i| upper(&i.key)).collect();
    let mut seen = HashSet::new();
    issues
        .iter()
        .filter(|i| !i.issue_type.is_epic())
        .filter_map(|i| {
            let parent = i.parent_key.as_ref()?;
            (!loaded.contains(&upper(parent))
                && parent.project_key() != i.key.project_key()
                && seen.insert(upper(parent)))
            .then(|| parent.clone())
        })
        .collect()
}

/// The keys of the epics among `issues`.
fn epic_keys(issues: &[Issue]) -> Vec<IssueKey> {
    issues
        .iter()
        .filter(|i| i.issue_type.is_epic())
        .map(|i| i.key.clone())
        .collect()
}

/// Looks up the parents `wanted` in other projects, then, once, the epics above those found
/// that are not epics, such as a sub-task's parent story, so the issues under them can be
/// placed under an epic. [`MAX_OTHER_PROJECT_PARENTS`] keys and [`MAX_RELATIVE_SEARCHES`]
/// requests in all.
async fn lookup_parents(
    gateway: &dyn JiraGateway,
    project_key: &ProjectKey,
    wanted: &[IssueKey],
) -> (
    Vec<Issue>,
    BTreeMap<IssueKey, MissingParent>,
    RelativesLookup,
) {
    if wanted.is_empty() {
        return (Vec::new(), BTreeMap::new(), RelativesLookup::NotNeeded);
    }
    let mut searches = 0;
    let (mut found, mut missing, mut outcome) =
        lookup_keys(gateway, wanted, MAX_OTHER_PROJECT_PARENTS, &mut searches).await;
    if matches!(outcome, RelativesLookup::Failed(_)) {
        return (found, missing, outcome);
    }
    let above = epics_above(&found, project_key);
    if !above.is_empty() {
        let room = MAX_OTHER_PROJECT_PARENTS.saturating_sub(wanted.len());
        let (more, more_missing, more_outcome) =
            lookup_keys(gateway, &above, room, &mut searches).await;
        add_unseen(&mut found, more);
        missing.extend(more_missing);
        outcome = worse(outcome, more_outcome);
    }
    (found, missing, outcome)
}

/// The parents of the issues in `found` that are not epics, where those parents are in
/// another project than `project_key` and not in `found`, each once.
fn epics_above(found: &[Issue], project_key: &ProjectKey) -> Vec<IssueKey> {
    let mut seen: HashSet<String> = found.iter().map(|i| upper(&i.key)).collect();
    found
        .iter()
        .filter(|i| !i.issue_type.is_epic())
        .filter_map(|i| i.parent_key.as_ref())
        .filter(|p| p.project_key().as_ref() != Some(project_key))
        .filter(|p| seen.insert(upper(p)))
        .cloned()
        .collect()
}

/// The less complete of two lookups' outcomes.
fn worse(first: RelativesLookup, second: RelativesLookup) -> RelativesLookup {
    match (first, second) {
        (failed @ RelativesLookup::Failed(_), _) | (_, failed @ RelativesLookup::Failed(_)) => {
            failed
        }
        (RelativesLookup::Capped, _) | (_, RelativesLookup::Capped) => RelativesLookup::Capped,
        (first, _) => first,
    }
}

/// Looks up `wanted` by key, [`KEYS_PER_SEARCH`] at a time, up to `most` of them, counting
/// requests in `searches`. A list Jira refuses as invalid, as it may when it names a key Jira
/// does not have, is halved and tried again while requests remain, so one such key does not
/// hide the others.
async fn lookup_keys(
    gateway: &dyn JiraGateway,
    wanted: &[IssueKey],
    most: usize,
    searches: &mut usize,
) -> (
    Vec<Issue>,
    BTreeMap<IssueKey, MissingParent>,
    RelativesLookup,
) {
    let mut missing = BTreeMap::new();
    let mut outcome = RelativesLookup::Complete;
    let (asked, over) = wanted.split_at(wanted.len().min(most));
    if !over.is_empty() {
        outcome = RelativesLookup::Capped;
        missing.extend(over.iter().map(|k| (k.clone(), MissingParent::OverLimit)));
    }
    let mut queue: VecDeque<Vec<IssueKey>> =
        asked.chunks(KEYS_PER_SEARCH).map(<[_]>::to_vec).collect();
    let mut found = Vec::new();
    while let Some(chunk) = queue.pop_front() {
        if *searches >= MAX_RELATIVE_SEARCHES {
            outcome = RelativesLookup::Capped;
            for key in chunk.iter().chain(queue.iter().flatten()) {
                missing.insert(key.clone(), MissingParent::OverLimit);
            }
            break;
        }
        let jql = JqlBuilder::new().keys_in(&chunk).build();
        let asked: HashSet<String> = chunk.iter().map(upper).collect();
        let keep = |i: &Issue| asked.contains(&upper(&i.key));
        match search_all(gateway, jql, usize::MAX, keep, searches).await {
            Ok((issues, complete)) => {
                for key in &chunk {
                    if !issues.iter().any(|i| same_key(&i.key, key)) {
                        let why = if complete {
                            MissingParent::NotFound
                        } else {
                            MissingParent::OverLimit
                        };
                        missing.insert(key.clone(), why);
                    }
                }
                if !complete {
                    outcome = RelativesLookup::Capped;
                }
                add_unseen(&mut found, issues);
            }
            Err(JiraError::Validation { .. }) if chunk.len() > 1 => {
                let (first, second) = chunk.split_at(chunk.len() / 2);
                queue.push_front(second.to_vec());
                queue.push_front(first.to_vec());
            }
            Err(JiraError::Validation { .. }) => {
                missing.extend(chunk.into_iter().map(|k| (k, MissingParent::Refused)));
            }
            Err(e) => {
                warn!(error = %e, "parents in other projects were not loaded");
                for key in chunk.iter().chain(queue.iter().flatten()) {
                    missing.insert(key.clone(), MissingParent::LookupFailed);
                }
                outcome = RelativesLookup::Failed(e);
                break;
            }
        }
    }
    (found, missing, outcome)
}

/// Looks up the children in other projects of `epics`, [`KEYS_PER_SEARCH`] epics at a time,
/// up to [`MAX_OTHER_PROJECT_CHILDREN`] of them.
async fn lookup_children(
    gateway: &dyn JiraGateway,
    project_key: &ProjectKey,
    epics: &[IssueKey],
) -> (Vec<Issue>, RelativesLookup) {
    if epics.is_empty() {
        return (Vec::new(), RelativesLookup::NotNeeded);
    }
    let mut found: Vec<Issue> = Vec::new();
    let mut outcome = RelativesLookup::Complete;
    let mut searches = 0;
    for chunk in epics.chunks(KEYS_PER_SEARCH) {
        let room = MAX_OTHER_PROJECT_CHILDREN.saturating_sub(found.len());
        if room == 0 || searches >= MAX_RELATIVE_SEARCHES {
            outcome = RelativesLookup::Capped;
            break;
        }
        let jql = JqlBuilder::new()
            .parents_in(chunk)
            .not_project(project_key)
            .order_by(SortField::Key, SortDirection::Asc)
            .build();
        let asked: HashSet<String> = chunk.iter().map(upper).collect();
        let keep = |i: &Issue| {
            !i.project_key
                .as_str()
                .eq_ignore_ascii_case(project_key.as_str())
                && i.parent_key
                    .as_ref()
                    .is_some_and(|p| asked.contains(&upper(p)))
        };
        match search_all(gateway, jql, room, keep, &mut searches).await {
            Ok((mut children, complete)) => {
                if children.len() > room {
                    children.truncate(room);
                    outcome = RelativesLookup::Capped;
                }
                if !complete {
                    outcome = RelativesLookup::Capped;
                }
                add_unseen(&mut found, children);
            }
            Err(e) => {
                warn!(error = %e, "children in other projects were not loaded");
                outcome = RelativesLookup::Failed(e);
                break;
            }
        }
    }
    (found, outcome)
}

/// Reads the pages of `jql` with [`RELATIVE_FIELDS`], following Jira's token, until the last
/// page, `cap` issues kept, or [`MAX_RELATIVE_SEARCHES`] requests counted in `searches`.
/// Keeps, once each, only the issues `keep` accepts: Jira's answers are not trusted to keep
/// to the query. Says whether it reached the last page.
async fn search_all(
    gateway: &dyn JiraGateway,
    jql: String,
    cap: usize,
    keep: impl Fn(&Issue) -> bool,
    searches: &mut usize,
) -> Result<(Vec<Issue>, bool), JiraError> {
    let mut issues = Vec::new();
    let mut next_page_token = None;
    loop {
        if *searches >= MAX_RELATIVE_SEARCHES || issues.len() >= cap {
            return Ok((issues, false));
        }
        let mut query = IssueQuery::for_jql(jql.clone());
        query.fields = RELATIVE_FIELDS.iter().map(|f| (*f).to_owned()).collect();
        query.max_results = u32::try_from(cap - issues.len())
            .unwrap_or(u32::MAX)
            .min(RELATIVES_PAGE_SIZE);
        query.next_page_token = next_page_token.take();
        *searches += 1;
        let page = gateway.search(query).await?;
        add_unseen(&mut issues, page.issues.into_iter().filter(&keep).collect());
        if page.is_last || page.next_page_token.is_none() {
            return Ok((issues, true));
        }
        next_page_token = page.next_page_token;
    }
}

/// `issues` whose key is among `asked`, each once.
fn only_asked(issues: Vec<Issue>, asked: &[IssueKey]) -> Vec<Issue> {
    let asked: HashSet<String> = asked.iter().map(upper).collect();
    let mut kept = Vec::new();
    add_unseen(
        &mut kept,
        issues
            .into_iter()
            .filter(|i| asked.contains(&upper(&i.key)))
            .collect(),
    );
    kept
}

/// Adds those of `more` whose key is not yet in `issues`.
fn add_unseen(issues: &mut Vec<Issue>, more: Vec<Issue>) {
    let mut seen: HashSet<String> = issues.iter().map(|i| upper(&i.key)).collect();
    issues.extend(more.into_iter().filter(|i| seen.insert(upper(&i.key))));
}

fn same_key(a: &IssueKey, b: &IssueKey) -> bool {
    a.as_str().eq_ignore_ascii_case(b.as_str())
}

fn upper(key: &IssueKey) -> String {
    key.as_str().to_uppercase()
}
