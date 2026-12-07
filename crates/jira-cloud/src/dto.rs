use chrono::{DateTime, NaiveDate, Utc};
use rusty_jira_domain::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MyselfDto {
    pub account_id: String,
    pub display_name: String,
    pub email_address: Option<String>,
    #[serde(default = "default_true")]
    pub active: bool,
    pub avatar_urls: Option<BTreeMap<String, String>>,
}

fn default_true() -> bool {
    true
}

impl From<MyselfDto> for UserIdentity {
    fn from(dto: MyselfDto) -> Self {
        Self {
            account_id: UserAccountId::new(dto.account_id),
            display_name: dto.display_name,
            email_address: dto.email_address,
            active: dto.active,
            avatar_url: dto.avatar_urls.and_then(|m| m.get("48x48").cloned()),
        }
    }
}

/// `GET /mypermissions` response: permission key → the caller's grant.
#[derive(Debug, Default, Deserialize)]
pub struct MyPermissionsDto {
    #[serde(default)]
    pub permissions: BTreeMap<String, UserPermissionDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPermissionDto {
    #[serde(default)]
    pub have_permission: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSearchDto {
    #[serde(default)]
    pub values: Vec<ProjectDto>,
    #[serde(default)]
    pub start_at: u32,
    pub total: Option<u32>,
    #[serde(default)]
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
    #[serde(default)]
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
            is_favourite: dto.favourite,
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
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub released: bool,
    pub start_date: Option<String>,
    pub release_date: Option<String>,
    #[serde(default)]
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
    #[serde(default)]
    pub issues: Vec<IssueDto>,
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub is_last: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDto {
    pub id: String,
    pub key: String,
    #[serde(default)]
    pub fields: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDto {
    pub account_id: String,
    pub display_name: String,
    pub email_address: Option<String>,
    pub avatar_urls: Option<BTreeMap<String, String>>,
}

impl From<UserDto> for UserRef {
    fn from(dto: UserDto) -> Self {
        Self {
            account_id: UserAccountId::new(dto.account_id),
            display_name: dto.display_name,
            email_address: dto.email_address,
            avatar_url: dto.avatar_urls.and_then(|m| m.get("48x48").cloned()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionsResponseDto {
    #[serde(default)]
    pub transitions: Vec<TransitionDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionDto {
    pub id: String,
    pub name: String,
    pub to: StatusDto,
    #[serde(default)]
    pub has_screen: bool,
    #[serde(default)]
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
    #[serde(default)]
    pub fields: BTreeMap<String, FieldMetaDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldMetaDto {
    pub name: Option<String>,
    #[serde(default)]
    pub required: bool,
    pub schema: Option<FieldSchemaDto>,
    #[serde(default)]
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentsPageDto {
    #[serde(default)]
    pub comments: Vec<CommentDto>,
    #[serde(default)]
    pub start_at: u32,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub max_results: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentDto {
    pub id: String,
    pub author: Option<UserDto>,
    pub body: Option<Value>,
    pub created: Option<String>,
    pub updated: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogPageDto {
    #[serde(default)]
    pub values: Vec<ChangelogEntryDto>,
    pub is_last: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogEntryDto {
    pub id: String,
    pub author: Option<UserDto>,
    pub created: Option<String>,
    #[serde(default)]
    pub items: Vec<ChangelogItemDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogItemDto {
    pub field: String,
    pub from_string: Option<String>,
    pub to_string: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JqlParseResponseDto {
    #[serde(default)]
    pub queries: Vec<JqlParsedQueryDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JqlParsedQueryDto {
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JiraErrorBodyDto {
    #[serde(default)]
    pub error_messages: Vec<String>,
    #[serde(default)]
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
        .map(UserRef::from);

    let reporter = f
        .get("reporter")
        .and_then(|v| serde_json::from_value::<UserDto>(v.clone()).ok())
        .map(UserRef::from);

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
        .map(parse_jira_datetime)
        .unwrap_or(now);
    let updated_at = f
        .get("updated")
        .and_then(Value::as_str)
        .map(parse_jira_datetime)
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
        capabilities: IssueCapabilities {
            can_edit: true,
            can_transition: true,
            can_comment: true,
            can_assign: true,
            editable_fields: Vec::new(),
        },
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

pub fn map_comment_dto(issue_id: &IssueId, dto: CommentDto) -> Comment {
    let now = Utc::now();
    Comment {
        id: CommentId::new(dto.id),
        issue_id: issue_id.clone(),
        author: dto.author.map(UserRef::from).unwrap_or(UserRef {
            account_id: UserAccountId::new("unknown"),
            display_name: "Unknown user".into(),
            email_address: None,
            avatar_url: None,
        }),
        body_adf: dto
            .body
            .unwrap_or_else(|| serde_json::json!({ "version": 1, "type": "doc", "content": [] })),
        created_at: dto
            .created
            .as_deref()
            .map(parse_jira_datetime)
            .unwrap_or(now),
        updated_at: dto
            .updated
            .as_deref()
            .map(parse_jira_datetime)
            .unwrap_or(now),
        fetched_at: now,
    }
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
        if let Some(outward) = item.get("outwardIssue") {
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
        } else if let Some(inward) = item.get("inwardIssue") {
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

pub fn parse_jira_datetime(raw: &str) -> DateTime<Utc> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return dt.with_timezone(&Utc);
    }
    // Jira Cloud often returns offsets without a colon, e.g. `2026-12-04T10:15:30.000+0000`
    if let Ok(dt) = DateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f%z") {
        return dt.with_timezone(&Utc);
    }
    Utc::now()
}
