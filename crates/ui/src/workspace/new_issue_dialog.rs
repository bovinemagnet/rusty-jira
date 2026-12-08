//! The New issue dialog (#107), opened from a project's menu in the sidebar or with the New
//! issue shortcut: the project's issue types, the chosen type's fields, and the issue Jira
//! creates opened in a tab. What it asks for and sends is worked out in
//! [`crate::new_issue`].

use super::*;
use crate::new_issue::{
    FormValues, NewIssuePlan, blocked_message, new_issue_menu_item, new_issue_request,
    place_field_errors, plan_new_issue, top_level_types, values_from_draft,
};

/// The New issue form, open for one project.
pub(super) struct NewIssueForm {
    pub(super) project: ProjectKey,
    /// The session and site the form was opened in; the issue is only ever created there.
    pub(super) session: Generation,
    pub(super) site_id: SiteId,
    /// The issue types offered, once listed, or why they could not be.
    pub(super) types: Option<Result<Vec<CreateIssueType>, String>>,
    pub(super) type_id: Option<String>,
    /// The chosen type's form, once its fields have loaded, or why they could not.
    pub(super) plan: Option<Result<NewIssuePlan, String>>,
    /// Bumped on each choice of type, so fields arriving for an earlier choice are dropped.
    pub(super) plan_generation: Generation,
    pub(super) summary_input: Entity<InputState>,
    pub(super) description_input: Entity<TextareaState>,
    pub(super) labels_input: Entity<InputState>,
    pub(super) priority: Option<String>,
    /// The allowed value id chosen for each extra choice field.
    pub(super) choices: BTreeMap<String, String>,
    /// The input for each extra text field.
    pub(super) text_inputs: BTreeMap<String, Entity<InputState>>,
    /// Jira's or the service's errors shown against the fields they name.
    pub(super) field_errors: BTreeMap<String, String>,
    /// An error not tied to a field shown.
    pub(super) error: Option<String>,
    pub(super) submitting: bool,
    /// Whether the project's draft was found and shown when the form opened.
    pub(super) draft_restored: bool,
    /// A restored draft's extra field values, applied once its type's fields have loaded.
    pub(super) pending_extra: BTreeMap<String, String>,
}

impl NewIssueForm {
    /// The values entered so far.
    fn values(&self, cx: &App) -> FormValues {
        let mut extra = self.choices.clone();
        for (key, input) in &self.text_inputs {
            extra.insert(key.clone(), input.read(cx).value().to_string());
        }
        FormValues {
            summary: self.summary_input.read(cx).value().to_string(),
            description: self.description_input.read(cx).value().to_string(),
            priority: self.priority.clone(),
            labels: self.labels_input.read(cx).value().to_string(),
            extra,
        }
    }

    /// The chosen issue type, once the types are listed.
    fn issue_type(&self) -> Option<&CreateIssueType> {
        let Some(Ok(types)) = &self.types else {
            return None;
        };
        types.iter().find(|t| Some(&t.id) == self.type_id.as_ref())
    }

    /// The request for what has been entered, for the chosen type or, before the types are
    /// listed, for none.
    fn request(&self, cx: &App) -> CreateIssueRequest {
        let fallback = CreateIssueType {
            id: self.type_id.clone().unwrap_or_default(),
            name: String::new(),
            subtask: false,
            hierarchy_level: None,
        };
        let issue_type = self.issue_type().unwrap_or(&fallback);
        let plan = match &self.plan {
            Some(Ok(plan)) => plan.clone(),
            _ => NewIssuePlan::default(),
        };
        let mut request = new_issue_request(&self.project, issue_type, &plan, &self.values(cx));
        if request.issue_type_id.as_deref() == Some("") {
            request.issue_type_id = None;
        }
        request
    }
}

/// The context menu open on a project in the sidebar.
pub(super) struct ProjectMenu {
    pub(super) project: ProjectKey,
    /// Where the menu's top-left corner sits, in window coordinates.
    pub(super) position: gpui::Point<gpui::Pixels>,
    pub(super) menu: Entity<PopupMenu>,
    /// Close the menu when it is dismissed or loses focus.
    _subscriptions: [Subscription; 2],
}

impl WorkspaceView {
    /// Opens `project`'s context menu with its top-left corner at `position`. Its New issue
    /// item is disabled offline, or once Jira has said the user cannot create issues there,
    /// and says which.
    pub(super) fn open_project_menu(
        &mut self,
        project: ProjectKey,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let workspace_focus = self.focus_handle.clone();
        let (label, enabled) = new_issue_menu_item(
            self.writes_offline(),
            self.create_permission.get(&project).copied(),
        );
        let for_item = project.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let view = view.clone();
            let project = for_item.clone();
            menu.action_context(workspace_focus).item(
                PopupMenuItem::new(label)
                    .disabled(!enabled)
                    .on_click(move |_, window, cx| {
                        let project = project.clone();
                        let _ = view.update(cx, |this, cx| {
                            this.open_new_issue(project, window, cx);
                        });
                    }),
            )
        });
        let dismissed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.project_menu = None;
            cx.notify();
        });
        let blurred = cx.on_focus_out(&menu.focus_handle(cx), window, |this, _, _, cx| {
            this.project_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.project_menu = Some(ProjectMenu {
            project,
            position,
            menu,
            _subscriptions: [dismissed, blurred],
        });
        cx.notify();
    }

    /// Opens the New issue form for the project on screen, or the last one shown.
    pub(super) fn on_new_issue(
        &mut self,
        _: &NewIssue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        if let Some(project) = self.rail_project_key() {
            self.open_new_issue(project, window, cx);
        } else {
            self.toast_banner = Some("No project is listed to create an issue in.".to_owned());
            cx.notify();
        }
    }

    pub(super) fn on_submit_new_issue(
        &mut self,
        _: &SubmitNewIssue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_new_issue(window, cx);
    }

    /// Opens the New issue form for `project` with focus in the summary, then lists the
    /// project's issue types, asks whether the user may create issues there, and shows the
    /// project's draft, if one was kept. Offline the form only says why nothing can be created.
    pub(super) fn open_new_issue(
        &mut self,
        project: ProjectKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_menu = None;
        self.keep_new_issue_draft(cx);
        let generation = self.new_issue_generation.bump();
        let (session, site_id) = self
            .connection
            .as_ref()
            .map(|c| (c.session, c.site.site_id.clone()))
            .unwrap_or_else(|| (Generation::default(), SiteId::new("")));
        let summary_input = cx.new(|cx| InputState::new(window, cx).placeholder("Summary"));
        let description_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Description (optional)")
                .rows(5)
        });
        let labels_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("labels, separated, by commas"));
        window.focus(&summary_input.focus_handle(cx), cx);
        self.new_issue = Some(NewIssueForm {
            project: project.clone(),
            session,
            site_id,
            types: None,
            type_id: None,
            plan: None,
            plan_generation: Generation::default(),
            summary_input,
            description_input,
            labels_input,
            priority: None,
            choices: BTreeMap::new(),
            text_inputs: BTreeMap::new(),
            field_errors: BTreeMap::new(),
            error: None,
            submitting: false,
            draft_restored: false,
            pending_extra: BTreeMap::new(),
        });
        self.overlay = ActiveOverlay::NewIssue;
        cx.notify();

        let svc = self.service.clone();
        // A draft still being saved, as when the form was closed a moment ago, is read back.
        let saving = self.new_issue_draft_save.take();
        let handle = self.run_tokio(async move {
            if let Some(saving) = saving {
                let _ = saving.await;
            }
            tokio::join!(
                svc.create_issue_types(&project),
                svc.can_create_issues(&project),
                svc.new_issue_draft(&project),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.new_issue_generation != generation {
                    return;
                }
                let Some((types, allowed, draft)) = this.task_output(joined) else {
                    return;
                };
                this.apply_new_issue_start(types, allowed, draft, window, cx);
            });
        })
        .detach();
    }

    /// Shows what opening the form found: the types offered, the permission, and the draft.
    fn apply_new_issue_start(
        &mut self,
        types: Result<Vec<CreateIssueType>, JiraError>,
        allowed: Result<bool, JiraError>,
        draft: Result<Option<CreateIssueRequest>, JiraError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.new_issue.as_mut() else {
            return;
        };
        if let Ok(allowed) = allowed {
            self.create_permission.insert(form.project.clone(), allowed);
        }
        let types = types
            .map(|t| top_level_types(&t))
            .map_err(|e| e.actionable_message());
        let mut preferred = None;
        if let Ok(Some(draft)) = draft {
            let values = values_from_draft(&draft);
            form.summary_input
                .update(cx, |s, cx| s.set_value(values.summary, window, cx));
            form.description_input
                .update(cx, |s, cx| s.set_value(values.description, window, cx));
            form.labels_input
                .update(cx, |s, cx| s.set_value(values.labels, window, cx));
            form.priority = values.priority;
            form.pending_extra = values.extra;
            form.draft_restored = true;
            preferred = draft.issue_type_id;
        }
        let chosen = types.as_ref().ok().and_then(|types| {
            types
                .iter()
                .find(|t| Some(&t.id) == preferred.as_ref())
                .or_else(|| types.iter().find(|t| t.hierarchy_level == Some(0)))
                .or_else(|| types.first())
                .map(|t| t.id.clone())
        });
        form.types = Some(types);
        match chosen {
            Some(id) => self.choose_new_issue_type(id, window, cx),
            None => cx.notify(),
        }
    }

    /// Chooses the issue type `type_id` and loads its fields, which decide what the form asks
    /// for.
    pub(super) fn choose_new_issue_type(
        &mut self,
        type_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.new_issue.as_mut() else {
            return;
        };
        if form.submitting {
            return;
        }
        form.type_id = Some(type_id.clone());
        form.plan = None;
        form.field_errors.clear();
        form.error = None;
        let plan_generation = form.plan_generation.bump();
        let generation = self.new_issue_generation;
        let project = form.project.clone();
        cx.notify();

        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.create_fields(&project, &type_id).await });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.new_issue_generation != generation
                    || this
                        .new_issue
                        .as_ref()
                        .is_none_or(|f| f.plan_generation != plan_generation)
                {
                    return;
                }
                let Some(fields) = this.task_output(joined) else {
                    return;
                };
                this.apply_new_issue_fields(fields, window, cx);
            });
        })
        .detach();
    }

    /// Builds the form for the chosen type's fields, filling in a restored draft's values.
    fn apply_new_issue_fields(
        &mut self,
        fields: Result<Vec<FieldMeta>, JiraError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.new_issue.as_mut() else {
            return;
        };
        let plan = match fields {
            Ok(fields) => plan_new_issue(&fields),
            Err(e) => {
                form.plan = Some(Err(e.actionable_message()));
                cx.notify();
                return;
            }
        };
        if let Some((allowed, _)) = &plan.priority
            && form.priority.as_ref().is_some_and(|p| !allowed.contains(p))
        {
            form.priority = None;
        }
        let entered = form.values(cx).extra;
        form.text_inputs.clear();
        form.choices.clear();
        for field in &plan.extra {
            let value = entered
                .get(&field.key)
                .or_else(|| form.pending_extra.get(&field.key))
                .cloned();
            match &field.input {
                FieldInput::Text => {
                    let input = cx.new(|cx| InputState::new(window, cx));
                    if let Some(value) = value {
                        input.update(cx, |s, cx| s.set_value(value, window, cx));
                    }
                    form.text_inputs.insert(field.key.clone(), input);
                }
                FieldInput::Choice { .. } => {
                    if let Some(value) = value {
                        form.choices.insert(field.key.clone(), value);
                    }
                }
            }
        }
        form.pending_extra.clear();
        form.plan = Some(Ok(plan));
        cx.notify();
    }

    /// Whether the form can send an issue now: online, allowed, its type's fields loaded and
    /// none it cannot set, and nothing already being sent.
    fn new_issue_ready(&self) -> bool {
        let Some(form) = &self.new_issue else {
            return false;
        };
        !self.writes_offline()
            && !form.submitting
            && self.create_permission.get(&form.project) != Some(&false)
            && form.issue_type().is_some()
            && matches!(&form.plan, Some(Ok(plan)) if plan.blocked.is_empty())
    }

    /// Sends the new issue. Jira's answer opens it in a tab and refreshes the project's list,
    /// or shows what is wrong against the fields named, keeping the form open.
    pub(super) fn submit_new_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.new_issue_ready() {
            return;
        }
        let Some(form) = self.new_issue.as_mut() else {
            return;
        };
        let request = form.request(cx);
        let shown = match &form.plan {
            Some(Ok(plan)) => plan.shown(),
            _ => Default::default(),
        };
        form.submitting = true;
        form.field_errors.clear();
        form.error = None;
        let (session, site_id) = (form.session, form.site_id.clone());
        let generation = self.new_issue_generation;
        let view_session = self.session_generation;
        cx.notify();

        let svc = self.service.clone();
        let handle =
            self.run_write(async move { svc.create_issue(session, &site_id, request).await });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.session_generation != view_session {
                    return;
                }
                let Some(result) = this.task_output(joined) else {
                    return;
                };
                let form_open = this.new_issue_generation == generation;
                match result {
                    Ok(issue) => this.show_created_issue(issue, form_open, window, cx),
                    Err(error) => {
                        let Some(form) = this.new_issue.as_mut().filter(|_| form_open) else {
                            this.record_error(error.actionable_message());
                            cx.notify();
                            return;
                        };
                        form.submitting = false;
                        match error {
                            JiraError::Validation {
                                message,
                                field_errors,
                            } => {
                                let (placed, general) = place_field_errors(&field_errors, &shown);
                                form.error = if !general.is_empty() {
                                    Some(general.join("; "))
                                } else if placed.is_empty() {
                                    Some(message)
                                } else {
                                    None
                                };
                                form.field_errors = placed;
                            }
                            other => form.error = Some(other.actionable_message()),
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Closes the form for the issue Jira created, refreshes the list if it shows the issue's
    /// project (keeping the selection), and opens the issue in a tab.
    fn show_created_issue(
        &mut self,
        issue: Issue,
        form_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if form_open {
            self.new_issue = None;
            self.new_issue_generation.bump();
            if self.overlay == ActiveOverlay::NewIssue {
                self.close_overlay(window, cx);
            }
        }
        self.toast_banner = Some(format!("Created {}", issue.key));
        if let ActiveView::Project { key, .. } | ActiveView::Hierarchy(key) = &self.active_view
            && key == &issue.project_key
        {
            self.load_active_view(None, window, cx);
        }
        self.open_issue_in_tab(issue.key, Some(issue.summary), window, cx);
        cx.notify();
    }

    /// Closes the form, keeping what was typed as its project's draft, or discarding the
    /// draft when everything was cleared. An issue being sent keeps the draft the service
    /// saved for it.
    pub(super) fn keep_new_issue_draft(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.new_issue.take() else {
            return;
        };
        self.new_issue_generation.bump();
        if form.submitting {
            return;
        }
        let values = form.values(cx);
        let empty = values.summary.trim().is_empty()
            && values.description.trim().is_empty()
            && values.labels.trim().is_empty();
        let request = form.request(cx);
        let svc = self.service.clone();
        let (session, site_id) = (form.session, form.site_id);
        let saving = self.run_tokio(async move {
            let kept = if empty {
                svc.discard_new_issue_draft(&request.project_key).await
            } else {
                svc.save_new_issue_draft(session, &site_id, &request).await
            };
            if let Err(e) = kept {
                tracing::warn!(error = %e, "could not keep the new issue draft");
            }
        });
        self.new_issue_draft_save = Some(saving);
    }

    pub(super) fn render_new_issue_overlay(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let Some(form) = &self.new_issue else {
            return div().into_any_element();
        };
        let project_name = self
            .projects
            .iter()
            .find(|p| p.key == form.project)
            .map_or_else(|| form.project.to_string(), |p| p.name.clone());
        let note = |selector: &'static str, text: String, color| {
            div()
                .debug_selector(move || selector.to_owned())
                .text_size(px(12.5))
                .text_color(color)
                .child(text)
        };
        let label = |text: &str, required: bool| {
            div()
                .text_size(px(11.5))
                .text_color(pal.text_secondary)
                .child(if required {
                    format!("{text} *")
                } else {
                    text.to_owned()
                })
        };
        let field_error = |key: &str| {
            form.field_errors.get(key).map(|message| {
                let selector = format!("new-issue-field-error-{key}");
                div()
                    .debug_selector(move || selector.clone())
                    .text_size(px(11.5))
                    .text_color(pal.danger)
                    .child(message.clone())
            })
        };

        let mut body = div().flex().flex_col().gap_3();
        let offline = self.writes_offline();
        let forbidden = self.create_permission.get(&form.project) == Some(&false);
        if offline {
            body = body.child(note(
                "new-issue-offline",
                "You're offline. Creating an issue needs Jira, so it can't be sent now; what \
                 you type is kept as a draft for when you're back online."
                    .to_owned(),
                pal.warning_text,
            ));
        } else if forbidden {
            body = body.child(note(
                "new-issue-no-permission",
                format!(
                    "You don't have permission to create issues in {} (Create Issues).",
                    form.project
                ),
                pal.warning_text,
            ));
        }

        match &form.types {
            _ if offline || forbidden => {}
            None => {
                body = body.child(note(
                    "new-issue-loading",
                    "Loading issue types…".to_owned(),
                    pal.text_muted,
                ));
            }
            Some(Err(message)) => {
                body = body.child(note("new-issue-types-error", message.clone(), pal.danger));
            }
            Some(Ok(types)) if types.is_empty() => {
                body = body.child(note(
                    "new-issue-no-types",
                    format!(
                        "{} offers no issue types that can be created here.",
                        form.project
                    ),
                    pal.text_muted,
                ));
            }
            Some(Ok(types)) => {
                let mut chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
                for issue_type in types {
                    let selector = format!("new-issue-type-{}", issue_type.id);
                    let id = issue_type.id.clone();
                    chips = chips.child(
                        div()
                            .debug_selector({
                                let selector = selector.clone();
                                move || selector.clone()
                            })
                            .child(filter_chip(
                                SharedString::from(selector),
                                &issue_type.name,
                                form.type_id.as_ref() == Some(&issue_type.id),
                                pal,
                                cx.listener(move |this, _, window, cx| {
                                    this.choose_new_issue_type(id.clone(), window, cx);
                                }),
                            )),
                    );
                }
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("Issue type", true))
                        .child(chips),
                );
            }
        }

        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label("Summary", true))
                .child(
                    div()
                        .debug_selector(|| "new-issue-summary".to_owned())
                        .child(Input::new(&form.summary_input)),
                )
                .children(field_error("summary")),
        );
        let plan = match &form.plan {
            Some(Ok(plan)) => Some(plan),
            _ => None,
        };
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label(
                    "Description",
                    plan.is_some_and(|p| p.description_required),
                ))
                .child(Textarea::new(&form.description_input))
                .children(field_error("description")),
        );
        if let Some(Err(message)) = &form.plan {
            body = body.child(note("new-issue-fields-error", message.clone(), pal.danger));
        }
        if form.type_id.is_some() && form.plan.is_none() && !offline {
            body = body.child(note(
                "new-issue-fields-loading",
                "Loading the type's fields…".to_owned(),
                pal.text_muted,
            ));
        }
        if let Some(plan) = plan {
            if let Some((priorities, required)) = &plan.priority {
                let mut chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
                for name in priorities {
                    let selector = format!("new-issue-priority-{name}");
                    let chosen = name.clone();
                    chips = chips.child(
                        div()
                            .debug_selector({
                                let selector = selector.clone();
                                move || selector.clone()
                            })
                            .child(filter_chip(
                                SharedString::from(selector),
                                name,
                                form.priority.as_ref() == Some(name),
                                pal,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(form) = this.new_issue.as_mut() {
                                        form.priority = Some(chosen.clone());
                                        form.field_errors.remove("priority");
                                        cx.notify();
                                    }
                                }),
                            )),
                    );
                }
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("Priority", *required))
                        .child(chips)
                        .children(field_error("priority")),
                );
            }
            if let Some(required) = plan.labels {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("Labels", required))
                        .child(Input::new(&form.labels_input))
                        .children(field_error("labels")),
                );
            }
            for field in &plan.extra {
                let mut row = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label(&field.name, true));
                match &field.input {
                    FieldInput::Choice { options, .. } => {
                        let mut chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
                        for option in options {
                            let selector = format!("new-issue-opt-{}-{}", field.key, option.id);
                            let (key, id) = (field.key.clone(), option.id.clone());
                            chips = chips.child(
                                div()
                                    .debug_selector({
                                        let selector = selector.clone();
                                        move || selector.clone()
                                    })
                                    .child(filter_chip(
                                        SharedString::from(selector),
                                        &option.name,
                                        form.choices.get(&field.key) == Some(&option.id),
                                        pal,
                                        cx.listener(move |this, _, _, cx| {
                                            if let Some(form) = this.new_issue.as_mut() {
                                                form.choices.insert(key.clone(), id.clone());
                                                form.field_errors.remove(&key);
                                                cx.notify();
                                            }
                                        }),
                                    )),
                            );
                        }
                        row = row.child(chips);
                    }
                    FieldInput::Text => {
                        if let Some(input) = form.text_inputs.get(&field.key) {
                            row = row.child(Input::new(input).small());
                        }
                    }
                }
                body = body.child(row.children(field_error(&field.key)));
            }
            if !plan.blocked.is_empty() {
                let type_name = form.issue_type().map_or("issue", |t| t.name.as_str());
                body = body.child(note(
                    "new-issue-blocked",
                    blocked_message(type_name, &plan.blocked),
                    pal.warning_text,
                ));
            }
        }
        if let Some(error) = &form.error {
            body = body.child(note("new-issue-error", error.clone(), pal.danger));
        }

        let cancel = Button::new("new-issue-cancel")
            .debug_selector(|| "new-issue-cancel".to_owned())
            .small()
            .label("Cancel")
            .on_click(cx.listener(|this, _, window, cx| {
                this.keep_new_issue_draft(cx);
                this.close_overlay(window, cx);
                cx.notify();
            }));
        let mut footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .items_center()
            .gap_2()
            .child(cancel);
        if !offline && !forbidden {
            footer = footer.child(
                Button::new("new-issue-submit")
                    .debug_selector(|| "new-issue-submit".to_owned())
                    .small()
                    .primary()
                    .label(if form.submitting {
                        "Creating…"
                    } else {
                        "Create"
                    })
                    .disabled(!self.new_issue_ready())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.submit_new_issue(window, cx);
                    })),
            );
        }

        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(pal.overlay_backdrop)
            .flex()
            .items_start()
            .justify_center()
            .pt(px(60.0))
            .child(
                div()
                    .id("new-issue-dialog")
                    .debug_selector(|| "new-issue-dialog".to_owned())
                    .key_context("NewIssue")
                    .w(px(600.0))
                    .max_h(gpui::relative(0.9))
                    .overflow_y_scroll()
                    .p_4()
                    .rounded(px(12.0))
                    .bg(pal.bg_input)
                    .border_1()
                    .border_color(pal.border_control)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_strong)
                                    .child(format!(
                                        "New issue in {project_name} ({})",
                                        form.project
                                    )),
                            )
                            .child(kbd_cap("Esc", pal, &mono)),
                    )
                    .child(body)
                    .child(footer),
            )
            .into_any_element()
    }
}
