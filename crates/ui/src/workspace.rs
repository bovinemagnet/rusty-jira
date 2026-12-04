//! Five-screen Rusty Jira GPUI workspace implementing
//! `docs/design/2026-12-04-workspace-ui-design.md`:
//! 1. Main Workspace (title bar, collapsible sidebar / icon rail, virtualised issue list, inspector)
//! 2. Quick Lookup overlay (`Ctrl/Cmd+K`)
//! 3. Content Search overlay (`Ctrl/Cmd+Shift+F`)
//! 4. Releases (project fix versions timeline, list, detail)
//! 5. Epic Hierarchy (3-level tree and GPUI canvas node graph)

use crate::actions::*;
use crate::adf_view::render_adf_value;
use crate::hierarchy_view::{HierarchyState, render_hierarchy_panes};
use crate::icons::{StrokeIcon, issue_type_icon, priority_icon, stroke_icon};
use crate::releases_view::{ReleasesState, render_releases_panes};
use crate::tokens::*;
use chrono::Utc;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::{Sizable, Theme, ThemeMode};
use rusty_jira_adf::AdfDocument;
use rusty_jira_application::{ConnectionSnapshot, IssueDetailBundle, WorkspaceService};
use rusty_jira_credentials::SecretToken;
use rusty_jira_domain::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::runtime::Handle as TokioHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveView {
    MyWork,
    Recent,
    Favourites,
    Project {
        key: ProjectKey,
        preset: ProjectPreset,
    },
    Releases(ProjectKey),
    Hierarchy(ProjectKey),
    SavedView {
        id: SavedViewId,
        name: String,
        jql: String,
    },
    CustomJql(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectPreset {
    All,
    InProgress,
    OpenBugs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivityTab {
    Comments,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveDropdown {
    None,
    Status,
    Priority,
    Assignee,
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
    tree_focus_handle: FocusHandle,
    list_scroll: UniformListScrollHandle,

    // Global state
    connection: Option<ConnectionSnapshot>,
    coverage: Option<IndexCoverage>,
    sidebar_collapsed: bool,
    expanded_projects: HashSet<ProjectKey>,
    density: ListDensity,
    dark_mode: bool,
    busy_label: Option<String>,
    error_banner: Option<String>,
    error_count: u32,
    toast_banner: Option<String>,
    close_tab_warning: Option<IssueKey>,

    // Navigation & views
    projects: Vec<Project>,
    saved_views: Vec<SavedView>,
    recent_issues: Vec<RecentIssue>,
    favourite_keys: Vec<IssueKey>,
    active_view: ActiveView,
    status_filter: String,
    type_filter: String,
    show_jql_bar: bool,
    sort: (SortField, SortDirection),

    // Centre ticket list
    issues: Vec<Issue>,
    issues_source: DataSource,
    total_approx: Option<u32>,
    next_page_token: Option<String>,
    selected_index: Option<usize>,
    list_generation: Generation,
    detail_generation: Generation,
    search_generation: Generation,

    // Releases & Hierarchy screen states
    releases_state: ReleasesState,
    hierarchy_state: HierarchyState,

    // Multi-tab Inspector
    open_tabs: Vec<OpenIssueTab>,
    active_tab_key: Option<IssueKey>,
    active_detail: Option<IssueDetailBundle>,
    activity_tab: ActivityTab,
    open_dropdown: ActiveDropdown,
    editing_summary: bool,
    editing_labels: bool,
    editing_description: bool,
    conflict_state: Option<ConflictState>,
    pending_transition: Option<PendingTransitionPrompt>,

    // Overlays
    overlay: ActiveOverlay,
    quick_lookup_hits: Vec<Issue>,
    quick_lookup_selected: usize,
    content_search_mode: ContentSearchMode,
    content_search_project: Option<ProjectKey>,
    content_search_field: Option<SearchFieldKind>,
    content_search_status: Option<String>,
    content_search_literal: bool,
    content_search_response: Option<SearchResponse>,
    content_search_elapsed_ms: u128,
    selected_excerpt_id: Option<(IssueKey, usize)>,
    live_search_issues: Vec<Issue>,
    live_search_jql: String,

    // Settings draft state
    settings_cache_policy: CachePolicy,
    settings_allow_offline: bool,

    // Input entities
    jql_input: Entity<InputState>,
    local_filter_input: Entity<InputState>,
    tree_filter_input: Entity<InputState>,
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
        let tree_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter tree…"));
        let quick_lookup_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search issues, keys, commands…"));
        let content_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search summaries, descriptions and comments…")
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
                .placeholder("Write a comment…")
                .rows(3)
        });
        let save_view_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Save current JQL…"));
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

        subscriptions.push(cx.subscribe_in(
            &jql_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let jql = input.read(cx).value().to_string();
                    if !jql.trim().is_empty() {
                        this.load_custom_jql(jql, None, window, cx);
                    }
                }
            },
        ));

        subscriptions.push(
            cx.subscribe(&tree_filter_input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        subscriptions.push(
            cx.subscribe(&local_filter_input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        subscriptions.push(cx.subscribe_in(
            &quick_lookup_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.quick_lookup_selected = 0;
                    let q = input.read(cx).value().to_string();
                    this.run_quick_lookup(q, window, cx);
                }
                InputEvent::PressEnter { .. } => {
                    this.confirm_quick_lookup_selection(window, cx);
                }
                _ => {}
            },
        ));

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

        let mut expanded_projects = HashSet::new();
        expanded_projects.insert(ProjectKey::new("ARCH"));

        let mut view = Self {
            service,
            tokio,
            focus_handle: cx.focus_handle(),
            list_focus_handle: cx.focus_handle(),
            tree_focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            connection: None,
            coverage: None,
            sidebar_collapsed: false,
            expanded_projects,
            density: ListDensity::Compact,
            dark_mode: true,
            busy_label: Some("Loading workspace…".into()),
            error_banner: None,
            error_count: 0,
            toast_banner: None,
            close_tab_warning: None,
            projects: Vec::new(),
            saved_views: Vec::new(),
            recent_issues: Vec::new(),
            favourite_keys: Vec::new(),
            active_view: ActiveView::Project {
                key: ProjectKey::new("ARCH"),
                preset: ProjectPreset::All,
            },
            status_filter: "All".into(),
            type_filter: "All".into(),
            show_jql_bar: false,
            sort: (SortField::Updated, SortDirection::Desc),
            issues: Vec::new(),
            issues_source: DataSource::LocalCache,
            total_approx: None,
            next_page_token: None,
            selected_index: None,
            list_generation: Generation::default(),
            detail_generation: Generation::default(),
            search_generation: Generation::default(),
            releases_state: ReleasesState::default(),
            hierarchy_state: HierarchyState::default(),
            open_tabs: Vec::new(),
            active_tab_key: None,
            active_detail: None,
            activity_tab: ActivityTab::Comments,
            open_dropdown: ActiveDropdown::None,
            editing_summary: false,
            editing_labels: false,
            editing_description: false,
            conflict_state: None,
            pending_transition: None,
            overlay: ActiveOverlay::None,
            quick_lookup_hits: Vec::new(),
            quick_lookup_selected: 0,
            content_search_mode: ContentSearchMode::LocalFts5,
            content_search_project: None,
            content_search_field: None,
            content_search_status: None,
            content_search_literal: false,
            content_search_response: None,
            content_search_elapsed_ms: 0,
            selected_excerpt_id: None,
            live_search_issues: Vec::new(),
            live_search_jql: String::new(),
            settings_cache_policy: CachePolicy::FullSelectedProjects,
            settings_allow_offline: true,
            jql_input,
            local_filter_input,
            tree_filter_input,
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

    fn palette(&self) -> Palette {
        Palette::for_mode(self.dark_mode)
    }

    fn active_project_key(&self) -> ProjectKey {
        match &self.active_view {
            ActiveView::Project { key, .. }
            | ActiveView::Releases(key)
            | ActiveView::Hierarchy(key) => key.clone(),
            _ => self
                .projects
                .first()
                .map(|p| p.key.clone())
                .unwrap_or_else(|| ProjectKey::new("ARCH")),
        }
    }

    fn project_display_name(&self, key: &ProjectKey) -> String {
        self.projects
            .iter()
            .find(|p| &p.key == key)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| key.as_str().to_owned())
    }

    fn record_error(&mut self, msg: String) {
        self.error_count = self.error_count.saturating_add(1);
        self.error_banner = Some(msg);
    }

    // -------------------------------------------------------------------------
    // Async Tokio Bridge Helpers (ADR-006)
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
                    this.expanded_projects.insert(first_proj.key.clone());
                    this.select_project(first_proj.key, ProjectPreset::All, window, cx);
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
        preset: ProjectPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.expanded_projects.insert(project_key.clone());
        self.active_view = ActiveView::Project {
            key: project_key.clone(),
            preset,
        };
        let (st, it, only_open) = match preset {
            ProjectPreset::All => ("All", "All", false),
            ProjectPreset::InProgress => ("In Progress", "All", false),
            ProjectPreset::OpenBugs => ("All", "Bug", true),
        };
        self.status_filter = st.to_owned();
        self.type_filter = it.to_owned();

        let mut b = rusty_jira_search::JqlBuilder::new().project(&project_key);
        if only_open {
            b = b.status_not_done();
        }
        if st != "All" {
            b = b.status(st);
        }
        if it != "All" {
            b = b.issue_type(it);
        }
        let jql = b.order_by(self.sort.0, self.sort.1).build();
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

    fn open_releases(
        &mut self,
        project_key: ProjectKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_view = ActiveView::Releases(project_key.clone());
        self.releases_state.project_key = Some(project_key.clone());
        self.releases_state.project_name = self.project_display_name(&project_key);
        self.busy_label = Some(format!("Loading releases for {project_key}…"));
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let pk = project_key.clone();
        let handle = self.run_tokio(async move { svc.load_project_versions(&pk).await });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy_label = None;
                match res {
                    Ok((versions, issues, fetched_at)) => {
                        this.releases_state.versions = versions;
                        this.releases_state.project_issues = issues;
                        this.releases_state.fetched_at = Some(fetched_at);
                        if this.releases_state.selected_version_id.is_none() {
                            // Prefer first unreleased or overdue version
                            let pick = this
                                .releases_state
                                .versions
                                .iter()
                                .find(|v| !v.archived && !v.released)
                                .or_else(|| this.releases_state.versions.first())
                                .map(|v| v.id.clone());
                            this.releases_state.selected_version_id = pick;
                        }
                    }
                    Err(e) => this.record_error(e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_hierarchy(
        &mut self,
        project_key: ProjectKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Spec §2.5: sidebar collapses to 52 px icon rail in Hierarchy view
        self.sidebar_collapsed = true;
        self.active_view = ActiveView::Hierarchy(project_key.clone());
        self.hierarchy_state.project_key = Some(project_key.clone());
        self.hierarchy_state.project_name = self.project_display_name(&project_key);
        self.busy_label = Some(format!("Loading hierarchy for {project_key}…"));
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let pk = project_key.clone();
        let handle = self.run_tokio(async move { svc.load_project_hierarchy_issues(&pk).await });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy_label = None;
                match res {
                    Ok((issues, fetched_at)) => {
                        this.hierarchy_state.issues = issues;
                        this.hierarchy_state.fetched_at = Some(fetched_at);
                        this.hierarchy_state.seed_defaults();
                    }
                    Err(e) => this.record_error(e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_active_view(
        &mut self,
        next_page_token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.active_view.clone() {
            ActiveView::Releases(pk) => {
                self.open_releases(pk, window, cx);
                return;
            }
            ActiveView::Hierarchy(pk) => {
                self.open_hierarchy(pk, window, cx);
                return;
            }
            _ => {}
        }

        let req_gen = self.list_generation.bump();
        let append = next_page_token.is_some();
        self.busy_label = Some("Loading tickets…".into());
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let view = self.active_view.clone();
        let status_filter = self.status_filter.clone();
        let type_filter = self.type_filter.clone();
        let sort = self.sort;

        let handle = self.run_tokio(async move {
            let page_res = match view {
                ActiveView::Project { key, preset } => {
                    let st = if status_filter == "All" {
                        None
                    } else {
                        Some(status_filter.as_str())
                    };
                    let it = if type_filter == "All" {
                        None
                    } else {
                        Some(type_filter.as_str())
                    };
                    let only_open = preset == ProjectPreset::OpenBugs;
                    svc.load_project_issues_with_type(
                        &key,
                        st,
                        it,
                        only_open,
                        sort,
                        next_page_token,
                    )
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
                ActiveView::Releases(_) | ActiveView::Hierarchy(_) => unreachable!(),
            };
            let cov = svc.index_coverage().await.ok();
            (page_res, cov)
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok((res, cov)) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.list_generation != req_gen {
                    return;
                }
                this.busy_label = None;
                this.coverage = cov;
                match res {
                    Ok(page) => {
                        this.issues_source = page.source;
                        this.total_approx = page.total_approx;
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
                    Err(e) => this.record_error(e.actionable_message()),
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
        // If opening a ticket from Releases or Hierarchy, switch back to Issues workspace
        if matches!(
            self.active_view,
            ActiveView::Releases(_) | ActiveView::Hierarchy(_)
        ) {
            let pk = self.active_project_key();
            self.sidebar_collapsed = false;
            self.active_view = ActiveView::Project {
                key: pk,
                preset: ProjectPreset::All,
            };
            if self.issues.is_empty() {
                self.load_active_view(None, window, cx);
            }
        }

        if !self.open_tabs.iter().any(|t| t.key == key) {
            self.open_tabs.push(OpenIssueTab {
                key: key.clone(),
                summary: summary_hint.unwrap_or_else(|| key.as_str().to_owned()),
                dirty: false,
            });
        }
        self.active_tab_key = Some(key.clone());
        self.open_dropdown = ActiveDropdown::None;
        self.editing_summary = false;
        self.editing_labels = false;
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
                if this.detail_generation != req_gen {
                    return;
                }
                this.busy_label = None;
                this.recent_issues = recents;
                match res {
                    Ok(bundle) => {
                        let has_draft = !bundle.drafts.is_empty();
                        if let Some(tab) = this
                            .open_tabs
                            .iter_mut()
                            .find(|t| t.key == bundle.issue.key)
                        {
                            tab.summary = bundle.issue.summary.clone();
                            tab.dirty = has_draft;
                        }
                        this.populate_inspector_inputs(&bundle, window, cx);
                        this.active_detail = Some(bundle);
                    }
                    Err(e) => this.record_error(e.actionable_message()),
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
            self.editing_summary = false;
            self.editing_labels = false;
            self.editing_description = false;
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
        self.open_dropdown = ActiveDropdown::None;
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
                        this.editing_summary = false;
                        this.editing_labels = false;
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
                    Err(e) => this.record_error(e.actionable_message()),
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
        self.open_dropdown = ActiveDropdown::None;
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
                    Err(e) => this.record_error(e.actionable_message()),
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
                        this.mark_active_tab_dirty(false);
                        this.toast_banner = Some("Comment posted.".into());
                    }
                    Err(e) => {
                        this.mark_active_tab_dirty(true);
                        this.record_error(e.actionable_message());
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
        let handle = self.run_tokio(async move { svc.quick_lookup(&query, 8).await });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let _ = this.update_in(cx, |this, _, cx| {
                if this.search_generation != req_gen {
                    return;
                }
                if let Ok((hits, _source)) = res {
                    this.quick_lookup_hits = hits;
                    this.quick_lookup_selected = 0;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn confirm_quick_lookup_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = self
            .quick_lookup_hits
            .get(self.quick_lookup_selected)
            .cloned()
        {
            self.overlay = ActiveOverlay::None;
            self.open_issue_in_tab(hit.key, Some(hit.summary), window, cx);
            return;
        }
        let q = self.quick_lookup_input.read(cx).value().trim().to_owned();
        if is_valid_issue_key(&q) {
            self.overlay = ActiveOverlay::None;
            self.open_issue_in_tab(IssueKey::new(q.to_ascii_uppercase()), None, window, cx);
        }
    }

    fn run_content_search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let req_gen = self.search_generation.bump();
        let mode = self.content_search_mode;
        let filter = SearchFilter {
            project_key: self.content_search_project.clone(),
            field_kind: self.content_search_field,
            status_name: self.content_search_status.clone(),
            literal_substring: self.content_search_literal,
            limit: 50,
            ..Default::default()
        };
        let svc = self.service.clone();
        let started = Instant::now();

        let handle = self.run_tokio(async move {
            match mode {
                ContentSearchMode::LocalFts5 => svc
                    .local_content_search(&query, &filter)
                    .await
                    .map(|resp| (Some(resp), Vec::new(), String::new())),
                ContentSearchMode::LiveJql => {
                    if query.trim().is_empty() {
                        return Ok((None, Vec::new(), String::new()));
                    }
                    let mut b = rusty_jira_search::JqlBuilder::new().text_contains(&query);
                    if let Some(pk) = &filter.project_key {
                        b = b.project(pk);
                    }
                    if let Some(st) = &filter.status_name {
                        b = b.status(st);
                    }
                    let jql = b.order_by(SortField::Updated, SortDirection::Desc).build();
                    svc.load_issues_by_jql(&jql, filter.project_key.as_ref(), None)
                        .await
                        .map(|page| (None, page.issues, jql))
                }
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(res) = handle.await else {
                return;
            };
            let elapsed = started.elapsed().as_millis();
            let _ = this.update_in(cx, |this, _, cx| {
                if this.search_generation != req_gen {
                    return;
                }
                this.content_search_elapsed_ms = elapsed;
                match res {
                    Ok((fts_opt, live, jql)) => {
                        this.selected_excerpt_id = fts_opt
                            .as_ref()
                            .and_then(|r| r.hits.first())
                            .map(|h| (h.issue_key.clone(), 0));
                        this.content_search_response = fts_opt;
                        this.live_search_issues = live;
                        this.live_search_jql = jql;
                    }
                    Err(e) => this.record_error(e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sync_active_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_key = self.active_project_key();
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
                    Err(e) => this.record_error(e.actionable_message()),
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
                    Err(e) => this.record_error(e.actionable_message()),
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
                    Err(e) => this.record_error(e.actionable_message()),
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
        self.toast_banner = Some(format!("Copied {} link", issue.key));
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Keyboard Action Handlers
    // -------------------------------------------------------------------------

    fn on_open_quick_lookup(
        &mut self,
        _: &OpenQuickLookup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = ActiveOverlay::QuickLookup;
        self.quick_lookup_selected = 0;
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
        if self.overlay == ActiveOverlay::QuickLookup {
            if !self.quick_lookup_hits.is_empty() {
                self.quick_lookup_selected =
                    (self.quick_lookup_selected + 1).min(self.quick_lookup_hits.len() - 1);
                cx.notify();
            }
            return;
        }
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
        if self.overlay == ActiveOverlay::QuickLookup {
            self.quick_lookup_selected = self.quick_lookup_selected.saturating_sub(1);
            cx.notify();
            return;
        }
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
        if self.overlay == ActiveOverlay::QuickLookup {
            self.confirm_quick_lookup_selection(window, cx);
            return;
        }
        if matches!(self.active_view, ActiveView::Hierarchy(_)) {
            if let Some(key) = self.hierarchy_state.selected_node_key.clone() {
                let sum = self
                    .hierarchy_state
                    .issues
                    .iter()
                    .find(|i| i.key == key)
                    .map(|i| i.summary.clone());
                self.open_issue_in_tab(key, sum, window, cx);
            }
            return;
        }
        let list = self.filtered_issues(cx);
        if let Some(idx) = self.selected_index
            && let Some(item) = list.get(idx).cloned()
        {
            self.open_issue_in_tab(item.key, Some(item.summary), window, cx);
        }
    }

    fn on_tree_collapse(
        &mut self,
        _: &TreeCollapseNode,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hierarchy_state.collapse_selected();
        cx.notify();
    }

    fn on_tree_expand(&mut self, _: &TreeExpandNode, _window: &mut Window, cx: &mut Context<Self>) {
        self.hierarchy_state.expand_selected();
        cx.notify();
    }

    fn on_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.on_open_quick_lookup(&OpenQuickLookup, window, cx);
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

    fn on_submit_comment(
        &mut self,
        _: &SubmitComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_comment(window, cx);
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
        self.open_dropdown = ActiveDropdown::None;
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
    // Chrome: Title Bar (48 px) & Status Bar (28 px)
    // -------------------------------------------------------------------------

    fn render_title_bar(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let site_name = self
            .connection
            .as_ref()
            .map(|c| c.site.display_name.clone())
            .unwrap_or_else(|| "Demo Workspace".into());
        let host = self
            .connection
            .as_ref()
            .map(|c| host_from_url(&c.site.base_url))
            .unwrap_or_else(|| "demo.atlassian.net".into());
        let user_name = self
            .connection
            .as_ref()
            .map(|c| c.identity.display_name.clone())
            .unwrap_or_else(|| "Priya Nair".into());
        let initials = user_initials(&user_name);
        let av_bg = user_avatar_bg(&user_name);
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);

        div()
            .h(px(48.0))
            .w_full()
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .bg(pal.bg_chrome)
            .border_b_1()
            .border_color(pal.border)
            // Left: Workspace switcher (§2.1)
            .child(
                div()
                    .id("workspace-switcher")
                    .h(px(34.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.overlay = ActiveOverlay::Settings;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(5.0))
                            .bg(pal.accent)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(pal.accent_on)
                            .child("R"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_strong)
                                    .child(site_name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(pal.text_muted)
                                    .child(host),
                            ),
                    )
                    .child(stroke_icon(StrokeIcon::ChevronDown, 12.0, pal.text_muted)),
            )
            // Centre: Search button opening Quick Lookup (§2.1)
            .child(
                div().flex_1().min_w_0().flex().justify_center().child(
                    div()
                        .id("top-quick-lookup")
                        .w_full()
                        .max_w(px(520.0))
                        .h(px(32.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .bg(pal.bg_input)
                        .border_1()
                        .border_color(pal.border_control)
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_quick_lookup(&OpenQuickLookup, window, cx);
                        }))
                        .child(stroke_icon(StrokeIcon::Search, 14.0, pal.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(13.0))
                                .text_color(pal.text_muted)
                                .child("Search issues, keys, commands…"),
                        )
                        .child(kbd_cap("Ctrl", pal))
                        .child(kbd_cap("K", pal)),
                ),
            )
            // Right: Content Search, Sync, Settings, Offline, Theme, User Initials
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .when(is_offline, |el| {
                        el.child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(pal.warning_bg)
                                .border_1()
                                .border_color(pal.warning_border)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.warning_text)
                                .child("Offline"),
                        )
                    })
                    .child(icon_btn(
                        "hdr-content-search",
                        StrokeIcon::ContentSearch,
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.on_open_content_search(&OpenContentSearch, window, cx);
                        }),
                    ))
                    .child(icon_btn(
                        "hdr-sync",
                        StrokeIcon::Sync,
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.sync_active_project(window, cx);
                        }),
                    ))
                    .child(icon_btn(
                        "hdr-settings",
                        StrokeIcon::Settings,
                        pal,
                        cx.listener(|this, _, _, cx| {
                            this.overlay = ActiveOverlay::Settings;
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .id("hdr-user-avatar")
                            .ml_1()
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(14.0))
                            .bg(av_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_strong)
                            .child(initials),
                    ),
            )
            .into_any_element()
    }

    fn render_status_bar(&self, pal: &Palette) -> AnyElement {
        let now = Utc::now();
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);
        let is_demo = self.connection.as_ref().is_some_and(|c| c.is_demo);
        let (dot_color, conn_text_color, conn_label) = if is_offline {
            (pal.warning, pal.warning_text, "Offline")
        } else if is_demo {
            (pal.success, pal.success_text, "Connected (Demo)")
        } else {
            (pal.success, pal.success_text, "Connected")
        };

        let last_sync = self
            .coverage
            .as_ref()
            .and_then(|c| c.last_sync_at)
            .map(|t| format!("Last sync {} ago", format_relative_age(t, now)))
            .unwrap_or_else(|| "Not synced yet".to_owned());

        let proj_states = self
            .coverage
            .as_ref()
            .map(|c| {
                if c.project_states.is_empty() {
                    format!("{} indexed", c.indexed_issues)
                } else {
                    c.project_states
                        .iter()
                        .map(|(k, st)| format_project_index_state(k, *st))
                        .collect::<Vec<_>>()
                        .join(" · ")
                }
            })
            .unwrap_or_else(|| "Index idle".to_owned());

        let policy_str = self
            .coverage
            .as_ref()
            .map(|c| format_cache_policy(c.policy))
            .unwrap_or("Full content · selected projects");

        let is_hierarchy = matches!(self.active_view, ActiveView::Hierarchy(_));

        div()
            .h(px(28.0))
            .w_full()
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_4()
            .bg(pal.bg_status_bar)
            .border_t_1()
            .border_color(pal.border)
            .text_size(px(11.5))
            .text_color(pal.text_muted)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_color(conn_text_color)
                            .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(dot_color))
                            .child(conn_label),
                    )
                    .child(last_sync)
                    .child(format!("Index: {proj_states}"))
                    .when_some(self.busy_label.clone(), |el, busy| {
                        el.child(div().text_color(pal.info_text).child(busy))
                    })
                    .child(
                        div()
                            .text_color(if self.error_count > 0 {
                                pal.danger
                            } else {
                                pal.text_muted
                            })
                            .child(format!("{} errors", self.error_count)),
                    )
                    .when_some(self.toast_banner.clone(), |el, msg| {
                        el.child(div().text_color(pal.success_text).child(msg))
                    })
                    .when_some(self.error_banner.clone(), |el, msg| {
                        el.child(div().text_color(pal.danger).child(msg))
                    }),
            )
            .child(if is_hierarchy {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(kbd_cap("←", pal))
                    .child(kbd_cap("→", pal))
                    .child("collapse / expand ·")
                    .child(kbd_cap("Enter", pal))
                    .child("open")
            } else {
                div().child(format!("Policy: {policy_str}"))
            })
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Sidebar (232 px) & Collapsed Icon Rail (52 px)
    // -------------------------------------------------------------------------

    fn render_icon_rail(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let pk = self.active_project_key();
        let is_issues = !matches!(
            self.active_view,
            ActiveView::Releases(_) | ActiveView::Hierarchy(_)
        );
        let is_hier = matches!(self.active_view, ActiveView::Hierarchy(_));
        let is_rel = matches!(self.active_view, ActiveView::Releases(_));
        let pk_issues = pk.clone();
        let pk_hier = pk.clone();
        let pk_rel = pk;

        div()
            .w(px(52.0))
            .h_full()
            .py(px(10.0))
            .bg(pal.bg_chrome)
            .border_r_1()
            .border_color(pal.border)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.0))
            .child(rail_btn(
                "rail-issues",
                StrokeIcon::List,
                is_issues,
                pal,
                cx.listener(move |this, _, window, cx| {
                    this.sidebar_collapsed = false;
                    this.select_project(pk_issues.clone(), ProjectPreset::All, window, cx);
                }),
            ))
            .child(rail_btn(
                "rail-hierarchy",
                StrokeIcon::Hierarchy,
                is_hier,
                pal,
                cx.listener(move |this, _, window, cx| {
                    this.open_hierarchy(pk_hier.clone(), window, cx);
                }),
            ))
            .child(rail_btn(
                "rail-releases",
                StrokeIcon::Tag,
                is_rel,
                pal,
                cx.listener(move |this, _, window, cx| {
                    this.sidebar_collapsed = false;
                    this.open_releases(pk_rel.clone(), window, cx);
                }),
            ))
            .child(rail_btn(
                "rail-content-search",
                StrokeIcon::ContentSearch,
                self.overlay == ActiveOverlay::ContentSearch,
                pal,
                cx.listener(|this, _, window, cx| {
                    this.on_open_content_search(&OpenContentSearch, window, cx);
                }),
            ))
            .child(div().mt_auto().child(rail_btn(
                "rail-expand",
                StrokeIcon::ChevronRight,
                false,
                pal,
                cx.listener(|this, _, _, cx| {
                    this.sidebar_collapsed = false;
                    cx.notify();
                }),
            )))
            .into_any_element()
    }

    fn render_sidebar(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut sidebar = div()
            .id("workspace-sidebar")
            .w(px(232.0))
            .min_w(px(200.0))
            .h_full()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .px_2()
            .py_3()
            .bg(pal.bg_chrome)
            .border_r_1()
            .border_color(pal.border)
            .overflow_y_scroll();

        // MY WORK (§2.1)
        let recent_badge = if self.recent_issues.is_empty() {
            None
        } else {
            Some(self.recent_issues.len().to_string())
        };
        let fav_badge = if self.favourite_keys.is_empty() {
            None
        } else {
            Some(self.favourite_keys.len().to_string())
        };
        sidebar = sidebar.child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(caption_label("MY WORK", pal))
                .child(sidebar_nav_row(
                    "nav-my-work",
                    Some(StrokeIcon::User),
                    "Assigned to me",
                    None,
                    matches!(self.active_view, ActiveView::MyWork),
                    pal,
                    cx.listener(|this, _, window, cx| this.select_my_work(window, cx)),
                ))
                .child(sidebar_nav_row(
                    "nav-recent",
                    Some(StrokeIcon::Clock),
                    "Recent",
                    recent_badge.as_deref(),
                    matches!(self.active_view, ActiveView::Recent),
                    pal,
                    cx.listener(|this, _, window, cx| {
                        this.active_view = ActiveView::Recent;
                        this.load_active_view(None, window, cx);
                    }),
                ))
                .child(sidebar_nav_row(
                    "nav-favourites",
                    Some(StrokeIcon::Star),
                    "Favourites",
                    fav_badge.as_deref(),
                    matches!(self.active_view, ActiveView::Favourites),
                    pal,
                    cx.listener(|this, _, window, cx| {
                        this.active_view = ActiveView::Favourites;
                        this.load_active_view(None, window, cx);
                    }),
                )),
        );

        // PROJECTS (§2.1: coloured initial tile, name, mono key; expanded shows All, In progress, Open bugs, Releases, Hierarchy)
        let mut proj_col = div()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(caption_label("PROJECTS", pal));

        for proj in &self.projects {
            let expanded = self.expanded_projects.contains(&proj.key);
            let (tile_bg, tile_fg) = project_tile_colors(proj.key.as_str());
            let initial = proj
                .name
                .chars()
                .next()
                .unwrap_or('P')
                .to_ascii_uppercase()
                .to_string();
            let pk_tog = proj.key.clone();

            proj_col = proj_col.child(
                div()
                    .id(SharedString::from(format!("proj-hdr-{}", proj.key)))
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded_projects.remove(&pk_tog) {
                            this.expanded_projects.insert(pk_tog.clone());
                        }
                        cx.notify();
                    }))
                    .child(stroke_icon(
                        if expanded {
                            StrokeIcon::ChevronDown
                        } else {
                            StrokeIcon::ChevronRight
                        },
                        12.0,
                        pal.text_muted,
                    ))
                    .child(
                        div()
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded(px(4.0))
                            .bg(tile_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(tile_fg)
                            .child(initial),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .font_weight(if expanded {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(pal.text_primary)
                            .child(proj.name.clone()),
                    )
                    .child(
                        div()
                            .font_family("monospace")
                            .text_size(px(11.0))
                            .text_color(pal.text_caption)
                            .child(proj.key.as_str().to_owned()),
                    ),
            );

            if expanded {
                let pk_all = proj.key.clone();
                let pk_prog = proj.key.clone();
                let pk_bugs = proj.key.clone();
                let pk_rel = proj.key.clone();
                let pk_hier = proj.key.clone();

                proj_col = proj_col
                    .child(sidebar_sub_row(
                        SharedString::from(format!("proj-all-{}", proj.key)),
                        "All issues",
                        matches!(
                            &self.active_view,
                            ActiveView::Project { key, preset: ProjectPreset::All } if key == &proj.key
                        ),
                        pal,
                        cx.listener(move |this, _, window, cx| {
                            this.select_project(pk_all.clone(), ProjectPreset::All, window, cx);
                        }),
                    ))
                    .child(sidebar_sub_row(
                        SharedString::from(format!("proj-prog-{}", proj.key)),
                        "In progress",
                        matches!(
                            &self.active_view,
                            ActiveView::Project { key, preset: ProjectPreset::InProgress } if key == &proj.key
                        ),
                        pal,
                        cx.listener(move |this, _, window, cx| {
                            this.select_project(
                                pk_prog.clone(),
                                ProjectPreset::InProgress,
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(sidebar_sub_row(
                        SharedString::from(format!("proj-bugs-{}", proj.key)),
                        "Open bugs",
                        matches!(
                            &self.active_view,
                            ActiveView::Project { key, preset: ProjectPreset::OpenBugs } if key == &proj.key
                        ),
                        pal,
                        cx.listener(move |this, _, window, cx| {
                            this.select_project(
                                pk_bugs.clone(),
                                ProjectPreset::OpenBugs,
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(sidebar_sub_row(
                        SharedString::from(format!("proj-rel-{}", proj.key)),
                        "Releases",
                        matches!(&self.active_view, ActiveView::Releases(k) if k == &proj.key),
                        pal,
                        cx.listener(move |this, _, window, cx| {
                            this.open_releases(pk_rel.clone(), window, cx);
                        }),
                    ))
                    .child(sidebar_sub_row(
                        SharedString::from(format!("proj-hier-{}", proj.key)),
                        "Hierarchy",
                        matches!(&self.active_view, ActiveView::Hierarchy(k) if k == &proj.key),
                        pal,
                        cx.listener(move |this, _, window, cx| {
                            this.open_hierarchy(pk_hier.clone(), window, cx);
                        }),
                    ));
            }
        }
        sidebar = sidebar.child(proj_col);

        // SAVED SEARCHES (§2.1)
        let mut views_col = div()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(caption_label("SAVED SEARCHES", pal));
        for view in &self.saved_views {
            let vid = view.id.clone();
            let vname = view.name.clone();
            let vjql = view.jql.clone();
            let active =
                matches!(&self.active_view, ActiveView::SavedView { id, .. } if id == &view.id);
            views_col = views_col.child(sidebar_nav_row(
                SharedString::from(format!("sv-{}", view.id)),
                Some(StrokeIcon::Filter),
                &view.name,
                None,
                active,
                pal,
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
            ));
        }
        sidebar = sidebar.child(views_col);

        // Bottom `Local index` card (§2.1)
        let (policy_short, issues_n, comments_n, bar_frac) = match self.coverage.as_ref() {
            Some(c) => {
                let ps = match c.policy {
                    CachePolicy::Disabled => "Disabled".to_owned(),
                    CachePolicy::MetadataOnly => "Metadata".to_owned(),
                    CachePolicy::FullSelectedProjects => {
                        format!("Full · {} projects", c.projects_indexed.len())
                    }
                };
                let frac = if c.policy == CachePolicy::Disabled {
                    0.0_f32
                } else if c.comments_complete {
                    1.0
                } else {
                    0.65
                };
                (ps, c.indexed_issues, c.indexed_comments, frac)
            }
            None => ("Initializing".to_owned(), 0, 0, 0.0),
        };
        sidebar = sidebar.child(
            div()
                .mt_auto()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(pal.bg_list)
                .border_1()
                .border_color(pal.border)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(12.0))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_primary)
                                .child("Local index"),
                        )
                        .child(div().text_color(pal.success_text).child(policy_short)),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(pal.border)
                        .overflow_hidden()
                        .child(div().h_full().w(px(190.0 * bar_frac)).bg(pal.accent)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(pal.text_muted)
                        .child(format!("{issues_n} issues · {comments_n} comments")),
                ),
        );

        sidebar.into_any_element()
    }

    // -------------------------------------------------------------------------
    // Screen 1 Centre: Virtualised Issue List (§2.1)
    // -------------------------------------------------------------------------

    fn render_issue_list_pane(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let filtered = self.filtered_issues(cx);
        let row_count = filtered.len();
        let density = self.density;
        let selected_idx = self.selected_index;
        let active_key = self.active_tab_key.clone();
        let dark = self.dark_mode;
        let pal_copy = *pal;
        let now = Utc::now();

        let (crumb_parent, crumb_view) = match &self.active_view {
            ActiveView::MyWork => ("My Work".to_owned(), "Assigned to me".to_owned()),
            ActiveView::Recent => ("My Work".to_owned(), "Recent".to_owned()),
            ActiveView::Favourites => ("My Work".to_owned(), "Favourites".to_owned()),
            ActiveView::Project { key, preset } => {
                let v = match preset {
                    ProjectPreset::All => "All issues",
                    ProjectPreset::InProgress => "In progress",
                    ProjectPreset::OpenBugs => "Open bugs",
                };
                (self.project_display_name(key), v.to_owned())
            }
            ActiveView::SavedView { name, .. } => ("Saved".to_owned(), name.clone()),
            ActiveView::CustomJql(_) => ("JQL".to_owned(), "Query results".to_owned()),
            ActiveView::Releases(k) => (self.project_display_name(k), "Releases".to_owned()),
            ActiveView::Hierarchy(k) => (self.project_display_name(k), "Hierarchy".to_owned()),
        };

        let loaded_summary =
            format_loaded_summary(row_count, self.total_approx, self.next_page_token.is_some());
        let sort_label = match self.sort {
            (SortField::Updated, SortDirection::Desc) => "Sort: Updated ↓",
            (SortField::Priority, SortDirection::Desc) => "Sort: Priority ↓",
            (SortField::Key, SortDirection::Asc) => "Sort: Key ↑",
            _ => "Sort: Updated ↓",
        };

        let list_entity = cx.entity().clone();
        let issues_for_list = Arc::new(filtered);

        let virtual_list = uniform_list(
            "issue-virtual-list",
            row_count,
            move |range, _window, _cx| {
                range
                    .map(|idx| {
                        let issue = &issues_for_list[idx];
                        let is_selected =
                            selected_idx == Some(idx) || active_key.as_ref() == Some(&issue.key);
                        let key_click = issue.key.clone();
                        let sum_click = issue.summary.clone();
                        let entity = list_entity.clone();
                        let sc = status_pill_colors(issue.status.category, dark);
                        let prio_name = issue
                            .priority
                            .as_ref()
                            .map(|p| p.name.as_str())
                            .unwrap_or("Medium");
                        let initials = issue
                            .assignee
                            .as_ref()
                            .map(|a| user_initials(&a.display_name))
                            .unwrap_or_else(|| "–".to_owned());
                        let av_bg = issue
                            .assignee
                            .as_ref()
                            .map(|a| user_avatar_bg(&a.display_name))
                            .unwrap_or(pal_copy.border);
                        let age = format_relative_age(issue.updated_at, now);

                        let row_h = match density {
                            ListDensity::Compact => px(32.0),
                            ListDensity::Comfortable => px(40.0),
                        };

                        div()
                            .id(SharedString::from(format!("issue-row-{idx}")))
                            .h(row_h)
                            .w_full()
                            .px_4()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .border_b_1()
                            .border_color(pal_copy.border_row)
                            .bg(if is_selected {
                                pal_copy.bg_selected
                            } else {
                                pal_copy.bg_list
                            })
                            .when(is_selected, |el| {
                                el.border_l_2().border_color(pal_copy.accent)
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
                            // KEY (mono, accent when selected)
                            .child(
                                div()
                                    .w(px(74.0))
                                    .flex_shrink_0()
                                    .font_family("monospace")
                                    .text_size(px(12.0))
                                    .text_color(if is_selected {
                                        pal_copy.accent
                                    } else {
                                        pal_copy.text_muted
                                    })
                                    .child(issue.key.as_str().to_owned()),
                            )
                            // Type icon
                            .child(issue_type_icon(
                                &issue.issue_type.name,
                                issue.issue_type.subtask,
                                15.0,
                            ))
                            // Summary (truncated)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .text_color(if is_selected {
                                        pal_copy.text_strong
                                    } else {
                                        pal_copy.text_primary
                                    })
                                    .child(issue.summary.clone()),
                            )
                            // Status pill (dot + label + colour — §1.2)
                            .child(
                                div().w(px(104.0)).flex_shrink_0().child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .h(px(22.0))
                                        .px(px(8.0))
                                        .rounded(px(11.0))
                                        .bg(sc.bg)
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(sc.text)
                                        .child(
                                            div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(sc.dot),
                                        )
                                        .child(issue.status.name.clone()),
                                ),
                            )
                            // Priority stroke icon
                            .child(priority_icon(prio_name, 14.0))
                            // Assignee initials circle
                            .child(
                                div()
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .flex_shrink_0()
                                    .rounded(px(12.0))
                                    .bg(av_bg)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal_copy.text_primary)
                                    .child(initials),
                            )
                            // Updated relative age (§3)
                            .child(
                                div()
                                    .w(px(36.0))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_size(px(12.0))
                                    .text_color(pal_copy.text_muted)
                                    .child(age),
                            )
                    })
                    .collect()
            },
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
        .w_full();

        div()
            .flex_1()
            .min_w(px(520.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(pal.bg_list)
            .border_r_1()
            .border_color(pal.border)
            .key_context("IssueList")
            .track_focus(&self.list_focus_handle)
            // Header: Breadcrumb + filter chips + Sort
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(pal.border)
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_baseline()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(pal.text_muted)
                                            .child(crumb_parent),
                                    )
                                    .child(div().text_color(pal.text_caption).child("/"))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_strong)
                                            .child(crumb_view),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_muted)
                                    .child(loaded_summary.clone()),
                            ),
                    )
                    // Filter chips + Sort + Density
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(filter_chip(
                                "chip-status",
                                &format!("Status: {} ▾", self.status_filter),
                                self.status_filter != "All",
                                pal,
                                cx.listener(|this, _, window, cx| {
                                    this.status_filter = match this.status_filter.as_str() {
                                        "All" => "In Progress".into(),
                                        "In Progress" => "To Do".into(),
                                        "To Do" => "In Review".into(),
                                        "In Review" => "Done".into(),
                                        _ => "All".into(),
                                    };
                                    this.load_active_view(None, window, cx);
                                }),
                            ))
                            .child(filter_chip(
                                "chip-type",
                                &format!("Type: {} ▾", self.type_filter),
                                self.type_filter != "All",
                                pal,
                                cx.listener(|this, _, window, cx| {
                                    this.type_filter = match this.type_filter.as_str() {
                                        "All" => "Story".into(),
                                        "Story" => "Bug".into(),
                                        "Bug" => "Task".into(),
                                        "Task" => "Epic".into(),
                                        _ => "All".into(),
                                    };
                                    this.load_active_view(None, window, cx);
                                }),
                            ))
                            .child(filter_chip(
                                "chip-jql",
                                "JQL",
                                self.show_jql_bar,
                                pal,
                                cx.listener(|this, _, _, cx| {
                                    this.show_jql_bar = !this.show_jql_bar;
                                    cx.notify();
                                }),
                            ))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("sort-cycle")
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_secondary)
                                    .child(sort_label)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.sort = match this.sort {
                                            (SortField::Updated, _) => {
                                                (SortField::Priority, SortDirection::Desc)
                                            }
                                            (SortField::Priority, _) => {
                                                (SortField::Key, SortDirection::Asc)
                                            }
                                            _ => (SortField::Updated, SortDirection::Desc),
                                        };
                                        this.load_active_view(None, window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("density-toggle")
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_muted)
                                    .child(if self.density == ListDensity::Compact {
                                        "Compact"
                                    } else {
                                        "Comfortable"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.density = match this.density {
                                            ListDensity::Compact => ListDensity::Comfortable,
                                            ListDensity::Comfortable => ListDensity::Compact,
                                        };
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(self.show_jql_bar, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(div().flex_1().child(Input::new(&self.jql_input).small()))
                                .child(
                                    div()
                                        .id("run-jql-btn")
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(6.0))
                                        .bg(pal.accent)
                                        .text_color(pal.accent_on)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(px(12.0))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .child("Run JQL")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let q = this.jql_input.read(cx).value().to_string();
                                            if !q.trim().is_empty() {
                                                this.load_custom_jql(q, None, window, cx);
                                            }
                                        })),
                                )
                                .child(
                                    div()
                                        .w(px(130.0))
                                        .child(Input::new(&self.save_view_name_input).small()),
                                )
                                .child(
                                    div()
                                        .id("save-jql-view")
                                        .h(px(28.0))
                                        .px(px(8.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(pal.border_control)
                                        .text_size(px(12.0))
                                        .text_color(pal.text_secondary)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .child("Save")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let name = this
                                                .save_view_name_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_owned();
                                            let jql =
                                                this.jql_input.read(cx).value().trim().to_owned();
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
                                                    let _ =
                                                        this.update_in(cx, |this, window, cx| {
                                                            this.saved_views = views;
                                                            this.save_view_name_input
                                                                .update(cx, |s, cx| {
                                                                    s.set_value("", window, cx)
                                                                });
                                                            this.toast_banner =
                                                                Some("Saved search view.".into());
                                                            cx.notify();
                                                        });
                                                }
                                            })
                                            .detach();
                                        })),
                                ),
                        )
                    }),
            )
            // Column header row (§2.1: KEY, type, SUMMARY, STATUS, priority, assignee, UPD.)
            .child(
                div()
                    .h(px(30.0))
                    .px_4()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .border_b_1()
                    .border_color(pal.border)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_caption)
                    .child(div().w(px(74.0)).child("KEY"))
                    .child(div().w(px(15.0)))
                    .child(div().flex_1().child("SUMMARY"))
                    .child(div().w(px(104.0)).child("STATUS"))
                    .child(div().w(px(14.0)))
                    .child(div().w(px(24.0)))
                    .child(div().w(px(36.0)).text_right().child("UPD.")),
            )
            // Virtualised list body
            .child(if row_count == 0 {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(pal.text_muted)
                    .child("No tickets match the current view or filter.")
                    .into_any_element()
            } else {
                virtual_list.into_any_element()
            })
            // Footer (40 px): loaded summary, ↑ ↓ move · Enter open, Load next page
            .child(
                div()
                    .h(px(40.0))
                    .px_4()
                    .border_t_1()
                    .border_color(pal.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .text_size(px(12.0))
                    .text_color(pal.text_muted)
                    .child(loaded_summary)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(kbd_cap("↑", pal))
                            .child(kbd_cap("↓", pal))
                            .child("move ·")
                            .child(kbd_cap("Enter", pal))
                            .child("open")
                            .when_some(self.next_page_token.clone(), |el, token| {
                                el.child(
                                    div()
                                        .id("load-next-page")
                                        .ml_2()
                                        .h(px(26.0))
                                        .px(px(10.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(pal.border_control)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .text_color(pal.text_primary)
                                        .child("Load next page")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.load_active_view(Some(token.clone()), window, cx);
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Screen 1 Right: Issue Inspector (§2.1)
    // -------------------------------------------------------------------------

    fn render_inspector_pane(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let dark = self.dark_mode;
        let now = Utc::now();

        // 38 px Tab Strip (§1.3 & §2.1)
        let mut tab_strip = div()
            .id("inspector-tab-bar")
            .h(px(38.0))
            .w_full()
            .flex()
            .flex_row()
            .items_stretch()
            .bg(pal.bg_tab_bar)
            .border_b_1()
            .border_color(pal.border)
            .overflow_x_scroll();

        for tab in &self.open_tabs {
            let is_active = self.active_tab_key.as_ref() == Some(&tab.key);
            let open_key = tab.key.clone();
            let close_key = tab.key.clone();

            tab_strip = tab_strip.child(
                div()
                    .px(px(14.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .border_r_1()
                    .border_color(pal.border)
                    .bg(if is_active {
                        pal.bg_inspector
                    } else {
                        pal.bg_tab_bar
                    })
                    .when(is_active, |el| el.border_t_2().border_color(pal.accent))
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-open-{}", tab.key)))
                            .cursor_pointer()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_issue_in_tab(open_key.clone(), None, window, cx);
                            }))
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(px(12.0))
                                    .text_color(if is_active {
                                        pal.text_strong
                                    } else {
                                        pal.text_muted
                                    })
                                    .child(tab.key.as_str().to_owned()),
                            )
                            .when(is_active, |el| {
                                el.child(
                                    div()
                                        .max_w(px(140.0))
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(pal.text_muted)
                                        .child(tab.summary.clone()),
                                )
                            })
                            // Retained draft accent dot (§2.1)
                            .when(tab.dirty, |el| {
                                el.child(
                                    div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(pal.accent),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-close-{}", tab.key)))
                            .cursor_pointer()
                            .text_size(px(13.0))
                            .text_color(pal.text_caption)
                            .child("×")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_tab(close_key.clone(), false, window, cx);
                            })),
                    ),
            );
        }

        // `+` button opens a new tab via Quick Lookup
        tab_strip = tab_strip.child(
            div()
                .id("inspector-new-tab")
                .w(px(38.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(16.0))
                .text_color(pal.text_muted)
                .child("+")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_open_quick_lookup(&OpenQuickLookup, window, cx);
                })),
        );

        let Some(bundle) = self.active_detail.as_ref() else {
            return div()
                .w(px(560.0))
                .min_w(px(560.0))
                .h_full()
                .flex()
                .flex_col()
                .bg(pal.bg_inspector)
                .child(tab_strip)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(pal.text_muted)
                        .child("Select a ticket or press Ctrl+K to jump by key."),
                )
                .into_any_element();
        };

        let issue = &bundle.issue;
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);
        let sc = status_pill_colors(issue.status.category, dark);
        let prio_name = issue
            .priority
            .as_ref()
            .map(|p| p.name.as_str())
            .unwrap_or("Medium");
        let assignee_name = issue
            .assignee
            .as_ref()
            .map(|a| a.display_name.as_str())
            .unwrap_or("Unassigned");
        let assignee_initials = issue
            .assignee
            .as_ref()
            .map(|a| user_initials(&a.display_name))
            .unwrap_or_else(|| "–".to_owned());
        let assignee_bg = issue
            .assignee
            .as_ref()
            .map(|a| user_avatar_bg(&a.display_name))
            .unwrap_or(pal.border);
        let reporter_name = issue
            .reporter
            .as_ref()
            .map(|r| r.display_name.as_str())
            .unwrap_or("Unknown");
        let proj_name = self.project_display_name(&issue.project_key);
        let base_url = self
            .connection
            .as_ref()
            .map(|c| c.site.base_url.clone())
            .unwrap_or_else(|| "https://demo.atlassian.net".into());
        let browse_url = issue.browser_url(&base_url);
        let freshness = format_freshness(bundle.source, issue.fetched_at, now);

        // Active dropdown tray below the 3 field cards
        let dropdown_tray: Option<AnyElement> = match self.open_dropdown {
            ActiveDropdown::None => None,
            ActiveDropdown::Status => {
                let mut row = div()
                    .p_2()
                    .rounded(px(8.0))
                    .bg(pal.bg_raised)
                    .border_1()
                    .border_color(pal.border_control)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .mr_1()
                            .child("Valid transitions:"),
                    );
                for tr in &bundle.transitions {
                    let tr_c = tr.clone();
                    let tr_sc = status_pill_colors(tr.to_status.category, dark);
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("tr-drop-{}", tr.id)))
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(tr_sc.bg)
                            .border_1()
                            .border_color(pal.border_control)
                            .cursor_pointer()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(12.0))
                            .text_color(tr_sc.text)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.trigger_transition(tr_c.clone(), window, cx);
                            }))
                            .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(tr_sc.dot))
                            .child(tr.name.clone()),
                    );
                }
                Some(row.into_any_element())
            }
            ActiveDropdown::Priority => {
                let mut row = div()
                    .p_2()
                    .rounded(px(8.0))
                    .bg(pal.bg_raised)
                    .border_1()
                    .border_color(pal.border_control)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .mr_1()
                            .child("Set priority:"),
                    );
                for p in ["Highest", "High", "Medium", "Low", "Lowest"] {
                    let p_owned = p.to_owned();
                    let baseline = issue.clone();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("prio-drop-{p}")))
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(pal.bg_input)
                            .border_1()
                            .border_color(pal.border_control)
                            .cursor_pointer()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(12.0))
                            .text_color(pal.text_primary)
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
                            }))
                            .child(priority_icon(p, 13.0))
                            .child(p),
                    );
                }
                Some(row.into_any_element())
            }
            ActiveDropdown::Assignee => {
                let mut row = div()
                    .p_2()
                    .rounded(px(8.0))
                    .bg(pal.bg_raised)
                    .border_1()
                    .border_color(pal.border_control)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .mr_1()
                            .child("Assign to:"),
                    );
                for u in &bundle.assignable_users {
                    let uid = u.account_id.clone();
                    let baseline = issue.clone();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("assign-drop-{}", u.account_id)))
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(pal.bg_input)
                            .border_1()
                            .border_color(pal.border_control)
                            .cursor_pointer()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(12.0))
                            .text_color(pal.text_primary)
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
                            }))
                            .child(
                                div()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(9.0))
                                    .bg(user_avatar_bg(&u.display_name))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(9.0))
                                    .child(user_initials(&u.display_name)),
                            )
                            .child(u.display_name.clone()),
                    );
                }
                let baseline_unassign = issue.clone();
                row = row.child(
                    div()
                        .id("assign-drop-unassigned")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(pal.border_control)
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(pal.text_muted)
                        .child("Unassign")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.submit_issue_patch(
                                baseline_unassign.clone(),
                                IssuePatch {
                                    assignee_account_id: Some(None),
                                    ..Default::default()
                                },
                                false,
                                window,
                                cx,
                            );
                        })),
                );
                Some(row.into_any_element())
            }
        };

        // Labels row ending with Reporter · Updated (§2.1)
        let mut labels_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .text_color(pal.text_muted)
            .child(div().mr_1().child("Labels"));
        for lbl in &issue.labels {
            labels_row = labels_row.child(
                div()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(pal.bg_hover)
                    .text_color(pal.text_secondary)
                    .child(lbl.clone()),
            );
        }
        labels_row = labels_row
            .child(
                div()
                    .id("edit-labels-btn")
                    .h(px(22.0))
                    .px(px(7.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_dashed()
                    .border_color(pal.border_control)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .text_color(pal.text_muted)
                    .child("+")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.editing_labels = !this.editing_labels;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(format!(
                "Reporter {reporter_name} · Updated {} ago",
                format_relative_age(issue.updated_at, now)
            ));

        // LINKED ISSUES (§2.1)
        let mut links_section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(caption_label("LINKED ISSUES", pal));
        if issue.links.is_empty() {
            links_section = links_section.child(
                div()
                    .text_size(px(12.5))
                    .text_color(pal.text_muted)
                    .child("No linked issues."),
            );
        } else {
            for lnk in &issue.links {
                let k = lnk.target_key.clone();
                let s = lnk.target_summary.clone();
                links_section = links_section.child(
                    div()
                        .id(SharedString::from(format!("insp-lnk-{}", lnk.id)))
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(pal.bg_raised)
                        .border_1()
                        .border_color(pal.border)
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(pal.text_muted)
                                .child(lnk.relation.clone()),
                        )
                        .child(
                            div()
                                .font_family("monospace")
                                .text_size(px(12.0))
                                .text_color(pal.accent)
                                .child(lnk.target_key.as_str().to_owned()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(pal.text_primary)
                                .child(lnk.target_summary.clone()),
                        )
                        .when_some(lnk.target_status.clone(), |el, st| {
                            el.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_secondary)
                                    .child(st),
                            )
                        }),
                );
            }
        }

        // Comments / History section + Freshness label (§2.1)
        let activity_body: AnyElement = match self.activity_tab {
            ActivityTab::Comments => {
                let mut col = div().flex().flex_col().gap_3();
                for c in &bundle.comments {
                    col = col.child(
                        div()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(pal.bg_raised)
                            .border_1()
                            .border_color(pal.border)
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
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(20.0))
                                                    .h(px(20.0))
                                                    .rounded(px(10.0))
                                                    .bg(user_avatar_bg(&c.author.display_name))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(9.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_primary)
                                                    .child(user_initials(&c.author.display_name)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_primary)
                                                    .child(c.author.display_name.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_muted)
                                            .child(format_relative_age(c.updated_at, now)),
                                    ),
                            )
                            .child(render_adf_value(Some(&c.body_adf), pal)),
                    );
                }
                // Comment composer (§2.1)
                col = col.child(
                    div()
                        .pt_2()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_secondary)
                                .child("Add a comment"),
                        )
                        .child(Textarea::new(&self.comment_input))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(pal.text_muted)
                                        .child("Draft kept locally until you submit"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(kbd_cap("Ctrl", pal))
                                        .child(kbd_cap("Enter", pal))
                                        .child(
                                            div()
                                                .id("submit-comment-btn")
                                                .h(px(30.0))
                                                .px(px(14.0))
                                                .rounded(px(6.0))
                                                .bg(pal.accent)
                                                .text_color(pal.accent_on)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_size(px(12.5))
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .child("Comment")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.submit_comment(window, cx);
                                                })),
                                        ),
                                ),
                        ),
                );
                col.into_any_element()
            }
            ActivityTab::History => {
                let mut col = div().flex().flex_col().gap_2();
                if bundle.history.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(pal.text_muted)
                            .child("No changelog entries loaded."),
                    );
                } else {
                    for entry in &bundle.history {
                        let author = entry
                            .author
                            .as_ref()
                            .map(|a| a.display_name.as_str())
                            .unwrap_or("System");
                        let detail = entry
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
                                .p(px(10.0))
                                .rounded(px(6.0))
                                .bg(pal.bg_raised)
                                .border_1()
                                .border_color(pal.border)
                                .text_size(px(12.0))
                                .text_color(pal.text_secondary)
                                .child(format!(
                                    "{author} · {} — {detail}",
                                    format_relative_age(entry.created_at, now)
                                )),
                        );
                    }
                }
                col.into_any_element()
            }
        };

        let is_plain_editable = issue
            .description_adf
            .as_ref()
            .and_then(|v| AdfDocument::from_value(v.clone()).ok())
            .is_none_or(|d| d.is_plain_editable());

        div()
            .w(px(560.0))
            .min_w(px(560.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(pal.bg_inspector)
            .child(tab_strip)
            // Unsaved tab close warning
            .when_some(self.close_tab_warning.clone(), |el, warn_key| {
                el.child(
                    div()
                        .px_4()
                        .py_2()
                        .bg(pal.warning_bg)
                        .border_b_1()
                        .border_color(pal.warning_border)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(pal.warning_text)
                                .child(format!("Tab {warn_key} has unsaved edits. Close anyway?")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    Button::new("discard-close")
                                        .danger()
                                        .small()
                                        .label("Discard")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_tab(warn_key.clone(), true, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("keep-tab")
                                        .ghost()
                                        .small()
                                        .label("Keep")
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
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_6()
                    .py_5()
                    .flex()
                    .flex_col()
                    .gap(px(18.0))
                    // Inspector Header: Type icon, {Type} · {Project} /, key, Copy link, Open in Jira ↗
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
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
                                            .gap(px(8.0))
                                            .child(issue_type_icon(
                                                &issue.issue_type.name,
                                                issue.issue_type.subtask,
                                                16.0,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .text_color(pal.text_muted)
                                                    .child(format!(
                                                        "{} · {} /",
                                                        issue.issue_type.name, proj_name
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .font_family("monospace")
                                                    .text_size(px(12.0))
                                                    .text_color(pal.text_primary)
                                                    .child(issue.key.as_str().to_owned()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id("insp-copy-link")
                                                    .h(px(28.0))
                                                    .px(px(10.0))
                                                    .rounded(px(6.0))
                                                    .border_1()
                                                    .border_color(pal.border_control)
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .text_size(px(12.0))
                                                    .text_color(pal.text_secondary)
                                                    .child("Copy link")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.copy_active_issue_link(cx);
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .id("insp-open-jira")
                                                    .h(px(28.0))
                                                    .px(px(10.0))
                                                    .rounded(px(6.0))
                                                    .border_1()
                                                    .border_color(pal.border_control)
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .text_size(px(12.0))
                                                    .text_color(pal.text_secondary)
                                                    .child("Open in Jira ↗")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Err(e) = open::that(&browse_url) {
                                                            this.record_error(format!(
                                                                "Failed to open browser: {e}"
                                                            ));
                                                            cx.notify();
                                                        }
                                                    })),
                                            ),
                                    ),
                            )
                            // Summary 21 px heading (click to edit inline)
                            .child(if self.editing_summary {
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(div().flex_1().child(Input::new(&self.summary_input)))
                                    .child(
                                        div()
                                            .id("save-summary-inline")
                                            .h(px(32.0))
                                            .px(px(12.0))
                                            .rounded(px(6.0))
                                            .bg(pal.accent)
                                            .text_color(pal.accent_on)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(12.0))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .child("Save")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_active_edits(false, window, cx);
                                            })),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .id("summary-heading")
                                    .cursor_pointer()
                                    .text_size(px(21.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_strong)
                                    .child(issue.summary.clone())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.editing_summary = true;
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            }),
                    )
                    // Conflict banner if concurrent server change detected (ADR-008)
                    .when_some(self.conflict_state.clone(), |el, conflict| {
                        let key_reload = conflict.baseline.key.clone();
                        el.child(
                            div()
                                .p_3()
                                .rounded(px(8.0))
                                .bg(pal.warning_bg)
                                .border_1()
                                .border_color(pal.warning_border)
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(pal.warning_text)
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
                                            Button::new("conflict-reload")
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
                                            Button::new("conflict-overwrite")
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
                    // Three dropdown field cards: Status, Priority, Assignee (§2.1)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("card-status")
                                    .flex_1()
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(pal.bg_raised)
                                    .border_1()
                                    .border_color(if self.open_dropdown == ActiveDropdown::Status {
                                        pal.accent
                                    } else {
                                        pal.border
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !is_offline {
                                            this.open_dropdown =
                                                if this.open_dropdown == ActiveDropdown::Status {
                                                    ActiveDropdown::None
                                                } else {
                                                    ActiveDropdown::Status
                                                };
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(pal.text_caption)
                                            .child("Status"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(sc.text)
                                            .child(
                                                div()
                                                    .w(px(7.0))
                                                    .h(px(7.0))
                                                    .rounded(px(4.0))
                                                    .bg(sc.dot),
                                            )
                                            .child(format!("{} ▾", issue.status.name)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("card-priority")
                                    .flex_1()
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(pal.bg_raised)
                                    .border_1()
                                    .border_color(
                                        if self.open_dropdown == ActiveDropdown::Priority {
                                            pal.accent
                                        } else {
                                            pal.border
                                        },
                                    )
                                    .cursor_pointer()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !is_offline {
                                            this.open_dropdown =
                                                if this.open_dropdown == ActiveDropdown::Priority {
                                                    ActiveDropdown::None
                                                } else {
                                                    ActiveDropdown::Priority
                                                };
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(pal.text_caption)
                                            .child("Priority"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.text_primary)
                                            .child(priority_icon(prio_name, 14.0))
                                            .child(format!("{prio_name} ▾")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("card-assignee")
                                    .flex_1()
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(pal.bg_raised)
                                    .border_1()
                                    .border_color(
                                        if self.open_dropdown == ActiveDropdown::Assignee {
                                            pal.accent
                                        } else {
                                            pal.border
                                        },
                                    )
                                    .cursor_pointer()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !is_offline {
                                            this.open_dropdown =
                                                if this.open_dropdown == ActiveDropdown::Assignee {
                                                    ActiveDropdown::None
                                                } else {
                                                    ActiveDropdown::Assignee
                                                };
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(pal.text_caption)
                                            .child("Assignee"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.text_primary)
                                            .child(
                                                div()
                                                    .w(px(18.0))
                                                    .h(px(18.0))
                                                    .rounded(px(9.0))
                                                    .bg(assignee_bg)
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(9.0))
                                                    .child(assignee_initials),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .child(format!("{assignee_name} ▾")),
                                            ),
                                    ),
                            ),
                    )
                    .when_some(dropdown_tray, |el, tray| el.child(tray))
                    // Required transition fields prompt (FR-06)
                    .when_some(self.pending_transition.clone(), |el, prompt| {
                        let allowed = prompt
                            .transition
                            .required_fields()
                            .first()
                            .map(|f| f.allowed_values.clone())
                            .unwrap_or_else(|| vec!["Done".into(), "Won't Do".into()]);
                        let mut choices = div().flex().flex_row().gap_2();
                        for opt in allowed {
                            let active = prompt.selected_resolution == opt;
                            let opt_c = opt.clone();
                            choices = choices.child(
                                div()
                                    .id(SharedString::from(format!("res-choice-{opt}")))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .bg(if active { pal.accent } else { pal.bg_input })
                                    .text_color(if active {
                                        pal.accent_on
                                    } else {
                                        pal.text_secondary
                                    })
                                    .border_1()
                                    .border_color(pal.border_control)
                                    .text_size(px(12.0))
                                    .child(opt)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(p) = this.pending_transition.as_mut() {
                                            p.selected_resolution = opt_c.clone();
                                            cx.notify();
                                        }
                                    })),
                            );
                        }
                        let p_confirm = prompt.clone();
                        el.child(
                            div()
                                .p_3()
                                .rounded(px(8.0))
                                .bg(pal.bg_raised)
                                .border_1()
                                .border_color(pal.accent)
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_strong)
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
                                            div()
                                                .id("confirm-tr-btn")
                                                .px(px(12.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .bg(pal.accent)
                                                .text_color(pal.accent_on)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_size(px(12.0))
                                                .cursor_pointer()
                                                .child("Confirm Transition")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    let req = TransitionRequest {
                                                        transition_id: p_confirm
                                                            .transition
                                                            .id
                                                            .clone(),
                                                        fields: BTreeMap::from([(
                                                            "resolution".into(),
                                                            serde_json::json!({
                                                                "name": p_confirm.selected_resolution
                                                            }),
                                                        )]),
                                                        comment_adf: None,
                                                    };
                                                    this.execute_transition_request(
                                                        p_confirm.issue_key.clone(),
                                                        req,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("cancel-tr-btn")
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .cursor_pointer()
                                                .text_size(px(12.0))
                                                .text_color(pal.text_muted)
                                                .child("Cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.pending_transition = None;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    })
                    .child(labels_row)
                    .when(self.editing_labels, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&self.labels_input).small()))
                                .child(
                                    div()
                                        .id("save-labels-btn")
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(6.0))
                                        .bg(pal.accent)
                                        .text_color(pal.accent_on)
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .child("Save")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_active_edits(false, window, cx);
                                        })),
                                ),
                        )
                    })
                    // DESCRIPTION (lossless ADF)
                    .child(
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
                                    .child(caption_label("DESCRIPTION", pal))
                                    .child(
                                        div()
                                            .id("toggle-desc-edit")
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_muted)
                                            .child(if self.editing_description {
                                                "Preview ADF"
                                            } else if is_plain_editable {
                                                "Edit"
                                            } else {
                                                "Append note"
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if is_offline {
                                                    return;
                                                }
                                                this.editing_description =
                                                    !this.editing_description;
                                                if this.editing_description && !is_plain_editable {
                                                    this.description_input.update(cx, |s, cx| {
                                                        s.set_value("", window, cx)
                                                    });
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
                                        div()
                                            .id("save-desc-btn")
                                            .w(px(120.0))
                                            .h(px(28.0))
                                            .rounded(px(6.0))
                                            .bg(pal.accent)
                                            .text_color(pal.accent_on)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(12.0))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child("Save (Ctrl+S)")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_active_edits(false, window, cx);
                                            })),
                                    )
                                    .into_any_element()
                            } else {
                                render_adf_value(issue.description_adf.as_ref(), pal)
                            }),
                    )
                    // LINKED ISSUES
                    .child(links_section)
                    // Comments {n} / History tab pair beside freshness label (§2.1)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .pt_2()
                            .border_t_1()
                            .border_color(pal.border)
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
                                            .gap_1()
                                            .child(
                                                div()
                                                    .id("act-tab-comments")
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .cursor_pointer()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .bg(if self.activity_tab == ActivityTab::Comments
                                                    {
                                                        pal.bg_selected
                                                    } else {
                                                        pal.bg_inspector
                                                    })
                                                    .text_color(
                                                        if self.activity_tab == ActivityTab::Comments
                                                        {
                                                            pal.text_strong
                                                        } else {
                                                            pal.text_muted
                                                        },
                                                    )
                                                    .child(format!(
                                                        "Comments {}",
                                                        bundle.comments.len()
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.activity_tab = ActivityTab::Comments;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .id("act-tab-history")
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .cursor_pointer()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .bg(if self.activity_tab == ActivityTab::History {
                                                        pal.bg_selected
                                                    } else {
                                                        pal.bg_inspector
                                                    })
                                                    .text_color(
                                                        if self.activity_tab == ActivityTab::History {
                                                            pal.text_strong
                                                        } else {
                                                            pal.text_muted
                                                        },
                                                    )
                                                    .child("History")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.activity_tab = ActivityTab::History;
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_muted)
                                            .child(freshness),
                                    ),
                            )
                            .child(activity_body),
                    ),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Screen 2: Quick Lookup Overlay (§2.2)
    // -------------------------------------------------------------------------

    fn render_quick_lookup_overlay(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let dark = self.dark_mode;
        let now = Utc::now();
        let raw_q = self.quick_lookup_input.read(cx).value().to_string();
        let trimmed_q = raw_q.trim();
        let q_upper = trimmed_q.to_ascii_uppercase();
        let host = self
            .connection
            .as_ref()
            .map(|c| host_from_url(&c.site.base_url))
            .unwrap_or_else(|| "demo.atlassian.net".into());
        let freshness = self
            .coverage
            .as_ref()
            .and_then(|c| c.last_sync_at)
            .map(|t| format!("Index fresh · {}", format_relative_age(t, now)))
            .unwrap_or_else(|| "Index ready".to_owned());

        let mut list = div()
            .id("ql-listbox")
            .p(px(6.0))
            .max_h(px(420.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.0));

        // Group 1: ISSUES · CACHED
        list = list.child(caption_label("ISSUES · CACHED", pal));
        for (idx, issue) in self.quick_lookup_hits.iter().enumerate() {
            let is_sel = idx == self.quick_lookup_selected;
            let sc = status_pill_colors(issue.status.category, dark);
            let k_str = issue.key.as_str();
            let (prefix, tail) = if !q_upper.is_empty() && k_str.starts_with(&q_upper) {
                (&k_str[..q_upper.len()], &k_str[q_upper.len()..])
            } else {
                ("", k_str)
            };
            let k = issue.key.clone();
            let s = issue.summary.clone();

            list = list.child(
                div()
                    .id(SharedString::from(format!("ql-hit-{}", issue.key)))
                    .h(px(40.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .bg(if is_sel {
                        pal.bg_selected
                    } else {
                        pal.bg_input
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.overlay = ActiveOverlay::None;
                        this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                    }))
                    .child(
                        div()
                            .w(px(78.0))
                            .font_family("monospace")
                            .text_size(px(12.5))
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .text_color(pal.accent)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(prefix.to_owned()),
                            )
                            .child(div().text_color(pal.text_secondary).child(tail.to_owned())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(pal.text_primary)
                            .child(issue.summary.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.5))
                            .text_color(sc.text)
                            .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(sc.dot))
                            .child(issue.status.name.clone()),
                    )
                    .child(
                        div()
                            .w(px(48.0))
                            .text_right()
                            .text_size(px(11.0))
                            .text_color(pal.text_caption)
                            .child(format_relative_age(issue.updated_at, now)),
                    ),
            );
        }

        // Group 2: NOT CACHED (only when query looks like an issue key — §2.2)
        if is_valid_issue_key(trimmed_q) {
            let key_lookup = IssueKey::new(q_upper.clone());
            list = list
                .child(div().mt_2().child(caption_label("NOT CACHED", pal)))
                .child(
                    div()
                        .id("ql-server-fallback")
                        .h(px(40.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.overlay = ActiveOverlay::None;
                            this.open_issue_in_tab(key_lookup.clone(), None, window, cx);
                        }))
                        .child(stroke_icon(StrokeIcon::Globe, 16.0, pal.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(13.0))
                                .text_color(pal.text_primary)
                                .child(format!("Look up {q_upper} on {host}")),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(pal.text_muted)
                                .child("Server fallback"),
                        ),
                );
        }

        // Group 3: COMMANDS (§2.2)
        let q_for_cs = trimmed_q.to_owned();
        list = list
            .child(div().mt_2().child(caption_label("COMMANDS", pal)))
            .child(
                div()
                    .id("ql-cmd-content-search")
                    .h(px(40.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.overlay = ActiveOverlay::ContentSearch;
                        let q = q_for_cs.clone();
                        this.content_search_input
                            .update(cx, |s, cx| s.set_value(q.clone(), window, cx));
                        this.run_content_search(q, window, cx);
                        let fh = this.content_search_input.focus_handle(cx);
                        window.focus(&fh, cx);
                        cx.notify();
                    }))
                    .child(stroke_icon(StrokeIcon::ContentSearch, 16.0, pal.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.0))
                            .text_color(pal.text_primary)
                            .child(if trimmed_q.is_empty() {
                                "Open content search".to_owned()
                            } else {
                                format!("Search content for “{trimmed_q}”")
                            }),
                    )
                    .child(kbd_cap("Ctrl", pal))
                    .child(kbd_cap("Shift", pal))
                    .child(kbd_cap("F", pal)),
            );

        let ql = trimmed_q.to_lowercase();
        for proj in &self.projects {
            if ql.is_empty()
                || proj.key.as_str().to_lowercase().starts_with(&ql)
                || proj.name.to_lowercase().starts_with(&ql)
            {
                let pk = proj.key.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("ql-proj-{}", proj.key)))
                        .h(px(40.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.overlay = ActiveOverlay::None;
                            this.select_project(pk.clone(), ProjectPreset::All, window, cx);
                        }))
                        .child(stroke_icon(StrokeIcon::Folder, 16.0, pal.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(13.0))
                                .text_color(pal.text_primary)
                                .child(format!("Go to project: {}", proj.name)),
                        ),
                );
            }
        }

        // Backdrop 96 px from top, 640 px dialog (§2.2)
        div()
            .absolute()
            .inset_0()
            .bg(pal.overlay_backdrop)
            .pt(px(96.0))
            .px_4()
            .flex()
            .justify_center()
            .items_start()
            .child(
                div()
                    .w(px(640.0))
                    .rounded(px(12.0))
                    .bg(pal.bg_input)
                    .border_1()
                    .border_color(pal.border_control)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(52.0))
                            .px_4()
                            .border_b_1()
                            .border_color(pal.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(stroke_icon(StrokeIcon::Search, 16.0, pal.text_muted))
                            .child(
                                div()
                                    .flex_1()
                                    .font_family("monospace")
                                    .child(Input::new(&self.quick_lookup_input)),
                            )
                            .child(kbd_cap("Esc", pal)),
                    )
                    .child(list)
                    .child(
                        div()
                            .h(px(36.0))
                            .px_4()
                            .border_t_1()
                            .border_color(pal.border)
                            .bg(pal.bg_chrome)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_1()
                                            .child(kbd_cap("↑", pal))
                                            .child(kbd_cap("↓", pal))
                                            .child("navigate"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_1()
                                            .child(kbd_cap("Enter", pal))
                                            .child("open in tab"),
                                    ),
                            )
                            .child(freshness),
                    ),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Screen 3: Content Search Overlay (§2.3)
    // -------------------------------------------------------------------------

    fn render_content_search_overlay(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let dark = self.dark_mode;
        let now = Utc::now();
        let is_local = self.content_search_mode == ContentSearchMode::LocalFts5;
        let host = self
            .connection
            .as_ref()
            .map(|c| host_from_url(&c.site.base_url))
            .unwrap_or_else(|| "demo.atlassian.net".into());

        let proj_chip_label = match &self.content_search_project {
            Some(pk) => format!("Projects: {pk} ▾"),
            None => "Projects: All ▾".to_owned(),
        };
        let field_chip_label = match self.content_search_field {
            Some(SearchFieldKind::Summary) => "Fields: Summary ▾",
            Some(SearchFieldKind::Description) => "Fields: Description ▾",
            Some(SearchFieldKind::Comment) => "Fields: Comments ▾",
            _ => "Fields: All ▾",
        };
        let status_chip_label = match &self.content_search_status {
            Some(s) => format!("Status: {s} ▾"),
            None => "Status ▾".to_owned(),
        };

        let summary_text = if is_local {
            if let Some(resp) = &self.content_search_response {
                let match_count: usize = resp.hits.iter().map(|h| h.excerpts.len()).sum();
                format!(
                    "{match_count} matches in {} issues · {} ms · ranked by relevance",
                    resp.hits.len(),
                    self.content_search_elapsed_ms
                )
            } else {
                "Type to search local SQLite FTS5 index".to_owned()
            }
        } else {
            format!(
                "{} server results · Jira text rules apply",
                self.live_search_issues.len()
            )
        };

        let body: AnyElement = if is_local {
            let mut left_col = div()
                .id("cs-local-left")
                .w(px(530.0))
                .h_full()
                .overflow_y_scroll()
                .p_2()
                .border_r_1()
                .border_color(pal.border)
                .flex()
                .flex_col()
                .gap(px(10.0));

            let mut preview_target: Option<(&SearchHit, &SearchExcerpt)> = None;

            if let Some(resp) = &self.content_search_response {
                if resp.hits.is_empty() {
                    left_col = left_col.child(
                        div()
                            .p_6()
                            .text_size(px(13.0))
                            .text_color(pal.text_muted)
                            .child("No local matches. Try Live Jira (JQL) for server-wide search."),
                    );
                } else {
                    for hit in &resp.hits {
                        let sc = status_pill_colors(hit.status_category, dark);
                        let mut grp = div().flex().flex_col().gap(px(2.0)).child(
                            div()
                                .px(px(10.0))
                                .py(px(6.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .font_family("monospace")
                                        .text_size(px(12.0))
                                        .text_color(pal.accent)
                                        .child(hit.issue_key.as_str().to_owned()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(px(13.0))
                                        .text_color(pal.text_primary)
                                        .child(hit.summary.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.0))
                                        .text_size(px(11.5))
                                        .text_color(sc.text)
                                        .child(
                                            div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(sc.dot),
                                        )
                                        .child(hit.status_name.clone()),
                                ),
                        );

                        for (ex_idx, ex) in hit.excerpts.iter().enumerate() {
                            let is_sel =
                                self.selected_excerpt_id == Some((hit.issue_key.clone(), ex_idx));
                            if is_sel || preview_target.is_none() {
                                preview_target = Some((hit, ex));
                            }
                            let field_cap = match ex.field {
                                SearchFieldKind::Key => "KEY",
                                SearchFieldKind::Summary => "SUMMARY",
                                SearchFieldKind::Description => "DESCRIPTION",
                                SearchFieldKind::Comment => "COMMENT",
                            };
                            let meta = match (&ex.author, ex.updated_at) {
                                (Some(a), Some(t)) => {
                                    format!("{a} · {}", format_relative_age(t, now))
                                }
                                (None, Some(t)) => {
                                    format!("updated {}", format_relative_age(t, now))
                                }
                                _ => String::new(),
                            };
                            let sel_key = hit.issue_key.clone();
                            grp = grp.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "cs-ex-{}-{ex_idx}",
                                        hit.issue_key
                                    )))
                                    .pl(px(22.0))
                                    .pr(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(7.0))
                                    .cursor_pointer()
                                    .bg(if is_sel {
                                        pal.bg_selected
                                    } else {
                                        pal.bg_input
                                    })
                                    .when(is_sel, |el| el.border_l_2().border_color(pal.accent))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected_excerpt_id = Some((sel_key.clone(), ex_idx));
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .text_size(px(11.0))
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.text_secondary)
                                                    .child(field_cap),
                                            )
                                            .child(div().text_color(pal.text_muted).child(meta)),
                                    )
                                    .child(render_highlighted_snippet(&ex.snippet, pal)),
                            );
                        }
                        left_col = left_col.child(grp);
                    }
                }
            }

            // Right preview column + Coverage of this search card (§2.3)
            let mut right_col = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .p(px(18.0))
                .bg(pal.bg_chrome)
                .flex()
                .flex_col()
                .gap(px(14.0));

            if let Some((hit, ex)) = preview_target {
                let field_lbl = match ex.field {
                    SearchFieldKind::Key => "KEY",
                    SearchFieldKind::Summary => "SUMMARY",
                    SearchFieldKind::Description => "DESCRIPTION",
                    SearchFieldKind::Comment => "COMMENT",
                };
                let open_k1 = hit.issue_key.clone();
                let open_s1 = hit.summary.clone();
                let open_k2 = hit.issue_key.clone();
                let open_s2 = hit.summary.clone();
                let jump_to_comments = ex.field == SearchFieldKind::Comment;

                right_col = right_col
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .text_size(px(12.0))
                            .text_color(pal.text_muted)
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_color(pal.text_primary)
                                    .child(hit.issue_key.as_str().to_owned()),
                            )
                            .child("·")
                            .child(field_lbl)
                            .when_some(ex.author.clone(), |el, a| el.child("·").child(a)),
                    )
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_strong)
                            .child(hit.summary.clone()),
                    )
                    .child(
                        div()
                            .p(px(14.0))
                            .rounded(px(8.0))
                            .bg(pal.bg_input)
                            .border_1()
                            .border_color(pal.border)
                            .child(render_highlighted_snippet(&ex.snippet, pal)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .id("cs-open-at-match")
                                    .h(px(30.0))
                                    .px(px(12.0))
                                    .rounded(px(6.0))
                                    .bg(pal.accent)
                                    .text_color(pal.accent_on)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .child("Open at match")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.overlay = ActiveOverlay::None;
                                        if jump_to_comments {
                                            this.activity_tab = ActivityTab::Comments;
                                        }
                                        this.open_issue_in_tab(
                                            open_k1.clone(),
                                            Some(open_s1.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .id("cs-open-new-tab")
                                    .h(px(30.0))
                                    .px(px(12.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(pal.border_control)
                                    .text_size(px(12.0))
                                    .text_color(pal.text_secondary)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .child("Open in new tab")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.overlay = ActiveOverlay::None;
                                        this.open_issue_in_tab(
                                            open_k2.clone(),
                                            Some(open_s2.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    );
            }

            // Coverage of this search panel (§2.3)
            let mut cov_grid = div().flex().flex_row().flex_wrap().gap_4();
            if let Some(cov) = self.coverage.as_ref() {
                for (pk, st) in &cov.project_states {
                    let (st_label, st_color) = match st {
                        ProjectIndexState::Complete => {
                            ("Full · comments complete", pal.success_text)
                        }
                        ProjectIndexState::CommentsPartial => {
                            ("Comments partial", pal.warning_text)
                        }
                        ProjectIndexState::SyncFailed => ("Last sync failed", pal.danger),
                    };
                    cov_grid = cov_grid.child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_color(pal.text_primary)
                                    .child(pk.as_str().to_owned()),
                            )
                            .child(div().text_color(st_color).child(st_label)),
                    );
                }
            }
            right_col = right_col.child(
                div()
                    .mt_auto()
                    .p_3()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(pal.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(px(12.0))
                    .text_color(pal.text_muted)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_secondary)
                            .child("Coverage of this search"),
                    )
                    .child(cov_grid)
                    .child(
                        "Cached content only — not every issue on the server. Use Live Jira for server-wide text search.",
                    ),
            );

            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(left_col)
                .child(right_col)
                .into_any_element()
        } else {
            // Live Jira (JQL) results view (§2.3)
            let mut live_col = div()
                .id("cs-live-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_4()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(pal.bg_tab_bar)
                        .border_1()
                        .border_color(pal.border)
                        .font_family("monospace")
                        .text_size(px(12.5))
                        .text_color(pal.text_secondary)
                        .child(if self.live_search_jql.is_empty() {
                            "Enter text to generate Jira JQL…".to_owned()
                        } else {
                            self.live_search_jql.clone()
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(pal.text_muted)
                        .child(format!(
                            "Results from {host} · page 1 · Jira matches whole words, not substrings"
                        )),
                );

            for issue in &self.live_search_issues {
                let k = issue.key.clone();
                let s = issue.summary.clone();
                live_col = live_col.child(
                    div()
                        .id(SharedString::from(format!("cs-live-{}", issue.key)))
                        .h(px(38.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.overlay = ActiveOverlay::None;
                            this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                        }))
                        .child(
                            div()
                                .w(px(74.0))
                                .font_family("monospace")
                                .text_size(px(12.0))
                                .text_color(pal.accent)
                                .child(issue.key.as_str().to_owned()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.0))
                                .text_color(pal.text_primary)
                                .child(issue.summary.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(pal.text_muted)
                                .child(issue.status.name.clone()),
                        ),
                );
            }
            live_col.into_any_element()
        };

        // 1040 × 720 px dialog positioned 64 px from top (§2.3)
        div()
            .absolute()
            .inset_0()
            .bg(pal.overlay_backdrop)
            .pt(px(64.0))
            .px_4()
            .flex()
            .justify_center()
            .items_start()
            .child(
                div()
                    .w(px(1040.0))
                    .h(px(720.0))
                    .rounded(px(12.0))
                    .bg(pal.bg_input)
                    .border_1()
                    .border_color(pal.border_control)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    // Search bar + Segmented Local index / Live Jira (JQL)
                    .child(
                        div()
                            .h(px(52.0))
                            .px_4()
                            .border_b_1()
                            .border_color(pal.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(stroke_icon(StrokeIcon::ContentSearch, 16.0, pal.text_muted))
                            .child(div().flex_1().child(Input::new(&self.content_search_input)))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .p(px(3.0))
                                    .gap(px(2.0))
                                    .rounded(px(8.0))
                                    .bg(pal.bg_tab_bar)
                                    .border_1()
                                    .border_color(pal.border)
                                    .child(
                                        div()
                                            .id("cs-seg-local")
                                            .h(px(28.0))
                                            .px(px(12.0))
                                            .rounded(px(6.0))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .bg(if is_local {
                                                pal.border_control
                                            } else {
                                                pal.bg_tab_bar
                                            })
                                            .text_color(if is_local {
                                                pal.text_strong
                                            } else {
                                                pal.text_muted
                                            })
                                            .child("Local index")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.content_search_mode =
                                                    ContentSearchMode::LocalFts5;
                                                let q = this
                                                    .content_search_input
                                                    .read(cx)
                                                    .value()
                                                    .to_string();
                                                this.run_content_search(q, window, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("cs-seg-live")
                                            .h(px(28.0))
                                            .px(px(12.0))
                                            .rounded(px(6.0))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .bg(if !is_local {
                                                pal.border_control
                                            } else {
                                                pal.bg_tab_bar
                                            })
                                            .text_color(if !is_local {
                                                pal.text_strong
                                            } else {
                                                pal.text_muted
                                            })
                                            .child("Live Jira (JQL)")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.content_search_mode =
                                                    ContentSearchMode::LiveJql;
                                                let q = this
                                                    .content_search_input
                                                    .read(cx)
                                                    .value()
                                                    .to_string();
                                                this.run_content_search(q, window, cx);
                                            })),
                                    ),
                            )
                            .child(kbd_cap("Esc", pal)),
                    )
                    // Filter chip row + summary
                    .child(
                        div()
                            .px_4()
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(pal.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(filter_chip(
                                "cs-f-proj",
                                &proj_chip_label,
                                self.content_search_project.is_some(),
                                pal,
                                cx.listener(|this, _, window, cx| {
                                    let keys: Vec<ProjectKey> =
                                        this.projects.iter().map(|p| p.key.clone()).collect();
                                    this.content_search_project = match &this.content_search_project
                                    {
                                        None => keys.first().cloned(),
                                        Some(cur) => {
                                            let pos = keys.iter().position(|k| k == cur);
                                            pos.and_then(|i| keys.get(i + 1).cloned())
                                        }
                                    };
                                    let q = this.content_search_input.read(cx).value().to_string();
                                    this.run_content_search(q, window, cx);
                                }),
                            ))
                            .child(filter_chip(
                                "cs-f-field",
                                field_chip_label,
                                self.content_search_field.is_some(),
                                pal,
                                cx.listener(|this, _, window, cx| {
                                    this.content_search_field = match this.content_search_field {
                                        None => Some(SearchFieldKind::Summary),
                                        Some(SearchFieldKind::Summary) => {
                                            Some(SearchFieldKind::Description)
                                        }
                                        Some(SearchFieldKind::Description) => {
                                            Some(SearchFieldKind::Comment)
                                        }
                                        _ => None,
                                    };
                                    let q = this.content_search_input.read(cx).value().to_string();
                                    this.run_content_search(q, window, cx);
                                }),
                            ))
                            .child(filter_chip(
                                "cs-f-status",
                                &status_chip_label,
                                self.content_search_status.is_some(),
                                pal,
                                cx.listener(|this, _, window, cx| {
                                    this.content_search_status =
                                        match this.content_search_status.as_deref() {
                                            None => Some("In Progress".into()),
                                            Some("In Progress") => Some("To Do".into()),
                                            Some("To Do") => Some("Done".into()),
                                            _ => None,
                                        };
                                    let q = this.content_search_input.read(cx).value().to_string();
                                    this.run_content_search(q, window, cx);
                                }),
                            ))
                            .when(is_local, |el| {
                                el.child(filter_chip(
                                    "cs-f-lit",
                                    "Literal",
                                    self.content_search_literal,
                                    pal,
                                    cx.listener(|this, _, window, cx| {
                                        this.content_search_literal = !this.content_search_literal;
                                        let q =
                                            this.content_search_input.read(cx).value().to_string();
                                        this.run_content_search(q, window, cx);
                                    }),
                                ))
                            })
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_muted)
                                    .child(summary_text),
                            ),
                    )
                    .child(body),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Settings & Jira Cloud Connection Modal
    // -------------------------------------------------------------------------

    fn render_settings_overlay(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let policy = self.settings_cache_policy;
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);

        div()
            .absolute()
            .inset_0()
            .bg(pal.overlay_backdrop)
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(580.0))
                    .p_5()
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
                                    .child("Settings & Jira Cloud Connection"),
                            )
                            .child(
                                div()
                                    .id("close-settings")
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.overlay = ActiveOverlay::None;
                                        cx.notify();
                                    }))
                                    .child(kbd_cap("Esc", pal)),
                            ),
                    )
                    .child(caption_label("JIRA CLOUD CONNECTION (PERSONAL API TOKEN)", pal))
                    .child(Input::new(&self.settings_url_input))
                    .child(Input::new(&self.settings_email_input))
                    .child(Input::new(&self.settings_token_input))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .child("Tokens are stored exclusively in OS keyring/secret-service — never in SQLite or logs."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                div()
                                    .id("connect-jira-btn")
                                    .h(px(30.0))
                                    .px(px(12.0))
                                    .rounded(px(6.0))
                                    .bg(pal.accent)
                                    .text_color(pal.accent_on)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .child("Connect & Verify (/myself)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.connect_jira_from_settings(window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("switch-demo-btn")
                                    .h(px(30.0))
                                    .px(px(12.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(pal.border_control)
                                    .text_size(px(12.0))
                                    .text_color(pal.text_secondary)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .child("Use Demo Workspace")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let svc = this.service.clone();
                                        let h = this.run_tokio(async move {
                                            svc.switch_to_demo().await
                                        });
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
                    .child(caption_label("APPEARANCE & OFFLINE", pal))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(filter_chip(
                                "set-theme-toggle",
                                if self.dark_mode {
                                    "Theme: Dark (switch to Light)"
                                } else {
                                    "Theme: Light (switch to Dark)"
                                },
                                true,
                                pal,
                                cx.listener(|this, _, window, cx| {
                                    this.dark_mode = !this.dark_mode;
                                    Theme::change(
                                        if this.dark_mode {
                                            ThemeMode::Dark
                                        } else {
                                            ThemeMode::Light
                                        },
                                        Some(window),
                                        cx,
                                    );
                                    cx.notify();
                                }),
                            ))
                            .child(filter_chip(
                                "set-offline-toggle",
                                if is_offline {
                                    "Network: Offline (go Online)"
                                } else {
                                    "Network: Online (simulate Offline)"
                                },
                                is_offline,
                                pal,
                                cx.listener(move |this, _, window, cx| {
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
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                }),
                            )),
                    )
                    .child(caption_label("CACHE POLICY", pal))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(self.cache_policy_chip(
                                "Disabled",
                                CachePolicy::Disabled,
                                policy,
                                pal,
                                cx,
                            ))
                            .child(self.cache_policy_chip(
                                "Metadata only",
                                CachePolicy::MetadataOnly,
                                policy,
                                pal,
                                cx,
                            ))
                            .child(self.cache_policy_chip(
                                "Full selected projects",
                                CachePolicy::FullSelectedProjects,
                                policy,
                                pal,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .pt_3()
                            .border_t_1()
                            .border_color(pal.border)
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_muted)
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
                    ),
            )
            .into_any_element()
    }

    fn cache_policy_chip(
        &self,
        label: &str,
        target: CachePolicy,
        current: CachePolicy,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        filter_chip(
            SharedString::from(format!("cp-{label}")),
            label,
            current == target,
            pal,
            cx.listener(move |this, _, window, cx| {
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
                            this.toast_banner = Some(format!("Cache policy: {target:?}"));
                            cx.notify();
                        });
                    }
                })
                .detach();
            }),
        )
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette();
        let dark = self.dark_mode;
        let site_base_url = self
            .connection
            .as_ref()
            .map(|c| c.site.base_url.clone())
            .unwrap_or_else(|| "https://demo.atlassian.net".into());

        let left_nav = if self.sidebar_collapsed {
            self.render_icon_rail(&pal, cx)
        } else {
            self.render_sidebar(&pal, cx)
        };

        let (mid_pane, right_pane) = match &self.active_view {
            ActiveView::Releases(_) => render_releases_panes(
                &self.releases_state,
                &site_base_url,
                &pal,
                dark,
                cx,
                |archived, this, _, cx| {
                    this.releases_state.show_archived = archived;
                    this.releases_state.selected_version_id = None;
                    cx.notify();
                },
                |vid, this, _, cx| {
                    this.releases_state.selected_version_id = Some(vid);
                    this.releases_state.show_done_issues = false;
                    cx.notify();
                },
                |this, _, cx| {
                    this.releases_state.show_done_issues = !this.releases_state.show_done_issues;
                    cx.notify();
                },
                |key, sum, this, window, cx| {
                    this.open_issue_in_tab(key, Some(sum), window, cx);
                },
                |md, this, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(md));
                    this.toast_banner = Some("Release notes copied as Markdown".into());
                    cx.notify();
                },
                |url, this, _, cx| {
                    if let Err(e) = open::that(&url) {
                        this.record_error(format!("Failed to open browser: {e}"));
                        cx.notify();
                    }
                },
            ),
            ActiveView::Hierarchy(_) => {
                let tree_filter_text = self.tree_filter_input.read(cx).value().to_string();
                render_hierarchy_panes(
                    &self.hierarchy_state,
                    &self.tree_filter_input,
                    &tree_filter_text,
                    &self.tree_focus_handle,
                    &pal,
                    dark,
                    cx,
                    |epic_key, this, _, cx| {
                        this.hierarchy_state.selected_epic_key = Some(epic_key.clone());
                        this.hierarchy_state.selected_node_key = Some(epic_key);
                        cx.notify();
                    },
                    |epic_key, this, _, cx| {
                        if !this.hierarchy_state.expanded_epics.remove(&epic_key) {
                            this.hierarchy_state.expanded_epics.insert(epic_key);
                        }
                        cx.notify();
                    },
                    |child_key, this, _, cx| {
                        if !this.hierarchy_state.expanded_children.remove(&child_key) {
                            this.hierarchy_state.expanded_children.insert(child_key);
                        }
                        cx.notify();
                    },
                    |node_key, this, _, cx| {
                        this.hierarchy_state.selected_node_key = Some(node_key);
                        cx.notify();
                    },
                    |this, _, cx| {
                        this.hierarchy_state.expand_no_epic = !this.hierarchy_state.expand_no_epic;
                        cx.notify();
                    },
                    |this, _, cx| {
                        this.hierarchy_state.expand_all();
                        cx.notify();
                    },
                    |key, sum, this, window, cx| {
                        this.open_issue_in_tab(key, Some(sum), window, cx);
                    },
                )
            }
            _ => (
                self.render_issue_list_pane(&pal, cx),
                self.render_inspector_pane(&pal, cx),
            ),
        };

        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(pal.bg_window)
            .text_color(pal.text_primary)
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_open_quick_lookup))
            .on_action(cx.listener(Self::on_open_content_search))
            .on_action(cx.listener(Self::on_focus_local_filter))
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_select_prev))
            .on_action(cx.listener(Self::on_open_selected))
            .on_action(cx.listener(Self::on_tree_collapse))
            .on_action(cx.listener(Self::on_tree_expand))
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_close_active_tab))
            .on_action(cx.listener(Self::on_save_active_edit))
            .on_action(cx.listener(Self::on_submit_comment))
            .on_action(cx.listener(Self::on_copy_issue_link))
            .on_action(cx.listener(Self::on_dismiss_overlay))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_refresh))
            .on_action(cx.listener(Self::on_open_settings))
            .child(self.render_title_bar(&pal, cx))
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(left_nav)
                    .child(mid_pane)
                    .child(right_pane),
            )
            .child(self.render_status_bar(&pal));

        match self.overlay {
            ActiveOverlay::None => {}
            ActiveOverlay::QuickLookup => {
                root = root.child(self.render_quick_lookup_overlay(&pal, cx));
            }
            ActiveOverlay::ContentSearch => {
                root = root.child(self.render_content_search_overlay(&pal, cx));
            }
            ActiveOverlay::Settings => {
                root = root.child(self.render_settings_overlay(&pal, cx));
            }
        }

        root
    }
}

// -----------------------------------------------------------------------------
// Reusable Chrome & Typography Helpers
// -----------------------------------------------------------------------------

fn caption_label(text: &str, pal: &Palette) -> AnyElement {
    div()
        .px(px(10.0))
        .pb(px(4.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text_caption)
        .child(text.to_owned())
        .into_any_element()
}

fn kbd_cap(text: &str, pal: &Palette) -> AnyElement {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(pal.bg_kbd)
        .border_1()
        .border_color(pal.border_control)
        .font_family("monospace")
        .text_size(px(11.0))
        .text_color(pal.text_secondary)
        .child(text.to_owned())
        .into_any_element()
}

fn icon_btn(
    id: impl Into<gpui::ElementId>,
    icon: StrokeIcon,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .w(px(34.0))
        .h(px(34.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .on_click(on_click)
        .child(stroke_icon(icon, 16.0, pal.text_secondary))
        .into_any_element()
}

fn rail_btn(
    id: impl Into<gpui::ElementId>,
    icon: StrokeIcon,
    active: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .w(px(36.0))
        .h(px(36.0))
        .rounded(px(8.0))
        .cursor_pointer()
        .bg(if active {
            pal.bg_selected
        } else {
            pal.bg_chrome
        })
        .flex()
        .items_center()
        .justify_center()
        .on_click(on_click)
        .child(stroke_icon(
            icon,
            18.0,
            if active { pal.accent } else { pal.text_muted },
        ))
        .into_any_element()
}

fn sidebar_nav_row(
    id: impl Into<gpui::ElementId>,
    icon: Option<StrokeIcon>,
    label: &str,
    count: Option<&str>,
    active: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(if active {
            pal.bg_selected
        } else {
            pal.bg_chrome
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .on_click(on_click)
        .when_some(icon, |el, ic| {
            el.child(stroke_icon(ic, 14.0, pal.text_muted))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.0))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    pal.text_strong
                } else {
                    pal.text_primary
                })
                .child(label.to_owned()),
        )
        .when_some(count, |el, c| {
            el.child(
                div()
                    .text_size(px(11.0))
                    .text_color(if active { pal.accent } else { pal.text_caption })
                    .child(c.to_owned()),
            )
        })
        .into_any_element()
}

fn sidebar_sub_row(
    id: impl Into<gpui::ElementId>,
    label: &str,
    active: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .h(px(30.0))
        .pl(px(46.0))
        .pr(px(10.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(if active {
            pal.bg_selected
        } else {
            pal.bg_chrome
        })
        .flex()
        .items_center()
        .text_size(px(13.0))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active {
            pal.text_strong
        } else {
            pal.text_secondary
        })
        .child(label.to_owned())
        .on_click(on_click)
        .into_any_element()
}

fn filter_chip(
    id: impl Into<gpui::ElementId>,
    label: &str,
    active: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(if active { pal.bg_raised } else { pal.bg_list })
        .border_1()
        .when(!active, |el| el.border_dashed())
        .border_color(if active {
            pal.accent
        } else {
            pal.border_control
        })
        .flex()
        .items_center()
        .text_size(px(12.0))
        .text_color(if active {
            pal.text_strong
        } else {
            pal.text_muted
        })
        .child(label.to_owned())
        .on_click(on_click)
        .into_any_element()
}

/// Renders SQLite FTS5 snippets delimited by `«...»` using §2.3 highlight tokens
/// (`#4A2E19` background, `#FFD2B0` text).
fn render_highlighted_snippet(snippet: &str, pal: &Palette) -> AnyElement {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(2.0))
        .text_size(px(12.5))
        .text_color(pal.text_secondary);

    let mut rest = snippet;
    while let Some(start) = rest.find('«') {
        let before = &rest[..start];
        if !before.is_empty() {
            row = row.child(before.to_owned());
        }
        let after_start = &rest[start + '«'.len_utf8()..];
        if let Some(end) = after_start.find('»') {
            let matched = &after_start[..end];
            row = row.child(
                div()
                    .px(px(3.0))
                    .rounded(px(3.0))
                    .bg(pal.match_bg)
                    .text_color(pal.match_text)
                    .font_weight(FontWeight::MEDIUM)
                    .child(matched.to_owned()),
            );
            rest = &after_start[end + '»'.len_utf8()..];
        } else {
            row = row.child(after_start.to_owned());
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        row = row.child(rest.to_owned());
    }
    row.into_any_element()
}
