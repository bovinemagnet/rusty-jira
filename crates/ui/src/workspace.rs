//! Main GPUI three-pane Jira workspace view (PRD Sections 5, 6, 8, 9, 10, 13).

use crate::actions::*;
use crate::adf_view::render_adf_value;
use chrono::{DateTime, Utc};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::{ActiveTheme, Disableable, Sizable, Theme, ThemeMode};
use rusty_jira_adf::AdfDocument;
use rusty_jira_application::{ConnectionSnapshot, IssueDetailBundle, WorkspaceService};
use rusty_jira_credentials::SecretToken;
use rusty_jira_domain::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::runtime::Handle as TokioHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveView {
    MyWork,
    Recent,
    Favourites,
    Project {
        key: ProjectKey,
        only_open: bool,
    },
    SavedView {
        id: SavedViewId,
        name: String,
        jql: String,
    },
    CustomJql(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorTab {
    Description,
    Comments,
    Related,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveOverlay {
    None,
    QuickLookup,
    ContentSearch,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentSearchMode {
    LocalFts5,
    LiveJql,
}

#[derive(Debug, Clone)]
struct OpenIssueTab {
    key: IssueKey,
    summary: String,
    dirty: bool,
}

#[derive(Debug, Clone)]
struct ConflictState {
    baseline: Issue,
    patch: IssuePatch,
    fields: Vec<String>,
    message: String,
}

#[derive(Debug, Clone)]
struct PendingTransitionPrompt {
    issue_key: IssueKey,
    transition: Transition,
    selected_resolution: String,
}

pub struct WorkspaceView {
    service: Arc<WorkspaceService>,
    tokio: TokioHandle,
    focus_handle: FocusHandle,
    list_focus_handle: FocusHandle,
    list_scroll: UniformListScrollHandle,

    // Connection & global state
    connection: Option<ConnectionSnapshot>,
    coverage: Option<IndexCoverage>,
    sidebar_collapsed: bool,
    density: ListDensity,
    dark_mode: bool,
    busy_label: Option<String>,
    error_banner: Option<String>,
    toast_banner: Option<String>,
    close_tab_warning: Option<IssueKey>,

    // Navigation & lists
    projects: Vec<Project>,
    saved_views: Vec<SavedView>,
    recent_issues: Vec<RecentIssue>,
    favourite_keys: Vec<IssueKey>,
    active_view: ActiveView,
    status_filter: String,
    sort: (SortField, SortDirection),

    // Centre ticket list
    issues: Vec<Issue>,
    issues_source: DataSource,
    next_page_token: Option<String>,
    selected_index: Option<usize>,
    list_generation: Generation,
    detail_generation: Generation,
    search_generation: Generation,

    // Multi-tab Inspector
    open_tabs: Vec<OpenIssueTab>,
    active_tab_key: Option<IssueKey>,
    active_detail: Option<IssueDetailBundle>,
    inspector_tab: InspectorTab,
    editing_description: bool,
    conflict_state: Option<ConflictState>,
    pending_transition: Option<PendingTransitionPrompt>,

    // Overlays
    overlay: ActiveOverlay,
    quick_lookup_hits: Vec<Issue>,
    quick_lookup_source: DataSource,
    content_search_mode: ContentSearchMode,
    content_search_literal: bool,
    content_search_field: Option<SearchFieldKind>,
    content_search_response: Option<SearchResponse>,
    live_search_issues: Vec<Issue>,

    // Settings draft state
    settings_cache_policy: CachePolicy,
    settings_allow_offline: bool,

    // Input entities
    jql_input: Entity<InputState>,
    local_filter_input: Entity<InputState>,
    quick_lookup_input: Entity<InputState>,
    content_search_input: Entity<InputState>,
    summary_input: Entity<InputState>,
    labels_input: Entity<InputState>,
    description_input: Entity<TextareaState>,
    comment_input: Entity<TextareaState>,
    save_view_name_input: Entity<InputState>,
    settings_url_input: Entity<InputState>,
    settings_email_input: Entity<InputState>,
    settings_token_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl WorkspaceView {
    pub fn new(
        service: Arc<WorkspaceService>,
        tokio: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let jql_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Enter JQL (e.g. project = ARCH AND statusCategory != Done)…")
        });
        let local_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter loaded tickets (Ctrl+F)…"));
        let quick_lookup_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Jump to issue key (ARCH-124) or search title…")
        });
        let content_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                "Search summaries, descriptions & comments (e.g. deadlock, com.example.Service)…",
            )
        });
        let summary_input = cx.new(|cx| InputState::new(window, cx).placeholder("Issue summary…"));
        let labels_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("comma, separated, labels"));
        let description_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Description text…")
                .rows(6)
        });
        let comment_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Add a comment… (draft retained on failure)")
                .rows(3)
        });
        let save_view_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Save current JQL as…"));
        let settings_url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://your-org.atlassian.net"));
        let settings_email_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("you@company.com"));
        let settings_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Atlassian API token (stored in OS keyring only)")
                .masked(true)
        });

        let mut subscriptions = Vec::new();

        // Enter in JQL bar runs live JQL
        subscriptions.push(cx.subscribe_in(
            &jql_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let jql = input.read(cx).value().to_string();
                    if !jql.trim().is_empty() {
                        this.active_view = ActiveView::CustomJql(jql.clone());
                        this.load_custom_jql(jql, None, window, cx);
                    }
                }
            },
        ));

        // Typing in quick lookup triggers live local+server lookup
        subscriptions.push(cx.subscribe_in(
            &quick_lookup_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let q = input.read(cx).value().to_string();
                    this.run_quick_lookup(q, window, cx);
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(first) = this.quick_lookup_hits.first().cloned() {
                        this.overlay = ActiveOverlay::None;
                        this.open_issue_in_tab(first.key, Some(first.summary), window, cx);
                    }
                }
                _ => {}
            },
        ));

        // Typing / Enter in Content Search triggers FTS5 or Live JQL search
        subscriptions.push(cx.subscribe_in(
            &content_search_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    let q = input.read(cx).value().to_string();
                    this.run_content_search(q, window, cx);
                }
            },
        ));

        // Mark active tab dirty when user edits summary/labels/description
        for input_ent in [&summary_input, &labels_input] {
            subscriptions.push(cx.subscribe(input_ent, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.mark_active_tab_dirty(true);
                    cx.notify();
                }
            }));
        }
        subscriptions.push(
            cx.subscribe(&description_input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.editing_description {
                    this.mark_active_tab_dirty(true);
                    cx.notify();
                }
            }),
        );

        let mut view = Self {
            service,
            tokio,
            focus_handle: cx.focus_handle(),
            list_focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            connection: None,
            coverage: None,
            sidebar_collapsed: false,
            density: ListDensity::Compact,
            dark_mode: true,
            busy_label: Some("Loading workspace…".into()),
            error_banner: None,
            toast_banner: None,
            close_tab_warning: None,
            projects: Vec::new(),
            saved_views: Vec::new(),
            recent_issues: Vec::new(),
            favourite_keys: Vec::new(),
            active_view: ActiveView::Project {
                key: ProjectKey::new("ARCH"),
                only_open: false,
            },
            status_filter: "All".into(),
            sort: (SortField::Updated, SortDirection::Desc),
            issues: Vec::new(),
            issues_source: DataSource::LocalCache,
            next_page_token: None,
            selected_index: None,
            list_generation: Generation::default(),
            detail_generation: Generation::default(),
            search_generation: Generation::default(),
            open_tabs: Vec::new(),
            active_tab_key: None,
            active_detail: None,
            inspector_tab: InspectorTab::Description,
            editing_description: false,
            conflict_state: None,
            pending_transition: None,
            overlay: ActiveOverlay::None,
            quick_lookup_hits: Vec::new(),
            quick_lookup_source: DataSource::LocalCache,
            content_search_mode: ContentSearchMode::LocalFts5,
            content_search_literal: false,
            content_search_field: None,
            content_search_response: None,
            live_search_issues: Vec::new(),
            settings_cache_policy: CachePolicy::FullSelectedProjects,
            settings_allow_offline: true,
            jql_input,
            local_filter_input,
            quick_lookup_input,
            content_search_input,
            summary_input,
            labels_input,
            description_input,
            comment_input,
            save_view_name_input,
            settings_url_input,
            settings_email_input,
            settings_token_input,
            _subscriptions: subscriptions,
        };

        view.bootstrap_load(window, cx);
        view
    }

    // -------------------------------------------------------------------------
    // Async Tokio Bridge Helpers (ADR-006: never block UI thread!)
    // -------------------------------------------------------------------------

    fn run_tokio<T, Fut>(&self, fut: Fut) -> tokio::task::JoinHandle<T>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = T> + Send + 'static,
    {
        self.tokio.spawn(fut)
    }

    fn bootstrap_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            let conn = svc.connection_snapshot().await;
            let projects = svc.list_projects().await.unwrap_or_default();
            let saved_views = svc.list_saved_views().await.unwrap_or_default();
            let recents = svc.list_recent_issues(15).await.unwrap_or_default();
            let favs = svc.list_favourite_issues().await.unwrap_or_default();
            let coverage = svc.index_coverage().await.ok();
            let prefs = svc.load_preferences().await.unwrap_or_default();
            (conn, projects, saved_views, recents, favs, coverage, prefs)
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok((conn, projects, saved_views, recents, favs, coverage, prefs)) = handle.await
            else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.settings_cache_policy = conn.site.cache_config.policy;
                this.settings_allow_offline = conn.site.cache_config.allow_offline_reads;
                if !conn.is_demo {
                    let url = conn.site.base_url.clone();
                    this.settings_url_input
                        .update(cx, |s, cx| s.set_value(url, window, cx));
                    if let AuthMode::PersonalApiToken { ref email } = conn.site.auth_mode {
                        let em = email.clone();
                        this.settings_email_input
                            .update(cx, |s, cx| s.set_value(em, window, cx));
                    }
                }
                this.connection = Some(conn);
                this.projects = projects;
                this.saved_views = saved_views;
                this.recent_issues = recents;
                this.favourite_keys = favs;
                this.coverage = coverage;
                this.density = prefs.density;
                this.sidebar_collapsed = prefs.sidebar_collapsed;
                this.busy_label = None;

                if let Some(first_proj) = this.projects.first().cloned() {
                    this.select_project(first_proj.key, false, window, cx);
                } else {
                    this.select_my_work(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_project(
        &mut self,
        project_key: ProjectKey,
        only_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_view = ActiveView::Project {
            key: project_key.clone(),
            only_open,
        };
        let jql = {
            let mut b = rusty_jira_search::JqlBuilder::new().project(&project_key);
            if only_open {
                b = b.status_not_done();
            }
            if self.status_filter != "All" {
                b = b.status(&self.status_filter);
            }
            b.order_by(self.sort.0, self.sort.1).build()
        };
        self.jql_input
            .update(cx, |s, cx| s.set_value(jql, window, cx));
        self.load_active_view(None, window, cx);
    }

    fn select_my_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_view = ActiveView::MyWork;
        self.jql_input.update(cx, |s, cx| {
            s.set_value(
                "assignee = currentUser() AND resolution IS EMPTY ORDER BY updated DESC",
                window,
                cx,
            )
        });
        self.load_active_view(None, window, cx);
    }

    fn load_active_view(
        &mut self,
        next_page_token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let req_gen = self.list_generation.bump();
        let append = next_page_token.is_some();
        self.busy_label = Some("Loading tickets…".into());
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let view = self.active_view.clone();
        let status_filter = self.status_filter.clone();
        let sort = self.sort;

        let handle = self.run_tokio(async move {
            let page_res = match view {
                ActiveView::Project { key, only_open } => {
                    let st = if status_filter == "All" {
                        None
                    } else {
                        Some(status_filter.as_str())
                    };
                    svc.load_project_issues(&key, st, only_open, sort, next_page_token)
                        .await
                }
                ActiveView::MyWork => svc.load_my_work(next_page_token).await,
                ActiveView::SavedView { jql, .. } | ActiveView::CustomJql(jql) => {
                    svc.load_issues_by_jql(&jql, None, next_page_token).await
                }
                ActiveView::Recent => match svc.list_recent_issues(50).await {
                    Ok(recents) => {
                        let mut issues = Vec::new();
                        for r in recents {
                            if let Ok(bundle) = svc.load_issue_detail(&r.issue_key).await {
                                issues.push(bundle.issue);
                            }
                        }
                        Ok(IssuePage {
                            issues,
                            next_page_token: None,
                            is_last: true,
                            total_approx: None,
                            source: DataSource::LocalCache,
                        })
                    }
                    Err(e) => Err(e),
                },
                ActiveView::Favourites => match svc.list_favourite_issues().await {
                    Ok(keys) => {
                        let mut issues = Vec::new();
                        for k in keys {
                            if let Ok(bundle) = svc.load_issue_detail(&k).await {
                                issues.push(bundle.issue);
                            }
                        }
                        Ok(IssuePage {
                            issues,
                            next_page_token: None,
                            is_last: true,
                            total_approx: None,
                            source: DataSource::LocalCache,
                        })
                    }
                    Err(e) => Err(e),
                },
            };
            let cov = svc.index_coverage().await.ok();
            (page_res, cov)
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok((res, cov)) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // Discard stale response (ADR-006)
                if this.list_generation != req_gen {
                    return;
                }
                this.busy_label = None;
                this.coverage = cov;
                match res {
                    Ok(page) => {
                        this.issues_source = page.source;
                        this.next_page_token = if page.is_last {
                            None
                        } else {
                            page.next_page_token
                        };
                        if append {
                            this.issues.extend(page.issues);
                        } else {
                            this.issues = page.issues;
                            if !this.issues.is_empty() && this.active_tab_key.is_none() {
                                this.selected_index = Some(0);
                                let first = this.issues[0].clone();
                                this.open_issue_in_tab(first.key, Some(first.summary), window, cx);
                            }
                        }
                    }
                    Err(e) => {
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_custom_jql(
        &mut self,
        jql: String,
        next_page_token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_view = ActiveView::CustomJql(jql);
        self.load_active_view(next_page_token, window, cx);
    }

    fn open_issue_in_tab(
        &mut self,
        key: IssueKey,
        summary_hint: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open_tabs.iter().any(|t| t.key == key) {
            self.open_tabs.push(OpenIssueTab {
                key: key.clone(),
                summary: summary_hint.unwrap_or_else(|| key.as_str().to_owned()),
                dirty: false,
            });
        }
        self.active_tab_key = Some(key.clone());
        self.editing_description = false;
        self.conflict_state = None;
        self.pending_transition = None;
        self.close_tab_warning = None;

        let req_gen = self.detail_generation.bump();
        self.busy_label = Some(format!("Loading {key}…"));
        cx.notify();

        let svc = self.service.clone();
        let key_for_task = key.clone();
        let handle = self.run_tokio(async move {
            let detail = svc.load_issue_detail(&key_for_task).await;
            let recents = svc.list_recent_issues(15).await.unwrap_or_default();
            (detail, recents)
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok((res, recents)) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // Discard stale detail responses when rapidly pressing Up/Down (FR-04)
                if this.detail_generation != req_gen {
                    return;
                }
                this.busy_label = None;
                this.recent_issues = recents;
                match res {
                    Ok(bundle) => {
                        if let Some(tab) = this
                            .open_tabs
                            .iter_mut()
                            .find(|t| t.key == bundle.issue.key)
                        {
                            tab.summary = bundle.issue.summary.clone();
                            tab.dirty = false;
                        }
                        this.populate_inspector_inputs(&bundle, window, cx);
                        this.active_detail = Some(bundle);
                    }
                    Err(e) => {
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn populate_inspector_inputs(
        &mut self,
        bundle: &IssueDetailBundle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sum = bundle.issue.summary.clone();
        let labels = bundle.issue.labels.join(", ");
        let desc_plain = bundle
            .issue
            .description_adf
            .as_ref()
            .and_then(|v| AdfDocument::from_value(v.clone()).ok())
            .map(|d| d.extract_plain_text())
            .unwrap_or_default();

        // Restore any retained comment draft (FR-07)
        let comment_draft = bundle
            .drafts
            .iter()
            .find(|d| d.kind == DraftKind::Comment)
            .and_then(|d| serde_json::from_str::<serde_json::Value>(&d.payload_json).ok())
            .and_then(|v| {
                v.get("text")
                    .and_then(|t| t.as_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_default();

        self.summary_input
            .update(cx, |s, cx| s.set_value(sum, window, cx));
        self.labels_input
            .update(cx, |s, cx| s.set_value(labels, window, cx));
        self.description_input
            .update(cx, |s, cx| s.set_value(desc_plain, window, cx));
        self.comment_input
            .update(cx, |s, cx| s.set_value(comment_draft, window, cx));
    }

    fn save_active_edits(
        &mut self,
        force_overwrite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bundle) = self.active_detail.clone() else {
            return;
        };
        let baseline = bundle.issue.clone();
        let new_summary = self.summary_input.read(cx).value().trim().to_owned();
        let new_labels: Vec<String> = self
            .labels_input
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let new_desc_adf = if self.editing_description {
            let text = self.description_input.read(cx).value().to_string();
            match baseline
                .description_adf
                .as_ref()
                .and_then(|v| AdfDocument::from_value(v.clone()).ok())
            {
                Some(mut existing) => {
                    if existing.is_plain_editable() {
                        let _ = existing.replace_plain_text_lossless(&text);
                        Some(existing.into_value())
                    } else {
                        // Lossless safeguard: append paragraph rather than overwriting unknown nodes
                        let _ = existing.append_paragraph(&text);
                        Some(existing.into_value())
                    }
                }
                None => Some(AdfDocument::from_plain_text(&text).into_value()),
            }
        } else {
            baseline.description_adf.clone()
        };

        let patch = IssuePatch::diff(
            &baseline,
            &new_summary,
            baseline.priority.as_ref().map(|p| p.name.as_str()),
            &new_labels,
            new_desc_adf,
        );

        if patch.is_empty() {
            self.toast_banner = Some("No unsaved changes.".into());
            cx.notify();
            return;
        }

        self.submit_issue_patch(baseline, patch, force_overwrite, window, cx);
    }

    fn submit_issue_patch(
        &mut self,
        baseline: Issue,
        patch: IssuePatch,
        force_overwrite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy_label = Some(format!("Saving {}…", baseline.key));
        self.error_banner = None;
        self.conflict_state = None;
        cx.notify();

        let svc = self.service.clone();
        let patch_clone = patch.clone();
        let baseline_clone = baseline.clone();
        let handle = self.run_tokio(async move {
            svc.save_issue_patch(&baseline_clone, patch_clone, force_overwrite)
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy_label = None;
                match res {
                    Ok(updated) => {
                        this.replace_issue_in_state(updated.clone());
                        this.editing_description = false;
                        this.mark_active_tab_dirty(false);
                        this.toast_banner = Some(format!("Saved {}", updated.key));
                        this.open_issue_in_tab(updated.key, Some(updated.summary), window, cx);
                    }
                    Err(JiraError::Conflict { message, fields }) => {
                        this.conflict_state = Some(ConflictState {
                            baseline,
                            patch,
                            fields,
                            message,
                        });
                    }
                    Err(e) => {
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn trigger_transition(
        &mut self,
        transition: Transition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bundle) = self.active_detail.as_ref() else {
            return;
        };
        let required = transition.required_fields();
        if !required.is_empty() {
            let default_res = required
                .first()
                .and_then(|f| f.allowed_values.first())
                .cloned()
                .unwrap_or_else(|| "Done".into());
            self.pending_transition = Some(PendingTransitionPrompt {
                issue_key: bundle.issue.key.clone(),
                transition,
                selected_resolution: default_res,
            });
            cx.notify();
            return;
        }
        let req = TransitionRequest {
            transition_id: transition.id,
            fields: BTreeMap::new(),
            comment_adf: None,
        };
        self.execute_transition_request(bundle.issue.key.clone(), req, window, cx);
    }

    fn execute_transition_request(
        &mut self,
        issue_key: IssueKey,
        request: TransitionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy_label = Some(format!("Transitioning {issue_key}…"));
        self.error_banner = None;
        self.pending_transition = None;
        cx.notify();

        let svc = self.service.clone();
        let key_clone = issue_key.clone();
        let handle =
            self.run_tokio(async move { svc.execute_transition(&key_clone, request).await });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy_label = None;
                match res {
                    Ok(updated) => {
                        this.replace_issue_in_state(updated.clone());
                        this.toast_banner =
                            Some(format!("{} moved to {}", updated.key, updated.status.name));
                        this.open_issue_in_tab(updated.key, Some(updated.summary), window, cx);
                    }
                    Err(e) => {
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(issue) = self.active_detail.as_ref().map(|d| d.issue.clone()) else {
            return;
        };
        let text = self.comment_input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }

        self.busy_label = Some(format!("Posting comment on {}…", issue.key));
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.add_comment(&issue, &text).await });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy_label = None;
                match res {
                    Ok(comment) => {
                        if let Some(detail) = this.active_detail.as_mut() {
                            detail.comments.push(comment);
                            detail.issue.comment_count += 1;
                        }
                        this.comment_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.toast_banner = Some("Comment posted.".into());
                    }
                    Err(e) => {
                        // FR-07: Draft is intentionally preserved in input + SQLite!
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_quick_lookup(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let req_gen = self.search_generation.bump();
        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.quick_lookup(&query, 12).await });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, _, cx| {
                if this.search_generation != req_gen {
                    return;
                }
                if let Ok((hits, source)) = res {
                    this.quick_lookup_hits = hits;
                    this.quick_lookup_source = source;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn run_content_search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let req_gen = self.search_generation.bump();
        let mode = self.content_search_mode;
        let filter = SearchFilter {
            field_kind: self.content_search_field,
            literal_substring: self.content_search_literal,
            limit: 50,
            ..Default::default()
        };
        let svc = self.service.clone();

        let handle = self.run_tokio(async move {
            match mode {
                ContentSearchMode::LocalFts5 => svc
                    .local_content_search(&query, &filter)
                    .await
                    .map(|resp| (Some(resp), Vec::new())),
                ContentSearchMode::LiveJql => {
                    if query.trim().is_empty() {
                        return Ok((None, Vec::new()));
                    }
                    let jql = rusty_jira_search::JqlBuilder::new()
                        .text_contains(&query)
                        .order_by(SortField::Updated, SortDirection::Desc)
                        .build();
                    svc.load_issues_by_jql(&jql, None, None)
                        .await
                        .map(|page| (None, page.issues))
                }
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, _, cx| {
                if this.search_generation != req_gen {
                    return;
                }
                match res {
                    Ok((fts_opt, live)) => {
                        this.content_search_response = fts_opt;
                        this.live_search_issues = live;
                    }
                    Err(e) => {
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sync_active_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_key = match &self.active_view {
            ActiveView::Project { key, .. } => key.clone(),
            _ => match self.projects.first() {
                Some(p) => p.key.clone(),
                None => return,
            },
        };
        self.busy_label = Some(format!("Syncing {project_key}…"));
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let pk = project_key.clone();
        let handle = self.run_tokio(async move {
            let report = svc.sync_project_now(&pk, false).await;
            let cov = svc.index_coverage().await.ok();
            (report, cov)
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok((res, cov)) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy_label = None;
                this.coverage = cov;
                match res {
                    Ok(report) => {
                        this.toast_banner = Some(format!(
                            "Synced {}: {} issues, {} comments",
                            project_key, report.issues_synced, report.comments_synced
                        ));
                        this.load_active_view(None, window, cx);
                    }
                    Err(e) => {
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn connect_jira_from_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.settings_url_input.read(cx).value().to_string();
        let email = self.settings_email_input.read(cx).value().to_string();
        let token = SecretToken::new(self.settings_token_input.read(cx).value().to_string());
        let cache_cfg = CacheConfig {
            policy: self.settings_cache_policy,
            allow_offline_reads: self.settings_allow_offline,
            ..Default::default()
        };

        self.busy_label = Some("Verifying Jira credentials…".into());
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.connect_personal_token(&url, &email, token, cache_cfg)
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy_label = None;
                match res {
                    Ok(snap) => {
                        this.settings_token_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.toast_banner = Some(format!(
                            "Connected to {} as {}",
                            snap.site.display_name, snap.identity.display_name
                        ));
                        this.overlay = ActiveOverlay::None;
                        this.open_tabs.clear();
                        this.active_tab_key = None;
                        this.active_detail = None;
                        this.bootstrap_load(window, cx);
                    }
                    Err(e) => {
                        this.error_banner = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn purge_and_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.sign_out_and_purge().await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(()) => {
                        this.open_tabs.clear();
                        this.active_tab_key = None;
                        this.active_detail = None;
                        this.issues.clear();
                        this.overlay = ActiveOverlay::None;
                        this.toast_banner =
                            Some("Cleared local cache, FTS5 index, and OS credentials.".into());
                        this.bootstrap_load(window, cx);
                    }
                    Err(e) => this.error_banner = Some(e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn replace_issue_in_state(&mut self, updated: Issue) {
        if let Some(slot) = self.issues.iter_mut().find(|i| i.id == updated.id) {
            *slot = updated.clone();
        }
        if let Some(detail) = self.active_detail.as_mut()
            && detail.issue.id == updated.id
        {
            detail.issue = updated;
        }
    }

    fn mark_active_tab_dirty(&mut self, dirty: bool) {
        if let Some(active) = &self.active_tab_key
            && let Some(tab) = self.open_tabs.iter_mut().find(|t| &t.key == active)
        {
            tab.dirty = dirty;
        }
    }

    fn close_tab(
        &mut self,
        key: IssueKey,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_dirty = self
            .open_tabs
            .iter()
            .find(|t| t.key == key)
            .is_some_and(|t| t.dirty);
        if is_dirty && !force {
            self.close_tab_warning = Some(key);
            cx.notify();
            return;
        }
        self.close_tab_warning = None;
        self.open_tabs.retain(|t| t.key != key);
        if self.active_tab_key.as_ref() == Some(&key) {
            if let Some(next) = self.open_tabs.last().cloned() {
                self.open_issue_in_tab(next.key, Some(next.summary), window, cx);
            } else {
                self.active_tab_key = None;
                self.active_detail = None;
            }
        }
        cx.notify();
    }

    fn filtered_issues(&self, cx: &App) -> Vec<Issue> {
        let q = self
            .local_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        if q.is_empty() {
            return self.issues.clone();
        }
        self.issues
            .iter()
            .filter(|i| {
                i.key.as_str().to_lowercase().contains(&q)
                    || i.summary.to_lowercase().contains(&q)
                    || i.status.name.to_lowercase().contains(&q)
                    || i.assignee
                        .as_ref()
                        .is_some_and(|a| a.display_name.to_lowercase().contains(&q))
            })
            .cloned()
            .collect()
    }

    fn copy_active_issue_link(&mut self, cx: &mut Context<Self>) {
        let Some(issue) = self.active_detail.as_ref().map(|d| &d.issue) else {
            return;
        };
        let base = self
            .connection
            .as_ref()
            .map(|c| c.site.base_url.as_str())
            .unwrap_or("https://demo.atlassian.net");
        let text = format!("{} — {}", issue.key, issue.browser_url(base));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast_banner = Some(format!("Copied {} link to clipboard", issue.key));
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Action Handlers (PRD Section 5.2 Keyboard Shortcuts)
    // -------------------------------------------------------------------------

    fn on_open_quick_lookup(
        &mut self,
        _: &OpenQuickLookup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = ActiveOverlay::QuickLookup;
        self.quick_lookup_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.run_quick_lookup(String::new(), window, cx);
        let fh = self.quick_lookup_input.focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    fn on_open_content_search(
        &mut self,
        _: &OpenContentSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = ActiveOverlay::ContentSearch;
        let q = self.content_search_input.read(cx).value().to_string();
        self.run_content_search(q, window, cx);
        let fh = self.content_search_input.focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    fn on_focus_local_filter(
        &mut self,
        _: &FocusLocalFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fh = self.local_filter_input.focus_handle(cx);
        window.focus(&fh, cx);
    }

    fn on_select_next(&mut self, _: &SelectNextIssue, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.filtered_issues(cx);
        if list.is_empty() {
            return;
        }
        let next = match self.selected_index {
            Some(i) => (i + 1).min(list.len() - 1),
            None => 0,
        };
        self.selected_index = Some(next);
        self.list_scroll
            .scroll_to_item(next, gpui::ScrollStrategy::Nearest);
        let item = list[next].clone();
        self.open_issue_in_tab(item.key, Some(item.summary), window, cx);
    }

    fn on_select_prev(&mut self, _: &SelectPrevIssue, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.filtered_issues(cx);
        if list.is_empty() {
            return;
        }
        let prev = match self.selected_index {
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        self.selected_index = Some(prev);
        self.list_scroll
            .scroll_to_item(prev, gpui::ScrollStrategy::Nearest);
        let item = list[prev].clone();
        self.open_issue_in_tab(item.key, Some(item.summary), window, cx);
    }

    fn on_open_selected(
        &mut self,
        _: &OpenSelectedIssue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.filtered_issues(cx);
        if let Some(idx) = self.selected_index
            && let Some(item) = list.get(idx).cloned()
        {
            self.open_issue_in_tab(item.key, Some(item.summary), window, cx);
        }
    }

    fn on_close_active_tab(
        &mut self,
        _: &CloseActiveTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(key) = self.active_tab_key.clone() {
            self.close_tab(key, false, window, cx);
        }
    }

    fn on_save_active_edit(
        &mut self,
        _: &SaveActiveEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_active_edits(false, window, cx);
    }

    fn on_copy_issue_link(
        &mut self,
        _: &CopyIssueLink,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_active_issue_link(cx);
    }

    fn on_dismiss_overlay(
        &mut self,
        _: &DismissOverlay,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = ActiveOverlay::None;
        self.pending_transition = None;
        self.close_tab_warning = None;
        self.error_banner = None;
        self.toast_banner = None;
        cx.notify();
    }

    fn on_toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        cx.notify();
    }

    fn on_refresh(&mut self, _: &RefreshWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_active_project(window, cx);
    }

    fn on_open_settings(&mut self, _: &OpenSettings, _window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = ActiveOverlay::Settings;
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Render Sub-Sections
    // -------------------------------------------------------------------------

    fn render_top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let site_label = self
            .connection
            .as_ref()
            .map(|c| c.site.display_name.clone())
            .unwrap_or_else(|| "Rusty Jira".into());
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);
        let is_demo = self.connection.as_ref().is_some_and(|c| c.is_demo);

        div()
            .h(px(44.0))
            .w_full()
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("toggle-sidebar")
                            .ghost()
                            .small()
                            .label(if self.sidebar_collapsed { "☰" } else { "◧" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar_collapsed = !this.sidebar_collapsed;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child("Rusty Jira"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("/ {site_label}")),
                    )
                    .when(is_demo, |el| {
                        el.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(theme.secondary)
                                .text_xs()
                                .text_color(theme.info)
                                .child("DEMO"),
                        )
                    })
                    .when(is_offline, |el| {
                        el.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(theme.warning)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.background)
                                .child("OFFLINE"),
                        )
                    }),
            )
            .child(
                // Quick lookup trigger (discoverable without keyboard — PRD Section 5.2)
                div()
                    .id("top-quick-lookup")
                    .w(px(340.0))
                    .h(px(28.0))
                    .px_3()
                    .rounded_md()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.on_open_quick_lookup(&OpenQuickLookup, window, cx);
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Search anything or jump to key…"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Ctrl+K"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("open-content-search")
                            .ghost()
                            .small()
                            .label("Content Search")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_open_content_search(&OpenContentSearch, window, cx);
                            })),
                    )
                    .child(
                        Button::new("sync-now")
                            .ghost()
                            .small()
                            .label("Sync")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.sync_active_project(window, cx);
                            })),
                    )
                    .child(
                        Button::new("toggle-offline")
                            .ghost()
                            .small()
                            .label(if is_offline { "Go Online" } else { "Offline" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let target = !is_offline;
                                let svc = this.service.clone();
                                let h = this.run_tokio(async move {
                                    svc.set_offline(target).await;
                                    svc.connection_snapshot().await
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    if let Ok(snap) = h.await {
                                        let _ = this.update_in(cx, |this, _, cx| {
                                            this.connection = Some(snap);
                                            this.toast_banner = Some(if target {
                                                "Offline mode enabled: cached reads allowed, writes disabled."
                                                    .into()
                                            } else {
                                                "Online mode restored.".into()
                                            });
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new("toggle-theme")
                            .ghost()
                            .small()
                            .label(if self.dark_mode { "Light" } else { "Dark" })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dark_mode = !this.dark_mode;
                                let mode = if this.dark_mode {
                                    ThemeMode::Dark
                                } else {
                                    ThemeMode::Light
                                };
                                Theme::change(mode, Some(window), cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("open-settings")
                            .outline()
                            .small()
                            .label("Settings")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.overlay = ActiveOverlay::Settings;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut sidebar = div()
            .id("workspace-sidebar")
            .w(px(230.0))
            .h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_2()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .overflow_y_scroll();

        // MY WORK section
        sidebar = sidebar.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(section_heading("MY WORK", cx))
                .child(self.sidebar_item(
                    "nav-my-work",
                    "Assigned to me",
                    matches!(self.active_view, ActiveView::MyWork),
                    cx.listener(|this, _, window, cx| this.select_my_work(window, cx)),
                    cx,
                ))
                .child(self.sidebar_item(
                    "nav-recent",
                    &format!("Recent ({})", self.recent_issues.len()),
                    matches!(self.active_view, ActiveView::Recent),
                    cx.listener(|this, _, window, cx| {
                        this.active_view = ActiveView::Recent;
                        this.load_active_view(None, window, cx);
                    }),
                    cx,
                ))
                .child(self.sidebar_item(
                    "nav-favourites",
                    &format!("Favourites ({})", self.favourite_keys.len()),
                    matches!(self.active_view, ActiveView::Favourites),
                    cx.listener(|this, _, window, cx| {
                        this.active_view = ActiveView::Favourites;
                        this.load_active_view(None, window, cx);
                    }),
                    cx,
                )),
        );

        // PROJECTS section
        let mut projects_col = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(section_heading("PROJECTS", cx));

        for proj in &self.projects {
            let pk = proj.key.clone();
            let pk_open = proj.key.clone();
            let pk_fav = proj.key.clone();
            let is_fav = proj.is_favourite;
            let is_active_all = matches!(
                &self.active_view,
                ActiveView::Project { key, only_open: false } if key == &proj.key
            );
            let is_active_open = matches!(
                &self.active_view,
                ActiveView::Project { key, only_open: true } if key == &proj.key
            );
            let is_selected_project = is_active_all || is_active_open;

            projects_col = projects_col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if is_active_all {
                        theme.secondary
                    } else {
                        theme.transparent
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("proj-{}", proj.key)))
                            .flex_1()
                            .cursor_pointer()
                            .text_sm()
                            .font_weight(if is_selected_project {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(format!("{} · {}", proj.key, proj.name))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_project(pk.clone(), false, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("proj-fav-{}", proj.key)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(if is_fav {
                                theme.warning
                            } else {
                                theme.muted_foreground
                            })
                            .child(if is_fav { "★" } else { "☆" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let svc = this.service.clone();
                                let k = pk_fav.clone();
                                let h = this.run_tokio(async move {
                                    let _ = svc.toggle_project_favourite(&k, !is_fav).await;
                                    svc.list_projects().await.unwrap_or_default()
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    if let Ok(projs) = h.await {
                                        let _ = this.update_in(cx, |this, _, cx| {
                                            this.projects = projs;
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            })),
                    ),
            );

            if is_selected_project {
                projects_col = projects_col.child(div().pl_4().child(self.sidebar_item(
                    SharedString::from(format!("proj-open-{}", proj.key)),
                    "↳ Open tickets",
                    is_active_open,
                    cx.listener(move |this, _, window, cx| {
                        this.select_project(pk_open.clone(), true, window, cx);
                    }),
                    cx,
                )));
            }
        }
        sidebar = sidebar.child(projects_col);

        // SAVED SEARCHES section
        let mut views_col = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(section_heading("SAVED SEARCHES", cx));
        for view in &self.saved_views {
            let vid = view.id.clone();
            let vname = view.name.clone();
            let vjql = view.jql.clone();
            let active =
                matches!(&self.active_view, ActiveView::SavedView { id, .. } if id == &view.id);
            views_col = views_col.child(self.sidebar_item(
                SharedString::from(format!("sv-{}", view.id)),
                &view.name,
                active,
                cx.listener(move |this, _, window, cx| {
                    this.active_view = ActiveView::SavedView {
                        id: vid.clone(),
                        name: vname.clone(),
                        jql: vjql.clone(),
                    };
                    let q = vjql.clone();
                    this.jql_input
                        .update(cx, |s, cx| s.set_value(q, window, cx));
                    this.load_active_view(None, window, cx);
                }),
                cx,
            ));
        }

        // Quick save current JQL view input
        views_col = views_col.child(
            div()
                .flex()
                .flex_row()
                .gap_1()
                .mt_1()
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&self.save_view_name_input).small()),
                )
                .child(
                    Button::new("save-view-btn")
                        .ghost()
                        .small()
                        .label("+")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let name = this.save_view_name_input.read(cx).value().trim().to_owned();
                            let jql = this.jql_input.read(cx).value().trim().to_owned();
                            if name.is_empty() || jql.is_empty() {
                                return;
                            }
                            let svc = this.service.clone();
                            let h = this.run_tokio(async move {
                                let _ = svc.save_view(&name, &jql, None).await;
                                svc.list_saved_views().await.unwrap_or_default()
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                if let Ok(views) = h.await {
                                    let _ = this.update_in(cx, |this, window, cx| {
                                        this.saved_views = views;
                                        this.save_view_name_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                        this.toast_banner = Some("Saved search view.".into());
                                        cx.notify();
                                    });
                                }
                            })
                            .detach();
                        })),
                ),
        );

        sidebar = sidebar.child(views_col);
        sidebar.into_any_element()
    }

    fn sidebar_item(
        &self,
        id: impl Into<gpui::ElementId>,
        label: &str,
        active: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .text_sm()
            .bg(if active {
                theme.secondary
            } else {
                theme.transparent
            })
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(theme.foreground)
            .child(label.to_owned())
            .on_click(on_click)
            .into_any_element()
    }

    fn render_issue_list_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let filtered = self.filtered_issues(cx);
        let row_count = filtered.len();
        let density = self.density;
        let selected_idx = self.selected_index;
        let active_key = self.active_tab_key.clone();

        let view_title = match &self.active_view {
            ActiveView::MyWork => "My Work · Assigned to me".to_owned(),
            ActiveView::Recent => "Recent Issues".to_owned(),
            ActiveView::Favourites => "Favourite Issues".to_owned(),
            ActiveView::Project { key, only_open } => {
                if *only_open {
                    format!("{key} / Open issues")
                } else {
                    format!("{key} / All issues")
                }
            }
            ActiveView::SavedView { name, .. } => format!("Saved: {name}"),
            ActiveView::CustomJql(_) => "JQL Search Results".to_owned(),
        };

        let source_label = match self.issues_source {
            DataSource::LiveServer => "Live Jira",
            DataSource::LocalCache => "Cached (Local)",
            DataSource::DemoSeed => "Demo Seed",
        };

        let status_chips = ["All", "To Do", "In Progress", "In Review", "Done"];
        let mut status_bar = div().flex().flex_row().flex_wrap().items_center().gap_1();
        for st in status_chips {
            let active = self.status_filter == st;
            let st_owned = st.to_owned();
            status_bar = status_bar.child(
                Button::new(SharedString::from(format!("st-chip-{st}")))
                    .small()
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.ghost())
                    .label(st)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.status_filter = st_owned.clone();
                        this.load_active_view(None, window, cx);
                    })),
            );
        }

        let list_entity = cx.entity().clone();
        let issues_for_list = Arc::new(filtered);

        let virtual_list = uniform_list(
            "issue-virtual-list",
            row_count,
            move |range, _window, cx| {
                let theme = cx.theme();
                range
                    .map(|idx| {
                        let issue = &issues_for_list[idx];
                        let is_selected =
                            selected_idx == Some(idx) || active_key.as_ref() == Some(&issue.key);
                        let key_click = issue.key.clone();
                        let sum_click = issue.summary.clone();
                        let entity = list_entity.clone();

                        let status_color = match issue.status.category {
                            StatusCategory::ToDo => theme.muted_foreground,
                            StatusCategory::InProgress => theme.info,
                            StatusCategory::Done => theme.success,
                            StatusCategory::Unknown => theme.muted_foreground,
                        };

                        let row_height = match density {
                            ListDensity::Compact => px(38.0),
                            ListDensity::Comfortable => px(56.0),
                        };

                        div()
                            .id(SharedString::from(format!("issue-row-{idx}")))
                            .h(row_height)
                            .w_full()
                            .px_3()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .border_b_1()
                            .border_color(theme.border)
                            .bg(if is_selected {
                                theme.secondary
                            } else {
                                theme.background
                            })
                            .cursor_pointer()
                            .on_click(move |_, window, cx| {
                                entity.update(cx, |this, cx| {
                                    this.selected_index = Some(idx);
                                    this.open_issue_in_tab(
                                        key_click.clone(),
                                        Some(sum_click.clone()),
                                        window,
                                        cx,
                                    );
                                });
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family("monospace")
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.primary)
                                                    .child(issue.key.as_str().to_owned()),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(theme.foreground)
                                                    .truncate()
                                                    .child(issue.summary.clone()),
                                            ),
                                    )
                                    .child(
                                        // Status uses BOTH colour indicator AND text label (PRD Section 5.1)
                                        div()
                                            .px_2()
                                            .py(px(1.0))
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(status_color)
                                            .text_xs()
                                            .text_color(status_color)
                                            .child(issue.status.name.clone()),
                                    ),
                            )
                            .when(density == ListDensity::Comfortable, |el| {
                                let assignee = issue
                                    .assignee
                                    .as_ref()
                                    .map(|a| a.display_name.as_str())
                                    .unwrap_or("Unassigned");
                                let prio = issue
                                    .priority
                                    .as_ref()
                                    .map(|p| p.name.as_str())
                                    .unwrap_or("—");
                                el.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_3()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{} · {} · {}",
                                            issue.issue_type.name, prio, assignee
                                        ))
                                        .child(format_relative_time(issue.updated_at)),
                                )
                            })
                    })
                    .collect()
            },
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
        .w_full();

        div()
            .w(px(460.0))
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.background)
            .key_context("IssueList")
            .track_focus(&self.list_focus_handle)
            .child(
                // Pane header
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(view_title),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("{row_count} · {source_label}")),
                                    )
                                    .child(
                                        Button::new("toggle-density")
                                            .ghost()
                                            .small()
                                            .label(if self.density == ListDensity::Compact {
                                                "Compact"
                                            } else {
                                                "Comfortable"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.density = match this.density {
                                                    ListDensity::Compact => {
                                                        ListDensity::Comfortable
                                                    }
                                                    ListDensity::Comfortable => {
                                                        ListDensity::Compact
                                                    }
                                                };
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    // JQL bar + Run button (FR-09)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(div().flex_1().child(Input::new(&self.jql_input).small()))
                            .child(
                                Button::new("run-jql")
                                    .outline()
                                    .small()
                                    .label("JQL")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let q = this.jql_input.read(cx).value().to_string();
                                        if !q.trim().is_empty() {
                                            this.load_custom_jql(q, None, window, cx);
                                        }
                                    })),
                            ),
                    )
                    // Local subset filter (clearly distinguished from server JQL)
                    .child(Input::new(&self.local_filter_input).small())
                    .child(status_bar),
            )
            .child(if row_count == 0 {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("No tickets match the current view or filter.")
                    .into_any_element()
            } else {
                virtual_list.into_any_element()
            })
            .when_some(self.next_page_token.clone(), |el, token| {
                el.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .flex()
                        .justify_center()
                        .child(
                            Button::new("load-more-issues")
                                .outline()
                                .small()
                                .label("Load next page from Jira")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.load_active_view(Some(token.clone()), window, cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_inspector_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();

        // Multi-tab bar (FR-13)
        let mut tab_bar = div()
            .id("inspector-tab-bar")
            .h(px(34.0))
            .w_full()
            .px_2()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .overflow_x_scroll();

        for tab in &self.open_tabs {
            let is_active = self.active_tab_key.as_ref() == Some(&tab.key);
            let open_key = tab.key.clone();
            let close_key = tab.key.clone();
            let tab_label = if tab.dirty {
                format!("• {}", tab.key)
            } else {
                tab.key.as_str().to_owned()
            };

            tab_bar = tab_bar.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(if is_active {
                        theme.background
                    } else {
                        theme.transparent
                    })
                    .border_1()
                    .border_color(if is_active {
                        theme.border
                    } else {
                        theme.transparent
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-open-{}", tab.key)))
                            .cursor_pointer()
                            .text_xs()
                            .font_family("monospace")
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(tab_label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_issue_in_tab(open_key.clone(), None, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-close-{}", tab.key)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("×")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_tab(close_key.clone(), false, window, cx);
                            })),
                    ),
            );
        }

        let Some(bundle) = self.active_detail.as_ref() else {
            return div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .bg(theme.background)
                .child(tab_bar)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Select a ticket from the list or press Ctrl+K to jump by key."),
                )
                .into_any_element();
        };

        let issue = &bundle.issue;
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);
        let is_fav = self.favourite_keys.contains(&issue.key);
        let base_url = self
            .connection
            .as_ref()
            .map(|c| c.site.base_url.clone())
            .unwrap_or_else(|| "https://demo.atlassian.net".into());
        let browse_url = issue.browser_url(&base_url);
        let key_for_fav = issue.key.clone();

        // Transitions row (FR-06)
        let mut transitions_row = div().flex().flex_row().flex_wrap().items_center().gap_1();
        transitions_row = transitions_row.child(
            div()
                .px_2()
                .py(px(2.0))
                .rounded_sm()
                .bg(theme.primary)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.primary_foreground)
                .child(format!("Status: {}", issue.status.name)),
        );
        for tr in &bundle.transitions {
            let tr_clone = tr.clone();
            transitions_row = transitions_row.child(
                Button::new(SharedString::from(format!("tr-{}", tr.id)))
                    .outline()
                    .small()
                    .disabled(is_offline)
                    .label(format!("→ {}", tr.name))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.trigger_transition(tr_clone.clone(), window, cx);
                    })),
            );
        }

        // Priority selector chips (FR-05)
        let current_prio = issue
            .priority
            .as_ref()
            .map(|p| p.name.as_str())
            .unwrap_or("Medium");
        let mut prio_row = div().flex().flex_row().items_center().gap_1().child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Priority:"),
        );
        for prio in ["Highest", "High", "Medium", "Low"] {
            let active = current_prio.eq_ignore_ascii_case(prio);
            let p_owned = prio.to_owned();
            let baseline = issue.clone();
            prio_row = prio_row.child(
                Button::new(SharedString::from(format!("prio-{prio}")))
                    .small()
                    .disabled(is_offline)
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.ghost())
                    .label(prio)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.submit_issue_patch(
                            baseline.clone(),
                            IssuePatch {
                                priority_name: Some(p_owned.clone()),
                                ..Default::default()
                            },
                            false,
                            window,
                            cx,
                        );
                    })),
            );
        }

        // Assignee selector chips (FR-05)
        let mut assignee_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Assignee:"),
            );
        for user in &bundle.assignable_users {
            let active = issue
                .assignee
                .as_ref()
                .is_some_and(|a| a.account_id == user.account_id);
            let uid = user.account_id.clone();
            let baseline = issue.clone();
            assignee_row = assignee_row.child(
                Button::new(SharedString::from(format!("assign-{}", user.account_id)))
                    .small()
                    .disabled(is_offline)
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.ghost())
                    .label(user.display_name.clone())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.submit_issue_patch(
                            baseline.clone(),
                            IssuePatch {
                                assignee_account_id: Some(Some(uid.clone())),
                                ..Default::default()
                            },
                            false,
                            window,
                            cx,
                        );
                    })),
            );
        }

        // Sub-tab switcher: Description | Comments | Related | History
        let sub_tabs = div()
            .flex()
            .flex_row()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .pb_2()
            .child(self.inspector_tab_btn("Description", InspectorTab::Description, cx))
            .child(self.inspector_tab_btn(
                &format!("Comments ({})", bundle.comments.len()),
                InspectorTab::Comments,
                cx,
            ))
            .child(self.inspector_tab_btn(
                &format!("Related ({})", issue.links.len()),
                InspectorTab::Related,
                cx,
            ))
            .child(self.inspector_tab_btn(
                &format!("History ({})", bundle.history.len()),
                InspectorTab::History,
                cx,
            ));

        let sub_tab_body: AnyElement = match self.inspector_tab {
            InspectorTab::Description => {
                let is_plain_editable = issue
                    .description_adf
                    .as_ref()
                    .and_then(|v| AdfDocument::from_value(v.clone()).ok())
                    .is_none_or(|d| d.is_plain_editable());

                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(if is_plain_editable {
                                        "ADF Description (plain-editable)"
                                    } else {
                                        "Rich ADF Document (lossless view; edits append safely or open in Jira)"
                                    }),
                            )
                            .child(
                                Button::new("toggle-desc-edit")
                                    .ghost()
                                    .small()
                                    .disabled(is_offline)
                                    .label(if self.editing_description {
                                        "Preview ADF"
                                    } else if is_plain_editable {
                                        "Edit Description"
                                    } else {
                                        "Append Note (Lossless)"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.editing_description = !this.editing_description;
                                        if this.editing_description
                                            && let Some(d) = this.active_detail.as_ref()
                                        {
                                            let plain_ok = d
                                                .issue
                                                .description_adf
                                                .as_ref()
                                                .and_then(|v| {
                                                    AdfDocument::from_value(v.clone()).ok()
                                                })
                                                .is_none_or(|doc| doc.is_plain_editable());
                                            if !plain_ok {
                                                this.description_input.update(cx, |s, cx| {
                                                    s.set_value("", window, cx);
                                                });
                                            }
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(if self.editing_description {
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(Textarea::new(&self.description_input))
                            .child(
                                Button::new("save-desc-btn")
                                    .primary()
                                    .small()
                                    .label("Save Description (Ctrl+S)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_active_edits(false, window, cx);
                                    })),
                            )
                            .into_any_element()
                    } else {
                        render_adf_value(issue.description_adf.as_ref(), cx)
                    })
                    .into_any_element()
            }
            InspectorTab::Comments => {
                let mut col = div().flex().flex_col().gap_3();
                for c in &bundle.comments {
                    col = col.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .text_xs()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(c.author.display_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(format_relative_time(c.updated_at)),
                                    ),
                            )
                            .child(render_adf_value(Some(&c.body_adf), cx)),
                    );
                }
                col = col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(Textarea::new(&self.comment_input))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().text_color(theme.muted_foreground).child(
                                    if is_offline {
                                        "Offline: submit saves draft locally"
                                    } else {
                                        "Draft automatically retained if submit fails"
                                    },
                                ))
                                .child(
                                    Button::new("submit-comment")
                                        .primary()
                                        .small()
                                        .label("Add Comment")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit_comment(window, cx);
                                        })),
                                ),
                        ),
                );
                col.into_any_element()
            }
            InspectorTab::Related => {
                let mut col = div().flex().flex_col().gap_2();
                if issue.links.is_empty() {
                    col = col.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("No linked issues."),
                    );
                } else {
                    for lnk in &issue.links {
                        let k = lnk.target_key.clone();
                        let s = lnk.target_summary.clone();
                        col = col.child(
                            div()
                                .id(SharedString::from(format!("lnk-{}", lnk.id)))
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .text_sm()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(lnk.relation.clone()),
                                        )
                                        .child(
                                            div()
                                                .font_family("monospace")
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.primary)
                                                .child(lnk.target_key.as_str().to_owned()),
                                        )
                                        .child(lnk.target_summary.clone()),
                                )
                                .when_some(lnk.target_status.clone(), |el, st| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(st),
                                    )
                                }),
                        );
                    }
                }
                if !issue.custom_fields.is_empty() {
                    col = col.child(
                        div()
                            .mt_2()
                            .pt_2()
                            .border_t_1()
                            .border_color(theme.border)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_heading("PRESERVED CUSTOM FIELDS (READ-ONLY)", cx))
                            .children(issue.custom_fields.iter().map(|(k, v)| {
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{k}: {v}"))
                            })),
                    );
                }
                col.into_any_element()
            }
            InspectorTab::History => {
                let mut col = div().flex().flex_col().gap_2();
                if bundle.history.is_empty() {
                    col = col.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("No changelog entries loaded."),
                    );
                } else {
                    for entry in &bundle.history {
                        let author = entry
                            .author
                            .as_ref()
                            .map(|a| a.display_name.as_str())
                            .unwrap_or("System");
                        let summary_line = entry
                            .items
                            .iter()
                            .map(|it| {
                                format!(
                                    "{}: {} → {}",
                                    it.field,
                                    it.from_string.as_deref().unwrap_or("∅"),
                                    it.to_string.as_deref().unwrap_or("∅")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("; ");
                        col = col.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .child(format!(
                                    "{author} ({}) — {summary_line}",
                                    format_relative_time(entry.created_at)
                                )),
                        );
                    }
                }
                col.into_any_element()
            }
        };

        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(tab_bar)
            .when_some(self.close_tab_warning.clone(), |el, warn_key| {
                el.child(
                    div()
                        .px_3()
                        .py_2()
                        .bg(theme.warning)
                        .text_color(theme.background)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Tab {warn_key} has unsaved edits. Close anyway?")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    Button::new("discard-close-tab")
                                        .danger()
                                        .small()
                                        .label("Discard & Close")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_tab(warn_key.clone(), true, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("cancel-close-tab")
                                        .ghost()
                                        .small()
                                        .label("Keep Open")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.close_tab_warning = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .id("inspector-body-scroll")
                    .flex_1()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .overflow_y_scroll()
                    // Inspector top metadata header
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_family("monospace")
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.primary)
                                            .child(issue.key.as_str().to_owned()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "{} · Last verified {}",
                                                issue.issue_type.name,
                                                format_relative_time(issue.fetched_at)
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_1()
                                    .child(
                                        Button::new("fav-issue")
                                            .ghost()
                                            .small()
                                            .label(if is_fav { "★ Fav" } else { "☆ Fav" })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let svc = this.service.clone();
                                                let k = key_for_fav.clone();
                                                let h = this.run_tokio(async move {
                                                    let _ = svc.toggle_favourite_issue(&k).await;
                                                    svc.list_favourite_issues().await.unwrap_or_default()
                                                });
                                                cx.spawn_in(window, async move |this, cx| {
                                                    if let Ok(favs) = h.await {
                                                        let _ = this.update_in(cx, |this, _, cx| {
                                                            this.favourite_keys = favs;
                                                            cx.notify();
                                                        });
                                                    }
                                                })
                                                .detach();
                                            })),
                                    )
                                    .child(
                                        Button::new("copy-link")
                                            .ghost()
                                            .small()
                                            .label("Copy Link")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.copy_active_issue_link(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("open-in-jira")
                                            .outline()
                                            .small()
                                            .label("Open in Jira ↗")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Err(e) = open::that(&browse_url) {
                                                    this.error_banner = Some(format!(
                                                        "Failed to launch browser: {e}"
                                                    ));
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    )
                    // Editable summary + save button
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.summary_input)))
                            .child(
                                Button::new("save-edits")
                                    .primary()
                                    .small()
                                    .disabled(is_offline)
                                    .label("Save (Ctrl+S)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_active_edits(false, window, cx);
                                    })),
                            ),
                    )
                    // Conflict banner if server changed concurrently (ADR-008)
                    .when_some(self.conflict_state.clone(), |el, conflict| {
                        let key_reload = conflict.baseline.key.clone();
                        el.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.danger)
                                .bg(theme.secondary)
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.danger)
                                        .child(format!(
                                            "Conflict on {:?}: {}",
                                            conflict.fields, conflict.message
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(
                                            Button::new("reload-conflict")
                                                .outline()
                                                .small()
                                                .label("Reload Server State")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.conflict_state = None;
                                                    this.open_issue_in_tab(
                                                        key_reload.clone(),
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("force-overwrite")
                                                .danger()
                                                .small()
                                                .label("Overwrite Server")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.submit_issue_patch(
                                                        conflict.baseline.clone(),
                                                        conflict.patch.clone(),
                                                        true,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                ),
                        )
                    })
                    // Workflow transitions bar (FR-06)
                    .child(transitions_row)
                    // Required transition fields inline prompt (FR-06)
                    .when_some(self.pending_transition.clone(), |el, prompt| {
                        let allowed = prompt
                            .transition
                            .required_fields()
                            .first()
                            .map(|f| f.allowed_values.clone())
                            .unwrap_or_else(|| vec!["Done".into(), "Won't Do".into()]);
                        let mut choices = div().flex().flex_row().gap_1();
                        for opt in allowed {
                            let active = prompt.selected_resolution == opt;
                            let opt_c = opt.clone();
                            choices = choices.child(
                                Button::new(SharedString::from(format!("res-opt-{opt}")))
                                    .small()
                                    .when(active, |b| b.primary())
                                    .when(!active, |b| b.outline())
                                    .label(opt)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(p) = this.pending_transition.as_mut() {
                                            p.selected_resolution = opt_c.clone();
                                            cx.notify();
                                        }
                                    })),
                            );
                        }
                        let prompt_confirm = prompt.clone();
                        el.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.primary)
                                .bg(theme.secondary)
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!(
                                            "Transition '{}' requires Resolution:",
                                            prompt.transition.name
                                        )),
                                )
                                .child(choices)
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .child(
                                            Button::new("confirm-transition")
                                                .primary()
                                                .small()
                                                .label("Confirm Transition")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    let req = TransitionRequest {
                                                        transition_id: prompt_confirm
                                                            .transition
                                                            .id
                                                            .clone(),
                                                        fields: BTreeMap::from([(
                                                            "resolution".into(),
                                                            serde_json::json!({
                                                                "name": prompt_confirm.selected_resolution
                                                            }),
                                                        )]),
                                                        comment_adf: None,
                                                    };
                                                    this.execute_transition_request(
                                                        prompt_confirm.issue_key.clone(),
                                                        req,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("cancel-transition")
                                                .ghost()
                                                .small()
                                                .label("Cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.pending_transition = None;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    })
                    .child(prio_row)
                    .child(assignee_row)
                    // Labels field
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Labels:"),
                            )
                            .child(div().flex_1().child(Input::new(&self.labels_input).small())),
                    )
                    .child(sub_tabs)
                    .child(sub_tab_body),
            )
            .into_any_element()
    }

    fn inspector_tab_btn(
        &self,
        label: &str,
        target: InspectorTab,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.inspector_tab == target;
        Button::new(SharedString::from(format!("insp-tab-{label}")))
            .small()
            .when(active, |b| b.primary())
            .when(!active, |b| b.ghost())
            .label(label.to_owned())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.inspector_tab = target;
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let conn_str = match self.connection.as_ref() {
            Some(c) if c.offline => "Offline (Cached reads only)".to_owned(),
            Some(c) if c.is_demo => format!("Demo · {}", c.identity.display_name),
            Some(c) => format!("Connected · {}", c.identity.display_name),
            None => "Starting…".to_owned(),
        };
        let cov_str = match self.coverage.as_ref() {
            Some(cov) => {
                let sync_age = cov
                    .last_sync_at
                    .map(format_relative_time)
                    .unwrap_or_else(|| "never".into());
                format!(
                    "Indexed: {} issues, {} comments · Last sync: {} · Policy: {:?}",
                    cov.indexed_issues, cov.indexed_comments, sync_age, cov.policy
                )
            }
            None => "Index not ready".into(),
        };

        div()
            .h(px(28.0))
            .w_full()
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .bg(theme.title_bar)
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(div().text_color(theme.foreground).child(conn_str))
                    .child(div().text_color(theme.muted_foreground).child(cov_str)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .when_some(self.busy_label.clone(), |el, msg| {
                        el.child(div().text_color(theme.info).child(msg))
                    })
                    .when_some(self.toast_banner.clone(), |el, msg| {
                        el.child(div().text_color(theme.success).child(msg))
                    })
                    .when_some(self.error_banner.clone(), |el, msg| {
                        el.child(div().text_color(theme.danger).child(msg))
                    }),
            )
            .into_any_element()
    }

    fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.overlay {
            ActiveOverlay::None => None,
            ActiveOverlay::QuickLookup => Some(self.render_quick_lookup_modal(cx)),
            ActiveOverlay::ContentSearch => Some(self.render_content_search_modal(cx)),
            ActiveOverlay::Settings => Some(self.render_settings_modal(cx)),
        }
    }

    fn render_quick_lookup_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let source_badge = match self.quick_lookup_source {
            DataSource::LiveServer => "Live Jira fallback",
            DataSource::LocalCache => "Local cache",
            DataSource::DemoSeed => "Demo",
        };

        let mut list = div()
            .id("ql-results-scroll")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(340.0))
            .overflow_y_scroll();
        for issue in &self.quick_lookup_hits {
            let k = issue.key.clone();
            let s = issue.summary.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("ql-{}", issue.key)))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(theme.secondary)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.overlay = ActiveOverlay::None;
                        this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .font_family("monospace")
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.primary)
                                    .text_sm()
                                    .child(issue.key.as_str().to_owned()),
                            )
                            .child(div().text_sm().child(issue.summary.clone())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(issue.status.name.clone()),
                    ),
            );
        }

        modal_backdrop(
            div()
                .w(px(580.0))
                .p_4()
                .rounded_lg()
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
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
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Quick Lookup ({source_badge})")),
                        )
                        .child(
                            Button::new("close-ql")
                                .ghost()
                                .small()
                                .label("Esc")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overlay = ActiveOverlay::None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(Input::new(&self.quick_lookup_input))
                .child(list)
                .into_any_element(),
            cx,
        )
    }

    fn render_content_search_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let is_local = self.content_search_mode == ContentSearchMode::LocalFts5;

        let mut results_col = div()
            .id("cs-results-scroll")
            .flex()
            .flex_col()
            .gap_2()
            .max_h(px(420.0))
            .overflow_y_scroll();

        if is_local {
            if let Some(resp) = &self.content_search_response {
                results_col = results_col.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "Local SQLite FTS5: {} matches across {} indexed issues / {} comments (comments complete: {}){}",
                            resp.total_matched,
                            resp.coverage.indexed_issues,
                            resp.coverage.indexed_comments,
                            if resp.coverage.comments_complete { "yes" } else { "partial" },
                            if resp.stale { " · STALE CACHE" } else { "" }
                        )),
                );
                for hit in &resp.hits {
                    let k = hit.issue_key.clone();
                    let s = hit.summary.clone();
                    let mut excerpts_el = div().flex().flex_col().gap_1();
                    for ex in hit.excerpts.iter().take(3) {
                        let origin = match ex.field {
                            SearchFieldKind::Key => "Key".to_owned(),
                            SearchFieldKind::Summary => "Summary".to_owned(),
                            SearchFieldKind::Description => "Description".to_owned(),
                            SearchFieldKind::Comment => {
                                format!("Comment ({})", ex.author.as_deref().unwrap_or("author"))
                            }
                        };
                        excerpts_el = excerpts_el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("[{origin}] {}", ex.snippet)),
                        );
                    }
                    results_col = results_col.child(
                        div()
                            .id(SharedString::from(format!("fts-hit-{}", hit.issue_key)))
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.secondary)
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.overlay = ActiveOverlay::None;
                                this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .font_family("monospace")
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(theme.primary)
                                                    .text_sm()
                                                    .child(hit.issue_key.as_str().to_owned()),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(hit.summary.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(hit.status_name.clone()),
                                    ),
                            )
                            .child(excerpts_el),
                    );
                }
            }
        } else {
            results_col =
                results_col.child(div().text_xs().text_color(theme.muted_foreground).child(
                    format!(
                        "Live Jira JQL text search (separate from local index): {} hits",
                        self.live_search_issues.len()
                    ),
                ));
            for issue in &self.live_search_issues {
                let k = issue.key.clone();
                let s = issue.summary.clone();
                results_col = results_col.child(
                    div()
                        .id(SharedString::from(format!("live-hit-{}", issue.key)))
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.overlay = ActiveOverlay::None;
                            this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                        }))
                        .child(format!("{} — {}", issue.key, issue.summary))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(issue.status.name.clone()),
                        ),
                );
            }
        }

        modal_backdrop(
            div()
                .w(px(740.0))
                .p_4()
                .rounded_lg()
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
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
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    Button::new("mode-local-fts")
                                        .small()
                                        .when(is_local, |b| b.primary())
                                        .when(!is_local, |b| b.ghost())
                                        .label("Local Index (FTS5)")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.content_search_mode = ContentSearchMode::LocalFts5;
                                            let q = this
                                                .content_search_input
                                                .read(cx)
                                                .value()
                                                .to_string();
                                            this.run_content_search(q, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("mode-live-jql")
                                        .small()
                                        .when(!is_local, |b| b.primary())
                                        .when(is_local, |b| b.ghost())
                                        .label("Live Jira Text (JQL)")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.content_search_mode = ContentSearchMode::LiveJql;
                                            let q = this
                                                .content_search_input
                                                .read(cx)
                                                .value()
                                                .to_string();
                                            this.run_content_search(q, window, cx);
                                        })),
                                )
                                .when(is_local, |el| {
                                    el.child(
                                        Button::new("toggle-literal")
                                            .small()
                                            .when(self.content_search_literal, |b| b.primary())
                                            .when(!self.content_search_literal, |b| b.outline())
                                            .label("Literal substring")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.content_search_literal =
                                                    !this.content_search_literal;
                                                let q = this
                                                    .content_search_input
                                                    .read(cx)
                                                    .value()
                                                    .to_string();
                                                this.run_content_search(q, window, cx);
                                            })),
                                    )
                                }),
                        )
                        .child(
                            Button::new("close-cs")
                                .ghost()
                                .small()
                                .label("Esc")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overlay = ActiveOverlay::None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(Input::new(&self.content_search_input))
                .child(results_col)
                .into_any_element(),
            cx,
        )
    }

    fn render_settings_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let policy = self.settings_cache_policy;

        modal_backdrop(
            div()
                .w(px(560.0))
                .p_4()
                .rounded_lg()
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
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
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Settings & Jira Cloud Connection"),
                        )
                        .child(
                            Button::new("close-settings")
                                .ghost()
                                .small()
                                .label("Esc")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overlay = ActiveOverlay::None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(section_heading("JIRA CLOUD CONNECTION (PERSONAL API TOKEN)", cx))
                .child(Input::new(&self.settings_url_input))
                .child(Input::new(&self.settings_email_input))
                .child(Input::new(&self.settings_token_input))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Tokens are stored exclusively in OS keyring/secret-service — never in SQLite or logs."),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            Button::new("connect-jira-btn")
                                .primary()
                                .small()
                                .label("Connect & Verify (/myself)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.connect_jira_from_settings(window, cx);
                                })),
                        )
                        .child(
                            Button::new("use-demo-btn")
                                .outline()
                                .small()
                                .label("Use Local Demo Workspace")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let svc = this.service.clone();
                                    let h = this.run_tokio(async move { svc.switch_to_demo().await });
                                    cx.spawn_in(window, async move |this, cx| {
                                        if let Ok(Ok(_)) = h.await {
                                            let _ = this.update_in(cx, |this, window, cx| {
                                                this.overlay = ActiveOverlay::None;
                                                this.open_tabs.clear();
                                                this.active_tab_key = None;
                                                this.active_detail = None;
                                                this.bootstrap_load(window, cx);
                                            });
                                        }
                                    })
                                    .detach();
                                })),
                        ),
                )
                .child(section_heading("CACHE & OFFLINE POLICY", cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(self.cache_policy_btn("Disabled", CachePolicy::Disabled, policy, cx))
                        .child(self.cache_policy_btn(
                            "Metadata Only",
                            CachePolicy::MetadataOnly,
                            policy,
                            cx,
                        ))
                        .child(self.cache_policy_btn(
                            "Full Selected Projects (FTS5)",
                            CachePolicy::FullSelectedProjects,
                            policy,
                            cx,
                        )),
                )
                .child(
                    div()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Rovo MCP: Disabled (optional, read-only default)"),
                        )
                        .child(
                            Button::new("purge-signout")
                                .danger()
                                .small()
                                .label("Sign Out & Purge Local Data")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.purge_and_sign_out(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
            cx,
        )
    }

    fn cache_policy_btn(
        &self,
        label: &str,
        target: CachePolicy,
        current: CachePolicy,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = current == target;
        Button::new(SharedString::from(format!("cp-{label}")))
            .small()
            .when(active, |b| b.primary())
            .when(!active, |b| b.outline())
            .label(label.to_owned())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.settings_cache_policy = target;
                let cfg = CacheConfig {
                    policy: target,
                    allow_offline_reads: this.settings_allow_offline,
                    ..Default::default()
                };
                let svc = this.service.clone();
                let h = this.run_tokio(async move {
                    let _ = svc.update_cache_config(cfg).await;
                    svc.index_coverage().await.ok()
                });
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(cov) = h.await {
                        let _ = this.update_in(cx, |this, _, cx| {
                            this.coverage = cov;
                            this.toast_banner = Some(format!("Cache policy set to {target:?}"));
                            cx.notify();
                        });
                    }
                })
                .detach();
            }))
            .into_any_element()
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_open_quick_lookup))
            .on_action(cx.listener(Self::on_open_content_search))
            .on_action(cx.listener(Self::on_focus_local_filter))
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_select_prev))
            .on_action(cx.listener(Self::on_open_selected))
            .on_action(cx.listener(Self::on_close_active_tab))
            .on_action(cx.listener(Self::on_save_active_edit))
            .on_action(cx.listener(Self::on_copy_issue_link))
            .on_action(cx.listener(Self::on_dismiss_overlay))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_open_settings))
            .child(self.render_top_bar(cx))
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .when(!self.sidebar_collapsed, |el| {
                        el.child(self.render_sidebar(cx))
                    })
                    .child(self.render_issue_list_pane(cx))
                    .child(self.render_inspector_pane(cx)),
            )
            .child(self.render_status_bar(cx));

        if let Some(modal) = self.render_overlay(cx) {
            root = root.child(modal);
        }

        root
    }
}

fn section_heading(title: &str, cx: &App) -> AnyElement {
    div()
        .px_2()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(title.to_owned())
        .into_any_element()
}

fn modal_backdrop(content: AnyElement, _cx: &App) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.55))
        .flex()
        .items_center()
        .justify_center()
        .child(content)
        .into_any_element()
}

fn format_relative_time(ts: DateTime<Utc>) -> String {
    let secs = (Utc::now() - ts).num_seconds().max(0);
    if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}
