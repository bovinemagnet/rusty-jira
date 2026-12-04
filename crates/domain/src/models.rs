use crate::ids::*;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Authentication method configured for a Jira Cloud site.
/// Note: secrets/tokens are NEVER stored inside this struct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMode {
    /// Personal direct API token (email + API token in OS keyring).
    PersonalApiToken { email: String },
    /// OAuth 2.0 (3LO) via Atlassian cloud gateway (`https://api.atlassian.com/ex/jira/{cloudId}`).
    OAuth3lo { cloud_id: String },
    /// Local seeded demonstration workspace (no remote server required).
    Demo,
}

/// Policy-controlled local persistence mode (PRD Section 9 & 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CachePolicy {
    /// No ticket/comment persistence on disk.
    Disabled,
    /// Projects, saved views, and issue metadata without full descriptions/comments.
    MetadataOnly,
    /// Full descriptions, comments, and SQLite FTS5 index for selected projects.
    #[default]
    FullSelectedProjects,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheConfig {
    pub policy: CachePolicy,
    pub allow_offline_reads: bool,
    /// Maximum age in hours before cached data is marked expired.
    pub max_age_hours: u32,
    /// Active view online refresh interval in seconds (PRD default: 60s).
    pub active_refresh_secs: u64,
    /// Selected project background sync interval in seconds (PRD default: 300s).
    pub background_sync_secs: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            policy: CachePolicy::FullSelectedProjects,
            allow_offline_reads: true,
            max_age_hours: 72,
            active_refresh_secs: 60,
            background_sync_secs: 300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSite {
    pub account_id: AccountId,
    pub site_id: SiteId,
    pub display_name: String,
    pub base_url: String,
    pub cloud_id: Option<String>,
    pub auth_mode: AuthMode,
    pub cache_config: CacheConfig,
    pub created_at: DateTime<Utc>,
}

impl AccountSite {
    pub fn tenant_key(&self) -> TenantKey {
        TenantKey::new(self.account_id.clone(), self.site_id.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserIdentity {
    pub account_id: UserAccountId,
    pub display_name: String,
    pub email_address: Option<String>,
    pub active: bool,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRef {
    pub account_id: UserAccountId,
    pub display_name: String,
    pub email_address: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub key: ProjectKey,
    pub name: String,
    pub project_type_key: Option<String>,
    pub style: Option<String>,
    pub avatar_url: Option<String>,
    pub is_favourite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StatusCategory {
    ToDo,
    InProgress,
    Done,
    #[default]
    Unknown,
}

impl StatusCategory {
    pub fn from_jira_key(key: &str) -> Self {
        match key.to_ascii_lowercase().as_str() {
            "new" | "todo" | "to_do" | "to do" => Self::ToDo,
            "indeterminate" | "in_progress" | "in progress" => Self::InProgress,
            "done" | "complete" => Self::Done,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ToDo => "To Do",
            Self::InProgress => "In Progress",
            Self::Done => "Done",
            Self::Unknown => "Other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub id: StatusId,
    pub name: String,
    pub category: StatusCategory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Priority {
    pub id: String,
    pub name: String,
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueType {
    pub id: String,
    pub name: String,
    pub subtask: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLink {
    pub id: String,
    pub relation: String,
    pub target_key: IssueKey,
    pub target_summary: String,
    pub target_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IssueCapabilities {
    pub can_edit: bool,
    pub can_transition: bool,
    pub can_comment: bool,
    pub can_assign: bool,
    pub editable_fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub site_id: SiteId,
    pub id: IssueId,
    pub key: IssueKey,
    pub project_id: ProjectId,
    pub project_key: ProjectKey,
    pub summary: String,
    /// Lossless raw ADF JSON for description (preserved untouched when not edited).
    pub description_adf: Option<serde_json::Value>,
    pub status: Status,
    pub issue_type: IssueType,
    pub priority: Option<Priority>,
    pub assignee: Option<UserRef>,
    pub reporter: Option<UserRef>,
    pub labels: Vec<String>,
    #[serde(default)]
    pub fix_versions: Vec<String>,
    pub parent_key: Option<IssueKey>,
    pub due_date: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub fetched_at: DateTime<Utc>,
    /// Preserved raw custom field values (`customfield_*`).
    pub custom_fields: BTreeMap<String, serde_json::Value>,
    pub links: Vec<IssueLink>,
    pub comment_count: u32,
    pub capabilities: IssueCapabilities,
}

impl Issue {
    /// Constructs a canonical Jira browser URL for this issue.
    pub fn browser_url(&self, site_base_url: &str) -> String {
        let base = site_base_url.trim_end_matches('/');
        format!("{base}/browse/{}", self.key)
    }
}

/// Patch containing only changed fields (PRD Section 7.2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IssuePatch {
    pub summary: Option<String>,
    pub description_adf: Option<serde_json::Value>,
    pub priority_name: Option<String>,
    pub labels: Option<Vec<String>>,
    /// `Some(Some(id))` assigns user, `Some(None)` unassigns, `None` leaves untouched.
    pub assignee_account_id: Option<Option<UserAccountId>>,
    pub custom_fields: BTreeMap<String, serde_json::Value>,
}

impl IssuePatch {
    pub fn is_empty(&self) -> bool {
        self.summary.is_none()
            && self.description_adf.is_none()
            && self.priority_name.is_none()
            && self.labels.is_none()
            && self.assignee_account_id.is_none()
            && self.custom_fields.is_empty()
    }

    pub fn changed_fields(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.summary.is_some() {
            out.push("summary".to_owned());
        }
        if self.description_adf.is_some() {
            out.push("description".to_owned());
        }
        if self.priority_name.is_some() {
            out.push("priority".to_owned());
        }
        if self.labels.is_some() {
            out.push("labels".to_owned());
        }
        if self.assignee_account_id.is_some() {
            out.push("assignee".to_owned());
        }
        for key in self.custom_fields.keys() {
            out.push(key.clone());
        }
        out
    }

    /// Computes a minimal diff patch between an original issue and edited values.
    pub fn diff(
        original: &Issue,
        summary: &str,
        priority_name: Option<&str>,
        labels: &[String],
        description_adf: Option<serde_json::Value>,
    ) -> Self {
        let mut patch = Self::default();
        if summary != original.summary {
            patch.summary = Some(summary.to_owned());
        }
        let orig_priority = original.priority.as_ref().map(|p| p.name.as_str());
        if priority_name != orig_priority
            && let Some(p) = priority_name
        {
            patch.priority_name = Some(p.to_owned());
        }
        if labels != original.labels.as_slice() {
            patch.labels = Some(labels.to_vec());
        }
        if description_adf != original.description_adf {
            patch.description_adf = description_adf;
        }
        patch
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldMeta {
    pub key: String,
    pub name: String,
    pub required: bool,
    pub schema_type: Option<String>,
    pub allowed_values: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMeta {
    pub fields: BTreeMap<String, FieldMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    pub id: TransitionId,
    pub name: String,
    pub to_status: Status,
    pub has_screen: bool,
    pub fields: BTreeMap<String, FieldMeta>,
}

impl Transition {
    pub fn required_fields(&self) -> Vec<&FieldMeta> {
        self.fields.values().filter(|f| f.required).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionRequest {
    pub transition_id: TransitionId,
    pub fields: BTreeMap<String, serde_json::Value>,
    pub comment_adf: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    pub id: CommentId,
    pub issue_id: IssueId,
    pub author: UserRef,
    /// Lossless raw ADF JSON for comment body.
    pub body_adf: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryItem {
    pub field: String,
    pub from_string: Option<String>,
    pub to_string: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub author: Option<UserRef>,
    pub created_at: DateTime<Utc>,
    pub items: Vec<HistoryItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateIssueRequest {
    pub project_key: ProjectKey,
    pub issue_type_name: String,
    pub summary: String,
    pub description_adf: Option<serde_json::Value>,
    pub priority_name: Option<String>,
    pub labels: Vec<String>,
    pub fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    pub cursor: Option<String>,
    pub start_at: u32,
    pub max_results: u32,
    pub query: Option<String>,
}

impl Default for PageRequest {
    fn default() -> Self {
        Self {
            cursor: None,
            start_at: 0,
            max_results: 50,
            query: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPage {
    pub projects: Vec<Project>,
    pub start_at: u32,
    pub total: Option<u32>,
    pub is_last: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortField {
    Updated,
    Created,
    Priority,
    Key,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueQuery {
    pub jql: String,
    pub next_page_token: Option<String>,
    pub max_results: u32,
    pub fields: Vec<String>,
    pub reconcile_issues: Vec<IssueId>,
}

impl IssueQuery {
    pub fn for_jql(jql: impl Into<String>) -> Self {
        Self {
            jql: jql.into(),
            next_page_token: None,
            max_results: 50,
            fields: vec![
                "summary".into(),
                "description".into(),
                "status".into(),
                "assignee".into(),
                "reporter".into(),
                "priority".into(),
                "issuetype".into(),
                "labels".into(),
                "fixVersions".into(),
                "parent".into(),
                "duedate".into(),
                "created".into(),
                "updated".into(),
                "project".into(),
                "issuelinks".into(),
                "comment".into(),
            ],
            reconcile_issues: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssuePage {
    pub issues: Vec<Issue>,
    pub next_page_token: Option<String>,
    pub is_last: bool,
    pub total_approx: Option<u32>,
    pub source: DataSource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommentPage {
    pub comments: Vec<Comment>,
    pub start_at: u32,
    pub total: u32,
    pub is_last: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataSource {
    LiveServer,
    LocalCache,
    DemoSeed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncState {
    pub scope: String,
    pub watermark: Option<DateTime<Utc>>,
    pub last_completed_at: Option<DateTime<Utc>>,
    pub indexed_issues: u64,
    pub indexed_comments: u64,
    pub comments_complete: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionState {
    Unreleased,
    Overdue,
    Released,
    Archived,
}

impl VersionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unreleased => "Unreleased",
            Self::Overdue => "Overdue",
            Self::Released => "Released",
            Self::Archived => "Archived",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectVersion {
    pub id: String,
    pub project_key: ProjectKey,
    pub name: String,
    pub description: Option<String>,
    pub archived: bool,
    pub released: bool,
    pub start_date: Option<NaiveDate>,
    pub release_date: Option<NaiveDate>,
    pub overdue: bool,
}

impl ProjectVersion {
    pub fn state(&self, today: NaiveDate) -> VersionState {
        if self.archived {
            VersionState::Archived
        } else if self.released {
            VersionState::Released
        } else if self.overdue || self.release_date.is_some_and(|d| d < today) {
            VersionState::Overdue
        } else {
            VersionState::Unreleased
        }
    }

    /// Formats timing copy per Workspace UI Design Spec §3.
    pub fn timing_label(&self, today: NaiveDate) -> String {
        if self.released || self.archived {
            return "released".to_owned();
        }
        let Some(rd) = self.release_date else {
            return "no release date".to_owned();
        };
        let delta = (rd - today).num_days();
        match delta {
            d if d > 1 => format!("in {d} days"),
            1 => "tomorrow".to_owned(),
            0 => "today".to_owned(),
            -1 => "1 day overdue".to_owned(),
            d => format!("{} days overdue", -d),
        }
    }

    pub fn browser_url(&self, site_base_url: &str) -> String {
        let base = site_base_url.trim_end_matches('/');
        format!("{base}/projects/{}/versions/{}", self.project_key, self.id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectIndexState {
    Complete,
    CommentsPartial,
    SyncFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexCoverage {
    pub indexed_issues: u64,
    pub indexed_comments: u64,
    pub projects_indexed: Vec<String>,
    #[serde(default)]
    pub project_states: Vec<(ProjectKey, ProjectIndexState)>,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub comments_complete: bool,
    pub policy: CachePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchFieldKind {
    Key,
    Summary,
    Description,
    Comment,
}

impl SearchFieldKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Summary => "summary",
            Self::Description => "description",
            Self::Comment => "comment",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "key" => Self::Key,
            "summary" => Self::Summary,
            "description" => Self::Description,
            "comment" => Self::Comment,
            _ => Self::Description,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilter {
    pub project_key: Option<ProjectKey>,
    pub status_name: Option<String>,
    pub issue_type: Option<String>,
    pub assignee_account_id: Option<UserAccountId>,
    pub field_kind: Option<SearchFieldKind>,
    pub literal_substring: bool,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchExcerpt {
    pub field: SearchFieldKind,
    pub source_id: String,
    pub snippet: String,
    pub author: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub issue_id: IssueId,
    pub issue_key: IssueKey,
    pub project_key: ProjectKey,
    pub summary: String,
    pub status_name: String,
    pub status_category: StatusCategory,
    pub updated_at: DateTime<Utc>,
    pub best_score: f64,
    pub excerpts: Vec<SearchExcerpt>,
    pub source: DataSource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub total_matched: usize,
    pub source: DataSource,
    pub coverage: IndexCoverage,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedView {
    pub id: SavedViewId,
    pub name: String,
    pub jql: String,
    pub project_key: Option<ProjectKey>,
    pub columns: Vec<String>,
    pub group_by: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftKind {
    IssueEdit,
    Comment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub id: DraftId,
    pub issue_id: IssueId,
    pub issue_key: IssueKey,
    pub kind: DraftKind,
    pub payload_json: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ListDensity {
    #[default]
    Compact,
    Comfortable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePreferences {
    pub density: ListDensity,
    pub theme: ThemePreference,
    pub sidebar_collapsed: bool,
    pub open_tab_keys: Vec<IssueKey>,
    pub active_tab_key: Option<IssueKey>,
    pub selected_project_key: Option<ProjectKey>,
}

impl Default for WorkspacePreferences {
    fn default() -> Self {
        Self {
            density: ListDensity::Compact,
            theme: ThemePreference::Dark,
            sidebar_collapsed: false,
            open_tab_keys: Vec::new(),
            active_tab_key: None,
            selected_project_key: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentIssue {
    pub issue_id: IssueId,
    pub issue_key: IssueKey,
    pub summary: String,
    pub project_key: ProjectKey,
    pub viewed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticSearchHit {
    pub title: String,
    pub source_url: String,
    pub excerpt: String,
    pub source_kind: String,
    pub tool_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JqlParseResult {
    pub valid: bool,
    pub errors: Vec<String>,
}
