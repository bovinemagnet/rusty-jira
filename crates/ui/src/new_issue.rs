//! The New issue form (#107): which issue types it offers, which of a type's create fields it
//! asks for, the request it sends, and where Jira's field errors are shown. Kept free of GPUI
//! so it can be tested on its own; the workspace renders the form.

use crate::transition_prompt::{PromptField, field_value, prompt_input};
use rusty_jira_adf::AdfDocument;
use rusty_jira_domain::{
    CreateIssueRequest, CreateIssueType, FieldMeta, IssueKey, IssueType, ProjectKey,
};
use std::collections::{BTreeMap, BTreeSet};

/// Fields the form always shows, or shows in fields of its own, rather than as extra fields.
const OWN_FIELDS: [&str; 7] = [
    "project",
    "issuetype",
    "parent",
    "summary",
    "description",
    "priority",
    "labels",
];

/// What the form asks for, given an issue type's create fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewIssuePlan {
    pub description_required: bool,
    /// The priority's allowed values, when the type has a priority, and whether it is required.
    pub priority: Option<(Vec<String>, bool)>,
    /// Whether the type has labels, and whether they are required.
    pub labels: Option<bool>,
    /// Other required fields the form can set.
    pub extra: Vec<PromptField>,
    /// Names of required fields the form cannot set, so the issue cannot be created here.
    pub blocked: Vec<String>,
}

impl NewIssuePlan {
    /// Keys of the fields the form shows, against which Jira's field errors can be placed.
    pub fn shown(&self) -> BTreeSet<String> {
        let mut shown: BTreeSet<String> = ["summary", "description"].map(String::from).into();
        if self.priority.is_some() {
            shown.insert("priority".into());
        }
        if self.labels.is_some() {
            shown.insert("labels".into());
        }
        shown.extend(self.extra.iter().map(|f| f.key.clone()));
        shown
    }
}

/// Works out the form for an issue type from its create fields, `screen`. Optional fields
/// other than the form's own are left to Jira's defaults.
pub fn plan_new_issue(screen: &[FieldMeta]) -> NewIssuePlan {
    let mut plan = NewIssuePlan::default();
    for field in screen {
        match field.key.as_str() {
            "description" => plan.description_required = field.required,
            "priority" => {
                plan.priority = Some((field.allowed_values.clone(), field.required));
            }
            "labels" => plan.labels = Some(field.required),
            key if OWN_FIELDS.contains(&key) || !field.required => {}
            _ => match prompt_input(field) {
                Some(input) => plan.extra.push(PromptField {
                    key: field.key.clone(),
                    name: field.name.clone(),
                    input,
                }),
                None => plan.blocked.push(field.name.clone()),
            },
        }
    }
    plan
}

/// Explains why the form cannot create an issue of `type_name`, naming the fields it needs.
pub fn blocked_message(type_name: &str, field_names: &[String]) -> String {
    format!(
        "A new {type_name} needs {}, which can't be set here yet. Choose another type, or \
         create it in Jira.",
        field_names.join(", ")
    )
}

/// The issue types offered for a new issue at the top of a project: every type but
/// sub-tasks, which need a parent.
pub fn top_level_types(types: &[CreateIssueType]) -> Vec<CreateIssueType> {
    types
        .iter()
        .filter(|t| !t.subtask && t.hierarchy_level != Some(-1))
        .cloned()
        .collect()
}

/// An issue's hierarchy level: its type's, or without one, -1 for a sub-task, 1 for a type
/// named "Epic" (as [`IssueType::is_epic`] falls back on the name) and 0 for anything else.
pub fn issue_level(issue_type: &IssueType) -> i32 {
    match issue_type.hierarchy_level {
        Some(level) => level,
        None if issue_type.subtask => -1,
        None if issue_type.is_epic() => 1,
        None => 0,
    }
}

/// The issue types offered for a new issue under a parent at `parent_level`: those one level
/// down, such as standard types under an epic and sub-tasks under a standard issue. Nothing
/// is offered under a sub-task.
pub fn child_types(parent_level: i32, types: &[CreateIssueType]) -> Vec<CreateIssueType> {
    if parent_level < 0 {
        return Vec::new();
    }
    types
        .iter()
        .filter(|t| t.hierarchy_level.unwrap_or(if t.subtask { -1 } else { 0 }) == parent_level - 1)
        .cloned()
        .collect()
}

/// The label of a Hierarchy node's item for a new issue under it, and whether it is enabled:
/// a child issue under an epic or higher, a sub-issue under a standard issue, and nothing
/// under a sub-task. Offline, or once Jira has refused the permission, it is disabled too.
pub fn child_menu_item(
    parent_level: i32,
    offline: bool,
    permission: Option<bool>,
) -> (String, bool) {
    let label = if parent_level >= 1 {
        "New child issue…"
    } else {
        "Add sub-issue…"
    };
    let refused = if parent_level < 0 {
        Some("a sub-task has none")
    } else if offline {
        Some("offline")
    } else if permission == Some(false) {
        Some("no permission here")
    } else {
        None
    };
    match refused {
        Some(why) => (format!("{label} ({why})"), false),
        None => (label.to_owned(), true),
    }
}

/// The issue a new one is created under, as the form shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIssueParent {
    pub key: IssueKey,
    pub summary: String,
    /// The parent's hierarchy level, which decides the types offered under it.
    pub level: i32,
}

impl NewIssueParent {
    pub fn of(issue: &rusty_jira_domain::Issue) -> Self {
        Self {
            key: issue.key.clone(),
            summary: issue.summary.clone(),
            level: issue_level(&issue.issue_type),
        }
    }
}

/// What has been entered in the form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormValues {
    pub summary: String,
    pub description: String,
    pub priority: Option<String>,
    pub labels: String,
    /// The value entered for each extra field: an allowed value's id, or text.
    pub extra: BTreeMap<String, String>,
}

/// The request for a new `issue_type` issue in `project` with `values`. Nothing is checked
/// here: the service checks the request against the type's create fields before sending it.
pub fn new_issue_request(
    project: &ProjectKey,
    issue_type: &CreateIssueType,
    plan: &NewIssuePlan,
    values: &FormValues,
) -> CreateIssueRequest {
    let description = values.description.trim();
    let fields = plan
        .extra
        .iter()
        .filter_map(|field| {
            let entered = values.extra.get(&field.key)?;
            Some((field.key.clone(), field_value(field, entered)?))
        })
        .collect();
    CreateIssueRequest {
        project_key: project.clone(),
        issue_type_name: issue_type.name.clone(),
        issue_type_id: Some(issue_type.id.clone()),
        parent_key: None,
        summary: values.summary.trim().to_owned(),
        description_adf: (!description.is_empty())
            .then(|| AdfDocument::from_plain_text(description).into_value()),
        priority_name: values.priority.clone().filter(|_| plan.priority.is_some()),
        labels: if plan.labels.is_some() {
            parse_labels(&values.labels)
        } else {
            Vec::new()
        },
        fields,
    }
}

/// The form's values from a draft `request`, so a reopened form shows what was typed.
pub fn values_from_draft(request: &CreateIssueRequest) -> FormValues {
    let extra = request
        .fields
        .iter()
        .filter_map(|(key, value)| {
            let entered = value
                .get("id")
                .or_else(|| value.get(0).and_then(|v| v.get("id")))
                .unwrap_or(value)
                .as_str()?;
            Some((key.clone(), entered.to_owned()))
        })
        .collect();
    FormValues {
        summary: request.summary.clone(),
        description: request
            .description_adf
            .as_ref()
            .and_then(|v| AdfDocument::from_value(v.clone()).ok())
            .map(|d| d.extract_plain_text())
            .unwrap_or_default(),
        priority: request.priority_name.clone(),
        labels: request.labels.join(", "),
        extra,
    }
}

/// The item after `current` in `items`, or before it when `forward` is false, wrapping round;
/// with nothing current, the first or the last.
pub fn cycle<'a>(items: &'a [String], current: Option<&str>, forward: bool) -> Option<&'a String> {
    let len = items.len();
    if len == 0 {
        return None;
    }
    let next = match items.iter().position(|i| Some(i.as_str()) == current) {
        Some(at) if forward => (at + 1) % len,
        Some(at) => (at + len - 1) % len,
        None if forward => 0,
        None => len - 1,
    };
    items.get(next)
}

/// A field of the New issue form that takes keyboard focus. The type and priority are
/// chosen with keys of their own wherever focus is, so they are not among them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormField {
    Summary,
    Description,
    Labels,
    /// An extra required field, by key.
    Extra(String),
}

/// The fields `Tab` moves through, in the order shown: the summary and description, the
/// labels when the type has them, then each extra field. Until the type's fields load (`plan`
/// is `None`), only the summary and description.
pub fn form_fields(plan: Option<&NewIssuePlan>) -> Vec<FormField> {
    let mut fields = vec![FormField::Summary, FormField::Description];
    if let Some(plan) = plan {
        if plan.labels.is_some() {
            fields.push(FormField::Labels);
        }
        fields.extend(plan.extra.iter().map(|f| FormField::Extra(f.key.clone())));
    }
    fields
}

/// The field after `current` in `fields`, or before it when `forward` is false, going round
/// at either end. With none focused, the first, or going back, the last.
pub fn step_field(
    fields: &[FormField],
    current: Option<&FormField>,
    forward: bool,
) -> Option<FormField> {
    let len = fields.len();
    if len == 0 {
        return None;
    }
    let next = match current.and_then(|c| fields.iter().position(|f| f == c)) {
        Some(at) if forward => (at + 1) % len,
        Some(at) => (at + len - 1) % len,
        None if forward => 0,
        None => len - 1,
    };
    fields.get(next).cloned()
}

/// The draft to keep for a form whose type's fields have not loaded: the draft it restored,
/// `restored`, with the summary, description and labels in `values` laid over it, and the
/// priority if one was chosen. The type and extra fields stay as they were.
pub fn overlay_draft(restored: &CreateIssueRequest, values: &FormValues) -> CreateIssueRequest {
    let description = values.description.trim();
    CreateIssueRequest {
        summary: values.summary.trim().to_owned(),
        description_adf: (!description.is_empty())
            .then(|| AdfDocument::from_plain_text(description).into_value()),
        priority_name: values
            .priority
            .clone()
            .or_else(|| restored.priority_name.clone()),
        labels: parse_labels(&values.labels),
        ..restored.clone()
    }
}

/// Labels typed as a comma-separated list. Jira labels hold no spaces, so a space also
/// separates them.
fn parse_labels(text: &str) -> Vec<String> {
    text.split([',', ' '])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The label of a project menu's New issue item and whether it is enabled: disabled offline
/// and once Jira has said the user cannot create issues in the project, saying which. While
/// the permission is unknown it is offered, and the form says if Jira refuses.
pub fn new_issue_menu_item(offline: bool, permission: Option<bool>) -> (&'static str, bool) {
    if offline {
        ("New issue… (offline)", false)
    } else if permission == Some(false) {
        ("New issue… (no permission here)", false)
    } else {
        ("New issue…", true)
    }
}

/// Splits Jira's field errors into those shown against a field the form shows, `shown`, and
/// the rest, worded for the form's general message so none is dropped.
pub fn place_field_errors(
    errors: &BTreeMap<String, String>,
    shown: &BTreeSet<String>,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut placed = BTreeMap::new();
    let mut general = Vec::new();
    for (key, message) in errors {
        if shown.contains(key) {
            placed.insert(key.clone(), message.clone());
        } else {
            general.push(format!("{key}: {message}"));
        }
    }
    (placed, general)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transition_prompt::FieldInput;
    use rusty_jira_domain::AllowedValue;
    use serde_json::json;

    fn field(key: &str, name: &str, required: bool) -> FieldMeta {
        FieldMeta {
            key: key.into(),
            name: name.into(),
            required,
            schema_type: Some("string".into()),
            allowed_values: Vec::new(),
            allowed_options: Vec::new(),
            schema_system: None,
            schema_custom: None,
        }
    }

    fn issue_type(id: &str, name: &str, subtask: bool, level: i32) -> CreateIssueType {
        CreateIssueType {
            id: id.into(),
            name: name.into(),
            subtask,
            hierarchy_level: Some(level),
        }
    }

    fn team() -> FieldMeta {
        FieldMeta {
            schema_type: Some("option".into()),
            allowed_options: vec![AllowedValue {
                id: "7".into(),
                name: "Platform".into(),
            }],
            ..field("customfield_10020", "Team", true)
        }
    }

    /// The form shows the summary and description, the priority and labels when the type
    /// has them, and asks for other required fields it can set; optional ones are left out.
    #[test]
    fn the_form_asks_for_the_types_own_and_required_fields() {
        let mut priority = field("priority", "Priority", true);
        priority.allowed_values = vec!["High".into(), "Low".into()];
        let screen = [
            field("project", "Project", true),
            field("issuetype", "Issue type", true),
            field("summary", "Summary", true),
            field("description", "Description", false),
            priority,
            field("labels", "Labels", false),
            team(),
            field("customfield_10030", "Notes", false),
        ];
        let plan = plan_new_issue(&screen);
        assert_eq!(
            plan.priority,
            Some((vec!["High".into(), "Low".into()], true))
        );
        assert_eq!(plan.labels, Some(false));
        assert!(!plan.description_required);
        assert_eq!(
            plan.extra
                .iter()
                .map(|f| f.key.as_str())
                .collect::<Vec<_>>(),
            ["customfield_10020"]
        );
        assert!(matches!(plan.extra[0].input, FieldInput::Choice { .. }));
        assert!(plan.blocked.is_empty());
        assert_eq!(
            plan.shown().into_iter().collect::<Vec<_>>(),
            [
                "customfield_10020",
                "description",
                "labels",
                "priority",
                "summary"
            ]
        );
    }

    /// A required field the form cannot set is named, so the issue cannot be created here.
    #[test]
    fn a_required_field_the_form_cannot_set_is_named() {
        let mut approver = field("customfield_10040", "Approver", true);
        approver.schema_type = Some("user".into());
        let plan = plan_new_issue(&[field("summary", "Summary", true), approver]);
        assert_eq!(plan.blocked, ["Approver"]);
        let message = blocked_message("Change", &plan.blocked);
        assert!(message.contains("Approver"), "{message}");
    }

    /// At the top of a project every type is offered but sub-tasks, by flag or by level.
    #[test]
    fn sub_tasks_are_not_offered_at_the_top_of_a_project() {
        let types = [
            issue_type("1", "Epic", false, 1),
            issue_type("2", "Story", false, 0),
            issue_type("3", "Sub-task", true, -1),
            issue_type("4", "Checklist item", false, -1),
        ];
        let offered: Vec<_> = top_level_types(&types)
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(offered, ["Epic", "Story"]);
    }

    /// Under a parent, only the types one level down are offered: standard types under an
    /// epic (or any level-1 type), sub-tasks under a standard issue, and nothing under a
    /// sub-task. Levels are used, not names.
    #[test]
    fn a_parent_offers_the_types_one_level_down() {
        let types = [
            issue_type("1", "Big feature", false, 1),
            issue_type("2", "Story", false, 0),
            issue_type("3", "Defect", false, 0),
            issue_type("4", "Sub-task", true, -1),
        ];
        let names = |level| {
            child_types(level, &types)
                .into_iter()
                .map(|t| t.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(2), ["Big feature"]);
        assert_eq!(names(1), ["Story", "Defect"]);
        assert_eq!(names(0), ["Sub-task"]);
        assert!(names(-1).is_empty());
    }

    /// An issue's level is its type's hierarchy level; without one, a sub-task is -1, an
    /// "Epic" by name is 1, and anything else is 0.
    #[test]
    fn an_issues_level_falls_back_on_its_type() {
        let level = |name: &str, subtask, hierarchy_level| {
            issue_level(&IssueType {
                id: "1".into(),
                name: name.into(),
                subtask,
                hierarchy_level,
            })
        };
        assert_eq!(level("Initiative", false, Some(2)), 2);
        assert_eq!(level("Story", false, None), 0);
        assert_eq!(level("epic", false, None), 1);
        assert_eq!(level("Sub-task", true, None), -1);
    }

    /// A Hierarchy node's menu offers a child issue under an epic and a sub-issue under a
    /// standard issue; a sub-task's item is disabled and says why, as are offline and a
    /// refused permission.
    #[test]
    fn the_child_menu_item_fits_the_parent() {
        assert_eq!(
            child_menu_item(1, false, None),
            ("New child issue…".to_owned(), true)
        );
        assert_eq!(
            child_menu_item(0, false, Some(true)),
            ("Add sub-issue…".to_owned(), true)
        );
        assert_eq!(
            child_menu_item(-1, false, None),
            ("Add sub-issue… (a sub-task has none)".to_owned(), false)
        );
        assert_eq!(
            child_menu_item(1, true, None),
            ("New child issue… (offline)".to_owned(), false)
        );
        assert_eq!(
            child_menu_item(0, false, Some(false)),
            ("Add sub-issue… (no permission here)".to_owned(), false)
        );
    }

    /// A sub-task's screen requires its parent, which the form sets itself, so the parent
    /// neither blocks the form nor is asked for.
    #[test]
    fn a_required_parent_is_set_by_the_form() {
        let plan = plan_new_issue(&[field("parent", "Parent", true)]);
        assert!(plan.blocked.is_empty(), "{:?}", plan.blocked);
        assert!(plan.extra.is_empty());
    }

    /// Tab goes summary, description, labels when the type has them, then each extra field in
    /// order, and round again; Shift+Tab goes back. Before the fields load, only the summary
    /// and description are offered.
    #[test]
    fn tab_steps_through_the_fields_shown() {
        use FormField::*;
        let plan = NewIssuePlan {
            labels: Some(false),
            extra: plan_new_issue(&[
                team(),
                FieldMeta {
                    schema_custom: Some(
                        "com.atlassian.jira.plugin.system.customfieldtypes:textfield".into(),
                    ),
                    ..field("customfield_10031", "Ref", true)
                },
            ])
            .extra,
            ..NewIssuePlan::default()
        };
        assert_eq!(plan.extra.len(), 2, "{:?}", plan.extra);
        let order = form_fields(Some(&plan));
        assert_eq!(
            order,
            [
                Summary,
                Description,
                Labels,
                Extra("customfield_10020".into()),
                Extra("customfield_10031".into()),
            ]
        );
        assert_eq!(form_fields(None), [Summary, Description]);
        assert_eq!(
            form_fields(Some(&NewIssuePlan::default())),
            [Summary, Description],
            "no labels"
        );
        assert_eq!(step_field(&order, Some(&Summary), true), Some(Description));
        assert_eq!(
            step_field(&order, Some(&Labels), true),
            Some(order[3].clone())
        );
        assert_eq!(
            step_field(&order, Some(&order[4]), true),
            Some(Summary),
            "round"
        );
        assert_eq!(
            step_field(&order, Some(&Summary), false),
            Some(order[4].clone())
        );
        assert_eq!(step_field(&order, None, true), Some(Summary));
        assert_eq!(step_field(&order, None, false), Some(order[4].clone()));
    }

    /// The request names the type by id, turns the description into ADF, sends labels and
    /// priority only when the type has them, and sends only the extra fields filled in.
    #[test]
    fn the_request_carries_what_was_entered() {
        let plan = NewIssuePlan {
            priority: Some((vec!["High".into()], false)),
            labels: Some(false),
            extra: plan_new_issue(&[team(), field("customfield_10031", "Ref", true)]).extra,
            ..NewIssuePlan::default()
        };
        let values = FormValues {
            summary: "  Login fails  ".into(),
            description: "Steps".into(),
            priority: Some("High".into()),
            labels: "auth, login web".into(),
            extra: BTreeMap::from([
                ("customfield_10020".into(), "7".into()),
                ("customfield_10031".into(), "  ".into()),
            ]),
        };
        let story = issue_type("2", "Story", false, 0);
        let request = new_issue_request(&ProjectKey::new("ARCH"), &story, &plan, &values);
        assert_eq!(request.issue_type_id.as_deref(), Some("2"));
        assert_eq!(request.summary, "Login fails");
        assert_eq!(request.priority_name.as_deref(), Some("High"));
        assert_eq!(request.labels, ["auth", "login", "web"]);
        assert_eq!(
            request.fields,
            BTreeMap::from([("customfield_10020".into(), json!({ "id": "7" }))])
        );
        let text = AdfDocument::from_value(request.description_adf.clone().expect("adf"))
            .expect("doc")
            .extract_plain_text();
        assert_eq!(text.trim(), "Steps");

        let bare = new_issue_request(
            &ProjectKey::new("ARCH"),
            &story,
            &NewIssuePlan::default(),
            &values,
        );
        assert_eq!(
            bare.priority_name, None,
            "a type without a priority sends none"
        );
        assert!(bare.labels.is_empty());
        assert!(bare.fields.is_empty());

        assert_eq!(values_from_draft(&request).extra["customfield_10020"], "7");
        assert_eq!(values_from_draft(&request).labels, "auth, login, web");
    }

    /// The project menu's New issue item is disabled offline and without permission, and
    /// says which; while permission is unknown it is offered, and Jira's answer decides.
    #[test]
    fn the_menu_item_says_why_it_is_disabled() {
        assert_eq!(new_issue_menu_item(false, None), ("New issue…", true));
        assert_eq!(new_issue_menu_item(false, Some(true)), ("New issue…", true));
        assert_eq!(
            new_issue_menu_item(true, Some(true)),
            ("New issue… (offline)", false)
        );
        assert_eq!(
            new_issue_menu_item(false, Some(false)),
            ("New issue… (no permission here)", false)
        );
    }

    /// A draft closed before its type's fields loaded keeps what it had, with the text typed
    /// since laid over it.
    #[test]
    fn a_draft_closed_before_its_fields_load_keeps_what_it_had() {
        let restored = CreateIssueRequest {
            project_key: ProjectKey::new("ARCH"),
            issue_type_name: "Bug".into(),
            issue_type_id: Some("bug".into()),
            parent_key: None,
            summary: "Old".into(),
            description_adf: None,
            priority_name: Some("High".into()),
            labels: vec!["auth".into()],
            fields: BTreeMap::from([("customfield_10020".into(), json!({ "id": "7" }))]),
        };
        let values = FormValues {
            summary: "New summary".into(),
            description: "Steps".into(),
            priority: None,
            labels: "auth, web".into(),
            extra: BTreeMap::new(),
        };
        let kept = overlay_draft(&restored, &values);
        assert_eq!(kept.summary, "New summary");
        assert_eq!(kept.labels, ["auth", "web"]);
        assert_eq!(kept.priority_name.as_deref(), Some("High"));
        assert_eq!(kept.issue_type_id.as_deref(), Some("bug"));
        assert_eq!(kept.fields, restored.fields);
        assert!(kept.description_adf.is_some());
    }

    /// Jira's errors for fields the form shows go against those fields; the rest go in the
    /// general message, so none is lost.
    #[test]
    fn field_errors_go_against_the_fields_shown() {
        let errors = BTreeMap::from([
            ("summary".to_owned(), "Too long".to_owned()),
            ("reporter".to_owned(), "Reporter is required".to_owned()),
        ]);
        let shown = BTreeSet::from(["summary".to_owned()]);
        let (placed, general) = place_field_errors(&errors, &shown);
        assert_eq!(
            placed,
            BTreeMap::from([("summary".into(), "Too long".into())])
        );
        assert_eq!(general, ["reporter: Reporter is required"]);
    }
}
