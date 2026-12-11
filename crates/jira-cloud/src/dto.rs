use chrono::{DateTime, NaiveDate, Utc};
use rusty_jira_domain::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::BTreeMap;

/// Shown for a user Jira returns without a name, as it does for deleted or anonymised accounts.
pub const FORMER_USER: &str = "Former user";

/// The name shown for the signed-in account when Jira gives it neither a name nor an email.
pub const UNNAMED_ACCOUNT: &str = "Unnamed account";

/// Reads a defaulted field, treating an explicit JSON `null` like a missing one.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn null_as_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(true))
}

/// Reads an optional nested record, treating one of an unexpected shape as absent so it
/// cannot fail the record that holds it.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MyselfDto {
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub email_address: Option<String>,
    #[serde(default = "default_true", deserialize_with = "null_as_true")]
    pub active: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub avatar_urls: Option<BTreeMap<String, String>>,
}

fn default_true() -> bool {
    true
}

impl MyselfDto {
    /// The signed-in account. Without an account id there is no account to open a session
    /// for, so that is an error; a missing or blank name falls back to the email, then to
    /// [`UNNAMED_ACCOUNT`] (#145).
    pub fn into_identity(self) -> Result<UserIdentity, JiraError> {
        let account_id = present(self.account_id).ok_or_else(|| {
            JiraError::UnreadableResponse(
                "it does not give the signed-in user's account id".to_owned(),
            )
        })?;
        let display_name = present(self.display_name)
            .or_else(|| present(self.email_address.clone()))
            .unwrap_or_else(|| UNNAMED_ACCOUNT.to_owned());
        Ok(UserIdentity {
            account_id: UserAccountId::new(account_id),
            display_name,
            email_address: self.email_address,
            active: self.active,
            avatar_url: self.avatar_urls.and_then(|m| m.get("48x48").cloned()),
        })
    }
}

/// `text`, unless it is missing or blank.
fn present(text: Option<String>) -> Option<String> {
    text.filter(|t| !t.trim().is_empty())
}

/// `GET /issueLinkType` response.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueLinkTypesDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub issue_link_types: Vec<IssueLinkTypeDto>,
}

#[derive(Debug, Default, Deserialize)]
pub struct IssueLinkTypeDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub inward: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub outward: Option<String>,
}

impl IssueLinkTypeDto {
    /// The link type, unless Jira left out its id or either wording, without which it can
    /// neither be sent nor shown.
    pub fn into_domain(self) -> Option<IssueLinkType> {
        Some(IssueLinkType {
            id: Some(self.id).filter(|id| !id.is_empty())?,
            name: self.name,
            inward: self.inward.filter(|w| !w.is_empty())?,
            outward: self.outward.filter(|w| !w.is_empty())?,
        })
    }
}

/// `GET /mypermissions` response: permission key → the caller's grant.
#[derive(Debug, Default, Deserialize)]
pub struct MyPermissionsDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub permissions: BTreeMap<String, UserPermissionDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPermissionDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub have_permission: Option<bool>,
}

/// A page of `GET /rest/agile/1.0/board`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardsPageDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub values: Vec<BoardDto>,
    pub total: Option<u64>,
    pub is_last: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct BoardDto {
    pub id: Option<u64>,
    pub name: Option<String>,
}

impl BoardDto {
    /// The board, named by its number when Jira gives no name, or `None` without the number,
    /// as its page could not be opened.
    pub fn into_domain(self) -> Option<Board> {
        let id = self.id?;
        Some(Board {
            id,
            name: self
                .name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| format!("Board {id}")),
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSearchDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub values: Vec<ProjectDto>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub start_at: u32,
    pub total: Option<u32>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub is_last: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: String,
    pub key: String,
    pub name: String,
    pub project_type_key: Option<String>,
    pub style: Option<String>,
    pub avatar_urls: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub favourite: bool,
}

impl From<ProjectDto> for Project {
    fn from(dto: ProjectDto) -> Self {
        Self {
            id: ProjectId::new(dto.id),
            key: ProjectKey::new(dto.key),
            name: dto.name,
            project_type_key: dto.project_type_key,
            style: dto.style,
            avatar_url: dto.avatar_urls.and_then(|m| m.get("48x48").cloned()),
            // A listing never sets the app's own favourite.
            is_favourite: false,
            starred_in_jira: dto.favourite,
        }
    }
}

/// Enhanced JQL search response (`POST /rest/api/3/search/jql`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectVersionDto {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub archived: bool,
    #[serde(default, deserialize_with = "null_as_default")]
    pub released: bool,
    pub start_date: Option<String>,
    pub release_date: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub overdue: bool,
}

impl ProjectVersionDto {
    pub fn into_domain(self, project_key: &ProjectKey) -> ProjectVersion {
        let parse_d = |s: Option<String>| {
            s.and_then(|raw| NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d").ok())
        };
        ProjectVersion {
            id: self.id,
            project_key: project_key.clone(),
            name: self.name,
            description: self.description,
            archived: self.archived,
            released: self.released,
            start_date: parse_d(self.start_date),
            release_date: parse_d(self.release_date),
            overdue: self.overdue,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchJqlResponseDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub issues: Vec<IssueDto>,
    pub next_page_token: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub is_last: Option<bool>,
}

/// `POST /issue/bulkfetch` response.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkFetchResponseDto {
    /// Required: the issues left out of this list are taken as ones Jira no longer has or
    /// shows, so an answer without it must not read as an empty list.
    pub issues: Vec<IssueDto>,
    /// Issues Jira could not return for a reason other than not having or showing them. Only
    /// their number is used, so an entry of any shape counts.
    #[serde(default, deserialize_with = "null_as_default")]
    pub issue_errors: Vec<Value>,
}

/// `POST /issue/bulkfetch` response when asked for `updated`, `comment` and the changelog.
#[derive(Debug, Deserialize)]
pub struct IssueActivityResponseDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub issues: Vec<IssueActivityDto>,
}

#[derive(Debug, Deserialize)]
pub struct IssueActivityDto {
    pub id: String,
    pub fields: IssueActivityFieldsDto,
    #[serde(default, deserialize_with = "lenient")]
    pub changelog: Option<RecentChangelogDto>,
}

#[derive(Debug, Deserialize)]
pub struct IssueActivityFieldsDto {
    pub updated: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub comment: Option<CommentsPageDto>,
}

/// An issue's newest changelog entries, as `expand: changelog` gives them.
#[derive(Debug, Deserialize)]
pub struct RecentChangelogDto {
    pub histories: Vec<ChangelogEntryDto>,
    pub total: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDto {
    pub id: String,
    pub key: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub fields: BTreeMap<String, Value>,
}

/// A user as Jira returns it. Every field is optional: deleted or anonymised accounts can come
/// back without a name, and a record is only usable once [`UserDto::into_user_ref`] finds an
/// account id.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDto {
    pub account_id: Option<String>,
    pub display_name: Option<String>,
    pub email_address: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub avatar_urls: Option<BTreeMap<String, String>>,
}

impl UserDto {
    /// The user, or `None` without an account id: a user is identified by it, never by name.
    /// A missing or blank name becomes [`FORMER_USER`].
    pub fn into_user_ref(self) -> Option<UserRef> {
        let account_id = self.account_id.filter(|id| !id.trim().is_empty())?;
        let display_name = self
            .display_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| FORMER_USER.to_owned());
        Some(UserRef {
            account_id: UserAccountId::new(account_id),
            display_name,
            email_address: self.email_address,
            avatar_url: self.avatar_urls.and_then(|m| m.get("48x48").cloned()),
        })
    }
}

/// Maps a page of raw user records, skipping any that cannot be read or have no account id.
/// Returns the users and how many records were skipped.
pub fn map_user_records(records: Vec<Value>) -> (Vec<UserRef>, usize) {
    let received = records.len();
    let users: Vec<UserRef> = records
        .into_iter()
        .filter_map(|record| serde_json::from_value::<UserDto>(record).ok())
        .filter_map(UserDto::into_user_ref)
        .collect();
    let skipped = received - users.len();
    (users, skipped)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionsResponseDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub transitions: Vec<TransitionDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionDto {
    pub id: String,
    pub name: String,
    pub to: StatusDto,
    #[serde(default, deserialize_with = "null_as_default")]
    pub has_screen: bool,
    #[serde(default, deserialize_with = "null_as_default")]
    pub fields: BTreeMap<String, FieldMetaDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusDto {
    pub id: String,
    pub name: String,
    pub status_category: Option<StatusCategoryDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusCategoryDto {
    pub key: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditMetaDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub fields: BTreeMap<String, FieldMetaDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldMetaDto {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub required: bool,
    pub schema: Option<FieldSchemaDto>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub allowed_values: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub struct FieldSchemaDto {
    #[serde(rename = "type")]
    pub field_type: Option<String>,
    pub system: Option<String>,
    pub custom: Option<String>,
}

impl FieldMetaDto {
    pub fn into_domain(self, key: String) -> FieldMeta {
        let label = |v: &Value| {
            v.get("name")
                .or_else(|| v.get("value"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        let allowed_values = self.allowed_values.iter().filter_map(label).collect();
        let allowed_options = self
            .allowed_values
            .iter()
            .filter_map(|v| {
                let id = v.get("id").and_then(Value::as_str)?;
                Some(AllowedValue {
                    id: id.to_owned(),
                    name: label(v)?,
                })
            })
            .collect();
        let (schema_type, schema_system, schema_custom) = match self.schema {
            Some(s) => (s.field_type, s.system, s.custom),
            None => (None, None, None),
        };
        FieldMeta {
            name: self.name.unwrap_or_else(|| key.clone()),
            key,
            required: self.required,
            schema_type,
            allowed_values,
            allowed_options,
            schema_system,
            schema_custom,
        }
    }
}

/// A page of `GET /issue/createmeta/{project}/issuetypes`. Jira names the list `issueTypes`
/// or `createMetaIssueType`, so both are read.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMetaTypesPageDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub issue_types: Vec<CreateMetaTypeDto>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub create_meta_issue_type: Vec<CreateMetaTypeDto>,
    pub total: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMetaTypeDto {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub subtask: bool,
    pub hierarchy_level: Option<i32>,
}

impl CreateMetaTypeDto {
    /// The domain type, or `None` when Jira gave no id to create it by.
    pub fn into_domain(self) -> Option<CreateIssueType> {
        let id = self.id?;
        Some(CreateIssueType {
            name: self.name.unwrap_or_else(|| id.clone()),
            id,
            subtask: self.subtask,
            hierarchy_level: self.hierarchy_level,
        })
    }
}

/// A page of `GET /issue/createmeta/{project}/issuetypes/{id}`. Jira names the list `fields`
/// or `results`, so both are read.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMetaFieldsPageDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub fields: Vec<CreateMetaFieldDto>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub results: Vec<CreateMetaFieldDto>,
    pub total: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMetaFieldDto {
    pub field_id: Option<String>,
    pub key: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub has_default_value: bool,
    #[serde(flatten)]
    pub meta: FieldMetaDto,
}

impl CreateMetaFieldDto {
    /// The domain field, or `None` without an id. A required field Jira fills by default
    /// need not be filled in, so it is not reported as required.
    pub fn into_domain(self) -> Option<FieldMeta> {
        let key = self.field_id.or(self.key)?;
        let mut field = self.meta.into_domain(key);
        field.required &= !self.has_default_value;
        Some(field)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentsPageDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub comments: Vec<CommentDto>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub start_at: u32,
    #[serde(default, deserialize_with = "null_as_default")]
    pub total: u32,
    #[serde(default, deserialize_with = "null_as_default")]
    pub max_results: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentDto {
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub author: Option<UserDto>,
    pub body: Option<Value>,
    pub created: Option<String>,
    pub updated: Option<String>,
    /// The comment's REST link, `…/rest/api/3/issue/{issueId}/comment/{commentId}`: the only
    /// place the comment representation names its issue.
    #[serde(rename = "self", default)]
    pub self_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogPageDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub values: Vec<ChangelogEntryDto>,
    pub is_last: Option<bool>,
    /// How many entries the issue's changelog holds in all.
    pub total: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogEntryDto {
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub author: Option<UserDto>,
    pub created: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub items: Vec<ChangelogItemDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogItemDto {
    pub field: String,
    #[serde(default, deserialize_with = "lenient")]
    pub field_id: Option<String>,
    pub from_string: Option<String>,
    pub to_string: Option<String>,
    /// The old value's ID, such as the previous assignee's account ID.
    #[serde(default, deserialize_with = "lenient")]
    pub from: Option<String>,
    /// The new value's ID, such as the new assignee's account ID.
    #[serde(default, deserialize_with = "lenient")]
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JqlParseResponseDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub queries: Vec<JqlParsedQueryDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JqlParsedQueryDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub errors: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JiraErrorBodyDto {
    #[serde(default, deserialize_with = "null_as_default")]
    pub error_messages: Vec<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub errors: BTreeMap<String, String>,
}

/// System fields read by [`map_issue_dto`]. Keep in step with the mapping below.
pub const MAPPED_ISSUE_FIELDS: &[&str] = &[
    "summary",
    "description",
    "project",
    "status",
    "issuetype",
    "priority",
    "assignee",
    "reporter",
    "labels",
    "fixVersions",
    "parent",
    "duedate",
    "created",
    "updated",
    "comment",
    "issuelinks",
];

/// `fields` value for `GET /issue/{key}`: the mapped system fields plus `*navigable`.
/// Jira has no wildcard for custom fields alone, and the mapping preserves every
/// `customfield_*` (needed for conflict checks on custom-field edits), so navigable
/// fields are included rather than the endpoint's `*all` default.
pub fn issue_detail_fields_param() -> String {
    let mut fields = MAPPED_ISSUE_FIELDS.join(",");
    fields.push_str(",*navigable");
    fields
}

pub fn map_issue_dto(site_id: &SiteId, dto: IssueDto) -> Issue {
    let now = Utc::now();
    let f = &dto.fields;

    let summary = f
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    let description_adf = f
        .get("description")
        .and_then(|v| if v.is_null() { None } else { Some(v.clone()) });

    let project_id = f
        .get("project")
        .and_then(|p| p.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let project_key = f
        .get("project")
        .and_then(|p| p.get("key"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| dto.key.split('-').next().unwrap_or("UNK").to_owned());

    let status = f
        .get("status")
        .and_then(|s| serde_json::from_value::<StatusDto>(s.clone()).ok())
        .map(map_status_dto)
        .unwrap_or(Status {
            id: StatusId::new("unknown"),
            name: "Unknown".into(),
            category: StatusCategory::Unknown,
        });

    let issue_type = f
        .get("issuetype")
        .map(|it| IssueType {
            id: it
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            name: it
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Task")
                .to_owned(),
            subtask: it.get("subtask").and_then(Value::as_bool).unwrap_or(false),
            hierarchy_level: it
                .get("hierarchyLevel")
                .and_then(Value::as_i64)
                .and_then(|level| i32::try_from(level).ok()),
        })
        .unwrap_or(IssueType {
            id: "unknown".into(),
            name: "Task".into(),
            subtask: false,
            hierarchy_level: None,
        });

    let priority = f.get("priority").and_then(|p| {
        if p.is_null() {
            return None;
        }
        Some(Priority {
            id: p
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("0")
                .to_owned(),
            name: p
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Medium")
                .to_owned(),
            icon_url: p
                .get("iconUrl")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        })
    });

    let assignee = f
        .get("assignee")
        .and_then(|v| serde_json::from_value::<UserDto>(v.clone()).ok())
        .and_then(UserDto::into_user_ref);

    let reporter = f
        .get("reporter")
        .and_then(|v| serde_json::from_value::<UserDto>(v.clone()).ok())
        .and_then(UserDto::into_user_ref);

    let labels = f
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let fix_versions = f
        .get("fixVersions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.get("name").and_then(Value::as_str).map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let parent_key = f
        .get("parent")
        .and_then(|p| p.get("key"))
        .and_then(Value::as_str)
        .map(IssueKey::new);

    let due_date = f
        .get("duedate")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let created_at = f
        .get("created")
        .and_then(Value::as_str)
        .and_then(parse_jira_datetime)
        .unwrap_or(UNKNOWN_TIME);
    let updated_at = f
        .get("updated")
        .and_then(Value::as_str)
        .and_then(parse_jira_datetime)
        .unwrap_or(created_at);

    let comment_count = f
        .get("comment")
        .and_then(|c| c.get("total"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;

    let links = parse_issue_links(f.get("issuelinks"));

    // Preserve every customfield_* verbatim without dropping unknown schema types.
    let mut custom_fields = BTreeMap::new();
    for (k, v) in f {
        if k.starts_with("customfield_") && !v.is_null() {
            custom_fields.insert(k.clone(), v.clone());
        }
    }

    Issue {
        site_id: site_id.clone(),
        id: IssueId::new(dto.id),
        key: IssueKey::new(dto.key),
        project_id: ProjectId::new(project_id),
        project_key: ProjectKey::new(project_key),
        summary,
        description_adf,
        status,
        issue_type,
        priority,
        assignee,
        reporter,
        labels,
        fix_versions,
        parent_key,
        due_date,
        created_at,
        updated_at,
        fetched_at: now,
        custom_fields,
        links,
        comment_count,
    }
}

pub fn map_status_dto(dto: StatusDto) -> Status {
    let cat = dto
        .status_category
        .as_ref()
        .map(|s| StatusCategory::from_jira_key(&s.key))
        .unwrap_or(StatusCategory::Unknown);
    Status {
        id: StatusId::new(dto.id),
        name: dto.name,
        category: cat,
    }
}

/// Maps a comment read through `issue/{id_or_key}/comment`.
///
/// The issue id comes from the comment's own link, or from `id_or_key` when that is already
/// a numeric id. Otherwise it is left empty: an issue key is never passed off as an id.
/// A changelog entry from Jira, made at `created_at`.
pub fn map_history_entry(
    e: ChangelogEntryDto,
    created_at: chrono::DateTime<chrono::Utc>,
) -> HistoryEntry {
    HistoryEntry {
        id: e.id,
        author: e.author.and_then(UserDto::into_user_ref),
        created_at,
        items: e
            .items
            .into_iter()
            .map(|i| HistoryItem {
                field: i.field,
                field_id: i.field_id,
                from_string: i.from_string,
                to_string: i.to_string,
                from: i.from,
                to: i.to,
            })
            .collect(),
    }
}

pub fn map_comment_dto(id_or_key: &str, dto: CommentDto) -> Comment {
    let issue_id = dto
        .self_url
        .as_deref()
        .and_then(issue_id_from_comment_link)
        .or_else(|| is_numeric_id(id_or_key).then_some(id_or_key))
        .map(IssueId::new)
        .unwrap_or_else(|| IssueId::new(""));
    let now = Utc::now();
    let created_at = dto
        .created
        .as_deref()
        .and_then(parse_jira_datetime)
        .unwrap_or(UNKNOWN_TIME);
    Comment {
        id: CommentId::new(dto.id),
        issue_id,
        author: dto
            .author
            .and_then(UserDto::into_user_ref)
            .unwrap_or(UserRef {
                account_id: UserAccountId::new("unknown"),
                display_name: "Unknown user".into(),
                email_address: None,
                avatar_url: None,
            }),
        body_adf: dto
            .body
            .unwrap_or_else(|| serde_json::json!({ "version": 1, "type": "doc", "content": [] })),
        created_at,
        updated_at: dto
            .updated
            .as_deref()
            .and_then(parse_jira_datetime)
            .unwrap_or(created_at),
        fetched_at: now,
    }
}

/// Reads the numeric `{issueId}` from a link ending `/issue/{issueId}/comment/{commentId}`.
fn issue_id_from_comment_link(link: &str) -> Option<&str> {
    let path = link.split(['?', '#']).next()?;
    let mut segments = path.rsplit('/');
    let _comment_id = segments.next()?;
    if segments.next()? != "comment" {
        return None;
    }
    let issue_id = segments.next()?;
    if segments.next()? != "issue" {
        return None;
    }
    is_numeric_id(issue_id).then_some(issue_id)
}

fn is_numeric_id(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn parse_issue_links(val: Option<&Value>) -> Vec<IssueLink> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut links = Vec::new();
    for item in arr {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let link_type = item.get("type");
        let link_type_id = link_type
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        // Jira may send the unused side as `null` rather than leaving it out.
        let side = |name: &str| item.get(name).filter(|v| !v.is_null());
        if let Some(outward) = side("outwardIssue") {
            let relation = link_type
                .and_then(|t| t.get("outward"))
                .and_then(Value::as_str)
                .unwrap_or("relates to")
                .to_owned();
            if let Some(target_key) = outward.get("key").and_then(Value::as_str) {
                links.push(IssueLink {
                    id,
                    relation,
                    target_key: IssueKey::new(target_key),
                    link_type_id: link_type_id.clone(),
                    direction: Some(LinkDirection::Outward),
                    target_summary: outward
                        .get("fields")
                        .and_then(|f| f.get("summary"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    target_status: outward
                        .get("fields")
                        .and_then(|f| f.get("status"))
                        .and_then(|s| s.get("name"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                });
            }
        } else if let Some(inward) = side("inwardIssue") {
            let relation = link_type
                .and_then(|t| t.get("inward"))
                .and_then(Value::as_str)
                .unwrap_or("is related to")
                .to_owned();
            if let Some(target_key) = inward.get("key").and_then(Value::as_str) {
                links.push(IssueLink {
                    id,
                    relation,
                    target_key: IssueKey::new(target_key),
                    link_type_id,
                    direction: Some(LinkDirection::Inward),
                    target_summary: inward
                        .get("fields")
                        .and_then(|f| f.get("summary"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    target_status: inward
                        .get("fields")
                        .and_then(|f| f.get("status"))
                        .and_then(|s| s.get("name"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                });
            }
        }
    }
    links
}

/// The time in `raw`, as Jira writes it, or `None` when it cannot be read. Callers keep an
/// unreadable time as [`UNKNOWN_TIME`] rather than taking "now" (#24).
pub fn parse_jira_datetime(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    // Jira Cloud often returns offsets without a colon, e.g. `2026-12-04T10:15:30.000+0000`
    if let Ok(dt) = DateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f%z") {
        return Some(dt.with_timezone(&Utc));
    }
    None
}
