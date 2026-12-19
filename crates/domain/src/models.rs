use crate::error::JiraError;
use crate::highlights::HighlightSettings;
use crate::ids::*;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The time an issue, comment or history entry is given when Jira sent none, or one that could
/// not be read (#24): the Unix epoch. It is never shown as a date, and as the earliest time it
/// cannot look like new activity, move a sync or notification checkpoint forward, or sort as
/// the most recently updated.
pub const UNKNOWN_TIME: DateTime<Utc> = DateTime::<Utc>::UNIX_EPOCH;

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
///
/// The default is `MetadataOnly`: until the cache is encrypted at rest (#35), sites keep no
/// issue content on disk unless the user chooses `FullSelectedProjects`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CachePolicy {
    /// No ticket/comment persistence on disk.
    Disabled,
    /// Projects, saved views, and issue metadata without full descriptions/comments.
    #[default]
    MetadataOnly,
    /// Full descriptions, comments, and SQLite FTS5 index for selected projects. The cache is
    /// encrypted at rest, so this content is stored on disk encrypted.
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
            policy: CachePolicy::default(),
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
    /// The app's own favourite, kept on this device and never sent to Jira (#3).
    pub is_favourite: bool,
    /// Whether the user starred the project in Jira, as of the last listing. Jira's REST API
    /// can read the star but not change it.
    #[serde(default)]
    pub starred_in_jira: bool,
}

impl Project {
    /// Whether the project is a favourite here or starred in Jira, so listed in the sidebar's
    /// Favourites.
    pub fn is_listed_favourite(&self) -> bool {
        self.is_favourite || self.starred_in_jira
    }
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
    /// Jira's `hierarchyLevel` for the type: `-1` for sub-tasks, `0` for standard types and
    /// `1` for epics. `None` when Jira did not send it, or the issue was cached before it was
    /// recorded.
    #[serde(default)]
    pub hierarchy_level: Option<i32>,
}

impl IssueType {
    /// Whether this is an epic type: hierarchy level 1, whatever the type is called. Only
    /// without a level (an issue cached before levels were recorded) is the English name
    /// "Epic" taken instead, so such a cache still shows its epics offline.
    pub fn is_epic(&self) -> bool {
        match self.hierarchy_level {
            Some(level) => level == 1,
            None => self.name.eq_ignore_ascii_case("epic"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLink {
    pub id: String,
    pub relation: String,
    pub target_key: IssueKey,
    pub target_summary: String,
    pub target_status: Option<String>,
    /// The link type's id, when Jira gave it (links cached before it was kept have none).
    #[serde(default)]
    pub link_type_id: Option<String>,
    /// Which of its type's wordings `relation` is, read from the issue the link is listed on.
    #[serde(default)]
    pub direction: Option<LinkDirection>,
}

/// A kind of link Jira offers, such as Blocks. Its `outward` wording ("blocks") reads from
/// one issue to the other, and its `inward` wording ("is blocked by") the other way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLinkType {
    pub id: String,
    pub name: String,
    pub inward: String,
    pub outward: String,
}

impl IssueLinkType {
    /// Whether the type reads the same both ways, as "relates to" does.
    pub fn is_symmetric(&self) -> bool {
        self.inward == self.outward
    }
}

/// Which wording of its type a link reads with, from the issue it is listed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkDirection {
    /// The type's outward wording: this issue "blocks" the other.
    Outward,
    /// The type's inward wording: this issue "is blocked by" the other.
    Inward,
}

/// A link to make from `issue_key` to `other_key`, reading `link_type`'s wording in
/// `direction` from `issue_key`: "ARCH-1 blocks ARCH-2".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIssueLink {
    pub issue_key: IssueKey,
    pub link_type: IssueLinkType,
    pub direction: LinkDirection,
    pub other_key: IssueKey,
}

/// Whether an issue's links show a new link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkFound {
    AsAsked,
    /// The link is there with its type and other issue, but reads the other way round.
    Reversed,
    Missing,
}

impl NewIssueLink {
    /// The wording the link reads with from `issue_key`.
    pub fn relation(&self) -> &str {
        match self.direction {
            LinkDirection::Outward => &self.link_type.outward,
            LinkDirection::Inward => &self.link_type.inward,
        }
    }

    /// Whether `links`, the links listed on `issue_key`, show this one: by type, other issue
    /// and direction, or for a type that reads the same both ways, by type and other issue.
    pub fn found_in(&self, links: &[IssueLink]) -> LinkFound {
        let mut found = LinkFound::Missing;
        for link in links.iter().filter(|l| {
            l.target_key == self.other_key
                && l.link_type_id.as_deref() == Some(self.link_type.id.as_str())
        }) {
            if self.link_type.is_symmetric() || link.direction == Some(self.direction) {
                return LinkFound::AsAsked;
            }
            found = LinkFound::Reversed;
        }
        found
    }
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
    /// When the issue was created, or [`UNKNOWN_TIME`].
    pub created_at: DateTime<Utc>,
    /// When the issue last changed, or [`UNKNOWN_TIME`].
    pub updated_at: DateTime<Utc>,
    pub fetched_at: DateTime<Utc>,
    /// Preserved raw custom field values (`customfield_*`).
    pub custom_fields: BTreeMap<String, serde_json::Value>,
    pub links: Vec<IssueLink>,
    pub comment_count: u32,
}

/// A link to a page of the Jira site at `site_base_url`, for opening in a browser or copying.
///
/// The site address must be an `http` or `https` URL. Any user name, password, query or
/// fragment in it is dropped, so they are never handed to the browser or the clipboard. Each of
/// `segments` is added to the site's path as one percent-encoded segment, so a `/`, `?` or `#`
/// in an issue key cannot change which page is opened. An empty, `.` or `..` segment is refused.
pub fn site_link(site_base_url: &str, segments: &[&str]) -> Result<String, JiraError> {
    let invalid = |reason: &str| JiraError::InvalidConfiguration(format!("Jira link: {reason}"));
    let mut url = url::Url::parse(site_base_url.trim())
        .map_err(|_| invalid("the site address is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(invalid("the site address is not a web address"));
    }
    if segments.iter().any(|s| matches!(*s, "" | "." | "..")) {
        return Err(invalid("a path segment is empty, `.` or `..`"));
    }
    // Neither can fail for an http(s) URL with a host, checked above.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    let base_path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&base_path);
    url.path_segments_mut()
        .map_err(|_| invalid("the site address cannot have a path"))?
        .pop_if_empty()
        .extend(segments);
    Ok(url.into())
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
    /// Custom field values keyed by field ID (`customfield_10020`). Other keys are refused by
    /// [`Self::check_custom_field_keys`].
    pub custom_fields: BTreeMap<String, serde_json::Value>,
}

/// Whether `key` is a Jira custom field ID: `customfield_` followed by digits.
fn is_custom_field_id(key: &str) -> bool {
    key.strip_prefix("customfield_")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

impl IssuePatch {
    /// Refuses a patch whose `custom_fields` names anything but a custom field ID.
    ///
    /// System fields have their own patch fields, each with its own conflict and edit-screen
    /// checks, and status changes go through workflow transitions. A system field passed as a
    /// custom field would skip those checks, or overwrite the typed value when sent.
    pub fn check_custom_field_keys(&self) -> Result<(), crate::JiraError> {
        let field_errors: BTreeMap<String, String> = self
            .custom_fields
            .keys()
            .filter(|key| !is_custom_field_id(key))
            .map(|key| {
                (
                    key.clone(),
                    "Only custom fields can be edited this way".to_owned(),
                )
            })
            .collect();
        if field_errors.is_empty() {
            Ok(())
        } else {
            Err(crate::JiraError::Validation {
                message: "The edit names fields that are not custom fields".into(),
                field_errors,
            })
        }
    }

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
    /// Display names of the field's allowed values.
    pub allowed_values: Vec<String>,
    /// Allowed values that carry an id, which is what Jira expects when one is sent.
    #[serde(default)]
    pub allowed_options: Vec<AllowedValue>,
    /// System field the schema describes (`schema.system`), such as `description`.
    #[serde(default)]
    pub schema_system: Option<String>,
    /// Custom field type (`schema.custom`), such as
    /// `com.atlassian.jira.plugin.system.customfieldtypes:textfield`.
    #[serde(default)]
    pub schema_custom: Option<String>,
}

/// One allowed value of a field, identified by the id Jira expects when it is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedValue {
    pub id: String,
    pub name: String,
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
    /// When the comment was written, or [`UNKNOWN_TIME`].
    pub created_at: DateTime<Utc>,
    /// When the comment was last edited, or [`UNKNOWN_TIME`].
    pub updated_at: DateTime<Utc>,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryItem {
    /// The changed field's name as Jira's changelog shows it, such as `Fix Version`.
    pub field: String,
    /// The changed field's ID, such as `fixVersions`, when Jira gives one.
    #[serde(default)]
    pub field_id: Option<String>,
    pub from_string: Option<String>,
    pub to_string: Option<String>,
    /// The old value as Jira identifies it, such as an account ID for the assignee.
    #[serde(default)]
    pub from: Option<String>,
    /// The new value as Jira identifies it, such as an account ID for the assignee.
    #[serde(default)]
    pub to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub author: Option<UserRef>,
    /// When the change was made, or [`UNKNOWN_TIME`].
    pub created_at: DateTime<Utc>,
    pub items: Vec<HistoryItem>,
}

/// An issue's changelog, oldest entry first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueHistory {
    pub entries: Vec<HistoryEntry>,
    /// False when reading stopped before Jira's last page, so the newest entries are missing.
    pub complete: bool,
}

/// An issue's newest changelog entries and comments, for telling what others did to it lately.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueActivity {
    pub issue: IssueId,
    /// The issue's `updated_at` when this was read.
    pub updated_at: DateTime<Utc>,
    pub history: Vec<HistoryEntry>,
    /// False when `history` may lack older entries.
    pub history_complete: bool,
    pub comments: Vec<Comment>,
    /// False when `comments` may lack older ones.
    pub comments_complete: bool,
}

/// An issue type a project's issues can be created with, from Jira's create metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateIssueType {
    pub id: String,
    pub name: String,
    pub subtask: bool,
    /// The type's level: 1 for epics, 0 for standard issues, -1 for sub-tasks, when known.
    pub hierarchy_level: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateIssueRequest {
    pub project_key: ProjectKey,
    pub issue_type_name: String,
    /// The issue type's id from the create metadata, which Jira is sent in preference to the
    /// name.
    #[serde(default)]
    pub issue_type_id: Option<String>,
    /// The issue the new one is created under: an epic, for a standard issue, or a standard
    /// issue, for a sub-task.
    #[serde(default)]
    pub parent_key: Option<IssueKey>,
    pub summary: String,
    pub description_adf: Option<serde_json::Value>,
    pub priority_name: Option<String>,
    pub labels: Vec<String>,
    /// Further fields by id; each must be on the issue type's create screen.
    pub fields: BTreeMap<String, serde_json::Value>,
}

impl CreateIssueRequest {
    /// The fields the request always sends, or carries in fields of its own, which `fields`
    /// may not set.
    const OWN_FIELDS: [&'static str; 7] = [
        "project",
        "issuetype",
        "parent",
        "summary",
        "description",
        "priority",
        "labels",
    ];

    /// Checks the request against the issue type's create screen, `screen`: `fields` may set
    /// only fields the screen lists (and none the request carries itself), and every field it
    /// requires must be filled in. Each problem is reported against its field.
    pub fn check_fields(&self, screen: &[FieldMeta]) -> Result<(), crate::JiraError> {
        let mut field_errors = self.own_field_errors();
        for key in self.fields.keys() {
            if !screen.iter().any(|f| &f.key == key) {
                field_errors.insert(
                    key.clone(),
                    "Not a field this issue type can be created with".to_owned(),
                );
            }
        }
        for field in screen.iter().filter(|f| f.required) {
            let filled = match field.key.as_str() {
                "project" | "issuetype" => true,
                "parent" => self.parent_key.is_some(),
                "summary" => !self.summary.trim().is_empty(),
                "description" => self.description_adf.is_some(),
                "priority" => self.priority_name.is_some(),
                "labels" => !self.labels.is_empty(),
                key => self.fields.get(key).is_some_and(has_value),
            };
            if !filled {
                field_errors.insert(field.key.clone(), format!("{} is required", field.name));
            }
        }
        if field_errors.is_empty() {
            Ok(())
        } else {
            Err(crate::JiraError::Validation {
                message: "The new issue is missing fields, or sets fields it cannot".into(),
                field_errors,
            })
        }
    }
}

impl CreateIssueRequest {
    /// Refuses `fields` that would overwrite a field the request carries itself, such as its
    /// project or summary, which would skip the checks those fields have.
    pub fn check_own_field_keys(&self) -> Result<(), crate::JiraError> {
        let field_errors = self.own_field_errors();
        if field_errors.is_empty() {
            Ok(())
        } else {
            Err(crate::JiraError::Validation {
                message: "The new issue sets one of its own fields as an extra field".into(),
                field_errors,
            })
        }
    }

    fn own_field_errors(&self) -> BTreeMap<String, String> {
        self.fields
            .keys()
            .filter(|key| Self::OWN_FIELDS.contains(&key.as_str()))
            .map(|key| {
                (
                    key.clone(),
                    "Set by the new issue itself, not as an extra field".to_owned(),
                )
            })
            .collect()
    }
}

/// Whether a field value says anything: not null, blank text or an empty list.
fn has_value(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => false,
        serde_json::Value::String(text) => !text.trim().is_empty(),
        serde_json::Value::Array(items) => !items.is_empty(),
        _ => true,
    }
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
    /// In the order Jira gives the issue types, which the cache does not know.
    IssueType,
    Summary,
    /// By the assignee. The cache sorts by display name, with unassigned issues last in
    /// ascending order, which is taken to match Jira.
    Assignee,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortDirection {
    Asc,
    Desc,
}

/// Whose issues a project list shows (#5): anyone's, the signed-in user's, or nobody's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AssigneeFilter {
    #[default]
    Anyone,
    Me,
    Unassigned,
}

/// The structured form of an issue list's filter and sort, applied to the local cache when Jira
/// cannot be reached. Raw JQL is never evaluated against the cache; each list that can be served
/// offline describes itself with this instead.
///
/// Text comparisons (`status_name`, `issue_type_name`) ignore ASCII case, as Jira does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedIssueQuery {
    pub project_key: Option<ProjectKey>,
    /// Only issues assigned to this user (a user account ID, not the tenant's account ID).
    pub assignee: Option<UserAccountId>,
    /// Only issues assigned to nobody.
    pub unassigned: bool,
    pub status_name: Option<String>,
    /// Leave out issues whose status category is Done.
    pub exclude_done: bool,
    pub issue_type_name: Option<String>,
    pub sort: (SortField, SortDirection),
}

impl Default for CachedIssueQuery {
    /// No filters, most recently updated first.
    fn default() -> Self {
        Self {
            project_key: None,
            assignee: None,
            unassigned: false,
            status_name: None,
            exclude_done: false,
            issue_type_name: None,
            sort: (SortField::Updated, SortDirection::Desc),
        }
    }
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

/// The answer to a read of issues by key ([`crate::JiraGateway::issues_by_keys`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyedIssues {
    /// The issues Jira returned. An issue it does not have, or does not show to this account,
    /// is left out; one that moved is returned under its new key.
    pub issues: Vec<Issue>,
    /// How many issues Jira could not return for another reason, such as a temporary error.
    /// While this is not zero, a key left out may still exist.
    pub unanswered: usize,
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
    /// Partly from the local cache and partly just read from Jira (or the demo data), as a
    /// list of issues read by key is when only some of them were cached.
    Mixed,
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

    /// The version's page on the Jira site at `site_base_url`. See [`site_link`].
    pub fn browser_url(&self, site_base_url: &str) -> Result<String, JiraError> {
        site_link(
            site_base_url,
            &["projects", self.project_key.as_str(), "versions", &self.id],
        )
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
    /// When each synced project last completed a sync; `None` if it never has.
    #[serde(default)]
    pub project_sync_times: Vec<(ProjectKey, Option<DateTime<Utc>>)>,
    /// The least recent completed sync across synced projects, so the cache is only as fresh
    /// as its stalest project; `None` until every synced project has completed one.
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

/// One quick lookup result, labelled with where it came from: the local cache, or Jira
/// when the query named a key the cache does not hold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuickLookupHit {
    pub issue: Issue,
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
    /// Whether the query was cut to the local search's length or term limits, so only
    /// its first part was searched (and `query` holds the part searched).
    #[serde(default)]
    pub shortened: bool,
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
    /// A new issue not yet created, kept per project.
    NewIssue,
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

/// How strongly every other row of a long list is shaded: Settings › Appearance › Zebra
/// stripes (#34).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ZebraStripes {
    Off,
    #[default]
    Subtle,
    Strong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
    System,
}

/// A missing field takes its default, so preferences saved by an older version still load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacePreferences {
    pub density: ListDensity,
    pub zebra_stripes: ZebraStripes,
    /// How new issues stand out in the issue lists (#33).
    pub highlights: HighlightSettings,
    /// Whether the status bar's activity light blinks while requests are sent, rather than
    /// staying lit (#46).
    pub animate_activity_light: bool,
    /// Whether a light turning amber or red also raises a desktop alert (#46).
    pub status_desktop_alerts: bool,
    pub theme: ThemePreference,
    pub sidebar_collapsed: bool,
    pub open_tab_keys: Vec<IssueKey>,
    pub active_tab_key: Option<IssueKey>,
    /// Those of the open tabs that are pinned (#29).
    pub pinned_tab_keys: Vec<IssueKey>,
    pub selected_project_key: Option<ProjectKey>,
    /// The widths the user gave the resizable panes (#21).
    pub pane_widths: PaneWidths,
    /// How the resizable panes behave: the Settings › Layout options.
    pub layout: LayoutSettings,
    /// How notifications are checked: the Settings › Notifications options (#32).
    pub notifications: NotificationSettings,
    /// The saved views and favourite projects that also raise notifications (#149).
    pub notification_sources: NotificationSources,
    /// The view open when the app was last used, reopened on start (#6).
    pub last_view: Option<LastView>,
    /// How the issue lists' column sorts behave: the Settings › Issue list options (#4).
    pub list_sort: ListSortSettings,
    /// The sorts chosen for the issue lists, kept as [`Self::list_sort`] says.
    pub list_sorts: RememberedListSorts,
    /// The widths the user gave the issue list's resizable columns (#4).
    pub column_widths: ColumnWidths,
}

/// The Settings › Issue list options (#4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ListSortSettings {
    /// Whether, and how, a sort chosen with the column headings is remembered.
    pub remember: RememberListSort,
    /// Whether the headings re-sort saved views and typed JQL queries.
    pub query_lists: QueryListSort,
}

/// How a sort chosen with the column headings is remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RememberListSort {
    /// Each view keeps its own sort, between sessions too.
    #[default]
    PerView,
    /// One sort for every list, kept between sessions.
    OneForAllLists,
    /// Nothing is kept: each list opens in its default order.
    DontRemember,
}

/// What the column headings do to a saved view or typed JQL query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum QueryListSort {
    /// A heading replaces the query's `ORDER BY`; the saved view itself is not changed.
    #[default]
    ReplaceOrder,
    /// The query keeps its own `ORDER BY`, and the headings are unavailable.
    KeepOwnOrder,
}

/// The sorts chosen with the column headings, as Settings › Issue list keeps them (#4). A view
/// with none is in its default order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RememberedListSorts {
    /// The sort for every list, under [`RememberListSort::OneForAllLists`].
    pub all_lists: Option<(SortField, SortDirection)>,
    /// Each view's sort under [`RememberListSort::PerView`], by the view's name, such as
    /// `project:ARCH` or `saved:<id>`. Strings, as JSON object keys must be.
    pub by_view: BTreeMap<String, (SortField, SortDirection)>,
}

/// A view the app reopens on start (#6). Recent, Favourites and a typed JQL query are not
/// kept: the last of these views opened before them is reopened instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LastView {
    /// One of a project's screens.
    Project {
        key: ProjectKey,
        screen: ProjectScreen,
    },
    MyWork,
    /// A saved view, reopened only while it still exists.
    SavedView {
        id: SavedViewId,
    },
}

/// Which of a project's screens a [`LastView::Project`] is: its issue list with one of the
/// sidebar's presets, its Releases, or its Hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectScreen {
    AllIssues,
    InProgress,
    OpenBugs,
    Releases,
    Hierarchy,
}

/// The Settings › Notifications options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    /// How often to check Jira for changes, in seconds; see [`Self::check_interval`].
    pub check_interval_secs: u32,
    /// Whether to show desktop alerts: `None` until the user has been asked, which counts as
    /// off.
    pub desktop_alerts: Option<bool>,
    /// Which kinds of change raise a desktop alert. The panel lists every kind regardless.
    pub alert_kinds: AlertKinds,
    /// How much of the issue a desktop alert shows, as alerts can appear on a locked screen.
    pub alert_content: AlertContent,
    /// Whether checks and desktop alerts are paused.
    pub pause: NotificationPause,
    /// Whether the app's dock or taskbar icon shows the unread count, where it can (#150).
    pub badge_app_icon: bool,
}

impl NotificationSettings {
    /// The shortest time allowed between checks, to keep Jira's rate limits in reach.
    pub const MIN_CHECK_INTERVAL_SECS: u32 = 30;

    /// How long to wait between checks: the stored interval, but never under
    /// [`Self::MIN_CHECK_INTERVAL_SECS`].
    pub fn check_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(
            self.check_interval_secs.max(Self::MIN_CHECK_INTERVAL_SECS),
        ))
    }
}

impl NotificationSettings {
    /// Whether desktop alerts are on: only once the user has turned them on.
    pub fn desktop_alerts_on(&self) -> bool {
        self.desktop_alerts == Some(true)
    }
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            check_interval_secs: 60,
            desktop_alerts: None,
            alert_kinds: AlertKinds::default(),
            alert_content: AlertContent::default(),
            pause: NotificationPause::default(),
            badge_app_icon: true,
        }
    }
}

/// The Settings › Notifications "Notify me about" options: which kinds of change raise a
/// desktop alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertKinds {
    /// Assigned to or unassigned from the user.
    pub assigned: bool,
    pub mentioned: bool,
    pub commented: bool,
    pub status_changed: bool,
    /// Any other field changed.
    pub updated: bool,
    /// A new issue someone else created.
    pub created: bool,
}

impl AlertKinds {
    /// Whether a change of `kind` raises an alert.
    pub fn allows(&self, kind: NotificationKind) -> bool {
        match kind {
            NotificationKind::Assigned | NotificationKind::Unassigned => self.assigned,
            NotificationKind::Mentioned => self.mentioned,
            NotificationKind::Commented => self.commented,
            NotificationKind::StatusChanged => self.status_changed,
            NotificationKind::Updated => self.updated,
            NotificationKind::Created => self.created,
        }
    }
}

impl Default for AlertKinds {
    fn default() -> Self {
        Self {
            assigned: true,
            mentioned: true,
            commented: true,
            status_changed: true,
            updated: true,
            created: true,
        }
    }
}

/// How much of an issue a desktop alert shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlertContent {
    /// The issue key and the kinds of change only.
    KeyOnly,
    /// The key, the summary and what changed.
    #[default]
    KeyAndSummary,
    /// The key, the summary, what changed and who changed it.
    KeySummaryAndActor,
}

/// Whether notification checks and desktop alerts are paused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationPause {
    /// Not paused.
    #[default]
    Off,
    /// Paused until this time.
    Until(DateTime<Utc>),
    /// Paused until the user resumes.
    UntilResumed,
}

impl NotificationPause {
    /// Whether the pause holds at `now`.
    pub fn is_paused(&self, now: DateTime<Utc>) -> bool {
        match self {
            Self::Off => false,
            Self::Until(until) => now < *until,
            Self::UntilResumed => true,
        }
    }
}

/// What happened to an issue that a notification reports, in the order the panel lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NotificationKind {
    /// The issue was assigned to the signed-in user.
    Assigned,
    /// The issue was unassigned from the signed-in user.
    Unassigned,
    /// A comment or the description mentions the signed-in user.
    Mentioned,
    /// Someone else created the issue.
    Created,
    /// Someone commented.
    Commented,
    /// The status changed.
    StatusChanged,
    /// Another field changed.
    Updated,
}

impl NotificationKind {
    /// Every kind, in panel order.
    pub const ALL: [Self; 7] = [
        Self::Assigned,
        Self::Unassigned,
        Self::Mentioned,
        Self::Created,
        Self::Commented,
        Self::StatusChanged,
        Self::Updated,
    ];

    /// The kind in words, for the panel and its filter.
    pub fn label(self) -> &'static str {
        match self {
            Self::Assigned => "Assigned to you",
            Self::Unassigned => "Unassigned from you",
            Self::Mentioned => "Mentioned you",
            Self::Created => "Created",
            Self::Commented => "Commented",
            Self::StatusChanged => "Status changed",
            Self::Updated => "Updated",
        }
    }
}

/// Activity by someone else on an issue the signed-in user is involved in: one per issue,
/// gathering every change since it was last read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueNotification {
    pub issue_key: IssueKey,
    pub summary: String,
    /// What happened, without duplicates.
    pub kinds: std::collections::BTreeSet<NotificationKind>,
    /// Who made the latest change, when Jira names them.
    pub actor_account_id: Option<UserAccountId>,
    pub actor_name: Option<String>,
    /// A short description of the latest change, such as the new status. Never comment text.
    pub detail: Option<String>,
    /// When the latest change was made, by Jira's clock.
    pub changed_at: DateTime<Utc>,
    /// When the user read it; `None` while unread.
    pub read_at: Option<DateTime<Utc>>,
    /// Whether the issue had been read before this activity, so it shows as updated.
    pub updated_since_read: bool,
    /// What brought the issue in: "For you", and the saved views and favourite projects that
    /// matched it. One notification is kept however many sources match (#149).
    #[serde(default = "for_you_only")]
    pub sources: BTreeSet<NotificationSource>,
}

impl IssueNotification {
    pub fn is_unread(&self) -> bool {
        self.read_at.is_none()
    }

    /// The section the panel shows it under: the first of its sources, "For you" when it has
    /// none.
    pub fn section(&self) -> NotificationSource {
        self.sources
            .first()
            .cloned()
            .unwrap_or(NotificationSource::ForYou)
    }
}

/// Where a notification comes from. The order is the panel's: "For you", then favourite
/// projects by key, then saved views by id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NotificationSource {
    /// Issues the signed-in user is involved in; always on.
    ForYou,
    /// A favourite project.
    Project(ProjectKey),
    /// A saved view.
    SavedView(SavedViewId),
}

/// The sources of a notification stored before sources existed: "For you" only.
pub fn for_you_only() -> BTreeSet<NotificationSource> {
    BTreeSet::from([NotificationSource::ForYou])
}

/// A saved view or favourite project that raises notifications, and whether it also raises
/// desktop alerts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnabledSource {
    /// The saved view or favourite project; never "For you", which is always on.
    pub source: NotificationSource,
    /// Whether what this source finds raises desktop alerts; off until the user turns it on.
    pub desktop_alerts: bool,
}

/// No more than [`NotificationSources::MAX_ENABLED`] sources can be turned on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceCapReached;

/// The sources, besides "For you", that raise notifications (#149). Every source is off until
/// the user turns it on, and its desktop alerts are off until they turn those on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSources {
    pub enabled: Vec<EnabledSource>,
}

impl NotificationSources {
    /// How many sources can be on at once, to bound the requests each check sends.
    pub const MAX_ENABLED: usize = 10;

    fn find(&self, source: &NotificationSource) -> Option<&EnabledSource> {
        self.enabled.iter().find(|e| &e.source == source)
    }

    /// Whether `source` is on. "For you" is never stored, so it reads as off here.
    pub fn is_enabled(&self, source: &NotificationSource) -> bool {
        self.find(source).is_some()
    }

    /// Whether `source` is on and raises desktop alerts.
    pub fn alerts_on(&self, source: &NotificationSource) -> bool {
        self.find(source).is_some_and(|e| e.desktop_alerts)
    }

    /// Turns `source` on with desktop alerts off. Does nothing if it is on already, and for
    /// "For you", which is always on and never stored.
    pub fn enable(&mut self, source: NotificationSource) -> Result<(), SourceCapReached> {
        if source == NotificationSource::ForYou || self.is_enabled(&source) {
            return Ok(());
        }
        if self.enabled.len() >= Self::MAX_ENABLED {
            return Err(SourceCapReached);
        }
        self.enabled.push(EnabledSource {
            source,
            desktop_alerts: false,
        });
        Ok(())
    }

    /// Turns `source` off, with its desktop alerts; does nothing if it is off already.
    pub fn disable(&mut self, source: &NotificationSource) {
        self.enabled.retain(|e| &e.source != source);
    }

    /// Sets the desktop alerts of `source`; does nothing unless it is on.
    pub fn set_alerts(&mut self, source: &NotificationSource, on: bool) {
        if let Some(e) = self.enabled.iter_mut().find(|e| &e.source == source) {
            e.desktop_alerts = on;
        }
    }
}

/// How far the notification checks of one tenant have got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationCheckpoint {
    /// When the last complete check started, by this device's clock; it sizes the next
    /// search window.
    pub checked_at: DateTime<Utc>,
    /// The newest change seen by a complete check, by Jira's clock; older activity has been
    /// handled.
    pub seen_through: DateTime<Utc>,
}

/// The Settings › Layout options for the resizable panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutSettings {
    /// Whether the projects sidebar is one width on every screen or its own width on each.
    pub sidebar_width: SidebarWidth,
    /// Whether pane widths are kept between sessions; when off, every start uses the defaults.
    pub remember_pane_widths: bool,
    /// Whether a pane dragged past its minimum width collapses rather than stopping there.
    pub collapse_past_minimum: bool,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            sidebar_width: SidebarWidth::SameOnEveryScreen,
            remember_pane_widths: true,
            collapse_past_minimum: false,
        }
    }
}

/// Whether the projects sidebar shares one width across the screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SidebarWidth {
    #[default]
    SameOnEveryScreen,
    PerScreen,
}

/// The widths of the resizable panes, in pixels, as the user last left them. The pane between
/// them on each screen takes whatever width is left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneWidths {
    /// The projects sidebar, when it is the same width on every screen. A collapsed pane is
    /// stored as 0.
    pub sidebar: u32,
    /// The issue panel (tabs and inspector) on the Issues screen.
    pub issue_panel: u32,
    /// The Release Detail pane on the Releases screen.
    pub release_detail: u32,
    /// The tree on the Hierarchy screen.
    pub hierarchy_tree: u32,
    /// The projects sidebar on the Issues screen, when each screen has its own sidebar width.
    pub sidebar_issues: u32,
    /// The projects sidebar on the Releases screen, when each screen has its own width.
    pub sidebar_releases: u32,
    /// The projects sidebar on the Hierarchy screen, when each screen has its own width.
    pub sidebar_hierarchy: u32,
}

impl Default for PaneWidths {
    fn default() -> Self {
        Self {
            sidebar: 232,
            issue_panel: 560,
            release_detail: 520,
            hierarchy_tree: 380,
            sidebar_issues: 232,
            sidebar_releases: 232,
            sidebar_hierarchy: 232,
        }
    }
}

/// The widths of the issue list's resizable columns, in pixels, as the user last left them
/// (#4). The summary takes whatever width is left; the type, priority and assignee icons keep
/// fixed widths. A hidden column is stored as 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnWidths {
    pub key: u32,
    pub status: u32,
    pub updated: u32,
}

impl Default for ColumnWidths {
    fn default() -> Self {
        Self {
            key: 74,
            status: 104,
            updated: 44,
        }
    }
}

impl Default for WorkspacePreferences {
    fn default() -> Self {
        Self {
            density: ListDensity::Compact,
            zebra_stripes: ZebraStripes::default(),
            highlights: HighlightSettings::default(),
            animate_activity_light: true,
            status_desktop_alerts: false,
            theme: ThemePreference::Dark,
            sidebar_collapsed: false,
            open_tab_keys: Vec::new(),
            active_tab_key: None,
            pinned_tab_keys: Vec::new(),
            selected_project_key: None,
            pane_widths: PaneWidths::default(),
            layout: LayoutSettings::default(),
            notifications: NotificationSettings::default(),
            notification_sources: NotificationSources::default(),
            last_view: None,
            list_sort: ListSortSettings::default(),
            list_sorts: RememberedListSorts::default(),
            column_widths: ColumnWidths::default(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_custom_field_ids_may_be_patched_as_custom_fields() {
        let patch_with = |key: &str| IssuePatch {
            custom_fields: BTreeMap::from([
                ("customfield_10020".to_owned(), serde_json::json!(5)),
                (key.to_owned(), serde_json::json!("x")),
            ]),
            ..Default::default()
        };
        assert!(
            patch_with("customfield_10021")
                .check_custom_field_keys()
                .is_ok()
        );
        for rejected in [
            "summary",
            "assignee",
            "status",
            "description",
            "customfield_",
            "customfield_10x",
            "Customfield_10021",
            "customfield_10021 ",
            "",
        ] {
            match patch_with(rejected).check_custom_field_keys() {
                Err(crate::JiraError::Validation { field_errors, .. }) => {
                    assert_eq!(field_errors.keys().collect::<Vec<_>>(), vec![rejected]);
                }
                other => panic!("{rejected:?} must be refused, got {other:?}"),
            }
        }
    }

    fn sample_issue() -> Issue {
        let at = DateTime::parse_from_rfc3339("2026-01-15T09:30:00Z")
            .expect("timestamp")
            .with_timezone(&Utc);
        Issue {
            site_id: SiteId::new("site-1"),
            id: IssueId::new("10001"),
            key: IssueKey::new("ARCH-124"),
            project_id: ProjectId::new("10000"),
            project_key: ProjectKey::new("ARCH"),
            summary: "Outbox relay design".into(),
            description_adf: Some(serde_json::json!({"type": "doc", "version": 1, "content": []})),
            status: Status {
                id: StatusId::new("3"),
                name: "In Progress".into(),
                category: StatusCategory::InProgress,
            },
            issue_type: IssueType {
                id: "10001".into(),
                name: "Story".into(),
                subtask: false,
                hierarchy_level: Some(0),
            },
            priority: Some(Priority {
                id: "2".into(),
                name: "High".into(),
                icon_url: None,
            }),
            assignee: None,
            reporter: None,
            labels: vec!["backend".into()],
            fix_versions: vec!["1.0".into()],
            parent_key: None,
            due_date: None,
            created_at: at,
            updated_at: at,
            fetched_at: at,
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
        }
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
    }

    fn version(
        released: bool,
        archived: bool,
        overdue: bool,
        release: Option<NaiveDate>,
    ) -> ProjectVersion {
        ProjectVersion {
            id: "10100".into(),
            project_key: ProjectKey::new("ARCH"),
            name: "1.0".into(),
            description: None,
            archived,
            released,
            start_date: None,
            release_date: release,
            overdue,
        }
    }

    #[test]
    fn account_site_tenant_key_uses_account_and_site_ids() {
        let site = AccountSite {
            account_id: AccountId::new("acc-1"),
            site_id: SiteId::new("site-1"),
            display_name: "Example".into(),
            base_url: "https://example.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::Demo,
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        };
        assert_eq!(site.tenant_key(), TenantKey::new("acc-1", "site-1"));
    }

    #[test]
    fn cache_defaults_match_policy() {
        // Until the cache is encrypted (#35), new sites keep no issue content on disk (#16).
        assert_eq!(CachePolicy::default(), CachePolicy::MetadataOnly);
        let cfg = CacheConfig::default();
        assert_eq!(cfg.policy, CachePolicy::MetadataOnly);
        assert!(cfg.allow_offline_reads);
        assert_eq!(cfg.max_age_hours, 72);
        assert_eq!(cfg.active_refresh_secs, 60);
        assert_eq!(cfg.background_sync_secs, 300);
    }

    #[test]
    fn status_category_maps_jira_keys_case_insensitively() {
        assert_eq!(StatusCategory::from_jira_key("new"), StatusCategory::ToDo);
        assert_eq!(StatusCategory::from_jira_key("To Do"), StatusCategory::ToDo);
        assert_eq!(
            StatusCategory::from_jira_key("INDETERMINATE"),
            StatusCategory::InProgress
        );
        assert_eq!(StatusCategory::from_jira_key("Done"), StatusCategory::Done);
        assert_eq!(
            StatusCategory::from_jira_key("complete"),
            StatusCategory::Done
        );
        assert_eq!(StatusCategory::from_jira_key(""), StatusCategory::Unknown);
        assert_eq!(
            StatusCategory::from_jira_key("undefined"),
            StatusCategory::Unknown
        );
        assert_eq!(StatusCategory::Unknown.label(), "Other");
        assert_eq!(StatusCategory::InProgress.label(), "In Progress");
    }

    #[test]
    fn an_issue_link_tolerates_trailing_slashes() {
        let issue = sample_issue();
        assert_eq!(
            issue_link(&issue, "https://example.atlassian.net/")
                .ok()
                .as_deref(),
            Some("https://example.atlassian.net/browse/ARCH-124")
        );
        assert_eq!(
            issue_link(&issue, "https://example.atlassian.net")
                .ok()
                .as_deref(),
            Some("https://example.atlassian.net/browse/ARCH-124")
        );
    }

    /// The address of `issue`'s page, as Open in Jira and Copy link build it.
    fn issue_link(issue: &Issue, base: &str) -> Result<String, JiraError> {
        crate::JiraPage::Issue(issue.key.clone()).url(base)
    }

    /// The path segments of `link`, decoded, after checking it carries no user info, query or
    /// fragment.
    fn bare_link_segments(link: &str) -> Vec<String> {
        let parsed = url::Url::parse(link).expect("a valid URL");
        assert_eq!(parsed.username(), "", "{link}");
        assert_eq!(parsed.password(), None, "{link}");
        assert_eq!(parsed.query(), None, "{link}");
        assert_eq!(parsed.fragment(), None, "{link}");
        assert!(!link.contains('@'), "{link}");
        parsed
            .path_segments()
            .expect("a hierarchical URL")
            .map(percent_decoded)
            .collect()
    }

    /// `segment` with its `%XX` escapes decoded.
    fn percent_decoded(segment: &str) -> String {
        let bytes = segment.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("two hex digits");
                out.push(u8::from_str_radix(hex, 16).expect("a hex escape"));
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).expect("UTF-8")
    }

    #[test]
    fn an_issue_link_encodes_its_key_and_drops_user_info_query_and_fragment() {
        let mut issue = sample_issue();
        issue.key = IssueKey::new("AR CH/1?x=1#top%");
        let link = issue_link(
            &issue,
            "https://dev:secret@example.atlassian.net/?next=/evil#frag",
        )
        .expect("a link");

        assert!(link.starts_with("https://example.atlassian.net/"), "{link}");
        assert_eq!(
            bare_link_segments(&link),
            vec!["browse", "AR CH/1?x=1#top%"]
        );
    }

    #[test]
    fn an_issue_link_keeps_the_site_path() {
        let issue = sample_issue();
        let link = issue_link(&issue, "https://example.com/jira/").expect("a link");
        assert_eq!(
            bare_link_segments(&link),
            vec!["jira", "browse", "ARCH-124"]
        );
    }

    #[test]
    fn a_link_is_refused_for_a_non_web_site_address_or_a_dot_segment_key() {
        let mut issue = sample_issue();
        for base in ["javascript:alert(1)", "file:///etc", "not a url", ""] {
            assert!(issue_link(&issue, base).is_err(), "{base}");
        }
        for key in ["", ".", ".."] {
            issue.key = IssueKey::new(key);
            assert!(
                issue_link(&issue, "https://example.atlassian.net").is_err(),
                "{key:?}"
            );
        }
    }

    #[test]
    fn issue_deserialises_without_fix_versions_field() {
        let mut value = serde_json::to_value(sample_issue()).expect("serialise");
        value
            .as_object_mut()
            .expect("object")
            .remove("fix_versions");
        let issue: Issue = serde_json::from_value(value).expect("deserialise");
        assert!(issue.fix_versions.is_empty());
    }

    #[test]
    fn default_issue_patch_is_empty_with_no_changed_fields() {
        let patch = IssuePatch::default();
        assert!(patch.is_empty());
        assert!(patch.changed_fields().is_empty());
    }

    #[test]
    fn issue_patch_changed_fields_lists_every_set_field() {
        let mut patch = IssuePatch {
            summary: Some("New".into()),
            description_adf: Some(serde_json::json!({"type": "doc"})),
            priority_name: Some("Low".into()),
            labels: Some(Vec::new()),
            assignee_account_id: Some(None),
            custom_fields: BTreeMap::new(),
        };
        patch
            .custom_fields
            .insert("customfield_10010".into(), serde_json::json!(5));
        assert!(!patch.is_empty());
        assert_eq!(
            patch.changed_fields(),
            vec![
                "summary",
                "description",
                "priority",
                "labels",
                "assignee",
                "customfield_10010"
            ]
        );
    }

    #[test]
    fn issue_patch_unassign_is_a_change() {
        let patch = IssuePatch {
            assignee_account_id: Some(None),
            ..IssuePatch::default()
        };
        assert!(!patch.is_empty());
        assert_eq!(patch.changed_fields(), vec!["assignee"]);
    }

    #[test]
    fn issue_patch_diff_of_unchanged_values_is_empty() {
        let issue = sample_issue();
        let patch = IssuePatch::diff(
            &issue,
            &issue.summary,
            Some("High"),
            &issue.labels,
            issue.description_adf.clone(),
        );
        assert!(patch.is_empty(), "unexpected patch: {patch:?}");
    }

    #[test]
    fn issue_patch_diff_contains_only_changed_fields() {
        let issue = sample_issue();
        let new_desc = serde_json::json!({"type": "doc", "version": 1, "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Edited"}]}
        ]});
        let patch = IssuePatch::diff(
            &issue,
            "Outbox relay design v2",
            Some("High"),
            &issue.labels,
            Some(new_desc.clone()),
        );
        assert_eq!(patch.summary.as_deref(), Some("Outbox relay design v2"));
        assert_eq!(patch.description_adf, Some(new_desc));
        assert!(patch.priority_name.is_none());
        assert!(patch.labels.is_none());
        assert_eq!(patch.changed_fields(), vec!["summary", "description"]);
    }

    #[test]
    fn issue_patch_diff_detects_priority_and_label_changes() {
        let issue = sample_issue();
        let labels = vec!["backend".to_owned(), "urgent".to_owned()];
        let patch = IssuePatch::diff(
            &issue,
            &issue.summary,
            Some("Low"),
            &labels,
            issue.description_adf.clone(),
        );
        assert_eq!(patch.priority_name.as_deref(), Some("Low"));
        assert_eq!(patch.labels, Some(labels));
    }

    #[test]
    fn issue_patch_diff_does_not_express_clearing_priority_or_description() {
        // Current contract: `diff` can only set values, it never emits a clear.
        let issue = sample_issue();
        let patch = IssuePatch::diff(&issue, &issue.summary, None, &issue.labels, None);
        assert!(patch.is_empty());
    }

    #[test]
    fn transition_required_fields_filters_optional_fields() {
        let field = |key: &str, required: bool| FieldMeta {
            key: key.into(),
            name: key.into(),
            required,
            schema_type: None,
            allowed_values: Vec::new(),
            allowed_options: Vec::new(),
            schema_system: None,
            schema_custom: None,
        };
        let mut fields = BTreeMap::new();
        fields.insert("resolution".into(), field("resolution", true));
        fields.insert("comment".into(), field("comment", false));
        let transition = Transition {
            id: TransitionId::new("31"),
            name: "Done".into(),
            to_status: Status {
                id: StatusId::new("10002"),
                name: "Done".into(),
                category: StatusCategory::Done,
            },
            has_screen: true,
            fields,
        };
        let required: Vec<&str> = transition
            .required_fields()
            .iter()
            .map(|f| f.key.as_str())
            .collect();
        assert_eq!(required, vec!["resolution"]);
    }

    #[test]
    fn issue_query_for_jql_uses_first_page_defaults() {
        let q = IssueQuery::for_jql("project = \"ARCH\"");
        assert_eq!(q.jql, "project = \"ARCH\"");
        assert!(q.next_page_token.is_none());
        assert_eq!(q.max_results, 50);
        assert!(q.reconcile_issues.is_empty());
        for f in [
            "summary",
            "description",
            "status",
            "updated",
            "comment",
            "fixVersions",
        ] {
            assert!(q.fields.iter().any(|x| x == f), "missing field {f}");
        }
    }

    #[test]
    fn page_request_default_is_first_page_of_fifty() {
        let p = PageRequest::default();
        assert_eq!(p.start_at, 0);
        assert_eq!(p.max_results, 50);
        assert!(p.cursor.is_none());
        assert!(p.query.is_none());
    }

    #[test]
    fn version_state_precedence_archived_released_overdue() {
        let today = date(2026, 6, 1);
        let past = Some(date(2026, 5, 1));
        assert_eq!(
            version(true, true, true, past).state(today),
            VersionState::Archived
        );
        assert_eq!(
            version(true, false, true, past).state(today),
            VersionState::Released
        );
        assert_eq!(
            version(false, false, true, None).state(today),
            VersionState::Overdue
        );
        assert_eq!(
            version(false, false, false, past).state(today),
            VersionState::Overdue
        );
        assert_eq!(
            version(false, false, false, Some(today)).state(today),
            VersionState::Unreleased
        );
        assert_eq!(
            version(false, false, false, None).state(today),
            VersionState::Unreleased
        );
    }

    #[test]
    fn version_timing_label_boundaries() {
        let today = date(2026, 6, 10);
        let label = |rd: Option<NaiveDate>| version(false, false, false, rd).timing_label(today);
        assert_eq!(label(Some(date(2026, 6, 15))), "in 5 days");
        assert_eq!(label(Some(date(2026, 6, 12))), "in 2 days");
        assert_eq!(label(Some(date(2026, 6, 11))), "tomorrow");
        assert_eq!(label(Some(today)), "today");
        assert_eq!(label(Some(date(2026, 6, 9))), "1 day overdue");
        assert_eq!(label(Some(date(2026, 6, 1))), "9 days overdue");
        assert_eq!(label(None), "no release date");
        assert_eq!(
            version(true, false, false, Some(date(2026, 6, 1))).timing_label(today),
            "released"
        );
        assert_eq!(
            version(false, true, false, None).timing_label(today),
            "released"
        );
    }

    #[test]
    fn version_browser_url_tolerates_trailing_slashes() {
        let v = version(false, false, false, None);
        assert_eq!(
            v.browser_url("https://example.atlassian.net//")
                .ok()
                .as_deref(),
            Some("https://example.atlassian.net/projects/ARCH/versions/10100")
        );
    }

    #[test]
    fn a_version_link_encodes_its_segments_and_drops_user_info() {
        let mut v = version(false, false, false, None);
        v.project_key = ProjectKey::new("AR/CH");
        v.id = "10 100?".into();
        let link = v
            .browser_url("https://dev:secret@example.atlassian.net")
            .expect("a link");
        assert_eq!(
            bare_link_segments(&link),
            vec!["projects", "AR/CH", "versions", "10 100?"]
        );
    }

    #[test]
    fn search_field_kind_round_trips_and_defaults_unknown_to_description() {
        for kind in [
            SearchFieldKind::Key,
            SearchFieldKind::Summary,
            SearchFieldKind::Description,
            SearchFieldKind::Comment,
        ] {
            assert_eq!(SearchFieldKind::parse(kind.as_str()), kind);
        }
        assert_eq!(
            SearchFieldKind::parse("worklog"),
            SearchFieldKind::Description
        );
        assert_eq!(SearchFieldKind::parse("KEY"), SearchFieldKind::Description);
    }

    #[test]
    fn workspace_preferences_default() {
        let prefs = WorkspacePreferences::default();
        assert_eq!(prefs.density, ListDensity::Compact);
        assert_eq!(prefs.theme, ThemePreference::Dark);
        assert!(!prefs.sidebar_collapsed);
        assert!(prefs.open_tab_keys.is_empty());
        assert!(prefs.active_tab_key.is_none());
        assert!(prefs.selected_project_key.is_none());
    }

    /// Lists are striped subtly unless the user chose otherwise, also after an update from a
    /// version without the setting (#34).
    #[test]
    fn preferences_saved_without_zebra_stripes_load_as_subtle() {
        let prefs: WorkspacePreferences =
            serde_json::from_str(r#"{"density":"Comfortable"}"#).expect("old preferences");
        assert_eq!(prefs.zebra_stripes, ZebraStripes::Subtle);
        assert_eq!(
            WorkspacePreferences::default().zebra_stripes,
            ZebraStripes::Subtle
        );
    }

    /// Pane widths start at the layout's long-standing defaults (#21).
    #[test]
    fn pane_widths_default_to_the_original_layout() {
        let widths = WorkspacePreferences::default().pane_widths;
        assert_eq!(
            widths,
            PaneWidths {
                sidebar: 232,
                issue_panel: 560,
                release_detail: 520,
                hierarchy_tree: 380,
                sidebar_issues: 232,
                sidebar_releases: 232,
                sidebar_hierarchy: 232,
            }
        );
    }

    /// Preferences saved before pane widths existed still load, with the default widths, and
    /// stored widths survive a round trip.
    #[test]
    fn preferences_saved_without_pane_widths_still_load() {
        let old = r#"{"density":"Comfortable","theme":"Light","sidebar_collapsed":true,
            "open_tab_keys":["ARCH-1"],"active_tab_key":"ARCH-1","selected_project_key":"ARCH"}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(old).expect("old preferences");
        assert_eq!(prefs.density, ListDensity::Comfortable);
        assert!(prefs.sidebar_collapsed);
        assert_eq!(prefs.pane_widths, PaneWidths::default());

        let partial = r#"{"pane_widths":{"issue_panel":700}}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(partial).expect("partial");
        assert_eq!(prefs.pane_widths.issue_panel, 700);
        assert_eq!(prefs.pane_widths.sidebar, 232);
        assert_eq!(prefs.theme, ThemePreference::Dark);

        let mut stored = WorkspacePreferences::default();
        stored.pane_widths.hierarchy_tree = 450;
        let json = serde_json::to_string(&stored).expect("serialise");
        let back: WorkspacePreferences = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, stored);
    }

    /// The last view is kept in the preferences, as each kind round-trips, and preferences
    /// saved before it existed load with none (#6).
    #[test]
    fn the_last_view_round_trips_and_older_preferences_load_without_one() {
        let old = r#"{"density":"Comfortable","theme":"Light","selected_project_key":"ARCH"}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(old).expect("old preferences");
        assert_eq!(prefs.last_view, None);
        assert_eq!(prefs.selected_project_key, Some(ProjectKey::new("ARCH")));

        for view in [
            LastView::Project {
                key: ProjectKey::new("PLAT"),
                screen: ProjectScreen::InProgress,
            },
            LastView::Project {
                key: ProjectKey::new("ARCH"),
                screen: ProjectScreen::Hierarchy,
            },
            LastView::MyWork,
            LastView::SavedView {
                id: SavedViewId::new("sv-1"),
            },
        ] {
            let stored = WorkspacePreferences {
                last_view: Some(view),
                ..WorkspacePreferences::default()
            };
            let json = serde_json::to_string(&stored).expect("serialise");
            let back: WorkspacePreferences = serde_json::from_str(&json).expect("deserialise");
            assert_eq!(back, stored);
        }
    }

    /// The Settings › Issue list options default to remembering each view's sort and to
    /// replacing a query's ORDER BY. Preferences saved before them load with those defaults
    /// and no remembered sorts, and remembered sorts round-trip through JSON (#4).
    #[test]
    fn list_sort_settings_default_and_load_from_older_preferences() {
        let defaults = ListSortSettings::default();
        assert_eq!(defaults.remember, RememberListSort::PerView);
        assert_eq!(defaults.query_lists, QueryListSort::ReplaceOrder);

        let old = r#"{"density":"Comfortable","theme":"Light"}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(old).expect("old preferences");
        assert_eq!(prefs.list_sort, ListSortSettings::default());
        assert_eq!(prefs.list_sorts, RememberedListSorts::default());

        let partial = r#"{"list_sort":{"query_lists":"KeepOwnOrder"}}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(partial).expect("partial");
        assert_eq!(prefs.list_sort.query_lists, QueryListSort::KeepOwnOrder);
        assert_eq!(prefs.list_sort.remember, RememberListSort::PerView);

        let stored = WorkspacePreferences {
            list_sort: ListSortSettings {
                remember: RememberListSort::OneForAllLists,
                query_lists: QueryListSort::KeepOwnOrder,
            },
            list_sorts: RememberedListSorts {
                all_lists: Some((SortField::Status, SortDirection::Asc)),
                by_view: BTreeMap::from([
                    (
                        "project:ARCH".to_owned(),
                        (SortField::Key, SortDirection::Desc),
                    ),
                    (
                        "saved:sv-1".to_owned(),
                        (SortField::Assignee, SortDirection::Asc),
                    ),
                ]),
            },
            ..WorkspacePreferences::default()
        };
        let json = serde_json::to_string(&stored).expect("serialise");
        let back: WorkspacePreferences = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, stored);
    }

    /// The Settings › Layout options default to a shared sidebar width, widths remembered
    /// between sessions and panes that stop at their minimum. Preferences saved before the
    /// options existed load with those defaults, and each screen's own sidebar width starts at
    /// the shared default.
    #[test]
    fn layout_settings_default_and_load_from_older_preferences() {
        let defaults = LayoutSettings::default();
        assert_eq!(defaults.sidebar_width, SidebarWidth::SameOnEveryScreen);
        assert!(defaults.remember_pane_widths);
        assert!(!defaults.collapse_past_minimum);

        let old = r#"{"pane_widths":{"sidebar":300,"issue_panel":700}}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(old).expect("old preferences");
        assert_eq!(prefs.layout, LayoutSettings::default());
        assert_eq!(prefs.pane_widths.sidebar, 300);
        for width in [
            prefs.pane_widths.sidebar_issues,
            prefs.pane_widths.sidebar_releases,
            prefs.pane_widths.sidebar_hierarchy,
        ] {
            assert_eq!(width, 232);
        }

        let partial = r#"{"layout":{"collapse_past_minimum":true}}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(partial).expect("partial");
        assert!(prefs.layout.collapse_past_minimum);
        assert!(prefs.layout.remember_pane_widths);

        let mut stored = WorkspacePreferences {
            layout: LayoutSettings {
                sidebar_width: SidebarWidth::PerScreen,
                remember_pane_widths: false,
                collapse_past_minimum: true,
            },
            ..WorkspacePreferences::default()
        };
        stored.pane_widths.sidebar_releases = 400;
        let json = serde_json::to_string(&stored).expect("serialise");
        let back: WorkspacePreferences = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, stored);
    }

    /// The issue list's columns start at the widths they had before they could be resized, and
    /// preferences saved before then load with those widths (#4).
    #[test]
    fn column_widths_default_and_load_from_older_preferences() {
        let defaults = ColumnWidths::default();
        assert_eq!(
            (defaults.key, defaults.status, defaults.updated),
            (74, 104, 44)
        );

        let old = r#"{"pane_widths":{"sidebar":300}}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(old).expect("old preferences");
        assert_eq!(prefs.column_widths, ColumnWidths::default());

        let partial = r#"{"column_widths":{"status":0}}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(partial).expect("partial");
        assert_eq!(prefs.column_widths.status, 0);
        assert_eq!(prefs.column_widths.key, 74);

        let stored = WorkspacePreferences {
            column_widths: ColumnWidths {
                key: 120,
                status: 0,
                updated: 60,
            },
            ..WorkspacePreferences::default()
        };
        let json = serde_json::to_string(&stored).expect("serialise");
        let back: WorkspacePreferences = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, stored);
    }

    fn create_field(key: &str, required: bool) -> FieldMeta {
        FieldMeta {
            key: key.into(),
            name: key.to_uppercase(),
            required,
            schema_type: Some("string".into()),
            allowed_values: Vec::new(),
            allowed_options: Vec::new(),
            schema_system: None,
            schema_custom: None,
        }
    }

    fn create_request() -> CreateIssueRequest {
        CreateIssueRequest {
            project_key: ProjectKey::new("ARCH"),
            issue_type_name: "Bug".into(),
            issue_type_id: Some("10004".into()),
            parent_key: None,
            summary: "Login fails".into(),
            description_adf: None,
            priority_name: None,
            labels: Vec::new(),
            fields: BTreeMap::new(),
        }
    }

    /// A new issue may set only fields the issue type's create screen lists, and not the
    /// fields the request carries itself, so `fields` cannot slip past their checks (#107).
    #[test]
    fn a_new_issue_sets_only_fields_its_type_offers() {
        let screen = [
            create_field("project", true),
            create_field("issuetype", true),
            create_field("summary", true),
            create_field("customfield_10010", false),
        ];
        let mut request = create_request();
        request
            .fields
            .insert("customfield_10010".into(), serde_json::json!("ok"));
        assert!(request.check_fields(&screen).is_ok());

        request
            .fields
            .insert("customfield_99999".into(), serde_json::json!("x"));
        request
            .fields
            .insert("summary".into(), serde_json::json!("sneaked in"));
        let Err(JiraError::Validation { field_errors, .. }) = request.check_fields(&screen) else {
            panic!("unknown fields are refused");
        };
        assert_eq!(
            field_errors.keys().collect::<Vec<_>>(),
            ["customfield_99999", "summary"]
        );
    }

    /// Every field the create screen requires must be filled in, each reported by name;
    /// the project and issue type are always sent.
    #[test]
    fn a_new_issue_fills_in_every_required_field() {
        let screen = [
            create_field("project", true),
            create_field("issuetype", true),
            create_field("summary", true),
            create_field("description", true),
            create_field("priority", true),
            create_field("labels", true),
            create_field("customfield_10010", true),
        ];
        let mut request = create_request();
        request.summary = "  ".into();
        let Err(JiraError::Validation { field_errors, .. }) = request.check_fields(&screen) else {
            panic!("missing required fields are refused");
        };
        assert_eq!(
            field_errors.keys().collect::<Vec<_>>(),
            [
                "customfield_10010",
                "description",
                "labels",
                "priority",
                "summary"
            ]
        );
        assert_eq!(field_errors["summary"], "SUMMARY is required");

        request.summary = "Login fails".into();
        request.description_adf =
            Some(serde_json::json!({"type": "doc", "version": 1, "content": []}));
        request.priority_name = Some("High".into());
        request.labels = vec!["auth".into()];
        request
            .fields
            .insert("customfield_10010".into(), serde_json::json!({"id": "1"}));
        assert!(request.check_fields(&screen).is_ok());

        request
            .fields
            .insert("customfield_10010".into(), serde_json::json!([]));
        assert!(
            request.check_fields(&screen).is_err(),
            "an empty value is missing"
        );
    }

    /// A sub-task's screen requires its parent, which the request carries itself, so
    /// `fields` may not set it. Drafts kept before parents existed still load.
    #[test]
    fn a_child_issue_carries_its_parent_itself() {
        let screen = [create_field("parent", true)];
        let mut request = create_request();
        let Err(JiraError::Validation { field_errors, .. }) = request.check_fields(&screen) else {
            panic!("a missing parent is refused");
        };
        assert_eq!(field_errors["parent"], "PARENT is required");

        request.parent_key = Some(IssueKey::new("ARCH-1"));
        assert!(request.check_fields(&screen).is_ok());

        request
            .fields
            .insert("parent".into(), serde_json::json!({"key": "ARCH-2"}));
        assert!(request.check_own_field_keys().is_err());

        let old = serde_json::json!({
            "project_key": "ARCH", "issue_type_name": "Task", "summary": "s",
            "description_adf": null, "priority_name": null, "labels": [], "fields": {}
        });
        let old: CreateIssueRequest = serde_json::from_value(old).expect("an earlier draft");
        assert_eq!(old.parent_key, None);
    }

    fn blocks() -> IssueLinkType {
        IssueLinkType {
            id: "10000".into(),
            name: "Blocks".into(),
            inward: "is blocked by".into(),
            outward: "blocks".into(),
        }
    }

    fn listed(type_id: &str, direction: LinkDirection, target: &str) -> IssueLink {
        IssueLink {
            id: "1".into(),
            relation: String::new(),
            target_key: IssueKey::new(target),
            target_summary: String::new(),
            target_status: None,
            link_type_id: Some(type_id.into()),
            direction: Some(direction),
        }
    }

    /// A new link reads with its type's outward or inward wording from the issue it is made
    /// on, and is found among that issue's links as asked, the other way round, or not at
    /// all. A symmetric type reads the same both ways.
    #[test]
    fn a_new_link_is_found_among_its_issues_links() {
        let link = NewIssueLink {
            issue_key: IssueKey::new("ARCH-1"),
            link_type: blocks(),
            direction: LinkDirection::Outward,
            other_key: IssueKey::new("ARCH-2"),
        };
        assert_eq!(link.relation(), "blocks");
        assert_eq!(
            link.found_in(&[listed("10000", LinkDirection::Outward, "ARCH-2")]),
            LinkFound::AsAsked
        );
        assert_eq!(
            link.found_in(&[listed("10000", LinkDirection::Inward, "ARCH-2")]),
            LinkFound::Reversed
        );
        assert_eq!(
            link.found_in(&[
                listed("10000", LinkDirection::Outward, "ARCH-3"),
                listed("10001", LinkDirection::Outward, "ARCH-2"),
            ]),
            LinkFound::Missing
        );

        let relates = NewIssueLink {
            link_type: IssueLinkType {
                id: "10003".into(),
                name: "Relates".into(),
                inward: "relates to".into(),
                outward: "relates to".into(),
            },
            direction: LinkDirection::Inward,
            ..link
        };
        assert_eq!(relates.relation(), "relates to");
        assert_eq!(
            relates.found_in(&[listed("10003", LinkDirection::Outward, "ARCH-2")]),
            LinkFound::AsAsked
        );

        let cached = serde_json::json!({
            "id": "1", "relation": "blocks", "target_key": "ARCH-2",
            "target_summary": "", "target_status": null
        });
        let cached: IssueLink = serde_json::from_value(cached).expect("a link cached earlier");
        assert_eq!((cached.link_type_id, cached.direction), (None, None));
    }

    /// Desktop alerts start unasked, so off; every kind is on, and alerts show the key and
    /// summary. Settings saved before these options existed load with them (#32).
    #[test]
    fn desktop_alerts_start_unasked_with_every_kind_and_the_key_and_summary() {
        let settings = NotificationSettings::default();
        assert_eq!(settings.desktop_alerts, None);
        assert!(!settings.desktop_alerts_on());
        assert_eq!(settings.alert_content, AlertContent::KeyAndSummary);
        assert_eq!(settings.pause, NotificationPause::Off);
        for kind in NotificationKind::ALL {
            assert!(settings.alert_kinds.allows(kind), "{kind:?}");
        }

        let old = r#"{"check_interval_secs":120}"#;
        let loaded: NotificationSettings = serde_json::from_str(old).expect("old settings");
        assert_eq!(loaded.check_interval_secs, 120);
        assert_eq!(loaded.desktop_alerts, None);
        assert!(loaded.badge_app_icon, "the app icon badge is on by default");

        let on = NotificationSettings {
            desktop_alerts: Some(true),
            ..settings
        };
        assert!(on.desktop_alerts_on());
    }

    /// The six kind options cover the seven kinds: "assigned" takes in being unassigned too.
    #[test]
    fn the_assigned_option_covers_unassigned_too() {
        let kinds = AlertKinds {
            assigned: false,
            ..AlertKinds::default()
        };
        assert!(!kinds.allows(NotificationKind::Assigned));
        assert!(!kinds.allows(NotificationKind::Unassigned));
        assert!(kinds.allows(NotificationKind::Mentioned));
        let only_comments = AlertKinds {
            assigned: false,
            mentioned: false,
            commented: true,
            status_changed: false,
            updated: false,
            created: false,
        };
        let allowed: Vec<_> = NotificationKind::ALL
            .into_iter()
            .filter(|k| only_comments.allows(*k))
            .collect();
        assert_eq!(allowed, vec![NotificationKind::Commented]);
    }

    /// A pause holds until its time, or until resumed; a pause whose time has passed is over.
    #[test]
    fn a_pause_holds_until_its_time_or_until_resumed() {
        let now = Utc::now();
        assert!(!NotificationPause::Off.is_paused(now));
        assert!(NotificationPause::UntilResumed.is_paused(now));
        let later = now + chrono::Duration::hours(1);
        assert!(NotificationPause::Until(later).is_paused(now));
        assert!(!NotificationPause::Until(later).is_paused(later));
        assert!(!NotificationPause::Until(now - chrono::Duration::seconds(1)).is_paused(now));
    }

    /// Notifications are checked every 60 seconds by default, never more often than every 30,
    /// and preferences saved before the setting existed load with the default.
    #[test]
    fn notification_checks_default_to_a_minute_and_never_run_more_often_than_every_30s() {
        let settings = NotificationSettings::default();
        assert_eq!(settings.check_interval_secs, 60);
        assert_eq!(
            settings.check_interval(),
            std::time::Duration::from_secs(60)
        );
        let eager = NotificationSettings {
            check_interval_secs: 5,
            ..NotificationSettings::default()
        };
        assert_eq!(eager.check_interval(), std::time::Duration::from_secs(30));

        let old = r#"{"density":"Comfortable"}"#;
        let prefs: WorkspacePreferences = serde_json::from_str(old).expect("old preferences");
        assert_eq!(prefs.notifications, NotificationSettings::default());
    }

    /// Changelog items cached before `from` and `to` were kept still load, without them.
    #[test]
    fn history_items_saved_without_account_ids_still_load() {
        let old = r#"{"field":"assignee","from_string":"Ada","to_string":"Bo"}"#;
        let item: HistoryItem = serde_json::from_str(old).expect("old item");
        assert_eq!((item.from, item.to), (None, None));
    }

    /// Notification kinds sort in the order the panel lists them, and each has a label.
    #[test]
    fn notification_kinds_are_listed_in_a_fixed_order() {
        let mut kinds = std::collections::BTreeSet::new();
        kinds.insert(NotificationKind::Updated);
        kinds.insert(NotificationKind::Mentioned);
        kinds.insert(NotificationKind::Assigned);
        assert_eq!(
            kinds.into_iter().collect::<Vec<_>>(),
            vec![
                NotificationKind::Assigned,
                NotificationKind::Mentioned,
                NotificationKind::Updated
            ]
        );
        assert_eq!(NotificationKind::StatusChanged.label(), "Status changed");
    }

    /// New issues have their own kind, listed after mentions and before comments, and their
    /// own alert option.
    #[test]
    fn created_alerts_follow_their_own_setting() {
        assert_eq!(NotificationKind::Created.label(), "Created");
        assert_eq!(
            NotificationKind::ALL[2..4],
            [NotificationKind::Mentioned, NotificationKind::Created]
        );
        assert!(NotificationKind::Mentioned < NotificationKind::Created);
        assert!(NotificationKind::Created < NotificationKind::Commented);
        assert!(AlertKinds::default().created);
        let off = AlertKinds {
            created: false,
            ..AlertKinds::default()
        };
        assert!(!off.allows(NotificationKind::Created));
        assert!(off.allows(NotificationKind::Assigned));
        let old: AlertKinds = serde_json::from_str(r#"{"assigned":false}"#).expect("old");
        assert!(old.created && !old.assigned);
    }

    fn view_source(id: &str) -> NotificationSource {
        NotificationSource::SavedView(SavedViewId::new(id))
    }

    #[test]
    fn sources_sort_in_panel_order() {
        let mut set = std::collections::BTreeSet::new();
        set.insert(view_source("v1"));
        set.insert(NotificationSource::Project(ProjectKey::new("CORE")));
        set.insert(NotificationSource::ForYou);
        set.insert(NotificationSource::Project(ProjectKey::new("ARCH")));
        let order: Vec<_> = set.into_iter().collect();
        assert_eq!(order[0], NotificationSource::ForYou);
        assert_eq!(
            order[1],
            NotificationSource::Project(ProjectKey::new("ARCH"))
        );
        assert_eq!(order[3], view_source("v1"));
    }

    #[test]
    fn an_eleventh_source_is_refused_and_not_stored() {
        let mut sources = NotificationSources::default();
        for n in 0..NotificationSources::MAX_ENABLED {
            assert_eq!(sources.enable(view_source(&format!("v{n}"))), Ok(()));
        }
        let extra = NotificationSource::Project(ProjectKey::new("ARCH"));
        assert_eq!(sources.enable(extra.clone()), Err(SourceCapReached));
        assert!(!sources.is_enabled(&extra));
        assert_eq!(sources.enabled.len(), 10);
    }

    #[test]
    fn enabling_a_source_twice_changes_nothing_even_at_the_cap() {
        let mut sources = NotificationSources::default();
        for n in 0..NotificationSources::MAX_ENABLED {
            assert_eq!(sources.enable(view_source(&format!("v{n}"))), Ok(()));
        }
        sources.set_alerts(&view_source("v0"), true);
        assert_eq!(sources.enable(view_source("v0")), Ok(()));
        assert!(sources.alerts_on(&view_source("v0")));
        assert_eq!(sources.enabled.len(), 10);
    }

    #[test]
    fn a_source_starts_with_desktop_alerts_off() {
        let mut sources = NotificationSources::default();
        let source = view_source("v1");
        sources.enable(source.clone()).expect("room");
        assert!(sources.is_enabled(&source));
        assert!(!sources.alerts_on(&source));
        sources.set_alerts(&source, true);
        assert!(sources.alerts_on(&source));
        sources.disable(&source);
        assert!(!sources.is_enabled(&source));
        assert!(!sources.alerts_on(&source));
    }

    #[test]
    fn turning_alerts_on_for_a_source_that_is_off_does_nothing() {
        let mut sources = NotificationSources::default();
        let source = view_source("v1");
        sources.set_alerts(&source, true);
        assert!(!sources.is_enabled(&source));
        assert!(sources.enabled.is_empty());
    }

    #[test]
    fn for_you_is_never_stored_as_a_source() {
        let mut sources = NotificationSources::default();
        assert_eq!(sources.enable(NotificationSource::ForYou), Ok(()));
        assert!(sources.enabled.is_empty());
    }

    #[test]
    fn preferences_stored_before_sources_load_with_every_source_off() {
        let prefs: WorkspacePreferences = serde_json::from_str("{}").expect("empty preferences");
        assert!(prefs.notification_sources.enabled.is_empty());
    }

    #[test]
    fn enabled_sources_survive_a_round_trip_through_preferences() {
        let mut prefs = WorkspacePreferences::default();
        prefs
            .notification_sources
            .enable(view_source("v1"))
            .expect("room");
        prefs
            .notification_sources
            .set_alerts(&view_source("v1"), true);
        let json = serde_json::to_string(&prefs).expect("serialise");
        let back: WorkspacePreferences = serde_json::from_str(&json).expect("read back");
        assert_eq!(back.notification_sources, prefs.notification_sources);
    }

    #[test]
    fn a_notification_stored_before_sources_is_for_you() {
        let n = IssueNotification {
            issue_key: IssueKey::new("ARCH-1"),
            summary: "Summary".into(),
            kinds: [NotificationKind::Commented].into_iter().collect(),
            actor_account_id: None,
            actor_name: None,
            detail: None,
            changed_at: Utc::now(),
            read_at: None,
            updated_since_read: false,
            sources: [NotificationSource::Project(ProjectKey::new("ARCH"))]
                .into_iter()
                .collect(),
        };
        assert_eq!(
            n.section(),
            NotificationSource::Project(ProjectKey::new("ARCH"))
        );
        let mut value = serde_json::to_value(&n).expect("serialise");
        value
            .as_object_mut()
            .expect("an object")
            .remove("sources")
            .expect("the field was written");
        let old: IssueNotification = serde_json::from_value(value).expect("an old notification");
        assert_eq!(
            old.sources,
            std::collections::BTreeSet::from([NotificationSource::ForYou])
        );
        assert_eq!(old.section(), NotificationSource::ForYou);
    }

    fn issue_type(name: &str, hierarchy_level: Option<i32>) -> IssueType {
        IssueType {
            id: "10000".into(),
            name: name.into(),
            subtask: false,
            hierarchy_level,
        }
    }

    #[test]
    fn an_issue_type_at_hierarchy_level_one_is_an_epic_whatever_its_name() {
        assert!(issue_type("Épica", Some(1)).is_epic());
        assert!(
            !issue_type("Epic", Some(0)).is_epic(),
            "a standard type named Epic"
        );
        assert!(
            !issue_type("Initiative", Some(2)).is_epic(),
            "above the epic level"
        );
        assert!(!issue_type("Sub-task", Some(-1)).is_epic());
    }

    #[test]
    fn an_issue_type_without_a_hierarchy_level_is_an_epic_by_name() {
        assert!(issue_type("Epic", None).is_epic());
        assert!(issue_type("epic", None).is_epic());
        assert!(!issue_type("Épica", None).is_epic());
    }

    #[test]
    fn an_issue_type_stored_before_hierarchy_levels_still_parses() {
        let stored = r#"{"id":"10000","name":"Epic","subtask":false}"#;
        let parsed: IssueType = serde_json::from_str(stored).expect("old issue type parses");
        assert_eq!(parsed, issue_type("Epic", None));
    }
}
