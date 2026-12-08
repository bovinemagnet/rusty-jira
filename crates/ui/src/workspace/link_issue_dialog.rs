//! The Link issue dialog (#107), opened from an issue row's menu or a Hierarchy node's menu:
//! the relation, chosen from the site's link types, and the other issue, found by quick
//! lookup. Once Jira has confirmed the link, both issues are refreshed, so the inspector shows
//! it. What it offers and says is worked out in [`crate::link_issue`].

use super::*;
use crate::link_issue::{Relation, link_menu_item, linked_message, pick_target, relations};

/// The Link issue form, open for one issue.
pub(super) struct LinkIssueForm {
    /// The issue the link is made on.
    pub(super) issue: Issue,
    /// The session the issue was loaded under; the link is only ever made there.
    pub(super) session: Generation,
    /// The relations offered, once the link types are listed, or why they could not be.
    pub(super) relations: Option<Result<Vec<Relation>, String>>,
    /// The relation chosen among `relations`.
    pub(super) relation: usize,
    pub(super) target_input: Entity<InputState>,
    /// The lookup's hits for what is typed, other than the issue itself.
    pub(super) hits: Vec<(IssueKey, String)>,
    /// The hit highlighted.
    pub(super) hit: usize,
    /// Bumped on each lookup, so hits for earlier text are dropped.
    pub(super) lookup_generation: Generation,
    /// The issue picked to link to; forgotten when the text changes.
    pub(super) target: Option<(IssueKey, String)>,
    pub(super) error: Option<String>,
    pub(super) submitting: bool,
    _subscription: Subscription,
}

impl WorkspaceView {
    /// The label and state of a menu's Link issue item for an issue in `project`.
    pub(super) fn link_menu_item(&self, project: &ProjectKey) -> (&'static str, bool) {
        link_menu_item(
            self.writes_offline(),
            self.link_permission.get(project).copied(),
        )
    }

    /// Opens the Link issue form for `issue` with focus in the lookup, then lists the site's
    /// link types and asks whether the user may link issues in its project. Offline the form
    /// only says why nothing can be linked.
    pub(super) fn open_link_issue(
        &mut self,
        issue: Issue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.row_menu = None;
        self.hierarchy_menu = None;
        let generation = self.link_generation.bump();
        let target_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Issue key or words from its summary")
        });
        let subscription = cx.subscribe_in(
            &target_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    this.look_up_link_target(query, window, cx);
                }
                InputEvent::PressEnter { .. } => this.pick_link_target(cx),
                _ => {}
            },
        );
        window.focus(&target_input.focus_handle(cx), cx);
        let project = issue.project_key.clone();
        self.link_issue = Some(LinkIssueForm {
            issue,
            session: self.service_session,
            relations: None,
            relation: 0,
            target_input,
            hits: Vec::new(),
            hit: 0,
            lookup_generation: Generation::default(),
            target: None,
            error: None,
            submitting: false,
            _subscription: subscription,
        });
        self.overlay = ActiveOverlay::LinkIssue;
        cx.notify();
        if self.writes_offline() {
            return;
        }

        let svc = self.service.clone();
        let handle =
            self.run_tokio(
                async move { tokio::join!(svc.link_types(), svc.can_link_issues(&project)) },
            );
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.link_generation != generation {
                    return;
                }
                let Some((types, allowed)) = this.task_output(joined) else {
                    return;
                };
                let Some(form) = this.link_issue.as_mut() else {
                    return;
                };
                if let Ok(allowed) = allowed {
                    this.link_permission
                        .insert(form.issue.project_key.clone(), allowed);
                }
                form.relations = Some(
                    types
                        .map(|t| relations(&t))
                        .map_err(|e| e.actionable_message()),
                );
                cx.notify();
            });
        })
        .detach();
    }

    /// Looks up `query` for the issue to link to, forgetting any issue picked for earlier
    /// text. The lookup's hits replace the last ones, unless newer text has been typed.
    fn look_up_link_target(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.link_generation;
        let Some(form) = self.link_issue.as_mut() else {
            return;
        };
        form.target = None;
        form.error = None;
        form.hit = 0;
        let lookup = form.lookup_generation.bump();
        if query.trim().is_empty() {
            form.hits.clear();
            if let Some(task) = self.link_lookup_task.take() {
                task.abort();
            }
            cx.notify();
            return;
        }
        let from = form.issue.key.clone();
        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.quick_lookup(&query, 8).await });
        Self::supersede_read(&mut self.link_lookup_task, handle.abort_handle());
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.link_generation != generation {
                    return;
                }
                let Some(result) = this.task_output(joined) else {
                    return;
                };
                let Some(form) = this
                    .link_issue
                    .as_mut()
                    .filter(|f| f.lookup_generation == lookup)
                else {
                    return;
                };
                match result {
                    Ok((hits, _)) => {
                        form.hits = hits
                            .into_iter()
                            .filter(|i| i.key != from)
                            .map(|i| (i.key, i.summary))
                            .collect();
                        form.hit = 0;
                    }
                    Err(e) => {
                        form.hits.clear();
                        form.error = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Picks the highlighted hit, or failing that a key typed in full, as the issue to link to.
    fn pick_link_target(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.link_issue.as_mut() else {
            return;
        };
        let query = form.target_input.read(cx).value().to_string();
        form.target = pick_target(&query, &form.hits, form.hit, &form.issue.key);
        form.error = form.target.is_none().then(|| {
            format!(
                "Type an issue key, or words from a summary, and choose an issue other than {}.",
                form.issue.key
            )
        });
        cx.notify();
    }

    /// Moves the highlighted lookup hit down, or up when `forward` is false.
    pub(super) fn step_link_hit(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(form) = self.link_issue.as_mut() else {
            return;
        };
        if form.hits.is_empty() {
            return;
        }
        form.hit = if forward {
            (form.hit + 1).min(form.hits.len() - 1)
        } else {
            form.hit.saturating_sub(1)
        };
        cx.notify();
    }

    pub(super) fn on_next_link_relation(
        &mut self,
        _: &NextLinkRelation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_link_relation(true, cx);
    }

    pub(super) fn on_prev_link_relation(
        &mut self,
        _: &PrevLinkRelation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_link_relation(false, cx);
    }

    /// Chooses the next relation offered, or the previous one, wrapping round.
    fn step_link_relation(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(form) = self.link_issue.as_mut().filter(|f| !f.submitting) else {
            return;
        };
        let Some(Ok(relations)) = &form.relations else {
            return;
        };
        let len = relations.len();
        if len == 0 {
            return;
        }
        form.relation = if forward {
            (form.relation + 1) % len
        } else {
            (form.relation + len - 1) % len
        };
        cx.notify();
    }

    pub(super) fn on_submit_link(
        &mut self,
        _: &SubmitLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_link(window, cx);
    }

    /// The link the form would make now, if it can make one: online, allowed, a relation
    /// chosen, an issue picked, and nothing already being sent.
    fn link_ready(&self) -> Option<NewIssueLink> {
        let form = self.link_issue.as_ref()?;
        if self.writes_offline()
            || form.submitting
            || self.link_permission.get(&form.issue.project_key) == Some(&false)
        {
            return None;
        }
        let Some(Ok(relations)) = &form.relations else {
            return None;
        };
        let relation = relations.get(form.relation)?;
        let (other_key, _) = form.target.clone()?;
        Some(NewIssueLink {
            issue_key: form.issue.key.clone(),
            link_type: relation.link_type.clone(),
            direction: relation.direction,
            other_key,
        })
    }

    /// Sends the link. Jira's confirmation closes the form, says what was linked, and
    /// refreshes both issues wherever they are shown; a failure is shown in the form.
    fn submit_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.link_ready() else {
            return;
        };
        let key = link.issue_key.clone();
        if !self.begin_write(&key, cx) {
            return;
        }
        let busy = format!("Linking {key} to {}…", link.other_key);
        self.busy_label = Some(busy.clone());
        let Some(form) = self.link_issue.as_mut() else {
            return;
        };
        form.submitting = true;
        form.error = None;
        let (session, site_id) = (form.session, form.issue.site_id.clone());
        let generation = self.link_generation;
        let view_session = self.session_generation;
        cx.notify();

        let svc = self.service.clone();
        let sent = link.clone();
        let handle = self.run_write(async move { svc.link_issue(session, &site_id, sent).await });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(view_session) {
                    this.drop_stale_write();
                    return;
                }
                this.finish_write(&key, &busy);
                let Some(result) = this.task_output(joined) else {
                    if let Some(form) = this.link_issue.as_mut() {
                        form.submitting = false;
                    }
                    cx.notify();
                    return;
                };
                let form_open = this.link_generation == generation;
                match result {
                    Ok(result) => {
                        if form_open {
                            this.link_issue = None;
                            this.link_generation.bump();
                            if this.overlay == ActiveOverlay::LinkIssue {
                                this.close_overlay(window, cx);
                            }
                        }
                        for issue in result.issue.into_iter().chain(result.other) {
                            this.hierarchy_state.replace_issue(issue.clone());
                            this.replace_issue_in_state(issue);
                        }
                        let (message, warning) = linked_message(&link, result.shown);
                        if warning {
                            this.record_error(message);
                        } else {
                            this.toast_banner = Some(message);
                        }
                    }
                    Err(error) => match this.link_issue.as_mut().filter(|_| form_open) {
                        Some(form) => {
                            form.submitting = false;
                            form.error = Some(error.actionable_message());
                        }
                        None => this.record_error(error.actionable_message()),
                    },
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_link_issue_overlay(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let Some(form) = &self.link_issue else {
            return div().into_any_element();
        };
        let note = |selector: &'static str, text: String, color| {
            div()
                .debug_selector(move || selector.to_owned())
                .text_size(px(12.5))
                .text_color(color)
                .child(text)
        };
        let label = |text: &str| {
            div()
                .text_size(px(11.5))
                .text_color(pal.text_secondary)
                .child(text.to_owned())
        };

        let mut body = div().flex().flex_col().gap_3();
        let offline = self.writes_offline();
        let forbidden = self.link_permission.get(&form.issue.project_key) == Some(&false);
        if offline {
            body = body.child(note(
                "link-offline",
                "You're offline. Linking needs Jira, so nothing can be linked now.".to_owned(),
                pal.warning_text,
            ));
        } else if forbidden {
            body = body.child(note(
                "link-no-permission",
                format!(
                    "You don't have permission to link issues in {} (Link Issues).",
                    form.issue.project_key
                ),
                pal.warning_text,
            ));
        }

        match &form.relations {
            _ if offline || forbidden => {}
            None => {
                body = body.child(note(
                    "link-loading",
                    "Loading link types…".to_owned(),
                    pal.text_muted,
                ));
            }
            Some(Err(message)) => {
                body = body.child(note("link-types-error", message.clone(), pal.danger));
            }
            Some(Ok(relations)) => {
                let mut chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
                for (at, relation) in relations.iter().enumerate() {
                    let selector = format!("link-rel-{at}");
                    chips = chips.child(
                        div()
                            .debug_selector({
                                let selector = selector.clone();
                                move || selector.clone()
                            })
                            .child(filter_chip(
                                SharedString::from(selector),
                                relation.label(),
                                at == form.relation,
                                pal,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(form) =
                                        this.link_issue.as_mut().filter(|f| !f.submitting)
                                    {
                                        form.relation = at;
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
                        .child(label(&format!("{} …", form.issue.key)))
                        .child(chips),
                );
            }
        }

        let mut hits = div().flex().flex_col().gap(px(2.0));
        for (at, (key, summary)) in form.hits.iter().enumerate() {
            let selector = format!("link-hit-{key}");
            hits = hits.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .px_2()
                    .py_1()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(at == form.hit, |el| el.bg(pal.bg_selected))
                    .flex()
                    .flex_row()
                    .gap_2()
                    .text_size(px(12.5))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(form) = this.link_issue.as_mut() {
                            form.hit = at;
                        }
                        this.pick_link_target(cx);
                    }))
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_color(pal.text_strong)
                            .child(key.to_string()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(pal.text_secondary)
                            .child(summary.clone()),
                    ),
            );
        }
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label("Issue to link to"))
                .child(
                    div()
                        .debug_selector(|| "link-target".to_owned())
                        .child(Input::new(&form.target_input)),
                )
                .child(hits),
        );
        if let Some((key, summary)) = &form.target {
            let relation = match &form.relations {
                Some(Ok(relations)) => relations
                    .get(form.relation)
                    .map_or("", |r| r.label())
                    .to_owned(),
                _ => String::new(),
            };
            body = body.child(note(
                "link-picked",
                format!("{} {relation} {key} {summary}", form.issue.key)
                    .trim_end()
                    .to_owned(),
                pal.text_strong,
            ));
        }
        if let Some(error) = &form.error {
            body = body.child(note("link-error", error.clone(), pal.danger));
        }

        let cancel = Button::new("link-cancel")
            .debug_selector(|| "link-cancel".to_owned())
            .small()
            .label("Cancel")
            .on_click(cx.listener(|this, _, window, cx| {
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
                Button::new("link-submit")
                    .debug_selector(|| "link-submit".to_owned())
                    .small()
                    .primary()
                    .label(if form.submitting {
                        "Linking…"
                    } else {
                        "Link"
                    })
                    .disabled(self.link_ready().is_none())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.submit_link(window, cx);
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
                    .id("link-issue-dialog")
                    .debug_selector(|| "link-issue-dialog".to_owned())
                    .key_context("LinkIssue")
                    .w(px(560.0))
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
                                    .truncate()
                                    .child(format!(
                                        "Link {}: {}",
                                        form.issue.key, form.issue.summary
                                    )),
                            )
                            .child(kbd_cap("Esc", pal, &mono)),
                    )
                    .child(body)
                    .child(
                        div()
                            .debug_selector(|| "link-keys".to_owned())
                            .text_size(px(11.0))
                            .text_color(pal.text_muted)
                            .child(format!(
                                "{} / {} relation · Up / Down and Enter choose the issue · {} link",
                                shortcut_label("secondary-alt-up"),
                                shortcut_label("secondary-alt-down"),
                                shortcut_label("secondary-enter"),
                            )),
                    )
                    .child(footer),
            )
            .into_any_element()
    }
}
