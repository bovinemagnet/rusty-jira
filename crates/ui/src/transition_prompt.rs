//! The prompt for a workflow transition's required fields, built from the transition's own
//! field metadata (`transitions?expand=transitions.fields`), and the `fields` payload it sends.

use rusty_jira_domain::{AllowedValue, FieldMeta, Transition};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// How the prompt asks for one required field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldInput {
    /// One of the field's allowed values, sent as `{"id": …}`, or as `[{"id": …}]` when the
    /// field holds a list.
    Choice {
        options: Vec<AllowedValue>,
        list: bool,
    },
    /// Single-line text, sent as a string.
    Text,
}

/// A required field the prompt asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptField {
    pub key: String,
    pub name: String,
    pub input: FieldInput,
}

/// What choosing a transition leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionPlan {
    /// No required fields: the transition runs straight away.
    Direct,
    /// Ask for these required fields first.
    Prompt(Vec<PromptField>),
    /// Names of required fields the prompt cannot set, so the transition cannot run here.
    Blocked(Vec<String>),
}

/// Custom field type of a single-line text field, which takes a plain string.
const TEXTFIELD: &str = "com.atlassian.jira.plugin.system.customfieldtypes:textfield";

/// Works out what the prompt for `transition` needs from its required fields. Optional
/// fields are left to Jira's defaults.
pub fn plan_transition(transition: &Transition) -> TransitionPlan {
    let mut fields = Vec::new();
    let mut unsupported = Vec::new();
    for field in transition.required_fields() {
        match prompt_input(field) {
            Some(input) => fields.push(PromptField {
                key: field.key.clone(),
                name: field.name.clone(),
                input,
            }),
            None => unsupported.push(field.name.clone()),
        }
    }
    if !unsupported.is_empty() {
        TransitionPlan::Blocked(unsupported)
    } else if fields.is_empty() {
        TransitionPlan::Direct
    } else {
        TransitionPlan::Prompt(fields)
    }
}

/// The input for `field`, or `None` when the prompt cannot set it without guessing: no
/// allowed value with an id, or a type other than single-line text. Multi-line text is
/// excluded because REST v3 needs it as ADF.
pub(crate) fn prompt_input(field: &FieldMeta) -> Option<FieldInput> {
    if !field.allowed_options.is_empty() {
        return Some(FieldInput::Choice {
            options: field.allowed_options.clone(),
            list: field.schema_type.as_deref() == Some("array"),
        });
    }
    let single_line = field.schema_system.as_deref() == Some("summary")
        || field.schema_custom.as_deref() == Some(TEXTFIELD);
    let text = field.allowed_values.is_empty()
        && field.schema_type.as_deref() == Some("string")
        && single_line;
    text.then_some(FieldInput::Text)
}

/// Explains why `transition_name` cannot run here, naming the fields it needs.
pub fn blocked_message(transition_name: &str, field_names: &[String]) -> String {
    format!(
        "'{transition_name}' needs {}, which can't be set here yet. Use Open in Jira to make \
         this transition.",
        field_names.join(", ")
    )
}

/// Builds the transition's `fields` payload from the values entered for `fields`: an
/// allowed value's id, or typed text, keyed by field. Fails, naming the fields, when a
/// required field has no value, or a choice is not one of the field's allowed values.
pub fn transition_fields(
    fields: &[PromptField],
    values: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Value>, String> {
    let mut payload = BTreeMap::new();
    let mut missing = Vec::new();
    for field in fields {
        let value = values
            .get(&field.key)
            .and_then(|entered| field_value(field, entered));
        match value {
            Some(value) => {
                payload.insert(field.key.clone(), value);
            }
            None => missing.push(field.name.as_str()),
        }
    }
    if missing.is_empty() {
        Ok(payload)
    } else {
        Err(format!(
            "Fill in {} to make this transition.",
            missing.join(", ")
        ))
    }
}

/// The value sent for `field` when `entered` was entered for it: an allowed value's id, or
/// typed text. `None` when nothing was entered, or a choice is not one of the allowed values.
pub(crate) fn field_value(field: &PromptField, entered: &str) -> Option<Value> {
    let entered = entered.trim();
    if entered.is_empty() {
        return None;
    }
    match &field.input {
        FieldInput::Choice { options, list } if options.iter().any(|o| o.id == entered) => {
            let chosen = json!({ "id": entered });
            Some(if *list { json!([chosen]) } else { chosen })
        }
        FieldInput::Choice { .. } => None,
        FieldInput::Text => Some(json!(entered)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_jira_domain::{Status, StatusCategory, StatusId, TransitionId};

    const TEXTAREA: &str = "com.atlassian.jira.plugin.system.customfieldtypes:textarea";

    fn option(id: &str, name: &str) -> AllowedValue {
        AllowedValue {
            id: id.into(),
            name: name.into(),
        }
    }

    fn field(key: &str, name: &str, required: bool, schema_type: &str) -> FieldMeta {
        FieldMeta {
            key: key.into(),
            name: name.into(),
            required,
            schema_type: Some(schema_type.into()),
            allowed_values: Vec::new(),
            allowed_options: Vec::new(),
            schema_system: None,
            schema_custom: None,
        }
    }

    fn select(key: &str, name: &str, required: bool, options: Vec<AllowedValue>) -> FieldMeta {
        FieldMeta {
            allowed_values: options.iter().map(|o| o.name.clone()).collect(),
            allowed_options: options,
            ..field(key, name, required, "option")
        }
    }

    fn resolution() -> FieldMeta {
        FieldMeta {
            schema_system: Some("resolution".into()),
            ..select(
                "resolution",
                "Resolution",
                true,
                vec![option("10000", "Done"), option("10001", "Won't Do")],
            )
        }
    }

    fn release_train() -> FieldMeta {
        FieldMeta {
            schema_custom: Some("com.atlassian.jira.plugin.system.customfieldtypes:select".into()),
            ..select(
                "customfield_10070",
                "Release train",
                true,
                vec![option("10300", "Blue"), option("10301", "Green")],
            )
        }
    }

    fn transition(fields: Vec<FieldMeta>) -> Transition {
        Transition {
            id: TransitionId::new("41"),
            name: "Close".into(),
            to_status: Status {
                id: StatusId::new("10002"),
                name: "Done".into(),
                category: StatusCategory::Done,
            },
            has_screen: !fields.is_empty(),
            fields: fields.into_iter().map(|f| (f.key.clone(), f)).collect(),
        }
    }

    fn prompt_fields(plan: TransitionPlan) -> Vec<PromptField> {
        match plan {
            TransitionPlan::Prompt(fields) => fields,
            other => panic!("expected a prompt, got {other:?}"),
        }
    }

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_transition_without_required_fields_runs_directly() {
        let optional = select("priority", "Priority", false, vec![option("1", "High")]);
        assert_eq!(plan_transition(&transition(vec![])), TransitionPlan::Direct);
        assert_eq!(
            plan_transition(&transition(vec![optional])),
            TransitionPlan::Direct
        );
    }

    #[test]
    fn a_required_custom_select_is_asked_for_with_its_own_values() {
        let fields = prompt_fields(plan_transition(&transition(vec![release_train()])));
        assert_eq!(
            fields,
            vec![PromptField {
                key: "customfield_10070".into(),
                name: "Release train".into(),
                input: FieldInput::Choice {
                    options: vec![option("10300", "Blue"), option("10301", "Green")],
                    list: false,
                },
            }]
        );
    }

    #[test]
    fn every_required_field_is_asked_for_and_optional_ones_are_not() {
        let optional = select("priority", "Priority", false, vec![option("1", "High")]);
        let fields = prompt_fields(plan_transition(&transition(vec![
            resolution(),
            release_train(),
            optional,
        ])));
        let keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, vec!["customfield_10070", "resolution"]);
    }

    #[test]
    fn a_required_field_without_allowed_values_blocks_the_transition() {
        let bare_resolution = field("resolution", "Resolution", true, "resolution");
        assert_eq!(
            plan_transition(&transition(vec![bare_resolution])),
            TransitionPlan::Blocked(vec!["Resolution".into()])
        );
    }

    #[test]
    fn a_required_field_of_an_unsupported_type_blocks_the_transition_by_name() {
        let assignee = field("assignee", "Assignee", true, "user");
        let due = field("duedate", "Due date", true, "date");
        assert_eq!(
            plan_transition(&transition(vec![resolution(), assignee, due])),
            TransitionPlan::Blocked(vec!["Assignee".into(), "Due date".into()])
        );
    }

    #[test]
    fn single_line_text_is_asked_for_but_rich_text_blocks_the_transition() {
        let summary = FieldMeta {
            schema_system: Some("summary".into()),
            ..field("summary", "Summary", true, "string")
        };
        let ticket = FieldMeta {
            schema_custom: Some(TEXTFIELD.into()),
            ..field("customfield_10080", "Change ticket", true, "string")
        };
        let fields = prompt_fields(plan_transition(&transition(vec![summary, ticket])));
        assert!(fields.iter().all(|f| f.input == FieldInput::Text));

        let notes = FieldMeta {
            schema_custom: Some(TEXTAREA.into()),
            ..field("customfield_10090", "Release notes", true, "string")
        };
        let environment = FieldMeta {
            schema_system: Some("environment".into()),
            ..field("environment", "Environment", true, "string")
        };
        assert_eq!(
            plan_transition(&transition(vec![notes, environment])),
            TransitionPlan::Blocked(vec!["Release notes".into(), "Environment".into()]),
            "multi-line text needs ADF, so a plain string is never sent"
        );
    }

    #[test]
    fn a_required_list_field_with_allowed_values_is_a_choice_sent_as_a_list() {
        let fix_versions = select(
            "fixVersions",
            "Fix versions",
            true,
            vec![option("10500", "2.4.0")],
        );
        let fix_versions = FieldMeta {
            schema_type: Some("array".into()),
            ..fix_versions
        };
        let fields = prompt_fields(plan_transition(&transition(vec![fix_versions])));
        assert_eq!(
            fields[0].input,
            FieldInput::Choice {
                options: vec![option("10500", "2.4.0")],
                list: true,
            }
        );
        let payload =
            transition_fields(&fields, &values(&[("fixVersions", "10500")])).expect("filled in");
        assert_eq!(payload["fixVersions"], json!([{ "id": "10500" }]));
    }

    #[test]
    fn the_payload_sends_chosen_values_by_id_and_trimmed_text() {
        let ticket = FieldMeta {
            schema_custom: Some(TEXTFIELD.into()),
            ..field("customfield_10080", "Change ticket", true, "string")
        };
        let fields = prompt_fields(plan_transition(&transition(vec![
            resolution(),
            release_train(),
            ticket,
        ])));
        let payload = transition_fields(
            &fields,
            &values(&[
                ("resolution", "10001"),
                ("customfield_10070", "10300"),
                ("customfield_10080", "  CHG-42 "),
            ]),
        )
        .expect("filled in");
        assert_eq!(
            payload,
            BTreeMap::from([
                ("customfield_10070".to_owned(), json!({ "id": "10300" })),
                ("customfield_10080".to_owned(), json!("CHG-42")),
                ("resolution".to_owned(), json!({ "id": "10001" })),
            ])
        );
    }

    #[test]
    fn empty_required_fields_block_submitting_and_are_named() {
        let ticket = FieldMeta {
            schema_custom: Some(TEXTFIELD.into()),
            ..field("customfield_10080", "Change ticket", true, "string")
        };
        let fields = prompt_fields(plan_transition(&transition(vec![
            resolution(),
            release_train(),
            ticket,
        ])));
        let err = transition_fields(&fields, &values(&[("customfield_10080", "   ")]))
            .expect_err("nothing chosen");
        assert!(err.contains("Release train"), "{err}");
        assert!(err.contains("Resolution"), "{err}");
        assert!(err.contains("Change ticket"), "{err}");
    }

    #[test]
    fn a_choice_that_is_not_an_allowed_value_is_never_sent() {
        let fields = prompt_fields(plan_transition(&transition(vec![resolution()])));
        let err = transition_fields(&fields, &values(&[("resolution", "Done")]))
            .expect_err("a name is not an id");
        assert!(err.contains("Resolution"), "{err}");
    }

    #[test]
    fn the_blocked_message_names_the_transition_and_its_fields() {
        let message = blocked_message("Close", &["Assignee".into(), "Due date".into()]);
        assert!(message.contains("Close"), "{message}");
        assert!(message.contains("Assignee, Due date"), "{message}");
        assert!(message.contains("Open in Jira"), "{message}");
    }
}
