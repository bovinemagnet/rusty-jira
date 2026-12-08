//! Five-screen Rusty Jira GPUI workspace implementing
//! `docs/design/2026-12-04-workspace-ui-design.md`:
//! 1. Main Workspace (title bar, icon rail with a toggleable sidebar panel, virtualised issue list, inspector)
//! 2. Quick Lookup overlay (`Ctrl/Cmd+K`)
//! 3. Content Search overlay (`Ctrl/Cmd+Shift+F`)
//! 4. Releases (project fix versions timeline, list, detail)
//! 5. Epic Hierarchy (3-level tree and GPUI canvas node graph)

use crate::actions::*;
use crate::adf_view::render_adf_value;
use crate::appearance::{apply_theme_preference, mono_font};
use crate::help::{HELP_SECTIONS, HelpLine, help_text};
use crate::hierarchy_view::{HierarchyState, Reveal, render_hierarchy_panes};
use crate::icons::{StrokeIcon, issue_type_icon, priority_icon, stroke_icon};
use crate::menus::AppMenu;
use crate::notification_alerts::{desktop_alerts, desktop_alerts_available, next_morning};
use crate::notification_schedule::{CheckOutcome, CheckSchedule};
use crate::pane_layout::{self, Pane, Row, Screen};
use crate::releases_view::{ReleasesState, TimelineCommand, local_today, render_releases_panes};
use crate::timeline_zoom::TimelineZoom;
use crate::tokens::*;
use crate::transition_prompt::{
    FieldInput, PromptField, TransitionPlan, blocked_message, plan_transition, transition_fields,
};
use crate::verify::VerifyOutcome;
use chrono::{DateTime, Utc};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, DismissEvent, Entity, FocusHandle,
    Focusable, FontWeight, InteractiveElement, IntoElement, ParentElement, PromptButton,
    PromptLevel, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    UniformListScrollHandle, Window, anchored, canvas, deferred, div, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{
    Enter as InputEnter, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::resizable::{HandleEdge, resize_handle};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme, Disableable, InteractiveElementExt, Sizable};
use rusty_jira_adf::AdfDocument;
use rusty_jira_application::{
    CheckReport, ConnectionSnapshot, IssueDetailBundle, NewActivity, StartupOutcome,
    WorkspaceService,
};
use rusty_jira_credentials::SecretToken;
use rusty_jira_domain::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Handle as TokioHandle;
use tokio::task::AbortHandle;

mod command_palette_dialog;
mod hierarchy_menu;
mod link_issue_dialog;
mod new_issue_dialog;
mod sidebar_projects;
use command_palette_dialog::PaletteState;
use hierarchy_menu::HierarchyMenu;
use link_issue_dialog::LinkIssueForm;
use new_issue_dialog::{NewIssueForm, ProjectMenu};

/// How long the assignee picker, quick lookup and content search wait after a keystroke
/// before searching, so typing a word sends one search rather than one a letter (#120).
const SEARCH_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// What a sync says when no project is on screen or listed to stand in for one.
const NO_PROJECT_TO_SYNC: &str =
    "No project is selected, and none is listed, so no issues were synced.";

/// Said when Sync or Full resync is asked for while a sync is still running.
const SYNC_ALREADY_RUNNING: &str =
    "A sync is already running. Wait for it to finish before starting another.";

/// Why the inspector's edit, comment and status controls are disabled offline.
const OFFLINE_WRITES_REASON: &str = "You are offline, so edits, comments and status changes \
     cannot be sent to Jira. What you type is kept. Turn the network back on in Settings to \
     send it.";

/// The app icon (the packaged 256 px PNG), drawn at the start of the title bar.
const BRAND_ICON_PNG: &[u8] = include_bytes!("../../../packaging/icons/rusty-jira-256.png");

/// A per-project screen the icon rail opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RailScreen {
    Hierarchy,
    Releases,
}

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

/// What a list load asked for: the view, and the chips and sort that narrow a project view.
/// Rows listed for one request must not stay on screen when a load for another one fails.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListRequest {
    view: ActiveView,
    status_filter: String,
    type_filter: String,
    sort: (SortField, SortDirection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectPreset {
    All,
    InProgress,
    OpenBugs,
}

impl ProjectPreset {
    /// The stored screen of a project's list with this preset.
    fn screen(self) -> ProjectScreen {
        match self {
            Self::All => ProjectScreen::AllIssues,
            Self::InProgress => ProjectScreen::InProgress,
            Self::OpenBugs => ProjectScreen::OpenBugs,
        }
    }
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

/// What the priority picker offers, read from the issue's edit screen when it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PriorityChoices {
    Loading,
    /// The allowed values, in Jira's order.
    Loaded(Vec<String>),
    /// The edit screen has no priority, so it cannot be changed.
    NotEditable,
    /// Why the allowed values could not be read.
    Failed(String),
}

/// What the title bar names: the site, its host, and the person signed in, if known.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TitleBarIdentity {
    site: String,
    host: String,
    user: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveOverlay {
    None,
    QuickLookup,
    ContentSearch,
    Settings,
    Help,
    Notifications,
    NewIssue,
    LinkIssue,
    CommandPalette,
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
    /// Whether the tab holds edits or a comment that have not been saved or submitted.
    dirty: bool,
    /// The inspector state kept for this tab while the shared inputs show another issue.
    draft: Option<TabDraft>,
    /// A save conflict waiting to be shown when this tab is next on screen.
    conflict: Option<ConflictState>,
    /// Set when a sync removed the issue from the cache because Jira no longer has it (or no
    /// longer shows it to this account). The tab stays only to keep unsaved text; nothing is
    /// sent for it.
    unavailable: bool,
}

/// An open tab's unsaved inspector state, kept while the shared inputs show another issue and
/// put back when its detail loads again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TabDraft {
    /// Summary text, when it differs from the issue's summary.
    summary: Option<String>,
    /// Labels text, when it names different labels from the issue's.
    labels: Option<String>,
    /// Description editor text, when it differs from the text the editor starts with.
    description: Option<String>,
    /// The comment typed but not yet submitted.
    comment: String,
    editing_summary: bool,
    editing_labels: bool,
    editing_description: bool,
}

impl TabDraft {
    /// Whether the draft still holds an edit or a typed comment. Only edits that differ from the
    /// issue are kept, and the description counts only while its editor is open, as for Save.
    fn is_unsaved(&self) -> bool {
        self.summary.is_some()
            || self.labels.is_some()
            || (self.editing_description && self.description.is_some())
            || !self.comment.trim().is_empty()
    }
}

/// The context menu open on an issue list row.
struct RowMenu {
    /// The issue the menu acts on; its row is highlighted while the menu is open.
    issue_key: IssueKey,
    /// Where the menu's top-left corner sits, in window coordinates.
    position: gpui::Point<gpui::Pixels>,
    menu: Entity<PopupMenu>,
    /// Close the menu when it is dismissed or loses focus.
    _subscriptions: [Subscription; 2],
}

/// What a pane divider's drag carries: the pane it resizes.
#[derive(Clone, Copy)]
struct PaneDrag(Pane);

impl Render for PaneDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// The context menu of a release on the Releases screen, opened from its bar or row.
struct ReleaseMenu {
    /// Where the menu's top-left corner sits, in window coordinates.
    position: gpui::Point<gpui::Pixels>,
    menu: Entity<PopupMenu>,
    /// Close the menu when it is dismissed or loses focus.
    _subscriptions: [Subscription; 2],
}

/// What closing the workspace ends: the window (its close button) or the app (Quit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leaving {
    Window,
    App,
}

#[derive(Debug, Clone)]
struct ConflictState {
    baseline: Issue,
    patch: IssuePatch,
    fields: Vec<String>,
    message: String,
}

/// The Settings form's Verify check, which never changes the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
enum VerifyState {
    Idle,
    /// A check is in flight; its button is disabled.
    Running,
    Done(VerifyOutcome),
}

/// The prompt for a transition's required fields, built from the transition's own field
/// metadata.
#[derive(Clone)]
struct PendingTransitionPrompt {
    /// The site the issue was loaded from, so the transition is only ever sent there.
    site_id: SiteId,
    issue_key: IssueKey,
    transition: Transition,
    /// Required fields the prompt asks for.
    fields: Vec<PromptField>,
    /// Names of required fields the prompt cannot set. While any are listed the transition
    /// cannot be confirmed here.
    blocked: Vec<String>,
    /// The allowed value id chosen for each choice field.
    choices: BTreeMap<String, String>,
    /// The input for each text field.
    text_inputs: BTreeMap<String, Entity<InputState>>,
    /// Why the last confirm was refused.
    error: Option<String>,
}

pub struct WorkspaceView {
    service: Arc<WorkspaceService>,
    tokio: TokioHandle,
    focus_handle: FocusHandle,
    list_focus_handle: FocusHandle,
    /// The inspector pane, where focus goes when an inline edit is cancelled with escape.
    inspector_focus_handle: FocusHandle,
    tree_focus_handle: FocusHandle,
    list_scroll: UniformListScrollHandle,

    // Global state
    connection: Option<ConnectionSnapshot>,
    coverage: Option<IndexCoverage>,
    /// Whether the sidebar panel beside the icon rail is hidden. Only the user changes it
    /// (Ctrl+B, the rail's chevron or View › Toggle sidebar); it is stored in the preferences.
    sidebar_collapsed: bool,
    /// The widths the user gave the resizable panes, as stored in the preferences (#21).
    pane_widths: PaneWidths,
    /// The Settings › Layout options for the resizable panes.
    layout: LayoutSettings,
    /// The signed-in user's notifications, newest first (#32).
    notifications: Vec<IssueNotification>,
    /// The notification selected in the panel, among those its filter shows.
    notification_selected: usize,
    /// The kind the panel shows; every kind when `None`.
    notification_filter: Option<NotificationKind>,
    /// Focus for the notifications panel, which has no text field, so its keys reach it.
    notifications_focus: FocusHandle,
    /// The Settings › Notifications options.
    notification_settings: NotificationSettings,
    /// When the next notification check runs.
    notification_schedule: CheckSchedule,
    /// Why checks are running late, shown in the panel; `None` while they succeed.
    notification_status: Option<String>,
    /// The background loop that checks for notifications; replaced on a site change.
    notification_loop: Option<Task<()>>,
    /// Whether the platform can show desktop alerts at all (not on macOS outside an app
    /// bundle).
    desktop_alerts_available: bool,
    /// The tags (issue keys) of the desktop alerts posted for this site, withdrawn on leaving
    /// it.
    alerted_tags: HashSet<String>,
    /// Whether the bar asking about desktop alerts shows: once, on a live site's first load.
    desktop_alert_prompt: bool,
    /// Whether a pane divider is being dragged, so the release that ends it saves the widths.
    pane_drag_active: bool,
    /// The project most recently shown as a list, Releases or Hierarchy, which the rail's
    /// Hierarchy and Releases buttons use from views that are not about one project.
    last_project_key: Option<ProjectKey>,
    /// The view stored, or being stored, as the one to reopen on start (#6), so a reload of
    /// the view shown does not store it again.
    stored_last_view: Option<LastView>,
    expanded_projects: HashSet<ProjectKey>,
    density: ListDensity,
    /// The stored theme preference; the theme shown is read from gpui-component's global theme.
    theme_preference: ThemePreference,
    busy_label: Option<String>,
    /// The saved site being opened at startup, by name, until the attempt ends. Kept apart
    /// from `busy_label`, which every load sets and clears.
    connecting_to: Option<String>,
    /// Why the saved site could not be opened, kept until the first load has started, since
    /// starting a load clears the error banner.
    startup_report: Option<String>,
    error_banner: Option<String>,
    /// Why the issue list is empty, when its last (non-append) load failed.
    list_error: Option<String>,
    /// The request the listed rows were loaded for, if any.
    listed_request: Option<ListRequest>,
    error_count: u32,
    toast_banner: Option<String>,
    close_tab_warning: Option<IssueKey>,
    /// Whether the window is asking about unsaved edits before closing or quitting.
    leave_prompt_open: bool,

    // Navigation & views
    projects: Vec<Project>,
    /// Where the listed projects came from, once a listing has succeeded.
    projects_source: Option<DataSource>,
    /// Why the project list could not be loaded, shown in the sidebar in its place.
    projects_error: Option<String>,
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
    /// Trimmed, lower-cased text of the local filter input.
    filter_query: String,
    /// Positions in `issues` of the rows the local filter keeps, in list order. Recomputed only
    /// when the issues or the filter text change; `selected_index` indexes into this.
    filtered_rows: Vec<usize>,
    issues_source: DataSource,
    total_approx: Option<u32>,
    next_page_token: Option<String>,
    selected_index: Option<usize>,
    list_generation: Generation,
    detail_generation: Generation,
    search_generation: Generation,
    /// Bumped whenever the workspace leaves a site (sign-out, connecting, switching to the
    /// demo), so results of reads and writes started for the old site are dropped.
    session_generation: Generation,
    /// The service's session the shown issues were loaded under, sent with each write so the
    /// service refuses it once the user has moved on ([`ConnectionSnapshot::session`]). Set
    /// only when a site's workspace is loaded, never from a later snapshot, so issues still
    /// shown from the previous session cannot borrow the next session's value.
    service_session: Generation,
    /// The session a sync is running for, if one is. A sync left behind by a site switch
    /// no longer counts, since `session_generation` has moved on.
    sync_session: Option<Generation>,
    /// In-flight read for each generation above, aborted when a newer request supersedes it.
    list_task: Option<AbortHandle>,
    detail_task: Option<AbortHandle>,
    search_task: Option<AbortHandle>,
    /// Whether the quick lookup or content search for the text typed has not answered yet,
    /// because it waits for typing to pause or is running.
    search_pending: bool,
    /// Set when Enter in quick lookup came before the lookup of the text typed answered; that
    /// lookup's answer is then opened.
    quick_lookup_confirm_on_answer: bool,
    /// Like the generations above, for the loads of the Releases and Hierarchy screens, so a
    /// slower load of the project shown before cannot replace the current project's.
    releases_generation: Generation,
    hierarchy_generation: Generation,
    releases_task: Option<AbortHandle>,
    hierarchy_task: Option<AbortHandle>,

    // Releases & Hierarchy screen states
    releases_state: ReleasesState,
    /// Each project's Releases timeline zoom while the app runs, other than the project shown,
    /// whose zoom is in `releases_state` (#9).
    release_zooms: HashMap<ProjectKey, TimelineZoom>,
    hierarchy_state: HierarchyState,

    // Multi-tab Inspector
    open_tabs: Vec<OpenIssueTab>,
    active_tab_key: Option<IssueKey>,
    active_detail: Option<IssueDetailBundle>,
    /// The issue whose values the shared inspector inputs hold. `None` while a detail loads,
    /// so nothing typed in that time is kept for, or marks, the wrong tab.
    inputs_issue: Option<IssueKey>,
    activity_tab: ActivityTab,
    open_dropdown: ActiveDropdown,
    editing_summary: bool,
    editing_labels: bool,
    editing_description: bool,
    /// The save conflict shown on the active tab; other tabs keep theirs on `OpenIssueTab`.
    conflict_state: Option<ConflictState>,
    pending_transition: Option<PendingTransitionPrompt>,
    /// The assignee picker's search box, and the people its last search found.
    assignee_query_input: Entity<InputState>,
    assignee_results: Vec<UserRef>,
    /// Why the last assignee search failed, shown in the picker in place of its results.
    assignee_error: Option<String>,
    /// Bumped by every assignee search, and when the picker closes, so a superseded search's
    /// result is dropped.
    assignee_generation: Generation,
    assignee_task: Option<AbortHandle>,
    /// The priorities the priority picker offers: those the issue's edit screen allows.
    priority_choices: PriorityChoices,
    /// Bumped each time the priority picker opens, so a superseded read's result is dropped.
    priority_generation: Generation,
    priority_task: Option<AbortHandle>,
    /// Issues with a save, comment or transition still in flight. Another write to the same
    /// issue is refused until it finishes.
    writes_in_flight: HashSet<IssueKey>,

    // Overlays
    /// The menu button at the left of the title bar, and the menus it opens into.
    app_menu: Entity<AppMenu>,
    /// The app icon, shown at the start of the title bar.
    brand_icon: Arc<gpui::Image>,
    overlay: ActiveOverlay,
    /// The Help overlay's scroll position, so Keyboard shortcuts can open it at its list.
    help_scroll: gpui::ScrollHandle,
    row_menu: Option<RowMenu>,
    release_menu: Option<ReleaseMenu>,
    /// The context menu open on a sidebar project.
    project_menu: Option<ProjectMenu>,
    /// Focus for the sidebar's projects, given by [`FocusProjects`].
    projects_focus: FocusHandle,
    /// The project highlighted while the sidebar's projects have focus.
    project_cursor: Option<ProjectKey>,
    /// Where each project's name was last drawn, for a menu opened from the keyboard.
    project_header_bounds: Rc<RefCell<HashMap<ProjectKey, gpui::Bounds<gpui::Pixels>>>>,
    /// The context menu open on a Hierarchy node, if any.
    hierarchy_menu: Option<HierarchyMenu>,
    /// Issues created in the project whose hierarchy is shown that Jira's search has not
    /// returned yet, kept in the hierarchy until it does.
    hierarchy_created: Vec<Issue>,
    /// The command palette, while open.
    palette: Option<PaletteState>,
    /// The Link issue form, while open.
    link_issue: Option<LinkIssueForm>,
    /// Bumped whenever the Link issue form opens or closes, so answers for an earlier form
    /// are dropped.
    link_generation: Generation,
    /// Whether Jira lets the user link issues in each project, once asked.
    link_permission: BTreeMap<ProjectKey, bool>,
    /// The Link issue form's lookup in flight, aborted when the text changes again.
    link_lookup_task: Option<AbortHandle>,
    /// The New issue form, while open (#107).
    new_issue: Option<NewIssueForm>,
    /// Bumped whenever the New issue form opens or closes, so results for an earlier form are
    /// dropped.
    new_issue_generation: Generation,
    /// The last New issue draft being saved, which reopening the form waits for.
    new_issue_draft_save: Option<tokio::task::JoinHandle<()>>,
    /// Whether Jira says the user may create issues in each project asked about this session.
    create_permission: BTreeMap<ProjectKey, bool>,
    quick_lookup_hits: Vec<Issue>,
    quick_lookup_selected: usize,
    /// Why the last quick lookup failed, shown in the dialog in place of its hits.
    quick_lookup_error: Option<String>,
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
    /// Why the last live (JQL) content search failed, shown in place of its results.
    live_search_error: Option<String>,

    // Settings draft state
    /// The policy Settings shows: the active site's, or the one picked since.
    settings_cache_policy: CachePolicy,
    /// The policy picked in Settings since the workspace last changed site, which the next
    /// connection uses. Without a pick, the site keeps its stored policy or, if new, gets the
    /// default, never the active site's.
    picked_cache_policy: Option<CachePolicy>,
    settings_allow_offline: bool,
    verify: VerifyState,
    /// Bumped by every Verify and by editing the form, so a superseded check is dropped.
    verify_generation: Generation,
    verify_task: Option<AbortHandle>,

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
    /// How many times the local filter has been applied to the loaded issues.
    #[cfg(test)]
    filter_recomputes: std::cell::Cell<usize>,
    /// When set, every write waits for a permit from it before calling the service, so a test
    /// decides when a write's result arrives.
    #[cfg(test)]
    write_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// How many writes have been handed to the service.
    #[cfg(test)]
    writes_sent: usize,
    /// How many syncs (incremental or full) have been handed to the service.
    #[cfg(test)]
    syncs_started: usize,
    /// How many quick lookups and content searches have reached the service.
    #[cfg(test)]
    searches_run: Arc<std::sync::atomic::AtomicUsize>,
    /// How many write results arrived after the site changed and were dropped.
    #[cfg(test)]
    stale_writes_dropped: usize,
    /// How many notification check loops have started.
    #[cfg(test)]
    notification_loops_started: usize,
    /// How many notification checks have been sent.
    #[cfg(test)]
    notification_checks_sent: usize,
    /// Startup restores whose result arrived after the user had changed site.
    #[cfg(test)]
    stale_restores_dropped: usize,
    /// When set, a finished Releases or Hierarchy load of this project waits for a permit from
    /// it before it is applied, so a test decides when its result arrives.
    #[cfg(test)]
    project_screen_gate: Option<(ProjectKey, Arc<tokio::sync::Semaphore>)>,
    /// How many finished Releases or Hierarchy loads have waited at `project_screen_gate`.
    #[cfg(test)]
    project_screen_results_held: usize,
    /// How many read results arrived after a newer read or a site change superseded them, and
    /// were dropped.
    #[cfg(test)]
    stale_reads_dropped: usize,
    /// When set, a switch to the demo reports that the demo could not be seeded once the
    /// service has switched, as when its cache cannot be written.
    #[cfg(test)]
    demo_seed_fails: bool,
    /// When set, saving a view or a cache policy fails with a storage error before the service
    /// is called, as when the cache database cannot be written.
    #[cfg(test)]
    local_saves_fail: bool,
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
            cx.new(|cx| InputState::new(window, cx).placeholder(local_filter_placeholder()));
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
        let assignee_query_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search people…"));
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

        subscriptions.push(cx.subscribe(
            &local_filter_input,
            |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.filter_query = input.read(cx).value().trim().to_lowercase();
                    this.recompute_filter();
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &quick_lookup_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.quick_lookup_selected = 0;
                    let q = input.read(cx).value().to_string();
                    this.run_quick_lookup(q, true, window, cx);
                }
                InputEvent::PressEnter { .. } => {
                    this.confirm_quick_lookup_selection(window, cx);
                }
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &assignee_query_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    this.search_assignees(q, true, window, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &content_search_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                let debounce = match event {
                    InputEvent::Change => true,
                    InputEvent::PressEnter { .. } => false,
                    _ => return,
                };
                let q = input.read(cx).value().to_string();
                this.run_content_search(q, debounce, window, cx);
            },
        ));

        // Unsaved state is worked out against the loaded issue on every change, so editing a
        // field back to its original value clears the tab's mark.
        for input_ent in [&summary_input, &labels_input] {
            subscriptions.push(cx.subscribe(input_ent, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh_inputs_dirty(cx);
                    cx.notify();
                }
            }));
        }
        for input_ent in [&description_input, &comment_input] {
            subscriptions.push(cx.subscribe(input_ent, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh_inputs_dirty(cx);
                    cx.notify();
                }
            }));
        }

        // A Verify result describes the form as it was checked; editing it drops the result.
        for input in [
            &settings_url_input,
            &settings_email_input,
            &settings_token_input,
        ] {
            subscriptions.push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.reset_verify(cx);
                }
            }));
        }

        // A `System` preference follows the desktop's light or dark appearance as it changes.
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.theme_preference == ThemePreference::System {
                apply_theme_preference(ThemePreference::System, Some(window), cx);
            }
        }));

        // Closing the window asks about unsaved edits first, as Quit does.
        let closing = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            closing
                .update(cx, |this, cx| this.may_leave(Leaving::Window, window, cx))
                .unwrap_or(true)
        });
        // Quit is handled for the app as a whole, so the keymap and the macOS app menu reach it
        // whether or not this window has focus. The action arrives while its window is being
        // updated, so the asking waits for that update to end; with the workspace gone, the app
        // quits at once.
        let quitting = cx.weak_entity();
        let window_handle = window.window_handle();
        App::on_action(cx, move |_: &Quit, cx: &mut App| {
            let quitting = quitting.clone();
            cx.defer(move |cx| {
                let asked = window_handle.update(cx, |_, window, cx| {
                    quitting.update(cx, |this, cx| this.quit(window, cx))
                });
                if !matches!(asked, Ok(Ok(()))) {
                    cx.quit();
                }
            });
        });

        let focus_handle = cx.focus_handle();
        let app_menu = cx.new(|_| AppMenu::new(focus_handle.clone()));

        let mut view = Self {
            service,
            tokio,
            focus_handle,
            list_focus_handle: cx.focus_handle(),
            inspector_focus_handle: cx.focus_handle(),
            tree_focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            connection: None,
            coverage: None,
            sidebar_collapsed: false,
            pane_widths: PaneWidths::default(),
            layout: LayoutSettings::default(),
            notifications: Vec::new(),
            notification_selected: 0,
            notification_filter: None,
            notifications_focus: cx.focus_handle(),
            notification_settings: NotificationSettings::default(),
            notification_schedule: CheckSchedule::default(),
            notification_status: None,
            notification_loop: None,
            desktop_alerts_available: desktop_alerts_available(
                cfg!(target_os = "macos"),
                std::env::current_exe().ok().as_deref(),
            ),
            alerted_tags: HashSet::new(),
            desktop_alert_prompt: false,
            pane_drag_active: false,
            last_project_key: None,
            stored_last_view: None,
            expanded_projects: HashSet::new(),
            density: ListDensity::Compact,
            theme_preference: ThemePreference::default(),
            busy_label: Some("Loading workspace…".into()),
            connecting_to: None,
            startup_report: None,
            error_banner: None,
            list_error: None,
            listed_request: None,
            error_count: 0,
            toast_banner: None,
            close_tab_warning: None,
            leave_prompt_open: false,
            projects: Vec::new(),
            projects_source: None,
            projects_error: None,
            saved_views: Vec::new(),
            recent_issues: Vec::new(),
            favourite_keys: Vec::new(),
            // No project is listed until the start-up load delivers; it then opens the first.
            active_view: ActiveView::MyWork,
            status_filter: "All".into(),
            type_filter: "All".into(),
            show_jql_bar: false,
            sort: (SortField::Updated, SortDirection::Desc),
            issues: Vec::new(),
            filter_query: String::new(),
            filtered_rows: Vec::new(),
            issues_source: DataSource::LocalCache,
            total_approx: None,
            next_page_token: None,
            selected_index: None,
            sync_session: None,
            list_generation: Generation::default(),
            detail_generation: Generation::default(),
            search_generation: Generation::default(),
            session_generation: Generation::default(),
            service_session: Generation::default(),
            list_task: None,
            detail_task: None,
            search_task: None,
            search_pending: false,
            quick_lookup_confirm_on_answer: false,
            releases_generation: Generation::default(),
            hierarchy_generation: Generation::default(),
            releases_task: None,
            hierarchy_task: None,
            releases_state: ReleasesState::default(),
            release_zooms: HashMap::new(),
            hierarchy_state: HierarchyState::default(),
            open_tabs: Vec::new(),
            active_tab_key: None,
            active_detail: None,
            inputs_issue: None,
            activity_tab: ActivityTab::Comments,
            open_dropdown: ActiveDropdown::None,
            editing_summary: false,
            editing_labels: false,
            editing_description: false,
            conflict_state: None,
            pending_transition: None,
            writes_in_flight: HashSet::new(),
            assignee_query_input,
            assignee_results: Vec::new(),
            assignee_error: None,
            assignee_generation: Generation::default(),
            assignee_task: None,
            priority_choices: PriorityChoices::Loading,
            priority_generation: Generation::default(),
            priority_task: None,
            app_menu,
            brand_icon: Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                BRAND_ICON_PNG.to_vec(),
            )),
            overlay: ActiveOverlay::None,
            help_scroll: gpui::ScrollHandle::new(),
            row_menu: None,
            release_menu: None,
            project_menu: None,
            hierarchy_menu: None,
            hierarchy_created: Vec::new(),
            projects_focus: cx.focus_handle(),
            project_cursor: None,
            project_header_bounds: Rc::new(RefCell::new(HashMap::new())),
            palette: None,
            link_issue: None,
            link_generation: Generation::default(),
            link_permission: BTreeMap::new(),
            link_lookup_task: None,
            new_issue: None,
            new_issue_generation: Generation::default(),
            new_issue_draft_save: None,
            create_permission: BTreeMap::new(),
            quick_lookup_hits: Vec::new(),
            quick_lookup_selected: 0,
            quick_lookup_error: None,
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
            live_search_error: None,
            settings_cache_policy: CachePolicy::default(),
            picked_cache_policy: None,
            settings_allow_offline: true,
            verify: VerifyState::Idle,
            verify_generation: Generation::default(),
            verify_task: None,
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
            #[cfg(test)]
            filter_recomputes: std::cell::Cell::new(0),
            #[cfg(test)]
            write_gate: None,
            #[cfg(test)]
            writes_sent: 0,
            #[cfg(test)]
            syncs_started: 0,
            #[cfg(test)]
            searches_run: Arc::default(),
            #[cfg(test)]
            stale_writes_dropped: 0,
            #[cfg(test)]
            notification_loops_started: 0,
            #[cfg(test)]
            notification_checks_sent: 0,
            #[cfg(test)]
            stale_restores_dropped: 0,
            #[cfg(test)]
            project_screen_gate: None,
            #[cfg(test)]
            project_screen_results_held: 0,
            #[cfg(test)]
            stale_reads_dropped: 0,
            #[cfg(test)]
            demo_seed_fails: false,
            #[cfg(test)]
            local_saves_fail: false,
        };

        // Clicking a desktop alert opens its issue and brings the window forward.
        let weak = cx.entity().downgrade();
        let window_handle = window.window_handle();
        cx.on_system_notification_response(move |response, cx| {
            let Some(view) = weak.upgrade() else {
                return;
            };
            let _ = window_handle.update(cx, |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.open_alerted_issue(&response.tag, window, cx);
                });
                window.activate_window();
            });
            cx.activate(true);
        });
        view.bootstrap_load(None, window, cx);
        view.restore_saved_site(window, cx);
        // The `Workspace` key context only receives shortcuts while focus is inside it, so take
        // focus at start-up unless something else already holds it.
        if window.focused(cx).is_none() {
            window.focus(&view.focus_handle, cx);
        }
        view
    }

    /// Quit: quits at once with no unsaved edits; otherwise asks first, as closing the window
    /// does, and quits once the edits are discarded.
    fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_leave(Leaving::App, window, cx) {
            Self::leave(Leaving::App, window, cx);
        }
    }

    /// Closes the window, and quits the app when `leaving` it.
    fn leave(leaving: Leaving, window: &mut Window, cx: &mut App) {
        window.remove_window();
        if leaving == Leaving::App {
            cx.quit();
        }
    }

    /// Whether the window may close, or the app quit, now. With a tab holding unsaved edits, or
    /// a comment typed but not submitted, it asks first and answers no; discarding then closes
    /// the window (or quits), and Cancel keeps the window and its edits.
    fn may_leave(&mut self, leaving: Leaving, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved: Vec<String> = self
            .open_tabs
            .iter()
            .filter(|tab| self.tab_unsaved(tab, cx))
            .map(|tab| tab.key.to_string())
            .collect();
        if unsaved.is_empty() {
            return true;
        }
        if self.leave_prompt_open {
            return false;
        }
        self.leave_prompt_open = true;
        let (message, discard) = match leaving {
            Leaving::Window => ("Close Rusty Jira with unsaved edits?", "Discard and Close"),
            Leaving::App => ("Quit Rusty Jira with unsaved edits?", "Discard and Quit"),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            message,
            Some(&unsaved_edits_detail(&unsaved)),
            &[PromptButton::ok(discard), PromptButton::cancel("Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let discarded = matches!(answer.await, Ok(0));
            let _ = this.update_in(cx, |this, window, cx| {
                this.leave_prompt_open = false;
                if discarded {
                    Self::leave(leaving, window, cx);
                }
            });
        })
        .detach();
        false
    }

    /// The palette for the theme mode gpui-component is showing, so app surfaces and widgets
    /// always share one mode.
    fn palette(&self, cx: &App) -> Palette {
        crate::appearance::palette(cx)
    }

    /// Shows `preference` and stores it in the tenant's preferences, keeping the rest of them.
    /// The save is a write, so it is left to finish rather than superseded.
    fn set_theme_preference(
        &mut self,
        preference: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme_preference = preference;
        apply_theme_preference(preference, Some(window), cx);
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| prefs.theme = preference)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "theme preference was not saved");
                    this.record_error("The theme preference could not be saved.".into());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Notifications (#32)
    // -------------------------------------------------------------------------

    /// Starts checking for notifications in the background: at once, then every interval,
    /// backing off after failures. Replaces any loop already running, so there is only one.
    fn start_notification_checks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Loading the same site again keeps the loop, and with it any back-off; leaving a
        // site ends it, so the next site starts its own.
        if self.notification_loop.is_some() {
            return;
        }
        #[cfg(test)]
        {
            self.notification_loops_started += 1;
        }
        let service = self.service.clone();
        self.notification_loop = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let svc = service.clone();
                let Ok(next) = this.update(cx, |this, _| {
                    // A paused tick checks nothing and leaves any back-off as it is.
                    if this.notifications_paused() {
                        return Err(this.notification_settings.check_interval());
                    }
                    #[cfg(test)]
                    {
                        this.notification_checks_sent += 1;
                    }
                    Ok(this.run_tokio(async move {
                        let checked = svc.check_notifications().await;
                        let listed = svc.notifications().await;
                        (checked, listed)
                    }))
                }) else {
                    return;
                };
                let handle = match next {
                    Ok(handle) => handle,
                    Err(wait) => {
                        cx.background_executor().timer(wait).await;
                        continue;
                    }
                };
                let joined = handle.await;
                let Ok(delay) = this.update(cx, |this, cx| {
                    let delay = this.apply_notification_check(joined, cx);
                    cx.notify();
                    delay
                }) else {
                    return;
                };
                cx.background_executor().timer(delay).await;
            }
        }));
    }

    /// Shows a check's result and says how long to wait for the next one. A failure is shown
    /// in the panel only, never as an error banner, so it cannot pop up on every check.
    fn apply_notification_check(
        &mut self,
        joined: Result<CheckedNotifications, tokio::task::JoinError>,
        cx: &mut App,
    ) -> Duration {
        let interval = self.notification_settings.check_interval();
        let (report, listed) = match joined {
            Ok(output) => output,
            Err(error) => {
                // Not `task_output`: that would raise a banner on every failing check and
                // clear the busy state of whatever else is running.
                if !error.is_cancelled() {
                    tracing::error!("notification check task failed before returning a result");
                }
                let delay = self
                    .notification_schedule
                    .next_delay(CheckOutcome::Failed, interval);
                self.notification_status = Some(format!(
                    "Checks are delayed. The last check failed unexpectedly. Next check in {}.",
                    format_wait(delay)
                ));
                return delay;
            }
        };
        if let Ok(listed) = listed {
            self.notifications = listed;
            self.clamp_notification_selection();
        }
        // What a failed check kept is alerted too: the next check will not find it again.
        self.post_desktop_alerts(&report.activity, cx);
        let checked = report.result;
        let outcome = match &checked {
            Ok(_) => CheckOutcome::Done,
            Err(JiraError::RateLimited { retry_after_secs }) => CheckOutcome::RateLimited {
                retry_after_secs: *retry_after_secs,
            },
            Err(_) => CheckOutcome::Failed,
        };
        let delay = self.notification_schedule.next_delay(outcome, interval);
        self.notification_status = checked.err().map(|error| {
            tracing::warn!(%error, "notification check failed");
            format!(
                "Checks are delayed. {} Next check in {}.",
                error.actionable_message(),
                format_wait(delay)
            )
        });
        delay
    }

    /// Posts a desktop alert for each issue in `found` that the settings allow, if alerts can
    /// be shown here. The settings are read now, so a pause made during the check holds.
    fn post_desktop_alerts(&mut self, found: &[NewActivity], cx: &mut App) {
        if !self.desktop_alerts_available {
            return;
        }
        for alert in desktop_alerts(found, &self.notification_settings, Utc::now()) {
            self.alerted_tags.insert(alert.tag.clone());
            cx.show_system_notification(gpui::SystemNotification {
                tag: alert.tag.into(),
                title: alert.title.into(),
                body: alert.body.into(),
                actions: Vec::new(),
            });
        }
    }

    /// Opens the issue a clicked desktop alert names, if it is one of this site's
    /// notifications; an alert left from another site opens nothing.
    fn open_alerted_issue(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, summary)) = self
            .notifications
            .iter()
            .find(|n| n.issue_key.as_str() == tag)
            .map(|n| (n.issue_key.clone(), n.summary.clone()))
        else {
            return;
        };
        self.open_notification(key, summary, window, cx);
    }

    /// Whether checks and desktop alerts are paused now.
    fn notifications_paused(&self) -> bool {
        self.notification_settings.pause.is_paused(Utc::now())
    }

    /// Shows the bar asking about desktop alerts the first time a live site loads, if they
    /// can be shown here. Asking counts as an answer of off, so the bar shows only once and
    /// ignoring it leaves them off.
    fn ask_about_desktop_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let live = self
            .connection
            .as_ref()
            .is_some_and(|c| !c.is_demo && !c.offline);
        if live
            && self.desktop_alerts_available
            && self.notification_settings.desktop_alerts.is_none()
        {
            self.desktop_alert_prompt = true;
            self.update_notification_settings(|s| s.desktop_alerts = Some(false), window, cx);
        }
    }

    /// Answers the desktop alerts bar: `on` turns them on; otherwise they stay off.
    fn answer_desktop_alert_prompt(
        &mut self,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.desktop_alert_prompt = false;
        if on {
            self.update_notification_settings(|s| s.desktop_alerts = Some(true), window, cx);
        }
        cx.notify();
    }

    /// How many notifications are unread.
    fn unread_notifications(&self) -> usize {
        self.notifications.iter().filter(|n| n.is_unread()).count()
    }

    /// The notifications the panel shows: those of the kind picked, or all.
    fn visible_notifications(&self) -> Vec<&IssueNotification> {
        self.notifications
            .iter()
            .filter(|n| {
                self.notification_filter
                    .is_none_or(|kind| n.kinds.contains(&kind))
            })
            .collect()
    }

    fn clamp_notification_selection(&mut self) {
        let shown = self.visible_notifications().len();
        self.notification_selected = self.notification_selected.min(shown.saturating_sub(1));
    }

    fn on_open_notifications(
        &mut self,
        _: &OpenNotifications,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = ActiveOverlay::Notifications;
        self.notification_selected = 0;
        window.focus(&self.notifications_focus, cx);
        cx.notify();
    }

    fn on_select_next_notification(
        &mut self,
        _: &SelectNextNotification,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.visible_notifications().len();
        if self.notification_selected + 1 < shown {
            self.notification_selected += 1;
            cx.notify();
        }
    }

    fn on_select_prev_notification(
        &mut self,
        _: &SelectPrevNotification,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.notification_selected > 0 {
            self.notification_selected -= 1;
            cx.notify();
        }
    }

    /// The issue key and summary of the selected notification.
    fn selected_notification(&self) -> Option<(IssueKey, String)> {
        self.visible_notifications()
            .get(self.notification_selected)
            .map(|n| (n.issue_key.clone(), n.summary.clone()))
    }

    fn on_open_selected_notification(
        &mut self,
        _: &OpenSelectedNotification,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((key, summary)) = self.selected_notification() {
            self.open_notification(key, summary, window, cx);
        }
    }

    /// Opens a notification's issue in a tab, closing the panel, and marks it read.
    fn open_notification(
        &mut self,
        key: IssueKey,
        summary: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_notification_read(&key, true, window, cx);
        self.close_overlay(window, cx);
        self.open_issue_in_tab(key, Some(summary), window, cx);
    }

    fn on_toggle_notification_read(
        &mut self,
        _: &ToggleNotificationRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((key, _)) = self.selected_notification() else {
            return;
        };
        let unread = self
            .notifications
            .iter()
            .any(|n| n.issue_key == key && n.is_unread());
        self.set_notification_read(&key, unread, window, cx);
    }

    /// Marks the notification for `key` read or unread, here at once and in storage.
    fn set_notification_read(
        &mut self,
        key: &IssueKey,
        read: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read_at = read.then(Utc::now);
        for n in self
            .notifications
            .iter_mut()
            .filter(|n| &n.issue_key == key)
        {
            n.read_at = read_at;
        }
        let svc = self.service.clone();
        let key = key.clone();
        let handle = self.run_write(async move { svc.mark_notification_read(&key, read).await });
        self.report_notification_write(handle, window, cx);
        cx.notify();
    }

    fn on_mark_all_notifications_read(
        &mut self,
        _: &MarkAllNotificationsRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Utc::now();
        for n in self.notifications.iter_mut().filter(|n| n.is_unread()) {
            n.read_at = Some(now);
        }
        let svc = self.service.clone();
        let handle = self.run_write(async move { svc.mark_all_notifications_read().await });
        self.report_notification_write(handle, window, cx);
        cx.notify();
    }

    /// Records an error if storing a notification's read state fails.
    fn report_notification_write(
        &mut self,
        handle: tokio::task::JoinHandle<Result<(), JiraError>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "notification read state was not saved");
                    this.record_error(
                        "Whether the notification was read could not be saved.".into(),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Changes the Settings › Notifications options with `edit`, from now on, and stores
    /// them. A new interval applies from the next check.
    fn update_notification_settings(
        &mut self,
        edit: impl FnOnce(&mut NotificationSettings),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        edit(&mut self.notification_settings);
        let settings = self.notification_settings;
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| prefs.notifications = settings)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "notification settings were not saved");
                    this.record_error("The notification settings could not be saved.".into());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Sets the Settings › Layout sidebar option, keeping the sidebar's width on screen, and
    /// stores it.
    fn set_sidebar_width_setting(
        &mut self,
        setting: SidebarWidth,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane_widths =
            pane_layout::with_sidebar_width(&self.pane_widths, setting, self.pane_screen());
        self.layout.sidebar_width = setting;
        self.save_layout(window, cx);
        cx.notify();
    }

    /// Sets whether pane widths are remembered between sessions, and stores it; turning it on
    /// stores the widths on screen.
    fn set_remember_pane_widths(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.remember_pane_widths = on;
        self.save_layout(window, cx);
        cx.notify();
    }

    /// Sets whether panes collapse when dragged past their minimum, and stores it; turning it
    /// off opens every collapsed pane at its default width.
    fn set_collapse_past_minimum(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.collapse_past_minimum = on;
        if !on {
            self.pane_widths = pane_layout::expanded(&self.pane_widths);
        }
        self.hierarchy_state.keep_graph_scroll();
        self.save_layout(window, cx);
        cx.notify();
    }

    /// The project a sync acts on: the one on screen, else the first listed as a stand-in;
    /// `None` when no project is listed.
    fn active_project_key(&self) -> Option<ProjectKey> {
        match &self.active_view {
            ActiveView::Project { key, .. }
            | ActiveView::Releases(key)
            | ActiveView::Hierarchy(key) => Some(key.clone()),
            _ => self.projects.first().map(|p| p.key.clone()),
        }
    }

    /// The project the rail's Hierarchy and Releases buttons open: the one on screen, else the
    /// last one shown if it is still listed, else the first listed; `None` with no projects.
    fn rail_project_key(&self) -> Option<ProjectKey> {
        if let ActiveView::Project { key, .. }
        | ActiveView::Releases(key)
        | ActiveView::Hierarchy(key) = &self.active_view
        {
            return Some(key.clone());
        }
        self.last_project_key
            .as_ref()
            .filter(|key| self.projects.iter().any(|p| &p.key == *key))
            .or_else(|| self.projects.first().map(|p| &p.key))
            .cloned()
    }

    /// Shows `screen` (Hierarchy or Releases) for [`Self::rail_project_key`], or says why not.
    fn open_rail_project_screen(
        &mut self,
        screen: RailScreen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.rail_project_key() else {
            self.toast_banner = Some(match screen {
                RailScreen::Hierarchy => "No projects to show a hierarchy for.".into(),
                RailScreen::Releases => "No projects to show releases for.".into(),
            });
            cx.notify();
            return;
        };
        match screen {
            RailScreen::Hierarchy => self.open_hierarchy(key, None, window, cx),
            RailScreen::Releases => self.open_releases(key, window, cx),
        }
    }

    fn project_display_name(&self, key: &ProjectKey) -> String {
        self.projects
            .iter()
            .find(|p| &p.key == key)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| key.as_str().to_owned())
    }

    /// Closes the open overlay and returns focus to the workspace (the tree on Hierarchy), since
    /// focus may have been in the overlay, which is no longer rendered; without this the
    /// `Workspace` shortcuts stop working until something is clicked. Does nothing if no
    /// overlay is open.
    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay != ActiveOverlay::None {
            window.focus(self.home_focus(), cx);
            self.overlay = ActiveOverlay::None;
        }
    }

    fn record_error(&mut self, msg: String) {
        self.error_count = self.error_count.saturating_add(1);
        self.error_banner = Some(msg);
    }

    // -------------------------------------------------------------------------
    // Async Tokio Bridge Helpers (ADR-006)
    // -------------------------------------------------------------------------

    /// Unwraps the result of a service call's Tokio task, applied inside `update_in` (after any
    /// generation check, so a stale request cannot touch state owned by a newer one).
    ///
    /// A task that failed (panicked) clears the busy state and records an error so the UI is not
    /// left loading forever. A cancelled task was aborted deliberately because a newer request of
    /// the same kind superseded it, so it is ignored without recording anything.
    fn task_output<T>(&mut self, joined: Result<T, tokio::task::JoinError>) -> Option<T> {
        match joined {
            Ok(output) => Some(output),
            Err(error) if error.is_cancelled() => None,
            Err(_) => {
                // The panic payload may quote issue data, so it is deliberately not logged.
                tracing::error!("background task failed before returning a result");
                self.busy_label = None;
                self.record_error(
                    "A background task failed unexpectedly. Refresh before trying again.".into(),
                );
                None
            }
        }
    }

    fn run_tokio<T, Fut>(&self, fut: Fut) -> tokio::task::JoinHandle<T>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = T> + Send + 'static,
    {
        self.tokio.spawn(fut)
    }

    /// Runs a write's service call. Writes are never registered with
    /// [`Self::supersede_read`]: once sent they are always left to finish.
    fn run_write<T, Fut>(&mut self, fut: Fut) -> tokio::task::JoinHandle<T>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = T> + Send + 'static,
    {
        #[cfg(test)]
        let fut = {
            self.writes_sent += 1;
            let gate = self.write_gate.clone();
            async move {
                if let Some(gate) = gate
                    && let Ok(permit) = gate.acquire().await
                {
                    permit.forget();
                }
                fut.await
            }
        };
        self.run_tokio(fut)
    }

    /// Records `task` as the in-flight read in `slot` and aborts the read it supersedes, whose
    /// result the generation check would discard anyway.
    ///
    /// Only for reads: an aborted write could leave Jira in an unknown state that has to be
    /// reconciled, so writes are always left to finish.
    fn supersede_read(slot: &mut Option<AbortHandle>, task: AbortHandle) {
        if let Some(previous) = slot.replace(task) {
            previous.abort();
        }
    }

    /// Forgets everything shown for the site the workspace has just left, and supersedes the
    /// reads and writes still in flight for it, whose results are then dropped on arrival.
    /// Called once the service has signed out or switched site, before the new site loads.
    fn leave_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session_generation.bump();
        self.list_generation.bump();
        self.detail_generation.bump();
        self.search_generation.bump();
        self.search_pending = false;
        self.releases_generation.bump();
        self.hierarchy_generation.bump();
        for task in [
            self.list_task.take(),
            self.detail_task.take(),
            self.search_task.take(),
            self.link_lookup_task.take(),
            self.releases_task.take(),
            self.hierarchy_task.take(),
        ]
        .into_iter()
        .flatten()
        {
            task.abort();
        }
        // Writes are left to finish; their results are dropped by the session check.
        self.writes_in_flight.clear();
        self.busy_label = None;
        // A policy picked in Settings applied to the site just left, not to the next one.
        self.picked_cache_policy = None;
        // Changing site ends the startup attempt to open the saved one.
        self.connecting_to = None;
        self.startup_report = None;

        self.open_tabs.clear();
        self.active_tab_key = None;
        self.active_detail = None;
        self.inputs_issue = None;
        self.close_tab_warning = None;
        self.conflict_state = None;
        self.pending_transition = None;
        self.open_dropdown = ActiveDropdown::None;
        self.cancel_assignee_search();
        self.assignee_results.clear();
        self.assignee_error = None;
        self.priority_generation.bump();
        if let Some(task) = self.priority_task.take() {
            task.abort();
        }
        self.priority_choices = PriorityChoices::Loading;
        self.editing_summary = false;
        self.editing_labels = false;
        self.editing_description = false;
        for input in [&self.summary_input, &self.labels_input] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        for input in [&self.description_input, &self.comment_input] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }

        self.set_issues(Vec::new());
        self.listed_request = None;
        self.list_error = None;
        self.next_page_token = None;
        self.total_approx = None;
        self.selected_index = None;
        self.row_menu = None;
        self.release_menu = None;
        self.project_menu = None;
        self.hierarchy_menu = None;
        self.hierarchy_created.clear();
        self.link_issue = None;
        self.link_generation.bump();
        if self.overlay == ActiveOverlay::LinkIssue {
            self.overlay = ActiveOverlay::None;
        }
        self.link_permission.clear();
        // A form for the site left is dropped unsaved: its draft would land on the next site.
        self.new_issue = None;
        self.new_issue_generation.bump();
        if self.overlay == ActiveOverlay::NewIssue {
            self.overlay = ActiveOverlay::None;
        }
        self.create_permission.clear();
        self.pane_widths = PaneWidths::default();
        self.layout = LayoutSettings::default();
        // The checks belong to the site left; the next site's start once it has loaded. Its
        // desktop alerts are withdrawn, so none shows its issues or opens one on the next site.
        self.notification_loop = None;
        for tag in self.alerted_tags.drain() {
            cx.dismiss_system_notification(&tag);
        }
        self.desktop_alert_prompt = false;
        self.notifications.clear();
        self.notification_selected = 0;
        self.notification_filter = None;
        self.notification_schedule = CheckSchedule::default();
        self.notification_status = None;
        self.releases_state = ReleasesState::default();
        self.release_zooms.clear();
        self.hierarchy_state = HierarchyState::default();
        self.last_project_key = None;

        self.quick_lookup_hits.clear();
        self.quick_lookup_selected = 0;
        self.quick_lookup_error = None;
        self.content_search_response = None;
        self.content_search_status = None;
        self.selected_excerpt_id = None;
        self.live_search_issues.clear();
        self.live_search_error = None;

        self.projects.clear();
        self.projects_source = None;
        self.projects_error = None;
        self.saved_views.clear();
        self.recent_issues.clear();
        self.favourite_keys.clear();
        self.coverage = None;
    }

    /// Whether a result started under `session` belongs to a site the workspace has left.
    fn left_site_since(&self, session: Generation) -> bool {
        self.session_generation != session
    }

    /// Drops the result of a write sent for a site the workspace has since left: a save,
    /// comment or transition, a saved view, or a change to the site's settings. Its issue, tab
    /// or screen is gone, so nothing is shown; the in-flight mark went with the old site.
    fn drop_stale_write(&mut self) {
        #[cfg(test)]
        {
            self.stale_writes_dropped += 1;
        }
    }

    /// Test seam: a finished Releases or Hierarchy load of the project held by
    /// `project_screen_gate` waits here for a permit, so a test decides when it is applied.
    #[cfg(test)]
    async fn hold_project_screen_result(
        this: &gpui::WeakEntity<Self>,
        cx: &mut gpui::AsyncWindowContext,
        project_key: &ProjectKey,
    ) {
        let gate = this
            .update(cx, |this, _| {
                let gate = this
                    .project_screen_gate
                    .as_ref()
                    .filter(|(key, _)| key == project_key)
                    .map(|(_, gate)| gate.clone());
                if gate.is_some() {
                    this.project_screen_results_held += 1;
                }
                gate
            })
            .ok()
            .flatten();
        if let Some(gate) = gate
            && let Ok(permit) = gate.acquire().await
        {
            permit.forget();
        }
    }

    /// Drops the result of a read superseded by a newer read of its kind, or started for a site
    /// the workspace has since left. Nothing is shown for it.
    fn drop_stale_read(&mut self) {
        #[cfg(test)]
        {
            self.stale_reads_dropped += 1;
        }
    }

    /// Loads the active site's projects, views and preferences, then its first project.
    /// `report` is recorded as an error once that load has started, since starting it clears
    /// the error banner.
    fn bootstrap_load(
        &mut self,
        report: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session_generation;
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            let conn = svc.connection_snapshot().await;
            let projects = svc.list_projects_with_source().await;
            let saved_views = svc.list_saved_views().await.unwrap_or_default();
            let recents = svc.list_recent_issues(15).await.unwrap_or_default();
            let favs = svc.list_favourite_issues().await.unwrap_or_default();
            let coverage = svc.index_coverage().await.ok();
            let prefs = svc.load_preferences().await.unwrap_or_default();
            (conn, projects, saved_views, recents, favs, coverage, prefs)
        });

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_read();
                    return;
                }
                let Some((conn, projects, saved_views, recents, favs, coverage, prefs)) =
                    this.task_output(joined)
                else {
                    return;
                };
                this.settings_cache_policy = conn.site.cache_config.policy;
                this.settings_allow_offline = conn.site.cache_config.allow_offline_reads;
                // A connection being typed in Settings is left as it is.
                if !conn.is_demo && this.overlay != ActiveOverlay::Settings {
                    let url = conn.site.base_url.clone();
                    this.settings_url_input
                        .update(cx, |s, cx| s.set_value(url, window, cx));
                    if let AuthMode::PersonalApiToken { ref email } = conn.site.auth_mode {
                        let em = email.clone();
                        this.settings_email_input
                            .update(cx, |s, cx| s.set_value(em, window, cx));
                    }
                }
                this.service_session = conn.session;
                this.connection = Some(conn);
                // A refused or failed listing is said in the sidebar, not left as an empty one.
                let projects_error = match projects {
                    Ok((projects, source)) => {
                        this.projects = projects;
                        this.projects_source = Some(source);
                        None
                    }
                    Err(e) => {
                        this.projects.clear();
                        this.projects_source = None;
                        Some(e.actionable_message())
                    }
                };
                this.projects_error = projects_error.clone();
                this.saved_views = saved_views;
                this.recent_issues = recents;
                this.favourite_keys = favs;
                this.coverage = coverage;
                this.density = prefs.density;
                this.sidebar_collapsed = prefs.sidebar_collapsed;
                this.layout = prefs.layout;
                this.notification_settings = prefs.notifications;
                this.start_notification_checks(window, cx);
                this.ask_about_desktop_alerts(window, cx);
                this.pane_widths = if prefs.layout.remember_pane_widths {
                    prefs.pane_widths
                } else {
                    PaneWidths::default()
                };
                this.theme_preference = prefs.theme;
                apply_theme_preference(prefs.theme, Some(window), cx);
                this.busy_label = None;

                this.stored_last_view = prefs.last_view.clone();
                // Otherwise the first project, or My Work when none is listed. With none listed,
                // as when the listing failed, the last view may still be there, so it is kept.
                if !this.reopen_last_view(&prefs, window, cx) {
                    match this.projects.first().cloned() {
                        Some(first_proj) => {
                            this.expanded_projects.insert(first_proj.key.clone());
                            this.select_project(first_proj.key, ProjectPreset::All, window, cx);
                        }
                        None => this.show_my_work(window, cx),
                    }
                }
                if let Some(message) = projects_error {
                    this.record_error(format!("Projects could not be loaded. {message}"));
                }
                if let Some(message) = report.or_else(|| this.startup_report.take()) {
                    this.record_error(message);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the site saved by the last session in the background, once the window is showing
    /// (#23). Until the attempt ends the status bar says which site it is connecting to, and
    /// the demo workspace stays usable. Choosing a site meanwhile wins: the late result is
    /// dropped here, and the service does not apply it either.
    fn restore_saved_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(site) = self.service.site_to_restore() else {
            return;
        };
        self.connecting_to = Some(site.display_name.clone());
        let session = self.session_generation;
        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.restore_saved_site().await });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    #[cfg(test)]
                    {
                        this.stale_restores_dropped += 1;
                    }
                    return;
                }
                this.connecting_to = None;
                if let Some(outcome) = this.task_output(joined) {
                    this.apply_startup_outcome(outcome, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows how opening the saved site ended: its workspace, online or offline, or the demo
    /// with the reason the saved site is not shown.
    fn apply_startup_outcome(
        &mut self,
        outcome: StartupOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let problem = match outcome {
            StartupOutcome::NothingToRestore | StartupOutcome::Superseded => return,
            StartupOutcome::Restored(snap) => {
                self.toast_banner = Some(format!(
                    "Connected to {} as {}",
                    snap.site.display_name, snap.identity.display_name
                ));
                self.open_restored_site(None, window, cx);
                return;
            }
            StartupOutcome::Offline { snapshot, error } => {
                let report = format!(
                    "{} could not be reached, so it opened offline from its cache. {} Turn \
                     Network back on in Settings to reconnect.",
                    snapshot.site.display_name,
                    error.actionable_message()
                );
                self.open_restored_site(Some(report), window, cx);
                return;
            }
            StartupOutcome::SignInRejected { site, error } => {
                // Ready to sign in again, unless a connection is being typed in Settings.
                if self.overlay != ActiveOverlay::Settings {
                    self.settings_url_input
                        .update(cx, |s, cx| s.set_value(site.base_url.clone(), window, cx));
                    if let AuthMode::PersonalApiToken { email } = &site.auth_mode {
                        let email = email.clone();
                        self.settings_email_input
                            .update(cx, |s, cx| s.set_value(email, window, cx));
                    }
                }
                let refused = match error {
                    JiraError::Forbidden(_) => "Jira refused access to",
                    _ => "Jira rejected the saved sign-in for",
                };
                format!(
                    "{refused} {}. Open Settings to sign in again; the demo workspace is shown \
                     until then.",
                    site.display_name
                )
            }
            StartupOutcome::Unavailable { site, error } => format!(
                "{} could not be opened, so the demo workspace is shown. {}",
                site.display_name,
                error.actionable_message()
            ),
        };
        // Starting the first load clears the error banner, so a report that arrives before it
        // is handed to that load instead.
        if self.connection.is_some() {
            self.record_error(problem);
        } else {
            self.startup_report = Some(problem);
        }
    }

    /// Replaces the demo shown while connecting with the restored site, recording `report`
    /// once it loads. Unlike a site change the user makes, this can happen with focus anywhere:
    /// focus in the inspector, whose issue goes with the demo, returns to the workspace so its
    /// shortcuts keep working. An open overlay keeps focus.
    fn open_restored_site(
        &mut self,
        report: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_site(window, cx);
        if self.overlay == ActiveOverlay::None {
            window.focus(self.home_focus(), cx);
        }
        self.bootstrap_load(report, window, cx);
    }

    /// Opens the view `prefs` say was open when the app was last used, if it can still be
    /// shown, and says whether it did (#6). A project's view needs its project listed and a
    /// saved view needs to exist; without a stored view, the stored project's issue list
    /// opens. The project last shown is expanded in the sidebar whichever view opens.
    fn reopen_last_view(
        &mut self,
        prefs: &WorkspacePreferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let listed = |this: &Self, key: &ProjectKey| this.projects.iter().any(|p| &p.key == key);
        let last_project = prefs
            .selected_project_key
            .clone()
            .filter(|key| listed(self, key));
        if let Some(key) = &last_project {
            self.expanded_projects.insert(key.clone());
        }
        match &prefs.last_view {
            Some(LastView::Project { key, screen }) => {
                if !listed(self, key) {
                    return false;
                }
                let key = key.clone();
                self.expanded_projects.insert(key.clone());
                match screen {
                    ProjectScreen::AllIssues => {
                        self.select_project(key, ProjectPreset::All, window, cx)
                    }
                    ProjectScreen::InProgress => {
                        self.select_project(key, ProjectPreset::InProgress, window, cx)
                    }
                    ProjectScreen::OpenBugs => {
                        self.select_project(key, ProjectPreset::OpenBugs, window, cx)
                    }
                    ProjectScreen::Releases => self.open_releases(key, window, cx),
                    ProjectScreen::Hierarchy => self.open_hierarchy(key, None, window, cx),
                }
                true
            }
            Some(LastView::MyWork) => {
                self.select_my_work(window, cx);
                true
            }
            Some(LastView::SavedView { id }) => {
                let Some(saved) = self.saved_views.iter().find(|v| &v.id == id).cloned() else {
                    return false;
                };
                self.open_saved_view(&saved, window, cx);
                true
            }
            None => match last_project {
                Some(key) => {
                    self.select_project(key, ProjectPreset::All, window, cx);
                    true
                }
                None => false,
            },
        }
    }

    /// Stores the view shown as the one to reopen on start (#6), unless it is already stored
    /// or is one that is not reopened (Recent, Favourites or a typed query). Storing it is
    /// not something the user asked for, so a failure is only logged.
    fn remember_view(&mut self) {
        let view = match &self.active_view {
            ActiveView::Project { key, preset } => LastView::Project {
                key: key.clone(),
                screen: preset.screen(),
            },
            ActiveView::Releases(key) => LastView::Project {
                key: key.clone(),
                screen: ProjectScreen::Releases,
            },
            ActiveView::Hierarchy(key) => LastView::Project {
                key: key.clone(),
                screen: ProjectScreen::Hierarchy,
            },
            ActiveView::MyWork => LastView::MyWork,
            ActiveView::SavedView { id, .. } => LastView::SavedView { id: id.clone() },
            ActiveView::Recent | ActiveView::Favourites | ActiveView::CustomJql(_) => return,
        };
        if self.stored_last_view.as_ref() == Some(&view) {
            return;
        }
        self.stored_last_view = Some(view.clone());
        let svc = self.service.clone();
        let session = self.service_session;
        // The save is a write, so it is left to finish; dropping its handle detaches it.
        drop(self.run_tokio(async move {
            if let Err(error) = svc.save_last_view(session, view).await {
                tracing::warn!(%error, "the last view was not stored");
            }
        }));
    }

    fn select_project(
        &mut self,
        project_key: ProjectKey,
        preset: ProjectPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.expanded_projects.insert(project_key.clone());
        self.last_project_key = Some(project_key.clone());
        self.active_view = ActiveView::Project {
            key: project_key.clone(),
            preset,
        };
        self.remember_view();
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
        self.show_my_work(window, cx);
        self.remember_view();
    }

    /// Lists My Work without storing it as the last view, as start-up does when it has no
    /// project to fall back on.
    fn show_my_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Lists the issues of the saved view `saved`.
    fn open_saved_view(&mut self, saved: &SavedView, window: &mut Window, cx: &mut Context<Self>) {
        self.active_view = ActiveView::SavedView {
            id: saved.id.clone(),
            name: saved.name.clone(),
            jql: saved.jql.clone(),
        };
        self.remember_view();
        let jql = saved.jql.clone();
        self.jql_input
            .update(cx, |s, cx| s.set_value(jql, window, cx));
        self.load_active_view(None, window, cx);
    }

    fn open_releases(
        &mut self,
        project_key: ProjectKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_project_key = Some(project_key.clone());
        self.active_view = ActiveView::Releases(project_key.clone());
        self.remember_view();
        if self.releases_state.project_key.as_ref() != Some(&project_key) {
            // Nothing selected or loaded for the project shown before carries over to this one,
            // but each project's timeline zoom is kept while the app runs.
            if let Some(previous) = self.releases_state.project_key.take() {
                self.release_zooms
                    .insert(previous, self.releases_state.zoom);
            }
            let focus_timeline = self.releases_state.focus_timeline;
            self.releases_state = ReleasesState::default();
            self.releases_state.zoom = self
                .release_zooms
                .get(&project_key)
                .copied()
                .unwrap_or_default();
            self.releases_state.focus_timeline = focus_timeline;
        }
        self.releases_state.project_key = Some(project_key.clone());
        self.releases_state.project_name = self.project_display_name(&project_key);
        self.busy_label = Some(format!("Loading releases for {project_key}…"));
        self.error_banner = None;
        cx.notify();

        let req_gen = self.releases_generation.bump();
        let session = self.session_generation;
        let svc = self.service.clone();
        let pk = project_key.clone();
        let handle = self.run_tokio(async move { svc.load_project_releases(&pk).await });
        Self::supersede_read(&mut self.releases_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            #[cfg(test)]
            Self::hold_project_screen_result(&this, cx, &project_key).await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.left_site_since(session) || this.releases_generation != req_gen {
                    this.drop_stale_read();
                    return;
                }
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                this.busy_label = None;
                match res {
                    Ok((versions, snapshot)) => {
                        this.releases_state.versions = versions;
                        this.releases_state.project_issues = snapshot.issues;
                        this.releases_state.fetched_at = Some(snapshot.fetched_at);
                        this.releases_state.incomplete = !snapshot.complete;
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

    /// Shows `project_key`'s hierarchy, and once it has loaded selects and scrolls to `reveal`,
    /// if given, with a status message when that issue has no epic or was not loaded.
    fn open_hierarchy(
        &mut self,
        project_key: ProjectKey,
        reveal: Option<IssueKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opening = self.active_view != ActiveView::Hierarchy(project_key.clone());
        if opening && !self.dialog_open() {
            // The tree takes focus, so its arrow keys work without a click first, unless it is
            // collapsed. A reload of the hierarchy shown leaves focus where it is, such as in
            // the tree filter.
            let target = if self.hierarchy_tree_collapsed() {
                &self.focus_handle
            } else {
                &self.tree_focus_handle
            };
            window.focus(target, cx);
        }
        self.last_project_key = Some(project_key.clone());
        self.active_view = ActiveView::Hierarchy(project_key.clone());
        self.remember_view();
        if self.hierarchy_state.project_key.as_ref() != Some(&project_key) {
            // The epic selected and expanded before belongs to the project shown before, and
            // would stop this project's default epic being expanded once it loads.
            self.hierarchy_state = HierarchyState::default();
        }
        self.hierarchy_state.project_key = Some(project_key.clone());
        self.hierarchy_state.project_name = self.project_display_name(&project_key);
        self.busy_label = Some(format!("Loading hierarchy for {project_key}…"));
        self.error_banner = None;
        cx.notify();

        let req_gen = self.hierarchy_generation.bump();
        let session = self.session_generation;
        let svc = self.service.clone();
        let pk = project_key.clone();
        let handle = self.run_tokio(async move { svc.load_project_hierarchy(&pk).await });
        Self::supersede_read(&mut self.hierarchy_task, handle.abort_handle());
        let pk = project_key;

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            #[cfg(test)]
            Self::hold_project_screen_result(&this, cx, &pk).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) || this.hierarchy_generation != req_gen {
                    this.drop_stale_read();
                    return;
                }
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                this.busy_label = None;
                match res {
                    Ok(snapshot) => {
                        let issues = this.with_created_issues(&pk, snapshot.issues);
                        this.hierarchy_state.set_issues(issues);
                        this.hierarchy_state.fetched_at = Some(snapshot.fetched_at);
                        this.hierarchy_state.incomplete = !snapshot.complete;
                        this.hierarchy_state.seed_defaults();
                        // Only while this project's hierarchy is still the one shown.
                        if let Some(key) = reveal
                            && this.active_view == ActiveView::Hierarchy(pk.clone())
                        {
                            this.reveal_in_hierarchy(&key, &pk, window, cx);
                        }
                    }
                    Err(e) => this.record_error(e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Selects `key` in the loaded hierarchy, clearing the tree filter so its row is shown, and
    /// says so in the status bar when it has no epic, sits under an issue in another project,
    /// or is not among the loaded issues.
    fn reveal_in_hierarchy(
        &mut self,
        key: &IssueKey,
        project_key: &ProjectKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_filter_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.toast_banner = match self.hierarchy_state.reveal(key) {
            Reveal::InEpic => None,
            Reveal::NoEpic => Some(format!("{key} has no epic; it is listed under No epic.")),
            Reveal::ParentInOtherProject { parent, via: None } => Some(format!(
                "{key}'s parent {parent} is in another project; it is listed under Parent in \
                 another project."
            )),
            Reveal::ParentInOtherProject {
                parent,
                via: Some(via),
            } => Some(format!(
                "{key}'s parent {via} is under {parent}, which is in another project; both are \
                 listed under Parent in another project."
            )),
            Reveal::NotLoaded => Some(format!(
                "{key} is not among the issues loaded for the {project_key} hierarchy."
            )),
        };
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
                self.open_hierarchy(pk, None, window, cx);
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
        let request = ListRequest {
            view: view.clone(),
            status_filter: status_filter.clone(),
            type_filter: type_filter.clone(),
            sort,
        };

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
                    svc.load_issues_by_jql(&jql, next_page_token).await
                }
                // Read from the cache in one query, with one search for the rest.
                ActiveView::Recent => match svc.list_recent_issues(50).await {
                    Ok(recents) => {
                        let keys: Vec<IssueKey> =
                            recents.into_iter().map(|r| r.issue_key).collect();
                        svc.load_issues_by_keys(&keys).await
                    }
                    Err(e) => Err(e),
                },
                ActiveView::Favourites => match svc.list_favourite_issues().await {
                    Ok(keys) => svc.load_issues_by_keys(&keys).await,
                    Err(e) => Err(e),
                },
                // Not reached: both views return early above, before `view` is cloned. An empty
                // page rather than a panic keeps a future change to that order recoverable.
                ActiveView::Releases(_) | ActiveView::Hierarchy(_) => Ok(IssuePage {
                    issues: Vec::new(),
                    next_page_token: None,
                    is_last: true,
                    total_approx: None,
                    source: DataSource::LocalCache,
                }),
            };
            let cov = svc.index_coverage().await.ok();
            (page_res, cov)
        });
        Self::supersede_read(&mut self.list_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.list_generation != req_gen {
                    return;
                }
                let Some((res, cov)) = this.task_output(joined) else {
                    return;
                };
                this.busy_label = None;
                this.coverage = cov;
                match res {
                    Ok(page) => {
                        this.list_error = None;
                        this.issues_source = page.source;
                        this.total_approx = page.total_approx;
                        this.next_page_token = if page.is_last {
                            None
                        } else {
                            page.next_page_token
                        };
                        if append {
                            this.append_issues(page.issues);
                        } else {
                            this.set_issues(page.issues);
                            this.listed_request = Some(request);
                            if this.active_tab_key.is_none()
                                && let Some(first) = this.filtered_issue(0).cloned()
                            {
                                this.selected_index = Some(0);
                                this.open_issue_in_tab(first.key, Some(first.summary), window, cx);
                            }
                        }
                    }
                    Err(e) => {
                        let msg = e.actionable_message();
                        // A failed page load or refresh keeps the rows already listed; a failed
                        // load of another view (or other chips or sort) must not leave rows that
                        // do not match it on screen.
                        if !append && this.listed_request.as_ref() != Some(&request) {
                            this.set_issues(Vec::new());
                            this.listed_request = None;
                            this.next_page_token = None;
                            this.total_approx = None;
                            this.list_error = Some(msg.clone());
                        }
                        this.record_error(msg);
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
        // If opening a ticket from Releases or Hierarchy, switch back to Issues workspace
        if let ActiveView::Releases(pk) | ActiveView::Hierarchy(pk) = &self.active_view {
            self.active_view = ActiveView::Project {
                key: pk.clone(),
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
                draft: None,
                conflict: None,
                unavailable: false,
            });
        }
        // Keep the unsaved inspector state of the issue being left (or reloaded) on its tab
        // before the editors are reset; the load below puts it back.
        self.stash_inputs(cx);
        // A conflict stays with its tab, shown again whenever that tab is on screen.
        if let Some(conflict) = self.conflict_state.take()
            && let Some(tab) = self.tab_mut(&conflict.baseline.key)
        {
            tab.conflict = Some(conflict);
        }
        self.active_tab_key = Some(key.clone());
        self.open_dropdown = ActiveDropdown::None;
        self.cancel_assignee_search();
        self.editing_summary = false;
        self.editing_labels = false;
        self.editing_description = false;
        self.conflict_state = self.tab_mut(&key).and_then(|tab| tab.conflict.take());
        self.pending_transition = None;
        self.close_tab_warning = None;

        // Jira no longer has this tab's issue, so it is not read again: the inspector shows the
        // unsaved text kept for it instead, and nothing can be sent for it.
        if self.open_tabs.iter().any(|t| t.key == key && t.unavailable) {
            self.detail_generation.bump();
            if let Some(task) = self.detail_task.take() {
                task.abort();
            }
            self.active_detail = None;
            self.inputs_issue = None;
            self.busy_label = None;
            cx.notify();
            return;
        }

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
        Self::supersede_read(&mut self.detail_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.detail_generation != req_gen {
                    return;
                }
                let Some((res, recents)) = this.task_output(joined) else {
                    return;
                };
                this.busy_label = None;
                this.recent_issues = recents;
                match res {
                    Ok(bundle) => {
                        let key = bundle.issue.key.clone();
                        if let Some(tab) = this.open_tabs.iter_mut().find(|t| t.key == key) {
                            tab.summary = bundle.issue.summary.clone();
                        }
                        this.populate_inspector_inputs(&bundle, window, cx);
                        this.active_detail = Some(bundle);
                        this.restore_tab_draft(&key, window, cx);
                        this.inputs_issue = Some(key.clone());
                        this.refresh_tab_dirty(&key, cx);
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
        let desc_plain = description_editor_text(bundle.issue.description_adf.as_ref());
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

    /// The tab open on `key`, if any.
    fn tab_mut(&mut self, key: &IssueKey) -> Option<&mut OpenIssueTab> {
        self.open_tabs.iter_mut().find(|t| &t.key == key)
    }

    /// The loaded issue the shared inputs were filled from, when they hold `key`'s values.
    fn inputs_baseline(&self, key: &IssueKey) -> Option<&Issue> {
        if self.inputs_issue.as_ref() != Some(key) {
            return None;
        }
        self.active_detail
            .as_ref()
            .map(|d| &d.issue)
            .filter(|issue| &issue.key == key)
    }

    /// The changes Save would send for the shared inputs against `baseline`. The description
    /// counts only while its editor is open, as Save reads it only then.
    fn inputs_patch(
        &self,
        baseline: &Issue,
        cx: &App,
    ) -> Result<IssuePatch, rusty_jira_adf::AdfError> {
        let description = self
            .editing_description
            .then(|| self.description_input.read(cx).value().to_string());
        inspector_patch(
            baseline,
            &self.summary_input.read(cx).value(),
            &self.labels_input.read(cx).value(),
            description.as_deref(),
        )
    }

    /// Whether the shared inputs hold edits Save would send, or an edit it cannot apply, or a
    /// comment that has not been submitted.
    fn inputs_unsaved(&self, baseline: &Issue, cx: &App) -> bool {
        let edited = !self.inputs_patch(baseline, cx).is_ok_and(|p| p.is_empty());
        edited || !self.comment_input.read(cx).value().trim().is_empty()
    }

    /// Whether `tab` has anything unsaved, reading the shared inputs live when they hold its
    /// values (a value set without a change event still counts). While the inputs are detached,
    /// as after a failed load, a comment typed into the issue still on screen counts for it.
    fn tab_unsaved(&self, tab: &OpenIssueTab, cx: &App) -> bool {
        let detached_comment = || {
            self.inputs_issue.is_none()
                && self
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.issue.key == tab.key)
                && !self.comment_input.read(cx).value().trim().is_empty()
        };
        tab.dirty
            || self
                .inputs_baseline(&tab.key)
                .is_some_and(|baseline| self.inputs_unsaved(baseline, cx))
            || detached_comment()
    }

    /// Re-works out whether `key`'s tab is unsaved, when the shared inputs hold its values.
    /// Tabs kept in the background keep the state they had when they were left.
    fn refresh_tab_dirty(&mut self, key: &IssueKey, cx: &App) {
        let Some(dirty) = self
            .inputs_baseline(key)
            .map(|baseline| self.inputs_unsaved(baseline, cx))
        else {
            return;
        };
        if let Some(tab) = self.tab_mut(key) {
            tab.dirty = dirty;
        }
    }

    /// Re-works out the unsaved state of the tab whose values the shared inputs hold.
    fn refresh_inputs_dirty(&mut self, cx: &App) {
        if let Some(key) = self.inputs_issue.clone() {
            self.refresh_tab_dirty(&key, cx);
        }
    }

    /// Keeps the shared inputs' unsaved state on the tab they belong to, then detaches them
    /// from it until another detail loads.
    fn stash_inputs(&mut self, cx: &App) {
        let Some(key) = self.inputs_issue.clone() else {
            return;
        };
        let draft = self.inputs_baseline(&key).map(|baseline| {
            let summary = self.summary_input.read(cx).value().to_string();
            let labels = self.labels_input.read(cx).value().to_string();
            let description = self.description_input.read(cx).value().to_string();
            TabDraft {
                summary: (summary.trim() != baseline.summary).then_some(summary),
                labels: (parse_labels(&labels) != baseline.labels).then_some(labels),
                description: (description
                    != description_editor_text(baseline.description_adf.as_ref()))
                .then_some(description),
                comment: self.comment_input.read(cx).value().to_string(),
                editing_summary: self.editing_summary,
                editing_labels: self.editing_labels,
                editing_description: self.editing_description,
            }
        });
        self.refresh_tab_dirty(&key, cx);
        self.inputs_issue = None;
        if let (Some(draft), Some(tab)) = (draft, self.tab_mut(&key)) {
            tab.draft = Some(draft);
        }
    }

    /// Puts back the unsaved state kept for `key`'s tab over the freshly loaded inputs.
    fn restore_tab_draft(&mut self, key: &IssueKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.tab_mut(key).and_then(|tab| tab.draft.take()) else {
            return;
        };
        if let Some(summary) = draft.summary {
            self.summary_input
                .update(cx, |s, cx| s.set_value(summary, window, cx));
        }
        if let Some(labels) = draft.labels {
            self.labels_input
                .update(cx, |s, cx| s.set_value(labels, window, cx));
        }
        if let Some(description) = draft.description {
            self.description_input
                .update(cx, |s, cx| s.set_value(description, window, cx));
        }
        self.comment_input
            .update(cx, |s, cx| s.set_value(draft.comment, window, cx));
        self.editing_summary = draft.editing_summary;
        self.editing_labels = draft.editing_labels;
        self.editing_description = draft.editing_description;
    }

    /// Drops the summary, labels and description kept for `key`'s tab, once they are saved.
    /// A comment typed meanwhile is kept.
    fn discard_field_drafts(&mut self, key: &IssueKey) {
        if let Some(draft) = self.tab_mut(key).and_then(|tab| tab.draft.as_mut()) {
            *draft = TabDraft {
                comment: std::mem::take(&mut draft.comment),
                ..TabDraft::default()
            };
        }
    }

    /// Shows or hides the labels editor. Hiding it discards its edit, so a label typed there
    /// is never saved unseen with another field.
    fn toggle_labels_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_labels = !self.editing_labels;
        if self.editing_labels {
            window.focus(&self.labels_input.focus_handle(cx), cx);
        } else if let Some(labels) = self
            .active_detail
            .as_ref()
            .map(|d| d.issue.labels.join(", "))
        {
            self.labels_input
                .update(cx, |s, cx| s.set_value(labels, window, cx));
        }
        self.refresh_inputs_dirty(cx);
        cx.notify();
    }

    /// Whether the active site is offline, when no change can be sent to Jira.
    fn writes_offline(&self) -> bool {
        self.connection.as_ref().is_some_and(|c| c.offline)
    }

    /// Opens the summary editor with focus in its field.
    fn start_summary_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_summary = true;
        window.focus(&self.summary_input.focus_handle(cx), cx);
        cx.notify();
    }

    /// Shows the description editor, with focus in it, or its preview. Leaving the editor
    /// keeps what was typed, so returning to it shows the text again.
    fn toggle_description_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_description = !self.editing_description;
        if self.editing_description {
            window.focus(&self.description_input.focus_handle(cx), cx);
        }
        self.refresh_inputs_dirty(cx);
        cx.notify();
    }

    /// Cancels the inline edit whose field has focus, for escape, and says whether there was
    /// one. The summary and labels go back to the loaded values; the description editor goes
    /// back to its preview and keeps its text, as Preview does, so a longer text is not lost to
    /// one key. Focus moves to the inspector, which stays in the workspace's key context.
    fn cancel_focused_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let has_focus = |handle: FocusHandle| handle.is_focused(window);
        if self.editing_summary && has_focus(self.summary_input.focus_handle(cx)) {
            self.editing_summary = false;
            if let Some(summary) = self.active_detail.as_ref().map(|d| d.issue.summary.clone()) {
                self.summary_input
                    .update(cx, |s, cx| s.set_value(summary, window, cx));
            }
        } else if self.editing_labels && has_focus(self.labels_input.focus_handle(cx)) {
            self.toggle_labels_editor(window, cx);
        } else if self.editing_description && has_focus(self.description_input.focus_handle(cx)) {
            self.editing_description = false;
        } else {
            return false;
        }
        self.refresh_inputs_dirty(cx);
        window.focus(&self.inspector_focus_handle, cx);
        cx.notify();
        true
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
        let patch = match self.inputs_patch(&baseline, cx) {
            Ok(patch) => patch,
            Err(e) => {
                self.record_error(e.to_string());
                cx.notify();
                return;
            }
        };

        if patch.is_empty() {
            self.editing_summary = false;
            self.editing_labels = false;
            self.editing_description = false;
            self.toast_banner = Some("No unsaved changes.".into());
            cx.notify();
            return;
        }
        // The edit now sits on a reloaded issue, so saving it would overwrite the change Jira
        // reported without going through Overwrite Server.
        if self
            .conflict_state
            .as_ref()
            .is_some_and(|c| c.baseline.key == baseline.key)
        {
            self.toast_banner = Some(format!(
                "Resolve the conflict on {} first: Reload Server State or Overwrite Server.",
                baseline.key
            ));
            cx.notify();
            return;
        }

        self.submit_issue_patch(baseline, patch, force_overwrite, window, cx);
    }

    /// Marks a write to `key` as in flight, or refuses it with a notice while another write to
    /// that issue has not finished.
    fn begin_write(&mut self, key: &IssueKey, cx: &mut Context<Self>) -> bool {
        if self
            .open_tabs
            .iter()
            .any(|t| &t.key == key && t.unavailable)
        {
            self.record_error(format!(
                "{key} is no longer available in Jira, so nothing was sent."
            ));
            cx.notify();
            return false;
        }
        if !self.writes_in_flight.insert(key.clone()) {
            self.toast_banner = Some(format!("A change to {key} is still being sent."));
            cx.notify();
            return false;
        }
        true
    }

    /// Ends the write to `key` begun with `busy` as its busy label. The label is cleared only if
    /// no newer request has replaced it.
    fn finish_write(&mut self, key: &IssueKey, busy: &str) {
        self.writes_in_flight.remove(key);
        if self.busy_label.as_deref() == Some(busy) {
            self.busy_label = None;
        }
    }

    /// Records a failed write to `key`, naming the issue when it is not the one on screen.
    fn record_write_error(&mut self, key: &IssueKey, message: String) {
        if self.active_tab_key.as_ref() == Some(key) {
            self.record_error(message);
        } else {
            self.record_error(format!("{key}: {message}"));
        }
    }

    /// Whether the shared inputs hold `key`'s values, or are detached with `key` still on screen
    /// (as while another issue loads, or after a failed load).
    fn inputs_show(&self, key: &IssueKey) -> bool {
        match &self.inputs_issue {
            Some(held) => held == key,
            None => self
                .active_detail
                .as_ref()
                .is_some_and(|d| &d.issue.key == key),
        }
    }

    fn submit_issue_patch(
        &mut self,
        baseline: Issue,
        patch: IssuePatch,
        force_overwrite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = baseline.key.clone();
        if !self.begin_write(&key, cx) {
            return;
        }
        let busy = format!("Saving {key}…");
        self.busy_label = Some(busy.clone());
        self.error_banner = None;
        self.open_dropdown = ActiveDropdown::None;
        cx.notify();

        let session = self.session_generation;
        let service_session = self.service_session;
        let svc = self.service.clone();
        let patch_clone = patch.clone();
        let baseline_clone = baseline.clone();
        let handle = self.run_write(async move {
            svc.save_issue_patch(
                service_session,
                &baseline_clone,
                patch_clone,
                force_overwrite,
            )
            .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_write();
                    return;
                }
                this.finish_write(&key, &busy);
                let Some(res) = this.task_output(joined) else {
                    cx.notify();
                    return;
                };
                match res {
                    Ok(updated) => {
                        // A conflict is resolved only once Overwrite Server has saved; any
                        // other save, or a failed one, leaves it waiting.
                        if force_overwrite {
                            this.drop_conflict(&key);
                        }
                        this.apply_saved_issue(updated, window, cx);
                    }
                    Err(JiraError::Conflict { message, fields }) => {
                        this.apply_conflict(ConflictState {
                            baseline,
                            patch,
                            fields,
                            message,
                        });
                    }
                    Err(e) => this.record_write_error(&key, e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies a confirmed save to the issue it was made on, whichever tab is now active. A tab
    /// in the background drops its saved field edits and keeps a typed comment; a closed tab is
    /// not reopened.
    fn apply_saved_issue(&mut self, updated: Issue, window: &mut Window, cx: &mut Context<Self>) {
        let key = updated.key.clone();
        self.toast_banner = Some(format!("Saved {key}"));
        self.replace_issue_in_state(updated.clone());
        if self.active_tab_key.as_ref() == Some(&key) {
            self.editing_summary = false;
            self.editing_labels = false;
            self.editing_description = false;
            self.open_issue_in_tab(key.clone(), Some(updated.summary), window, cx);
            // The reload keeps only what is still unsaved, such as a typed comment.
            self.discard_field_drafts(&key);
        } else if self.tab_mut(&key).is_some() {
            self.discard_field_drafts(&key);
            if let Some(tab) = self.tab_mut(&key) {
                tab.summary = updated.summary;
                if let Some(draft) = &tab.draft {
                    tab.dirty = draft.is_unsaved();
                }
            }
        }
    }

    /// Forgets the save conflict on `key`, shown or kept on its tab.
    fn drop_conflict(&mut self, key: &IssueKey) {
        if self
            .conflict_state
            .as_ref()
            .is_some_and(|c| &c.baseline.key == key)
        {
            self.conflict_state = None;
        }
        if let Some(tab) = self.tab_mut(key) {
            tab.conflict = None;
        }
    }

    /// Shows a save conflict on the tab it belongs to. A conflict for a tab in the background
    /// waits on that tab and is announced by name; for a closed tab it is only announced.
    fn apply_conflict(&mut self, conflict: ConflictState) {
        let key = conflict.baseline.key.clone();
        if self.active_tab_key.as_ref() == Some(&key) {
            self.conflict_state = Some(conflict);
            return;
        }
        let notice = format!(
            "{key}: {} ({}). The edit was not saved.",
            conflict.message,
            conflict.fields.join(", ")
        );
        match self.tab_mut(&key) {
            Some(tab) => {
                tab.conflict = Some(conflict);
                self.record_error(format!("{notice} Open its tab to reload or overwrite."));
            }
            None => self.record_error(notice),
        }
    }

    /// Answers a save conflict by reloading `key` from the server. The conflicting field edits
    /// are dropped, so a later Save cannot overwrite the server's change without
    /// **Overwrite Server**; a typed comment is kept.
    fn reload_server_state(&mut self, key: IssueKey, window: &mut Window, cx: &mut Context<Self>) {
        self.conflict_state = None;
        self.open_issue_in_tab(key.clone(), None, window, cx);
        self.discard_field_drafts(&key);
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
        let site_id = bundle.issue.site_id.clone();
        let issue_key = bundle.issue.key.clone();
        let (fields, blocked) = match plan_transition(&transition) {
            TransitionPlan::Direct => {
                let req = TransitionRequest {
                    transition_id: transition.id,
                    fields: BTreeMap::new(),
                    comment_adf: None,
                };
                self.execute_transition_request(site_id, issue_key, req, window, cx);
                return;
            }
            TransitionPlan::Prompt(fields) => (fields, Vec::new()),
            TransitionPlan::Blocked(names) => (Vec::new(), names),
        };
        let text_inputs = fields
            .iter()
            .filter(|f| f.input == FieldInput::Text)
            .map(|f| (f.key.clone(), cx.new(|cx| InputState::new(window, cx))))
            .collect();
        self.pending_transition = Some(PendingTransitionPrompt {
            site_id,
            issue_key,
            transition,
            fields,
            blocked,
            choices: BTreeMap::new(),
            text_inputs,
            error: None,
        });
        cx.notify();
    }

    /// Sends the prompted transition with the values entered for its required fields, or
    /// keeps the prompt open naming the fields still empty. A blocked transition is never sent.
    fn confirm_pending_transition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.pending_transition.as_mut() else {
            return;
        };
        if !prompt.blocked.is_empty() {
            return;
        }
        let mut values = prompt.choices.clone();
        for (key, input) in &prompt.text_inputs {
            values.insert(key.clone(), input.read(cx).value().to_string());
        }
        match transition_fields(&prompt.fields, &values) {
            Ok(fields) => {
                let site_id = prompt.site_id.clone();
                let issue_key = prompt.issue_key.clone();
                let req = TransitionRequest {
                    transition_id: prompt.transition.id.clone(),
                    fields,
                    comment_adf: None,
                };
                self.execute_transition_request(site_id, issue_key, req, window, cx);
            }
            Err(message) => {
                prompt.error = Some(message);
                cx.notify();
            }
        }
    }

    fn execute_transition_request(
        &mut self,
        site_id: SiteId,
        issue_key: IssueKey,
        request: TransitionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_write(&issue_key, cx) {
            return;
        }
        let busy = format!("Transitioning {issue_key}…");
        self.busy_label = Some(busy.clone());
        self.error_banner = None;
        self.pending_transition = None;
        cx.notify();

        let session = self.session_generation;
        let service_session = self.service_session;
        let svc = self.service.clone();
        let key_clone = issue_key.clone();
        let handle = self.run_write(async move {
            svc.execute_transition(service_session, &site_id, &key_clone, request)
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_write();
                    return;
                }
                this.finish_write(&issue_key, &busy);
                let Some(res) = this.task_output(joined) else {
                    cx.notify();
                    return;
                };
                match res {
                    Ok(updated) => {
                        this.replace_issue_in_state(updated.clone());
                        this.toast_banner =
                            Some(format!("{} moved to {}", updated.key, updated.status.name));
                        // Only the active tab reloads; a background tab loads when next shown,
                        // and a closed one stays closed.
                        if this.active_tab_key.as_ref() == Some(&issue_key) {
                            this.open_issue_in_tab(updated.key, Some(updated.summary), window, cx);
                        } else if let Some(tab) = this.tab_mut(&issue_key) {
                            tab.summary = updated.summary;
                        }
                    }
                    Err(e) => this.record_write_error(&issue_key, e.actionable_message()),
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
        let key = issue.key.clone();
        if !self.begin_write(&key, cx) {
            return;
        }

        let busy = format!("Posting comment on {key}…");
        self.busy_label = Some(busy.clone());
        self.error_banner = None;
        cx.notify();

        let session = self.session_generation;
        let service_session = self.service_session;
        let svc = self.service.clone();
        let handle =
            self.run_write(async move { svc.add_comment(service_session, &issue, &text).await });

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_write();
                    return;
                }
                this.finish_write(&key, &busy);
                let Some(res) = this.task_output(joined) else {
                    cx.notify();
                    return;
                };
                match res {
                    Ok(comment) => {
                        this.apply_posted_comment(&key, comment, window, cx);
                        this.toast_banner = Some(format!("Comment posted on {key}."));
                    }
                    Err(e) => {
                        this.refresh_tab_dirty(&key, cx);
                        this.record_write_error(&key, e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Adds a posted comment to `key`'s issue and clears the text that was posted, wherever it
    /// is kept: in the shared comment box while it shows `key`, and in the tab's draft.
    fn apply_posted_comment(
        &mut self,
        key: &IssueKey,
        comment: Comment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(detail) = self.active_detail.as_mut()
            && &detail.issue.key == key
        {
            detail.comments.push(comment);
            detail.issue.comment_count += 1;
        }
        if self.inputs_show(key) {
            self.comment_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        if let Some(tab) = self.tab_mut(key)
            && let Some(draft) = tab.draft.as_mut()
        {
            draft.comment.clear();
            tab.dirty = draft.is_unsaved();
        }
        self.refresh_tab_dirty(key, cx);
    }

    /// Opens the assignee picker for the issue shown and lists the first people Jira offers.
    fn open_assignee_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_dropdown = ActiveDropdown::Assignee;
        self.assignee_results.clear();
        self.assignee_error = None;
        self.assignee_query_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let fh = self.assignee_query_input.focus_handle(cx);
        window.focus(&fh, cx);
        self.search_assignees(String::new(), false, window, cx);
        cx.notify();
    }

    /// Opens the priority picker for the issue shown and reads the priorities its edit screen
    /// allows. A newer opening supersedes this read: it is aborted and a late result dropped.
    fn open_priority_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active_detail.as_ref().map(|d| d.issue.key.clone()) else {
            return;
        };
        self.open_dropdown = ActiveDropdown::Priority;
        self.priority_choices = PriorityChoices::Loading;
        let generation = self.priority_generation.bump();
        let svc = self.service.clone();
        let read_key = key.clone();
        let handle = self.run_tokio(async move { svc.priority_choices(&read_key).await });
        Self::supersede_read(&mut self.priority_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.priority_generation != generation {
                    return;
                }
                this.priority_task = None;
                let Some(result) = this.task_output(joined) else {
                    return;
                };
                this.apply_priority_choices(generation, &key, result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows `result` in the priority picker if it answers the picker opened as `generation`
    /// for `key`, still open on that issue.
    fn apply_priority_choices(
        &mut self,
        generation: Generation,
        key: &IssueKey,
        result: Result<Option<Vec<String>>, JiraError>,
    ) {
        let shown = self.active_detail.as_ref().map(|d| &d.issue.key);
        if self.priority_generation != generation
            || self.open_dropdown != ActiveDropdown::Priority
            || shown != Some(key)
        {
            return;
        }
        self.priority_choices = match result {
            Ok(Some(names)) => PriorityChoices::Loaded(names),
            Ok(None) => PriorityChoices::NotEditable,
            Err(e) => PriorityChoices::Failed(e.actionable_message()),
        };
    }

    /// Drops the assignee search in flight, so its result is not shown.
    fn cancel_assignee_search(&mut self) {
        self.assignee_generation.bump();
        if let Some(task) = self.assignee_task.take() {
            task.abort();
        }
    }

    /// Searches the people assignable to the shown issue's project for `query`, after
    /// [`SEARCH_DELAY`] when `debounce` is set, so typing sends one search. A newer
    /// search supersedes this one: it is aborted and a late result is dropped.
    fn search_assignees(
        &mut self,
        query: String,
        debounce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self
            .active_detail
            .as_ref()
            .map(|d| d.issue.project_key.clone())
        else {
            return;
        };
        let generation = self.assignee_generation.bump();
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            if debounce {
                tokio::time::sleep(SEARCH_DELAY).await;
            }
            svc.search_assignable_users(&project, query.trim()).await
        });
        Self::supersede_read(&mut self.assignee_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.assignee_generation != generation {
                    return;
                }
                this.assignee_task = None;
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                match res {
                    Ok(users) => {
                        this.assignee_results = users;
                        this.assignee_error = None;
                    }
                    Err(e) => {
                        this.assignee_results.clear();
                        this.assignee_error = Some(e.actionable_message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Looks up `query`, after [`SEARCH_DELAY`] when `debounce` is set, so typing sends one
    /// lookup. A newer lookup or search supersedes this one: it is aborted, while it waits or
    /// runs, and a late result is dropped. Enter pressed while a lookup is outstanding opens
    /// what it finds, as [`Self::confirm_quick_lookup_selection`] says.
    fn run_quick_lookup(
        &mut self,
        query: String,
        debounce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let req_gen = self.search_generation.bump();
        self.search_pending = true;
        let svc = self.service.clone();
        #[cfg(test)]
        let searches_run = self.searches_run.clone();
        let handle = self.run_tokio(async move {
            if debounce {
                tokio::time::sleep(SEARCH_DELAY).await;
            }
            #[cfg(test)]
            searches_run.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            svc.quick_lookup(&query, 8).await
        });
        Self::supersede_read(&mut self.search_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.search_generation != req_gen {
                    return;
                }
                this.search_pending = false;
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                match res {
                    Ok((hits, _source)) => {
                        this.quick_lookup_hits = hits;
                        this.quick_lookup_error = None;
                    }
                    // Hits from an earlier lookup do not answer this one, so they go too.
                    Err(e) => {
                        this.quick_lookup_hits.clear();
                        this.quick_lookup_error = Some(e.actionable_message());
                    }
                }
                this.quick_lookup_selected = 0;
                if std::mem::take(&mut this.quick_lookup_confirm_on_answer) {
                    this.confirm_quick_lookup_selection(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_quick_lookup_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // `enter` reaches here twice: through the workspace binding and through the input's
        // `PressEnter` event. Whichever arrives first closes the overlay; ignore the other.
        if self.overlay != ActiveOverlay::QuickLookup || self.quick_lookup_confirm_on_answer {
            return;
        }
        // The hits listed are for text typed before; look up what is in the box now, at once,
        // and open what that finds.
        if self.search_pending {
            self.quick_lookup_confirm_on_answer = true;
            let q = self.quick_lookup_input.read(cx).value().to_string();
            self.run_quick_lookup(q, false, window, cx);
            return;
        }
        if let Some(hit) = self
            .quick_lookup_hits
            .get(self.quick_lookup_selected)
            .cloned()
        {
            self.overlay = ActiveOverlay::None;
            // The overlay's input is no longer rendered, so return focus to the workspace.
            window.focus(&self.focus_handle, cx);
            self.open_issue_in_tab(hit.key, Some(hit.summary), window, cx);
            return;
        }
        let q = self.quick_lookup_input.read(cx).value().trim().to_owned();
        if is_valid_issue_key(&q) {
            self.overlay = ActiveOverlay::None;
            window.focus(&self.focus_handle, cx);
            self.open_issue_in_tab(IssueKey::new(q.to_ascii_uppercase()), None, window, cx);
        }
    }

    /// Searches for `query` as the dialog's mode and filters say, after [`SEARCH_DELAY`] when
    /// `debounce` is set, so typing sends one search; Enter and a changed filter search at
    /// once. A newer search or lookup supersedes this one: it is aborted, while it waits or
    /// runs, and a late result is dropped.
    fn run_content_search(
        &mut self,
        query: String,
        debounce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        self.search_pending = true;
        #[cfg(test)]
        let searches_run = self.searches_run.clone();

        let handle = self.run_tokio(async move {
            if debounce {
                tokio::time::sleep(SEARCH_DELAY).await;
            }
            #[cfg(test)]
            searches_run.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
                    svc.load_issues_by_jql(&jql, None)
                        .await
                        .map(|page| (None, page.issues, jql))
                }
            }
        });
        Self::supersede_read(&mut self.search_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let elapsed = started.elapsed().as_millis();
            let _ = this.update_in(cx, |this, _, cx| {
                if this.search_generation != req_gen {
                    return;
                }
                this.search_pending = false;
                let Some(res) = this.task_output(joined) else {
                    return;
                };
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
                        this.live_search_error = None;
                    }
                    Err(e) => {
                        let msg = e.actionable_message();
                        // The status bar is behind the content search dialog, so the dialog also
                        // shows the error, in place of results from an earlier search.
                        if mode == ContentSearchMode::LiveJql {
                            this.live_search_issues.clear();
                            this.live_search_jql.clear();
                            this.live_search_error = Some(msg.clone());
                        }
                        this.record_error(msg);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Re-reads every issue of the active project, and the project list, removing from this
    /// device what Jira no longer has.
    fn full_resync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_sync(true, window, cx);
    }

    fn sync_active_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_sync(false, window, cx);
    }

    /// Syncs the active project: incrementally, or with `full` every issue re-read, after
    /// listing the projects again. Removed issues open in tabs, and a removed active project,
    /// are then dealt with as [`Self::drop_removed_tabs`] and [`Self::leave_removed_project`]
    /// say. With no project listed nothing is synced, and says so; `full` still lists the
    /// projects again. While a sync runs for this session another is not started, only
    /// reported, so two never run at once.
    fn run_sync(&mut self, full: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_session == Some(self.session_generation) {
            self.toast_banner = Some(SYNC_ALREADY_RUNNING.to_owned());
            cx.notify();
            return;
        }
        let project_key = self.active_project_key();
        if project_key.is_none() && !full {
            self.toast_banner = Some(NO_PROJECT_TO_SYNC.to_owned());
            cx.notify();
            return;
        }
        self.busy_label = Some(match &project_key {
            Some(key) if full => format!("Full resync of {key}…"),
            Some(key) => format!("Syncing {key}…"),
            None => "Listing projects again…".to_owned(),
        });
        self.error_banner = None;
        cx.notify();

        let session = self.session_generation;
        self.sync_session = Some(session);
        #[cfg(test)]
        {
            self.syncs_started += 1;
        }
        let svc = self.service.clone();
        let pk = project_key.clone();
        let open_keys: Vec<IssueKey> = self.open_tabs.iter().map(|t| t.key.clone()).collect();
        // Away from a project's screens the key synced is a stand-in, the first one listed;
        // only a project listed before can have been removed.
        let listed_before = project_key
            .as_ref()
            .is_some_and(|key| self.projects.iter().any(|p| &p.key == key));
        let handle = self.run_tokio(async move {
            // A complete listing removes from this device the projects Jira no longer lists,
            // the active one included; only the stored projects are returned.
            let listing = if full {
                Some(svc.list_projects_with_source().await)
            } else {
                None
            };
            let project_gone = listed_before
                && matches!(
                    &listing,
                    Some(Ok((projects, _)))
                        if !projects.iter().any(|p| Some(&p.key) == pk.as_ref())
                );
            let report = match &pk {
                Some(pk) if !project_gone => Some(svc.sync_project_now(pk, full).await),
                _ => None,
            };
            let evicted = project_gone || matches!(&report, Some(Ok(r)) if r.issues_evicted > 0);
            let removed = if evicted {
                svc.issues_missing_from_cache(&open_keys)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let cov = svc.index_coverage().await.ok();
            (listing, report, removed, cov)
        });

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Only this sync's own marker is cleared, not that of a sync started since.
                if this.sync_session == Some(session) {
                    this.sync_session = None;
                }
                if this.left_site_since(session) {
                    this.drop_stale_read();
                    return;
                }
                let Some((listing, report, removed, cov)) = this.task_output(joined) else {
                    return;
                };
                this.busy_label = None;
                this.coverage = cov;
                match listing {
                    Some(Ok((projects, source))) => {
                        this.projects = projects;
                        this.projects_source = Some(source);
                        this.projects_error = None;
                    }
                    Some(Err(e)) => this.record_error(format!(
                        "Projects could not be listed again. {}",
                        e.actionable_message()
                    )),
                    None => {}
                }
                let tabs_notice = this.drop_removed_tabs(&removed, window, cx);
                let Some(project_key) = project_key else {
                    this.toast_banner = Some(format!("{NO_PROJECT_TO_SYNC}{tabs_notice}"));
                    cx.notify();
                    return;
                };
                match report {
                    None => this.leave_removed_project(&project_key, tabs_notice, window, cx),
                    Some(Ok(report)) => {
                        this.toast_banner = Some(format!(
                            "{}{tabs_notice}",
                            sync_toast(&project_key, &report)
                        ));
                        this.load_active_view(None, window, cx);
                    }
                    Some(Err(e)) => this.record_error(e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Deals with tabs whose issues a sync removed from this device because Jira no longer has
    /// them, or no longer shows them to this account. A tab with nothing unsaved is closed. A
    /// tab with unsaved edits or a typed comment stays open, marked as no longer available, so
    /// the text is not lost; nothing is sent for it. Returns what to tell the user, if anything.
    fn drop_removed_tabs(
        &mut self,
        removed: &[IssueKey],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let mut closed = Vec::new();
        let mut kept = Vec::new();
        for key in removed {
            let Some(tab) = self.open_tabs.iter().find(|t| &t.key == key) else {
                continue;
            };
            if self.tab_unsaved(tab, cx) {
                if let Some(tab) = self.tab_mut(key) {
                    tab.unavailable = true;
                }
                kept.push(key.as_str());
            } else {
                closed.push(key.clone());
            }
        }
        let mut notice = String::new();
        if !closed.is_empty() {
            let names: Vec<&str> = closed.iter().map(IssueKey::as_str).collect();
            notice.push_str(&format!(
                " Closed {}: no longer available in Jira.",
                names.join(", ")
            ));
        }
        if !kept.is_empty() {
            notice.push_str(&format!(
                " {} no longer available in Jira: kept open for your unsaved text, which cannot \
                 be sent.",
                kept.join(", ")
            ));
        }
        for key in closed {
            self.close_tab(key, true, window, cx);
        }
        notice
    }

    /// Copies the unsaved text kept for the active tab, whose issue Jira no longer has.
    fn copy_unavailable_draft(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self
            .open_tabs
            .iter()
            .find(|t| Some(&t.key) == self.active_tab_key.as_ref())
            .and_then(|t| t.draft.as_ref())
            .map(draft_text)
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast_banner = Some("Copied the unsaved text".into());
        cx.notify();
    }

    /// Moves the workspace off `project_key` once a project listing has removed it from this
    /// device: to the first project left, or My Work when there is none.
    fn leave_removed_project(
        &mut self,
        project_key: &ProjectKey,
        tabs_notice: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toast_banner = Some(format!(
            "{project_key} is no longer available in Jira, so it was removed from this \
             device.{tabs_notice}"
        ));
        self.expanded_projects.remove(project_key);
        if self.last_project_key.as_ref() == Some(project_key) {
            self.last_project_key = None;
        }
        let on_its_screens = match &self.active_view {
            ActiveView::Project { key, .. }
            | ActiveView::Releases(key)
            | ActiveView::Hierarchy(key) => key == project_key,
            _ => false,
        };
        if !on_its_screens {
            self.load_active_view(None, window, cx);
            return;
        }
        match self.projects.first().map(|p| p.key.clone()) {
            Some(next) => self.select_project(next, ProjectPreset::All, window, cx),
            None => self.select_my_work(window, cx),
        }
    }

    /// Takes the workspace offline, or back online, as the Settings Network switch does.
    /// The listed rows are reloaded from where the workspace now reads, and the page token is
    /// dropped at once: a Jira token means nothing to the cache, nor a cache token to Jira.
    fn set_network_offline(&mut self, offline: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.next_page_token = None;
        let session = self.session_generation;
        let svc = self.service.clone();
        let h = self.run_tokio(async move {
            svc.set_offline(offline).await;
            svc.connection_snapshot().await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = h.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_write();
                    return;
                }
                let Some(snap) = this.task_output(joined) else {
                    return;
                };
                this.connection = Some(snap);
                this.load_active_view(None, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn connect_jira_from_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.settings_url_input.read(cx).value().to_string();
        let email = self.settings_email_input.read(cx).value().to_string();
        let token = SecretToken::new(self.settings_token_input.read(cx).value().to_string());
        let picked = self.picked_cache_policy;

        self.busy_label = Some("Verifying Jira credentials…".into());
        self.error_banner = None;
        cx.notify();

        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.connect_personal_token(&url, &email, token, picked)
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                this.busy_label = None;
                match res {
                    Ok(snap) => {
                        this.settings_token_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.reset_verify(cx);
                        this.toast_banner = Some(format!(
                            "Connected to {} as {}",
                            snap.site.display_name, snap.identity.display_name
                        ));
                        this.close_overlay(window, cx);
                        this.leave_site(window, cx);
                        this.bootstrap_load(None, window, cx);
                    }
                    Err(e) => this.record_error(e.actionable_message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Checks the Settings form's site, email and token with Jira, and which of the permissions
    /// the workspace relies on the account holds, without connecting or storing anything. A
    /// newer check, or editing the form, supersedes this one.
    fn verify_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.settings_url_input.read(cx).value().to_string();
        let email = self.settings_email_input.read(cx).value().to_string();
        let token = SecretToken::new(self.settings_token_input.read(cx).value().to_string());
        let generation = self.verify_generation.bump();
        self.verify = VerifyState::Running;

        let svc = self.service.clone();
        let handle =
            self.run_tokio(async move { svc.verify_personal_token(&url, &email, token).await });
        Self::supersede_read(&mut self.verify_task, handle.abort_handle());

        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.verify_generation != generation {
                    return;
                }
                this.verify_task = None;
                // A check that failed to run at all leaves the button ready to try again.
                this.verify = match this.task_output(joined) {
                    Some(result) => VerifyState::Done(crate::verify::describe(&result)),
                    None => VerifyState::Idle,
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Drops the Verify result, and aborts the check in flight, once the form it checked changes.
    fn reset_verify(&mut self, cx: &mut Context<Self>) {
        self.verify_generation.bump();
        if let Some(task) = self.verify_task.take() {
            task.abort();
        }
        if self.verify != VerifyState::Idle {
            self.verify = VerifyState::Idle;
            cx.notify();
        }
    }

    fn purge_and_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        let handle = self.run_tokio(async move { svc.sign_out_and_purge().await });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                // The service leaves the site even when a step of the purge fails, so its
                // state goes from the screen either way.
                this.leave_site(window, cx);
                for input in [&this.settings_url_input, &this.settings_email_input] {
                    input.update(cx, |s, cx| s.set_value("", window, cx));
                }
                this.close_overlay(window, cx);
                let failure = match res {
                    Ok(()) => {
                        this.toast_banner =
                            Some("Cleared local cache, FTS5 index, and OS credentials.".into());
                        None
                    }
                    Err(e) => Some(e.actionable_message()),
                };
                this.bootstrap_load(failure, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn replace_issue_in_state(&mut self, updated: Issue) {
        if let Some(slot) = self.issues.iter_mut().find(|i| i.id == updated.id) {
            *slot = updated.clone();
            // The edit may change whether the issue matches the local filter.
            self.recompute_filter();
        }
        if let Some(detail) = self.active_detail.as_mut()
            && detail.issue.id == updated.id
        {
            detail.issue = updated;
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
            .is_some_and(|t| self.tab_unsaved(t, cx));
        if is_dirty && !force {
            self.close_tab_warning = Some(key);
            cx.notify();
            return;
        }
        self.close_tab_warning = None;
        self.drop_conflict(&key);
        self.open_tabs.retain(|t| t.key != key);
        if self.active_tab_key.as_ref() == Some(&key) {
            // A tab whose issue Jira no longer has cannot be loaded again.
            if let Some(next) = self
                .open_tabs
                .iter()
                .rev()
                .find(|t| !t.unavailable)
                .cloned()
            {
                self.open_issue_in_tab(next.key, Some(next.summary), window, cx);
            } else {
                self.active_tab_key = None;
                self.active_detail = None;
                self.inputs_issue = None;
            }
        }
        cx.notify();
    }

    /// Replaces the loaded issues and re-applies the local filter to them.
    fn set_issues(&mut self, issues: Vec<Issue>) {
        let selected = self.selected_issue_id();
        self.issues = issues;
        self.apply_filter(selected);
    }

    /// Adds a later page's issues to the list, skipping any already listed: a page read after
    /// the list changed in Jira can repeat an issue from an earlier one.
    fn append_issues(&mut self, page: Vec<Issue>) {
        let mut listed: HashSet<IssueId> = self.issues.iter().map(|i| i.id.clone()).collect();
        self.issues.extend(
            page.into_iter()
                .filter(|issue| listed.insert(issue.id.clone())),
        );
        self.recompute_filter();
    }

    /// Re-applies the local filter to the loaded issues. Call whenever `issues` or
    /// `filter_query` changes; rendering reads the cached result.
    fn recompute_filter(&mut self) {
        let selected = self.selected_issue_id();
        self.apply_filter(selected);
    }

    /// The id of the issue on the selected row, if a row is selected.
    fn selected_issue_id(&self) -> Option<IssueId> {
        self.selected_index
            .and_then(|pos| self.filtered_issue(pos))
            .map(|issue| issue.id.clone())
    }

    /// Works out the rows the local filter keeps, then keeps `selected` selected wherever its
    /// row now is. When it is no longer listed, the selection moves to the nearest row still
    /// listed, so Enter and the row menu act on a row that is shown; with no rows, nothing is
    /// selected.
    fn apply_filter(&mut self, selected: Option<IssueId>) {
        #[cfg(test)]
        self.filter_recomputes.set(self.filter_recomputes.get() + 1);
        let q = self.filter_query.as_str();
        self.filtered_rows = self
            .issues
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                q.is_empty()
                    || i.key.as_str().to_lowercase().contains(q)
                    || i.summary.to_lowercase().contains(q)
                    || i.status.name.to_lowercase().contains(q)
                    || i.assignee
                        .as_ref()
                        .is_some_and(|a| a.display_name.to_lowercase().contains(q))
            })
            .map(|(pos, _)| pos)
            .collect();
        let len = self.filtered_rows.len();
        let still_listed = selected.and_then(|id| {
            self.filtered_rows
                .iter()
                .position(|&idx| self.issues.get(idx).is_some_and(|issue| issue.id == id))
        });
        self.selected_index = match (still_listed, self.selected_index) {
            (Some(pos), _) => Some(pos),
            (None, Some(pos)) if len > 0 => Some(pos.min(len - 1)),
            _ => None,
        };
    }

    /// Number of rows the local filter leaves in the list.
    fn filtered_len(&self) -> usize {
        self.filtered_rows.len()
    }

    /// The issue shown at `pos` in the filtered list.
    fn filtered_issue(&self, pos: usize) -> Option<&Issue> {
        self.filtered_rows
            .get(pos)
            .and_then(|&idx| self.issues.get(idx))
    }

    fn copy_active_issue_link(&mut self, cx: &mut Context<Self>) {
        let Some(issue) = self.active_detail.as_ref().map(|d| d.issue.clone()) else {
            return;
        };
        self.copy_issue_link(&issue, cx);
    }

    /// Copies `issue`'s key and browser link to the clipboard: the link Open in Jira opens.
    fn copy_issue_link(&mut self, issue: &Issue, cx: &mut Context<Self>) {
        match issue.browser_url(&self.site_base_url()) {
            Ok(link) => {
                let text = format!("{} — {link}", issue.key);
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.toast_banner = Some(format!("Copied {} link", issue.key));
            }
            Err(error) => self.record_error(format!("The link could not be copied. {error}")),
        }
        cx.notify();
    }

    /// The address of the active site, from which issue and release links are built.
    fn site_base_url(&self) -> String {
        self.connection
            .as_ref()
            .map(|c| c.site.base_url.clone())
            .unwrap_or_else(|| "https://demo.atlassian.net".into())
    }

    /// Opens `link` in the default browser. The platform does so off the UI thread, so a slow
    /// browser launch never stalls the window.
    fn open_link(&mut self, link: Result<String, JiraError>, cx: &mut Context<Self>) {
        match link {
            Ok(url) => cx.open_url(&url),
            Err(error) => {
                self.record_error(format!("The link could not be opened. {error}"));
                cx.notify();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Issue row context menu
    // -------------------------------------------------------------------------

    /// Opens the context menu for `issue` with its top-left corner at `position`. The menu takes
    /// focus, and closing it (escape, a click outside, or choosing an item) returns focus to the
    /// workspace.
    fn open_row_menu(
        &mut self,
        issue: Issue,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let workspace_focus = self.focus_handle.clone();
        let (link_label, link_enabled) = self.link_menu_item(&issue.project_key);
        let for_items = issue.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let item = |label: &'static str,
                        act: fn(
                &mut WorkspaceView,
                Issue,
                &mut Window,
                &mut Context<WorkspaceView>,
            )| {
                let view = view.clone();
                let issue = for_items.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let issue = issue.clone();
                    let _ = view.update(cx, |this, cx| act(this, issue, window, cx));
                })
            };
            // Closing the menu returns focus here, since its row may no longer be shown.
            menu.action_context(workspace_focus)
                .item(item("Open", |this, issue, window, cx| {
                    this.open_issue_in_tab(issue.key, Some(issue.summary), window, cx);
                }))
                .item(item("Open in Hierarchy", |this, issue, window, cx| {
                    this.open_hierarchy(issue.project_key, Some(issue.key), window, cx);
                }))
                .separator()
                .item(item("Copy link", |this, issue, _, cx| {
                    this.copy_issue_link(&issue, cx);
                }))
                .separator()
                .item(
                    item(link_label, |this, issue, window, cx| {
                        this.open_link_issue(issue, window, cx);
                    })
                    .disabled(!link_enabled),
                )
        });
        let dismissed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.row_menu = None;
            cx.notify();
        });
        // A shortcut that moves focus elsewhere, such as to the local filter, closes the menu.
        let blurred = cx.on_focus_out(&menu.focus_handle(cx), window, |this, _, _, cx| {
            this.row_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.row_menu = Some(RowMenu {
            issue_key: issue.key,
            position,
            menu,
            _subscriptions: [dismissed, blurred],
        });
        cx.notify();
    }

    /// Opens the selected row's context menu from the keyboard, just below the row, or on
    /// Hierarchy, the selected node's.
    fn on_open_row_menu(&mut self, _: &OpenRowMenu, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects_have_focus(window) {
            self.open_project_menu_at_cursor(window, cx);
            return;
        }
        if self.overlay != ActiveOverlay::None
            || matches!(self.active_view, ActiveView::Releases(_))
        {
            return;
        }
        if let ActiveView::Hierarchy(_) = self.active_view {
            self.open_selected_hierarchy_menu(window, cx);
            return;
        }
        let Some(pos) = self.selected_index else {
            return;
        };
        let Some(issue) = self.filtered_issue(pos).cloned() else {
            return;
        };
        self.list_scroll
            .scroll_to_item(pos, gpui::ScrollStrategy::Nearest);
        let position = self.row_menu_anchor(pos);
        self.open_row_menu(issue, position, window, cx);
    }

    /// Where a keyboard-opened menu for the row at `pos` goes: under the row's key, once the
    /// row has been scrolled into view.
    fn row_menu_anchor(&self, pos: usize) -> gpui::Point<gpui::Pixels> {
        let state = self.list_scroll.0.borrow();
        let list = state.base_handle.bounds();
        // `last_item_size` holds the list's viewport and content sizes, not one row's.
        let rows = self.filtered_len().max(1) as f32;
        let row_h = state
            .last_item_size
            .map(|size| size.contents.height / rows)
            .unwrap_or(px(32.0));
        let top = list.top() + state.base_handle.offset().y + row_h * pos as f32;
        // Scrolling the row into view leaves it at the nearest edge of the list.
        let top = top.max(list.top()).min(list.bottom() - row_h);
        gpui::point(list.left() + px(24.0), top + row_h)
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
        // Hits from the last time it was open may no longer hold, so they are not shown again.
        self.quick_lookup_hits.clear();
        self.quick_lookup_error = None;
        self.quick_lookup_selected = 0;
        self.quick_lookup_confirm_on_answer = false;
        self.quick_lookup_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.run_quick_lookup(String::new(), false, window, cx);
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
        self.run_content_search(q, false, window, cx);
        let fh = self.content_search_input.focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    /// Whether a dialog (Settings, Help, quick lookup or content search) is open over the
    /// workspace, which then ignores the shortcuts that act on what is behind it.
    fn dialog_open(&self) -> bool {
        self.overlay != ActiveOverlay::None
    }

    /// Where keyboard focus goes when nothing more specific holds it, as when a dialog closes:
    /// the tree on Hierarchy, so its arrow keys work at once, and the workspace elsewhere.
    fn home_focus(&self) -> &FocusHandle {
        if matches!(self.active_view, ActiveView::Hierarchy(_)) && !self.hierarchy_tree_collapsed()
        {
            &self.tree_focus_handle
        } else {
            &self.focus_handle
        }
    }

    /// Focuses the filter of the screen shown: the tree filter on Hierarchy and the issue list
    /// filter on list screens. Releases has no filter. Focusing a filter that is not drawn would
    /// leave focus outside the workspace, where none of its shortcuts work.
    fn on_focus_local_filter(
        &mut self,
        _: &FocusLocalFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        if matches!(self.active_view, ActiveView::Hierarchy(_)) && self.hierarchy_tree_collapsed() {
            // The filter is in the tree, which opens so the filter can take focus.
            self.reset_pane(Pane::Side, window, cx);
        }
        let filter = match self.active_view {
            ActiveView::Releases(_) => return,
            ActiveView::Hierarchy(_) => &self.tree_filter_input,
            _ => &self.local_filter_input,
        };
        let fh = filter.focus_handle(cx);
        window.focus(&fh, cx);
    }

    /// Moves the Hierarchy tree or Releases list selection a row down, or up when `forward` is
    /// false, and says whether the screen shown was one of those.
    fn step_view_selection(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        match self.active_view {
            ActiveView::Hierarchy(_) => {
                let filter = self.tree_filter_input.read(cx).value().to_string();
                self.hierarchy_state.step_selection(&filter, forward);
            }
            ActiveView::Releases(_) => self.releases_state.step_selection(forward, local_today()),
            _ => return false,
        }
        cx.notify();
        true
    }

    fn on_select_next(&mut self, _: &SelectNextIssue, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects_have_focus(window) {
            self.step_project_cursor(true, cx);
            return;
        }
        if self.overlay == ActiveOverlay::LinkIssue {
            self.step_link_hit(true, cx);
            return;
        }
        if self.overlay == ActiveOverlay::CommandPalette {
            self.step_palette(true, cx);
            return;
        }
        if self.overlay == ActiveOverlay::QuickLookup {
            if !self.quick_lookup_hits.is_empty() {
                self.quick_lookup_selected =
                    (self.quick_lookup_selected + 1).min(self.quick_lookup_hits.len() - 1);
                cx.notify();
            }
            return;
        }
        if self.overlay != ActiveOverlay::None {
            // Another overlay has focus; do not move or open issues hidden behind it.
            return;
        }
        if self.step_view_selection(true, cx) {
            return;
        }
        let len = self.filtered_len();
        if len == 0 {
            return;
        }
        let next = match self.selected_index {
            Some(i) => (i + 1).min(len - 1),
            None => 0,
        };
        self.selected_index = Some(next);
        self.list_scroll
            .scroll_to_item(next, gpui::ScrollStrategy::Nearest);
        if let Some(item) = self.filtered_issue(next).cloned() {
            self.open_issue_in_tab(item.key, Some(item.summary), window, cx);
        }
    }

    fn on_select_prev(&mut self, _: &SelectPrevIssue, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects_have_focus(window) {
            self.step_project_cursor(false, cx);
            return;
        }
        if self.overlay == ActiveOverlay::LinkIssue {
            self.step_link_hit(false, cx);
            return;
        }
        if self.overlay == ActiveOverlay::CommandPalette {
            self.step_palette(false, cx);
            return;
        }
        if self.overlay == ActiveOverlay::QuickLookup {
            self.quick_lookup_selected = self.quick_lookup_selected.saturating_sub(1);
            cx.notify();
            return;
        }
        if self.overlay != ActiveOverlay::None {
            return;
        }
        if self.step_view_selection(false, cx) {
            return;
        }
        if self.filtered_len() == 0 {
            return;
        }
        let prev = match self.selected_index {
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        self.selected_index = Some(prev);
        self.list_scroll
            .scroll_to_item(prev, gpui::ScrollStrategy::Nearest);
        if let Some(item) = self.filtered_issue(prev).cloned() {
            self.open_issue_in_tab(item.key, Some(item.summary), window, cx);
        }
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
        if self.projects_have_focus(window) {
            self.open_project_at_cursor(window, cx);
            return;
        }
        if self.overlay != ActiveOverlay::None || self.inline_input_focused(window, cx) {
            // `enter` belongs to the overlay or input that has focus (single-line inputs pass it
            // on after handling it); do not open the issue selected behind it.
            return;
        }
        if matches!(self.active_view, ActiveView::Hierarchy(_)) {
            if let Some(key) = self.hierarchy_state.selected_node_key.clone() {
                let sum = self.hierarchy_state.issue(&key).map(|i| i.summary.clone());
                self.open_issue_in_tab(key, sum, window, cx);
            }
            return;
        }
        if matches!(self.active_view, ActiveView::Releases(_)) {
            // The issue list is not shown; do not open the issue selected in it.
            return;
        }
        if let Some(idx) = self.selected_index
            && let Some(item) = self.filtered_issue(idx).cloned()
        {
            self.open_issue_in_tab(item.key, Some(item.summary), window, cx);
        }
    }

    /// Whether focus is in an inline single-line input that acts on `enter` itself: the JQL bar
    /// runs its query and the summary and labels fields are being edited.
    fn inline_input_focused(&self, window: &Window, cx: &App) -> bool {
        [
            &self.jql_input,
            &self.save_view_name_input,
            &self.summary_input,
            &self.labels_input,
            &self.assignee_query_input,
        ]
        .into_iter()
        .any(|input| input.focus_handle(cx).is_focused(window))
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
        if self.dialog_open() {
            return;
        }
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
        if self.dialog_open() {
            return;
        }
        self.save_active_edits(false, window, cx);
    }

    fn on_submit_comment(
        &mut self,
        _: &SubmitComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.submit_comment(window, cx);
    }

    fn on_copy_issue_link(
        &mut self,
        _: &CopyIssueLink,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.copy_active_issue_link(cx);
    }

    fn on_dismiss_overlay(
        &mut self,
        _: &DismissOverlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The field passes escape on after handling it; one escape does one thing.
        if self.cancel_focused_inline_edit(window, cx) {
            return;
        }
        if self.projects_have_focus(window) {
            window.focus(self.home_focus(), cx);
        }
        if self.overlay != ActiveOverlay::None {
            // Focus was inside the overlay, which is no longer rendered; without this the
            // `Workspace` shortcuts stop working until something is clicked. The palette gives
            // focus back to where it was when it opened.
            let focus = match self.palette.take() {
                Some(palette) if self.overlay == ActiveOverlay::CommandPalette => {
                    palette.return_focus
                }
                _ => self.home_focus().clone(),
            };
            window.focus(&focus, cx);
        }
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.toggle_sidebar(window, cx);
    }

    /// The screen whose panes are shown, for their widths.
    fn pane_screen(&self) -> Screen {
        match self.active_view {
            ActiveView::Releases(_) => Screen::Releases,
            ActiveView::Hierarchy(_) => Screen::Hierarchy,
            _ => Screen::Issues,
        }
    }

    /// Whether the screen's side pane is shown; Focus timeline hides the Release Detail pane.
    fn side_pane_shown(&self) -> bool {
        !(matches!(self.active_view, ActiveView::Releases(_)) && self.releases_state.focus_timeline)
    }

    /// Whether the Hierarchy tree is collapsed, whichever screen is shown.
    fn hierarchy_tree_collapsed(&self) -> bool {
        let widths = pane_layout::for_screen(&self.pane_widths, &self.layout, Screen::Hierarchy);
        pane_layout::is_collapsed(&widths, Pane::Side, Screen::Hierarchy)
    }

    /// The stored widths as the shown screen uses them, with its own sidebar width when each
    /// screen has one.
    fn shown_widths(&self) -> PaneWidths {
        pane_layout::for_screen(&self.pane_widths, &self.layout, self.pane_screen())
    }

    /// Stores `shown`, the shown screen's widths after a change.
    fn set_shown_widths(&mut self, shown: PaneWidths) {
        self.pane_widths =
            pane_layout::store(&self.pane_widths, &shown, &self.layout, self.pane_screen());
    }

    /// The pane widths to draw in a window `window_width` pixels wide.
    fn fitted_panes(&self, window_width: f32) -> pane_layout::Fitted {
        pane_layout::fit(
            &self.shown_widths(),
            self.pane_screen(),
            window_width,
            !self.sidebar_collapsed,
            self.side_pane_shown(),
        )
    }

    /// Follows a divider's drag across the panes' row, whose bounds the event gives.
    fn on_pane_drag_move(
        &mut self,
        event: &gpui::DragMoveEvent<PaneDrag>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PaneDrag(pane) = *event.drag(cx);
        self.pane_drag_active = true;
        let bounds = event.bounds;
        let row = Row {
            left: f32::from(bounds.left()) + pane_layout::RAIL_WIDTH,
            right: f32::from(bounds.right()),
        };
        let shown = self.shown_widths();
        let widths = pane_layout::dragged(
            &shown,
            pane,
            self.pane_screen(),
            f32::from(event.event.position.x),
            row,
            !self.sidebar_collapsed,
            self.layout.collapse_past_minimum,
        );
        if widths != shown {
            self.hierarchy_state.keep_graph_scroll();
            self.set_shown_widths(widths);
            self.release_focus_from_collapsed_pane(window, cx);
            cx.notify();
        }
    }

    /// Moves keyboard focus to the workspace when the side pane holding it has collapsed, as
    /// focus in a pane that is no longer drawn would stop the workspace's shortcuts working.
    fn release_focus_from_collapsed_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let screen = self.pane_screen();
        if !pane_layout::is_collapsed(&self.shown_widths(), Pane::Side, screen) {
            return;
        }
        let holds_focus = match screen {
            Screen::Issues => self.inspector_focus_handle.contains_focused(window, cx),
            Screen::Hierarchy => {
                self.tree_focus_handle.contains_focused(window, cx)
                    || self.tree_filter_input.focus_handle(cx).is_focused(window)
            }
            Screen::Releases => false,
        };
        if holds_focus {
            window.focus(self.home_focus(), cx);
        }
    }

    /// Widens `pane` by `by` pixels, or narrows it when negative, and stores the width. A hidden
    /// side pane is left alone.
    fn step_pane(&mut self, pane: Pane, by: f32, window: &mut Window, cx: &mut Context<Self>) {
        if pane == Pane::Side && !self.side_pane_shown() {
            return;
        }
        let widths = pane_layout::stepped(
            &self.shown_widths(),
            pane,
            self.pane_screen(),
            by,
            f32::from(window.viewport_size().width),
            !self.sidebar_collapsed,
            self.layout.collapse_past_minimum,
        );
        self.set_shown_widths(widths);
        self.release_focus_from_collapsed_pane(window, cx);
        self.hierarchy_state.keep_graph_scroll();
        self.save_layout(window, cx);
        cx.notify();
    }

    fn on_widen_side_pane(
        &mut self,
        _: &WidenSidePane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_pane(Pane::Side, pane_layout::STEP, window, cx);
    }

    fn on_narrow_side_pane(
        &mut self,
        _: &NarrowSidePane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_pane(Pane::Side, -pane_layout::STEP, window, cx);
    }

    fn on_widen_sidebar(&mut self, _: &WidenSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.step_pane(Pane::Sidebar, pane_layout::STEP, window, cx);
    }

    fn on_narrow_sidebar(
        &mut self,
        _: &NarrowSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_pane(Pane::Sidebar, -pane_layout::STEP, window, cx);
    }

    /// Gives every pane, on every screen, its default width, and stores them.
    fn on_reset_layout(&mut self, _: &ResetLayout, window: &mut Window, cx: &mut Context<Self>) {
        self.pane_widths = PaneWidths::default();
        self.hierarchy_state.keep_graph_scroll();
        self.save_layout(window, cx);
        cx.notify();
    }

    /// Gives `pane` on the screen shown its default width, and stores it.
    fn reset_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        let widths = pane_layout::reset(&self.shown_widths(), pane, self.pane_screen());
        self.set_shown_widths(widths);
        self.hierarchy_state.keep_graph_scroll();
        self.save_layout(window, cx);
        cx.notify();
    }

    /// Ends a divider's drag when the mouse button is released, wherever the pointer is, and
    /// stores the widths it left. A release with no drag under way does nothing.
    fn end_pane_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.pane_drag_active) {
            self.save_layout(window, cx);
        }
    }

    /// Stores the layout in the tenant's preferences in one save, keeping the rest of them: the
    /// Settings › Layout options, whether the sidebar is shown, and the pane widths unless they
    /// are not to be remembered. Called when a drag ends rather than as it moves. The save is a
    /// write, so it is left to finish rather than superseded.
    fn save_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.layout;
        let sidebar_collapsed = self.sidebar_collapsed;
        let widths = layout.remember_pane_widths.then_some(self.pane_widths);
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| {
                prefs.layout = layout;
                prefs.sidebar_collapsed = sidebar_collapsed;
                if let Some(widths) = widths {
                    prefs.pane_widths = widths;
                }
            })
            .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "layout was not saved");
                    this.record_error("The layout could not be saved.".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `content` at `width`, with the divider that resizes it on its `edge`. A collapsed pane
    /// shows only its divider.
    fn resizable_pane(
        &self,
        pane: Pane,
        width: f32,
        edge: HandleEdge,
        content: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (pane_selector, divider_selector, label) = match (pane, self.pane_screen()) {
            (Pane::Sidebar, _) => ("pane-sidebar", "divider-sidebar", "Resize sidebar"),
            (Pane::Side, Screen::Issues) => ("pane-side", "divider-side", "Resize issue panel"),
            (Pane::Side, Screen::Releases) => {
                ("pane-side", "divider-side", "Resize release detail")
            }
            (Pane::Side, Screen::Hierarchy) => {
                ("pane-side", "divider-side", "Resize hierarchy tree")
            }
        };
        let collapsed = pane_layout::is_collapsed(&self.shown_widths(), pane, self.pane_screen());
        div()
            .debug_selector(move || pane_selector.to_owned())
            .relative()
            .flex_none()
            .h_full()
            .w(px(width))
            .flex()
            .flex_row()
            .when(!collapsed, |this| this.child(content))
            .child(
                resize_handle::<PaneDrag, PaneDrag>(divider_selector, gpui::Axis::Horizontal)
                    .inside(edge)
                    .debug_selector(move || divider_selector.to_owned())
                    .role(gpui::Role::Splitter)
                    .aria_label(label)
                    .on_drag(PaneDrag(pane), |drag, _, _, cx| cx.new(|_| *drag))
                    .on_double_click(cx.listener(move |this, _, window, cx| {
                        this.reset_pane(pane, window, cx);
                    })),
            )
            .into_any_element()
    }

    /// Shows or hides the sidebar panel and stores the choice in the tenant's preferences,
    /// keeping the rest of them. A collapsed sidebar is shown at its default width instead. The
    /// save is a write, so it is left to finish rather than superseded.
    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hierarchy_state.keep_graph_scroll();
        let screen = self.pane_screen();
        if pane_layout::is_collapsed(&self.shown_widths(), Pane::Sidebar, screen) {
            self.sidebar_collapsed = false;
            self.set_shown_widths(pane_layout::reset(
                &self.shown_widths(),
                Pane::Sidebar,
                screen,
            ));
            self.save_layout(window, cx);
            cx.notify();
            return;
        }
        self.sidebar_collapsed = !self.sidebar_collapsed;
        let collapsed = self.sidebar_collapsed;
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| prefs.sidebar_collapsed = collapsed)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "sidebar preference was not saved");
                    this.record_error("The sidebar preference could not be saved.".into());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Switches the issue list between compact and comfortable rows and stores the choice in
    /// the tenant's preferences, keeping the rest of them. The save is a write, so it is left
    /// to finish rather than superseded.
    fn toggle_density(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.density = match self.density {
            ListDensity::Compact => ListDensity::Comfortable,
            ListDensity::Comfortable => ListDensity::Compact,
        };
        let density = self.density;
        let svc = self.service.clone();
        let handle = self.run_tokio(async move {
            svc.update_preferences(move |prefs| prefs.density = density)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = handle.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if let Some(Err(error)) = this.task_output(joined) {
                    tracing::warn!(%error, "density preference was not saved");
                    this.record_error("The list density preference could not be saved.".into());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn on_refresh(&mut self, _: &RefreshWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.sync_active_project(window, cx);
    }

    fn on_full_resync(&mut self, _: &FullResync, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.full_resync(window, cx);
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
    }

    /// Shows Settings with focus in its first field, the site address, so typing and the
    /// shortcuts that act on the workspace no longer reach what is behind it.
    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = ActiveOverlay::Settings;
        window.focus(&self.settings_url_input.focus_handle(cx), cx);
        cx.notify();
    }

    fn on_open_help(&mut self, _: &OpenHelp, window: &mut Window, cx: &mut Context<Self>) {
        self.open_help(window, cx);
    }

    /// Shows Help from the top. Focus moves to the workspace, since it may have been in a
    /// Settings input that Help replaces; escape then closes Help.
    fn open_help(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = ActiveOverlay::Help;
        self.help_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Shows Help scrolled to its keyboard shortcut list, which follows the help sections.
    /// Handles a command from the Releases screen's timeline, bars and rows.
    fn on_timeline_command(
        &mut self,
        command: TimelineCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            TimelineCommand::OpenReleaseMenu {
                version_id,
                position,
            } => self.open_release_menu(version_id, position, window, cx),
            command => self.apply_timeline(command, cx),
        }
    }

    /// Opens the context menu of the release `version_id` at `position`, selecting it as a
    /// right-click selects an issue row.
    fn open_release_menu(
        &mut self,
        version_id: String,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.releases_state.selected_version_id = Some(version_id.clone());
        let view = cx.entity().downgrade();
        let workspace_focus = self.focus_handle.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let view = view.clone();
            let version_id = version_id.clone();
            menu.action_context(workspace_focus).item(
                PopupMenuItem::new("Zoom to release").on_click(move |_, _, cx| {
                    let command = TimelineCommand::ZoomToRelease(version_id.clone());
                    let _ = view.update(cx, |this, cx| this.apply_timeline(command, cx));
                }),
            )
        });
        let dismissed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.release_menu = None;
            cx.notify();
        });
        let blurred = cx.on_focus_out(&menu.focus_handle(cx), window, |this, _, _, cx| {
            this.release_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.release_menu = Some(ReleaseMenu {
            position,
            menu,
            _subscriptions: [dismissed, blurred],
        });
        cx.notify();
    }

    /// Applies `command` to the Releases timeline. Elsewhere the timeline's menu items do nothing.
    fn apply_timeline(&mut self, command: TimelineCommand, cx: &mut Context<Self>) {
        if !matches!(self.active_view, ActiveView::Releases(_)) {
            return;
        }
        let state = &self.releases_state;
        let shown = (
            state.zoom,
            state.focus_timeline,
            state.show_done_issues,
            state.selected_version_id.clone(),
        );
        self.releases_state.apply_timeline(command, local_today());
        // Pointer moves over the timeline arrive constantly; redraw only for a visible change.
        let state = &self.releases_state;
        if shown
            != (
                state.zoom,
                state.focus_timeline,
                state.show_done_issues,
                state.selected_version_id.clone(),
            )
        {
            cx.notify();
        }
    }

    fn on_zoom_timeline_in(&mut self, _: &ZoomTimelineIn, _: &mut Window, cx: &mut Context<Self>) {
        self.apply_timeline(TimelineCommand::ZoomIn { anchor: 0.5 }, cx);
    }

    fn on_zoom_timeline_out(
        &mut self,
        _: &ZoomTimelineOut,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_timeline(TimelineCommand::ZoomOut { anchor: 0.5 }, cx);
    }

    fn on_fit_timeline(&mut self, _: &FitTimeline, _: &mut Window, cx: &mut Context<Self>) {
        self.apply_timeline(TimelineCommand::FitAll, cx);
    }

    fn on_zoom_to_release(&mut self, _: &ZoomToRelease, _: &mut Window, cx: &mut Context<Self>) {
        self.apply_timeline(TimelineCommand::ZoomToSelected, cx);
    }

    fn on_show_today_on_timeline(
        &mut self,
        _: &ShowTodayOnTimeline,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_timeline(TimelineCommand::Today, cx);
    }

    /// How far Left and Right move a zoomed timeline: a fifth of the dates shown.
    const TIMELINE_KEY_PAN: f32 = 0.2;

    fn on_pan_timeline_earlier(
        &mut self,
        _: &PanTimelineEarlier,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_timeline(TimelineCommand::Pan(-Self::TIMELINE_KEY_PAN), cx);
    }

    fn on_pan_timeline_later(
        &mut self,
        _: &PanTimelineLater,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_timeline(TimelineCommand::Pan(Self::TIMELINE_KEY_PAN), cx);
    }

    fn on_toggle_timeline_focus(
        &mut self,
        _: &ToggleTimelineFocus,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_timeline(TimelineCommand::ToggleFocus, cx);
    }

    fn on_show_keyboard_shortcuts(
        &mut self,
        _: &ShowKeyboardShortcuts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_help(window, cx);
        self.help_scroll.scroll_to_top_of_item(HELP_SECTIONS.len());
    }

    /// Opens Settings with focus in the connection form's first empty field, or the site
    /// address when every field is filled, and says whether they all are.
    fn open_settings_at_connection_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.overlay = ActiveOverlay::Settings;
        let empty = [
            &self.settings_url_input,
            &self.settings_email_input,
            &self.settings_token_input,
        ]
        .into_iter()
        .find(|input| input.read(cx).value().trim().is_empty())
        .cloned();
        let target = empty.clone().unwrap_or(self.settings_url_input.clone());
        window.focus(&target.focus_handle(cx), cx);
        cx.notify();
        empty.is_none()
    }

    fn on_connect_to_jira(
        &mut self,
        _: &ConnectToJira,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_at_connection_form(window, cx);
    }

    /// Opens Settings at the connection form and verifies it, once every field is filled.
    fn on_verify_connection(
        &mut self,
        _: &VerifyConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_settings_at_connection_form(window, cx) {
            self.verify_connection(window, cx);
        }
    }

    fn on_use_demo_workspace(
        &mut self,
        _: &UseDemoWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_to_demo(window, cx);
    }

    /// Switches to the built-in demo workspace, keeping the site's token and cache.
    ///
    /// A failure is reported, and the screen is reset anyway: seeding the demo comes after
    /// the service has switched, so the previous site may already have been left. The
    /// workspace then reloads whichever site is active.
    fn switch_to_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let svc = self.service.clone();
        #[cfg(test)]
        let seed_fails = self.demo_seed_fails;
        let h = self.run_tokio(async move {
            let switched = svc.switch_to_demo().await;
            #[cfg(test)]
            if seed_fails && switched.is_ok() {
                return Err(JiraError::Storage(
                    "the demo workspace's cache could not be written".into(),
                ));
            }
            switched
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = h.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                this.close_overlay(window, cx);
                this.leave_site(window, cx);
                let failure = res.err().map(|e| {
                    format!(
                        "The demo workspace could not be fully opened. {}",
                        e.actionable_message()
                    )
                });
                this.bootstrap_load(failure, window, cx);
            });
        })
        .detach();
    }

    /// Asks before deleting the site's token and local data. The menu's Sign out and the
    /// Settings **Sign Out & Purge Local Data** button both come here.
    fn on_sign_out(&mut self, _: &SignOut, window: &mut Window, cx: &mut Context<Self>) {
        let is_demo = self.connection.as_ref().is_none_or(|c| c.is_demo);
        let (message, detail) = if is_demo {
            (
                "Clear the demo workspace?",
                "Its cached issues, comments, drafts and search index are deleted, and the \
                 sample data is restored.",
            )
        } else {
            (
                "Sign out and delete local data?",
                "This site's stored API token and its cached issues, comments, drafts and \
                 search index are deleted from this device. Rusty Jira then returns to the demo \
                 workspace.",
            )
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            message,
            Some(detail),
            &[
                PromptButton::ok("Sign Out & Purge"),
                PromptButton::cancel("Cancel"),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if matches!(answer.await, Ok(0)) {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.purge_and_sign_out(window, cx);
                });
            }
        })
        .detach();
    }

    fn on_use_light_theme(
        &mut self,
        _: &UseLightTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_theme_preference(ThemePreference::Light, window, cx);
    }

    fn on_use_dark_theme(&mut self, _: &UseDarkTheme, window: &mut Window, cx: &mut Context<Self>) {
        self.set_theme_preference(ThemePreference::Dark, window, cx);
    }

    fn on_follow_system_theme(
        &mut self,
        _: &FollowSystemTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_theme_preference(ThemePreference::System, window, cx);
    }

    /// Reveals the issue the inspector shows, in its project's hierarchy, or the selected list
    /// row's issue when no issue is open.
    ///
    /// Selecting a row opens its issue in the inspector, so the two agree after a selection;
    /// an issue opened any other way (a tab, quick lookup, a linked issue, a notification)
    /// leaves the row selected, and the inspector then shows what the user is looking at. The
    /// active tab is used rather than the loaded detail, which still holds the issue before
    /// while the next one loads.
    fn on_open_in_hierarchy(
        &mut self,
        _: &OpenInHierarchy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_list = !matches!(
            self.active_view,
            ActiveView::Releases(_) | ActiveView::Hierarchy(_)
        );
        let issue = match &self.active_tab_key {
            Some(key) => self
                .active_detail
                .as_ref()
                .map(|detail| &detail.issue)
                .filter(|issue| &issue.key == key)
                .map(|issue| issue.project_key.clone())
                .or_else(|| key.project_key())
                .map(|project| (project, key.clone())),
            None => self
                .selected_index
                .filter(|_| in_list)
                .and_then(|pos| self.filtered_issue(pos))
                .map(|issue| (issue.project_key.clone(), issue.key.clone())),
        };
        if let Some((project, key)) = issue {
            self.open_hierarchy(project, Some(key), window, cx);
        }
    }

    // -------------------------------------------------------------------------
    // Chrome: Title Bar (48 px) & Status Bar (28 px)
    // -------------------------------------------------------------------------

    /// The title bar's site, host and signed-in person: those of the workspace loaded. Before
    /// the start-up load delivers, nothing is loaded, so no site or person is claimed: the
    /// saved site being connected to is named, else the app.
    fn title_bar_identity(&self) -> TitleBarIdentity {
        match (&self.connection, &self.connecting_to) {
            (Some(c), _) => TitleBarIdentity {
                site: c.site.display_name.clone(),
                host: host_from_url(&c.site.base_url),
                user: Some(c.identity.display_name.clone()),
            },
            (None, Some(site)) => TitleBarIdentity {
                site: site.clone(),
                host: "Connecting…".into(),
                user: None,
            },
            (None, None) => TitleBarIdentity {
                site: "Rusty Jira".into(),
                host: "Loading workspace…".into(),
                user: None,
            },
        }
    }

    fn render_title_bar(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mono = mono_font(cx);
        let TitleBarIdentity {
            site: site_name,
            host,
            user,
        } = self.title_bar_identity();
        let avatar = user.map(|name| (user_initials(&name), user_avatar_bg(&name, pal.dark)));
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
            // Left: the application menu, then the workspace switcher (§2.1)
            .child(self.app_menu.clone())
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
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings(window, cx);
                    }))
                    .child(
                        div()
                            .id("brand-icon")
                            .debug_selector(|| "brand-icon".to_owned())
                            .role(gpui::Role::Image)
                            .aria_label("Rusty Jira")
                            .w(px(22.0))
                            .h(px(22.0))
                            .flex_shrink_0()
                            .child(gpui::img(self.brand_icon.clone()).size_full()),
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
                        .children(kbd_caps("secondary-k", pal, &mono)),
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
                        "Content search",
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.on_open_content_search(&OpenContentSearch, window, cx);
                        }),
                    ))
                    .child(icon_btn(
                        "hdr-sync",
                        StrokeIcon::Sync,
                        "Sync",
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.sync_active_project(window, cx);
                        }),
                    ))
                    .child(
                        div()
                            .id("hdr-help")
                            .debug_selector(|| "hdr-help".to_owned())
                            .w(px(34.0))
                            .h(px(34.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_secondary)
                            .child("?")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_help(window, cx);
                            })),
                    )
                    .child(icon_btn(
                        "hdr-settings",
                        StrokeIcon::Settings,
                        "Settings",
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.open_settings(window, cx);
                        }),
                    ))
                    .when_some(avatar, |el, (initials, av_bg)| {
                        el.child(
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
                        )
                    }),
            )
            .into_any_element()
    }

    /// The status bar's connection state: the saved site being connected to at startup, else
    /// loading until the start-up load delivers, else whether the active site is offline, the
    /// demo, or connected.
    fn connection_label(&self) -> String {
        if let Some(site) = &self.connecting_to {
            return format!("Connecting to {site}…");
        }
        if self.connection.is_none() {
            return "Loading…".into();
        }
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);
        let is_demo = self.connection.as_ref().is_some_and(|c| c.is_demo);
        if is_offline {
            "Offline".into()
        } else if is_demo {
            "Connected (Demo)".into()
        } else {
            "Connected".into()
        }
    }

    fn render_status_bar(&self, pal: &Palette, mono: &SharedString) -> AnyElement {
        let now = Utc::now();
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);
        let conn_label = self.connection_label();
        let (dot_color, conn_text_color) =
            if self.connecting_to.is_some() || self.connection.is_none() {
                (pal.info, pal.info_text)
            } else if is_offline {
                (pal.warning, pal.warning_text)
            } else {
                (pal.success, pal.success_text)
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
                    .child(kbd_cap("←", pal, mono))
                    .child(kbd_cap("→", pal, mono))
                    .child("collapse / expand ·")
                    .child(kbd_cap("Enter", pal, mono))
                    .child("open")
            } else {
                div().child(format!("Policy: {policy_str}"))
            })
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Icon rail (52 px, always shown) & sidebar panel (232 px, user-toggled)
    // -------------------------------------------------------------------------

    /// The activity bar: the same buttons in the same place on every screen. Only its chevron
    /// (like Ctrl+B and View › Toggle sidebar) shows or hides the sidebar panel.
    /// Which rail buttons are lit: the screen on show, and Content search while it is open.
    fn rail_highlight(&self) -> RailHighlight {
        RailHighlight {
            issues: !matches!(
                self.active_view,
                ActiveView::Releases(_) | ActiveView::Hierarchy(_)
            ),
            hierarchy: matches!(self.active_view, ActiveView::Hierarchy(_)),
            releases: matches!(self.active_view, ActiveView::Releases(_)),
            content_search: self.overlay == ActiveOverlay::ContentSearch,
            notifications: self.overlay == ActiveOverlay::Notifications,
        }
    }

    fn render_icon_rail(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let lit = self.rail_highlight();
        let (toggle_icon, toggle_label) = sidebar_toggle_look(self.sidebar_collapsed);

        div()
            .w(px(52.0))
            .flex_none()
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
                "Issues",
                lit.issues,
                pal,
                cx.listener(|this, _, window, cx| {
                    // An issue list already showing (a project, My work or a saved search) stays.
                    if let ActiveView::Releases(key) | ActiveView::Hierarchy(key) =
                        &this.active_view
                    {
                        let key = key.clone();
                        this.select_project(key, ProjectPreset::All, window, cx);
                    }
                }),
            ))
            .child(rail_btn(
                "rail-hierarchy",
                StrokeIcon::Hierarchy,
                "Hierarchy",
                lit.hierarchy,
                pal,
                cx.listener(|this, _, window, cx| {
                    this.open_rail_project_screen(RailScreen::Hierarchy, window, cx);
                }),
            ))
            .child(rail_btn(
                "rail-releases",
                StrokeIcon::Tag,
                "Releases",
                lit.releases,
                pal,
                cx.listener(|this, _, window, cx| {
                    this.open_rail_project_screen(RailScreen::Releases, window, cx);
                }),
            ))
            .child(rail_btn(
                "rail-content-search",
                StrokeIcon::ContentSearch,
                "Content search",
                lit.content_search,
                pal,
                cx.listener(|this, _, window, cx| {
                    this.on_open_content_search(&OpenContentSearch, window, cx);
                }),
            ))
            .child(self.render_bell(lit.notifications, pal, cx))
            .child(div().mt_auto().child(rail_btn(
                "rail-toggle-sidebar",
                toggle_icon,
                toggle_label,
                false,
                pal,
                cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)),
            )))
            .into_any_element()
    }

    /// The rail's bell, with a badge counting the unread notifications. Its accessible name
    /// says the count too, so it is not told by colour alone.
    fn render_bell(&self, lit: bool, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let unread = self.unread_notifications();
        let paused = self.notifications_paused();
        let badge = (unread > 0).then(|| {
            div()
                .debug_selector(|| "notifications-badge".to_owned())
                .absolute()
                .top(px(-3.0))
                .right(px(-5.0))
                .min_w(px(16.0))
                .h(px(16.0))
                .px(px(4.0))
                .rounded(px(8.0))
                .bg(pal.accent)
                .text_color(pal.accent_on)
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .justify_center()
                .child(if unread > 99 {
                    "99+".to_owned()
                } else {
                    unread.to_string()
                })
        });
        div()
            .relative()
            .child(rail_btn(
                "rail-notifications",
                if paused {
                    StrokeIcon::BellOff
                } else {
                    StrokeIcon::Bell
                },
                bell_label(unread, paused),
                lit,
                pal,
                cx.listener(|this, _, window, cx| {
                    this.on_open_notifications(&OpenNotifications, window, cx);
                }),
            ))
            .children(badge)
            .into_any_element()
    }

    fn render_sidebar(
        &self,
        pal: &Palette,
        projects_focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let mut sidebar = div()
            .id("workspace-sidebar")
            .debug_selector(|| "workspace-sidebar".to_owned())
            .w_full()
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
        // The projects' keyboard focus sits on their heading, not around them, so clicking a
        // project or one of its screens leaves focus where it was.
        let mut proj_col = div().flex().flex_col().gap(px(1.0)).child(
            div()
                .track_focus(&self.projects_focus)
                .key_context("ProjectSidebar")
                .child(caption_label("PROJECTS", pal)),
        );
        if let Some(error) = &self.projects_error {
            proj_col = proj_col.child(sidebar_note(
                "sidebar-projects-error",
                format!("Projects could not be loaded. {error}"),
                pal.danger,
            ));
        } else if self.projects_source == Some(DataSource::LocalCache) {
            proj_col = proj_col.child(sidebar_note(
                "sidebar-projects-cached",
                "Cached list: from this device, not Jira, and may be out of date.".to_owned(),
                pal.text_muted,
            ));
        }

        for proj in &self.projects {
            let expanded = self.expanded_projects.contains(&proj.key);
            let (tile_bg, tile_fg) = project_tile_colors(proj.key.as_str(), pal.dark);
            let initial = proj
                .name
                .chars()
                .next()
                .unwrap_or('P')
                .to_ascii_uppercase()
                .to_string();
            let pk_tog = proj.key.clone();
            let pk_menu = proj.key.clone();
            let hdr_selector = format!("proj-hdr-{}", proj.key);
            // A project's header is highlighted while its menu is open.
            let menu_open = self
                .project_menu
                .as_ref()
                .is_some_and(|menu| menu.project == proj.key);
            // And outlined while the projects have focus and it is the one highlighted.
            let at_cursor = projects_focused && self.project_cursor.as_ref() == Some(&proj.key);
            let header_bounds = self.project_header_bounds.clone();
            let bounds_key = proj.key.clone();

            proj_col = proj_col.child(
                div()
                    .id(SharedString::from(hdr_selector.clone()))
                    .debug_selector(move || hdr_selector.clone())
                    .when(menu_open, |el| el.bg(pal.bg_selected))
                    .relative()
                    .border_1()
                    .border_color(if at_cursor {
                        pal.accent
                    } else {
                        gpui::Rgba {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }
                    })
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                header_bounds.borrow_mut().insert(bounds_key, bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            let workspace_focus = this.focus_handle.clone();
                            this.open_project_menu(
                                pk_menu.clone(),
                                event.position,
                                workspace_focus,
                                window,
                                cx,
                            );
                        }),
                    )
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
                            .font_family(mono.clone())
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
                            this.open_hierarchy(pk_hier.clone(), None, window, cx);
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
            let saved = view.clone();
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
                    this.open_saved_view(&saved, window, cx);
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
        let mono = mono_font(cx);
        let row_count = self.filtered_len();
        let density = self.density;
        let dark = pal.dark;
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
        // Where the listed rows came from, when not all were just read from Jira.
        let source_note = list_source_note(self.issues_source).filter(|_| !self.issues.is_empty());
        let sort_label = match self.sort {
            (SortField::Updated, SortDirection::Desc) => "Sort: Updated ↓",
            (SortField::Priority, SortDirection::Desc) => "Sort: Priority ↓",
            (SortField::Key, SortDirection::Asc) => "Sort: Key ↑",
            _ => "Sort: Updated ↓",
        };
        let chips_reason = list_chips_unavailable_reason(&self.active_view);

        // Only the rows in view are built, straight from the cached filter result.
        let row_mono = mono.clone();
        let virtual_list = uniform_list(
            "issue-virtual-list",
            row_count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                range
                    .filter_map(|idx| this.filtered_issue(idx).map(|issue| (idx, issue)))
                    .map(|(idx, issue)| {
                        let is_selected = this.selected_index == Some(idx)
                            || this.active_tab_key.as_ref() == Some(&issue.key)
                            || this
                                .row_menu
                                .as_ref()
                                .is_some_and(|menu| menu.issue_key == issue.key);
                        let key_click = issue.key.clone();
                        let sum_click = issue.summary.clone();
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
                            .map(|a| user_avatar_bg(&a.display_name, pal_copy.dark))
                            .unwrap_or(pal_copy.border);
                        let age = format_relative_age(issue.updated_at, now);

                        let row_h = match density {
                            ListDensity::Compact => px(32.0),
                            ListDensity::Comfortable => px(40.0),
                        };

                        div()
                            .id(SharedString::from(format!("issue-row-{idx}")))
                            .debug_selector(|| format!("issue-row-{}", issue.key))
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
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener({
                                    let issue = issue.clone();
                                    move |this, event: &gpui::MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.open_row_menu(
                                            issue.clone(),
                                            event.position,
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.selected_index = Some(idx);
                                this.open_issue_in_tab(
                                    key_click.clone(),
                                    Some(sum_click.clone()),
                                    window,
                                    cx,
                                );
                            }))
                            // KEY (mono, accent when selected)
                            .child(
                                div()
                                    .w(px(74.0))
                                    .flex_shrink_0()
                                    .font_family(row_mono.clone())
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
                                pal_copy.dark,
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
                            // Status pill (dot + label + colour — §1.3)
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
                            .child(priority_icon(prio_name, 14.0, pal_copy.dark))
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
            }),
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
        .w_full();

        div()
            .debug_selector(|| "issue-list-pane".to_owned())
            .flex_1()
            .min_w_0()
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
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_muted)
                                    .child(loaded_summary.clone())
                                    .when_some(source_note, |el, note| {
                                        el.child(
                                            div()
                                                .debug_selector(|| "list-source-note".to_owned())
                                                .child(note),
                                        )
                                    }),
                            ),
                    )
                    // Filter chips + Sort + Density
                    .child(
                        div()
                            .debug_selector(|| "list-chip-row".to_owned())
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .when(chips_reason.is_none(), |row| {
                                row.child(div().debug_selector(|| "chip-status".to_owned()).child(
                                    filter_chip(
                                        "chip-status",
                                        &chip_label("Status", &self.status_filter),
                                        self.status_filter != "All",
                                        pal,
                                        cx.listener(|this, _, window, cx| {
                                            if list_chips_unavailable_reason(&this.active_view)
                                                .is_some()
                                            {
                                                return;
                                            }
                                            this.status_filter = match this.status_filter.as_str() {
                                                "All" => "In Progress".into(),
                                                "In Progress" => "To Do".into(),
                                                "To Do" => "In Review".into(),
                                                "In Review" => "Done".into(),
                                                _ => "All".into(),
                                            };
                                            this.load_active_view(None, window, cx);
                                        }),
                                    ),
                                ))
                                .child(
                                    div().debug_selector(|| "chip-type".to_owned()).child(
                                        filter_chip(
                                            "chip-type",
                                            &chip_label("Type", &self.type_filter),
                                            self.type_filter != "All",
                                            pal,
                                            cx.listener(|this, _, window, cx| {
                                                if list_chips_unavailable_reason(&this.active_view)
                                                    .is_some()
                                                {
                                                    return;
                                                }
                                                this.type_filter = match this.type_filter.as_str() {
                                                    "All" => "Story".into(),
                                                    "Story" => "Bug".into(),
                                                    "Bug" => "Task".into(),
                                                    "Task" => "Epic".into(),
                                                    _ => "All".into(),
                                                };
                                                this.load_active_view(None, window, cx);
                                            }),
                                        ),
                                    ),
                                )
                            })
                            .when_some(chips_reason, |row, reason| {
                                row.child(
                                    div()
                                        .id("list-chips-project-only")
                                        .debug_selector(|| "list-chips-project-only".to_owned())
                                        .role(gpui::Role::Note)
                                        .aria_label("Status, type and sort")
                                        .aria_description(reason)
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(reason).build(window, cx)
                                        })
                                        .h(px(26.0))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(pal.text_muted)
                                        .child("Status, type and sort: project lists only"),
                                )
                            })
                            .child(div().debug_selector(|| "chip-jql".to_owned()).child(
                                filter_chip(
                                    "chip-jql",
                                    "JQL",
                                    self.show_jql_bar,
                                    pal,
                                    cx.listener(|this, _, _, cx| {
                                        this.show_jql_bar = !this.show_jql_bar;
                                        cx.notify();
                                    }),
                                ),
                            ))
                            // Fills the space before Sort, so it never wraps the row.
                            .child(
                                div()
                                    .debug_selector(|| "local-filter".to_owned())
                                    .flex_1()
                                    .min_w(px(72.0))
                                    .child(Input::new(&self.local_filter_input).small()),
                            )
                            .when(chips_reason.is_none(), |row| {
                                row.child(
                                    div()
                                        .id("sort-cycle")
                                        .debug_selector(|| "sort-cycle".to_owned())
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
                                            if list_chips_unavailable_reason(&this.active_view)
                                                .is_some()
                                            {
                                                return;
                                            }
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
                            })
                            .child(
                                div()
                                    .id("density-toggle")
                                    .debug_selector(|| "density-toggle".to_owned())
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
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_density(window, cx);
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
                                            this.save_view_from_inputs(window, cx)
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
                let empty = div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(pal.text_muted);
                match &self.list_error {
                    Some(msg) => empty
                        .debug_selector(|| "issue-list-error".to_owned())
                        .px_4()
                        .text_color(pal.danger)
                        .child(msg.clone()),
                    None => empty.child("No tickets match the current view or filter."),
                }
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
                            .child(kbd_cap("↑", pal, &mono))
                            .child(kbd_cap("↓", pal, &mono))
                            .child("move ·")
                            .child(kbd_cap("Enter", pal, &mono))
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
        let mono = mono_font(cx);
        let dark = pal.dark;
        let now = Utc::now();

        // 38 px Tab Strip (§1.4 & §2.1)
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
                                    .font_family(mono.clone())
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
                            .when(tab.unavailable, |el| {
                                el.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(pal.warning_text)
                                        .child("Unavailable"),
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

        let active_unavailable = self
            .open_tabs
            .iter()
            .any(|t| Some(&t.key) == self.active_tab_key.as_ref() && t.unavailable);
        let kept_draft = self
            .open_tabs
            .iter()
            .find(|t| Some(&t.key) == self.active_tab_key.as_ref() && t.unavailable)
            .and_then(|t| t.draft.as_ref())
            .map(draft_text);
        let Some(bundle) = self.active_detail.as_ref() else {
            if active_unavailable {
                return div()
                    .debug_selector(|| "inspector-pane".to_owned())
                    .w_full()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(pal.bg_inspector)
                    .child(tab_strip)
                    .child(unavailable_banner(pal))
                    .child(
                        div()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .debug_selector(|| "unavailable-draft".to_owned())
                                    .p_3()
                                    .rounded(px(8.0))
                                    .bg(pal.bg_raised)
                                    .border_1()
                                    .border_color(pal.border)
                                    .text_size(px(12.5))
                                    .text_color(pal.text_primary)
                                    .whitespace_normal()
                                    .child(kept_draft.unwrap_or_else(|| {
                                        "No unsaved text is kept for this tab.".to_owned()
                                    })),
                            )
                            .child(
                                Button::new("copy-unavailable-draft")
                                    .label("Copy text")
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_unavailable_draft(cx);
                                    })),
                            ),
                    )
                    .into_any_element();
            }
            return div()
                .debug_selector(|| "inspector-pane".to_owned())
                .w_full()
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
                        .child(format!(
                            "Select a ticket or press {} to jump by key.",
                            shortcut_label("secondary-k")
                        )),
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
            .map(|a| user_avatar_bg(&a.display_name, pal.dark))
            .unwrap_or(pal.border);
        let reporter_name = issue
            .reporter
            .as_ref()
            .map(|r| r.display_name.as_str())
            .unwrap_or("Unknown");
        let proj_name = self.project_display_name(&issue.project_key);
        let browse_url = issue.browser_url(&self.site_base_url());
        let transition_prompt = self.render_transition_prompt(&browse_url, pal, cx);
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
                                if !this.writes_offline() {
                                    this.trigger_transition(tr_c.clone(), window, cx);
                                }
                            }))
                            .when(is_offline, |el| offline_disabled(el, "tr-drop-offline"))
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
                let note = match &self.priority_choices {
                    PriorityChoices::Loading => Some(("Reading priorities…".to_owned(), false)),
                    PriorityChoices::Loaded(names) if names.is_empty() => Some((
                        "Jira offers no priorities for this issue.".to_owned(),
                        false,
                    )),
                    PriorityChoices::Loaded(_) => None,
                    PriorityChoices::NotEditable => Some((
                        "Priority is not on this issue's edit screen, so it cannot be changed."
                            .to_owned(),
                        false,
                    )),
                    PriorityChoices::Failed(error) => {
                        Some((format!("Priorities could not be read. {error}"), true))
                    }
                };
                if let Some((text, failed)) = note {
                    row = row.child(
                        div()
                            .debug_selector(|| "prio-drop-unavailable".to_owned())
                            .text_size(px(12.0))
                            .text_color(if failed { pal.danger } else { pal.text_muted })
                            .child(text),
                    );
                }
                let names: &[String] = match &self.priority_choices {
                    PriorityChoices::Loaded(names) => names,
                    _ => &[],
                };
                for p in names {
                    let p_owned = p.clone();
                    let baseline = issue.clone();
                    let selector = format!("prio-drop-{p}");
                    row = row.child(
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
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
                            .child(priority_icon(p, 13.0, pal.dark))
                            .child(p.clone()),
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
                    )
                    .child(
                        div()
                            .w(px(180.0))
                            .child(Input::new(&self.assignee_query_input).small()),
                    );
                if let Some(error) = &self.assignee_error {
                    row = row.child(
                        div()
                            .debug_selector(|| "assignee-error".to_owned())
                            .text_size(px(12.0))
                            .text_color(pal.danger)
                            .child(format!("People could not be searched. {error}")),
                    );
                }
                for u in &self.assignee_results {
                    let uid = u.account_id.clone();
                    let baseline = issue.clone();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("assign-drop-{}", u.account_id)))
                            .debug_selector({
                                let selector = format!("assign-drop-{}", u.account_id);
                                move || selector
                            })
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
                                    .bg(user_avatar_bg(&u.display_name, pal.dark))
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
                    .debug_selector(|| "edit-labels-btn".to_owned())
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
                    .on_click(cx.listener(|this, _, window, cx| {
                        if !this.writes_offline() {
                            this.toggle_labels_editor(window, cx);
                        }
                    }))
                    .when(is_offline, |el| offline_disabled(el, "edit-labels-offline")),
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
                                .font_family(mono.clone())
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
                let sending = self.writes_in_flight.contains(&issue.key);
                let mut col = div().flex().flex_col().gap_3();
                for (selector, text, warn) in comment_notes(bundle) {
                    col = col.child(activity_note(selector, text, warn, pal));
                }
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
                                                    .bg(user_avatar_bg(
                                                        &c.author.display_name,
                                                        pal.dark,
                                                    ))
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
                            .child(render_adf_value(Some(&c.body_adf), pal, &mono)),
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
                        .child(
                            // The text area handles Ctrl/Cmd+Enter itself as a new line and
                            // stops it there, so it is taken here first and submits instead.
                            div()
                                .w_full()
                                .capture_action(cx.listener(
                                    |this, enter: &InputEnter, window, cx| {
                                        if enter.secondary {
                                            cx.stop_propagation();
                                            this.submit_comment(window, cx);
                                        }
                                    },
                                ))
                                .child(Textarea::new(&self.comment_input)),
                        )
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
                                        .child("Kept while this tab is open, until you submit"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .children(kbd_caps("secondary-enter", pal, &mono))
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
                                                .flex()
                                                .items_center()
                                                // While a write to this issue is in flight the
                                                // button is shown disabled and clicks are ignored.
                                                .when(sending, |el| {
                                                    el.debug_selector(|| {
                                                        "comment-sending".to_owned()
                                                    })
                                                    .opacity(0.5)
                                                    .child("Sending…")
                                                })
                                                .when(!sending && is_offline, |el| {
                                                    offline_disabled(
                                                        el.child("Comment"),
                                                        "comment-offline",
                                                    )
                                                })
                                                .when(!sending && !is_offline, |el| {
                                                    el.cursor_pointer().child("Comment").on_click(
                                                        cx.listener(|this, _, window, cx| {
                                                            this.submit_comment(window, cx);
                                                        }),
                                                    )
                                                }),
                                        ),
                                ),
                        ),
                );
                col.into_any_element()
            }
            ActivityTab::History => {
                let mut col = div().flex().flex_col().gap_2();
                if let Some(note) = history_note(bundle) {
                    col = col.child(activity_note("history-incomplete", note, true, pal));
                }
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
            .track_focus(&self.inspector_focus_handle)
            .debug_selector(|| "inspector-pane".to_owned())
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .bg(pal.bg_inspector)
            .child(tab_strip)
            .when(active_unavailable, |el| el.child(unavailable_banner(pal)))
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
                                                pal.dark,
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
                                                    .font_family(mono.clone())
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
                                                    .debug_selector(|| "insp-copy-link".to_owned())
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
                                                    .debug_selector(|| "insp-open-jira".to_owned())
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
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.open_link(browse_url.clone(), cx);
                                                        },
                                                    )),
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
                                                if !this.writes_offline() {
                                                    this.save_active_edits(false, window, cx);
                                                }
                                            }))
                                            .when(is_offline, |el| {
                                                offline_disabled(el, "save-summary-inline-offline")
                                            }),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .id("summary-heading")
                                    .debug_selector(|| "summary-heading".to_owned())
                                    .cursor_pointer()
                                    .text_size(px(21.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_strong)
                                    .child(issue.summary.clone())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if !this.writes_offline() {
                                            this.start_summary_edit(window, cx);
                                        }
                                    }))
                                    .when(is_offline, |el| {
                                        offline_disabled(el, "summary-heading-offline")
                                    })
                                    .into_any_element()
                            }),
                    )
                    // Conflict banner if concurrent server change detected (ADR-008)
                    .when_some(self.conflict_state.clone(), |el, conflict| {
                        let key_reload = conflict.baseline.key.clone();
                        el.child(
                            div()
                                .debug_selector(|| "conflict-banner".to_owned())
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
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.reload_server_state(
                                                            key_reload.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new("conflict-overwrite")
                                                .danger()
                                                .small()
                                                .label("Overwrite Server")
                                                .disabled(is_offline)
                                                .when(is_offline, |b| {
                                                    b.tooltip(OFFLINE_WRITES_REASON)
                                                })
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.submit_issue_patch(
                                                            conflict.baseline.clone(),
                                                            conflict.patch.clone(),
                                                            true,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                ),
                        )
                    })
                    .when(is_offline, |el| {
                        el.child(
                            div()
                                .id("offline-writes-note")
                                .debug_selector(|| "offline-writes-note".to_owned())
                                .role(gpui::Role::Note)
                                .aria_label("Offline")
                                .aria_description(OFFLINE_WRITES_REASON)
                                .px_3()
                                .py_2()
                                .rounded(px(8.0))
                                .bg(pal.warning_bg)
                                .border_1()
                                .border_color(pal.warning_border)
                                .text_size(px(12.0))
                                .text_color(pal.warning_text)
                                .child(OFFLINE_WRITES_REASON),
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
                                    .when(is_offline, |el| {
                                        offline_disabled(el, "card-status-offline")
                                    })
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
                                    .debug_selector(|| "card-priority".to_owned())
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
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if is_offline {
                                            return;
                                        }
                                        if this.open_dropdown == ActiveDropdown::Priority {
                                            this.open_dropdown = ActiveDropdown::None;
                                            cx.notify();
                                        } else {
                                            this.open_priority_picker(window, cx);
                                        }
                                    }))
                                    .when(is_offline, |el| {
                                        offline_disabled(el, "card-priority-offline")
                                    })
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
                                            .child(priority_icon(prio_name, 14.0, pal.dark))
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
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if is_offline {
                                            return;
                                        }
                                        if this.open_dropdown == ActiveDropdown::Assignee {
                                            this.open_dropdown = ActiveDropdown::None;
                                            this.cancel_assignee_search();
                                            cx.notify();
                                        } else {
                                            this.open_assignee_picker(window, cx);
                                        }
                                    }))
                                    .when(is_offline, |el| {
                                        offline_disabled(el, "card-assignee-offline")
                                    })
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
                    .when_some(transition_prompt, |el, prompt| el.child(prompt))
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
                                            if !this.writes_offline() {
                                                this.save_active_edits(false, window, cx);
                                            }
                                        }))
                                        .when(is_offline, |el| {
                                            offline_disabled(el, "save-labels-btn-offline")
                                        }),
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
                                            .debug_selector(|| "toggle-desc-edit".to_owned())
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
                                            // A note starts empty (see `description_editor_text`),
                                            // so previewing and returning keeps what was typed.
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.writes_offline()
                                                    && !this.editing_description
                                                {
                                                    return;
                                                }
                                                this.toggle_description_editor(window, cx);
                                            }))
                                            .when(is_offline && !self.editing_description, |el| {
                                                offline_disabled(el, "toggle-desc-edit-offline")
                                            }),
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
                                            .child(format!(
                                                "Save ({})",
                                                shortcut_label("secondary-s")
                                            ))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                if !this.writes_offline() {
                                                    this.save_active_edits(false, window, cx);
                                                }
                                            }))
                                            .when(is_offline, |el| {
                                                offline_disabled(el, "save-desc-btn-offline")
                                            }),
                                    )
                                    .into_any_element()
                            } else {
                                render_adf_value(issue.description_adf.as_ref(), pal, &mono)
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
                                                    .bg(
                                                        if self.activity_tab
                                                            == ActivityTab::Comments
                                                        {
                                                            pal.bg_selected
                                                        } else {
                                                            pal.bg_inspector
                                                        },
                                                    )
                                                    .text_color(
                                                        if self.activity_tab
                                                            == ActivityTab::Comments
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
                                                    .bg(
                                                        if self.activity_tab == ActivityTab::History
                                                        {
                                                            pal.bg_selected
                                                        } else {
                                                            pal.bg_inspector
                                                        },
                                                    )
                                                    .text_color(
                                                        if self.activity_tab == ActivityTab::History
                                                        {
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

    /// The prompt for the chosen transition's required fields: a choice of allowed values or a
    /// text input per field. A transition needing fields the prompt cannot set shows why and
    /// offers Open in Jira instead of Confirm.
    fn render_transition_prompt(
        &self,
        browse_url: &Result<String, JiraError>,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self.pending_transition.as_ref()?;
        let button = |id: &'static str| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .text_size(px(12.0))
        };
        let cancel = button("cancel-tr-btn")
            .text_color(pal.text_muted)
            .child("Cancel")
            .on_click(cx.listener(|this, _, _, cx| {
                this.pending_transition = None;
                cx.notify();
            }));

        let mut panel = div()
            .p_3()
            .rounded(px(8.0))
            .bg(pal.bg_raised)
            .border_1()
            .border_color(pal.accent)
            .flex()
            .flex_col()
            .gap_2();

        if !prompt.blocked.is_empty() {
            let link = browse_url.clone();
            let open_jira = button("tr-open-jira")
                .border_1()
                .border_color(pal.border_control)
                .text_color(pal.text_secondary)
                .child("Open in Jira ↗")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_link(link.clone(), cx);
                }));
            panel = panel
                .child(
                    div()
                        .debug_selector(|| "tr-blocked".to_owned())
                        .text_size(px(12.0))
                        .text_color(pal.warning_text)
                        .child(blocked_message(&prompt.transition.name, &prompt.blocked)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(open_jira)
                        .child(cancel),
                );
            return Some(panel.into_any_element());
        }

        panel = panel.child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_strong)
                .child(format!("Transition '{}' requires:", prompt.transition.name)),
        );
        for field in &prompt.fields {
            let key = field.key.clone();
            let mut row = div()
                .debug_selector(move || format!("tr-field-{key}"))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(pal.text_secondary)
                        .child(format!("{} *", field.name)),
                );
            match &field.input {
                FieldInput::Choice { options, .. } => {
                    let chosen = prompt.choices.get(&field.key);
                    let mut choices = div().flex().flex_row().flex_wrap().gap_2();
                    for option in options {
                        let active = chosen == Some(&option.id);
                        let selector = format!("tr-opt-{}-{}", field.key, option.id);
                        let (key, id) = (field.key.clone(), option.id.clone());
                        choices = choices.child(
                            div()
                                .id(SharedString::from(selector.clone()))
                                .debug_selector(move || selector.clone())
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
                                .child(option.name.clone())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(p) = this.pending_transition.as_mut() {
                                        p.choices.insert(key.clone(), id.clone());
                                        cx.notify();
                                    }
                                })),
                        );
                    }
                    row = row.child(choices);
                }
                FieldInput::Text => {
                    if let Some(input) = prompt.text_inputs.get(&field.key) {
                        let key = field.key.clone();
                        row = row.child(
                            div()
                                .debug_selector(move || format!("tr-text-{key}"))
                                .child(Input::new(input).small()),
                        );
                    }
                }
            }
            panel = panel.child(row);
        }
        if let Some(error) = &prompt.error {
            panel = panel.child(
                div()
                    .text_size(px(12.0))
                    .text_color(pal.danger)
                    .child(error.clone()),
            );
        }
        let confirm = button("confirm-tr-btn")
            .px(px(12.0))
            .bg(pal.accent)
            .text_color(pal.accent_on)
            .font_weight(FontWeight::SEMIBOLD)
            .child("Confirm Transition")
            .on_click(cx.listener(|this, _, window, cx| {
                if !this.writes_offline() {
                    this.confirm_pending_transition(window, cx);
                }
            }))
            .when(self.writes_offline(), |el| {
                offline_disabled(el, "confirm-tr-offline")
            });
        panel = panel.child(div().flex().flex_row().gap_2().child(confirm).child(cancel));
        Some(panel.into_any_element())
    }

    // -------------------------------------------------------------------------
    // Screen 2: Quick Lookup Overlay (§2.2)
    // -------------------------------------------------------------------------

    fn render_quick_lookup_overlay(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mono = mono_font(cx);
        let dark = pal.dark;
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
        if let Some(error) = &self.quick_lookup_error {
            list = list.child(
                div()
                    .debug_selector(|| "quick-lookup-error".to_owned())
                    .px_2()
                    .py_1()
                    .text_size(px(12.5))
                    .text_color(pal.danger)
                    .child(format!("Lookup failed. {error}")),
            );
        }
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
                    .debug_selector(|| format!("ql-hit-{}", issue.key))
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
                        this.close_overlay(window, cx);
                        this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                    }))
                    .child(
                        div()
                            .w(px(78.0))
                            .font_family(mono.clone())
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
                            this.close_overlay(window, cx);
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
                        this.run_content_search(q, false, window, cx);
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
                    .children(kbd_caps("secondary-shift-f", pal, &mono)),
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
                        .debug_selector(|| format!("ql-proj-{}", proj.key))
                        .h(px(40.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_overlay(window, cx);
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
            // Modal: clicks and scrolls must not reach the workspace behind the backdrop.
            .occlude()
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
                                    .font_family(mono.clone())
                                    .child(Input::new(&self.quick_lookup_input)),
                            )
                            .child(kbd_cap("Esc", pal, &mono)),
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
                                            .child(kbd_cap("↑", pal, &mono))
                                            .child(kbd_cap("↓", pal, &mono))
                                            .child("navigate"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap_1()
                                            .child(kbd_cap("Enter", pal, &mono))
                                            .child("open in tab"),
                                    ),
                            )
                            .child(if self.search_pending {
                                div()
                                    .debug_selector(|| "ql-searching".to_owned())
                                    .child("Searching…")
                            } else {
                                div().child(freshness)
                            }),
                    ),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Screen 3: Content Search Overlay (§2.3)
    // -------------------------------------------------------------------------

    fn render_content_search_overlay(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mono = mono_font(cx);
        let dark = pal.dark;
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
        } else if self.live_search_error.is_some() {
            "Live search failed".to_owned()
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
                                        .font_family(mono.clone())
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
                                    .font_family(mono.clone())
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
                                        this.close_overlay(window, cx);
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
                                        this.close_overlay(window, cx);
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
                                    .font_family(mono.clone())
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
                        .font_family(mono.clone())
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

            if let Some(msg) = &self.live_search_error {
                live_col = live_col.child(
                    div()
                        .debug_selector(|| "cs-live-error".to_owned())
                        .text_size(px(13.0))
                        .text_color(pal.danger)
                        .child(msg.clone()),
                );
            }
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
                            this.close_overlay(window, cx);
                            this.open_issue_in_tab(k.clone(), Some(s.clone()), window, cx);
                        }))
                        .child(
                            div()
                                .w(px(74.0))
                                .font_family(mono.clone())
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
            // Modal: clicks and scrolls must not reach the workspace behind the backdrop.
            .occlude()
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
                                                this.run_content_search(q, false, window, cx);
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
                                                this.run_content_search(q, false, window, cx);
                                            })),
                                    ),
                            )
                            .child(kbd_cap("Esc", pal, &mono)),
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
                                    this.run_content_search(q, false, window, cx);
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
                                    this.run_content_search(q, false, window, cx);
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
                                    this.run_content_search(q, false, window, cx);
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
                                        this.run_content_search(q, false, window, cx);
                                    }),
                                ))
                            })
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_muted)
                                    .when(self.search_pending, |d| {
                                        d.debug_selector(|| "cs-searching".to_owned())
                                    })
                                    .child(if self.search_pending {
                                        "Searching…".to_owned()
                                    } else {
                                        summary_text
                                    }),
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
        let mono = mono_font(cx);
        let policy = self.settings_cache_policy;
        let is_offline = self.connection.as_ref().is_some_and(|c| c.offline);

        div()
            .absolute()
            .inset_0()
            // Modal: clicks and scrolls must not reach the workspace behind the backdrop.
            .occlude()
            .bg(pal.overlay_backdrop)
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .debug_selector(|| "settings-dialog".to_owned())
                    .w(px(580.0))
                    // Never taller than the window: the sections scroll between the title and
                    // the sign-out row.
                    .max_h(gpui::relative(0.92))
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
                                    .debug_selector(|| "close-settings".to_owned())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_overlay(window, cx);
                                        cx.notify();
                                    }))
                                    .child(kbd_cap("Esc", pal, &mono)),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-body")
                            .debug_selector(|| "settings-body".to_owned())
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .child(caption_label("JIRA CLOUD CONNECTION (PERSONAL API TOKEN)", pal))
                            .child(
                                div()
                                    .id("settings-help-link")
                                    .debug_selector(|| "settings-help-link".to_owned())
                                    .cursor_pointer()
                                    .pb(px(4.0))
                                    .text_size(px(12.0))
                                    .text_color(pal.accent)
                                    .underline()
                                    .child("How to connect")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_help(window, cx);
                                    })),
                            ),
                    )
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
                                    .debug_selector(|| "connect-jira-btn".to_owned())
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
                                    .child("Connect")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.connect_jira_from_settings(window, cx);
                                    })),
                            )
                            .child(self.render_verify_button(pal, cx))
                            .child(
                                div()
                                    .id("switch-demo-btn")
                                    .debug_selector(|| "switch-demo-btn".to_owned())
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
                                        this.switch_to_demo(window, cx);
                                    })),
                            ),
                    )
                    .children(self.render_verify_result(pal))
                    .child(caption_label("APPEARANCE & OFFLINE", pal))
                    // Wraps, so every chip stays inside the dialog whatever its label's width.
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div().debug_selector(|| "set-theme-toggle".to_owned()).child(
                                    filter_chip(
                                        "set-theme-toggle",
                                        if pal.dark {
                                            "Theme: Dark (switch to Light)"
                                        } else {
                                            "Theme: Light (switch to Dark)"
                                        },
                                        self.theme_preference != ThemePreference::System,
                                        pal,
                                        cx.listener(|this, _, window, cx| {
                                            let next = if cx.theme().is_dark() {
                                                ThemePreference::Light
                                            } else {
                                                ThemePreference::Dark
                                            };
                                            this.set_theme_preference(next, window, cx);
                                        }),
                                    ),
                                ),
                            )
                            .child(
                                div().debug_selector(|| "set-theme-system".to_owned()).child(
                                    filter_chip(
                                        "set-theme-system",
                                        if self.theme_preference == ThemePreference::System {
                                            "Follow system appearance: On"
                                        } else {
                                            "Follow system appearance: Off"
                                        },
                                        self.theme_preference == ThemePreference::System,
                                        pal,
                                        cx.listener(|this, _, window, cx| {
                                            this.set_theme_preference(
                                                ThemePreference::System,
                                                window,
                                                cx,
                                            );
                                        }),
                                    ),
                                ),
                            )
                            .child(
                                div().debug_selector(|| "set-offline-toggle".to_owned()).child(
                                    filter_chip(
                                        "set-offline-toggle",
                                        if is_offline {
                                            "Network: Offline (go Online)"
                                        } else {
                                            "Network: Online (simulate Offline)"
                                        },
                                        is_offline,
                                        pal,
                                        cx.listener(move |this, _, window, cx| {
                                            this.set_network_offline(!is_offline, window, cx);
                                        }),
                                    ),
                                ),
                            ),
                    )
                    .child(caption_label("LAYOUT", pal))
                    .child(self.render_layout_settings(pal, cx))
                    .child(caption_label("NOTIFICATIONS", pal))
                    .child(self.render_notification_settings(pal, cx))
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
                    ))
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
                                    .debug_selector(|| "purge-signout".to_owned())
                                    .danger()
                                    .small()
                                    .label("Sign Out & Purge Local Data")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.on_sign_out(&SignOut, window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The Settings › Notifications options, each applied and stored as soon as it is clicked:
    /// desktop alerts, what they are for and what they show, pausing, and how often to check.
    fn render_notification_settings(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let settings = self.notification_settings;
        let row = |label: &'static str| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(150.0))
                        .text_size(px(12.0))
                        .text_color(pal.text_secondary)
                        .child(label),
                )
        };
        let chip = |selector: &'static str,
                    label: &str,
                    active: bool,
                    edit: fn(&mut NotificationSettings),
                    cx: &mut Context<Self>| {
            div()
                .debug_selector(move || selector.to_owned())
                .child(filter_chip(
                    selector,
                    label,
                    active,
                    pal,
                    cx.listener(move |this, _, window, cx| {
                        this.update_notification_settings(edit, window, cx);
                    }),
                ))
        };

        let desktop = if self.desktop_alerts_available {
            row("Desktop notifications")
                .child(chip(
                    "set-desktop-alerts-on",
                    "On",
                    settings.desktop_alerts_on(),
                    |s| s.desktop_alerts = Some(true),
                    cx,
                ))
                .child(chip(
                    "set-desktop-alerts-off",
                    "Off",
                    !settings.desktop_alerts_on(),
                    |s| s.desktop_alerts = Some(false),
                    cx,
                ))
        } else {
            row("Desktop notifications").child(
                div()
                    .debug_selector(|| "desktop-alerts-unavailable".to_owned())
                    .text_size(px(12.0))
                    .text_color(pal.text_muted)
                    .child("Not available: on macOS, Rusty Jira must be run from its app bundle."),
            )
        };

        let kinds = settings.alert_kinds;
        let about = row("Notify me about")
            .child(chip(
                "toggle-alert-assigned",
                "Assigned",
                kinds.assigned,
                |s| s.alert_kinds.assigned = !s.alert_kinds.assigned,
                cx,
            ))
            .child(chip(
                "toggle-alert-mentioned",
                "Mentions",
                kinds.mentioned,
                |s| s.alert_kinds.mentioned = !s.alert_kinds.mentioned,
                cx,
            ))
            .child(chip(
                "toggle-alert-commented",
                "Comments",
                kinds.commented,
                |s| s.alert_kinds.commented = !s.alert_kinds.commented,
                cx,
            ))
            .child(chip(
                "toggle-alert-status",
                "Status changes",
                kinds.status_changed,
                |s| s.alert_kinds.status_changed = !s.alert_kinds.status_changed,
                cx,
            ))
            .child(chip(
                "toggle-alert-updated",
                "Other updates",
                kinds.updated,
                |s| s.alert_kinds.updated = !s.alert_kinds.updated,
                cx,
            ));

        let content = settings.alert_content;
        let show = row("Show in notifications")
            .child(chip(
                "set-alert-content-key-only",
                "Issue key only",
                content == AlertContent::KeyOnly,
                |s| s.alert_content = AlertContent::KeyOnly,
                cx,
            ))
            .child(chip(
                "set-alert-content-summary",
                "Key and summary",
                content == AlertContent::KeyAndSummary,
                |s| s.alert_content = AlertContent::KeyAndSummary,
                cx,
            ))
            .child(chip(
                "set-alert-content-actor",
                "Key, summary and who",
                content == AlertContent::KeySummaryAndActor,
                |s| s.alert_content = AlertContent::KeySummaryAndActor,
                cx,
            ));

        let pause = settings.pause;
        let paused = pause.is_paused(Utc::now());
        let mut pausing = row("Pause notifications")
            .child(chip(
                "set-pause-off",
                "Off",
                !paused,
                |s| s.pause = NotificationPause::Off,
                cx,
            ))
            .child(chip(
                "set-pause-hour",
                "For 1 hour",
                false,
                |s| {
                    s.pause = NotificationPause::Until(Utc::now() + chrono::Duration::hours(1));
                },
                cx,
            ))
            .child(chip(
                "set-pause-morning",
                "Until 08:00",
                false,
                |s| s.pause = NotificationPause::Until(next_morning(chrono::Local::now())),
                cx,
            ))
            .child(chip(
                "set-pause-resumed",
                "Until resumed",
                pause == NotificationPause::UntilResumed,
                |s| s.pause = NotificationPause::UntilResumed,
                cx,
            ));
        if let Some(until) = pause_label(pause, Utc::now()) {
            pausing = pausing.child(
                div()
                    .text_size(px(12.0))
                    .text_color(pal.warning_text)
                    .child(until),
            );
        }

        let current = settings.check_interval().as_secs();
        let mut every = row("Check every");
        for (secs, label) in [(30, "30 s"), (60, "1 min"), (120, "2 min"), (300, "5 min")] {
            let selector: &'static str = match secs {
                30 => "set-check-interval-30",
                60 => "set-check-interval-60",
                120 => "set-check-interval-120",
                _ => "set-check-interval-300",
            };
            every = every.child(div().debug_selector(move || selector.to_owned()).child(
                filter_chip(
                    selector,
                    label,
                    u64::from(secs) == current,
                    pal,
                    cx.listener(move |this, _, window, cx| {
                        this.update_notification_settings(
                            |s| s.check_interval_secs = secs,
                            window,
                            cx,
                        );
                    }),
                ),
            ));
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(desktop)
            .child(about)
            .child(show)
            .child(pausing)
            .child(every)
            .into_any_element()
    }

    /// The bar asking, once, whether to show desktop alerts. It is not a dialog: the
    /// workspace stays usable, and leaving it unanswered leaves them off.
    fn render_desktop_alert_prompt(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.desktop_alert_prompt {
            return None;
        }
        Some(
            div()
                .debug_selector(|| "desktop-alert-prompt".to_owned())
                .w_full()
                .flex_none()
                .px_3()
                .py(px(6.0))
                .bg(pal.info_bg)
                .border_b_1()
                .border_color(pal.border)
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.5))
                        .text_color(pal.info_text)
                        .child("Show desktop notifications for issues you're involved in?"),
                )
                .child(
                    Button::new("desktop-alert-prompt-turn-on")
                        .debug_selector(|| "desktop-alert-prompt-turn-on".to_owned())
                        .small()
                        .primary()
                        .label("Turn on")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.answer_desktop_alert_prompt(true, window, cx);
                        })),
                )
                .child(
                    Button::new("desktop-alert-prompt-not-now")
                        .debug_selector(|| "desktop-alert-prompt-not-now".to_owned())
                        .small()
                        .label("Not now")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.answer_desktop_alert_prompt(false, window, cx);
                        })),
                )
                .child(
                    Button::new("desktop-alert-prompt-close")
                        .debug_selector(|| "desktop-alert-prompt-close".to_owned())
                        .small()
                        .ghost()
                        .label("×")
                        .tooltip("Close: desktop notifications stay off")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.answer_desktop_alert_prompt(false, window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// The notifications panel: what others changed on the user's issues, newest first, with
    /// the unread marked by a dot and a word as well as colour.
    fn render_notifications_overlay(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mono = mono_font(cx);
        let now = Utc::now();
        let shown = self.visible_notifications();

        let mut filters = div().flex().flex_row().flex_wrap().gap(px(6.0)).child(
            div()
                .debug_selector(|| "notifications-filter-all".to_owned())
                .child(filter_chip(
                    "notifications-filter-all",
                    "All",
                    self.notification_filter.is_none(),
                    pal,
                    cx.listener(|this, _, _, cx| {
                        this.notification_filter = None;
                        this.notification_selected = 0;
                        cx.notify();
                    }),
                )),
        );
        for kind in NotificationKind::ALL {
            if !self.notifications.iter().any(|n| n.kinds.contains(&kind)) {
                continue;
            }
            let selector = format!("notifications-filter-{kind:?}");
            let selected = self.notification_filter == Some(kind);
            filters = filters.child(
                div()
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .child(filter_chip(
                        SharedString::from(selector),
                        kind.label(),
                        selected,
                        pal,
                        cx.listener(move |this, _, _, cx| {
                            this.notification_filter = Some(kind);
                            this.notification_selected = 0;
                            cx.notify();
                        }),
                    )),
            );
        }

        let mut list = div()
            .id("notifications-list")
            .max_h(px(440.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0));
        if shown.is_empty() {
            list = list.child(
                div()
                    .debug_selector(|| "notifications-empty".to_owned())
                    .p_3()
                    .text_size(px(12.5))
                    .text_color(pal.text_muted)
                    .child(
                        "No notifications. Changes others make to issues you are assigned to, \
                         reported or watch show here.",
                    ),
            );
        }
        for (idx, n) in shown.iter().enumerate() {
            let key = n.issue_key.clone();
            let summary = n.summary.clone();
            let row_id = format!("notification-{}", n.issue_key);
            let kinds: Vec<&str> = n.kinds.iter().map(|k| k.label()).collect();
            let mut meta = vec![kinds.join(" · ")];
            if let Some(detail) = &n.detail {
                meta.push(detail.clone());
            }
            if let Some(actor) = &n.actor_name {
                meta.push(format!("by {actor}"));
            }
            meta.push(format_relative_age(n.changed_at, now));
            let marker = n.is_unread().then(|| {
                let marker_id = format!("notification-unread-{}", n.issue_key);
                div()
                    .debug_selector(move || marker_id.clone())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.accent)
                    .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(pal.accent))
                    .child(if n.updated_since_read {
                        "Updated"
                    } else {
                        "New"
                    })
            });
            list = list.child(
                div()
                    .id(SharedString::from(row_id.clone()))
                    .debug_selector(move || row_id.clone())
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .bg(if idx == self.notification_selected {
                        pal.bg_selected
                    } else {
                        pal.bg_input
                    })
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_notification(key.clone(), summary.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_size(px(12.5))
                                    .text_color(pal.accent)
                                    .child(n.issue_key.as_str().to_owned()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .text_color(if n.is_unread() {
                                        pal.text_strong
                                    } else {
                                        pal.text_secondary
                                    })
                                    .when(n.is_unread(), |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(n.summary.clone()),
                            )
                            .children(marker),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .child(meta.join(" · ")),
                    ),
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
            .pt(px(80.0))
            .child(
                div()
                    .id("notifications-dialog")
                    .debug_selector(|| "notifications-dialog".to_owned())
                    .key_context("Notifications")
                    .track_focus(&self.notifications_focus)
                    .w(px(600.0))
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
                                    .child("Notifications"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("notifications-mark-all")
                                            .debug_selector(|| "notifications-mark-all".to_owned())
                                            .small()
                                            .label("Mark all as read")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.on_mark_all_notifications_read(
                                                    &MarkAllNotificationsRead,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(kbd_cap("Esc", pal, &mono)),
                            ),
                    )
                    .children(
                        pause_label(self.notification_settings.pause, now).map(|until| {
                            div()
                                .debug_selector(|| "notifications-paused".to_owned())
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .text_size(px(12.0))
                                .text_color(pal.warning_text)
                                .child(format!("{until}. No checks or desktop notifications."))
                                .child(
                                    Button::new("notifications-resume")
                                        .debug_selector(|| "notifications-resume".to_owned())
                                        .small()
                                        .label("Resume")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.update_notification_settings(
                                                |s| s.pause = NotificationPause::Off,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                        }),
                    )
                    .children(self.notification_status.clone().map(|status| {
                        div()
                            .debug_selector(|| "notifications-status".to_owned())
                            .text_size(px(12.0))
                            .text_color(pal.warning_text)
                            .child(status)
                    }))
                    .child(filters)
                    .child(list),
            )
            .into_any_element()
    }

    /// The Settings › Layout options, each applied and stored as soon as it is clicked.
    fn render_layout_settings(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let layout = self.layout;
        let per_screen = layout.sidebar_width == SidebarWidth::PerScreen;
        let chip = |selector: &'static str, chip: AnyElement| {
            div()
                .debug_selector(move || selector.to_owned())
                .child(chip)
        };
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(chip(
                "set-sidebar-per-screen",
                filter_chip(
                    "set-sidebar-per-screen",
                    if per_screen {
                        "Sidebar width: Per screen"
                    } else {
                        "Sidebar width: Same on every screen"
                    },
                    per_screen,
                    pal,
                    cx.listener(move |this, _, window, cx| {
                        let next = if per_screen {
                            SidebarWidth::SameOnEveryScreen
                        } else {
                            SidebarWidth::PerScreen
                        };
                        this.set_sidebar_width_setting(next, window, cx);
                    }),
                ),
            ))
            .child(chip(
                "set-remember-widths",
                filter_chip(
                    "set-remember-widths",
                    if layout.remember_pane_widths {
                        "Remember pane widths between sessions: On"
                    } else {
                        "Remember pane widths between sessions: Off"
                    },
                    layout.remember_pane_widths,
                    pal,
                    cx.listener(move |this, _, window, cx| {
                        this.set_remember_pane_widths(!layout.remember_pane_widths, window, cx);
                    }),
                ),
            ))
            .child(chip(
                "set-collapse-panes",
                filter_chip(
                    "set-collapse-panes",
                    if layout.collapse_past_minimum {
                        "Collapse panes dragged past their minimum: On"
                    } else {
                        "Collapse panes dragged past their minimum: Off"
                    },
                    layout.collapse_past_minimum,
                    pal,
                    cx.listener(move |this, _, window, cx| {
                        this.set_collapse_past_minimum(!layout.collapse_past_minimum, window, cx);
                    }),
                ),
            ))
            .into_any_element()
    }

    /// Verify, beside Connect: checks the form without connecting. While a check runs it reads
    /// `Verifying…` and ignores clicks.
    fn render_verify_button(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let button = div()
            .h(px(30.0))
            .px(px(12.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(pal.border_control)
            .text_size(px(12.0))
            .flex()
            .items_center();
        if self.verify == VerifyState::Running {
            return button
                .id("verify-jira-btn-running")
                .debug_selector(|| "verify-jira-btn-running".to_owned())
                .text_color(pal.text_muted)
                .child("Verifying…")
                .into_any_element();
        }
        button
            .id("verify-jira-btn")
            .debug_selector(|| "verify-jira-btn".to_owned())
            .text_color(pal.text_secondary)
            .cursor_pointer()
            .child("Verify")
            .on_click(cx.listener(|this, _, window, cx| {
                this.verify_connection(window, cx);
            }))
            .into_any_element()
    }

    /// What Verify found: who signed in, how many projects they see, each checked permission with
    /// a tick or cross and its state in words, and what that adds up to. Nothing while idle.
    fn render_verify_result(&self, pal: &Palette) -> Option<AnyElement> {
        use crate::verify::{PERMISSION_SCOPE_NOTE, Readiness};
        let VerifyState::Done(outcome) = &self.verify else {
            return None;
        };
        let panel = div()
            .p_3()
            .rounded(px(8.0))
            .bg(pal.bg_raised)
            .border_1()
            .border_color(pal.border_control)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(12.0));
        let line = |selector: &'static str, icon: StrokeIcon, colour, text: String| {
            div()
                .debug_selector(move || selector.to_owned())
                .flex()
                .flex_row()
                .items_start()
                .gap(px(6.0))
                .child(div().pt(px(1.0)).child(stroke_icon(icon, 14.0, colour)))
                .child(div().flex_1().min_w_0().text_color(colour).child(text))
        };
        let panel = match outcome {
            VerifyOutcome::Failed(message) => panel.child(line(
                "verify-error",
                StrokeIcon::Cross,
                pal.danger,
                message.clone(),
            )),
            VerifyOutcome::Checked {
                signed_in_as,
                projects,
                permissions,
                readiness,
                summary,
            } => {
                let (summary_icon, summary_colour) = match readiness {
                    Readiness::Ready => (StrokeIcon::Check, pal.success_text),
                    Readiness::Limited | Readiness::Unknown => {
                        (StrokeIcon::Warning, pal.warning_text)
                    }
                    Readiness::Blocked => (StrokeIcon::Cross, pal.danger),
                };
                let rows = permissions.iter().map(|row| {
                    let key = row.permission.key();
                    let (icon, colour, state) = if row.granted {
                        (StrokeIcon::Check, pal.success_text, "granted")
                    } else {
                        (StrokeIcon::Cross, pal.danger, "missing")
                    };
                    div()
                        .debug_selector(move || format!("verify-perm-{key}"))
                        .w(px(250.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(stroke_icon(icon, 13.0, colour))
                        .child(
                            div()
                                .text_color(pal.text_secondary)
                                .child(row.permission.label()),
                        )
                        .child(div().text_color(colour).child(state))
                });
                panel
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .child(
                                div()
                                    .debug_selector(|| "verify-signed-in".to_owned())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_strong)
                                    .child(signed_in_as.clone()),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "verify-projects".to_owned())
                                    .text_color(pal.text_secondary)
                                    .child(projects.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_y(px(4.0))
                            .children(rows),
                    )
                    .child(line(
                        "verify-summary",
                        summary_icon,
                        summary_colour,
                        summary.clone(),
                    ))
                    .child(
                        div()
                            .debug_selector(|| "verify-scope-note".to_owned())
                            .text_size(px(11.5))
                            .text_color(pal.text_muted)
                            .child(PERMISSION_SCOPE_NOTE),
                    )
            }
        };
        Some(panel.into_any_element())
    }

    /// Help on connecting to Jira Cloud: a modal with the sections in [`HELP_SECTIONS`],
    /// scrolling when they do not fit. The one link opens in the browser only when clicked.
    fn render_help_overlay(&self, pal: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mono = mono_font(cx);
        let mut body = div()
            .id("help-scroll")
            .debug_selector(|| "help-scroll".to_owned())
            .track_scroll(&self.help_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pr_2()
            .flex()
            .flex_col()
            .gap_3();
        for (ix, section) in HELP_SECTIONS.iter().enumerate() {
            let mut block = div().flex().flex_col().gap(px(6.0)).child(
                div()
                    .debug_selector(move || format!("help-heading-{ix}"))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_strong)
                    .child(section.heading),
            );
            for line in section.lines {
                block = block.child(match *line {
                    HelpLine::Text(text) => div()
                        .text_size(px(12.5))
                        .text_color(pal.text_secondary)
                        .child(help_text(text))
                        .into_any_element(),
                    HelpLine::Link { label, url } => div()
                        .id("help-link-api-token")
                        .debug_selector(|| "help-link-api-token".to_owned())
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(pal.accent)
                        .underline()
                        .child(format!("{label} ({url})"))
                        .on_click(move |_, _, cx| cx.open_url(url))
                        .into_any_element(),
                });
            }
            body = body.child(block);
        }
        // Built from the key-binding table, so it always lists the keys that work.
        let shortcuts = crate::actions::shortcut_rows()
            .into_iter()
            .enumerate()
            .map(|(ix, row)| {
                div()
                    .debug_selector(move || format!("help-shortcut-{ix}"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(170.0))
                            .flex_shrink_0()
                            .font_family(mono.clone())
                            .text_size(px(12.0))
                            .text_color(pal.text_strong)
                            .child(row.keys),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(pal.text_secondary)
                            .child(row.description),
                    )
            });
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .debug_selector(|| "help-shortcuts".to_owned())
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_strong)
                        .child("Keyboard shortcuts"),
                )
                .children(shortcuts),
        );

        div()
            .absolute()
            .inset_0()
            // Modal: clicks and scrolls must not reach the workspace behind the backdrop.
            .occlude()
            .bg(pal.overlay_backdrop)
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(600.0))
                    .h(gpui::relative(0.85))
                    .max_h(px(720.0))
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
                                    .child("Help: Connecting to Jira Cloud"),
                            )
                            .child(
                                div()
                                    .id("close-help")
                                    .debug_selector(|| "close-help".to_owned())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_overlay(window, cx);
                                        cx.notify();
                                    }))
                                    .child(kbd_cap("Esc", pal, &mono)),
                            ),
                    )
                    .child(body),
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
            cx.listener(move |this, _, window, cx| this.choose_cache_policy(target, window, cx)),
        )
    }

    /// Saves the JQL typed in the query bar as a view named in the view-name field.
    ///
    /// The sidebar lists the view, and the name field is cleared, only once the service has
    /// stored it. A failed save is reported and leaves what was typed, so it can be retried.
    fn save_view_from_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.save_view_name_input.read(cx).value().trim().to_owned();
        let jql = self.jql_input.read(cx).value().trim().to_owned();
        if name.is_empty() || jql.is_empty() {
            return;
        }
        let session = self.session_generation;
        let svc = self.service.clone();
        #[cfg(test)]
        let save_fails = self.local_saves_fail;
        let h = self.run_tokio(async move {
            #[cfg(test)]
            if save_fails {
                return Err(JiraError::Storage(
                    "the cache database could not be written".into(),
                ));
            }
            svc.save_view(&name, &jql, None).await?;
            svc.list_saved_views().await
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = h.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_write();
                    return;
                }
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                match res {
                    Ok(views) => {
                        this.saved_views = views;
                        this.save_view_name_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.toast_banner = Some("Saved search view.".into());
                    }
                    Err(e) => this.record_error(format!(
                        "The view could not be saved. {}",
                        e.actionable_message()
                    )),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies the cache policy picked in Settings to the active site.
    ///
    /// Settings shows the policy, and the next connection uses it, only once the service has
    /// stored it. A failed save is reported and the control keeps the policy it showed before.
    fn choose_cache_policy(
        &mut self,
        target: CachePolicy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cfg = CacheConfig {
            policy: target,
            allow_offline_reads: self.settings_allow_offline,
            ..Default::default()
        };
        let session = self.session_generation;
        let svc = self.service.clone();
        #[cfg(test)]
        let save_fails = self.local_saves_fail;
        let h = self.run_tokio(async move {
            #[cfg(test)]
            if save_fails {
                return Err(JiraError::Storage(
                    "the cache database could not be written".into(),
                ));
            }
            svc.update_cache_config(cfg).await?;
            Ok::<_, JiraError>(svc.index_coverage().await.ok())
        });
        cx.spawn_in(window, async move |this, cx| {
            let joined = h.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.left_site_since(session) {
                    this.drop_stale_write();
                    return;
                }
                let Some(res) = this.task_output(joined) else {
                    return;
                };
                match res {
                    Ok(cov) => {
                        this.settings_cache_policy = target;
                        this.picked_cache_policy = Some(target);
                        this.coverage = cov;
                        this.toast_banner = Some(format!("Cache policy: {target:?}"));
                    }
                    Err(e) => this.record_error(format!(
                        "The cache policy could not be saved. {}",
                        e.actionable_message()
                    )),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A shortcut can open an overlay while the row menu has focus; the overlay replaces it.
        // Focus left on the closed menu would stop the workspace shortcuts, so it returns here.
        if self.overlay != ActiveOverlay::None
            && let Some(row_menu) = self.row_menu.take()
            && row_menu.menu.focus_handle(cx).is_focused(window)
        {
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.focus_handle, cx);
            });
        }
        if self.overlay != ActiveOverlay::None
            && let Some(project_menu) = self.project_menu.take()
            && project_menu.menu.focus_handle(cx).is_focused(window)
        {
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.focus_handle, cx);
            });
        }
        if self.overlay != ActiveOverlay::None
            && let Some(hierarchy_menu) = self.hierarchy_menu.take()
            && hierarchy_menu.menu.focus_handle(cx).is_focused(window)
        {
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.home_focus().clone(), cx);
            });
        }
        // However the New issue form was closed (escape, or another dialog opened over it),
        // what was typed is kept as its project's draft.
        if self.overlay != ActiveOverlay::NewIssue && self.new_issue.is_some() {
            self.keep_new_issue_draft(cx);
        }
        // However the Link issue form was closed, it is forgotten; a link has no draft.
        if self.overlay != ActiveOverlay::CommandPalette {
            self.palette = None;
        }
        if self.overlay != ActiveOverlay::LinkIssue && self.link_issue.is_some() {
            self.link_issue = None;
            self.link_generation.bump();
        }
        if (self.overlay != ActiveOverlay::None
            || !matches!(self.active_view, ActiveView::Releases(_)))
            && let Some(release_menu) = self.release_menu.take()
            && release_menu.menu.focus_handle(cx).is_focused(window)
        {
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.focus_handle, cx);
            });
        }
        // Likewise focus left in the Hierarchy tree or its filter once another screen has
        // replaced it, as when an issue opens from the tree.
        if !matches!(self.active_view, ActiveView::Hierarchy(_))
            && (self.tree_focus_handle.is_focused(window)
                || self.tree_filter_input.focus_handle(cx).is_focused(window))
        {
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.focus_handle, cx);
            });
        }
        // Likewise focus left in the assignee picker's search box once the picker has closed.
        if self.open_dropdown != ActiveDropdown::Assignee
            && self
                .assignee_query_input
                .focus_handle(cx)
                .is_focused(window)
        {
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.focus_handle, cx);
            });
        }
        // Likewise an overlay opened while the app menu is still open replaces the menu.
        if self.overlay != ActiveOverlay::None && self.app_menu.read(cx).open_menu().is_some() {
            let app_menu = self.app_menu.clone();
            cx.defer_in(window, move |_, window, cx| {
                app_menu.update(cx, |menu, cx| menu.dismiss(window, cx));
            });
        }
        let pal = self.palette(cx);
        let dark = pal.dark;
        let site_base_url = self.site_base_url();

        let fitted = self.fitted_panes(f32::from(window.viewport_size().width));
        let sidebar = fitted.sidebar.map(|width| {
            let content = self.render_sidebar(&pal, self.projects_have_focus(window), cx);
            self.resizable_pane(Pane::Sidebar, width, HandleEdge::Trailing, content, cx)
        });
        let left_nav = div()
            .h_full()
            .flex()
            .flex_row()
            .child(self.render_icon_rail(&pal, cx))
            .children(sidebar);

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
                |link, this, _, cx| {
                    this.open_link(link, cx);
                },
                |command, this, window, cx| this.on_timeline_command(command, window, cx),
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
                        this.hierarchy_state.expand_other_project =
                            !this.hierarchy_state.expand_other_project;
                        cx.notify();
                    },
                    |this, _, cx| {
                        this.hierarchy_state.expand_all();
                        cx.notify();
                    },
                    |key, sum, this, window, cx| {
                        this.open_issue_in_tab(key, Some(sum), window, cx);
                    },
                    |key, position, this, window, cx| {
                        this.open_hierarchy_menu(key, position, window, cx);
                    },
                )
            }
            _ => (
                self.render_issue_list_pane(&pal, cx),
                self.render_inspector_pane(&pal, cx),
            ),
        };
        // The side pane is the tree, on the left, on Hierarchy, and on the right elsewhere.
        let (mid_pane, right_pane) = match (fitted.side, self.pane_screen()) {
            (None, _) => (mid_pane, right_pane),
            (Some(width), Screen::Hierarchy) => (
                self.resizable_pane(Pane::Side, width, HandleEdge::Trailing, mid_pane, cx),
                right_pane,
            ),
            (Some(width), _) => (
                mid_pane,
                self.resizable_pane(Pane::Side, width, HandleEdge::Leading, right_pane, cx),
            ),
        };

        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(pal.bg_window)
            .text_color(pal.text_primary)
            // `Releases` scopes the timeline's keys, Left and Right among them, to that screen.
            .key_context(if matches!(self.active_view, ActiveView::Releases(_)) {
                "Workspace Releases"
            } else {
                "Workspace"
            })
            .track_focus(&self.focus_handle)
            // A divider's drag ends when the button comes up, over the window or over the
            // divider, which hides the window from the pointer: one of these hears it.
            .capture_any_mouse_up(cx.listener(|this, _, window, cx| this.end_pane_drag(window, cx)))
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| this.end_pane_drag(window, cx)),
            )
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
            .on_action(cx.listener(Self::on_full_resync))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_open_row_menu))
            .on_action(cx.listener(Self::on_new_issue))
            .on_action(cx.listener(Self::on_submit_new_issue))
            .on_action(cx.listener(Self::on_focus_projects))
            .on_action(cx.listener(Self::on_next_new_issue_field))
            .on_action(cx.listener(Self::on_prev_new_issue_field))
            .on_action(cx.listener(Self::on_next_new_issue_choice))
            .on_action(cx.listener(Self::on_prev_new_issue_choice))
            .on_action(cx.listener(Self::on_open_command_palette))
            .on_action(cx.listener(Self::on_next_link_relation))
            .on_action(cx.listener(Self::on_prev_link_relation))
            .on_action(cx.listener(Self::on_submit_link))
            .on_action(cx.listener(Self::on_next_new_issue_type))
            .on_action(cx.listener(Self::on_prev_new_issue_type))
            .on_action(cx.listener(Self::on_next_new_issue_priority))
            .on_action(cx.listener(Self::on_prev_new_issue_priority))
            .on_action(cx.listener(Self::on_open_help))
            .on_action(cx.listener(Self::on_connect_to_jira))
            .on_action(cx.listener(Self::on_verify_connection))
            .on_action(cx.listener(Self::on_use_demo_workspace))
            .on_action(cx.listener(Self::on_sign_out))
            .on_action(cx.listener(Self::on_use_light_theme))
            .on_action(cx.listener(Self::on_use_dark_theme))
            .on_action(cx.listener(Self::on_follow_system_theme))
            .on_action(cx.listener(Self::on_open_in_hierarchy))
            .on_action(cx.listener(Self::on_show_keyboard_shortcuts))
            .on_action(cx.listener(Self::on_zoom_timeline_in))
            .on_action(cx.listener(Self::on_zoom_timeline_out))
            .on_action(cx.listener(Self::on_fit_timeline))
            .on_action(cx.listener(Self::on_zoom_to_release))
            .on_action(cx.listener(Self::on_show_today_on_timeline))
            .on_action(cx.listener(Self::on_pan_timeline_earlier))
            .on_action(cx.listener(Self::on_pan_timeline_later))
            .on_action(cx.listener(Self::on_toggle_timeline_focus))
            .on_action(cx.listener(Self::on_widen_side_pane))
            .on_action(cx.listener(Self::on_narrow_side_pane))
            .on_action(cx.listener(Self::on_widen_sidebar))
            .on_action(cx.listener(Self::on_narrow_sidebar))
            .on_action(cx.listener(Self::on_reset_layout))
            .on_action(cx.listener(Self::on_open_notifications))
            .on_action(cx.listener(Self::on_select_next_notification))
            .on_action(cx.listener(Self::on_select_prev_notification))
            .on_action(cx.listener(Self::on_open_selected_notification))
            .on_action(cx.listener(Self::on_toggle_notification_read))
            .on_action(cx.listener(Self::on_mark_all_notifications_read))
            .child(self.render_title_bar(&pal, cx))
            .children(self.render_desktop_alert_prompt(&pal, cx))
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .on_drag_move(cx.listener(Self::on_pane_drag_move))
                    .child(left_nav)
                    .child(mid_pane)
                    .child(right_pane),
            )
            .child(self.render_status_bar(&pal, &mono_font(cx)));

        if let Some(row_menu) = &self.row_menu {
            root = root.child(
                deferred(
                    anchored()
                        .position(row_menu.position)
                        .snap_to_window_with_margin(px(8.0))
                        .child(row_menu.menu.clone()),
                )
                .with_priority(1),
            );
        }
        if let Some(project_menu) = &self.project_menu {
            root = root.child(
                deferred(
                    anchored()
                        .position(project_menu.position)
                        .snap_to_window_with_margin(px(8.0))
                        .child(project_menu.menu.clone()),
                )
                .with_priority(1),
            );
        }
        if let Some(hierarchy_menu) = &self.hierarchy_menu {
            root = root.child(
                deferred(
                    anchored()
                        .position(hierarchy_menu.position)
                        .snap_to_window_with_margin(px(8.0))
                        .child(hierarchy_menu.menu.clone()),
                )
                .with_priority(1),
            );
        }
        if let Some(release_menu) = &self.release_menu {
            root = root.child(
                deferred(
                    anchored()
                        .position(release_menu.position)
                        .snap_to_window_with_margin(px(8.0))
                        .child(release_menu.menu.clone()),
                )
                .with_priority(1),
            );
        }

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
            ActiveOverlay::Help => {
                root = root.child(self.render_help_overlay(&pal, cx));
            }
            ActiveOverlay::Notifications => {
                root = root.child(self.render_notifications_overlay(&pal, cx));
            }
            ActiveOverlay::NewIssue => {
                root = root.child(self.render_new_issue_overlay(&pal, cx));
            }
            ActiveOverlay::LinkIssue => {
                root = root.child(self.render_link_issue_overlay(&pal, cx));
            }
            ActiveOverlay::CommandPalette => {
                root = root.child(self.render_command_palette(&pal, cx));
            }
        }

        root
    }
}

// -----------------------------------------------------------------------------
// Reusable Chrome & Typography Helpers
// -----------------------------------------------------------------------------

/// The description to save once the description editor holds `text` (ADR-005).
///
/// A plain-editable description treats `text` as an edit of its extracted text, which leaves
/// untouched paragraphs byte-for-byte identical, and the whole document when the text is
/// unchanged; any other description gets `text` appended as a note. Without a description, blank
/// text keeps it absent and other text becomes a new description. A description that is not a
/// readable ADF document is kept for blank text and never overwritten. An edit that cannot be
/// applied without loss is returned as an error, never dropped.
fn edited_description_adf(
    baseline: Option<&serde_json::Value>,
    text: &str,
) -> Result<Option<serde_json::Value>, rusty_jira_adf::AdfError> {
    let Some(baseline) = baseline else {
        if text.trim().is_empty() {
            return Ok(None);
        }
        return Ok(Some(AdfDocument::from_plain_text(text).into_value()));
    };
    let mut existing = match AdfDocument::from_value(baseline.clone()) {
        Ok(doc) => doc,
        Err(_) if text.trim().is_empty() => return Ok(Some(baseline.clone())),
        Err(e) => return Err(e),
    };
    if existing.is_plain_editable() {
        existing.replace_plain_text_lossless(text)?;
    } else {
        existing.append_paragraph(text)?;
    }
    Ok(Some(existing.into_value()))
}

/// The text the description editor starts with: the extracted text of a description that can
/// be edited as plain text, and nothing for one that takes an appended note instead.
fn description_editor_text(description: Option<&serde_json::Value>) -> String {
    description
        .and_then(|v| AdfDocument::from_value(v.clone()).ok())
        .filter(AdfDocument::is_plain_editable)
        .map(|d| d.extract_plain_text())
        .unwrap_or_default()
}

/// The labels named by the comma-separated labels editor text.
fn parse_labels(text: &str) -> Vec<String> {
    text.split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The changes Save sends for the inspector's summary, labels and, while its editor is open,
/// description text, against `baseline`. Text that matches the baseline is not a change.
fn inspector_patch(
    baseline: &Issue,
    summary: &str,
    labels: &str,
    description: Option<&str>,
) -> Result<IssuePatch, rusty_jira_adf::AdfError> {
    let description = match description {
        Some(text) => edited_description_adf(baseline.description_adf.as_ref(), text)?,
        None => baseline.description_adf.clone(),
    };
    Ok(IssuePatch::diff(
        baseline,
        summary.trim(),
        baseline.priority.as_ref().map(|p| p.name.as_str()),
        &parse_labels(labels),
        description,
    ))
}

/// The status bar message for a finished sync of `project_key`.
fn sync_toast(project_key: &ProjectKey, report: &rusty_jira_application::SyncReport) -> String {
    if report.truncated {
        // The page cap stopped the sync before the end of the project.
        format!(
            "Sync of {} was partial: {} issues, {} comments so far. The project has more; the \
             next sync will resume where this one stopped.",
            project_key, report.issues_synced, report.comments_synced
        )
    } else {
        format!(
            "Synced {}: {} issues, {} comments",
            project_key, report.issues_synced, report.comments_synced
        )
    }
}

/// What the comments tab says about where its comments came from and whether they are all
/// there: a selector for tests, the text, and whether it reports a failure.
fn comment_notes(bundle: &IssueDetailBundle) -> Vec<(&'static str, String, bool)> {
    let mut notes = Vec::new();
    if let Some(error) = &bundle.comments_error {
        notes.push((
            "comments-error",
            format!(
                "Comments could not be loaded. {}",
                error.actionable_message()
            ),
            true,
        ));
    } else if bundle.comments_source == DataSource::LocalCache {
        notes.push((
            "comments-cached",
            "Cached comments: from this device, not Jira, and may be out of date.".to_owned(),
            false,
        ));
    }
    if !bundle.comments_complete && bundle.comments_error.is_none() {
        notes.push((
            "comments-incomplete",
            format!(
                "Showing the first {} comments only: the issue has more than were read.",
                bundle.comments.len()
            ),
            true,
        ));
    }
    notes
}

/// What the history tab says when the change history is not all there, or `None` when it is.
fn history_note(bundle: &IssueDetailBundle) -> Option<String> {
    if bundle.history_complete {
        None
    } else if bundle.source == DataSource::LocalCache {
        Some("The change history is not kept on this device, so none is shown offline.".into())
    } else if bundle.history.is_empty() {
        Some("The change history could not be read from Jira.".into())
    } else {
        Some(format!(
            "Showing the oldest {} changes only: newer ones were not read.",
            bundle.history.len()
        ))
    }
}

/// A line of text above the comments or history saying what they lack. The words carry the
/// meaning; the colour only adds to it.
fn activity_note(selector: &'static str, text: String, warn: bool, pal: &Palette) -> AnyElement {
    div()
        .debug_selector(move || selector.to_owned())
        .px_3()
        .py_2()
        .rounded(px(6.0))
        .bg(pal.bg_raised)
        .text_size(px(12.0))
        .text_color(if warn { pal.danger } else { pal.text_muted })
        .child(text)
        .into_any_element()
}

/// The notice over a tab whose issue Jira no longer has. The words carry the meaning.
fn unavailable_banner(pal: &Palette) -> AnyElement {
    div()
        .debug_selector(|| "issue-unavailable".to_owned())
        .px_4()
        .py_2()
        .bg(pal.warning_bg)
        .border_b_1()
        .border_color(pal.warning_border)
        .text_size(px(12.5))
        .text_color(pal.warning_text)
        .child(
            "No longer available: Jira no longer has this issue, or no longer shows it to you. \
             Your unsaved text is kept here but cannot be sent; copy it, then close the tab.",
        )
        .into_any_element()
}

/// The unsaved text of a tab's draft, labelled by field, for copying.
fn draft_text(draft: &TabDraft) -> String {
    let mut parts = Vec::new();
    if let Some(summary) = &draft.summary {
        parts.push(format!("Summary: {summary}"));
    }
    if let Some(labels) = &draft.labels {
        parts.push(format!("Labels: {labels}"));
    }
    if draft.editing_description
        && let Some(description) = &draft.description
    {
        parts.push(format!("Description:\n{description}"));
    }
    if !draft.comment.trim().is_empty() {
        parts.push(format!("Comment:\n{}", draft.comment));
    }
    parts.join("\n\n")
}

/// A line under a sidebar heading saying where its list came from or why it is empty.
fn sidebar_note(selector: &'static str, text: String, color: gpui::Rgba) -> AnyElement {
    div()
        .debug_selector(move || selector.to_owned())
        .px_2()
        .py_1()
        .text_size(px(11.5))
        .text_color(color)
        .child(text)
        .into_any_element()
}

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

/// Shows `control`, which sends a change to Jira, as disabled while offline: dimmed, without
/// the pointer, and with [`OFFLINE_WRITES_REASON`] as its tooltip and accessible description,
/// so the reason is given in words and not by colour alone. Its click handler must also refuse
/// offline. `selector` names it for tests.
fn offline_disabled(
    control: gpui::Stateful<gpui::Div>,
    selector: &'static str,
) -> gpui::Stateful<gpui::Div> {
    control
        .debug_selector(move || selector.to_owned())
        .opacity(0.5)
        .cursor_default()
        .aria_description(OFFLINE_WRITES_REASON)
        .tooltip(|window, cx| Tooltip::new(OFFLINE_WRITES_REASON).build(window, cx))
}

/// One key cap for each key of the shortcut `keys` (as in the binding table), named as the
/// platform names them: `Ctrl` `K`, or `Cmd` `K` on macOS.
fn kbd_caps(keys: &str, pal: &Palette, mono: &SharedString) -> Vec<AnyElement> {
    shortcut_label(keys)
        .split('+')
        .map(|key| kbd_cap(key, pal, mono))
        .collect()
}

fn kbd_cap(text: &str, pal: &Palette, mono: &SharedString) -> AnyElement {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(pal.bg_kbd)
        .border_1()
        .border_color(pal.border_control)
        .font_family(mono.clone())
        .text_size(px(11.0))
        .text_color(pal.text_secondary)
        .child(text.to_owned())
        .into_any_element()
}

/// A title-bar icon button, named by `label` for assistive technology and in its tooltip.
fn icon_btn(
    id: &'static str,
    icon: StrokeIcon,
    label: &'static str,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .role(gpui::Role::Button)
        .aria_label(label)
        .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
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

/// Which icon rail buttons are drawn as active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RailHighlight {
    issues: bool,
    hierarchy: bool,
    releases: bool,
    content_search: bool,
    notifications: bool,
}

/// A notification check's result, and the notifications listed after it.
type CheckedNotifications = (CheckReport, Result<Vec<IssueNotification>, JiraError>);

/// The bell's accessible name and tooltip, with the unread count and any pause in words.
fn bell_label(unread: usize, paused: bool) -> String {
    let name = if paused {
        "Notifications paused"
    } else {
        "Notifications"
    };
    if unread == 0 {
        name.to_owned()
    } else {
        format!("{name}, {unread} unread")
    }
}

/// What a pause in force at `now` says: until when, in local time, or until resumed.
fn pause_label(pause: NotificationPause, now: DateTime<Utc>) -> Option<String> {
    if !pause.is_paused(now) {
        return None;
    }
    Some(match pause {
        NotificationPause::Until(until) => format!(
            "Paused until {}",
            until.with_timezone(&chrono::Local).format("%a %H:%M")
        ),
        _ => "Paused until resumed".to_owned(),
    })
}

/// A wait in words, for the panel: seconds under two minutes, then minutes.
fn format_wait(wait: Duration) -> String {
    let secs = wait.as_secs();
    if secs < 120 {
        format!("{secs} s")
    } else {
        format!("{} min", secs.div_ceil(60))
    }
}

/// The rail chevron's icon and label: it points the way the panel will move.
fn sidebar_toggle_look(collapsed: bool) -> (StrokeIcon, &'static str) {
    if collapsed {
        (StrokeIcon::ChevronRight, "Show sidebar")
    } else {
        (StrokeIcon::ChevronLeft, "Hide sidebar")
    }
}

/// An icon rail button, named by `label` for assistive technology and in its tooltip.
fn rail_btn(
    id: &'static str,
    icon: StrokeIcon,
    label: impl Into<SharedString>,
    active: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label: SharedString = label.into();
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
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
    id: impl Into<SharedString>,
    icon: Option<StrokeIcon>,
    label: &str,
    count: Option<&str>,
    active: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let id: SharedString = id.into();
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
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
    id: impl Into<SharedString>,
    label: &str,
    active: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let id: SharedString = id.into();
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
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

/// What closing with unsaved edits loses. Typed edits are kept only in the window until they
/// are saved or submitted; a draft is stored on this device only when a save or comment fails
/// or is made offline, and only when the cache policy is not `Disabled`.
fn unsaved_edits_detail(keys: &[String]) -> String {
    let tabs = match keys {
        [key] => format!("{key} has unsaved edits."),
        [rest @ .., last] => format!("{} and {last} have unsaved edits.", rest.join(", ")),
        [] => String::new(),
    };
    format!(
        "{tabs} Edits not yet saved or submitted will be lost. Drafts kept from a failed or \
         offline save stay on this device when the cache policy allows it."
    )
}

/// The local filter's placeholder, short enough for the chip row: `Filter (Ctrl+F)`, or
/// `Filter (Cmd+F)` on macOS.
fn local_filter_placeholder() -> String {
    format!("Filter ({})", shortcut_label("secondary-f"))
}

/// Why the Status, Type and Sort chips do not apply to `view`, or `None` on a project list,
/// the only list they narrow and order. My Work, saved views and custom JQL are read with
/// their own JQL, whose clauses and `ORDER BY` are not rewritten; Recent and Favourites are
/// kept on this device in their own order.
fn list_chips_unavailable_reason(view: &ActiveView) -> Option<&'static str> {
    match view {
        ActiveView::Project { .. } | ActiveView::Releases(_) | ActiveView::Hierarchy(_) => None,
        ActiveView::MyWork | ActiveView::SavedView { .. } | ActiveView::CustomJql(_) => Some(
            "Status, type and sort apply to project lists only. This list is read with its own \
             JQL query, which sets what it shows and its order.",
        ),
        ActiveView::Recent | ActiveView::Favourites => Some(
            "Status, type and sort apply to project lists only. This list is kept on this \
             device, in its own order.",
        ),
    }
}

/// A filter chip's label: just `{name} ▾` while it filters nothing, as in the design, and
/// `{name}: {value} ▾` once it does.
fn chip_label(name: &str, value: &str) -> String {
    if value == "All" {
        format!("{name} ▾")
    } else {
        format!("{name}: {value} ▾")
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline_zoom::{DateRange, TimelineZoom};
    use gpui::{TestAppContext, VisualTestContext, size};
    use gpui_component::{Root, Theme, ThemeMode};
    use rusty_jira_application::NotificationCheck;
    use rusty_jira_credentials::InMemoryCredentialStore;
    use rusty_jira_storage::SqliteStorage;
    use std::time::Duration;

    /// The seeded demo workspace open in a test window, driven through real key dispatch.
    ///
    /// Built by [`DemoWorkspace::open`], which mirrors `desktop`'s composition root: an in-memory
    /// [`SqliteStorage`], an [`InMemoryCredentialStore`], [`WorkspaceService::bootstrap`] on a
    /// one-worker multi-thread Tokio runtime, then `gpui_component::init` followed by
    /// [`register_keybindings`] (the same order as `desktop`, so equal-depth application bindings
    /// take precedence over gpui-component's), and finally a [`WorkspaceView`] wrapped in a
    /// [`Root`] in a 1440×900 window. Reduced motion is enabled and nothing has been clicked, so
    /// focus is wherever [`WorkspaceView::new`] left it.
    ///
    /// The Tokio runtime is owned here and lives as long as this value, so service calls spawned by
    /// the view keep completing for the whole test. Those calls finish on a Tokio worker thread,
    /// which `run_until_parked` does not wait for; use [`DemoWorkspace::run_until`] whenever an
    /// assertion depends on a service result rather than on synchronous view state.
    struct DemoWorkspace {
        /// The workspace view under test.
        view: Entity<WorkspaceView>,
        /// Window context used to send keystrokes and read or update the view.
        cx: &'static mut VisualTestContext,
        /// Runtime the view's service calls run on; tests may also spawn their own tasks on it.
        runtime: tokio::runtime::Runtime,
        /// The local cache the service writes to, for checking what a purge left behind.
        storage: SqliteStorage,
    }

    /// Initialises the app as `desktop` does and opens a [`WorkspaceView`] for `service` in a
    /// test window, running its service calls on `tokio`.
    fn open_view(
        cx: &mut TestAppContext,
        service: Arc<WorkspaceService>,
        tokio: TokioHandle,
    ) -> (Entity<WorkspaceView>, &'static mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::appearance::install_themes(cx);
            cx.set_reduce_motion(true);
            crate::set_app_identity(cx);
            register_keybindings(cx);
            crate::menus::set_app_menus(cx);
        });

        let mut view = None;
        let window = cx.open_window(size(px(1440.0), px(900.0)), |window, cx| {
            let workspace = cx.new(|cx| {
                let mut view = WorkspaceView::new(service, tokio, window, cx);
                // The test binary is no app bundle, so on macOS it would offer no alerts.
                view.desktop_alerts_available = true;
                view
            });
            view = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        let view = view.expect("workspace view created");
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        cx.run_until_parked();
        (view, cx)
    }

    impl DemoWorkspace {
        /// How long [`DemoWorkspace::run_until`] waits for Tokio-backed work before failing.
        const WAIT_LIMIT: Duration = Duration::from_secs(10);

        /// Boots the demo workspace and opens it in a test window, ready for keystrokes.
        fn open(cx: &mut TestAppContext) -> Self {
            Self::open_with_stored_theme(cx, None)
        }

        /// Like [`DemoWorkspace::open`], but first stores `theme` as the demo tenant's theme
        /// preference, as a previous session would have.
        fn open_with_stored_theme(cx: &mut TestAppContext, theme: Option<ThemePreference>) -> Self {
            Self::open_with_stored_preferences(cx, |prefs| {
                if let Some(theme) = theme {
                    prefs.theme = theme;
                }
            })
        }

        /// Like [`DemoWorkspace::open`], but first lets `edit` change the demo tenant's stored
        /// preferences, as a previous session would have.
        fn open_with_stored_preferences(
            cx: &mut TestAppContext,
            edit: impl FnOnce(&mut WorkspacePreferences),
        ) -> Self {
            Self::open_with(cx, Arc::new(InMemoryCredentialStore::new()), edit)
        }

        /// Like [`DemoWorkspace::open`], but with `credentials` as the OS credential store.
        fn open_with_credentials(
            cx: &mut TestAppContext,
            credentials: Arc<dyn rusty_jira_credentials::CredentialStore>,
        ) -> Self {
            Self::open_with(cx, credentials, |_| {})
        }

        fn open_with(
            cx: &mut TestAppContext,
            credentials: Arc<dyn rusty_jira_credentials::CredentialStore>,
            edit: impl FnOnce(&mut WorkspacePreferences),
        ) -> Self {
            let runtime = Self::runtime(cx);
            let storage = SqliteStorage::open_in_memory().expect("in-memory storage");
            Self::open_on(cx, runtime, storage, credentials, edit)
        }

        /// The one-worker runtime the workspace's service calls run on.
        fn runtime(cx: &mut TestAppContext) -> tokio::runtime::Runtime {
            // Workspace requests finish on Tokio worker threads and wake GPUI tasks from there.
            cx.executor().allow_parking();
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("tokio runtime")
        }

        /// Like [`DemoWorkspace::open_with`], on `runtime` and with `storage` as the local cache,
        /// as a restart finds them.
        fn open_on(
            cx: &mut TestAppContext,
            runtime: tokio::runtime::Runtime,
            storage: SqliteStorage,
            credentials: Arc<dyn rusty_jira_credentials::CredentialStore>,
            edit: impl FnOnce(&mut WorkspacePreferences),
        ) -> Self {
            let service = Arc::new(
                runtime
                    .block_on(WorkspaceService::bootstrap(storage.clone(), credentials))
                    .expect("bootstrap demo workspace"),
            );
            runtime
                .block_on(async {
                    let mut prefs = service.load_preferences().await?;
                    edit(&mut prefs);
                    service.save_preferences(&prefs).await
                })
                .expect("store preferences");
            let handle = runtime.handle().clone();
            let (view, cx) = open_view(cx, service, handle);
            Self {
                view,
                cx,
                runtime,
                storage,
            }
        }

        /// Sends space-separated keystrokes (e.g. `"secondary-k"`, `"down enter"`) to the
        /// focused element and runs the GPUI tasks they schedule.
        fn press(&mut self, keystrokes: &str) {
            self.cx.simulate_keystrokes(keystrokes);
            self.cx.run_until_parked();
        }

        /// Reads a value from the workspace view.
        fn read<R>(&mut self, f: impl FnOnce(&WorkspaceView) -> R) -> R {
            let view = self.view.clone();
            self.cx.update(|_, cx| f(view.read(cx)))
        }

        /// Mutates the workspace view directly, for arranging state a test is not exercising.
        fn update<R>(&mut self, f: impl FnOnce(&mut WorkspaceView) -> R) -> R {
            let view = self.view.clone();
            self.cx.update(|_, cx| view.update(cx, |view, _| f(view)))
        }

        /// Mutates the workspace view with its window, for driving view methods that need one.
        fn update_in<R>(
            &mut self,
            f: impl FnOnce(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>) -> R,
        ) -> R {
            let view = self.view.clone();
            let result = self
                .cx
                .update(|window, cx| view.update(cx, |view, cx| f(view, window, cx)));
            self.cx.run_until_parked();
            result
        }

        /// Runs GPUI tasks until `condition` holds, waiting for Tokio-backed service calls to
        /// deliver their results. Panics with `waiting_for` if it does not hold within
        /// [`DemoWorkspace::WAIT_LIMIT`].
        fn run_until(&mut self, waiting_for: &str, condition: impl Fn(&WorkspaceView) -> bool) {
            let deadline = Instant::now() + Self::WAIT_LIMIT;
            loop {
                self.cx.run_until_parked();
                if self.read(&condition) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for {waiting_for}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[gpui::test]
    fn workspace_shortcuts_work_at_start_up_without_a_click(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);

        demo.press("secondary-k");

        let overlay = demo.read(|view| view.overlay);
        assert!(
            matches!(overlay, ActiveOverlay::QuickLookup),
            "secondary-k should open quick lookup before anything has been clicked"
        );
    }

    /// Opens quick lookup with its shortcut and waits until it lists at least two issues, so the
    /// selection has somewhere to move.
    fn open_quick_lookup_with_hits(demo: &mut DemoWorkspace) {
        demo.press("secondary-k");
        demo.run_until("quick lookup to list at least two issues", |view| {
            view.quick_lookup_hits.len() >= 2
        });
        assert_eq!(demo.read(|view| view.quick_lookup_selected), 0);
    }

    #[gpui::test]
    fn quick_lookup_arrow_keys_move_the_selection(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_quick_lookup_with_hits(&mut demo);

        demo.press("down");
        assert_eq!(
            demo.read(|view| view.quick_lookup_selected),
            1,
            "down should move the quick lookup selection to the next issue"
        );

        demo.press("up");
        assert_eq!(
            demo.read(|view| view.quick_lookup_selected),
            0,
            "up should move the quick lookup selection back"
        );
    }

    #[gpui::test]
    fn quick_lookup_enter_opens_the_selected_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_quick_lookup_with_hits(&mut demo);
        // Arrange the selection directly so this test only exercises `enter`.
        let expected = demo.update(|view| {
            view.quick_lookup_selected = 1;
            view.quick_lookup_hits[1].key.clone()
        });

        demo.press("enter");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(expected),
            "enter should open the selected quick lookup issue"
        );
    }

    /// Waits until start-up has listed at least two issues and loaded the first one's detail.
    fn wait_for_workspace_loaded(demo: &mut DemoWorkspace) {
        demo.run_until("start-up to list issues and load the first issue", |view| {
            view.issues.len() >= 2
                && view.active_tab_key.is_some()
                && view.active_detail.is_some()
                && view.busy_label.is_none()
        });
    }

    #[gpui::test]
    fn quick_lookup_enter_loads_the_selected_issue_once(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_quick_lookup_with_hits(&mut demo);
        let before = demo.read(|view| view.detail_generation.0);

        demo.press("enter");

        assert_eq!(
            demo.read(|view| view.detail_generation.0),
            before + 1,
            "enter should request the selected issue's detail exactly once"
        );
    }

    #[gpui::test]
    fn content_search_arrow_keys_leave_the_issue_list_alone(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-shift-f");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::ContentSearch);
        let before = demo.read(|view| {
            (
                view.selected_index,
                view.active_tab_key.clone(),
                view.detail_generation,
            )
        });

        demo.press("down");
        demo.press("up");

        assert_eq!(
            demo.read(|view| (
                view.selected_index,
                view.active_tab_key.clone(),
                view.detail_generation,
            )),
            before,
            "arrow keys in content search should not move or open issues behind the overlay"
        );
    }

    #[gpui::test]
    fn quick_lookup_reopens_without_a_click_after_opening_an_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_quick_lookup_with_hits(&mut demo);
        demo.press("enter");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);

        demo.press("secondary-k");

        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should reopen quick lookup after enter closed it"
        );
    }

    #[gpui::test]
    fn quick_lookup_reopens_without_a_click_after_opening_a_typed_key(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_quick_lookup_with_hits(&mut demo);
        demo.cx.simulate_input("ZZZ-999");
        demo.run_until("quick lookup to find no cached match", |view| {
            view.quick_lookup_hits.is_empty()
        });

        demo.press("enter");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(IssueKey::new("ZZZ-999")),
            "enter should open the typed issue key"
        );

        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should reopen quick lookup after enter opened a typed key"
        );
    }

    /// Clicks the centre of the element tagged with `selector` by `debug_selector`.
    fn click(demo: &mut DemoWorkspace, selector: String) {
        let selector: &'static str = selector.leak();
        scroll_into_view(demo, selector);
        let bounds = demo
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        demo.cx
            .simulate_click(bounds.center(), gpui::Modifiers::none());
        demo.cx.run_until_parked();
    }

    /// Scrolls the Settings sections with the mouse wheel, as a user would, until `selector`
    /// is in view. Does nothing outside Settings or for what is already in view.
    fn scroll_into_view(demo: &mut DemoWorkspace, selector: &'static str) {
        for _ in 0..10 {
            let (Some(area), Some(target)) = (
                demo.cx.debug_bounds("settings-body"),
                demo.cx.debug_bounds(selector),
            ) else {
                return;
            };
            let below = target.bottom() - area.bottom();
            let above = area.top() - target.top();
            let delta = if below > px(0.0) {
                -(below + px(8.0))
            } else if above > px(0.0) {
                above + px(8.0)
            } else {
                return;
            };
            demo.cx.simulate_event(gpui::ScrollEvent {
                position: area.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), delta)),
                ..Default::default()
            });
            demo.cx.run_until_parked();
        }
    }

    /// Settings never runs off the window: its title and the sign-out row stay in view and the
    /// sections between them scroll.
    #[gpui::test]
    fn settings_fits_the_window_and_its_sections_scroll(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-,");
        let dialog = demo.cx.debug_bounds("settings-dialog").expect("settings");
        assert!(
            dialog.top() >= px(0.0) && dialog.bottom() <= px(900.0),
            "{dialog:?}"
        );
        for selector in ["close-settings", "purge-signout"] {
            let bounds = demo.cx.debug_bounds(selector).expect("drawn");
            assert!(dialog.top() <= bounds.top() && bounds.bottom() <= dialog.bottom());
        }
        click(&mut demo, "set-check-interval-120".to_owned());
        stored_preferences_when(&mut demo, "the interval, reached by scrolling", |prefs| {
            prefs.notifications.check_interval_secs == 120
        });
    }

    #[gpui::test]
    fn quick_lookup_reopens_without_a_key_after_clicking_an_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_quick_lookup_with_hits(&mut demo);
        let clicked = demo.read(|view| view.quick_lookup_hits[1].key.clone());

        click(&mut demo, format!("ql-hit-{clicked}"));
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(clicked),
            "clicking a quick lookup issue should open it"
        );

        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should reopen quick lookup after clicking an issue"
        );
    }

    #[gpui::test]
    fn clicking_quick_lookup_does_not_click_the_list_behind_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update(|view| view.selected_index = None);
        open_quick_lookup_with_hits(&mut demo);
        let clicked = demo.read(|view| view.quick_lookup_hits[1].key.clone());

        click(&mut demo, format!("ql-hit-{clicked}"));

        assert_eq!(demo.read(|view| view.active_tab_key.clone()), Some(clicked));
        assert_eq!(
            demo.read(|view| view.selected_index),
            None,
            "the click should not also reach the issue list row under the overlay"
        );
    }

    #[gpui::test]
    fn shortcuts_work_without_a_key_after_closing_settings_with_a_click(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.press("secondary-,");
        focus_input(&mut demo, |view| view.settings_url_input.clone());

        click(&mut demo, "close-settings".to_owned());
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);

        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should work after clicking settings closed"
        );
    }

    #[gpui::test]
    fn quick_lookup_reopens_without_a_key_after_clicking_a_project(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_quick_lookup_with_hits(&mut demo);

        click(&mut demo, "ql-proj-PLAT".to_owned());
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert_eq!(
            demo.read(|view| view.active_view.clone()),
            ActiveView::Project {
                key: ProjectKey::new("PLAT"),
                preset: ProjectPreset::All,
            },
            "clicking a project row should go to that project"
        );

        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should reopen quick lookup after clicking a project"
        );
    }

    /// Stands in for a service call whose Tokio task panics.
    async fn panicking_service_call() -> u32 {
        panic!("simulated background task failure")
    }

    #[gpui::test]
    fn a_panicked_task_clears_the_busy_state_and_records_an_error(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let joined = demo
            .runtime
            .block_on(demo.runtime.spawn(panicking_service_call()));
        assert!(joined.as_ref().is_err_and(|e| e.is_panic()));
        let errors_before = demo.read(|view| view.error_count);
        demo.update(|view| view.busy_label = Some("Loading tickets…".into()));

        let output = demo.update(|view| view.task_output(joined));

        assert_eq!(output, None);
        demo.read(|view| {
            assert_eq!(
                view.busy_label, None,
                "a failed task must not leave the busy state set"
            );
            assert_eq!(view.error_count, errors_before + 1);
            assert!(
                view.error_banner.is_some(),
                "a failed task should be reported"
            );
        });
    }

    #[gpui::test]
    fn an_aborted_task_is_ignored_without_recording_an_error(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let task = demo.runtime.spawn(std::future::pending::<u32>());
        task.abort();
        let joined = demo.runtime.block_on(task);
        assert!(joined.as_ref().is_err_and(|e| e.is_cancelled()));
        let errors_before = demo.read(|view| view.error_count);
        // A superseding request owns the busy state while the aborted one winds down.
        demo.update(|view| view.busy_label = Some("Loading tickets…".into()));

        let output = demo.update(|view| view.task_output(joined));

        assert_eq!(output, None);
        demo.read(|view| {
            assert_eq!(view.busy_label.as_deref(), Some("Loading tickets…"));
            assert_eq!(view.error_count, errors_before);
        });
    }

    #[test]
    fn superseding_a_read_aborts_the_previous_task() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let first = runtime.spawn(std::future::pending::<()>());
        let second = runtime.spawn(std::future::pending::<()>());
        let mut slot = None;

        WorkspaceView::supersede_read(&mut slot, first.abort_handle());
        WorkspaceView::supersede_read(&mut slot, second.abort_handle());

        let first_outcome =
            runtime.block_on(async { tokio::time::timeout(Duration::from_secs(5), first).await });
        assert!(
            first_outcome.is_ok_and(|joined| joined.is_err_and(|e| e.is_cancelled())),
            "the superseded read should be aborted"
        );
        assert_eq!(slot.as_ref().map(AbortHandle::id), Some(second.id()));
        assert!(!second.is_finished(), "the latest read must keep running");
    }

    /// Occupies the harness runtime's only worker until the returned sender is used or dropped,
    /// so tasks spawned in the meantime queue up without being polled.
    fn hold_tokio_worker(demo: &DemoWorkspace) -> std::sync::mpsc::Sender<()> {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        demo.runtime.spawn(async move {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        });
        started_rx
            .recv_timeout(DemoWorkspace::WAIT_LIMIT)
            .expect("tokio worker held");
        release_tx
    }

    #[gpui::test]
    fn a_superseded_issue_detail_load_is_aborted(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let service = demo.read(|view| view.service.clone());
        let recent_keys = |demo: &DemoWorkspace| -> Vec<IssueKey> {
            demo.runtime
                .block_on(service.list_recent_issues(50))
                .expect("recent issues")
                .into_iter()
                .map(|recent| recent.issue_key)
                .collect()
        };
        let before = recent_keys(&demo);
        let candidates: Vec<IssueKey> = demo.read(|view| {
            view.issues
                .iter()
                .map(|issue| issue.key.clone())
                .filter(|key| !before.contains(key))
                .collect()
        });
        let [superseded, latest, ..] = candidates.as_slice() else {
            panic!("need two issues that have not been opened yet");
        };

        let release = hold_tokio_worker(&demo);
        let view = demo.view.clone();
        let first_task = demo.cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.open_issue_in_tab(superseded.clone(), None, window, cx);
                let first_task = view.detail_task.clone();
                view.open_issue_in_tab(latest.clone(), None, window, cx);
                first_task
            })
        });
        let first_task = first_task.expect("detail load recorded");
        release.send(()).expect("release tokio worker");

        demo.run_until("the latest issue's detail", |view| {
            view.active_detail
                .as_ref()
                .is_some_and(|detail| &detail.issue.key == latest)
                && view.busy_label.is_none()
        });
        demo.run_until("the superseded load to wind down", |_| {
            first_task.is_finished()
        });
        let after = recent_keys(&demo);
        assert!(
            after.contains(latest),
            "loading an issue records it as recent"
        );
        assert!(
            !after.contains(superseded),
            "the superseded load should be aborted before it fetches {superseded}"
        );
    }

    /// Holds every read connection of `demo`'s storage, through its async entry point, until
    /// the returned senders are dropped. They give up after three wait limits, so a test that
    /// waits for something they block times out first.
    fn hold_storage_readers(demo: &DemoWorkspace) -> Vec<std::sync::mpsc::Sender<()>> {
        /// How many read connections a storage has (ADR-011).
        const READERS: usize = 4;
        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let releases = (0..READERS)
            .map(|_| {
                let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
                let arrived = arrived_tx.clone();
                let storage = demo.storage.clone();
                demo.runtime.spawn(async move {
                    storage
                        .read(move |_| {
                            let _ = arrived.send(());
                            let _ = release_rx.recv_timeout(DemoWorkspace::WAIT_LIMIT * 3);
                            Ok(())
                        })
                        .await
                });
                release_tx
            })
            .collect();
        for _ in 0..READERS {
            arrived_rx
                .recv_timeout(DemoWorkspace::WAIT_LIMIT)
                .expect("a storage reader held");
        }
        releases
    }

    /// A list load superseded while it waits for storage is cancelled at once, and ends
    /// without an error: the latest load is the one shown (ADR-011).
    #[gpui::test]
    fn a_list_load_superseded_while_it_waits_for_storage_is_cancelled_without_an_error(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let service = demo.read(|view| view.service.clone());
        // Offline, the list is read from the cache, so it waits for the held readers.
        demo.runtime.block_on(service.set_offline(true));
        let errors_before = demo.read(|view| view.error_count);
        let held = hold_storage_readers(&demo);

        let superseded = demo.update_in(|view, window, cx| {
            view.load_active_view(None, window, cx);
            view.list_task.clone()
        });
        let superseded = superseded.expect("list load recorded");
        // Queued after the load, so it runs once the load waits for the held readers, unless
        // the load holds the runtime's only worker while it waits.
        let (ran_tx, ran_rx) = std::sync::mpsc::channel();
        demo.runtime.spawn(async move {
            let _ = ran_tx.send(());
        });
        ran_rx
            .recv_timeout(DemoWorkspace::WAIT_LIMIT)
            .expect("another task runs while the list load waits for storage");
        assert!(!superseded.is_finished(), "the load waits for storage");

        demo.update_in(|view, window, cx| view.load_active_view(None, window, cx));
        demo.run_until("the superseded list load to end", |_| {
            superseded.is_finished()
        });
        drop(held);

        demo.run_until("the latest list load", |view| {
            view.busy_label.is_none() && view.issues_source == DataSource::LocalCache
        });
        demo.read(|view| {
            assert_eq!(view.error_count, errors_before, "{:?}", view.error_banner);
            assert_eq!(view.error_banner, None);
            assert_eq!(view.list_error, None);
            assert!(!view.issues.is_empty(), "the latest load lists the cache");
        });
    }

    /// An issue detail load superseded while it waits for storage is cancelled at once, and
    /// ends without an error: the issue opened last is the one shown (ADR-011).
    #[gpui::test]
    fn an_issue_detail_load_superseded_while_it_waits_for_storage_is_cancelled_without_an_error(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let service = demo.read(|view| view.service.clone());
        let keys: Vec<IssueKey> =
            demo.read(|view| view.issues.iter().map(|i| i.key.clone()).collect());
        let [superseded_key, latest_key, ..] = keys.as_slice() else {
            panic!("need two listed issues");
        };
        // Offline, the issue is read from the cache, so it waits for the held readers.
        demo.runtime.block_on(service.set_offline(true));
        let errors_before = demo.read(|view| view.error_count);
        let held = hold_storage_readers(&demo);

        let superseded = demo.update_in(|view, window, cx| {
            view.open_issue_in_tab(superseded_key.clone(), None, window, cx);
            view.detail_task.clone()
        });
        let superseded = superseded.expect("detail load recorded");
        // Queued after the load, so it runs once the load waits for the held readers, unless
        // the load holds the runtime's only worker while it waits.
        let (ran_tx, ran_rx) = std::sync::mpsc::channel();
        demo.runtime.spawn(async move {
            let _ = ran_tx.send(());
        });
        ran_rx
            .recv_timeout(DemoWorkspace::WAIT_LIMIT)
            .expect("another task runs while the detail load waits for storage");
        assert!(!superseded.is_finished(), "the load waits for storage");

        demo.update_in(|view, window, cx| {
            view.open_issue_in_tab(latest_key.clone(), None, window, cx)
        });
        demo.run_until("the superseded detail load to end", |_| {
            superseded.is_finished()
        });
        drop(held);

        demo.run_until("the latest issue's detail", |view| {
            view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|detail| &detail.issue.key == latest_key)
        });
        demo.read(|view| {
            assert_eq!(view.error_count, errors_before, "{:?}", view.error_banner);
            assert_eq!(view.error_banner, None);
            assert_eq!(
                view.active_detail.as_ref().map(|d| d.source),
                Some(DataSource::LocalCache)
            );
        });
    }

    /// Runs `search` for `superseded` while every storage reader is held, checks that it waits
    /// for storage without holding the runtime's only worker, then runs `search` for `latest`
    /// and waits for the superseded search's task to end before the readers are released.
    fn supersede_a_search_waiting_for_storage(
        demo: &mut DemoWorkspace,
        search: fn(&mut WorkspaceView, String, &mut Window, &mut Context<WorkspaceView>),
        superseded: &str,
        latest: &str,
    ) {
        let held = hold_storage_readers(demo);

        let superseded = demo.update_in(|view, window, cx| {
            search(view, superseded.to_owned(), window, cx);
            view.search_task.clone()
        });
        let superseded = superseded.expect("search recorded");
        // Queued after the search, so it runs once the search waits for the held readers,
        // unless the search holds the runtime's only worker while it waits.
        let (ran_tx, ran_rx) = std::sync::mpsc::channel();
        demo.runtime.spawn(async move {
            let _ = ran_tx.send(());
        });
        ran_rx
            .recv_timeout(DemoWorkspace::WAIT_LIMIT)
            .expect("another task runs while the search waits for storage");
        assert!(!superseded.is_finished(), "the search waits for storage");

        demo.update_in(|view, window, cx| search(view, latest.to_owned(), window, cx));
        demo.run_until("the superseded search to end", |_| superseded.is_finished());
        drop(held);
    }

    /// A content search superseded while it waits for storage is cancelled at once, and ends
    /// without an error: the latest search's results are the ones shown (ADR-011).
    #[gpui::test]
    fn a_content_search_superseded_while_it_waits_for_storage_is_cancelled_without_an_error(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let keys: Vec<String> = demo.read(|view| {
            view.issues
                .iter()
                .map(|i| i.key.as_str().to_owned())
                .collect()
        });
        let [superseded, latest, ..] = keys.as_slice() else {
            panic!("need two listed issues");
        };
        let errors_before = demo.read(|view| view.error_count);

        supersede_a_search_waiting_for_storage(
            &mut demo,
            |view, query, window, cx| view.run_content_search(query, false, window, cx),
            superseded,
            latest,
        );

        demo.run_until("the latest search's results", |view| {
            view.content_search_response
                .as_ref()
                .is_some_and(|response| &response.query == latest)
        });
        demo.read(|view| {
            assert_eq!(view.error_count, errors_before, "{:?}", view.error_banner);
            assert_eq!(view.error_banner, None);
            let response = view.content_search_response.as_ref().expect("results");
            assert_eq!(
                response.hits.first().map(|hit| hit.issue_key.as_str()),
                Some(latest.as_str())
            );
        });
    }

    /// A quick lookup superseded while it waits for storage is cancelled at once, and ends
    /// without an error: the latest lookup's hits are the ones shown (ADR-011).
    #[gpui::test]
    fn a_quick_lookup_superseded_while_it_waits_for_storage_is_cancelled_without_an_error(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let keys: Vec<String> = demo.read(|view| {
            view.issues
                .iter()
                .map(|i| i.key.as_str().to_owned())
                .collect()
        });
        let [superseded, latest, ..] = keys.as_slice() else {
            panic!("need two listed issues");
        };
        let errors_before = demo.read(|view| view.error_count);

        supersede_a_search_waiting_for_storage(
            &mut demo,
            |view, query, window, cx| view.run_quick_lookup(query, false, window, cx),
            superseded,
            latest,
        );

        demo.run_until("the latest lookup's hits", |view| {
            view.quick_lookup_hits
                .first()
                .is_some_and(|issue| issue.key.as_str() == latest)
        });
        demo.read(|view| {
            assert_eq!(view.error_count, errors_before, "{:?}", view.error_banner);
            assert_eq!(view.error_banner, None);
            assert_eq!(view.quick_lookup_error, None);
        });
    }

    #[gpui::test]
    fn list_and_search_reads_record_their_in_flight_task(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let release = hold_tokio_worker(&demo);
        let view = demo.view.clone();
        let (earlier, latest) = demo.cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.load_active_view(None, window, cx);
                view.run_quick_lookup(String::new(), false, window, cx);
                let earlier = (view.list_task.clone(), view.search_task.clone());
                view.load_active_view(None, window, cx);
                view.run_content_search(String::new(), false, window, cx);
                (earlier, (view.list_task.clone(), view.search_task.clone()))
            })
        });
        release.send(()).expect("release tokio worker");

        for (kind, earlier, latest) in [
            ("list", earlier.0, latest.0),
            ("search", earlier.1, latest.1),
        ] {
            let earlier = earlier.unwrap_or_else(|| panic!("{kind} read recorded"));
            let latest = latest.unwrap_or_else(|| panic!("{kind} read recorded"));
            assert_ne!(
                earlier.id(),
                latest.id(),
                "{kind} slot holds the newest read"
            );
            demo.run_until("both reads to finish", |_| {
                earlier.is_finished() && latest.is_finished()
            });
        }
    }

    /// Puts the demo workspace's service offline, as the Settings toggle does.
    fn go_offline(demo: &mut DemoWorkspace) {
        let service = demo.read(|view| view.service.clone());
        demo.runtime.block_on(service.set_offline(true));
    }

    #[gpui::test]
    fn a_failed_list_load_clears_the_previous_views_rows(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update(|view| view.next_page_token = Some("50".into()));
        go_offline(&mut demo);
        let errors = demo.read(|view| view.error_count);

        // Offline, raw JQL cannot be evaluated, so this load fails.
        demo.update_in(|view, window, cx| {
            view.load_custom_jql("labels = backend".into(), None, window, cx);
        });
        demo.run_until("the custom JQL load to fail", |view| {
            view.error_count > errors && view.busy_label.is_none()
        });

        demo.read(|view| {
            assert!(
                view.issues.is_empty() && view.filtered_rows.is_empty(),
                "the previous view's rows must not be shown under the failed view"
            );
            assert!(view.next_page_token.is_none());
            assert!(view.error_banner.is_some());
        });
        assert!(
            rendered(&mut demo, "issue-list-error"),
            "the empty list says why it is empty"
        );
    }

    #[gpui::test]
    fn a_failed_refresh_of_the_same_view_keeps_its_rows(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let errors = demo.read(|view| view.error_count);
        demo.update_in(|view, window, cx| {
            view.load_custom_jql("project = ARCH".into(), None, window, cx);
        });
        demo.run_until("the custom JQL view to load", |view| {
            view.busy_label.is_none()
        });
        demo.update(|view| view.selected_index = Some(1));
        let listed = demo.read(|view| {
            assert_eq!(view.error_count, errors, "the online load succeeds");
            assert!(!view.issues.is_empty());
            view.issues
                .iter()
                .map(|i| i.key.clone())
                .collect::<Vec<_>>()
        });
        go_offline(&mut demo);

        // Offline, raw JQL cannot be evaluated, so refreshing the view fails.
        demo.update_in(|view, window, cx| view.load_active_view(None, window, cx));
        demo.run_until("the refresh to fail", |view| {
            view.error_count > errors && view.busy_label.is_none()
        });

        demo.read(|view| {
            let keys: Vec<IssueKey> = view.issues.iter().map(|i| i.key.clone()).collect();
            assert_eq!(keys, listed, "a failed refresh keeps the view's rows");
            assert_eq!(view.selected_index, Some(1), "and the selection");
            assert!(view.list_error.is_none());
            assert!(view.error_banner.is_some(), "the error is still reported");
        });
    }

    #[gpui::test]
    fn a_failed_load_with_another_sort_clears_the_rows_of_the_same_view(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(demo.read(|view| matches!(view.active_view, ActiveView::Project { .. })));
        go_offline(&mut demo);
        let errors = demo.read(|view| view.error_count);

        // The cache has no priority rank, so this sort is refused offline.
        demo.update_in(|view, window, cx| {
            view.sort = (SortField::Priority, SortDirection::Asc);
            view.load_active_view(None, window, cx);
        });
        demo.run_until("the sorted load to fail", |view| {
            view.error_count > errors && view.busy_label.is_none()
        });

        demo.read(|view| {
            assert!(
                view.issues.is_empty(),
                "rows in another order must not be shown as sorted by priority"
            );
            assert!(view.list_error.is_some());
        });
    }

    #[gpui::test]
    fn a_failed_next_page_load_keeps_the_rows_already_listed(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        go_offline(&mut demo);
        let (errors, listed) = demo.read(|view| (view.error_count, view.issues.len()));

        // Offline, raw JQL cannot be evaluated, so fetching its next page fails.
        demo.update(|view| view.active_view = ActiveView::CustomJql("labels = backend".into()));
        demo.update_in(|view, window, cx| {
            view.load_active_view(Some("50".into()), window, cx);
        });
        demo.run_until("the next page load to fail", |view| {
            view.error_count > errors && view.busy_label.is_none()
        });

        demo.read(|view| {
            assert_eq!(view.issues.len(), listed, "rows already listed are kept");
            assert!(view.list_error.is_none());
        });
    }

    #[gpui::test]
    fn a_failed_live_search_clears_its_previous_results_and_shows_the_error(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-shift-f");
        demo.update_in(|view, window, cx| {
            view.content_search_mode = ContentSearchMode::LiveJql;
            view.run_content_search("event".into(), false, window, cx);
        });
        demo.run_until("live search results", |view| {
            !view.live_search_issues.is_empty()
        });
        go_offline(&mut demo);
        let errors = demo.read(|view| view.error_count);

        demo.update_in(|view, window, cx| {
            view.run_content_search("event".into(), false, window, cx);
        });
        demo.run_until("the live search to fail", |view| view.error_count > errors);

        demo.read(|view| {
            assert!(
                view.live_search_issues.is_empty() && view.live_search_jql.is_empty(),
                "earlier live results must not be shown as results of the failed search"
            );
            assert_eq!(view.overlay, ActiveOverlay::ContentSearch);
        });
        assert!(
            rendered(&mut demo, "cs-live-error"),
            "the error is shown in the content search dialog"
        );
    }

    /// The preferences stored for the workspace's tenant.
    fn stored_preferences(demo: &mut DemoWorkspace) -> WorkspacePreferences {
        let service = demo.read(|view| view.service.clone());
        demo.runtime
            .block_on(service.load_preferences())
            .expect("stored preferences")
    }

    /// Changing two preferences at once keeps both: each save changes only its own field of
    /// the stored preferences, rather than writing back a copy read before the other's save
    /// (#6).
    #[gpui::test]
    fn two_preferences_changed_at_once_are_both_stored(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let before = stored_preferences(&mut demo);

        demo.update_in(|view, window, cx| {
            view.set_theme_preference(ThemePreference::Light, window, cx);
            view.toggle_sidebar(window, cx);
            view.toggle_density(window, cx);
        });
        stored_preferences_when(&mut demo, "all three changes to be stored", |stored| {
            stored.theme == ThemePreference::Light
                && stored.sidebar_collapsed != before.sidebar_collapsed
                && stored.density != before.density
        });
    }

    /// The UI changes stored preferences only field by field, never by writing back a whole
    /// copy it read, which can undo a change made meanwhile (#6). Timing alone cannot show a
    /// single such save losing a change, so this checks the source.
    #[test]
    fn the_ui_never_writes_back_whole_preferences() {
        // Built at run time so this test's own source does not hold the call it looks for.
        let needle = ["save_", "preferences("].concat();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        for dir in [src.clone(), src.join("workspace")] {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                files.extend(entries.filter_map(Result::ok).map(|e| e.path()));
            }
        }
        files.retain(|p| p.extension().is_some_and(|ext| ext == "rs"));
        assert!(files.len() > 10, "the scan found the source files");
        let mut found = Vec::new();
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let production = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
            for (n, line) in production.lines().enumerate() {
                if line.contains(&needle) {
                    found.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                }
            }
        }
        assert!(
            found.is_empty(),
            "whole-preference saves:\n{}",
            found.join("\n")
        );
    }

    /// Restarts `demo` as quitting and opening the app again would: a new service and window
    /// on the same cache.
    fn restart(cx: &mut TestAppContext, demo: DemoWorkspace) -> DemoWorkspace {
        let storage = demo.storage.clone();
        drop(demo);
        let runtime = DemoWorkspace::runtime(cx);
        let credentials = Arc::new(InMemoryCredentialStore::new());
        DemoWorkspace::open_on(cx, runtime, storage, credentials, |_| {})
    }

    /// Waits until start-up has loaded and opened `view`.
    fn wait_for_start_on(demo: &mut DemoWorkspace, view: ActiveView) {
        demo.run_until("start-up to open the view", |v| {
            v.connection.is_some() && v.busy_label.is_none() && v.active_view == view
        });
    }

    /// Waits until the stored last view is `view`.
    fn stored_last_view(demo: &mut DemoWorkspace, view: LastView) -> WorkspacePreferences {
        stored_preferences_when(demo, &format!("{view:?} to be stored"), |prefs| {
            prefs.last_view.as_ref() == Some(&view)
        })
    }

    fn project_view(key: &str, screen: ProjectScreen) -> LastView {
        LastView::Project {
            key: ProjectKey::new(key),
            screen,
        }
    }

    /// A saved view stored for the demo tenant, listed in the sidebar.
    fn store_saved_view(demo: &mut DemoWorkspace) -> SavedView {
        let service = demo.read(|view| view.service.clone());
        let saved = demo
            .runtime
            .block_on(service.save_view("Platform work", "project = PLAT", None))
            .expect("save a view");
        let listed = saved.clone();
        demo.update(|view| view.saved_views.push(listed));
        saved
    }

    /// Each view the app can reopen is stored as the last view when it opens, and a
    /// project's view keeps the sidebar's project in step (#6).
    #[gpui::test]
    fn opening_a_view_stores_it_as_the_last_view(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        demo.update_in(|view, window, cx| {
            view.select_project(
                ProjectKey::new("PLAT"),
                ProjectPreset::InProgress,
                window,
                cx,
            )
        });
        let stored = stored_last_view(&mut demo, project_view("PLAT", ProjectScreen::InProgress));
        assert_eq!(stored.selected_project_key, Some(ProjectKey::new("PLAT")));

        demo.update_in(|view, window, cx| {
            view.select_project(ProjectKey::new("PLAT"), ProjectPreset::OpenBugs, window, cx)
        });
        stored_last_view(&mut demo, project_view("PLAT", ProjectScreen::OpenBugs));

        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("INT"), window, cx));
        let stored = stored_last_view(&mut demo, project_view("INT", ProjectScreen::Releases));
        assert_eq!(stored.selected_project_key, Some(ProjectKey::new("INT")));

        demo.update_in(|view, window, cx| {
            view.open_hierarchy(ProjectKey::new("ARCH"), None, window, cx)
        });
        stored_last_view(&mut demo, project_view("ARCH", ProjectScreen::Hierarchy));

        demo.update_in(|view, window, cx| view.select_my_work(window, cx));
        let stored = stored_last_view(&mut demo, LastView::MyWork);
        assert_eq!(stored.selected_project_key, Some(ProjectKey::new("ARCH")));

        let saved = store_saved_view(&mut demo);
        demo.update_in(|view, window, cx| view.open_saved_view(&saved, window, cx));
        stored_last_view(&mut demo, LastView::SavedView { id: saved.id });

        demo.update_in(|view, window, cx| {
            view.select_project(ProjectKey::new("ARCH"), ProjectPreset::All, window, cx)
        });
        stored_last_view(&mut demo, project_view("ARCH", ProjectScreen::AllIssues));
    }

    /// Quit with a project's In progress list open, and it is open again after a restart,
    /// its project expanded in the sidebar (#6).
    #[gpui::test]
    fn the_last_project_view_reopens_after_a_restart(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.select_project(
                ProjectKey::new("PLAT"),
                ProjectPreset::InProgress,
                window,
                cx,
            )
        });
        stored_last_view(&mut demo, project_view("PLAT", ProjectScreen::InProgress));

        let mut restarted = restart(cx, demo);
        wait_for_start_on(
            &mut restarted,
            ActiveView::Project {
                key: ProjectKey::new("PLAT"),
                preset: ProjectPreset::InProgress,
            },
        );
        restarted.read(|view| {
            assert!(view.expanded_projects.contains(&ProjectKey::new("PLAT")));
            assert_eq!(view.status_filter, "In Progress");
            assert_eq!(view.error_banner, None);
        });
    }

    /// Releases, Hierarchy and My Work reopen on start when they were the last view (#6).
    #[gpui::test]
    fn releases_hierarchy_and_my_work_reopen_on_start(cx: &mut TestAppContext) {
        for (last, expected) in [
            (
                project_view("INT", ProjectScreen::Releases),
                ActiveView::Releases(ProjectKey::new("INT")),
            ),
            (
                project_view("PLAT", ProjectScreen::Hierarchy),
                ActiveView::Hierarchy(ProjectKey::new("PLAT")),
            ),
            (LastView::MyWork, ActiveView::MyWork),
        ] {
            let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
                prefs.last_view = Some(last.clone());
            });
            wait_for_start_on(&mut demo, expected.clone());
            if let LastView::Project { key, .. } = &last {
                assert!(demo.read(|view| view.expanded_projects.contains(key)));
            }
            assert_eq!(demo.read(|view| view.error_banner.clone()), None);
        }
    }

    /// A saved view reopens on start while it exists; once deleted, start-up opens the first
    /// project instead, with no error (#6).
    #[gpui::test]
    fn a_saved_view_reopens_on_start_only_while_it_exists(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let first = demo.read(|view| view.projects[0].key.clone());
        let saved = store_saved_view(&mut demo);
        demo.update_in(|view, window, cx| view.open_saved_view(&saved, window, cx));
        stored_last_view(
            &mut demo,
            LastView::SavedView {
                id: saved.id.clone(),
            },
        );

        let mut restarted = restart(cx, demo);
        restarted.run_until("the saved view to reopen", |view| {
            matches!(&view.active_view, ActiveView::SavedView { id, .. } if id == &saved.id)
                && view.busy_label.is_none()
        });

        let service = restarted.read(|view| view.service.clone());
        restarted
            .runtime
            .block_on(service.delete_saved_view(&saved.id))
            .expect("delete the saved view");
        let mut restarted = restart(cx, restarted);
        wait_for_start_on(
            &mut restarted,
            ActiveView::Project {
                key: first,
                preset: ProjectPreset::All,
            },
        );
        assert_eq!(restarted.read(|view| view.error_banner.clone()), None);
    }

    /// A start-up whose project listing fails opens My Work, but keeps the stored last view:
    /// the failure says nothing about whether that view is gone, so the next start reopens it
    /// (#6).
    #[gpui::test]
    fn a_failed_project_listing_at_start_keeps_the_last_view(cx: &mut TestAppContext) {
        let hierarchy = project_view("PLAT", ProjectScreen::Hierarchy);
        let stored = hierarchy.clone();
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, move |prefs| {
            prefs.last_view = Some(stored);
        });
        wait_for_start_on(&mut demo, ActiveView::Hierarchy(ProjectKey::new("PLAT")));
        allow_offline_reads(&mut demo, false);
        go_offline(&mut demo);

        demo.update_in(|view, window, cx| view.bootstrap_load(None, window, cx));
        demo.run_until("the failed listing", |view| {
            view.projects_error.is_some()
                && view.busy_label.is_none()
                && view.active_view == ActiveView::MyWork
        });

        // A save made after the failed start lands after any save the start made.
        let density = demo.read(|view| view.density);
        demo.update_in(|view, window, cx| view.toggle_density(window, cx));
        let stored = stored_preferences_when(&mut demo, "the later save", |prefs| {
            prefs.density != density
        });
        assert_eq!(stored.last_view, Some(hierarchy));
    }

    /// The demo workspace and a connected site each reopen their own last view when switched
    /// back to (#6).
    #[gpui::test]
    fn each_site_reopens_its_own_last_view(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.select_project(
                ProjectKey::new("PLAT"),
                ProjectPreset::InProgress,
                window,
                cx,
            )
        });
        stored_last_view(&mut demo, project_view("PLAT", ProjectScreen::InProgress));

        let server = mock_live_site(&demo, LiveSite::default());
        connect_from_settings(&mut demo, &server);
        demo.update_in(|view, window, cx| {
            view.open_hierarchy(ProjectKey::new("ARCH"), None, window, cx)
        });
        stored_last_view(&mut demo, project_view("ARCH", ProjectScreen::Hierarchy));

        demo.cx.dispatch_action(UseDemoWorkspace);
        demo.run_until("the demo's last view", |view| {
            view.connection.as_ref().is_some_and(|c| c.is_demo)
                && view.busy_label.is_none()
                && view.active_view
                    == ActiveView::Project {
                        key: ProjectKey::new("PLAT"),
                        preset: ProjectPreset::InProgress,
                    }
        });

        // Not `connect_from_settings`, which waits for an issue list the Hierarchy does not load.
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);
        demo.update_in(|view, window, cx| view.connect_jira_from_settings(window, cx));
        demo.run_until("the live site's last view", |view| {
            view.connection.as_ref().is_some_and(|c| !c.is_demo)
                && view.busy_label.is_none()
                && view.active_view == ActiveView::Hierarchy(ProjectKey::new("ARCH"))
        });
    }

    /// A last view whose project is no longer listed falls back to the first project with no
    /// error; with no last view, a stored project key that is listed opens that project, and
    /// one that is not falls back too (#6).
    #[gpui::test]
    fn a_last_project_no_longer_listed_falls_back_to_the_first(cx: &mut TestAppContext) {
        let first = ActiveView::Project {
            key: ProjectKey::new("ARCH"),
            preset: ProjectPreset::All,
        };
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.last_view = Some(project_view("GONE", ProjectScreen::Hierarchy));
        });
        wait_for_start_on(&mut demo, first.clone());
        assert_eq!(demo.read(|view| view.error_banner.clone()), None);

        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.selected_project_key = Some(ProjectKey::new("PLAT"));
        });
        wait_for_start_on(
            &mut demo,
            ActiveView::Project {
                key: ProjectKey::new("PLAT"),
                preset: ProjectPreset::All,
            },
        );

        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.selected_project_key = Some(ProjectKey::new("GONE"));
        });
        wait_for_start_on(&mut demo, first);
    }

    /// How many quick lookups and content searches have reached the service so far.
    fn searches_run(demo: &mut DemoWorkspace) -> usize {
        demo.read(|view| view.searches_run.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Waits until the Tokio worker has run every task queued before now, so a search started
    /// without a delay has reached the service.
    fn drain_tokio(demo: &DemoWorkspace) {
        let (tx, rx) = std::sync::mpsc::channel();
        demo.runtime.spawn(async move {
            let _ = tx.send(());
        });
        rx.recv_timeout(DemoWorkspace::WAIT_LIMIT)
            .expect("the tokio worker runs");
    }

    /// Types `text` into the focused input a character at a time, faster than
    /// [`SEARCH_DELAY`]: after each character the GPUI tasks run and the Tokio worker is
    /// drained, so a search started at once would reach the service before the next one.
    fn type_quickly(demo: &mut DemoWorkspace, text: &str) {
        for ch in text.chars() {
            demo.cx.simulate_input(&ch.to_string());
            demo.cx.run_until_parked();
            drain_tokio(demo);
        }
    }

    /// Opens content search in `mode` and waits for the search its opening runs.
    fn open_content_search_in(demo: &mut DemoWorkspace, mode: ContentSearchMode) {
        demo.update(|view| view.content_search_mode = mode);
        demo.press("secondary-shift-f");
        drain_tokio(demo);
        demo.run_until("the opening search", |view| !view.search_pending);
    }

    /// Typing a word quickly into live content search sends one Jira search, for the whole
    /// word, not one a letter (#120).
    #[gpui::test]
    fn typing_in_live_content_search_sends_one_jira_search(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_content_search_in(&mut demo, ContentSearchMode::LiveJql);
        let before = searches_run(&mut demo);

        type_quickly(&mut demo, "event");
        demo.run_until("the live search for the word", |view| {
            view.live_search_jql.contains("text ~ \"event\"")
        });

        assert_eq!(
            searches_run(&mut demo) - before,
            1,
            "one search for the word"
        );
        demo.read(|view| assert!(!view.live_search_issues.is_empty()));
    }

    /// Typing a word quickly into local content search runs one search, for the whole word
    /// (#120).
    #[gpui::test]
    fn typing_in_local_content_search_runs_one_search(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_content_search_in(&mut demo, ContentSearchMode::LocalFts5);
        let before = searches_run(&mut demo);

        type_quickly(&mut demo, "event");
        demo.run_until("the local search for the word", |view| {
            view.content_search_response
                .as_ref()
                .is_some_and(|response| response.query == "event")
        });

        assert_eq!(
            searches_run(&mut demo) - before,
            1,
            "one search for the word"
        );
    }

    /// Enter in content search searches at once, without waiting for the typing delay, and
    /// the search waiting for it is not run as well (#120).
    #[gpui::test]
    fn enter_in_content_search_searches_at_once(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_content_search_in(&mut demo, ContentSearchMode::LiveJql);
        let before = searches_run(&mut demo);
        type_quickly(&mut demo, "event");
        assert_eq!(searches_run(&mut demo), before, "typing waits");

        demo.cx.simulate_keystrokes("enter");
        demo.cx.run_until_parked();
        drain_tokio(&demo);
        assert_eq!(
            searches_run(&mut demo) - before,
            1,
            "Enter searches at once"
        );

        demo.run_until("the live search for the word", |view| {
            view.live_search_jql.contains("text ~ \"event\"") && !view.search_pending
        });
        assert_eq!(searches_run(&mut demo) - before, 1, "and only once");
    }

    /// While content search waits for typing to pause, and until its results arrive, it says
    /// it is searching, so the results shown are not taken for those of the text in the box.
    #[gpui::test]
    fn content_search_says_it_is_searching_while_it_waits(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_content_search_in(&mut demo, ContentSearchMode::LocalFts5);
        assert!(!rendered(&mut demo, "cs-searching"));

        type_quickly(&mut demo, "event");
        assert!(
            rendered(&mut demo, "cs-searching"),
            "searching while it waits"
        );

        demo.run_until("the search for the word", |view| {
            view.content_search_response
                .as_ref()
                .is_some_and(|response| response.query == "event")
        });
        assert!(!rendered(&mut demo, "cs-searching"));
    }

    /// Typing an issue key quickly into quick lookup runs one lookup, and Enter straight after
    /// opens the issue typed, not the first of the hits listed for the text before (#120).
    #[gpui::test]
    fn enter_straight_after_typing_in_quick_lookup_opens_what_was_typed(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_quick_lookup_with_hits(&mut demo);
        drain_tokio(&demo);
        let (first_hit, wanted) = demo.read(|view| {
            let last = view.issues.last().map(|i| i.key.clone());
            (
                view.quick_lookup_hits[0].key.clone(),
                last.expect("listed issues"),
            )
        });
        assert_ne!(first_hit, wanted);
        let before = searches_run(&mut demo);

        type_quickly(&mut demo, wanted.as_str());
        assert!(
            rendered(&mut demo, "ql-searching"),
            "searching while it waits"
        );
        demo.press("enter");
        demo.run_until("the typed issue to open", |view| {
            view.active_tab_key.as_ref() == Some(&wanted)
        });

        demo.read(|view| assert_eq!(view.overlay, ActiveOverlay::None));
        assert_eq!(
            searches_run(&mut demo) - before,
            1,
            "one lookup for the key"
        );
    }

    /// Typing quickly into quick lookup runs one lookup, for the whole text (#120).
    #[gpui::test]
    fn typing_in_quick_lookup_runs_one_lookup(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_quick_lookup_with_hits(&mut demo);
        drain_tokio(&demo);
        let wanted = demo.read(|view| view.issues.last().map(|i| i.key.clone()).expect("issues"));
        let before = searches_run(&mut demo);

        type_quickly(&mut demo, wanted.as_str());
        demo.run_until("the lookup for the key", |view| {
            view.quick_lookup_hits.first().map(|i| &i.key) == Some(&wanted) && !view.search_pending
        });

        assert_eq!(
            searches_run(&mut demo) - before,
            1,
            "one lookup for the key"
        );
        assert!(!rendered(&mut demo, "ql-searching"));
    }

    /// Mutates the workspace view and redraws it, for arranging state that changes what renders.
    fn update_and_redraw(demo: &mut DemoWorkspace, f: impl FnOnce(&mut WorkspaceView)) {
        let view = demo.view.clone();
        demo.cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                f(view);
                cx.notify();
            })
        });
        demo.cx.run_until_parked();
    }

    /// Moves keyboard focus into the text input chosen by `input`.
    fn focus_input(
        demo: &mut DemoWorkspace,
        input: impl FnOnce(&WorkspaceView) -> Entity<InputState>,
    ) {
        let input = demo.read(input);
        demo.cx.update(|window, cx| {
            let handle = input.focus_handle(cx);
            window.focus(&handle, cx);
        });
        demo.cx.run_until_parked();
    }

    /// Waits for start-up, then selects the second list row, so that an `enter` reaching
    /// [`WorkspaceView::on_open_selected`] would visibly open a different issue.
    fn select_second_row(demo: &mut DemoWorkspace) -> (Option<IssueKey>, Generation) {
        wait_for_workspace_loaded(demo);
        demo.update(|view| view.selected_index = Some(1));
        demo.read(|view| (view.active_tab_key.clone(), view.detail_generation))
    }

    #[gpui::test]
    fn content_search_enter_leaves_the_issue_list_alone(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let before = select_second_row(&mut demo);
        demo.press("secondary-shift-f");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::ContentSearch);

        demo.press("enter");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::ContentSearch);
        assert_eq!(
            demo.read(|view| (view.active_tab_key.clone(), view.detail_generation)),
            before,
            "enter in content search should not open the issue selected behind the overlay"
        );
    }

    #[gpui::test]
    fn settings_enter_leaves_the_issue_list_alone(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let before = select_second_row(&mut demo);
        demo.press("secondary-,");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);

        demo.press("enter");
        assert_eq!(
            demo.read(|view| (view.active_tab_key.clone(), view.detail_generation)),
            before,
            "enter with settings open should not open the issue selected behind the overlay"
        );

        focus_input(&mut demo, |view| view.settings_url_input.clone());
        demo.press("enter");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert_eq!(
            demo.read(|view| (view.active_tab_key.clone(), view.detail_generation)),
            before,
            "enter in a settings field should not open the issue selected behind the overlay"
        );
    }

    #[gpui::test]
    fn jql_enter_runs_the_query_without_opening_the_selected_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let before = select_second_row(&mut demo);
        update_and_redraw(&mut demo, |view| view.show_jql_bar = true);
        focus_input(&mut demo, |view| view.jql_input.clone());
        let jql = demo.read(|view| view.jql_input.clone());
        let jql = demo.cx.update(|_, cx| jql.read(cx).value().to_string());
        assert!(
            !jql.trim().is_empty(),
            "the JQL bar should hold the view's query"
        );

        demo.press("enter");

        assert_eq!(
            demo.read(|view| view.active_view.clone()),
            ActiveView::CustomJql(jql),
            "enter in the JQL bar should still run the query"
        );
        demo.run_until("the JQL results", |view| view.busy_label.is_none());
        assert_eq!(
            demo.read(|view| (view.active_tab_key.clone(), view.detail_generation)),
            before,
            "enter in the JQL bar should not open the selected issue"
        );
    }

    #[gpui::test]
    fn summary_enter_keeps_editing_the_open_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let before = select_second_row(&mut demo);
        update_and_redraw(&mut demo, |view| view.editing_summary = true);
        focus_input(&mut demo, |view| view.summary_input.clone());

        demo.press("enter");

        assert!(
            demo.read(|view| view.editing_summary),
            "enter in the summary field should not leave edit mode"
        );
        assert_eq!(
            demo.read(|view| (view.active_tab_key.clone(), view.detail_generation)),
            before,
            "enter in the summary field should not open the selected list issue"
        );
    }

    /// Whether the list row for `key` was laid out in the last frame.
    fn row_rendered(demo: &mut DemoWorkspace, key: &str) -> bool {
        let selector: &'static str = format!("issue-row-{key}").leak();
        demo.cx.debug_bounds(selector).is_some()
    }

    /// The local filter's matching rule, stated independently of the view's implementation.
    fn local_filter_matches(issue: &Issue, query: &str) -> bool {
        [
            Some(issue.key.as_str()),
            Some(issue.summary.as_str()),
            Some(issue.status.name.as_str()),
            issue.assignee.as_ref().map(|a| a.display_name.as_str()),
        ]
        .into_iter()
        .flatten()
        .any(|field| field.to_lowercase().contains(query))
    }

    /// Query typed into the local filter by the filtering tests; matches some, not all, issues.
    const FILTER_QUERY: &str = "done";

    /// Waits for start-up, types [`FILTER_QUERY`] into the local filter through its shortcut and
    /// returns the keys of the loaded issues it should leave in the list, in list order.
    fn type_local_filter(demo: &mut DemoWorkspace) -> Vec<IssueKey> {
        wait_for_workspace_loaded(demo);
        let expected: Vec<IssueKey> = demo.read(|view| {
            view.issues
                .iter()
                .filter(|issue| local_filter_matches(issue, FILTER_QUERY))
                .map(|issue| issue.key.clone())
                .collect()
        });
        let total = demo.read(|view| view.issues.len());
        assert!(
            expected.len() >= 2 && expected.len() < total,
            "the demo list should have some, but not all, issues matching {FILTER_QUERY:?}"
        );
        demo.press("secondary-f");
        demo.cx.simulate_input(FILTER_QUERY);
        demo.cx.run_until_parked();
        expected
    }

    /// Asserts that exactly the `expected` issues are listed, in that order.
    fn assert_listed(demo: &mut DemoWorkspace, expected: &[IssueKey], context: &str) {
        let listed: Vec<IssueKey> = demo.read(|view| {
            (0..view.filtered_len())
                .filter_map(|pos| view.filtered_issue(pos).map(|issue| issue.key.clone()))
                .collect()
        });
        assert_eq!(listed, expected, "{context}");
        let issues: Vec<IssueKey> =
            demo.read(|view| view.issues.iter().map(|issue| issue.key.clone()).collect());
        for key in issues {
            assert_eq!(
                row_rendered(demo, key.as_str()),
                expected.contains(&key),
                "{context}: row {key} drawn"
            );
        }
    }

    #[gpui::test]
    fn local_filter_shortcut_focuses_a_visible_input(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        demo.press("secondary-f");
        demo.cx.simulate_input("plat");
        demo.cx.run_until_parked();

        let input = demo.read(|view| view.local_filter_input.clone());
        assert_eq!(
            demo.cx.update(|_, cx| input.read(cx).value().to_string()),
            "plat",
            "secondary-f should focus a rendered local filter that accepts typing"
        );
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    }

    #[gpui::test]
    fn local_filter_sits_on_the_chip_row_without_wrapping_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        let filter = demo
            .cx
            .debug_bounds("local-filter")
            .expect("local filter drawn");
        let row = demo
            .cx
            .debug_bounds("list-chip-row")
            .expect("chip row drawn");

        assert!(
            row.contains(&filter.center()),
            "the filter belongs to the chip row"
        );
        assert!(
            row.size.height < px(40.0),
            "the chip row should stay on one line, not {:?}",
            row.size.height
        );
    }

    #[test]
    fn status_type_and_sort_chips_apply_to_project_lists_only() {
        let project = ActiveView::Project {
            key: ProjectKey::new("ARCH"),
            preset: ProjectPreset::All,
        };
        assert_eq!(list_chips_unavailable_reason(&project), None);
        for view in [
            ActiveView::MyWork,
            ActiveView::Recent,
            ActiveView::Favourites,
            ActiveView::SavedView {
                id: SavedViewId::new("v1"),
                name: "Mine".into(),
                jql: "assignee = currentUser()".into(),
            },
            ActiveView::CustomJql("project = ARCH".into()),
        ] {
            let reason = list_chips_unavailable_reason(&view);
            assert!(
                reason.is_some_and(|r| r.contains("project lists")),
                "{view:?}: {reason:?}"
            );
        }
    }

    #[gpui::test]
    fn on_my_work_the_type_chip_is_replaced_by_its_reason(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(rendered(&mut demo, "chip-type"), "shown on a project list");
        assert!(!rendered(&mut demo, "list-chips-project-only"));

        demo.update_in(|view, window, cx| {
            view.type_filter = "Bug".into();
            view.select_my_work(window, cx);
        });
        demo.run_until("My Work to be listed", |view| {
            view.busy_label.is_none()
                && view
                    .listed_request
                    .as_ref()
                    .is_some_and(|r| r.view == ActiveView::MyWork)
        });

        for chip in ["chip-status", "chip-type", "sort-cycle"] {
            assert!(!rendered(&mut demo, chip), "{chip} is shown on My Work");
        }
        assert!(rendered(&mut demo, "list-chips-project-only"));
        assert!(
            rendered(&mut demo, "chip-jql"),
            "the JQL chip still applies"
        );
        assert!(
            rendered(&mut demo, "local-filter"),
            "the filter still applies"
        );
    }

    #[gpui::test]
    fn local_filter_narrows_the_list_and_survives_a_reload(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let expected = type_local_filter(&mut demo);
        assert_listed(&mut demo, &expected, "after typing the filter");

        // With no issue open, a reload opens the first row the filter leaves in the list.
        demo.update(|view| {
            view.open_tabs.clear();
            view.active_tab_key = None;
        });
        let view = demo.view.clone();
        demo.cx.update(|window, cx| {
            view.update(cx, |view, cx| view.load_active_view(None, window, cx))
        });
        demo.run_until("the reload", |view| {
            view.busy_label.is_none() && view.active_tab_key.is_some()
        });

        assert_listed(&mut demo, &expected, "after reloading the issues");
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            expected.first().cloned(),
            "a reload should open the first filtered row"
        );
    }

    #[gpui::test]
    fn an_edited_issue_leaves_the_filtered_list_when_it_stops_matching(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let mut expected = type_local_filter(&mut demo);
        let edited = expected.remove(0);
        let mut updated = demo.read(|view| {
            view.issues
                .iter()
                .find(|issue| issue.key == edited)
                .cloned()
                .expect("edited issue loaded")
        });
        updated.status.name = "In Progress".into();
        assert!(!local_filter_matches(&updated, FILTER_QUERY));

        update_and_redraw(&mut demo, |view| view.replace_issue_in_state(updated));

        assert_listed(&mut demo, &expected, "after the edit");
    }

    #[gpui::test]
    fn arrow_keys_and_enter_follow_the_filtered_rows(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let expected = type_local_filter(&mut demo);
        let workspace = demo.read(|view| view.focus_handle.clone());
        demo.cx.update(|window, cx| window.focus(&workspace, cx));
        demo.update(|view| view.selected_index = Some(0));

        demo.press("down");
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(expected[1].clone()),
            "down should open the next filtered row"
        );
        demo.press("up");
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(expected[0].clone()),
            "up should open the previous filtered row"
        );
        demo.update(|view| view.selected_index = Some(1));
        demo.press("enter");
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(expected[1].clone()),
            "enter should open the selected filtered row"
        );
    }

    /// Selects the row at `pos` of the whole list, before the local filter is typed.
    fn select_unfiltered_row(demo: &mut DemoWorkspace, pos: usize) {
        demo.update(|view| view.selected_index = Some(pos));
    }

    #[gpui::test]
    fn filtering_keeps_the_selected_issue_when_it_is_still_listed(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // The last matching issue sits further down the whole list than in the filtered one.
        let (kept, pos) = demo.read(|view| {
            view.issues
                .iter()
                .enumerate()
                .filter(|(_, issue)| local_filter_matches(issue, FILTER_QUERY))
                .map(|(pos, issue)| (issue.key.clone(), pos))
                .next_back()
                .expect("a matching issue")
        });
        select_unfiltered_row(&mut demo, pos);
        let expected = type_local_filter(&mut demo);
        let filtered_pos = expected
            .iter()
            .position(|key| key == &kept)
            .expect("still listed");
        assert_ne!(filtered_pos, pos, "the filter moves the selected row up");

        assert_eq!(demo.read(|view| view.selected_index), Some(filtered_pos));
        let workspace = demo.read(|view| view.focus_handle.clone());
        demo.cx.update(|window, cx| window.focus(&workspace, cx));
        demo.press("enter");
        demo.run_until("the issue to open", |view| view.busy_label.is_none());
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(kept),
            "enter should open the issue that was selected before filtering"
        );
    }

    #[gpui::test]
    fn filtering_out_the_selected_issue_selects_a_listed_row(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let pos = demo.read(|view| {
            view.issues
                .iter()
                .rposition(|issue| !local_filter_matches(issue, FILTER_QUERY))
                .expect("an issue the filter hides")
        });
        select_unfiltered_row(&mut demo, pos);
        let expected = type_local_filter(&mut demo);
        assert!(
            pos >= expected.len(),
            "the old row is past the filtered list"
        );

        // Each typed character narrows the list, so the row it lands on depends on the
        // filters on the way; it must be one that is listed.
        let selected = demo
            .read(|view| view.selected_index)
            .expect("a row stays selected");
        assert!(
            selected < expected.len(),
            "the selection {selected} is clamped to the {} listed rows",
            expected.len()
        );
        let workspace = demo.read(|view| view.focus_handle.clone());
        demo.cx.update(|window, cx| window.focus(&workspace, cx));
        demo.press("enter");
        demo.run_until("the issue to open", |view| view.busy_label.is_none());
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(expected[selected].clone()),
            "enter should open the selected row without pressing down first"
        );
        demo.press("shift-f10");
        assert_eq!(
            demo.read(|view| view.row_menu.as_ref().map(|m| m.issue_key.clone())),
            Some(expected[selected].clone()),
            "shift-f10 should open the selected row's menu"
        );
    }

    #[gpui::test]
    fn a_filter_that_hides_every_row_clears_the_selection(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        select_unfiltered_row(&mut demo, 1);
        demo.press("secondary-f");
        demo.cx.simulate_input("no issue matches this");
        demo.cx.run_until_parked();

        assert_eq!(demo.read(|view| view.filtered_len()), 0);
        assert_eq!(demo.read(|view| view.selected_index), None);
    }

    #[gpui::test]
    fn a_reload_keeps_the_selected_issue_where_it_moved(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let (selected, mut reordered) =
            demo.read(|view| (view.issues[1].key.clone(), view.issues.clone()));
        select_unfiltered_row(&mut demo, 1);
        reordered.rotate_left(1);
        let moved_to = reordered
            .iter()
            .position(|issue| issue.key == selected)
            .expect("still listed");
        assert_ne!(moved_to, 1);

        update_and_redraw(&mut demo, |view| view.set_issues(reordered));

        assert_eq!(demo.read(|view| view.selected_index), Some(moved_to));
    }

    #[gpui::test]
    fn a_page_that_repeats_listed_issues_does_not_add_them_twice(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let listed: Vec<IssueId> =
            demo.read(|view| view.issues.iter().map(|i| i.id.clone()).collect());

        // The demo's page token is an offset, so offset 1 repeats every listed issue but one.
        demo.update_in(|view, window, cx| {
            view.load_active_view(Some("1".into()), window, cx);
        });
        demo.run_until("the next page to be appended", |view| {
            view.busy_label.is_none()
        });

        let ids: Vec<IssueId> =
            demo.read(|view| view.issues.iter().map(|i| i.id.clone()).collect());
        assert_eq!(ids, listed, "each issue is listed once, in its first place");
        assert_eq!(demo.read(|view| view.filtered_len()), listed.len());
    }

    #[gpui::test]
    fn a_long_list_lays_out_only_the_rows_in_view(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let template = demo.read(|view| view.issues[0].clone());
        let synthetic: Vec<Issue> = (0..700)
            .map(|n| Issue {
                id: IssueId::new(format!("syn-{n}")),
                key: IssueKey::new(format!("SYN-{n}")),
                summary: format!("Synthetic issue {n}"),
                ..template.clone()
            })
            .collect();

        update_and_redraw(&mut demo, |view| view.set_issues(synthetic));

        assert_eq!(demo.read(|view| view.filtered_len()), 700);
        assert!(row_rendered(&mut demo, "SYN-0"), "the first row is in view");
        assert!(
            !row_rendered(&mut demo, "SYN-699"),
            "rows out of view are not laid out"
        );
        let drawn = (0..700)
            .filter(|n| row_rendered(&mut demo, &format!("SYN-{n}")))
            .count();
        assert!(
            drawn < 60,
            "only rows near the viewport are laid out, not {drawn}"
        );
    }

    #[gpui::test]
    fn redrawing_does_not_reapply_the_local_filter(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let before = demo.read(|view| view.filter_recomputes.get());

        update_and_redraw(&mut demo, |_| {});
        update_and_redraw(&mut demo, |_| {});

        assert_eq!(
            demo.read(|view| view.filter_recomputes.get()),
            before,
            "a redraw with unchanged issues and filter should reuse the filtered rows"
        );
    }

    #[gpui::test]
    fn quick_lookup_escape_closes_and_shortcut_reopens_without_a_click(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);

        demo.press("escape");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::None,
            "escape should close quick lookup"
        );

        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should reopen quick lookup after escape closed it"
        );
    }

    /// The widget theme's mode and name, and the palette the workspace paints with.
    fn shown_theme(demo: &mut DemoWorkspace) -> (ThemeMode, String, Palette) {
        let view = demo.view.clone();
        demo.cx.update(|_, cx| {
            let theme = Theme::global(cx);
            (
                theme.mode,
                theme.theme_name().to_string(),
                view.read(cx).palette(cx),
            )
        })
    }

    fn dark_theme() -> (ThemeMode, String, Palette) {
        (
            ThemeMode::Dark,
            "Rusty Jira Dark".to_owned(),
            Palette::dark(),
        )
    }

    fn light_theme() -> (ThemeMode, String, Palette) {
        (
            ThemeMode::Light,
            "Rusty Jira Light".to_owned(),
            Palette::light(),
        )
    }

    /// Waits until the demo tenant's stored preferences satisfy `condition`, and returns them.
    fn stored_preferences_when(
        demo: &mut DemoWorkspace,
        waiting_for: &str,
        condition: impl Fn(&WorkspacePreferences) -> bool,
    ) -> WorkspacePreferences {
        let service = demo.read(|view| view.service.clone());
        let deadline = Instant::now() + DemoWorkspace::WAIT_LIMIT;
        loop {
            demo.cx.run_until_parked();
            let prefs = demo
                .runtime
                .block_on(service.load_preferences())
                .expect("load preferences");
            if condition(&prefs) {
                return prefs;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {waiting_for}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    fn no_stored_theme_opens_dark_in_widgets_and_palette(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        assert_eq!(shown_theme(&mut demo), dark_theme());
    }

    #[gpui::test]
    fn stored_light_theme_opens_light_in_widgets_and_palette(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_theme(cx, Some(ThemePreference::Light));
        wait_for_workspace_loaded(&mut demo);

        assert_eq!(shown_theme(&mut demo), light_theme());
    }

    /// The test window reports a light appearance and the default preference is dark, so a
    /// light workspace shows the stored `System` preference was followed. A later appearance
    /// change cannot be simulated from outside gpui (its test window is crate-private).
    #[gpui::test]
    fn stored_system_theme_follows_the_window_appearance(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_theme(cx, Some(ThemePreference::System));
        wait_for_workspace_loaded(&mut demo);

        assert_eq!(shown_theme(&mut demo), light_theme());
    }

    #[gpui::test]
    fn theme_toggle_switches_widgets_and_palette_and_stores_the_choice(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let before = stored_preferences_when(&mut demo, "stored preferences", |_| true);
        demo.press("secondary-,");

        click(&mut demo, "set-theme-toggle".to_owned());
        assert_eq!(shown_theme(&mut demo), light_theme(), "toggle from dark");
        let saved = stored_preferences_when(&mut demo, "light to be stored", |prefs| {
            prefs.theme == ThemePreference::Light
        });
        assert_eq!(
            saved,
            WorkspacePreferences {
                theme: ThemePreference::Light,
                ..before.clone()
            },
            "only the theme preference should change"
        );

        click(&mut demo, "set-theme-toggle".to_owned());
        assert_eq!(shown_theme(&mut demo), dark_theme(), "toggle from light");
        stored_preferences_when(&mut demo, "dark to be stored", |prefs| {
            prefs.theme == ThemePreference::Dark
        });
    }

    /// The test window reports a light appearance and the workspace opens dark, so choosing
    /// `System` shows it is followed as well as stored.
    #[gpui::test]
    fn choosing_system_theme_stores_it_and_follows_the_window_appearance(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert_eq!(shown_theme(&mut demo), dark_theme());
        demo.press("secondary-,");

        click(&mut demo, "set-theme-system".to_owned());

        assert_eq!(shown_theme(&mut demo), light_theme());
        stored_preferences_when(&mut demo, "system to be stored", |prefs| {
            prefs.theme == ThemePreference::System
        });
        assert_eq!(
            demo.read(|view| view.theme_preference),
            ThemePreference::System
        );
    }

    /// Gives the workspace an open tab with unsaved edits, as typing into the inspector does.
    fn open_dirty_tab(demo: &mut DemoWorkspace) {
        demo.update(|view| {
            view.open_tabs.push(OpenIssueTab {
                key: IssueKey::new("ARCH-124"),
                summary: "Design event integration for the order lifecycle".into(),
                dirty: true,
                draft: None,
                conflict: None,
                unavailable: false,
            });
        });
    }

    /// Whether the workspace window is still open.
    fn window_open(demo: &DemoWorkspace) -> bool {
        !demo.cx.windows().is_empty()
    }

    #[gpui::test]
    fn closing_the_window_without_unsaved_edits_closes_at_once(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        assert!(demo.cx.simulate_close(), "the window should close");
        assert!(!demo.cx.has_pending_prompt(), "nothing should be asked");
    }

    #[gpui::test]
    fn closing_the_window_with_unsaved_edits_asks_and_cancel_keeps_them(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_dirty_tab(&mut demo);

        let closed = demo.cx.simulate_close();
        assert!(
            demo.cx.has_pending_prompt(),
            "closing with unsaved edits should ask first"
        );
        assert!(!closed, "the window should stay open while asking");

        demo.cx.simulate_prompt_answer("Cancel");
        demo.cx.run_until_parked();
        assert!(window_open(&demo), "Cancel should keep the window");
        assert!(
            demo.read(|view| view.open_tabs.iter().any(|tab| tab.dirty)),
            "Cancel should keep the unsaved edits"
        );
    }

    #[gpui::test]
    fn closing_the_window_with_unsaved_edits_closes_once_discarded(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_dirty_tab(&mut demo);

        demo.cx.simulate_close();
        assert!(demo.cx.has_pending_prompt(), "closing should ask first");
        demo.cx.simulate_prompt_answer("Discard and Close");
        demo.cx.run_until_parked();

        assert!(!window_open(&demo), "Discard should close the window");
    }

    #[gpui::test]
    fn quit_without_unsaved_edits_closes_the_window_at_once(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        demo.press("secondary-q");

        assert!(!demo.cx.has_pending_prompt(), "nothing should be asked");
        assert!(!window_open(&demo), "Quit should close the window");
    }

    #[gpui::test]
    fn quit_with_unsaved_edits_asks_and_cancel_keeps_them(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_dirty_tab(&mut demo);

        demo.press("secondary-q");
        assert!(
            demo.cx.has_pending_prompt(),
            "quitting with unsaved edits should ask first"
        );
        assert!(
            window_open(&demo),
            "the window should stay open while asking"
        );

        // A second Quit while asking does not ask again.
        demo.press("secondary-q");
        demo.cx.simulate_prompt_answer("Cancel");
        demo.cx.run_until_parked();
        assert!(
            !demo.cx.has_pending_prompt(),
            "only one question should be asked"
        );
        assert!(window_open(&demo), "Cancel should keep the window");
        assert!(
            demo.read(|view| view.open_tabs.iter().any(|tab| tab.dirty)),
            "Cancel should keep the unsaved edits"
        );
    }

    #[gpui::test]
    fn quit_with_an_unsubmitted_comment_asks_first(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let comment_input = demo.read(|view| view.comment_input.clone());
        demo.cx.update(|window, cx| {
            comment_input.update(cx, |input, cx| {
                input.set_value("Half-written comment", window, cx)
            })
        });
        demo.cx.run_until_parked();

        demo.press("secondary-q");

        assert!(
            demo.cx.has_pending_prompt(),
            "quitting with an unsubmitted comment should ask first"
        );
        assert!(
            window_open(&demo),
            "the window should stay open while asking"
        );
    }

    #[gpui::test]
    fn quit_with_unsaved_edits_quits_once_discarded(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_dirty_tab(&mut demo);

        demo.press("secondary-q");
        let (message, _) = demo.cx.pending_prompt().expect("quitting should ask first");
        assert!(
            message.contains("Quit"),
            "the question should be about quitting: {message}"
        );
        demo.cx.simulate_prompt_answer("Discard and Quit");
        demo.cx.run_until_parked();

        assert!(!window_open(&demo), "Discard should quit");
    }

    // -------------------------------------------------------------------------
    // Issue row context menu
    // -------------------------------------------------------------------------

    /// The position of `key` in the filtered issue list.
    fn list_position(demo: &mut DemoWorkspace, key: &str) -> usize {
        let key = IssueKey::new(key);
        demo.read(|view| {
            (0..view.filtered_len())
                .find(|&pos| view.filtered_issue(pos).map(|i| &i.key) == Some(&key))
        })
        .unwrap_or_else(|| panic!("{key} should be listed"))
    }

    /// Scrolls the issue list to `key`'s row and presses the right mouse button on it.
    fn right_click_row(demo: &mut DemoWorkspace, key: &str) {
        let pos = list_position(demo, key);
        update_and_redraw(demo, |view| {
            view.list_scroll
                .scroll_to_item(pos, gpui::ScrollStrategy::Center)
        });
        let selector: &'static str = format!("issue-row-{key}").leak();
        let bounds = demo
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        demo.cx.simulate_mouse_down(
            bounds.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::none(),
        );
        demo.cx.run_until_parked();
    }

    /// The issue the open row menu acts on, if a row menu is open.
    fn row_menu_issue(demo: &mut DemoWorkspace) -> Option<IssueKey> {
        demo.read(|view| view.row_menu.as_ref().map(|menu| menu.issue_key.clone()))
    }

    /// Whether keyboard focus is on the workspace itself.
    fn workspace_focused(demo: &mut DemoWorkspace) -> bool {
        let view = demo.view.clone();
        demo.cx
            .update(|window, cx| view.read(cx).focus_handle.is_focused(window))
    }

    /// Waits until the hierarchy for `project` has loaded.
    fn wait_for_hierarchy(demo: &mut DemoWorkspace, project: &str) {
        let project = ProjectKey::new(project);
        demo.run_until("the hierarchy to load", |view| {
            view.active_view == ActiveView::Hierarchy(project.clone())
                && view.hierarchy_state.fetched_at.is_some()
                && view.busy_label.is_none()
        });
    }

    // ---------------------------------------------------------------------
    // New issue (#107)
    // ---------------------------------------------------------------------

    /// Presses the right mouse button on `project`'s header in the sidebar.
    fn right_click_project(demo: &mut DemoWorkspace, project: &str) {
        let selector: &'static str = format!("proj-hdr-{project}").leak();
        let bounds = demo
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        demo.cx.simulate_mouse_down(
            bounds.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::none(),
        );
        demo.cx.run_until_parked();
    }

    /// The project the New issue form is open for, if it is open.
    fn new_issue_project(demo: &mut DemoWorkspace) -> Option<ProjectKey> {
        demo.read(|view| {
            (view.overlay == ActiveOverlay::NewIssue)
                .then(|| view.new_issue.as_ref().map(|f| f.project.clone()))
                .flatten()
        })
    }

    /// Waits until the open form has listed its issue types and loaded the chosen type's
    /// fields.
    fn wait_for_new_issue_form(demo: &mut DemoWorkspace) {
        demo.run_until("the New issue form to load", |view| {
            view.new_issue
                .as_ref()
                .is_some_and(|f| matches!(f.types, Some(Ok(_))) && matches!(f.plan, Some(Ok(_))))
        });
    }

    /// The New issue form's summary, description and labels as typed.
    fn new_issue_texts(demo: &mut DemoWorkspace) -> (String, String, String) {
        let mut texts = Default::default();
        demo.update_in(|view, _, cx| {
            let form = view.new_issue.as_ref().expect("form open");
            texts = (
                form.summary_input.read(cx).value().to_string(),
                form.description_input.read(cx).value().to_string(),
                form.labels_input.read(cx).value().to_string(),
            );
        });
        texts
    }

    /// Tab moves from the summary to the description and labels, and round again; Shift+Tab
    /// goes back. Tab in the description moves on rather than typing a tab (#107).
    #[gpui::test]
    fn tab_moves_through_the_new_issue_form(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-n");
        wait_for_new_issue_form(&mut demo);
        demo.cx.simulate_input("Title");
        demo.press("tab");
        demo.cx.simulate_input("Steps");
        demo.press("tab");
        demo.cx.simulate_input("ui");
        demo.press("tab");
        demo.cx.simulate_input("!");
        demo.press("shift-tab");
        demo.cx.simulate_input(" web");
        assert_eq!(
            new_issue_texts(&mut demo),
            ("Title!".to_owned(), "Steps".to_owned(), "ui web".to_owned())
        );
    }

    /// An extra required choice field takes focus with Tab, and Left and Right choose among
    /// its values, so an issue of any type can be created from the keyboard (#107).
    #[gpui::test]
    fn a_choice_field_is_set_from_the_keyboard(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-n");
        wait_for_new_issue_form(&mut demo);
        let team = FieldMeta {
            allowed_options: vec![
                AllowedValue {
                    id: "7".into(),
                    name: "Platform".into(),
                },
                AllowedValue {
                    id: "8".into(),
                    name: "Security".into(),
                },
            ],
            ..required_field("customfield_10020", "Team", "option")
        };
        demo.update_in(|view, window, cx| {
            view.apply_new_issue_fields(Ok(vec![team]), window, cx);
        });
        demo.cx.run_until_parked();
        let chosen = |demo: &mut DemoWorkspace| {
            demo.read(|view| {
                view.new_issue
                    .as_ref()
                    .and_then(|f| f.choices.get("customfield_10020").cloned())
            })
        };
        demo.press("right");
        assert_eq!(
            chosen(&mut demo),
            None,
            "Right in the summary chooses nothing"
        );
        demo.press("tab tab");
        demo.press("right");
        assert_eq!(chosen(&mut demo).as_deref(), Some("7"));
        demo.press("right");
        assert_eq!(chosen(&mut demo).as_deref(), Some("8"));
        demo.press("left");
        assert_eq!(chosen(&mut demo).as_deref(), Some("7"));
        demo.press("tab");
        demo.cx.simulate_input("Back");
        assert_eq!(new_issue_texts(&mut demo).0, "Back", "round to the summary");
    }

    fn type_new_issue_summary(demo: &mut DemoWorkspace, text: &str) {
        focus_input(demo, |view| {
            view.new_issue
                .as_ref()
                .expect("form open")
                .summary_input
                .clone()
        });
        demo.cx.simulate_input(text);
        demo.cx.run_until_parked();
    }

    fn new_issue_summary_text(demo: &mut DemoWorkspace) -> String {
        input_text(demo, |view| {
            view.new_issue
                .as_ref()
                .expect("form open")
                .summary_input
                .clone()
        })
    }

    /// Right-clicking a project offers New issue…, which opens the form for that project,
    /// offering its types but sub-tasks and choosing a standard type first.
    #[gpui::test]
    fn right_clicking_a_project_offers_a_new_issue_for_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        right_click_project(&mut demo, "PLAT");
        assert_eq!(
            demo.read(|view| view.project_menu.as_ref().map(|m| m.project.clone())),
            Some(ProjectKey::new("PLAT"))
        );

        demo.press("down enter");
        assert_eq!(new_issue_project(&mut demo), Some(ProjectKey::new("PLAT")));
        assert!(
            demo.read(|view| view.project_menu.is_none()),
            "the menu closes"
        );
        wait_for_new_issue_form(&mut demo);
        let (offered, chosen) = demo.read(|view| {
            let form = view.new_issue.as_ref().expect("form");
            let offered: Vec<String> = match &form.types {
                Some(Ok(types)) => types.iter().map(|t| t.name.clone()).collect(),
                _ => Vec::new(),
            };
            (offered, form.type_id.clone())
        });
        assert_eq!(offered, ["Epic", "Story", "Task", "Bug"]);
        assert_eq!(chosen.as_deref(), Some("story"));
        assert!(rendered(&mut demo, "new-issue-dialog"));
    }

    /// The New issue shortcut opens the form for the project on screen, with focus in the
    /// summary.
    #[gpui::test]
    fn the_new_issue_shortcut_opens_the_form_for_the_current_project(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.select_project(ProjectKey::new("INT"), ProjectPreset::All, window, cx);
        });
        demo.press("secondary-n");
        assert_eq!(new_issue_project(&mut demo), Some(ProjectKey::new("INT")));
        wait_for_new_issue_form(&mut demo);
        let summary =
            demo.read(|view| view.new_issue.as_ref().expect("form").summary_input.clone());
        let focused = demo
            .cx
            .update(|window, cx| summary.focus_handle(cx).is_focused(window));
        assert!(focused, "typing goes into the summary");
    }

    /// A bug needs a priority: submitting without one names it against the field and creates
    /// nothing. With one, the issue is created, opens in a tab and is listed in its project.
    #[gpui::test]
    fn a_new_bug_needs_a_priority_then_opens_in_a_tab(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.select_project(ProjectKey::new("ARCH"), ProjectPreset::All, window, cx);
        });
        demo.run_until("ARCH to list", |view| view.busy_label.is_none());
        demo.press("secondary-n");
        wait_for_new_issue_form(&mut demo);
        click(&mut demo, "new-issue-type-bug".into());
        wait_for_new_issue_form(&mut demo);
        type_new_issue_summary(&mut demo, "Synthetic login failure");

        demo.press("secondary-enter");
        demo.run_until("the missing priority to be named", |view| {
            view.new_issue
                .as_ref()
                .is_some_and(|f| !f.submitting && f.field_errors.contains_key("priority"))
        });
        assert!(rendered(&mut demo, "new-issue-field-error-priority"));

        click(&mut demo, "new-issue-priority-High".into());
        demo.press("secondary-enter");
        demo.run_until("the new issue to open", |view| {
            view.overlay == ActiveOverlay::None
                && view
                    .open_tabs
                    .iter()
                    .any(|t| t.summary == "Synthetic login failure")
        });
        let key = demo
            .read(|view| view.active_tab_key.clone())
            .expect("a tab");
        assert!(key.as_str().starts_with("ARCH-"), "{key}");
        demo.run_until("ARCH to list the new issue", |view| {
            view.busy_label.is_none() && view.issues.iter().any(|i| i.key == key)
        });
        assert!(demo.read(|view| view.new_issue.is_none()));
    }

    /// The type and priority can be chosen from the keyboard while typing the summary, so an
    /// issue can be created without the mouse.
    #[gpui::test]
    fn the_type_and_priority_can_be_chosen_from_the_keyboard(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-n");
        wait_for_new_issue_form(&mut demo);
        let type_id = |demo: &mut DemoWorkspace| {
            demo.read(|view| view.new_issue.as_ref().and_then(|f| f.type_id.clone()))
        };
        assert_eq!(type_id(&mut demo).as_deref(), Some("story"));
        demo.press("secondary-alt-down secondary-alt-down");
        assert_eq!(type_id(&mut demo).as_deref(), Some("bug"));
        demo.press("secondary-alt-up");
        assert_eq!(type_id(&mut demo).as_deref(), Some("task"));
        demo.press("secondary-alt-down");
        wait_for_new_issue_form(&mut demo);

        let priority = |demo: &mut DemoWorkspace| {
            demo.read(|view| view.new_issue.as_ref().and_then(|f| f.priority.clone()))
        };
        demo.press("secondary-alt-right");
        assert_eq!(priority(&mut demo).as_deref(), Some("Highest"));
        demo.press("secondary-alt-right");
        assert_eq!(priority(&mut demo).as_deref(), Some("High"));
        demo.press("secondary-alt-left secondary-alt-left");
        assert_eq!(
            priority(&mut demo).as_deref(),
            Some("Lowest"),
            "it wraps round"
        );

        type_new_issue_summary(&mut demo, "Made from the keyboard");
        demo.press("secondary-enter");
        demo.run_until("the new issue to open", |view| {
            view.open_tabs
                .iter()
                .any(|t| t.summary == "Made from the keyboard")
        });
    }

    /// Escape closes the form and keeps what was typed as the project's draft, which the
    /// form shows when it is opened again.
    #[gpui::test]
    fn escape_keeps_the_new_issue_as_a_draft(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-n");
        wait_for_new_issue_form(&mut demo);
        type_new_issue_summary(&mut demo, "Half typed");
        demo.press("escape");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);

        demo.press("secondary-n");
        wait_for_new_issue_form(&mut demo);
        demo.run_until("the draft to be restored", |view| {
            view.new_issue.as_ref().is_some_and(|f| f.draft_restored)
        });
        assert_eq!(new_issue_summary_text(&mut demo), "Half typed");
    }

    /// A stored draft for the open form's site and session, as the form would have kept it.
    fn store_new_issue_draft(demo: &mut DemoWorkspace, request: &CreateIssueRequest) {
        let (service, session, site) = demo.read(|view| {
            let c = view.connection.as_ref().expect("connected");
            (view.service.clone(), c.session, c.site.site_id.clone())
        });
        demo.runtime
            .block_on(service.save_new_issue_draft(session, &site, request))
            .expect("draft stored");
    }

    /// The project's stored draft, once the form's last save has finished.
    fn stored_new_issue_draft(
        demo: &mut DemoWorkspace,
        project: &str,
    ) -> Option<CreateIssueRequest> {
        demo.run_until("the draft save to finish", |view| {
            view.new_issue_draft_save
                .as_ref()
                .is_none_or(|h| h.is_finished())
        });
        let service = demo.read(|view| view.service.clone());
        demo.runtime
            .block_on(service.new_issue_draft(&ProjectKey::new(project), None))
            .expect("draft read")
    }

    fn bug_draft(project: &str) -> CreateIssueRequest {
        CreateIssueRequest {
            project_key: ProjectKey::new(project),
            issue_type_name: "Bug".into(),
            issue_type_id: Some("bug".into()),
            parent_key: None,
            summary: "Stored summary".into(),
            description_adf: None,
            priority_name: Some("High".into()),
            labels: vec!["auth".into()],
            fields: BTreeMap::new(),
        }
    }

    /// The draft shows at once, without waiting for Jira, and closing the form while Jira
    /// has not answered keeps it.
    #[gpui::test]
    fn the_draft_shows_while_jira_is_still_answering(cx: &mut TestAppContext) {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let (mut demo, jira) = restart_with_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        let jira = jira.expect("the saved site's Jira");
        wait_for_live_site(&mut demo);
        demo.runtime.block_on(async {
            Mock::given(method("GET"))
                .and(path("/rest/api/3/issue/createmeta/ARCH/issuetypes"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "issueTypes": [], "total": 0 }))
                        .set_delay(Duration::from_secs(3)),
                )
                .mount(&jira.server)
                .await;
        });
        let mut stored = bug_draft("ARCH");
        stored.issue_type_id = Some("10004".into());
        store_new_issue_draft(&mut demo, &stored);

        demo.press("secondary-n");
        demo.run_until("the draft to show", |view| {
            view.new_issue.as_ref().is_some_and(|f| f.draft_restored)
        });
        assert!(
            demo.read(|view| view.new_issue.as_ref().is_some_and(|f| f.types.is_none())),
            "the draft did not wait for Jira's issue types"
        );
        assert_eq!(new_issue_summary_text(&mut demo), "Stored summary");
        demo.press("escape");
        assert_eq!(stored_new_issue_draft(&mut demo, "ARCH"), Some(stored));
    }

    /// Text typed before the draft arrives is kept; the draft fills only what is empty.
    #[gpui::test]
    fn a_late_draft_does_not_overwrite_what_was_typed(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-n");
        wait_for_new_issue_form(&mut demo);
        type_new_issue_summary(&mut demo, "Typed now");
        demo.update_in(|view, window, cx| {
            view.apply_new_issue_draft(Ok(Some(bug_draft("ARCH"))), window, cx);
        });
        assert_eq!(new_issue_summary_text(&mut demo), "Typed now");
        let labels = input_text(&mut demo, |view| {
            view.new_issue.as_ref().expect("form").labels_input.clone()
        });
        assert_eq!(labels, "auth", "an empty field takes the draft's value");
    }

    /// Offline, the type's fields never load; closing the form keeps the draft's type,
    /// priority and labels all the same.
    #[gpui::test]
    fn an_offline_draft_keeps_its_type_priority_and_labels(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let stored = bug_draft("ARCH");
        store_new_issue_draft(&mut demo, &stored);
        go_offline(&mut demo);
        demo.update(|view| {
            if let Some(c) = view.connection.as_mut() {
                c.offline = true;
            }
        });
        demo.update_in(|view, window, cx| {
            view.open_new_issue(ProjectKey::new("ARCH"), None, window, cx);
        });
        demo.run_until("the draft to show", |view| {
            view.new_issue.as_ref().is_some_and(|f| f.draft_restored)
        });
        demo.press("escape");
        assert_eq!(stored_new_issue_draft(&mut demo, "ARCH"), Some(stored));
    }

    /// Offline, the form says why nothing can be created and offers no Create button.
    #[gpui::test]
    fn offline_a_new_issue_says_why_it_cannot_be_created(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        go_offline(&mut demo);
        demo.update(|view| {
            if let Some(c) = view.connection.as_mut() {
                c.offline = true;
            }
        });
        demo.press("secondary-n");
        assert!(new_issue_project(&mut demo).is_some());
        assert!(rendered(&mut demo, "new-issue-offline"));
        assert!(!rendered(&mut demo, "new-issue-submit"));
    }

    /// Without permission to create issues in a project, the form says so and offers no
    /// Create button, and the project's menu then names the reason.
    #[gpui::test]
    fn without_permission_a_new_issue_says_why(cx: &mut TestAppContext) {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let (mut demo, jira) = restart_with_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        let jira = jira.expect("the saved site's Jira");
        wait_for_live_site(&mut demo);
        demo.runtime.block_on(async {
            Mock::given(method("GET"))
                .and(path("/rest/api/3/mypermissions"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "permissions": { "CREATE_ISSUES": { "havePermission": false } }
                })))
                .mount(&jira.server)
                .await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/issue/createmeta/ARCH/issuetypes"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "issueTypes": [], "total": 0
                })))
                .mount(&jira.server)
                .await;
        });
        demo.press("secondary-n");
        assert_eq!(new_issue_project(&mut demo), Some(ProjectKey::new("ARCH")));
        demo.run_until("the permission to be known", |view| {
            view.create_permission.get(&ProjectKey::new("ARCH")) == Some(&false)
        });
        assert!(rendered(&mut demo, "new-issue-no-permission"));
        assert!(!rendered(&mut demo, "new-issue-submit"));
    }

    /// Right-clicks the element drawn for `selector`.
    fn right_click(demo: &mut DemoWorkspace, selector: &str) {
        let selector: &'static str = selector.to_owned().leak();
        let bounds = demo
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        demo.cx.simulate_mouse_down(
            bounds.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::none(),
        );
        demo.cx.run_until_parked();
    }

    /// The parent the New issue form is open under, and the names of the types it offers.
    fn new_issue_parent_and_types(demo: &mut DemoWorkspace) -> (Option<IssueKey>, Vec<String>) {
        demo.read(|view| {
            let form = view.new_issue.as_ref().expect("form open");
            let offered = match &form.types {
                Some(Ok(types)) => types.iter().map(|t| t.name.clone()).collect(),
                _ => Vec::new(),
            };
            (form.parent.as_ref().map(|p| p.key.clone()), offered)
        })
    }

    /// The draft stored under `parent` in `project`, once the form's last save has finished.
    fn stored_child_draft(
        demo: &mut DemoWorkspace,
        project: &str,
        parent: &str,
    ) -> Option<CreateIssueRequest> {
        stored_new_issue_draft(demo, project);
        let service = demo.read(|view| view.service.clone());
        demo.runtime
            .block_on(
                service.new_issue_draft(&ProjectKey::new(project), Some(&IssueKey::new(parent))),
            )
            .expect("draft read")
    }

    /// Right-clicking an epic in Hierarchy offers a child issue under it: the form shows the
    /// parent and offers only the types one level down. The issue created is selected under
    /// its parent, not opened in a tab.
    #[gpui::test]
    fn right_clicking_an_epic_offers_a_child_issue_under_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        right_click(&mut demo, "tr-epic-ARCH-125");
        demo.read(|view| {
            assert!(view.hierarchy_menu.is_some(), "the menu opens");
            assert_eq!(
                view.hierarchy_state.selected_node_key,
                Some(IssueKey::new("ARCH-125")),
                "right-clicking selects the node"
            );
        });

        demo.press("down enter");
        let summary =
            demo.read(|view| view.new_issue.as_ref().expect("form").summary_input.clone());
        let focused = demo
            .cx
            .update(|window, cx| summary.focus_handle(cx).is_focused(window));
        assert!(
            focused,
            "typing goes into the summary, not back to the tree"
        );
        wait_for_new_issue_form(&mut demo);
        assert!(
            demo.read(|view| view.hierarchy_menu.is_none()),
            "the menu closes"
        );
        let (parent, offered) = new_issue_parent_and_types(&mut demo);
        assert_eq!(parent, Some(IssueKey::new("ARCH-125")));
        assert_eq!(offered, ["Story", "Task", "Bug"]);
        assert!(rendered(&mut demo, "new-issue-parent"));

        let tabs = demo.read(|view| view.open_tabs.len());
        type_new_issue_summary(&mut demo, "Child of the epic");
        demo.press("secondary-enter");
        demo.run_until("the child to be selected", |view| {
            view.hierarchy_state
                .selected_node_key
                .as_ref()
                .and_then(|key| view.hierarchy_state.issue(key))
                .is_some_and(|issue| {
                    issue.summary == "Child of the epic"
                        && issue.parent_key == Some(IssueKey::new("ARCH-125"))
                })
        });
        assert_eq!(
            demo.read(|view| view.open_tabs.len()),
            tabs,
            "no tab is opened"
        );
        let (selected, toast) = demo.read(|view| {
            (
                view.hierarchy_state.selected_node_key.clone(),
                view.toast_banner.clone(),
            )
        });
        assert_eq!(toast, selected.map(|key| format!("Created {key}")));
    }

    /// A sub-issue under a story with no epic is selected in the No epic group, where it is
    /// listed, and the status bar says it was created.
    #[gpui::test]
    fn a_sub_issue_under_a_story_without_an_epic_is_selected_there(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        demo.update(|view| {
            view.hierarchy_state.reveal(&IssueKey::new("ARCH-118"));
        });
        // One frame scrolls the row into view, the next draws it there.
        for _ in 0..2 {
            demo.cx.update(|window, _| window.refresh());
            demo.cx.run_until_parked();
        }
        right_click(&mut demo, "tr-orphan-ARCH-118");
        demo.press("down enter");
        wait_for_new_issue_form(&mut demo);
        assert_eq!(
            new_issue_parent_and_types(&mut demo),
            (Some(IssueKey::new("ARCH-118")), vec!["Sub-task".to_owned()])
        );
        type_new_issue_summary(&mut demo, "Under a story with no epic");
        demo.press("secondary-enter");
        demo.run_until("the sub-issue to be selected", |view| {
            view.hierarchy_state
                .selected_node_key
                .as_ref()
                .and_then(|key| view.hierarchy_state.issue(key))
                .is_some_and(|issue| issue.summary == "Under a story with no epic")
        });
        let key = demo
            .read(|view| view.hierarchy_state.selected_node_key.clone())
            .expect("selected");
        assert_eq!(
            demo.read(|view| view.toast_banner.clone()),
            Some(format!("Created {key}"))
        );
        let row: &'static str = format!("tr-orphan-{key}").leak();
        assert!(rendered(&mut demo, row));
    }

    /// Shift+F10 on a story in Hierarchy offers a sub-issue under it, with only sub-task
    /// types. Its draft is kept under the story, apart from the project's.
    #[gpui::test]
    fn shift_f10_on_a_story_offers_a_sub_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        demo.update(|view| {
            view.hierarchy_state.selected_node_key = Some(IssueKey::new("ARCH-124"));
        });
        demo.press("shift-f10");
        let row = demo
            .cx
            .debug_bounds("tr-kid-ARCH-124")
            .expect("the story's row is drawn");
        let menu = demo.read(|view| {
            view.hierarchy_menu.as_ref().map(|m| {
                (
                    view.hierarchy_state
                        .selected_node_key
                        .clone()
                        .expect("selected"),
                    m.position,
                )
            })
        });
        let (key, position) = menu.expect("the menu opens");
        assert_eq!(key, IssueKey::new("ARCH-124"));
        assert!(
            (position.y - row.bottom()).abs() < px(1.0),
            "the menu opens just below the row: {position:?} under {row:?}"
        );

        demo.press("down enter");
        wait_for_new_issue_form(&mut demo);
        let (parent, offered) = new_issue_parent_and_types(&mut demo);
        assert_eq!(parent, Some(IssueKey::new("ARCH-124")));
        assert_eq!(offered, ["Sub-task"]);

        type_new_issue_summary(&mut demo, "Half typed");
        demo.press("escape");
        let focused = demo
            .cx
            .update(|window, cx| demo.view.read(cx).tree_focus_handle.is_focused(window));
        assert!(focused, "closing the form returns to the tree");
        assert_eq!(
            stored_child_draft(&mut demo, "ARCH", "ARCH-124").map(|d| d.summary),
            Some("Half typed".to_owned())
        );
        assert_eq!(
            stored_new_issue_draft(&mut demo, "ARCH"),
            None,
            "the project's own draft is untouched"
        );
    }

    /// Closing an empty child form discards only its own draft, never the project's.
    #[gpui::test]
    fn an_empty_child_form_leaves_the_projects_draft(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        let stored = bug_draft("ARCH");
        store_new_issue_draft(&mut demo, &stored);
        demo.update(|view| {
            view.hierarchy_state.selected_node_key = Some(IssueKey::new("ARCH-125"));
        });
        demo.press("shift-f10 down enter");
        demo.run_until("the child form's draft to be read", |view| {
            view.new_issue.as_ref().is_some_and(|f| f.draft_loaded)
        });
        demo.press("escape");
        assert_eq!(stored_new_issue_draft(&mut demo, "ARCH"), Some(stored));
    }

    /// An issue created in a hierarchy is kept while Jira's search does not return it, but
    /// not for ever: it may since have been deleted.
    #[gpui::test]
    fn a_created_issue_is_kept_in_the_hierarchy_for_a_while(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        let arch = ProjectKey::new("ARCH");
        let kept = demo.update(|view| {
            let mut recent = view
                .hierarchy_state
                .issue(&IssueKey::new("ARCH-124"))
                .expect("loaded")
                .clone();
            recent.key = IssueKey::new("ARCH-901");
            let mut old = recent.clone();
            old.key = IssueKey::new("ARCH-902");
            old.fetched_at = Utc::now() - chrono::Duration::minutes(20);
            view.hierarchy_created = vec![recent, old];
            view.with_created_issues(&arch, Vec::new())
                .into_iter()
                .map(|i| i.key)
                .collect::<Vec<_>>()
        });
        assert_eq!(kept, [IssueKey::new("ARCH-901")]);
    }

    /// Closing a Hierarchy node's menu returns focus to the tree, so its arrow keys work.
    #[gpui::test]
    fn escape_from_a_hierarchy_menu_returns_to_the_tree(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        right_click(&mut demo, "g-epic-ARCH-125");
        demo.read(|view| {
            assert!(
                view.hierarchy_menu.is_some(),
                "the graph's cards have the menu too"
            );
            assert_eq!(
                view.hierarchy_state.selected_node_key,
                Some(IssueKey::new("ARCH-125"))
            );
        });
        demo.press("escape");
        assert!(demo.read(|view| view.hierarchy_menu.is_none()));
        let focused = demo
            .cx
            .update(|window, cx| demo.view.read(cx).tree_focus_handle.is_focused(window));
        assert!(focused, "focus is back in the tree");
    }

    /// On a live site, Jira's search can lag behind a create. A child issue it does not
    /// return yet stays in the hierarchy, selected, through the reload that follows.
    #[gpui::test]
    fn a_new_child_stays_in_the_hierarchy_until_search_finds_it(cx: &mut TestAppContext) {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = connect_to_two_projects_with_epics(&mut demo);
        demo.runtime.block_on(async {
            Mock::given(method("GET"))
                .and(path("/rest/api/3/mypermissions"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "permissions": { "CREATE_ISSUES": { "havePermission": true } }
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/issue/createmeta/ALPHA/issuetypes"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "issueTypes": [
                        { "id": "11", "name": "Epic", "subtask": false, "hierarchyLevel": 1 },
                        { "id": "10", "name": "Story", "subtask": false, "hierarchyLevel": 0 }
                    ],
                    "total": 2
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/issue/createmeta/ALPHA/issuetypes/10"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "fields": [{
                        "fieldId": "summary", "name": "Summary", "required": true,
                        "schema": { "type": "string" }
                    }],
                    "total": 1
                })))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/rest/api/3/issue"))
                .respond_with(
                    ResponseTemplate::new(201)
                        .set_body_json(json!({ "id": "61003", "key": "ALPHA-3" })),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/issue/ALPHA-3"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(hierarchy_issue_json(
                        "ALPHA-3",
                        "61003",
                        "ALPHA",
                        "Story",
                        Some("ALPHA-1"),
                    )),
                )
                .with_priority(1)
                .mount(&server)
                .await;
        });
        demo.update_in(|view, window, cx| {
            view.open_hierarchy(ProjectKey::new("ALPHA"), None, window, cx)
        });
        wait_for_hierarchy(&mut demo, "ALPHA");

        right_click(&mut demo, "tr-epic-ALPHA-1");
        demo.press("down enter");
        wait_for_new_issue_form(&mut demo);
        assert_eq!(new_issue_parent_and_types(&mut demo).1, ["Story"]);
        type_new_issue_summary(&mut demo, "Not searchable yet");
        demo.press("secondary-enter");
        demo.run_until("the create and the reload after it", |view| {
            view.new_issue.is_none()
                && view.busy_label.is_none()
                && view
                    .hierarchy_state
                    .issue(&IssueKey::new("ALPHA-3"))
                    .is_some()
        });
        demo.read(|view| {
            assert_eq!(
                view.hierarchy_state.selected_node_key,
                Some(IssueKey::new("ALPHA-3"))
            );
            assert_eq!(
                view.hierarchy_state
                    .children_of(&IssueKey::new("ALPHA-1"))
                    .iter()
                    .map(|i| i.key.as_str())
                    .collect::<Vec<_>>(),
                ["ALPHA-2", "ALPHA-3"]
            );
        });
    }

    fn wait_for_link_form(demo: &mut DemoWorkspace) {
        demo.run_until("the Link issue form to load", |view| {
            view.link_issue
                .as_ref()
                .is_some_and(|f| matches!(f.relations, Some(Ok(_))))
        });
    }

    fn link_form_issue(demo: &mut DemoWorkspace) -> Option<IssueKey> {
        demo.read(|view| {
            (view.overlay == ActiveOverlay::LinkIssue)
                .then(|| view.link_issue.as_ref().map(|f| f.issue.key.clone()))
                .flatten()
        })
    }

    fn link_target(demo: &mut DemoWorkspace) -> Option<IssueKey> {
        demo.read(|view| {
            view.link_issue
                .as_ref()
                .and_then(|f| f.target.as_ref().map(|t| t.0.clone()))
        })
    }

    fn wait_for_link_hit(demo: &mut DemoWorkspace, key: &str) {
        let key = IssueKey::new(key);
        demo.run_until("the issue to be found", |view| {
            view.link_issue
                .as_ref()
                .is_some_and(|f| f.hits.first().is_some_and(|h| h.0 == key))
        });
    }

    /// Link issue on an issue row's menu opens the form for that issue. The relation is
    /// chosen with the keyboard, the other issue through lookup, and once Jira has
    /// confirmed the link, the inspector shows it. Changing the text forgets the issue
    /// picked, so the link never goes to an issue no longer shown.
    #[gpui::test]
    fn linking_from_the_row_menu_shows_the_link_in_the_inspector(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.open_issue_in_tab(IssueKey::new("ARCH-131"), None, window, cx)
        });
        demo.run_until("ARCH-131 to load", |view| {
            view.active_detail
                .as_ref()
                .is_some_and(|d| d.issue.key.as_str() == "ARCH-131")
        });
        right_click_row(&mut demo, "ARCH-131");
        demo.press("up enter");
        assert_eq!(link_form_issue(&mut demo), Some(IssueKey::new("ARCH-131")));
        wait_for_link_form(&mut demo);
        let relation = |demo: &mut DemoWorkspace| {
            demo.read(|view| {
                let form = view.link_issue.as_ref().expect("form");
                match &form.relations {
                    Some(Ok(relations)) => relations[form.relation].label().to_owned(),
                    _ => String::new(),
                }
            })
        };
        assert_eq!(relation(&mut demo), "blocks");
        demo.press("secondary-alt-down");
        assert_eq!(relation(&mut demo), "is blocked by");

        focus_input(&mut demo, |view| {
            view.link_issue.as_ref().expect("form").target_input.clone()
        });
        demo.cx.simulate_input("ARCH-118");
        wait_for_link_hit(&mut demo, "ARCH-118");
        demo.press("enter");
        assert_eq!(link_target(&mut demo), Some(IssueKey::new("ARCH-118")));
        demo.cx.simulate_input("9");
        assert_eq!(link_target(&mut demo), None, "the text changed");
        demo.press("backspace");
        wait_for_link_hit(&mut demo, "ARCH-118");
        demo.press("enter");
        assert_eq!(link_target(&mut demo), Some(IssueKey::new("ARCH-118")));

        demo.press("secondary-enter");
        demo.run_until("the inspector to show the link", |view| {
            view.link_issue.is_none()
                && view.active_detail.as_ref().is_some_and(|d| {
                    d.issue.links.iter().any(|l| {
                        l.target_key.as_str() == "ARCH-118" && l.relation == "is blocked by"
                    })
                })
        });
        assert_eq!(
            demo.read(|view| view.toast_banner.clone()).as_deref(),
            Some("ARCH-131 is blocked by ARCH-118")
        );
    }

    fn projects_focused(demo: &mut DemoWorkspace) -> bool {
        let mut focused = false;
        demo.update_in(|view, window, _| {
            focused = view.projects_focus.is_focused(window);
        });
        focused
    }

    fn project_cursor(demo: &mut DemoWorkspace) -> Option<ProjectKey> {
        demo.read(|view| view.project_cursor.clone())
    }

    /// Ctrl/Cmd+Shift+E puts focus on the sidebar's projects, at the project on screen, and
    /// Shift+F10 opens that project's menu, whose New issue… opens the form (#107). The Menu
    /// key opens it too, and closing it gives focus back to the projects.
    #[gpui::test]
    fn the_keyboard_reaches_a_projects_menu(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-shift-e");
        assert!(projects_focused(&mut demo));
        assert_eq!(project_cursor(&mut demo), Some(ProjectKey::new("ARCH")));
        demo.press("menu");
        assert_eq!(
            demo.read(|view| view.project_menu.as_ref().map(|m| m.project.clone())),
            Some(ProjectKey::new("ARCH"))
        );
        let header = demo
            .cx
            .debug_bounds("proj-hdr-ARCH")
            .expect("the project's name is drawn");
        let at = demo.read(|view| view.project_menu.as_ref().map(|m| m.position));
        let below = at.map(|p| (p.y - header.bottom()).abs());
        // Measured inside the name's 1 px focus border.
        assert!(
            below.is_some_and(|gap| gap <= px(1.0)),
            "just below its name: {at:?}"
        );
        demo.press("escape");
        assert!(demo.read(|view| view.project_menu.is_none()));
        assert!(projects_focused(&mut demo), "focus is back on the projects");
        demo.press("shift-f10");
        demo.press("down enter");
        assert_eq!(new_issue_project(&mut demo), Some(ProjectKey::new("ARCH")));
    }

    /// On the projects, Up and Down move between them, Enter opens the one highlighted and
    /// gives focus to its issues, and Esc gives focus back without opening anything.
    #[gpui::test]
    fn arrows_move_between_projects_and_enter_opens_one(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let projects: Vec<ProjectKey> =
            demo.read(|view| view.projects.iter().map(|p| p.key.clone()).collect());
        assert!(projects.len() >= 2, "{projects:?}");
        demo.press("secondary-shift-e");
        demo.press("up");
        assert_eq!(
            project_cursor(&mut demo),
            Some(projects[0].clone()),
            "stays at the top"
        );
        demo.press("down");
        assert_eq!(project_cursor(&mut demo), Some(projects[1].clone()));
        demo.press("escape");
        assert!(!projects_focused(&mut demo));
        assert!(
            matches!(demo.read(|view| view.active_view.clone()), ActiveView::Project { key, .. } if key == projects[0]),
            "Esc opened nothing"
        );

        demo.press("secondary-shift-e");
        demo.press("down enter");
        wait_for_workspace_loaded(&mut demo);
        assert!(
            matches!(demo.read(|view| view.active_view.clone()), ActiveView::Project { key, preset: ProjectPreset::All } if key == projects[1])
        );
        assert!(!projects_focused(&mut demo));
        demo.update_in(|view, window, _| {
            assert!(
                view.focus_handle.is_focused(window),
                "the issues have focus"
            );
        });
    }

    /// With the sidebar hidden, Ctrl/Cmd+Shift+E shows it before giving the projects focus.
    #[gpui::test]
    fn the_projects_key_shows_a_hidden_sidebar(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-b");
        assert!(demo.read(|view| view.sidebar_collapsed));
        demo.press("secondary-shift-e");
        assert!(!demo.read(|view| view.sidebar_collapsed));
        assert!(projects_focused(&mut demo));
    }

    fn palette_open(demo: &mut DemoWorkspace) -> bool {
        demo.read(|view| view.overlay == ActiveOverlay::CommandPalette && view.palette.is_some())
    }

    /// The command palette runs New issue by name, for the project on screen (#107).
    #[gpui::test]
    fn the_palette_runs_new_issue_by_name(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-shift-p");
        assert!(palette_open(&mut demo));
        assert!(rendered(&mut demo, "palette-dialog"));
        demo.cx.simulate_input("new issue");
        demo.press("enter");
        demo.cx.run_until_parked();
        assert!(!palette_open(&mut demo));
        assert_eq!(new_issue_project(&mut demo), Some(ProjectKey::new("ARCH")));
    }

    /// `Up` and `Down` move through the commands found and `Enter` runs the one highlighted;
    /// `Esc` closes the palette without running anything and gives focus back.
    #[gpui::test]
    fn arrows_choose_a_palette_command_and_escape_closes_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-shift-p");
        demo.cx.simulate_input("sidebar");
        demo.press("down down up");
        assert_eq!(
            demo.read(|view| view.palette.as_ref().map(|p| p.selected)),
            Some(1)
        );
        demo.press("up enter");
        demo.cx.run_until_parked();
        assert!(
            demo.read(|view| view.sidebar_collapsed),
            "Toggle sidebar ran"
        );

        demo.press("secondary-shift-p");
        demo.cx.simulate_input("sidebar");
        demo.press("escape");
        assert!(!palette_open(&mut demo));
        assert!(demo.read(|view| view.sidebar_collapsed), "nothing ran");
        demo.update_in(|view, window, _| {
            assert!(view.focus_handle.is_focused(window), "focus is back");
        });
        demo.press("secondary-b");
        assert!(
            !demo.read(|view| view.sidebar_collapsed),
            "shortcuts work again"
        );
    }

    /// The palette gives focus back to where it was when it opened, such as the local filter,
    /// both when closed and when a command runs, so the command acts there as its key would.
    #[gpui::test]
    fn the_palette_gives_focus_back_to_where_it_was(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let filter_focused = |demo: &mut DemoWorkspace| {
            let mut focused = false;
            demo.update_in(|view, window, cx| {
                focused = view.local_filter_input.focus_handle(cx).is_focused(window);
            });
            focused
        };
        demo.press("secondary-f");
        assert!(filter_focused(&mut demo));
        demo.press("secondary-shift-p");
        assert!(!filter_focused(&mut demo));
        demo.press("escape");
        assert!(filter_focused(&mut demo), "closing");
        demo.press("secondary-shift-p");
        demo.cx.simulate_input("refresh");
        demo.press("enter");
        demo.cx.run_until_parked();
        assert!(filter_focused(&mut demo), "running a command");
    }

    /// A Hierarchy node's menu offers Link issue too, after its other items.
    #[gpui::test]
    fn the_hierarchy_menu_offers_link_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        demo.update(|view| {
            view.hierarchy_state.selected_node_key = Some(IssueKey::new("ARCH-124"));
        });
        demo.press("shift-f10");
        demo.press("up enter");
        assert_eq!(link_form_issue(&mut demo), Some(IssueKey::new("ARCH-124")));
    }

    /// Linking from a Hierarchy node shows the link on both issues in the hierarchy, keeping
    /// the node selected and the tree as it was.
    #[gpui::test]
    fn linking_from_hierarchy_keeps_the_tree_and_shows_the_link(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        let (from, to) = (IssueKey::new("ARCH-124"), IssueKey::new("ARCH-118"));
        assert!(
            demo.read(|view| view.hierarchy_state.issue(&to).is_some()),
            "{to} is in the hierarchy"
        );
        demo.update(|view| view.hierarchy_state.selected_node_key = Some(from.clone()));
        let tree = |demo: &mut DemoWorkspace| {
            demo.read(|view| {
                let h = &view.hierarchy_state;
                (
                    h.selected_node_key.clone(),
                    h.selected_epic_key.clone(),
                    h.expanded_epics.clone(),
                    h.expanded_children.clone(),
                )
            })
        };
        let before = tree(&mut demo);
        demo.press("shift-f10");
        demo.press("up enter");
        wait_for_link_form(&mut demo);
        focus_input(&mut demo, |view| {
            view.link_issue.as_ref().expect("form").target_input.clone()
        });
        demo.cx.simulate_input("ARCH-118");
        wait_for_link_hit(&mut demo, "ARCH-118");
        demo.press("enter");
        demo.press("secondary-enter");
        demo.run_until("both issues to show the link", |view| {
            let shows = |on: &IssueKey, other: &IssueKey| {
                view.hierarchy_state
                    .issue(on)
                    .is_some_and(|i| i.links.iter().any(|l| &l.target_key == other))
            };
            view.link_issue.is_none() && shows(&from, &to) && shows(&to, &from)
        });
        assert_eq!(tree(&mut demo), before);
    }

    /// `Up` and `Down` move through the lookup's hits, and `Enter` picks the one highlighted.
    #[gpui::test]
    fn arrows_choose_among_the_issues_found(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            let issue = view.issues.first().cloned().expect("a listed issue");
            view.open_link_issue(issue, window, cx);
        });
        wait_for_link_form(&mut demo);
        focus_input(&mut demo, |view| {
            view.link_issue.as_ref().expect("form").target_input.clone()
        });
        demo.cx.simulate_input("ARCH");
        demo.run_until("several issues to be found", |view| {
            view.link_issue.as_ref().is_some_and(|f| f.hits.len() >= 3)
        });
        let hits: Vec<IssueKey> = demo.read(|view| {
            let form = view.link_issue.as_ref().expect("form");
            form.hits.iter().map(|h| h.0.clone()).collect()
        });
        demo.press("down down up enter");
        assert_eq!(link_target(&mut demo), Some(hits[1].clone()));
    }

    /// Once Jira has said the user cannot link issues in the project, neither menu's Link
    /// issue item opens the form, and the form says why and offers no Link button.
    #[gpui::test]
    fn without_link_permission_the_menus_and_form_say_why(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let refuse = |demo: &mut DemoWorkspace| {
            update_and_redraw(demo, |view| {
                view.link_permission.insert(ProjectKey::new("ARCH"), false);
            })
        };
        refuse(&mut demo);
        right_click_row(&mut demo, "ARCH-131");
        demo.press("up enter");
        assert_eq!(link_form_issue(&mut demo), None, "row menu");
        demo.press("escape");

        open_hierarchy_from_the_sidebar(&mut demo);
        refuse(&mut demo);
        demo.update(|view| {
            view.hierarchy_state.selected_node_key = Some(IssueKey::new("ARCH-124"));
        });
        demo.press("shift-f10");
        demo.press("up enter");
        assert_eq!(link_form_issue(&mut demo), None, "Hierarchy menu");
        demo.press("escape");

        // The demo site allows linking, so the refusal is put back once the form has asked.
        demo.update_in(|view, window, cx| {
            let issue = view
                .hierarchy_state
                .issue(&IssueKey::new("ARCH-124"))
                .cloned()
                .expect("issue");
            view.open_link_issue(issue, window, cx);
        });
        wait_for_link_form(&mut demo);
        refuse(&mut demo);
        assert!(rendered(&mut demo, "link-no-permission"));
        assert!(!rendered(&mut demo, "link-submit"));
    }

    /// A link is not sent while another change to the issue is still being sent; once sent,
    /// the busy state it set clears.
    #[gpui::test]
    fn a_link_waits_for_other_changes_to_the_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let key = IssueKey::new("ARCH-131");
        demo.update_in(|view, window, cx| {
            let issue = view
                .issues
                .iter()
                .find(|i| i.key.as_str() == "ARCH-131")
                .cloned()
                .expect("ARCH-131");
            view.open_link_issue(issue, window, cx);
        });
        wait_for_link_form(&mut demo);
        focus_input(&mut demo, |view| {
            view.link_issue.as_ref().expect("form").target_input.clone()
        });
        demo.cx.simulate_input("ARCH-118");
        wait_for_link_hit(&mut demo, "ARCH-118");
        demo.press("enter");
        demo.update(|view| {
            view.writes_in_flight.insert(key.clone());
        });
        demo.press("secondary-enter");
        assert!(
            demo.read(|view| view.link_issue.as_ref().is_some_and(|f| !f.submitting)),
            "not sent"
        );
        demo.update(|view| {
            view.writes_in_flight.remove(&key);
        });
        demo.press("secondary-enter");
        demo.run_until("the link to be made", |view| view.link_issue.is_none());
        demo.read(|view| {
            assert!(view.busy_label.is_none(), "{:?}", view.busy_label);
            assert!(!view.writes_in_flight.contains(&key));
        });
    }

    /// Offline, the Link issue form says why nothing can be linked, and offers no Link button.
    #[gpui::test]
    fn offline_the_link_form_says_why(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        go_offline(&mut demo);
        demo.update(|view| {
            if let Some(c) = view.connection.as_mut() {
                c.offline = true;
            }
        });
        demo.update_in(|view, window, cx| {
            let issue = view.issues.first().cloned().expect("a listed issue");
            view.open_link_issue(issue, window, cx);
        });
        demo.cx.run_until_parked();
        assert!(rendered(&mut demo, "link-offline"));
        assert!(!rendered(&mut demo, "link-submit"));
    }

    #[gpui::test]
    fn right_clicking_an_issue_row_opens_its_menu(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        right_click_row(&mut demo, "ARCH-131");

        assert_eq!(
            row_menu_issue(&mut demo),
            Some(IssueKey::new("ARCH-131")),
            "right-clicking a row should open the menu for that row's issue"
        );
        let menu_focused = demo.read(|view| {
            view.row_menu
                .as_ref()
                .map(|menu| menu.menu.clone())
                .expect("menu open")
        });
        let menu_focused = demo
            .cx
            .update(|window, cx| menu_focused.focus_handle(cx).is_focused(window));
        assert!(menu_focused, "the menu should take keyboard focus");
    }

    #[gpui::test]
    fn open_in_hierarchy_reveals_the_right_clicked_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        right_click_row(&mut demo, "ARCH-131");

        // Items: Open, Open in Hierarchy, Copy link.
        demo.press("down down enter");
        wait_for_hierarchy(&mut demo, "ARCH");

        assert!(demo.read(|view| view.row_menu.is_none()), "the menu closes");
        let state = demo.read(|view| view.hierarchy_state.clone());
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-131")));
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ARCH-116")));
        assert!(state.expanded_epics.contains(&IssueKey::new("ARCH-116")));
        assert!(
            demo.cx.debug_bounds("tr-kid-ARCH-131").is_some(),
            "the issue's tree row should be shown"
        );
        assert!(
            demo.read(|view| view.error_banner.is_none()),
            "revealing should not report an error"
        );
    }

    #[gpui::test]
    fn open_in_hierarchy_without_an_epic_says_so_without_an_error(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        right_click_row(&mut demo, "ARCH-118");

        demo.press("down down enter");
        wait_for_hierarchy(&mut demo, "ARCH");

        let (selected, toast, error) = demo.read(|view| {
            (
                view.hierarchy_state.selected_node_key.clone(),
                view.toast_banner.clone(),
                view.error_banner.clone(),
            )
        });
        assert_eq!(selected, Some(IssueKey::new("ARCH-118")));
        assert_eq!(error, None);
        let toast = toast.expect("a status message should explain where the issue is");
        assert!(
            toast.contains("ARCH-118") && toast.contains("No epic"),
            "{toast}"
        );
        assert!(demo.cx.debug_bounds("tr-orphan-ARCH-118").is_some());
    }

    #[gpui::test]
    fn open_in_hierarchy_without_an_epic_draws_no_other_epic(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_in_tab_and_wait(&mut demo, "ARCH-118");

        demo.cx.dispatch_action(OpenInHierarchy);
        wait_for_hierarchy(&mut demo, "ARCH");
        demo.cx.run_until_parked();

        let epics: Vec<IssueKey> = demo.read(|view| {
            view.hierarchy_state
                .epics()
                .iter()
                .map(|epic| epic.key.clone())
                .collect()
        });
        assert!(!epics.is_empty(), "the demo project has epics");
        for epic in epics {
            assert!(
                !rendered(&mut demo, format!("g-epic-{epic}").leak()),
                "the graph should not draw {epic}, which ARCH-118 is not under"
            );
        }
        assert!(
            rendered(&mut demo, "hierarchy-graph-note"),
            "the graph pane should say why no epic is drawn"
        );
        assert!(
            rendered(&mut demo, "hierarchy-open-tab"),
            "the revealed issue's panel, with Open in tab, is still shown"
        );
    }

    #[gpui::test]
    fn open_in_hierarchy_scrolls_the_tree_to_the_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.cx.simulate_resize(size(px(1440.0), px(420.0)));
        demo.cx.run_until_parked();
        right_click_row(&mut demo, "ARCH-118");

        demo.press("down down enter");
        wait_for_hierarchy(&mut demo, "ARCH");
        demo.cx.run_until_parked();

        let tree = demo
            .cx
            .debug_bounds("hierarchy-tree-scroll")
            .expect("tree pane rendered");
        let row = demo
            .cx
            .debug_bounds("tr-orphan-ARCH-118")
            .expect("row rendered");
        assert!(
            row.top() >= tree.top() && row.bottom() <= tree.bottom(),
            "the revealed row {row:?} should be scrolled into the tree's view {tree:?}"
        );
    }

    #[gpui::test]
    fn shift_f10_opens_the_menu_for_the_selected_row_and_escape_closes_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let before = select_second_row(&mut demo);
        let selected = demo.read(|view| view.filtered_issue(1).map(|i| i.key.clone()));

        demo.press("shift-f10");
        assert_eq!(row_menu_issue(&mut demo), selected);

        demo.press("down");
        assert_eq!(
            demo.read(|view| (
                view.selected_index,
                view.active_tab_key.clone(),
                view.detail_generation
            )),
            (Some(1), before.0.clone(), before.1),
            "arrow keys in the menu should not move or open issues behind it"
        );

        demo.press("escape");
        assert_eq!(
            row_menu_issue(&mut demo),
            None,
            "escape should close the menu"
        );
        assert!(
            workspace_focused(&mut demo),
            "focus should return to the workspace"
        );
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    }

    #[gpui::test]
    fn opening_an_overlay_closes_the_row_menu(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        select_second_row(&mut demo);
        demo.press("shift-f10");
        assert!(row_menu_issue(&mut demo).is_some());

        demo.press("secondary-k");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
        assert_eq!(
            row_menu_issue(&mut demo),
            None,
            "the menu should not stay open over the overlay"
        );
    }

    #[gpui::test]
    fn settings_opened_over_the_row_menu_still_closes_with_escape(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        select_second_row(&mut demo);
        demo.press("shift-f10");
        assert!(row_menu_issue(&mut demo).is_some());

        demo.press("secondary-,");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert_eq!(row_menu_issue(&mut demo), None);

        demo.press("escape");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "shortcuts should still work after the menu was replaced by Settings"
        );
    }

    #[gpui::test]
    fn moving_focus_to_the_filter_closes_the_row_menu(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        // Focus-change events carry focus paths only for an active window, as on a desktop.
        demo.cx.update(|window, _| window.activate_window());
        demo.cx.run_until_parked();
        select_second_row(&mut demo);
        demo.press("shift-f10");
        assert!(row_menu_issue(&mut demo).is_some());

        demo.press("secondary-f");

        assert_eq!(row_menu_issue(&mut demo), None);
    }

    #[gpui::test]
    fn right_clicking_another_row_moves_the_menu_to_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        right_click_row(&mut demo, "ARCH-131");
        assert_eq!(row_menu_issue(&mut demo), Some(IssueKey::new("ARCH-131")));

        right_click_row(&mut demo, "ARCH-118");

        assert_eq!(row_menu_issue(&mut demo), Some(IssueKey::new("ARCH-118")));
        let menu = demo.read(|view| view.row_menu.as_ref().map(|m| m.menu.clone()));
        let focused = demo
            .cx
            .update(|window, cx| menu.is_some_and(|menu| menu.focus_handle(cx).is_focused(window)));
        assert!(focused, "the new menu should have focus");
    }

    #[gpui::test]
    fn the_keyboard_menu_opens_just_below_the_selected_row(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        select_second_row(&mut demo);
        let key = demo
            .read(|view| view.filtered_issue(1).map(|i| i.key.to_string()))
            .expect("a second row");
        let selector: &'static str = format!("issue-row-{key}").leak();
        let row = demo.cx.debug_bounds(selector).expect("row rendered");

        demo.press("shift-f10");

        let position = demo
            .read(|view| view.row_menu.as_ref().map(|m| m.position))
            .expect("menu open");
        assert!(
            (position.y - row.bottom()).abs() < px(1.0)
                && position.x > row.left()
                && position.x < row.right(),
            "menu at {position:?} should sit just below the row {row:?}"
        );
    }

    #[gpui::test]
    fn menu_key_opens_the_menu_and_open_opens_the_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        select_second_row(&mut demo);
        let selected = demo.read(|view| view.filtered_issue(1).map(|i| i.key.clone()));

        demo.press("menu");
        assert_eq!(row_menu_issue(&mut demo), selected);

        demo.press("down enter");
        assert_eq!(demo.read(|view| view.active_tab_key.clone()), selected);
        assert_eq!(row_menu_issue(&mut demo), None);
    }

    #[gpui::test]
    fn copy_link_copies_the_right_clicked_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        right_click_row(&mut demo, "ARCH-131");

        demo.press("down down down enter");

        let copied = demo
            .cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("a link should be copied");
        assert!(
            copied.contains("ARCH-131") && copied.contains("/browse/ARCH-131"),
            "{copied}"
        );
    }

    #[gpui::test]
    fn open_in_jira_hands_the_platform_the_link_copy_link_copies(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let key = demo
            .read(|view| view.active_tab_key.clone())
            .expect("an issue is open");

        click(&mut demo, "insp-open-jira".to_owned());
        let opened = demo
            .cx
            .opened_url()
            .expect("the link is handed to the platform to open");
        assert!(opened.ends_with(&format!("/browse/{key}")), "{opened}");

        click(&mut demo, "insp-copy-link".to_owned());
        let copied = demo
            .cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("a link should be copied");
        assert_eq!(copied, format!("{key} — {opened}"));
    }

    #[gpui::test]
    fn open_in_jira_on_releases_hands_the_platform_the_version_link(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);

        click(&mut demo, "rel-open-jira".to_owned());
        let opened = demo
            .cx
            .opened_url()
            .expect("the link is handed to the platform to open");
        assert!(opened.contains("/projects/ARCH/versions/"), "{opened}");
    }

    // -------------------------------------------------------------------------
    // Help overlay
    // -------------------------------------------------------------------------

    /// Escape closes Help, focus returns to the workspace, and a shortcut works at once.
    fn assert_escape_closes_help(demo: &mut DemoWorkspace) {
        demo.press("escape");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert!(
            workspace_focused(demo),
            "focus should return to the workspace"
        );
        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should work straight after closing Help"
        );
    }

    #[gpui::test]
    fn the_help_button_opens_help(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);

        click(&mut demo, "hdr-help".to_owned());

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Help);
        assert_escape_closes_help(&mut demo);
    }

    #[gpui::test]
    fn f1_opens_help_and_escape_closes_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);

        demo.press("f1");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Help);
        assert!(
            demo.cx.debug_bounds("help-heading-0").is_some(),
            "the first section heading should be shown"
        );
        assert_escape_closes_help(&mut demo);
    }

    #[gpui::test]
    fn secondary_slash_opens_help(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);

        demo.press("secondary-/");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Help);
    }

    #[gpui::test]
    fn the_settings_link_opens_help_and_escape_returns_focus(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.press("secondary-,");
        focus_input(&mut demo, |view| view.settings_url_input.clone());

        click(&mut demo, "settings-help-link".to_owned());

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Help);
        assert_escape_closes_help(&mut demo);
    }

    #[gpui::test]
    fn the_help_close_button_closes_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.press("f1");

        click(&mut demo, "close-help".to_owned());

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    }

    #[gpui::test]
    fn the_api_token_link_opens_only_when_clicked(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.press("f1");
        assert_eq!(
            demo.cx.opened_url(),
            None,
            "opening Help should load nothing"
        );

        click(&mut demo, "help-link-api-token".to_owned());

        assert_eq!(
            demo.cx.opened_url().as_deref(),
            Some(crate::help::API_TOKEN_URL)
        );
    }

    // -------------------------------------------------------------------------
    // Switching to the demo workspace
    // -------------------------------------------------------------------------

    #[gpui::test]
    fn use_demo_workspace_lists_the_demo_projects_and_issues_without_another_click(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // As after connecting to a real site: its project, none of the demo's, and no rows.
        update_and_redraw(&mut demo, |view| {
            view.projects.clear();
            view.set_issues(Vec::new());
            view.open_tabs.clear();
            view.active_tab_key = None;
            view.active_detail = None;
            view.selected_index = None;
            view.active_view = ActiveView::Project {
                key: ProjectKey::new("REAL"),
                preset: ProjectPreset::All,
            };
        });
        assert!(demo.read(|view| view.projects.is_empty() && view.filtered_len() == 0));
        demo.press("secondary-,");

        click(&mut demo, "switch-demo-btn".to_owned());
        demo.run_until("the demo projects and issues to be listed", |view| {
            !view.projects.is_empty() && view.filtered_len() > 0 && view.busy_label.is_none()
        });

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert!(
            demo.read(|view| view.projects.iter().any(|p| p.key.as_str() == "ARCH")),
            "the demo projects should be listed"
        );
        let first = demo
            .read(|view| view.filtered_issue(0).map(|i| i.key.to_string()))
            .expect("a demo issue");
        assert!(
            row_rendered(&mut demo, &first),
            "the demo issue rows should be shown without another click"
        );
    }

    // -------------------------------------------------------------------------
    // Verify in the Settings connection form
    // -------------------------------------------------------------------------

    /// A fabricated token; it must never appear in anything Verify shows.
    const MOCK_TOKEN: &str = "mock-api-token-4711";

    /// A local Jira stand-in answering the three Verify checks: `/myself` with `myself_status`,
    /// `/mypermissions` granting `granted`, and three visible projects.
    fn mock_jira(
        demo: &DemoWorkspace,
        myself_status: u16,
        granted: &[rusty_jira_application::RequiredPermission],
    ) -> wiremock::MockServer {
        use rusty_jira_application::RequiredPermission;
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let granted = granted.to_vec();
        demo.runtime.block_on(async move {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/myself"))
                .respond_with(ResponseTemplate::new(myself_status).set_body_json(json!({
                    "accountId": "acc-live",
                    "displayName": "Live Developer"
                })))
                .mount(&server)
                .await;
            let mut permissions = serde_json::Map::new();
            for p in RequiredPermission::ALL {
                permissions.insert(
                    p.key().to_owned(),
                    json!({ "key": p.key(), "havePermission": granted.contains(&p) }),
                );
            }
            Mock::given(method("GET"))
                .and(path("/rest/api/3/mypermissions"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({ "permissions": permissions })),
                )
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/search"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "values": [{ "id": "10001", "key": "ARCH", "name": "Architecture" }],
                    "startAt": 0,
                    "total": 3,
                    "isLast": false
                })))
                .mount(&server)
                .await;
            server
        })
    }

    /// Opens Settings and fills its connection form without raising input events.
    fn fill_connection_form(demo: &mut DemoWorkspace, url: &str, email: &str, token: &str) {
        demo.press("secondary-,");
        let view = demo.view.clone();
        demo.cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                for (input, value) in [
                    (view.settings_url_input.clone(), url),
                    (view.settings_email_input.clone(), email),
                    (view.settings_token_input.clone(), token),
                ] {
                    input.update(cx, |s, cx| s.set_value(value.to_owned(), window, cx));
                }
                cx.notify();
            })
        });
        demo.cx.run_until_parked();
    }

    fn verify_outcome(demo: &mut DemoWorkspace) -> Option<VerifyOutcome> {
        demo.read(|view| match &view.verify {
            VerifyState::Done(outcome) => Some(outcome.clone()),
            _ => None,
        })
    }

    fn wait_for_verify(demo: &mut DemoWorkspace) -> VerifyOutcome {
        demo.run_until("the Verify result", |view| {
            matches!(view.verify, VerifyState::Done(_))
        });
        verify_outcome(demo).unwrap_or_else(|| panic!("Verify finished"))
    }

    fn rendered(demo: &mut DemoWorkspace, selector: &'static str) -> bool {
        demo.cx.debug_bounds(selector).is_some()
    }

    #[gpui::test]
    fn verify_shows_who_signed_in_the_project_count_and_each_permission(cx: &mut TestAppContext) {
        use rusty_jira_application::RequiredPermission;
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_jira(&demo, 200, &RequiredPermission::ALL);
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);

        click(&mut demo, "verify-jira-btn".to_owned());
        let outcome = wait_for_verify(&mut demo);

        let VerifyOutcome::Checked {
            signed_in_as,
            projects,
            permissions,
            readiness,
            summary,
        } = &outcome
        else {
            panic!("expected a checked result, got {outcome:?}");
        };
        assert_eq!(signed_in_as, "Signed in as Live Developer");
        assert_eq!(projects, "3 projects visible");
        assert_eq!(permissions.len(), RequiredPermission::ALL.len());
        assert!(permissions.iter().all(|row| row.granted));
        assert_eq!(*readiness, crate::verify::Readiness::Ready);
        assert_eq!(summary, "Ready: can read and edit");
        assert!(!format!("{outcome:?}").contains(MOCK_TOKEN));

        for selector in [
            "verify-signed-in",
            "verify-projects",
            "verify-summary",
            "verify-scope-note",
            "verify-perm-BROWSE_PROJECTS",
            "verify-perm-CREATE_ISSUES",
            "verify-perm-EDIT_ISSUES",
            "verify-perm-TRANSITION_ISSUES",
            "verify-perm-ASSIGN_ISSUES",
            "verify-perm-ADD_COMMENTS",
        ] {
            assert!(rendered(&mut demo, selector), "{selector} should be shown");
        }

        // Verify stores nothing and leaves the demo session as it was.
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert!(demo.read(|view| view.connection.as_ref().is_some_and(|c| c.is_demo)));
        let service = demo.read(|view| view.service.clone());
        assert!(demo.runtime.block_on(service.connection_snapshot()).is_demo);
    }

    #[gpui::test]
    fn verify_with_browse_only_lists_the_missing_permissions(cx: &mut TestAppContext) {
        use rusty_jira_application::RequiredPermission;
        let mut demo = DemoWorkspace::open(cx);
        let server = mock_jira(&demo, 200, &[RequiredPermission::BrowseProjects]);
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);

        click(&mut demo, "verify-jira-btn".to_owned());
        let VerifyOutcome::Checked {
            permissions,
            summary,
            ..
        } = wait_for_verify(&mut demo)
        else {
            panic!("expected a checked result");
        };
        assert_eq!(
            summary,
            "Read-only: missing Create issues, Edit issues, Transition issues, Assign issues, \
             Add comments"
        );
        assert!(permissions[0].granted);
        assert!(permissions[1..].iter().all(|row| !row.granted));
        assert!(rendered(&mut demo, "verify-summary"));
    }

    #[gpui::test]
    fn verify_with_a_rejected_token_says_to_check_the_email_and_token(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let server = mock_jira(&demo, 401, &[]);
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);

        click(&mut demo, "verify-jira-btn".to_owned());
        let VerifyOutcome::Failed(message) = wait_for_verify(&mut demo) else {
            panic!("a rejected token should fail");
        };
        assert!(
            message.contains("Check the email and API token"),
            "{message}"
        );
        assert!(!message.contains(MOCK_TOKEN));
        assert!(rendered(&mut demo, "verify-error"));
        assert!(!rendered(&mut demo, "verify-signed-in"));
        assert_eq!(
            demo.read(|view| view.error_banner.clone()),
            None,
            "Verify reports in the form, not the error banner"
        );
    }

    #[gpui::test]
    fn editing_the_form_clears_the_verify_result(cx: &mut TestAppContext) {
        use rusty_jira_application::RequiredPermission;
        let mut demo = DemoWorkspace::open(cx);
        let server = mock_jira(&demo, 200, &RequiredPermission::ALL);
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);
        click(&mut demo, "verify-jira-btn".to_owned());
        wait_for_verify(&mut demo);
        assert!(rendered(&mut demo, "verify-signed-in"));

        focus_input(&mut demo, |view| view.settings_email_input.clone());
        demo.cx.simulate_input("x");
        demo.cx.run_until_parked();

        assert_eq!(demo.read(|view| view.verify.clone()), VerifyState::Idle);
        assert!(!rendered(&mut demo, "verify-signed-in"));
    }

    /// Requests `server` has received so far.
    fn received(demo: &DemoWorkspace, server: &wiremock::MockServer) -> usize {
        demo.runtime
            .block_on(server.received_requests())
            .map_or(0, |requests| requests.len())
    }

    #[gpui::test]
    fn a_superseded_verify_result_is_dropped(cx: &mut TestAppContext) {
        use rusty_jira_application::RequiredPermission;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        let server = mock_jira(&demo, 200, &RequiredPermission::ALL);
        // The first check is answered with a rejection, and only long after the test has
        // ended, so it is still in flight when the form is edited however slowly the test
        // runs. Were it not aborted, the wait for it to wind down would time out.
        demo.runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/rest/api/3/myself"))
                .respond_with(ResponseTemplate::new(401).set_delay(Duration::from_secs(60)))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&server),
        );
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);

        click(&mut demo, "verify-jira-btn".to_owned());
        assert_eq!(demo.read(|view| view.verify.clone()), VerifyState::Running);
        let first_task = demo
            .read(|view| view.verify_task.clone())
            .expect("the check is recorded as in flight");
        let deadline = Instant::now() + DemoWorkspace::WAIT_LIMIT;
        while received(&demo, &server) == 0 {
            assert!(Instant::now() < deadline, "the first check was not sent");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Editing supersedes the check in flight; verifying again starts a new one.
        focus_input(&mut demo, |view| view.settings_email_input.clone());
        demo.cx.simulate_input(" ");
        demo.cx.run_until_parked();
        assert_eq!(demo.read(|view| view.verify.clone()), VerifyState::Idle);
        click(&mut demo, "verify-jira-btn".to_owned());

        let outcome = wait_for_verify(&mut demo);
        assert!(
            matches!(outcome, VerifyOutcome::Checked { .. }),
            "{outcome:?}"
        );
        demo.run_until("the superseded check to wind down", |_| {
            first_task.is_finished()
        });
        std::thread::sleep(Duration::from_millis(500));
        demo.cx.run_until_parked();
        assert_eq!(
            verify_outcome(&mut demo),
            Some(outcome),
            "the superseded check must not replace the newer result"
        );
    }

    #[gpui::test]
    fn verify_says_verifying_while_it_runs_and_editing_returns_it_to_idle(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let server = mock_jira(&demo, 401, &[]);
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);
        let release = hold_tokio_worker(&demo);

        click(&mut demo, "verify-jira-btn".to_owned());
        assert_eq!(demo.read(|view| view.verify.clone()), VerifyState::Running);
        assert!(rendered(&mut demo, "verify-jira-btn-running"));
        // Connect is never gated on Verify.
        assert!(rendered(&mut demo, "connect-jira-btn"));

        let first_task = demo
            .read(|view| view.verify_task.clone())
            .expect("the check is recorded as in flight");
        focus_input(&mut demo, |view| view.settings_url_input.clone());
        demo.cx.simulate_input("/");
        demo.cx.run_until_parked();
        release.send(()).expect("release tokio worker");
        demo.run_until("the superseded check to wind down", |_| {
            first_task.is_finished()
        });
        demo.cx.run_until_parked();
        assert_eq!(demo.read(|view| view.verify.clone()), VerifyState::Idle);
        assert!(rendered(&mut demo, "verify-jira-btn"));
    }

    // -------------------------------------------------------------------------
    // Application menu, brand tile and the commands the menus add
    // -------------------------------------------------------------------------

    const MENU_NAMES: [&str; 5] = [
        "app-menu-File",
        "app-menu-Edit",
        "app-menu-View",
        "app-menu-Go",
        "app-menu-Help",
    ];

    fn open_menu(demo: &mut DemoWorkspace) -> Option<usize> {
        let menu = demo.read(|view| view.app_menu.clone());
        demo.cx.update(|_, cx| menu.read(cx).open_menu())
    }

    /// Opens the menu called `name` from the menu button.
    fn open_app_menu(demo: &mut DemoWorkspace, name: &str) {
        click(demo, "app-menu".to_owned());
        if name != "File" {
            click(demo, format!("app-menu-{name}"));
        }
    }

    #[gpui::test]
    fn the_menu_button_opens_the_first_menu_and_shows_every_name(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        assert!(rendered(&mut demo, "app-menu"));
        assert!(!rendered(&mut demo, "app-menu-File"));

        click(&mut demo, "app-menu".to_owned());

        assert_eq!(open_menu(&mut demo), Some(0), "File opens first");
        assert!(
            !rendered(&mut demo, "app-menu"),
            "the names replace the button"
        );
        for name in MENU_NAMES {
            assert!(rendered(&mut demo, name), "{name} should be shown");
        }
    }

    #[gpui::test]
    fn pointing_at_another_name_opens_its_menu(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        click(&mut demo, "app-menu".to_owned());
        let view_name = demo.cx.debug_bounds("app-menu-View").expect("View shown");

        demo.cx
            .simulate_mouse_move(view_name.center(), None, gpui::Modifiers::none());
        demo.cx.run_until_parked();

        assert_eq!(open_menu(&mut demo), Some(2), "View opens on hover");
        for name in MENU_NAMES {
            assert!(rendered(&mut demo, name), "{name} stays shown");
        }
    }

    #[gpui::test]
    fn choosing_help_connecting_to_jira_opens_help(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_app_menu(&mut demo, "Help");
        assert_eq!(open_menu(&mut demo), Some(4));

        demo.press("down enter");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Help);
        assert_eq!(open_menu(&mut demo), None, "choosing folds the menus");
        assert!(rendered(&mut demo, "app-menu"));
        assert_escape_closes_help(&mut demo);
    }

    #[gpui::test]
    fn escape_closes_the_menu_and_shortcuts_work_after(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        click(&mut demo, "app-menu".to_owned());

        demo.press("escape");

        assert_eq!(open_menu(&mut demo), None);
        assert!(rendered(&mut demo, "app-menu"));
        assert!(
            workspace_focused(&mut demo),
            "focus returns to the workspace"
        );
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    }

    #[gpui::test]
    fn a_menu_command_that_moves_focus_keeps_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_app_menu(&mut demo, "Go");

        // Quick lookup is the Go menu's first item.
        demo.press("down enter");
        demo.cx.simulate_input("ARCH");
        demo.cx.run_until_parked();

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
        let typed = demo.read(|view| view.quick_lookup_input.clone());
        let typed = demo.cx.update(|_, cx| typed.read(cx).value().to_string());
        assert_eq!(typed, "ARCH", "typing should reach quick lookup's input");
    }

    #[gpui::test]
    fn a_shortcut_while_the_menu_is_open_folds_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        // Focus-change events carry focus paths only for an active window, as on a desktop.
        demo.cx.update(|window, _| window.activate_window());
        demo.cx.run_until_parked();
        click(&mut demo, "app-menu".to_owned());
        demo.press("secondary-f");
        assert_eq!(
            open_menu(&mut demo),
            None,
            "moving focus to the filter folds it"
        );

        click(&mut demo, "app-menu".to_owned());
        demo.press("secondary-k");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
        assert_eq!(open_menu(&mut demo), None);
        assert!(rendered(&mut demo, "app-menu"));
    }

    #[gpui::test]
    fn opening_settings_over_the_menu_folds_it_and_escape_still_closes_settings(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        click(&mut demo, "app-menu".to_owned());

        demo.press("secondary-,");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert_eq!(open_menu(&mut demo), None, "the overlay replaces the menu");
        demo.press("escape");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    }

    #[gpui::test]
    fn every_menu_item_reaches_a_handler(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let unhandled: Vec<&str> = demo.cx.update(|window, cx| {
            crate::menus::menus()
                .iter()
                .flat_map(|menu| menu.items.iter())
                .filter_map(|item| match item {
                    crate::menus::MenuItem::Action { label, action } => {
                        let available = window.is_action_available(action.as_ref(), cx)
                            || cx.is_action_available(action.as_ref());
                        (!available).then_some(*label)
                    }
                    crate::menus::MenuItem::Separator => None,
                })
                .collect()
        });
        assert!(unhandled.is_empty(), "no handler for {unhandled:?}");
    }

    #[gpui::test]
    fn the_menu_names_render_in_light_and_dark(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        for (action, dark) in [
            (Box::new(UseLightTheme) as Box<dyn gpui::Action>, false),
            (Box::new(UseDarkTheme), true),
        ] {
            demo.cx
                .update(|window, cx| window.dispatch_action(action, cx));
            demo.cx.run_until_parked();
            assert_eq!(
                demo.cx.update(|_, cx| crate::appearance::palette(cx).dark),
                dark
            );
            click(&mut demo, "app-menu".to_owned());
            for name in MENU_NAMES {
                assert!(rendered(&mut demo, name), "{name} in dark={dark}");
            }
            demo.press("escape");
            assert!(rendered(&mut demo, "app-menu"), "button in dark={dark}");
        }
    }

    #[gpui::test]
    fn the_brand_tile_shows_the_app_icon(cx: &mut TestAppContext) {
        let demo = DemoWorkspace::open(cx);
        let icon = demo
            .cx
            .debug_bounds("brand-icon")
            .expect("brand icon shown");
        assert_eq!(icon.size, size(px(22.0), px(22.0)));
        let menu = demo.cx.debug_bounds("app-menu").expect("menu button shown");
        assert!(menu.right() <= icon.left(), "the menu button comes first");
    }

    #[gpui::test]
    fn sign_out_asks_before_purging(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        demo.cx.dispatch_action(SignOut);
        demo.cx.run_until_parked();
        assert!(demo.cx.has_pending_prompt(), "signing out asks first");
        demo.cx.simulate_prompt_answer("Cancel");
        demo.cx.run_until_parked();
        assert!(
            demo.read(|view| view.toast_banner.is_none()),
            "Cancel purges nothing"
        );

        demo.cx.dispatch_action(SignOut);
        demo.cx.run_until_parked();
        demo.cx.simulate_prompt_answer("Sign Out & Purge");
        demo.run_until("the purge to finish", |view| {
            view.toast_banner
                .as_deref()
                .is_some_and(|toast| toast.starts_with("Cleared"))
        });
    }

    #[gpui::test]
    fn keyboard_shortcuts_opens_help_at_the_shortcut_list(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.press("f1");
        let scroll = demo.cx.debug_bounds("help-scroll").expect("help shown");
        let heading = demo
            .cx
            .debug_bounds("help-shortcuts")
            .expect("the shortcut list is part of Help");
        assert!(heading.top() > scroll.bottom(), "F1 opens Help at the top");
        let last = crate::actions::shortcut_rows().len() - 1;
        let last: &'static str = format!("help-shortcut-{last}").leak();
        assert!(rendered(&mut demo, last), "every shortcut row is listed");
        demo.press("escape");

        demo.cx.dispatch_action(ShowKeyboardShortcuts);
        demo.cx.run_until_parked();
        // Scrolling applies when Help is next drawn.
        demo.cx.update(|window, cx| window.draw(cx).clear(cx));
        demo.cx.run_until_parked();

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Help);
        let scroll = demo.cx.debug_bounds("help-scroll").expect("help shown");
        let heading = demo.cx.debug_bounds("help-shortcuts").expect("listed");
        assert!(
            heading.top() >= scroll.top() && heading.top() < scroll.bottom(),
            "the shortcut list is scrolled into view: {heading:?} in {scroll:?}"
        );
        assert_escape_closes_help(&mut demo);
    }

    fn focused(
        demo: &mut DemoWorkspace,
        input: impl FnOnce(&WorkspaceView) -> Entity<InputState>,
    ) -> bool {
        let input = demo.read(input);
        demo.cx
            .update(|window, cx| input.focus_handle(cx).is_focused(window))
    }

    #[gpui::test]
    fn connect_to_jira_opens_settings_at_the_site_address(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.dispatch_action(ConnectToJira);
        demo.cx.run_until_parked();
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert!(focused(&mut demo, |view| view.settings_url_input.clone()));
    }

    #[gpui::test]
    fn verify_connection_with_an_empty_form_asks_for_what_is_missing(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let view = demo.view.clone();
        demo.cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.settings_url_input.update(cx, |s, cx| {
                    s.set_value("https://example.atlassian.net", window, cx)
                });
            })
        });
        demo.cx.dispatch_action(VerifyConnection);
        demo.cx.run_until_parked();

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert_eq!(demo.read(|view| view.verify.clone()), VerifyState::Idle);
        assert!(
            focused(&mut demo, |view| view.settings_email_input.clone()),
            "the first empty field takes focus"
        );
    }

    #[gpui::test]
    fn verify_connection_with_a_filled_form_runs_verify(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let server = mock_jira(&demo, 401, &[]);
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);
        demo.press("escape");

        demo.cx.dispatch_action(VerifyConnection);
        demo.cx.run_until_parked();

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert!(matches!(
            wait_for_verify(&mut demo),
            VerifyOutcome::Failed(_)
        ));
    }

    #[gpui::test]
    fn theme_commands_switch_and_follow_the_system(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.dispatch_action(UseLightTheme);
        demo.cx.run_until_parked();
        assert_eq!(
            demo.read(|view| view.theme_preference),
            ThemePreference::Light
        );
        demo.cx.dispatch_action(UseDarkTheme);
        demo.cx.run_until_parked();
        assert_eq!(
            demo.read(|view| view.theme_preference),
            ThemePreference::Dark
        );
        demo.cx.dispatch_action(FollowSystemTheme);
        demo.cx.run_until_parked();
        assert_eq!(
            demo.read(|view| view.theme_preference),
            ThemePreference::System
        );
    }

    #[gpui::test]
    fn open_in_hierarchy_reveals_the_selected_issue(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // Selecting a row opens its issue, so the list and the inspector agree.
        let pos = list_position(&mut demo, "ARCH-131");
        update_and_redraw(&mut demo, |view| {
            view.list_scroll
                .scroll_to_item(pos, gpui::ScrollStrategy::Center)
        });
        click(&mut demo, "issue-row-ARCH-131".to_owned());
        wait_until_idle(&mut demo, "the clicked row's issue to load");
        assert_eq!(
            demo.read(|view| (view.selected_index, view.active_tab_key.clone())),
            (Some(pos), Some(IssueKey::new("ARCH-131")))
        );

        demo.cx.dispatch_action(OpenInHierarchy);
        wait_for_hierarchy(&mut demo, "ARCH");

        assert_eq!(
            demo.read(|view| view.hierarchy_state.selected_node_key.clone()),
            Some(IssueKey::new("ARCH-131"))
        );
    }

    #[gpui::test]
    fn open_in_hierarchy_reveals_an_issue_opened_while_it_still_loads(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let shown = demo.read(|view| view.active_detail.as_ref().map(|d| d.issue.key.clone()));
        assert_ne!(shown, Some(IssueKey::new("ARCH-118")));

        // Before the new issue's detail arrives, the inspector still holds the one before.
        demo.update_in(|view, window, cx| {
            view.open_issue_in_tab(IssueKey::new("ARCH-118"), None, window, cx);
            view.on_open_in_hierarchy(&OpenInHierarchy, window, cx);
        });
        wait_for_hierarchy(&mut demo, "ARCH");

        assert_eq!(
            demo.read(|view| view.hierarchy_state.selected_node_key.clone()),
            Some(IssueKey::new("ARCH-118"))
        );
    }

    #[gpui::test]
    fn open_in_hierarchy_with_no_issue_open_reveals_the_selected_row(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let pos = list_position(&mut demo, "ARCH-131");
        // As when every tab has been closed and a row is still selected.
        demo.update(|view| {
            view.open_tabs.clear();
            view.active_tab_key = None;
            view.active_detail = None;
            view.selected_index = Some(pos);
        });

        demo.cx.dispatch_action(OpenInHierarchy);
        wait_for_hierarchy(&mut demo, "ARCH");

        assert_eq!(
            demo.read(|view| view.hierarchy_state.selected_node_key.clone()),
            Some(IssueKey::new("ARCH-131"))
        );
    }

    /// Opens `key` in a tab, as quick lookup, a linked issue or a notification do, and waits
    /// until the inspector shows it.
    fn open_in_tab_and_wait(demo: &mut DemoWorkspace, key: &str) {
        let opened = IssueKey::new(key);
        let key = opened.clone();
        demo.update_in(|view, window, cx| view.open_issue_in_tab(key, None, window, cx));
        demo.run_until("the issue opened in a tab to load", |view| {
            view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|detail| detail.issue.key == opened)
        });
    }

    #[gpui::test]
    fn open_in_hierarchy_reveals_the_issue_shown_not_the_list_row(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let pos = list_position(&mut demo, "ARCH-131");
        demo.update(|view| view.selected_index = Some(pos));
        open_in_tab_and_wait(&mut demo, "ARCH-118");
        assert_eq!(
            demo.read(|view| view.selected_index),
            Some(pos),
            "opening a tab leaves the list row selected"
        );

        demo.cx.dispatch_action(OpenInHierarchy);
        wait_for_hierarchy(&mut demo, "ARCH");

        assert_eq!(
            demo.read(|view| view.hierarchy_state.selected_node_key.clone()),
            Some(IssueKey::new("ARCH-118"))
        );
    }

    #[gpui::test]
    fn use_demo_workspace_from_the_menu_closes_settings(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-,");
        demo.cx.dispatch_action(UseDemoWorkspace);
        demo.run_until("settings to close on the demo workspace", |view| {
            view.overlay == ActiveOverlay::None
        });
        assert!(demo.read(|view| view.connection.as_ref().is_some_and(|c| c.is_demo)));
    }

    /// The activity-bar buttons, top to bottom.
    const RAIL_BUTTONS: [&str; 4] = [
        "rail-issues",
        "rail-hierarchy",
        "rail-releases",
        "rail-content-search",
    ];

    /// Where each rail button is drawn on `screen`; fails if one is missing.
    fn rail_bounds(demo: &mut DemoWorkspace, screen: &str) -> Vec<gpui::Bounds<gpui::Pixels>> {
        RAIL_BUTTONS
            .iter()
            .map(|selector| {
                demo.cx
                    .debug_bounds(selector)
                    .unwrap_or_else(|| panic!("{selector} should be shown on {screen}"))
            })
            .collect()
    }

    /// Waits until nothing is loading, so the screen just chosen has been drawn.
    fn wait_until_idle(demo: &mut DemoWorkspace, screen: &str) {
        demo.run_until(screen, |view| view.busy_label.is_none());
    }

    /// Waits until the releases for `project` have loaded.
    fn wait_for_releases(demo: &mut DemoWorkspace, project: &str) {
        let project = ProjectKey::new(project);
        demo.run_until("the releases to load", |view| {
            view.active_view == ActiveView::Releases(project.clone())
                && view.releases_state.fetched_at.is_some()
                && view.busy_label.is_none()
        });
    }

    #[gpui::test]
    fn the_rail_and_app_menu_stay_in_place_on_every_screen(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let expected = rail_bounds(&mut demo, "the project list");
        assert!(rendered(&mut demo, "app-menu"), "menu on the project list");
        let saved_search = demo.read(|view| {
            view.saved_views
                .first()
                .map(|v| format!("sv-{}", v.id))
                .expect("the demo has a saved search")
        });

        for (screen, selector) in [
            ("In progress", "proj-prog-ARCH".to_owned()),
            ("Assigned to me", "nav-my-work".to_owned()),
            ("a saved search", saved_search),
            ("Releases", "proj-rel-ARCH".to_owned()),
            ("Hierarchy", "proj-hier-ARCH".to_owned()),
        ] {
            let before = demo.read(|view| view.active_view.clone());
            click(&mut demo, selector);
            wait_until_idle(&mut demo, screen);
            assert_ne!(
                demo.read(|view| view.active_view.clone()),
                before,
                "the click should have shown {screen}"
            );
            assert_eq!(
                rail_bounds(&mut demo, screen),
                expected,
                "the rail should not move on {screen}"
            );
            assert!(rendered(&mut demo, "app-menu"), "menu on {screen}");
        }

        demo.press("secondary-b");
        assert!(
            demo.read(|view| view.sidebar_collapsed),
            "ctrl-b closes the panel"
        );
        assert_eq!(
            rail_bounds(&mut demo, "Hierarchy with the panel toggled"),
            expected,
            "toggling the panel should not move the rail"
        );
    }

    /// Visits the list, Hierarchy and Releases through the rail, opens an issue from Hierarchy,
    /// goes back to Hierarchy and then to the list, checking the panel keeps `collapsed`.
    fn tour_screens_through_the_rail(demo: &mut DemoWorkspace, collapsed: bool) {
        let check = |demo: &mut DemoWorkspace, screen: &str| {
            assert_eq!(
                demo.read(|view| view.sidebar_collapsed),
                collapsed,
                "the panel state changed on {screen}"
            );
            assert_eq!(
                rendered(demo, "workspace-sidebar"),
                !collapsed,
                "the panel should be shown only while open, on {screen}"
            );
        };
        check(demo, "the project list");
        click(demo, "rail-hierarchy".to_owned());
        wait_for_hierarchy(demo, "ARCH");
        check(demo, "Hierarchy");
        click(demo, "rail-releases".to_owned());
        wait_for_releases(demo, "ARCH");
        check(demo, "Releases");
        click(demo, "rail-hierarchy".to_owned());
        wait_for_hierarchy(demo, "ARCH");
        let opened = IssueKey::new("ARCH-131");
        let key = opened.clone();
        demo.update_in(|view, window, cx| view.open_issue_in_tab(key, None, window, cx));
        demo.run_until("the issue from Hierarchy to open", |view| {
            view.active_tab_key.as_ref() == Some(&opened) && view.busy_label.is_none()
        });
        check(demo, "an issue opened from Hierarchy");
        click(demo, "rail-hierarchy".to_owned());
        wait_for_hierarchy(demo, "ARCH");
        check(demo, "Hierarchy again");
        click(demo, "rail-issues".to_owned());
        wait_until_idle(demo, "the list again");
        check(demo, "the list again");
    }

    #[gpui::test]
    fn an_open_panel_stays_open_across_screens(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        tour_screens_through_the_rail(&mut demo, false);
    }

    #[gpui::test]
    fn a_closed_panel_stays_closed_across_screens(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-b");
        tour_screens_through_the_rail(&mut demo, true);
    }

    #[gpui::test]
    fn rail_buttons_switch_between_the_projects_screens(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        click(&mut demo, "rail-hierarchy".to_owned());
        wait_for_hierarchy(&mut demo, "ARCH");
        click(&mut demo, "rail-issues".to_owned());
        wait_until_idle(&mut demo, "the list");
        assert_eq!(
            demo.read(|view| view.active_view.clone()),
            ActiveView::Project {
                key: ProjectKey::new("ARCH"),
                preset: ProjectPreset::All,
            }
        );
        click(&mut demo, "rail-releases".to_owned());
        wait_for_releases(&mut demo, "ARCH");

        click(&mut demo, "nav-my-work".to_owned());
        wait_until_idle(&mut demo, "Assigned to me");
        click(&mut demo, "rail-issues".to_owned());
        assert_eq!(
            demo.read(|view| view.active_view.clone()),
            ActiveView::MyWork,
            "Issues should keep an issue list that is already showing"
        );
    }

    #[gpui::test]
    fn rail_hierarchy_from_assigned_to_me_opens_the_last_project(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.select_project(ProjectKey::new("PLAT"), ProjectPreset::All, window, cx)
        });
        wait_until_idle(&mut demo, "the PLAT list");
        click(&mut demo, "nav-my-work".to_owned());
        wait_until_idle(&mut demo, "Assigned to me");
        demo.press("secondary-b");

        click(&mut demo, "rail-hierarchy".to_owned());

        wait_for_hierarchy(&mut demo, "PLAT");
    }

    #[gpui::test]
    fn rail_project_screens_without_projects_say_so_and_stay_put(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        click(&mut demo, "nav-my-work".to_owned());
        wait_until_idle(&mut demo, "Assigned to me");
        demo.press("secondary-b");
        demo.update(|view| view.projects.clear());

        for button in ["rail-hierarchy", "rail-releases"] {
            demo.update(|view| view.toast_banner = None);
            click(&mut demo, button.to_owned());
            let (active, toast) =
                demo.read(|view| (view.active_view.clone(), view.toast_banner.clone()));
            assert_eq!(active, ActiveView::MyWork, "{button} should stay put");
            let toast = toast.unwrap_or_else(|| panic!("{button} should explain why"));
            assert!(toast.contains("No projects"), "{button}: {toast}");
        }
    }

    #[gpui::test]
    fn the_rail_chevron_and_ctrl_b_toggle_the_panel_and_store_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(rendered(&mut demo, "workspace-sidebar"));

        click(&mut demo, "rail-toggle-sidebar".to_owned());
        assert!(demo.read(|view| view.sidebar_collapsed), "chevron closes");
        assert!(!rendered(&mut demo, "workspace-sidebar"));
        assert!(rendered(&mut demo, "rail-issues"));
        stored_preferences_when(&mut demo, "a closed panel to be stored", |prefs| {
            prefs.sidebar_collapsed
        });

        demo.press("secondary-b");
        assert!(!demo.read(|view| view.sidebar_collapsed), "ctrl-b opens");
        assert!(rendered(&mut demo, "workspace-sidebar"));
        stored_preferences_when(&mut demo, "an open panel to be stored", |prefs| {
            !prefs.sidebar_collapsed
        });

        demo.press("secondary-b");
        assert!(demo.read(|view| view.sidebar_collapsed), "ctrl-b closes");
        click(&mut demo, "rail-toggle-sidebar".to_owned());
        assert!(!demo.read(|view| view.sidebar_collapsed), "chevron opens");
        assert!(rendered(&mut demo, "workspace-sidebar"));
    }

    #[gpui::test]
    fn a_stored_closed_panel_opens_closed_with_the_rail(cx: &mut TestAppContext) {
        let mut demo =
            DemoWorkspace::open_with_stored_preferences(cx, |prefs| prefs.sidebar_collapsed = true);
        wait_for_workspace_loaded(&mut demo);

        assert!(demo.read(|view| view.sidebar_collapsed));
        assert!(!rendered(&mut demo, "workspace-sidebar"));
        rail_bounds(&mut demo, "start-up with a closed panel");
    }

    #[gpui::test]
    fn a_density_change_survives_a_restart(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert_eq!(demo.read(|view| view.density), ListDensity::Compact);

        click(&mut demo, "density-toggle".to_owned());
        assert_eq!(demo.read(|view| view.density), ListDensity::Comfortable);
        stored_preferences_when(&mut demo, "the comfortable density to be stored", |prefs| {
            prefs.density == ListDensity::Comfortable
        });

        // A restart boots a new service on the same cache.
        let storage = demo.storage.clone();
        drop(demo);
        let runtime = DemoWorkspace::runtime(cx);
        let credentials = Arc::new(InMemoryCredentialStore::new());
        let mut restarted = DemoWorkspace::open_on(cx, runtime, storage, credentials, |_| {});
        wait_for_workspace_loaded(&mut restarted);
        assert_eq!(
            restarted.read(|view| view.density),
            ListDensity::Comfortable
        );
    }

    #[test]
    fn the_sidebar_toggle_points_the_way_the_panel_will_move() {
        assert_eq!(
            sidebar_toggle_look(false),
            (StrokeIcon::ChevronLeft, "Hide sidebar")
        );
        assert_eq!(
            sidebar_toggle_look(true),
            (StrokeIcon::ChevronRight, "Show sidebar")
        );
    }

    #[gpui::test]
    fn local_filter_is_wide_enough_for_its_placeholder(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(
            !demo.read(|view| view.sidebar_collapsed),
            "the panel is open"
        );

        let input = demo.read(|view| view.local_filter_input.clone());
        let (placeholder, needed) = demo.cx.update(|window, cx| {
            let placeholder = input.read(cx).presentation().placeholder().clone();
            // `Input::small()` draws `text_sm` (0.875 rem) inside 8 px padding and a 1 px
            // border on each side.
            let font_size = window.rem_size() * 0.875;
            let run = window.text_style().to_run(placeholder.len());
            let text = window
                .text_system()
                .shape_line(placeholder.clone(), font_size, &[run], None)
                .width;
            (placeholder, text + px(2.0 * (8.0 + 1.0)))
        });
        assert!(
            placeholder.contains(&shortcut_label("secondary-f")),
            "the placeholder should name the shortcut as the platform does: {placeholder}"
        );

        let filter = demo
            .cx
            .debug_bounds("local-filter")
            .expect("local filter drawn");
        assert!(
            filter.size.width >= needed,
            "the filter is {:?} wide, but {placeholder:?} needs {needed:?}",
            filter.size.width
        );
        let row = demo
            .cx
            .debug_bounds("list-chip-row")
            .expect("chip row drawn");
        assert!(
            row.size.height < px(40.0),
            "the chip row should stay on one line, not {:?}",
            row.size.height
        );
    }

    #[gpui::test]
    fn settings_appearance_controls_stay_inside_the_dialog(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-,");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);

        let dialog = demo
            .cx
            .debug_bounds("settings-dialog")
            .expect("settings dialog drawn");
        for selector in [
            "set-theme-toggle",
            "set-theme-system",
            "set-offline-toggle",
            "set-sidebar-per-screen",
            "set-remember-widths",
            "set-collapse-panes",
        ] {
            let control = demo
                .cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} drawn"));
            assert!(
                control.left() >= dialog.left()
                    && control.right() <= dialog.right()
                    && control.top() >= dialog.top()
                    && control.bottom() <= dialog.bottom(),
                "{selector} at {control:?} should sit inside the dialog at {dialog:?}"
            );
        }
    }

    #[gpui::test]
    fn content_search_lights_its_rail_icon_beside_the_current_screen(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        demo.press("secondary-shift-f");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::ContentSearch);
        assert_eq!(
            demo.read(|view| view.rail_highlight()),
            RailHighlight {
                issues: true,
                hierarchy: false,
                releases: false,
                content_search: true,
                notifications: false,
            },
            "from the list: Issues and Content search only"
        );

        demo.press("escape");
        click(&mut demo, "rail-releases".to_owned());
        wait_for_releases(&mut demo, "ARCH");
        demo.press("secondary-shift-f");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::ContentSearch);
        assert_eq!(
            demo.read(|view| view.rail_highlight()),
            RailHighlight {
                issues: false,
                hierarchy: false,
                releases: true,
                content_search: true,
                notifications: false,
            },
            "from Releases: Releases and Content search only"
        );
    }

    #[gpui::test]
    fn the_title_bar_settings_button_opens_settings(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        click(&mut demo, "hdr-settings".to_owned());
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
    }

    #[gpui::test]
    fn toggling_the_sidebar_keeps_the_hierarchy_graph_scroll(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        click(&mut demo, "rail-hierarchy".to_owned());
        wait_for_hierarchy(&mut demo, "ARCH");
        let graph = demo.read(|view| view.hierarchy_state.graph_scroll.clone());
        let overflow = graph.max_offset().x;
        assert!(
            overflow > px(0.0),
            "with the panel open the graph should overflow its pane"
        );

        let scrolled = gpui::point(-overflow.min(px(120.0)), px(0.0));
        graph.set_offset(scrolled);
        demo.update_in(|_, _, cx| cx.notify());
        assert_eq!(graph.offset(), scrolled, "a redraw keeps the offset");

        demo.press("secondary-b");
        assert!(
            demo.read(|view| view.sidebar_collapsed),
            "ctrl-b hides the panel"
        );
        let hidden_overflow = graph.max_offset().x;
        assert_eq!(
            graph.offset().x,
            scrolled.x.max(-hidden_overflow),
            "hiding the panel should move the graph only as far as it no longer overflows \
             (it overflows by {hidden_overflow:?})"
        );

        demo.press("secondary-b");
        assert!(
            !demo.read(|view| view.sidebar_collapsed),
            "ctrl-b shows the panel"
        );
        assert_eq!(
            graph.offset(),
            scrolled,
            "showing the panel again should bring back the graph's scroll"
        );
    }

    /// Synthetic three-paragraph description (one paragraph has a hard break), the shape that
    /// saving used to flatten into one paragraph (issue #10).
    fn multi_paragraph_description() -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "type": "doc",
            "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "First"}]},
                {"type": "paragraph", "content": [
                    {"type": "text", "text": "Second"},
                    {"type": "hardBreak"},
                    {"type": "text", "text": "continued"}
                ]},
                {"type": "paragraph", "content": [{"type": "text", "text": "Third"}]}
            ]
        })
    }

    /// Opens the loaded issue's description editor as if Jira had returned `description`: the
    /// detail's description is replaced and the inspector inputs are refilled from it.
    fn edit_description_of_loaded_issue(
        demo: &mut DemoWorkspace,
        description: Option<serde_json::Value>,
    ) {
        demo.update_in(|view, window, cx| {
            let mut bundle = view.active_detail.clone().expect("an issue is loaded");
            bundle.issue.description_adf = description;
            view.populate_inspector_inputs(&bundle, window, cx);
            view.active_detail = Some(bundle);
            view.editing_description = true;
        });
    }

    fn description_text(demo: &mut DemoWorkspace) -> String {
        let view = demo.view.clone();
        demo.cx
            .update(|_, cx| view.read(cx).description_input.read(cx).value().to_string())
    }

    fn save_outcome(demo: &mut DemoWorkspace) -> (Option<String>, Option<String>, Option<String>) {
        demo.update_in(|view, window, cx| view.save_active_edits(false, window, cx));
        demo.read(|view| {
            (
                view.toast_banner.clone(),
                view.busy_label.clone(),
                view.error_banner.clone(),
            )
        })
    }

    #[gpui::test]
    fn saving_an_unchanged_multi_paragraph_description_sends_nothing(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        edit_description_of_loaded_issue(&mut demo, Some(multi_paragraph_description()));
        assert_eq!(
            description_text(&mut demo),
            "First\nSecond\ncontinued\nThird"
        );

        let (toast, busy, error) = save_outcome(&mut demo);

        assert_eq!(toast.as_deref(), Some("No unsaved changes."));
        assert_eq!(busy, None, "nothing should be submitted to Jira");
        assert_eq!(error, None);
    }

    #[gpui::test]
    fn saving_an_untouched_empty_description_sends_nothing(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        edit_description_of_loaded_issue(&mut demo, None);

        let (toast, busy, error) = save_outcome(&mut demo);

        assert_eq!(toast.as_deref(), Some("No unsaved changes."));
        assert_eq!(busy, None, "an empty document should not be sent");
        assert_eq!(error, None);
    }

    #[gpui::test]
    fn a_description_edit_that_cannot_be_mapped_is_refused_with_an_error(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        edit_description_of_loaded_issue(&mut demo, Some(multi_paragraph_description()));
        let edited = "First\nThird";
        demo.update_in(|view, window, cx| {
            view.description_input
                .update(cx, |s, cx| s.set_value(edited, window, cx));
        });

        let (_, busy, error) = save_outcome(&mut demo);

        assert_eq!(busy, None, "nothing should be submitted to Jira");
        let error = error.expect("the refusal should be shown");
        assert!(error.contains("cannot be saved"), "{error}");
        assert!(
            demo.read(|view| view.editing_description),
            "the editor stays open"
        );
        assert_eq!(description_text(&mut demo), edited, "the draft is kept");
    }

    #[test]
    fn an_unreadable_description_is_never_overwritten_by_editor_text() {
        let unreadable = serde_json::json!({"type": "paragraph", "content": []});

        assert!(
            edited_description_adf(Some(&unreadable), "New text").is_err(),
            "replacing a description that cannot be read would lose it"
        );
        assert_eq!(
            edited_description_adf(Some(&unreadable), "").expect("blank text"),
            Some(unreadable)
        );
    }

    #[test]
    fn a_note_that_cannot_be_appended_is_reported() {
        let broken = serde_json::json!({"type": "doc", "content": "oops"});

        assert!(edited_description_adf(Some(&broken), "Note").is_err());
    }

    // -------------------------------------------------------------------------
    // Per-tab edits (issue #13)
    // -------------------------------------------------------------------------

    /// Moves keyboard focus into the multi-line text area chosen by `input`.
    fn focus_textarea(
        demo: &mut DemoWorkspace,
        input: impl FnOnce(&WorkspaceView) -> Entity<TextareaState>,
    ) {
        let input = demo.read(input);
        demo.cx.update(|window, cx| {
            let handle = input.focus_handle(cx);
            window.focus(&handle, cx);
        });
        demo.cx.run_until_parked();
    }

    /// Opens `key` in a tab and waits until its detail has loaded into the inspector.
    fn open_tab_and_wait(demo: &mut DemoWorkspace, key: &IssueKey) {
        let target = key.clone();
        demo.update_in(|view, window, cx| view.open_issue_in_tab(target, None, window, cx));
        let target = key.clone();
        demo.run_until("the issue detail to load", move |view| {
            view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.issue.key == target)
        });
    }

    /// The loaded issue and another listed issue, for switching between two tabs.
    fn two_issue_keys(demo: &mut DemoWorkspace) -> (IssueKey, IssueKey) {
        wait_for_workspace_loaded(demo);
        demo.read(|view| {
            let a = view.active_tab_key.clone().expect("an issue is open");
            let b = view
                .issues
                .iter()
                .map(|i| i.key.clone())
                .find(|k| k != &a)
                .expect("a second issue is listed");
            (a, b)
        })
    }

    fn input_text(
        demo: &mut DemoWorkspace,
        input: impl FnOnce(&WorkspaceView) -> Entity<InputState>,
    ) -> String {
        let view = demo.view.clone();
        demo.cx
            .update(|_, cx| input(view.read(cx)).read(cx).value().to_string())
    }

    fn comment_text(demo: &mut DemoWorkspace) -> String {
        let view = demo.view.clone();
        demo.cx
            .update(|_, cx| view.read(cx).comment_input.read(cx).value().to_string())
    }

    fn tab_dirty(demo: &mut DemoWorkspace, key: &IssueKey) -> bool {
        demo.read(|view| {
            view.open_tabs
                .iter()
                .find(|t| &t.key == key)
                .is_some_and(|t| t.dirty)
        })
    }

    /// Opens the summary editor of the loaded issue and types `text` into it.
    fn type_into_summary(demo: &mut DemoWorkspace, text: &str) {
        update_and_redraw(demo, |view| view.editing_summary = true);
        focus_input(demo, |view| view.summary_input.clone());
        demo.cx.simulate_input(text);
        demo.cx.run_until_parked();
    }

    fn type_comment(demo: &mut DemoWorkspace, text: &str) {
        focus_textarea(demo, |view| view.comment_input.clone());
        demo.cx.simulate_input(text);
        demo.cx.run_until_parked();
    }

    #[gpui::test]
    fn a_summary_edit_survives_switching_tabs(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        type_into_summary(&mut demo, " edited");
        let edited = input_text(&mut demo, |view| view.summary_input.clone());
        assert!(edited.contains("edited"), "{edited}");

        open_tab_and_wait(&mut demo, &b);
        assert_ne!(
            input_text(&mut demo, |view| view.summary_input.clone()),
            edited,
            "tab B shows its own summary"
        );
        open_tab_and_wait(&mut demo, &a);

        assert_eq!(
            input_text(&mut demo, |view| view.summary_input.clone()),
            edited,
            "the edit on A is still there"
        );
        assert!(
            demo.read(|view| view.editing_summary),
            "A's editor is open again"
        );
        assert!(tab_dirty(&mut demo, &a), "A is still marked unsaved");
        assert!(!tab_dirty(&mut demo, &b), "B has no edits");
    }

    #[gpui::test]
    fn a_comment_typed_on_another_tab_comes_back(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        type_comment(&mut demo, "Half-written comment");

        open_tab_and_wait(&mut demo, &b);
        assert_eq!(comment_text(&mut demo), "", "B has its own comment box");
        assert!(tab_dirty(&mut demo, &a), "A's comment counts as unsaved");
        open_tab_and_wait(&mut demo, &a);

        assert_eq!(comment_text(&mut demo), "Half-written comment");
    }

    #[gpui::test]
    fn closing_a_tab_with_a_typed_comment_asks_first(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        type_comment(&mut demo, "Half-written comment");

        let target = a.clone();
        demo.update_in(|view, window, cx| view.close_tab(target, false, window, cx));

        assert_eq!(
            demo.read(|view| view.close_tab_warning.clone()),
            Some(a.clone())
        );
        assert!(
            demo.read(|view| view.open_tabs.iter().any(|t| t.key == a)),
            "the tab stays open while asking"
        );
        assert!(tab_dirty(&mut demo, &a), "a typed comment marks the tab");
    }

    #[gpui::test]
    fn changing_a_field_back_to_its_original_clears_the_dirty_mark(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        type_into_summary(&mut demo, "x");
        assert!(tab_dirty(&mut demo, &a), "typing marks the tab");

        demo.press("backspace");

        assert!(
            !tab_dirty(&mut demo, &a),
            "the summary is back to its original value"
        );
    }

    #[gpui::test]
    fn a_saved_edit_clears_but_a_typed_comment_survives_the_reload(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        type_into_summary(&mut demo, " saved");
        let edited = input_text(&mut demo, |view| view.summary_input.clone());
        type_comment(&mut demo, "Still typing");

        demo.update_in(|view, window, cx| view.save_active_edits(false, window, cx));
        let expected = edited.trim().to_owned();
        demo.run_until("the saved issue to reload", move |view| {
            view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.issue.summary == expected)
        });

        assert!(
            !demo.read(|view| view.editing_summary),
            "the saved editor closes"
        );
        assert_eq!(comment_text(&mut demo), "Still typing");
        assert!(tab_dirty(&mut demo, &a), "the comment is still unsaved");
    }

    #[gpui::test]
    fn a_summary_edit_survives_the_reload_after_a_transition(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        type_into_summary(&mut demo, " moving");
        let edited = input_text(&mut demo, |view| view.summary_input.clone());
        let transition = demo.read(|view| {
            let detail = view.active_detail.as_ref().expect("an issue is loaded");
            detail
                .transitions
                .iter()
                .find(|t| {
                    t.required_fields().is_empty() && t.to_status.name != detail.issue.status.name
                })
                .cloned()
                .expect("a transition without required fields")
        });
        let target = transition.to_status.name.clone();

        let key = a.clone();
        demo.update_in(|view, window, cx| {
            let request = TransitionRequest {
                transition_id: transition.id,
                fields: BTreeMap::new(),
                comment_adf: None,
            };
            view.execute_transition_request(demo_site(), key, request, window, cx);
        });
        demo.run_until("the transitioned issue to reload", move |view| {
            view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.issue.status.name == target)
        });

        assert_eq!(
            input_text(&mut demo, |view| view.summary_input.clone()),
            edited
        );
        assert!(
            demo.read(|view| view.editing_summary),
            "the editor stays open"
        );
        assert!(tab_dirty(&mut demo, &a));
    }

    #[gpui::test]
    fn reloading_server_state_after_a_conflict_drops_the_edit_but_keeps_the_comment(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        let original = input_text(&mut demo, |view| view.summary_input.clone());
        type_into_summary(&mut demo, " conflicting");
        type_comment(&mut demo, "Still typing");

        let key = a.clone();
        demo.update_in(|view, window, cx| view.reload_server_state(key, window, cx));
        let key = a.clone();
        demo.run_until("the issue to reload", move |view| {
            view.busy_label.is_none() && view.inputs_issue.as_ref() == Some(&key)
        });

        assert_eq!(
            input_text(&mut demo, |view| view.summary_input.clone()),
            original,
            "the server's summary replaces the conflicting edit"
        );
        assert!(!demo.read(|view| view.editing_summary));
        assert_eq!(comment_text(&mut demo), "Still typing");
    }

    #[gpui::test]
    fn quit_asks_about_a_comment_typed_after_a_failed_load(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // A failed load leaves the previous issue on screen with the inputs detached from it.
        demo.update(|view| view.inputs_issue = None);
        let comment_input = demo.read(|view| view.comment_input.clone());
        demo.cx.update(|window, cx| {
            comment_input.update(cx, |input, cx| {
                input.set_value("Typed after the failure", window, cx)
            })
        });
        demo.cx.run_until_parked();

        demo.press("secondary-q");

        assert!(
            demo.cx.has_pending_prompt(),
            "the comment on screen should not be lost unasked"
        );
    }

    /// A description with a panel, which cannot be edited as plain text, so the editor appends
    /// a note instead.
    fn panel_description() -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "type": "doc",
            "content": [
                {"type": "panel", "attrs": {"panelType": "info"}, "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Read me"}]}
                ]}
            ]
        })
    }

    #[gpui::test]
    fn preview_then_append_note_keeps_the_typed_note(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            let mut bundle = view.active_detail.clone().expect("an issue is loaded");
            bundle.issue.description_adf = Some(panel_description());
            view.populate_inspector_inputs(&bundle, window, cx);
            view.active_detail = Some(bundle);
            cx.notify();
        });

        click(&mut demo, "toggle-desc-edit".to_owned());
        assert!(demo.read(|view| view.editing_description));
        assert_eq!(description_text(&mut demo), "", "a note starts empty");
        focus_textarea(&mut demo, |view| view.description_input.clone());
        demo.cx.simulate_input("My note");
        demo.cx.run_until_parked();

        click(&mut demo, "toggle-desc-edit".to_owned());
        assert!(!demo.read(|view| view.editing_description), "previewing");
        click(&mut demo, "toggle-desc-edit".to_owned());

        assert!(demo.read(|view| view.editing_description));
        assert_eq!(description_text(&mut demo), "My note");
    }

    #[gpui::test]
    fn hiding_the_labels_editor_discards_its_edit(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        let original = input_text(&mut demo, |view| view.labels_input.clone());

        click(&mut demo, "edit-labels-btn".to_owned());
        assert!(demo.read(|view| view.editing_labels));
        focus_input(&mut demo, |view| view.labels_input.clone());
        demo.cx.simulate_input(", hidden-label");
        demo.cx.run_until_parked();
        assert!(tab_dirty(&mut demo, &a), "the label edit is unsaved");

        click(&mut demo, "edit-labels-btn".to_owned());

        assert!(!demo.read(|view| view.editing_labels));
        assert_eq!(
            input_text(&mut demo, |view| view.labels_input.clone()),
            original,
            "hiding the editor discards the label edit"
        );
        assert!(!tab_dirty(&mut demo, &a));
        let (toast, busy, _) = save_outcome(&mut demo);
        assert_eq!(toast.as_deref(), Some("No unsaved changes."));
        assert_eq!(busy, None, "the hidden label is never submitted");
    }

    /// Whether keyboard focus is in the inspector itself, rather than in one of its fields.
    fn inspector_focused(demo: &mut DemoWorkspace) -> bool {
        let view = demo.view.clone();
        demo.cx
            .update(|window, cx| view.read(cx).inspector_focus_handle.is_focused(window))
    }

    /// Cancels the inline edit with escape, then checks that only the edit was cancelled: a
    /// message already shown stays, focus stays in the inspector and the workspace shortcuts
    /// still work.
    fn escape_cancels_only_the_edit(demo: &mut DemoWorkspace, key: &IssueKey) {
        demo.press("escape");
        assert!(
            inspector_focused(demo),
            "escape keeps focus in the inspector"
        );
        assert!(!tab_dirty(demo, key), "the cancelled edit is not unsaved");
        assert_eq!(
            demo.read(|view| view.toast_banner.clone()).as_deref(),
            Some("Kept"),
            "the escape that cancels the edit does nothing else"
        );
        let (toast, busy, _) = save_outcome(demo);
        assert_eq!(toast.as_deref(), Some("No unsaved changes."));
        assert_eq!(busy, None, "the cancelled edit is never submitted");
        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "workspace shortcuts work after the edit is cancelled"
        );
    }

    #[gpui::test]
    fn a_summary_edit_takes_focus_and_escape_cancels_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        let original = input_text(&mut demo, |view| view.summary_input.clone());
        update_and_redraw(&mut demo, |view| view.toast_banner = Some("Kept".into()));

        click(&mut demo, "summary-heading".to_owned());
        assert!(demo.read(|view| view.editing_summary));
        assert!(
            focused(&mut demo, |view| view.summary_input.clone()),
            "the summary field takes focus when the edit starts"
        );
        demo.cx.simulate_input(" changed");
        demo.cx.run_until_parked();
        assert!(tab_dirty(&mut demo, &a));

        demo.press("escape");
        assert!(
            !demo.read(|view| view.editing_summary),
            "escape ends the edit"
        );
        assert_eq!(
            input_text(&mut demo, |view| view.summary_input.clone()),
            original,
            "escape discards what was typed"
        );
        // A second escape would clear the banner; only the first one is checked here.
        update_and_redraw(&mut demo, |view| view.toast_banner = Some("Kept".into()));
        click(&mut demo, "summary-heading".to_owned());
        demo.cx.simulate_input(" again");
        demo.cx.run_until_parked();
        escape_cancels_only_the_edit(&mut demo, &a);
    }

    #[gpui::test]
    fn a_labels_edit_takes_focus_and_escape_cancels_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        let original = input_text(&mut demo, |view| view.labels_input.clone());
        update_and_redraw(&mut demo, |view| view.toast_banner = Some("Kept".into()));

        click(&mut demo, "edit-labels-btn".to_owned());
        assert!(
            focused(&mut demo, |view| view.labels_input.clone()),
            "the labels field takes focus when the edit starts"
        );
        demo.cx.simulate_input(", escaped-label");
        demo.cx.run_until_parked();

        escape_cancels_only_the_edit(&mut demo, &a);
        assert!(
            !demo.read(|view| view.editing_labels),
            "escape ends the edit"
        );
        assert_eq!(
            input_text(&mut demo, |view| view.labels_input.clone()),
            original
        );
    }

    #[gpui::test]
    fn escape_in_the_description_editor_returns_to_the_preview_keeping_the_text(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        update_and_redraw(&mut demo, |view| view.toast_banner = Some("Kept".into()));

        click(&mut demo, "toggle-desc-edit".to_owned());
        let input = demo.read(|view| view.description_input.clone());
        assert!(
            demo.cx
                .update(|window, cx| input.focus_handle(cx).is_focused(window)),
            "the description field takes focus when the edit starts"
        );
        demo.cx.simulate_input("Typed note");
        demo.cx.run_until_parked();
        let typed = description_text(&mut demo);

        demo.press("escape");
        assert!(
            !demo.read(|view| view.editing_description),
            "escape leaves the editor"
        );
        assert!(
            inspector_focused(&mut demo),
            "escape keeps focus in the inspector"
        );
        assert_eq!(
            demo.read(|view| view.toast_banner.clone()).as_deref(),
            Some("Kept")
        );
        click(&mut demo, "toggle-desc-edit".to_owned());
        assert_eq!(
            description_text(&mut demo),
            typed,
            "a longer text is not lost to one key: returning to the editor shows it again"
        );
    }

    #[gpui::test]
    fn inspector_text_matching_the_baseline_is_not_an_edit(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let mut issue = demo.read(|view| view.issues[0].clone());
        issue.summary = "Ship it".into();
        issue.labels = vec!["alpha".into(), "beta".into()];
        issue.description_adf = Some(AdfDocument::from_plain_text("Body").into_value());

        let unchanged = inspector_patch(&issue, " Ship it ", "alpha,  beta, ", Some("Body\n"))
            .expect("mappable");
        assert!(unchanged.is_empty(), "{unchanged:?}");

        let edited = inspector_patch(&issue, "Ship it now", "alpha, beta", None).expect("mappable");
        assert_eq!(edited.summary.as_deref(), Some("Ship it now"));
        assert_eq!(edited.labels, None);
        assert_eq!(edited.description_adf, None);
    }

    #[test]
    fn a_blank_note_on_a_rich_description_changes_nothing() {
        let rich = panel_description();

        assert_eq!(
            edited_description_adf(Some(&rich), "").expect("blank note"),
            Some(rich)
        );
    }

    // -------------------------------------------------------------------------
    // Write results per tab (issue #12)
    // -------------------------------------------------------------------------

    /// Holds every write back until the returned gate is given permits, so a test can switch
    /// tabs before a write's result arrives.
    fn hold_writes(demo: &mut DemoWorkspace) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let held = gate.clone();
        demo.update(|view| view.write_gate = Some(held));
        gate
    }

    fn writes_sent(demo: &mut DemoWorkspace) -> usize {
        demo.read(|view| view.writes_sent)
    }

    /// The comments loaded for the issue on screen.
    fn shown_comments(demo: &mut DemoWorkspace) -> Vec<Comment> {
        demo.read(|view| {
            view.active_detail
                .as_ref()
                .map(|d| d.comments.clone())
                .unwrap_or_default()
        })
    }

    /// A transition of the loaded issue that needs no extra fields and changes its status.
    fn simple_transition(demo: &mut DemoWorkspace) -> Transition {
        demo.read(|view| {
            let detail = view.active_detail.as_ref().expect("an issue is loaded");
            detail
                .transitions
                .iter()
                .find(|t| {
                    t.required_fields().is_empty() && t.to_status.name != detail.issue.status.name
                })
                .cloned()
                .expect("a transition without required fields")
        })
    }

    /// The site of the demo workspace's issues.
    fn demo_site() -> SiteId {
        SiteId::new("demo-site")
    }

    fn transition_request(transition: &Transition) -> TransitionRequest {
        TransitionRequest {
            transition_id: transition.id.clone(),
            fields: BTreeMap::new(),
            comment_adf: None,
        }
    }

    fn comment_posted(view: &WorkspaceView) -> bool {
        view.toast_banner
            .as_deref()
            .is_some_and(|t| t.starts_with("Comment posted"))
    }

    fn transition_done(view: &WorkspaceView) -> bool {
        view.toast_banner
            .as_deref()
            .is_some_and(|t| t.contains("moved to"))
    }

    /// Sends a summary edit for the loaded issue against a baseline Jira no longer matches, as
    /// if someone else had changed the summary meanwhile, so the save meets a conflict.
    fn save_against_a_stale_baseline(demo: &mut DemoWorkspace) {
        let mut stale = demo.read(|view| {
            view.active_detail
                .as_ref()
                .map(|d| d.issue.clone())
                .expect("an issue is loaded")
        });
        stale.summary.push_str(" (stale)");
        let patch = IssuePatch {
            summary: Some("Mine".into()),
            ..Default::default()
        };
        demo.update_in(|view, window, cx| view.submit_issue_patch(stale, patch, false, window, cx));
    }

    #[gpui::test]
    fn a_comment_posted_on_a_lands_on_a_after_switching_to_b(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        let a_comments = shown_comments(&mut demo).len();
        let gate = hold_writes(&mut demo);
        type_comment(&mut demo, "Posted on A");
        demo.update_in(|view, window, cx| view.submit_comment(window, cx));

        open_tab_and_wait(&mut demo, &b);
        type_comment(&mut demo, "Typing on B");
        let b_comments = shown_comments(&mut demo).len();
        gate.add_permits(1);
        demo.run_until("the comment on A to be posted", comment_posted);

        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(b.clone())
        );
        assert_eq!(
            comment_text(&mut demo),
            "Typing on B",
            "B's comment box is kept"
        );
        assert!(
            tab_dirty(&mut demo, &b),
            "B's typed comment is still unsaved"
        );
        assert_eq!(
            shown_comments(&mut demo).len(),
            b_comments,
            "the comment is not added to B"
        );
        assert!(!tab_dirty(&mut demo, &a), "A has nothing left unsaved");

        open_tab_and_wait(&mut demo, &a);
        assert_eq!(
            comment_text(&mut demo),
            "",
            "the posted text is not put back"
        );
        let comments = shown_comments(&mut demo);
        assert_eq!(comments.len(), a_comments + 1);
        assert!(
            comments
                .iter()
                .any(|c| c.body_adf.to_string().contains("Posted on A")),
            "the comment is on A"
        );
    }

    #[gpui::test]
    fn a_save_on_a_does_not_switch_tabs_or_touch_b(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        let gate = hold_writes(&mut demo);
        type_into_summary(&mut demo, " saved on A");
        let saved = input_text(&mut demo, |view| view.summary_input.clone())
            .trim()
            .to_owned();
        demo.update_in(|view, window, cx| view.save_active_edits(false, window, cx));

        open_tab_and_wait(&mut demo, &b);
        type_into_summary(&mut demo, " typing on B");
        let b_summary = input_text(&mut demo, |view| view.summary_input.clone());
        gate.add_permits(1);
        let expected = format!("Saved {a}");
        demo.run_until("the save on A to finish", move |view| {
            view.toast_banner.as_deref() == Some(expected.as_str())
        });

        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(b.clone()),
            "the result does not switch tabs"
        );
        assert_eq!(
            input_text(&mut demo, |view| view.summary_input.clone()),
            b_summary
        );
        assert!(
            demo.read(|view| view.editing_summary),
            "B's editor stays open"
        );
        assert!(tab_dirty(&mut demo, &b));
        assert!(
            !tab_dirty(&mut demo, &a),
            "A's saved edit is no longer unsaved"
        );
        let a_title = demo.read(|view| {
            view.open_tabs
                .iter()
                .find(|t| t.key == a)
                .map(|t| t.summary.clone())
        });
        assert_eq!(a_title, Some(saved.clone()), "A's tab shows its new title");

        open_tab_and_wait(&mut demo, &a);
        assert_eq!(
            input_text(&mut demo, |view| view.summary_input.clone()),
            saved
        );
        assert!(
            !demo.read(|view| view.editing_summary),
            "A's saved editor is closed"
        );
    }

    #[gpui::test]
    fn a_transition_on_a_does_not_switch_tabs_or_touch_b(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        let transition = simple_transition(&mut demo);
        let target = transition.to_status.name.clone();
        let gate = hold_writes(&mut demo);
        let key = a.clone();
        demo.update_in(|view, window, cx| {
            view.execute_transition_request(
                demo_site(),
                key,
                transition_request(&transition),
                window,
                cx,
            )
        });

        open_tab_and_wait(&mut demo, &b);
        let shown = |view: &WorkspaceView| {
            view.active_detail
                .as_ref()
                .map(|d| (d.issue.key.clone(), d.issue.status.name.clone()))
        };
        let b_shown = demo.read(shown);
        gate.add_permits(1);
        demo.run_until("the transition on A to finish", transition_done);

        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(b.clone())
        );
        assert_eq!(demo.read(shown), b_shown, "B still shows its own status");
        let listed = demo.read(|view| {
            view.issues
                .iter()
                .find(|i| i.key == a)
                .map(|i| i.status.name.clone())
        });
        assert_eq!(
            listed.as_deref(),
            Some(target.as_str()),
            "A's row shows its new status"
        );

        open_tab_and_wait(&mut demo, &a);
        assert_eq!(demo.read(shown), Some((a, target)));
    }

    #[gpui::test]
    fn a_save_finishing_after_its_tab_closed_does_not_reopen_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        let gate = hold_writes(&mut demo);
        type_into_summary(&mut demo, " saved then closed");
        demo.update_in(|view, window, cx| view.save_active_edits(false, window, cx));
        open_tab_and_wait(&mut demo, &b);
        let key = a.clone();
        demo.update_in(|view, window, cx| view.close_tab(key, true, window, cx));

        gate.add_permits(1);
        let expected = format!("Saved {a}");
        demo.run_until("the save on A to finish", move |view| {
            view.toast_banner.as_deref() == Some(expected.as_str())
        });

        assert!(
            !demo.read(|view| view.open_tabs.iter().any(|t| t.key == a)),
            "the closed tab stays closed"
        );
        assert_eq!(demo.read(|view| view.active_tab_key.clone()), Some(b));
    }

    #[gpui::test]
    fn saving_twice_while_a_save_is_in_flight_sends_one_write(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        let gate = hold_writes(&mut demo);
        type_into_summary(&mut demo, " once");

        demo.press("secondary-s");
        demo.press("secondary-s");
        assert_eq!(writes_sent(&mut demo), 1, "the second Save is ignored");

        gate.add_permits(2);
        let expected = format!("Saved {a}");
        demo.run_until("the save to finish", move |view| {
            view.toast_banner.as_deref() == Some(expected.as_str())
        });
        let key = a.clone();
        demo.run_until("the saved issue to reload", move |view| {
            view.inputs_issue.as_ref() == Some(&key)
        });
        type_into_summary(&mut demo, " again");
        demo.press("secondary-s");
        assert_eq!(
            writes_sent(&mut demo),
            2,
            "Save works again once the write is done"
        );
    }

    #[gpui::test]
    fn submitting_a_comment_twice_while_it_posts_sends_one_write(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        let before = shown_comments(&mut demo).len();
        let gate = hold_writes(&mut demo);
        type_comment(&mut demo, "Only once");

        // The action is sent twice before the first post can finish.
        demo.cx.dispatch_action(SubmitComment);
        demo.cx.dispatch_action(SubmitComment);
        demo.cx.run_until_parked();
        assert_eq!(writes_sent(&mut demo), 1, "the second submit is ignored");
        assert!(
            demo.cx.debug_bounds("comment-sending").is_some(),
            "the Comment button shows the issue is busy"
        );

        gate.add_permits(2);
        demo.run_until("the comment to be posted", comment_posted);
        assert!(demo.cx.debug_bounds("comment-sending").is_none());
        open_tab_and_wait(&mut demo, &a);
        assert_eq!(shown_comments(&mut demo).len(), before + 1, "posted once");
    }

    #[gpui::test]
    fn a_conflict_on_a_is_shown_on_a_not_on_b(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        let gate = hold_writes(&mut demo);
        save_against_a_stale_baseline(&mut demo);

        open_tab_and_wait(&mut demo, &b);
        let errors = demo.read(|view| view.error_count);
        gate.add_permits(1);
        demo.run_until("the conflict on A to be reported", move |view| {
            view.error_count > errors || view.conflict_state.is_some()
        });

        assert!(
            demo.read(|view| view.conflict_state.is_none()),
            "B shows no conflict banner"
        );
        assert!(demo.cx.debug_bounds("conflict-banner").is_none());
        let error = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(error.contains(a.as_str()), "the notice names A: {error}");
        assert!(
            demo.read(|view| view.writes_in_flight.is_empty()),
            "A takes writes again after the conflict"
        );

        open_tab_and_wait(&mut demo, &a);
        assert!(
            demo.read(|view| view
                .conflict_state
                .as_ref()
                .is_some_and(|c| c.baseline.key == a)),
            "A's conflict is waiting on A"
        );
        assert!(demo.cx.debug_bounds("conflict-banner").is_some());
    }

    #[gpui::test]
    fn saving_while_a_conflict_is_unresolved_sends_nothing(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        type_into_summary(&mut demo, " mine");
        let gate = hold_writes(&mut demo);
        save_against_a_stale_baseline(&mut demo);
        open_tab_and_wait(&mut demo, &b);
        let errors = demo.read(|view| view.error_count);
        gate.add_permits(1);
        demo.run_until("the conflict on A to be reported", move |view| {
            view.error_count > errors || view.conflict_state.is_some()
        });
        // Coming back reloads A, so its kept edit now sits on Jira's newer values.
        open_tab_and_wait(&mut demo, &a);
        assert!(tab_dirty(&mut demo, &a), "the edit is kept");

        let sent = writes_sent(&mut demo);
        demo.press("secondary-s");

        assert_eq!(
            writes_sent(&mut demo),
            sent,
            "Save must not overwrite Jira's change without Overwrite Server"
        );
    }

    #[gpui::test]
    fn an_error_on_a_while_b_is_active_names_a_and_leaves_b_alone(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        let gate = hold_writes(&mut demo);
        type_comment(&mut demo, "Posted on A");
        let svc = demo.read(|view| view.service.clone());
        demo.update_in(|view, window, cx| view.submit_comment(window, cx));

        open_tab_and_wait(&mut demo, &b);
        type_comment(&mut demo, "Typing on B");
        // The comment on A fails: Jira cannot be reached once the write is let through.
        demo.runtime.block_on(svc.set_offline(true));
        let errors = demo.read(|view| view.error_count);
        gate.add_permits(1);
        demo.run_until("the comment on A to fail", move |view| {
            view.error_count > errors
        });

        let error = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(
            error.starts_with(&format!("{a}: ")),
            "the error names A: {error}"
        );
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(b.clone())
        );
        assert_eq!(comment_text(&mut demo), "Typing on B");
        assert!(tab_dirty(&mut demo, &b));
        assert!(
            demo.read(|view| view.writes_in_flight.is_empty()),
            "A takes writes again after the failure"
        );
    }

    /// Saves a stale summary edit on the active issue and waits for its conflict banner.
    fn show_a_conflict(demo: &mut DemoWorkspace) {
        save_against_a_stale_baseline(demo);
        demo.run_until("the conflict banner", |view| view.conflict_state.is_some());
    }

    #[gpui::test]
    fn closing_a_tab_drops_its_conflict(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        show_a_conflict(&mut demo);

        let key = a.clone();
        demo.update_in(|view, window, cx| view.close_tab(key, true, window, cx));
        open_tab_and_wait(&mut demo, &a);

        assert!(
            demo.read(|view| view.conflict_state.is_none()),
            "a reopened issue does not bring back the abandoned conflict"
        );
        assert!(demo.cx.debug_bounds("conflict-banner").is_none());
    }

    #[gpui::test]
    fn a_failed_save_keeps_the_unresolved_conflict(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        show_a_conflict(&mut demo);
        let svc = demo.read(|view| view.service.clone());
        demo.runtime.block_on(svc.set_offline(true));
        let baseline = demo.read(|view| {
            view.active_detail
                .as_ref()
                .map(|d| d.issue.clone())
                .expect("an issue is loaded")
        });
        let errors = demo.read(|view| view.error_count);

        demo.update_in(|view, window, cx| {
            let patch = IssuePatch {
                priority_name: Some("Low".into()),
                ..Default::default()
            };
            view.submit_issue_patch(baseline, patch, false, window, cx)
        });
        demo.run_until("the priority change to fail", move |view| {
            view.error_count > errors
        });

        assert!(
            demo.read(|view| view
                .conflict_state
                .as_ref()
                .is_some_and(|c| c.baseline.key == a)),
            "the conflict is still waiting for Reload Server State or Overwrite Server"
        );
    }

    #[gpui::test]
    fn overwrite_server_clears_the_conflict_once_saved(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        show_a_conflict(&mut demo);
        let conflict = demo
            .read(|view| view.conflict_state.clone())
            .expect("a conflict is shown");

        demo.update_in(|view, window, cx| {
            view.submit_issue_patch(conflict.baseline, conflict.patch, true, window, cx)
        });
        let key = a.clone();
        let expected = format!("Saved {a}");
        demo.run_until("the overwrite to save and reload", move |view| {
            view.toast_banner.as_deref() == Some(expected.as_str())
                && view.inputs_issue.as_ref() == Some(&key)
        });

        assert!(demo.read(|view| view.conflict_state.is_none()));
        assert!(demo.cx.debug_bounds("conflict-banner").is_none());
    }

    #[gpui::test]
    fn a_transition_finishing_after_its_tab_closed_does_not_reopen_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, b) = two_issue_keys(&mut demo);
        let transition = simple_transition(&mut demo);
        let gate = hold_writes(&mut demo);
        let key = a.clone();
        demo.update_in(|view, window, cx| {
            view.execute_transition_request(
                demo_site(),
                key,
                transition_request(&transition),
                window,
                cx,
            )
        });
        open_tab_and_wait(&mut demo, &b);
        let key = a.clone();
        demo.update_in(|view, window, cx| view.close_tab(key, true, window, cx));

        gate.add_permits(1);
        demo.run_until("the transition on A to finish", transition_done);

        assert!(
            !demo.read(|view| view.open_tabs.iter().any(|t| t.key == a)),
            "the closed tab stays closed"
        );
        assert_eq!(demo.read(|view| view.active_tab_key.clone()), Some(b));
    }

    #[gpui::test]
    fn a_write_result_keeps_the_busy_label_of_a_newer_request(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let gate = hold_writes(&mut demo);
        type_comment(&mut demo, "A comment");
        demo.update_in(|view, window, cx| view.submit_comment(window, cx));
        // Another request has taken over the busy state since the write started.
        demo.update(|view| view.busy_label = Some("Loading OTHER-1…".into()));

        gate.add_permits(1);
        demo.run_until("the comment to be posted", comment_posted);

        assert_eq!(
            demo.read(|view| view.busy_label.clone()).as_deref(),
            Some("Loading OTHER-1…")
        );
    }

    /// The loaded issue's transition with id `id`.
    fn offered_transition(demo: &mut DemoWorkspace, id: &str) -> Transition {
        demo.read(|view| {
            view.active_detail
                .as_ref()
                .and_then(|d| d.transitions.iter().find(|t| t.id.as_str() == id))
                .cloned()
                .unwrap_or_else(|| panic!("transition {id} is offered"))
        })
    }

    /// The demo's In Review transition (`25`) with `fields` as its screen instead.
    fn in_review_needing(demo: &mut DemoWorkspace, fields: Vec<FieldMeta>) -> Transition {
        Transition {
            fields: fields.into_iter().map(|f| (f.key.clone(), f)).collect(),
            ..offered_transition(demo, "25")
        }
    }

    fn required_field(key: &str, name: &str, schema_type: &str) -> FieldMeta {
        FieldMeta {
            key: key.into(),
            name: name.into(),
            required: true,
            schema_type: Some(schema_type.into()),
            allowed_values: Vec::new(),
            allowed_options: Vec::new(),
            schema_system: None,
            schema_custom: None,
        }
    }

    fn trigger(demo: &mut DemoWorkspace, transition: Transition) {
        demo.update_in(|view, window, cx| view.trigger_transition(transition, window, cx));
    }

    fn prompt_error(demo: &mut DemoWorkspace) -> Option<String> {
        demo.read(|view| view.pending_transition.as_ref()?.error.clone())
    }

    #[gpui::test]
    fn a_transition_requiring_another_field_prompts_for_it_and_sends_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let in_review = offered_transition(&mut demo, "25");

        trigger(&mut demo, in_review);

        assert!(rendered(&mut demo, "tr-field-customfield_10060"));
        assert!(rendered(&mut demo, "tr-opt-customfield_10060-10601"));
        assert!(
            !rendered(&mut demo, "tr-field-resolution"),
            "only the transition's own fields are asked for"
        );

        click(&mut demo, "confirm-tr-btn".into());
        assert_eq!(writes_sent(&mut demo), 0, "nothing is chosen yet");
        assert!(
            prompt_error(&mut demo).is_some_and(|e| e.contains("Review team")),
            "the empty field is named"
        );

        // The demo gateway refuses a value that is not one of the field's allowed values.
        let key = demo.read(|view| view.active_tab_key.clone().expect("an issue is open"));
        click(&mut demo, "tr-opt-customfield_10060-10601".into());
        click(&mut demo, "confirm-tr-btn".into());
        demo.run_until("the transition to finish", transition_done);
        assert_eq!(
            demo.read(|view| view.toast_banner.clone()),
            Some(format!("{key} moved to In Review"))
        );
    }

    #[gpui::test]
    fn a_transition_requiring_two_fields_shows_both(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let mut fields: Vec<FieldMeta> = offered_transition(&mut demo, "25")
            .fields
            .into_values()
            .collect();
        fields.extend(offered_transition(&mut demo, "31").fields.into_values());
        let transition = in_review_needing(&mut demo, fields);

        trigger(&mut demo, transition);

        assert!(rendered(&mut demo, "tr-field-customfield_10060"));
        assert!(rendered(&mut demo, "tr-field-resolution"));
        assert!(rendered(&mut demo, "tr-opt-resolution-10001"));
    }

    #[gpui::test]
    fn a_transition_without_required_fields_runs_without_a_prompt(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let transition = simple_transition(&mut demo);

        trigger(&mut demo, transition);

        assert!(demo.read(|view| view.pending_transition.is_none()));
        assert_eq!(writes_sent(&mut demo), 1);
        demo.run_until("the transition to finish", transition_done);
    }

    #[gpui::test]
    fn a_required_field_the_prompt_cannot_set_blocks_the_transition(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let transition = in_review_needing(
            &mut demo,
            vec![
                required_field("assignee", "Assignee", "user"),
                required_field("resolution", "Resolution", "resolution"),
            ],
        );

        trigger(&mut demo, transition);

        assert!(rendered(&mut demo, "tr-blocked"));
        let blocked = demo.read(|view| {
            view.pending_transition
                .as_ref()
                .map(|p| p.blocked.clone())
                .unwrap_or_default()
        });
        assert_eq!(
            blocked,
            vec!["Assignee".to_owned(), "Resolution".to_owned()]
        );
        assert!(
            !rendered(&mut demo, "confirm-tr-btn"),
            "a blocked transition cannot be confirmed"
        );
        assert!(rendered(&mut demo, "tr-open-jira"));
        assert_eq!(writes_sent(&mut demo), 0);

        click(&mut demo, "tr-open-jira".to_owned());
        let opened = demo
            .cx
            .opened_url()
            .expect("the link is handed to the platform to open");
        assert!(opened.contains("/browse/"), "{opened}");
    }

    #[gpui::test]
    fn a_required_text_field_blocks_submit_until_it_is_filled_in(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let ticket = FieldMeta {
            schema_custom: Some(
                "com.atlassian.jira.plugin.system.customfieldtypes:textfield".into(),
            ),
            ..required_field("customfield_10080", "Change ticket", "string")
        };
        let transition = in_review_needing(&mut demo, vec![ticket]);
        trigger(&mut demo, transition);
        assert!(rendered(&mut demo, "tr-text-customfield_10080"));

        click(&mut demo, "confirm-tr-btn".into());
        assert_eq!(writes_sent(&mut demo), 0);
        assert!(prompt_error(&mut demo).is_some_and(|e| e.contains("Change ticket")));

        focus_input(&mut demo, |view| {
            view.pending_transition
                .as_ref()
                .and_then(|p| p.text_inputs.get("customfield_10080"))
                .cloned()
                .expect("a text input for the field")
        });
        demo.cx.simulate_input("CHG-42");
        demo.cx.run_until_parked();
        click(&mut demo, "confirm-tr-btn".into());
        assert_eq!(
            writes_sent(&mut demo),
            1,
            "the filled-in transition is sent"
        );
    }

    // -------------------------------------------------------------------------
    // Sign-out and site switches (issue #15)
    // -------------------------------------------------------------------------

    const LIVE_ISSUE: &str = "ARCH-501";
    const LIVE_OTHER_ISSUE: &str = "ARCH-502";

    fn live_issue_json(key: &str, id: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "key": key,
            "fields": {
                "summary": format!("Live ticket {key}"),
                "project": { "id": "10001", "key": "ARCH" },
                "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "id": "10", "name": "Task", "subtask": false },
                "labels": []
            }
        })
    }

    /// How a mock live site answers.
    #[derive(Default)]
    struct LiveSite {
        /// Issues its searches list; none when empty.
        listed: Vec<&'static str>,
        /// How long it takes to answer a read of `LIVE_OTHER_ISSUE`.
        other_issue_delay: Duration,
        /// How long it takes to accept a comment.
        comment_delay: Duration,
    }

    /// A local Jira site to connect to. It answers connecting, listing and reading the issues
    /// in `site.listed`, and accepts a comment, edit or transition for any issue, so a write
    /// sent to the wrong site would go through rather than fail by chance.
    fn mock_live_site(demo: &DemoWorkspace, site: LiveSite) -> wiremock::MockServer {
        use serde_json::json;
        use wiremock::matchers::{method, path, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        demo.runtime.block_on(async move {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/myself"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "accountId": "acc-live",
                    "displayName": "Live Developer"
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/search"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "values": [{ "id": "10001", "key": "ARCH", "name": "Architecture" }],
                    "isLast": true
                })))
                .mount(&server)
                .await;
            let issues: Vec<_> = site
                .listed
                .iter()
                .enumerate()
                .map(|(n, key)| live_issue_json(key, &format!("{}", 50001 + n)))
                .collect();
            Mock::given(method("POST"))
                .and(path("/rest/api/3/search/jql"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "issues": issues,
                    "isLast": true
                })))
                .mount(&server)
                .await;
            for (n, key) in site.listed.iter().enumerate() {
                let delay = if *key == LIVE_OTHER_ISSUE {
                    site.other_issue_delay
                } else {
                    Duration::ZERO
                };
                Mock::given(method("GET"))
                    .and(path(format!("/rest/api/3/issue/{key}")))
                    .respond_with(
                        ResponseTemplate::new(200)
                            .set_body_json(live_issue_json(key, &format!("{}", 50001 + n)))
                            .set_delay(delay),
                    )
                    .mount(&server)
                    .await;
            }
            Mock::given(method("POST"))
                .and(path_regex(r"^/rest/api/3/issue/[^/]+/comment$"))
                .respond_with(
                    ResponseTemplate::new(201)
                        .set_body_json(json!({
                            "id": "90001",
                            "author": { "accountId": "acc-live", "displayName": "Live Developer" },
                            "body": { "type": "doc", "version": 1, "content": [] },
                            "created": "2026-01-01T00:00:00.000+0000",
                            "updated": "2026-01-01T00:00:00.000+0000"
                        }))
                        .set_delay(site.comment_delay),
                )
                .mount(&server)
                .await;
            Mock::given(method("PUT"))
                .and(path_regex(r"^/rest/api/3/issue/[^/]+$"))
                .respond_with(ResponseTemplate::new(204))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path_regex(r"^/rest/api/3/issue/[^/]+/transitions$"))
                .respond_with(ResponseTemplate::new(204))
                .mount(&server)
                .await;
            server
        })
    }

    /// Requests `server` received whose path names `key`.
    fn requests_naming(demo: &DemoWorkspace, server: &wiremock::MockServer, key: &str) -> usize {
        demo.runtime
            .block_on(server.received_requests())
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path().contains(key))
            .count()
    }

    fn wait_for_request_naming(demo: &DemoWorkspace, server: &wiremock::MockServer, key: &str) {
        let deadline = Instant::now() + DemoWorkspace::WAIT_LIMIT;
        while requests_naming(demo, server, key) == 0 {
            assert!(Instant::now() < deadline, "no request for {key} was sent");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Connects to `server` through the Settings form and waits until its issues are listed.
    fn connect_from_settings(demo: &mut DemoWorkspace, server: &wiremock::MockServer) {
        let uri = server.uri();
        fill_connection_form(demo, &uri, "dev@example.com", MOCK_TOKEN);
        demo.update_in(|view, window, cx| view.connect_jira_from_settings(window, cx));
        demo.run_until("the live site to load", move |view| {
            view.connection
                .as_ref()
                .is_some_and(|c| !c.is_demo && c.site.base_url == uri)
                && view.busy_label.is_none()
                && view.listed_request.is_some()
        });
    }

    /// Waits until the demo workspace is active again and has opened its first issue.
    fn wait_for_demo_loaded(demo: &mut DemoWorkspace) {
        demo.run_until("the demo workspace to load", |view| {
            view.connection.as_ref().is_some_and(|c| c.is_demo)
                && view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.issue.site_id == demo_site())
        });
    }

    fn sign_out(demo: &mut DemoWorkspace) {
        demo.update_in(|view, window, cx| view.purge_and_sign_out(window, cx));
    }

    /// Everything on screen that came from a site other than the demo, by issue key.
    fn non_demo_state(demo: &mut DemoWorkspace) -> Vec<String> {
        let mut found = Vec::new();
        demo.read(|view| {
            let foreign = |issue: &Issue| issue.site_id != demo_site();
            for tab in &view.open_tabs {
                if tab.key.as_str() == LIVE_ISSUE || tab.key.as_str() == LIVE_OTHER_ISSUE {
                    found.push(format!("tab {}", tab.key));
                }
            }
            if let Some(d) = view.active_detail.as_ref().filter(|d| foreign(&d.issue)) {
                found.push(format!("detail {}", d.issue.key));
            }
            for issue in view.issues.iter().filter(|i| foreign(i)) {
                found.push(format!("row {}", issue.key));
            }
            for issue in view
                .quick_lookup_hits
                .iter()
                .chain(&view.live_search_issues)
                .chain(&view.releases_state.project_issues)
                .chain(view.hierarchy_state.issues())
                .filter(|i| foreign(i))
            {
                found.push(format!("search or project screen {}", issue.key));
            }
            if let Some(c) = view
                .conflict_state
                .as_ref()
                .filter(|c| foreign(&c.baseline))
            {
                found.push(format!("conflict {}", c.baseline.key));
            }
            if let Some(p) = view.pending_transition.as_ref() {
                found.push(format!("transition prompt {}", p.issue_key));
            }
            if view
                .writes_in_flight
                .iter()
                .any(|k| k.as_str() == LIVE_ISSUE)
            {
                found.push("write in flight".into());
            }
        });
        found
    }

    #[gpui::test]
    fn signing_out_leaves_nothing_of_the_site_on_screen_or_on_disk(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE, LIVE_OTHER_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        let live_tenant = demo.read(|view| {
            view.connection
                .as_ref()
                .map(|c| c.site.tenant_key())
                .expect("connected")
        });
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_OTHER_ISSUE));
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));
        type_comment(&mut demo, "Typed on the live site");
        // Screens and prompts that hold the site's issues.
        demo.update(|view| {
            let issue = view
                .active_detail
                .as_ref()
                .map(|d| d.issue.clone())
                .expect("loaded");
            view.releases_state.project_key = Some(ProjectKey::new("ARCH"));
            view.releases_state.project_issues = vec![issue.clone()];
            view.hierarchy_state.project_key = Some(ProjectKey::new("ARCH"));
            view.hierarchy_state.set_issues(vec![issue.clone()]);
            view.quick_lookup_hits = vec![issue.clone()];
            view.live_search_issues = vec![issue.clone()];
            view.conflict_state = Some(ConflictState {
                baseline: issue.clone(),
                patch: IssuePatch::default(),
                fields: vec!["summary".into()],
                message: "Another user updated these fields on Jira".into(),
            });
            view.pending_transition = Some(PendingTransitionPrompt {
                site_id: issue.site_id.clone(),
                issue_key: issue.key.clone(),
                transition: Transition {
                    id: TransitionId::new("21"),
                    name: "Start".into(),
                    to_status: issue.status.clone(),
                    has_screen: false,
                    fields: BTreeMap::new(),
                },
                fields: Vec::new(),
                blocked: Vec::new(),
                choices: BTreeMap::new(),
                text_inputs: BTreeMap::new(),
                error: None,
            });
        });

        sign_out(&mut demo);
        wait_for_demo_loaded(&mut demo);

        assert_eq!(non_demo_state(&mut demo), Vec::<String>::new());
        assert!(!comment_text(&mut demo).contains("Typed on the live site"));
        assert!(
            demo.read(|view| view.open_tabs.iter().all(|t| t.draft.is_none())),
            "no tab keeps a draft of the signed-out site"
        );
        assert_eq!(
            demo.read(|view| view.releases_state.project_key.clone()),
            None
        );
        assert_eq!(
            demo.read(|view| view.hierarchy_state.project_key.clone()),
            None
        );
        assert_eq!(
            input_text(&mut demo, |view| view.settings_url_input.clone()),
            ""
        );
        assert_eq!(
            input_text(&mut demo, |view| view.settings_email_input.clone()),
            ""
        );
        assert!(
            demo.runtime
                .block_on(
                    demo.storage
                        .get_issue_by_key(live_tenant.clone(), IssueKey::new(LIVE_ISSUE))
                )
                .expect("lookup")
                .is_none(),
            "the site's cached issues are purged"
        );
        assert!(
            demo.runtime
                .block_on(demo.storage.list_projects(live_tenant))
                .expect("projects")
                .is_empty()
        );
    }

    /// Credential store that cannot delete tokens, as when the OS keyring is locked.
    struct DeleteFailingCredentialStore(InMemoryCredentialStore);

    impl rusty_jira_credentials::CredentialStore for DeleteFailingCredentialStore {
        fn store(
            &self,
            tenant: &TenantKey,
            purpose: rusty_jira_credentials::CredentialPurpose,
            secret: &SecretToken,
        ) -> Result<(), JiraError> {
            self.0.store(tenant, purpose, secret)
        }
        fn load(
            &self,
            tenant: &TenantKey,
            purpose: rusty_jira_credentials::CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            self.0.load(tenant, purpose)
        }
        fn delete(
            &self,
            _: &TenantKey,
            _: rusty_jira_credentials::CredentialPurpose,
        ) -> Result<(), JiraError> {
            Err(JiraError::Credential("secret service locked".into()))
        }
    }

    #[gpui::test]
    fn the_settings_purge_button_asks_before_signing_out(cx: &mut TestAppContext) {
        let credentials = Arc::new(InMemoryCredentialStore::new());
        let mut demo = DemoWorkspace::open_with_credentials(cx, credentials.clone());
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        let live_tenant = demo.read(|view| {
            view.connection
                .as_ref()
                .map(|c| c.site.tenant_key())
                .expect("connected")
        });
        let token_kept = |credentials: &InMemoryCredentialStore| {
            rusty_jira_credentials::CredentialStore::load(
                credentials,
                &live_tenant,
                rusty_jira_credentials::CredentialPurpose::JiraApiToken,
            )
            .expect("load token")
            .is_some()
        };
        assert!(token_kept(&credentials), "connecting stores the token");
        assert!(
            !demo
                .runtime
                .block_on(demo.storage.list_projects(live_tenant.clone()))
                .expect("projects")
                .is_empty(),
            "connecting caches the site's projects"
        );

        demo.press("secondary-,");
        click(&mut demo, "purge-signout".to_owned());
        assert!(demo.cx.has_pending_prompt(), "the button asks first");
        demo.cx.simulate_prompt_answer("Cancel");
        demo.cx.run_until_parked();

        assert!(token_kept(&credentials), "Cancel keeps the token");
        assert!(
            !demo
                .runtime
                .block_on(demo.storage.list_projects(live_tenant.clone()))
                .expect("projects")
                .is_empty(),
            "Cancel keeps the cache"
        );
        assert!(
            demo.read(|view| view.connection.as_ref().is_some_and(|c| !c.is_demo)),
            "Cancel stays on the site"
        );

        demo.press("secondary-,");
        click(&mut demo, "purge-signout".to_owned());
        demo.cx.simulate_prompt_answer("Sign Out & Purge");
        wait_for_demo_loaded(&mut demo);

        assert!(!token_kept(&credentials), "confirming deletes the token");
        assert!(
            demo.runtime
                .block_on(demo.storage.list_projects(live_tenant.clone()))
                .expect("projects")
                .is_empty(),
            "confirming purges the cache"
        );
    }

    #[gpui::test]
    fn signing_out_with_a_locked_keyring_still_leaves_the_site(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_credentials(
            cx,
            Arc::new(DeleteFailingCredentialStore(InMemoryCredentialStore::new())),
        );
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));

        sign_out(&mut demo);
        wait_for_demo_loaded(&mut demo);

        assert_eq!(non_demo_state(&mut demo), Vec::<String>::new());
        let error = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(error.contains("may remain"), "{error}");
    }

    #[gpui::test]
    fn a_detail_load_started_before_a_site_switch_is_discarded(cx: &mut TestAppContext) {
        const DELAY: Duration = Duration::from_millis(600);
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let first = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE, LIVE_OTHER_ISSUE],
                other_issue_delay: DELAY,
                ..Default::default()
            },
        );
        // The second site lists nothing, so no issue of its own opens over the late one.
        let second = mock_live_site(&demo, LiveSite::default());
        connect_from_settings(&mut demo, &first);
        demo.update_in(|view, window, cx| {
            view.open_issue_in_tab(IssueKey::new(LIVE_OTHER_ISSUE), None, window, cx)
        });
        wait_for_request_naming(&demo, &first, LIVE_OTHER_ISSUE);

        connect_from_settings(&mut demo, &second);
        // Long enough for the first site's late answer to have been delivered.
        let deadline = Instant::now() + DELAY * 3;
        while Instant::now() < deadline {
            demo.cx.run_until_parked();
            let shown = demo.read(|view| {
                view.active_detail
                    .as_ref()
                    .map(|d| d.issue.key.as_str().to_owned())
            });
            assert_eq!(
                shown, None,
                "the first site's issue was shown after switching"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(demo.read(|view| view.open_tabs.is_empty()));
        assert_eq!(demo.read(|view| view.busy_label.clone()), None);
    }

    /// Waits until the write held back by `gate` has finished, however it ended.
    fn release_and_settle(demo: &mut DemoWorkspace, gate: &tokio::sync::Semaphore) {
        let before = demo.read(|view| view.stale_writes_dropped);
        gate.add_permits(1);
        demo.run_until("the held write to finish", move |view| {
            view.stale_writes_dropped > before
                || view.toast_banner.is_some()
                || view.error_banner.is_some()
        });
    }

    /// A write to a demo issue, held until after connecting to a live site, is neither sent
    /// there nor reported on the live workspace.
    fn held_demo_write_across_connecting(
        cx: &mut TestAppContext,
        submit: impl FnOnce(&mut DemoWorkspace, &IssueKey),
    ) {
        let mut demo = DemoWorkspace::open(cx);
        let (a, _) = two_issue_keys(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        let gate = hold_writes(&mut demo);
        submit(&mut demo, &a);
        assert_eq!(writes_sent(&mut demo), 1);

        connect_from_settings(&mut demo, &server);
        demo.update(|view| {
            view.toast_banner = None;
            view.error_banner = None;
        });
        release_and_settle(&mut demo, &gate);

        assert_eq!(
            requests_naming(&demo, &server, a.as_str()),
            0,
            "nothing about {a} reaches the live site"
        );
        assert_eq!(demo.read(|view| view.toast_banner.clone()), None);
        assert_eq!(demo.read(|view| view.error_banner.clone()), None);
        assert_eq!(demo.read(|view| view.stale_writes_dropped), 1);
        assert!(demo.read(|view| view.open_tabs.iter().all(|t| t.key != a)));
    }

    #[gpui::test]
    fn a_comment_held_across_connecting_is_not_sent_or_shown(cx: &mut TestAppContext) {
        held_demo_write_across_connecting(cx, |demo, _| {
            type_comment(demo, "Meant for the demo");
            demo.update_in(|view, window, cx| view.submit_comment(window, cx));
        });
    }

    #[gpui::test]
    fn a_save_held_across_connecting_is_not_sent_or_shown(cx: &mut TestAppContext) {
        held_demo_write_across_connecting(cx, |demo, _| {
            let baseline = demo.read(|view| {
                view.active_detail
                    .as_ref()
                    .map(|d| d.issue.clone())
                    .expect("loaded")
            });
            let patch = IssuePatch {
                summary: Some("Meant for the demo".into()),
                ..Default::default()
            };
            demo.update_in(|view, window, cx| {
                view.submit_issue_patch(baseline, patch, false, window, cx)
            });
        });
    }

    #[gpui::test]
    fn a_transition_held_across_connecting_is_not_sent_or_shown(cx: &mut TestAppContext) {
        held_demo_write_across_connecting(cx, |demo, a| {
            let transition = simple_transition(demo);
            let key = a.clone();
            demo.update_in(|view, window, cx| {
                view.execute_transition_request(
                    demo_site(),
                    key,
                    transition_request(&transition),
                    window,
                    cx,
                )
            });
        });
    }

    /// Comments posted to `server`, as opposed to the comment reads of an issue load.
    fn comments_posted(demo: &DemoWorkspace, server: &wiremock::MockServer) -> usize {
        demo.runtime
            .block_on(server.received_requests())
            .unwrap_or_default()
            .iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/comment"))
            .count()
    }

    /// Reconnecting to the same site starts a new session, as signing in there as another
    /// account does, so a comment typed before it and held until after it is not sent.
    #[gpui::test]
    fn a_comment_held_across_reconnecting_to_the_same_site_is_not_sent(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));
        type_comment(&mut demo, "Typed in the previous session");
        let gate = hold_writes(&mut demo);
        demo.update_in(|view, window, cx| view.submit_comment(window, cx));
        assert_eq!(writes_sent(&mut demo), 1);

        let session = demo.read(|view| view.session_generation);
        fill_connection_form(&mut demo, &server.uri(), "dev@example.com", MOCK_TOKEN);
        demo.update_in(|view, window, cx| view.connect_jira_from_settings(window, cx));
        demo.run_until("the site to load again", move |view| {
            view.session_generation != session
                && view.busy_label.is_none()
                && view.listed_request.is_some()
        });
        demo.update(|view| {
            view.toast_banner = None;
            view.error_banner = None;
        });
        release_and_settle(&mut demo, &gate);

        assert_eq!(
            comments_posted(&demo, &server),
            0,
            "the comment was sent in the new session"
        );
        assert_eq!(demo.read(|view| view.stale_writes_dropped), 1);
    }

    #[gpui::test]
    fn a_comment_answered_after_signing_out_is_not_shown(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                comment_delay: Duration::from_millis(600),
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));
        type_comment(&mut demo, "Posted just before signing out");
        demo.update_in(|view, window, cx| view.submit_comment(window, cx));
        let deadline = Instant::now() + DemoWorkspace::WAIT_LIMIT;
        while demo
            .runtime
            .block_on(server.received_requests())
            .unwrap_or_default()
            .iter()
            .all(|r| r.method.as_str() != "POST" || !r.url.path().ends_with("/comment"))
        {
            assert!(Instant::now() < deadline, "the comment was not sent");
            std::thread::sleep(Duration::from_millis(10));
        }

        sign_out(&mut demo);
        wait_for_demo_loaded(&mut demo);
        demo.update(|view| {
            view.toast_banner = None;
            view.error_banner = None;
        });
        demo.run_until("the late comment result", |view| {
            view.stale_writes_dropped > 0
                || view.toast_banner.is_some()
                || view.error_banner.is_some()
        });

        assert_eq!(demo.read(|view| view.toast_banner.clone()), None);
        assert_eq!(demo.read(|view| view.error_banner.clone()), None);
        assert_eq!(non_demo_state(&mut demo), Vec::<String>::new());
    }

    #[gpui::test]
    fn a_releases_load_started_before_a_site_switch_is_discarded(cx: &mut TestAppContext) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        const DELAY: Duration = Duration::from_millis(600);
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        demo.runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/ARCH/versions"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!([{ "id": "1", "name": "Live 1.0" }]))
                        .set_delay(DELAY),
                )
                .mount(&server),
        );
        connect_from_settings(&mut demo, &server);
        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("ARCH"), window, cx));
        wait_for_request_naming(&demo, &server, "versions");

        demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
        wait_for_demo_loaded(&mut demo);
        let deadline = Instant::now() + DELAY * 3;
        while Instant::now() < deadline {
            demo.cx.run_until_parked();
            let versions = demo.read(|view| view.releases_state.versions.len());
            assert_eq!(
                versions, 0,
                "the live site's releases were shown in the demo"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            demo.read(|view| view.releases_state.project_key.clone()),
            None
        );
    }

    #[gpui::test]
    fn connecting_to_another_site_drops_the_previous_sites_prompts_and_screens(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let first = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        // The second site lists nothing, so opening one of its issues cannot reset the
        // inspector instead.
        let second = mock_live_site(&demo, LiveSite::default());
        connect_from_settings(&mut demo, &first);
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));
        demo.update(|view| {
            let issue = view
                .active_detail
                .as_ref()
                .map(|d| d.issue.clone())
                .expect("loaded");
            view.releases_state.project_key = Some(ProjectKey::new("ARCH"));
            view.hierarchy_state.project_key = Some(ProjectKey::new("ARCH"));
            view.conflict_state = Some(ConflictState {
                baseline: issue.clone(),
                patch: IssuePatch::default(),
                fields: vec!["summary".into()],
                message: "Another user updated these fields on Jira".into(),
            });
            view.pending_transition = Some(PendingTransitionPrompt {
                site_id: issue.site_id.clone(),
                issue_key: issue.key.clone(),
                transition: Transition {
                    id: TransitionId::new("21"),
                    name: "Start".into(),
                    to_status: issue.status.clone(),
                    has_screen: false,
                    fields: BTreeMap::new(),
                },
                fields: Vec::new(),
                blocked: Vec::new(),
                choices: BTreeMap::new(),
                text_inputs: BTreeMap::new(),
                error: None,
            });
        });

        connect_from_settings(&mut demo, &second);

        demo.read(|view| {
            assert!(view.conflict_state.is_none(), "conflict kept");
            assert!(view.pending_transition.is_none(), "transition prompt kept");
            assert!(view.open_tabs.is_empty(), "tabs kept");
            assert!(view.active_detail.is_none(), "issue kept");
            assert!(view.issues.is_empty(), "rows kept");
            assert_eq!(view.releases_state.project_key, None, "Releases kept");
            assert_eq!(view.hierarchy_state.project_key, None, "Hierarchy kept");
        });
    }

    // -------------------------------------------------------------------------
    // Cache policy of a new connection (issue #41)
    // -------------------------------------------------------------------------

    /// The tenant every mock live site connects as: its account and its host, without the port.
    fn live_tenant() -> TenantKey {
        TenantKey::new("acc-live", "127.0.0.1")
    }

    /// The cache policy stored for `tenant`, if the site is stored.
    fn stored_policy(demo: &DemoWorkspace, tenant: &TenantKey) -> Option<CachePolicy> {
        demo.runtime
            .block_on(demo.storage.list_account_sites())
            .expect("stored sites")
            .into_iter()
            .find(|s| s.tenant_key() == *tenant)
            .map(|s| s.cache_config.policy)
    }

    /// Sets the active site's policy through the service, as a previous session or an upgraded
    /// install would have stored it, then reloads the workspace so Settings shows it.
    fn store_active_site_policy(demo: &mut DemoWorkspace, policy: CachePolicy) {
        let svc = demo.read(|view| view.service.clone());
        demo.runtime
            .block_on(svc.update_cache_config(CacheConfig {
                policy,
                ..CacheConfig::default()
            }))
            .expect("store the policy");
        demo.update_in(|view, window, cx| view.bootstrap_load(None, window, cx));
        demo.run_until("Settings to show the stored policy", move |view| {
            view.settings_cache_policy == policy && view.busy_label.is_none()
        });
    }

    #[gpui::test]
    fn connecting_a_new_site_uses_the_default_policy_not_the_active_sites(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // A demo stored as FullSelectedProjects before the default became MetadataOnly.
        store_active_site_policy(&mut demo, CachePolicy::FullSelectedProjects);
        let server = mock_live_site(&demo, LiveSite::default());

        connect_from_settings(&mut demo, &server);

        assert_eq!(
            stored_policy(&demo, &live_tenant()),
            Some(CachePolicy::default()),
            "a new site starts from the default policy unless one is picked for it"
        );
    }

    #[gpui::test]
    fn reconnecting_a_site_keeps_its_stored_policy(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        store_active_site_policy(&mut demo, CachePolicy::FullSelectedProjects);
        demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
        wait_for_demo_loaded(&mut demo);
        assert_eq!(
            demo.read(|view| view.settings_cache_policy),
            CachePolicy::MetadataOnly,
            "Settings shows the demo's policy"
        );

        connect_from_settings(&mut demo, &server);

        assert_eq!(
            stored_policy(&demo, &live_tenant()),
            Some(CachePolicy::FullSelectedProjects),
            "reconnecting without picking a policy keeps the site's own"
        );
    }

    #[gpui::test]
    fn connecting_a_new_site_uses_the_policy_picked_in_settings(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(&demo, LiveSite::default());
        let uri = server.uri();
        fill_connection_form(&mut demo, &uri, "dev@example.com", MOCK_TOKEN);
        demo.update_in(|view, window, cx| {
            view.choose_cache_policy(CachePolicy::FullSelectedProjects, window, cx)
        });
        demo.run_until("the picked policy to be applied", |view| {
            view.toast_banner
                .as_deref()
                .is_some_and(|t| t.starts_with("Cache policy"))
        });

        demo.update_in(|view, window, cx| view.connect_jira_from_settings(window, cx));
        demo.run_until("the live site to load", move |view| {
            view.connection
                .as_ref()
                .is_some_and(|c| !c.is_demo && c.site.base_url == uri)
                && view.busy_label.is_none()
        });

        assert_eq!(
            stored_policy(&demo, &live_tenant()),
            Some(CachePolicy::FullSelectedProjects),
            "the policy picked in Settings is honoured"
        );
    }

    #[gpui::test]
    fn a_policy_picked_before_changing_site_is_not_used_for_a_new_site(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(&demo, LiveSite::default());
        demo.update_in(|view, window, cx| {
            view.choose_cache_policy(CachePolicy::FullSelectedProjects, window, cx)
        });
        demo.run_until("the picked policy to be applied", |view| {
            view.toast_banner
                .as_deref()
                .is_some_and(|t| t.starts_with("Cache policy"))
        });
        // Leaving the site, here for the demo, ends what the pick applied to.
        demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
        wait_for_demo_loaded(&mut demo);

        connect_from_settings(&mut demo, &server);

        assert_eq!(
            stored_policy(&demo, &live_tenant()),
            Some(CachePolicy::default()),
            "a pick made before leaving a site does not carry to a new one"
        );
    }

    #[gpui::test]
    fn a_failed_load_of_the_cache_settings_leaves_the_form_at_the_default_policy(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let storage = SqliteStorage::open_in_memory().expect("in-memory storage");
        let service = Arc::new(
            runtime
                .block_on(WorkspaceService::bootstrap(
                    storage,
                    Arc::new(InMemoryCredentialStore::new()),
                ))
                .expect("bootstrap demo workspace"),
        );
        // A runtime that has shut down cancels every task spawned on it, so the load never
        // delivers the cache settings.
        let stopped = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio runtime");
        let stopped_handle = stopped.handle().clone();
        drop(stopped);

        let (view, cx) = open_view(cx, service, stopped_handle);

        cx.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.connection.is_none(), "the load never applied");
            assert_eq!(view.settings_cache_policy, CachePolicy::default());
        });
    }

    // -------------------------------------------------------------------------
    // Opening the saved site after the window (issue #23)
    // -------------------------------------------------------------------------

    /// The name of the site a previous session saved.
    const SAVED_SITE_NAME: &str = "saved-site.example";

    /// An HTTP origin on which nothing listens, so requests to it fail to connect.
    fn unreachable_origin() -> String {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        format!("http://127.0.0.1:{port}")
    }

    /// Credential store whose OS backend cannot be read, as when the keyring is unavailable.
    struct LoadFailingCredentialStore;

    impl rusty_jira_credentials::CredentialStore for LoadFailingCredentialStore {
        fn store(
            &self,
            _: &TenantKey,
            _: rusty_jira_credentials::CredentialPurpose,
            _: &SecretToken,
        ) -> Result<(), JiraError> {
            Err(JiraError::Credential("secret service unavailable".into()))
        }
        fn load(
            &self,
            _: &TenantKey,
            _: rusty_jira_credentials::CredentialPurpose,
        ) -> Result<Option<SecretToken>, JiraError> {
            Err(JiraError::Credential("secret service unavailable".into()))
        }
        fn delete(
            &self,
            _: &TenantKey,
            _: rusty_jira_credentials::CredentialPurpose,
        ) -> Result<(), JiraError> {
            Err(JiraError::Credential("secret service unavailable".into()))
        }
    }

    /// A mock Jira answer held back until the sender paired with `released` is dropped.
    struct HeldAnswer {
        answer: wiremock::ResponseTemplate,
        released: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl wiremock::Respond for HeldAnswer {
        fn respond(&self, _: &wiremock::Request) -> wiremock::ResponseTemplate {
            // Blocks the mock server until the sender is dropped. Nothing is ever sent, so once
            // it is dropped `recv` fails at once and a retried request is not held again.
            if let Ok(released) = self.released.lock() {
                let _ = released.recv();
            }
            self.answer.clone()
        }
    }

    /// The mock Jira answering for the saved site of a restarted workspace.
    struct SavedSiteJira {
        /// While kept, `GET /myself` waits for [`SavedSiteJira::answer_myself`]. The waiting
        /// answer holds the server, whose drop would wait for it, so this field comes first
        /// and is dropped first, even when a test fails.
        myself_held: Option<std::sync::mpsc::Sender<()>>,
        server: wiremock::MockServer,
    }

    impl SavedSiteJira {
        fn uri(&self) -> String {
            self.server.uri()
        }

        /// Lets Jira answer `GET /myself`, so the restore of the saved site can finish.
        fn answer_myself(&mut self) {
            self.myself_held = None;
        }
    }

    /// Opens the workspace as a restart would, with a site saved by a previous session: its
    /// record in the cache and its token in `credentials`. A mock Jira answers for the site,
    /// with `myself` for `GET /myself`, or nothing answers when `myself` is `None`.
    fn restart_with_saved_site(
        cx: &mut TestAppContext,
        myself: Option<wiremock::ResponseTemplate>,
        credentials: Arc<dyn rusty_jira_credentials::CredentialStore>,
    ) -> (DemoWorkspace, Option<SavedSiteJira>) {
        let (demo, mut jira) = restart_with_held_saved_site(cx, myself, credentials);
        if let Some(jira) = &mut jira {
            jira.answer_myself();
        }
        (demo, jira)
    }

    /// Like [`restart_with_saved_site`], but Jira holds its answer to `GET /myself` back until
    /// [`SavedSiteJira::answer_myself`], so a test decides when the restore can finish.
    fn restart_with_held_saved_site(
        cx: &mut TestAppContext,
        myself: Option<wiremock::ResponseTemplate>,
        credentials: Arc<dyn rusty_jira_credentials::CredentialStore>,
    ) -> (DemoWorkspace, Option<SavedSiteJira>) {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let runtime = DemoWorkspace::runtime(cx);
        let jira = myself.map(|myself| {
            let (held, released) = std::sync::mpsc::channel();
            let myself = HeldAnswer {
                answer: myself,
                released: std::sync::Mutex::new(released),
            };
            let server = runtime.block_on(async move {
                let server = MockServer::start().await;
                Mock::given(method("GET"))
                    .and(path("/rest/api/3/myself"))
                    .respond_with(myself)
                    .mount(&server)
                    .await;
                Mock::given(method("GET"))
                    .and(path("/rest/api/3/project/search"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                        "values": [{ "id": "10001", "key": "ARCH", "name": "Architecture" }],
                        "isLast": true
                    })))
                    .mount(&server)
                    .await;
                Mock::given(method("POST"))
                    .and(path("/rest/api/3/search/jql"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                        "issues": [live_issue_json(LIVE_ISSUE, "50001")],
                        "isLast": true
                    })))
                    .mount(&server)
                    .await;
                server
            });
            SavedSiteJira {
                myself_held: Some(held),
                server,
            }
        });
        let storage = SqliteStorage::open_in_memory().expect("in-memory storage");
        let site = AccountSite {
            account_id: AccountId::new("acc-live"),
            site_id: SiteId::new("127.0.0.1"),
            display_name: SAVED_SITE_NAME.into(),
            base_url: jira
                .as_ref()
                .map_or_else(unreachable_origin, SavedSiteJira::uri),
            cloud_id: None,
            auth_mode: AuthMode::PersonalApiToken {
                email: "dev@example.com".into(),
            },
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        };
        runtime
            .block_on(storage.upsert_account_site(site.clone()))
            .expect("saved site");
        // A failing store refuses this too; restoring then reports it.
        let _ = credentials.store(
            &site.tenant_key(),
            rusty_jira_credentials::CredentialPurpose::JiraApiToken,
            &SecretToken::new(MOCK_TOKEN),
        );
        let demo = DemoWorkspace::open_on(cx, runtime, storage, credentials, |_| {});
        (demo, jira)
    }

    /// `GET /myself` answered as the live account.
    fn live_myself() -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accountId": "acc-live",
            "displayName": "Live Developer"
        }))
    }

    #[gpui::test]
    fn the_window_says_it_is_connecting_then_shows_the_saved_site(cx: &mut TestAppContext) {
        let (mut demo, jira) = restart_with_held_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        let mut jira = jira.expect("the saved site's Jira");

        assert_eq!(
            demo.read(|view| view.connection_label()),
            format!("Connecting to {SAVED_SITE_NAME}…"),
            "the window opens before Jira answers, saying what it is connecting to"
        );

        jira.answer_myself();
        demo.run_until("the saved site to load", |view| {
            view.connection
                .as_ref()
                .is_some_and(|c| !c.is_demo && !c.offline)
                && view.connecting_to.is_none()
                && view.busy_label.is_none()
                && view.issues.iter().any(|i| i.key.as_str() == LIVE_ISSUE)
        });
        assert_eq!(demo.read(|view| view.connection_label()), "Connected");
    }

    #[gpui::test]
    fn while_connecting_the_title_names_the_demo_on_screen(cx: &mut TestAppContext) {
        let (mut demo, _jira) = restart_with_held_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        wait_for_workspace_loaded(&mut demo);
        assert!(demo.read(|view| view.connecting_to.is_some()));

        let (identity, snapshot) = demo.read(|view| {
            let connection = view.connection.clone().expect("the demo is loaded");
            (view.title_bar_identity(), connection)
        });

        assert!(snapshot.is_demo);
        assert_eq!(identity.site, snapshot.site.display_name);
        assert_eq!(identity.user, Some(snapshot.identity.display_name));
        assert_eq!(
            demo.read(|view| view.connection_label()),
            format!("Connecting to {SAVED_SITE_NAME}…")
        );
    }

    #[gpui::test]
    fn before_the_start_up_load_the_title_names_no_demo_site_or_person(cx: &mut TestAppContext) {
        let runtime = DemoWorkspace::runtime(cx);
        let storage = SqliteStorage::open_in_memory().expect("in-memory storage");
        let site = AccountSite {
            account_id: AccountId::new("acc-live"),
            site_id: SiteId::new("127.0.0.1"),
            display_name: SAVED_SITE_NAME.into(),
            base_url: unreachable_origin(),
            cloud_id: None,
            auth_mode: AuthMode::PersonalApiToken {
                email: "dev@example.com".into(),
            },
            cache_config: CacheConfig::default(),
            created_at: Utc::now(),
        };
        runtime
            .block_on(storage.upsert_account_site(site.clone()))
            .expect("saved site");
        let service = Arc::new(
            runtime
                .block_on(WorkspaceService::bootstrap(
                    storage,
                    Arc::new(InMemoryCredentialStore::new()),
                ))
                .expect("bootstrap"),
        );
        // Holding the one Tokio worker keeps the start-up load and the restore from delivering.
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        runtime.spawn(async move {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        });
        started_rx
            .recv_timeout(DemoWorkspace::WAIT_LIMIT)
            .expect("tokio worker held");

        let (view, vcx) = open_view(cx, service, runtime.handle().clone());
        let (loaded, identity) = vcx.update(|_, cx| {
            let view = view.read(cx);
            (view.connection.is_some(), view.title_bar_identity())
        });
        drop(release_tx);

        assert!(!loaded, "the start-up load has not delivered");
        assert_eq!(
            identity,
            TitleBarIdentity {
                site: SAVED_SITE_NAME.into(),
                host: "Connecting…".into(),
                user: None,
            },
            "no demo site or person is claimed before anything has loaded"
        );
    }

    #[gpui::test]
    fn choosing_the_demo_while_connecting_wins(cx: &mut TestAppContext) {
        let (mut demo, jira) = restart_with_held_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        let mut jira = jira.expect("the saved site's Jira");
        assert!(demo.read(|view| view.connecting_to.is_some()));
        let session = demo.read(|view| view.session_generation);

        demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
        demo.run_until("the switch to the demo to be applied", |view| {
            view.session_generation != session
        });
        wait_for_demo_loaded(&mut demo);
        assert_eq!(
            demo.read(|view| view.connection_label()),
            "Connected (Demo)"
        );
        jira.answer_myself();
        demo.run_until("the superseded restore to finish", |view| {
            view.stale_restores_dropped == 1
        });

        assert!(
            demo.read(|view| view.connection.as_ref().is_some_and(|c| c.is_demo)),
            "the view stays on the demo"
        );
        let svc = demo.read(|view| view.service.clone());
        assert!(
            demo.runtime.block_on(svc.connection_snapshot()).is_demo,
            "the late restore must not switch the service to the saved site"
        );
        assert!(non_demo_state(&mut demo).is_empty());
    }

    #[gpui::test]
    fn a_rejected_saved_sign_in_asks_to_sign_in_again(cx: &mut TestAppContext) {
        let (mut demo, server) = restart_with_saved_site(
            cx,
            Some(wiremock::ResponseTemplate::new(401)),
            Arc::new(InMemoryCredentialStore::new()),
        );
        wait_for_workspace_loaded(&mut demo);
        demo.run_until("the restore to finish", |view| view.connecting_to.is_none());

        let banner = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(
            banner.contains(SAVED_SITE_NAME) && banner.contains("sign in again"),
            "{banner}"
        );
        assert!(demo.read(|view| view.connection.as_ref().is_some_and(|c| c.is_demo)));
        let uri = server.map(|s| s.uri()).unwrap_or_default();
        let url = demo.cx.update(|_, cx| {
            demo.view
                .read(cx)
                .settings_url_input
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(
            url, uri,
            "Settings is ready to sign in to the saved site again"
        );
    }

    #[gpui::test]
    fn an_unreachable_saved_site_opens_offline(cx: &mut TestAppContext) {
        let (mut demo, _) =
            restart_with_saved_site(cx, None, Arc::new(InMemoryCredentialStore::new()));

        demo.run_until("the saved site to open offline", |view| {
            view.connection
                .as_ref()
                .is_some_and(|c| !c.is_demo && c.offline)
                && view.connecting_to.is_none()
                && view.busy_label.is_none()
        });

        assert_eq!(demo.read(|view| view.connection_label()), "Offline");
        let banner = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(
            banner.contains(SAVED_SITE_NAME) && banner.contains("offline"),
            "{banner}"
        );
    }

    #[gpui::test]
    fn a_saved_site_that_cannot_be_opened_is_reported_over_the_demo(cx: &mut TestAppContext) {
        // The keyring fails at once, so the report can arrive before the demo has loaded.
        let (mut demo, _) = restart_with_saved_site(cx, None, Arc::new(LoadFailingCredentialStore));
        demo.run_until("the restore to finish", |view| view.connecting_to.is_none());
        wait_for_workspace_loaded(&mut demo);

        let banner = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(
            banner.contains(SAVED_SITE_NAME) && banner.contains("keyring"),
            "{banner}"
        );
        assert!(demo.read(|view| view.connection.as_ref().is_some_and(|c| c.is_demo)));
    }

    #[gpui::test]
    fn a_report_arriving_before_the_first_load_outlives_that_load(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let site = demo.read(|view| view.connection.as_ref().map(|c| c.site.clone()));
        let site = site.expect("the demo site");

        // As when the restore fails at once, before the first load has been applied.
        demo.update_in(|view, window, cx| {
            view.connection = None;
            view.apply_startup_outcome(
                StartupOutcome::Unavailable {
                    site: AccountSite {
                        display_name: SAVED_SITE_NAME.into(),
                        ..site
                    },
                    error: JiraError::Credential("secret service unavailable".into()),
                },
                window,
                cx,
            );
            view.bootstrap_load(None, window, cx);
        });
        demo.run_until("the first load and its list to be applied", |view| {
            view.connection.is_some() && view.busy_label.is_none()
        });

        let banner = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(banner.contains(SAVED_SITE_NAME), "{banner:?}");
    }

    /// The connection form's site, email and token.
    fn connection_form(demo: &mut DemoWorkspace) -> [String; 3] {
        let view = demo.view.clone();
        demo.cx.update(|_, cx| {
            let view = view.read(cx);
            [
                &view.settings_url_input,
                &view.settings_email_input,
                &view.settings_token_input,
            ]
            .map(|input| input.read(cx).value().to_string())
        })
    }

    /// Opening the saved site must not change a connection being typed meanwhile, so Connect
    /// never sends the typed token to the saved site instead.
    #[gpui::test]
    fn the_saved_site_opening_leaves_a_connection_being_typed_alone(cx: &mut TestAppContext) {
        // Whether the saved site opens with each answer, and so loads after the restore.
        for (myself, opens) in [
            (live_myself(), true),
            (wiremock::ResponseTemplate::new(401), false),
        ] {
            let (mut demo, jira) = restart_with_held_saved_site(
                cx,
                Some(myself),
                Arc::new(InMemoryCredentialStore::new()),
            );
            let mut jira = jira.expect("the saved site's Jira");
            wait_for_workspace_loaded(&mut demo);
            fill_connection_form(
                &mut demo,
                "https://typed.example.net",
                "typed@example.com",
                MOCK_TOKEN,
            );

            jira.answer_myself();
            demo.run_until("the restore to finish", |view| {
                view.connecting_to.is_none()
                    && view.busy_label.is_none()
                    && (!opens
                        || view.connection.as_ref().is_some_and(|c| !c.is_demo)
                            && view.listed_request.is_some())
            });

            assert_eq!(
                connection_form(&mut demo),
                [
                    "https://typed.example.net".to_owned(),
                    "typed@example.com".to_owned(),
                    MOCK_TOKEN.to_owned()
                ]
            );
        }
    }

    #[gpui::test]
    fn shortcuts_work_after_the_saved_site_opens_with_focus_in_the_inspector(
        cx: &mut TestAppContext,
    ) {
        let (mut demo, jira) = restart_with_held_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        let mut jira = jira.expect("the saved site's Jira");
        wait_for_workspace_loaded(&mut demo);
        let comment = demo.read(|view| view.comment_input.clone());
        demo.cx
            .update(|window, cx| window.focus(&comment.focus_handle(cx), cx));
        demo.cx.run_until_parked();

        jira.answer_myself();
        demo.run_until("the saved site to load", |view| {
            view.connection.as_ref().is_some_and(|c| !c.is_demo)
                && view.busy_label.is_none()
                && view.listed_request.is_some()
        });

        assert_shortcuts_work(&mut demo, "the saved site opened");
    }

    #[gpui::test]
    fn without_a_saved_site_the_window_does_not_say_it_is_connecting(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        assert!(demo.read(|view| view.connecting_to.is_none()));
        wait_for_workspace_loaded(&mut demo);
        assert_eq!(
            demo.read(|view| view.connection_label()),
            "Connected (Demo)"
        );
    }

    // -------------------------------------------------------------------------
    // Keyboard focus on Hierarchy, Releases and dialogs (issues #25 and #44)
    // -------------------------------------------------------------------------

    /// Whether keyboard focus is on the hierarchy tree.
    fn tree_focused(demo: &mut DemoWorkspace) -> bool {
        let view = demo.view.clone();
        demo.cx
            .update(|window, cx| view.read(cx).tree_focus_handle.is_focused(window))
    }

    /// Opens the ARCH hierarchy from the sidebar and waits for it to load.
    fn open_hierarchy_from_the_sidebar(demo: &mut DemoWorkspace) {
        wait_for_workspace_loaded(demo);
        click(demo, "proj-hier-ARCH".to_owned());
        wait_for_hierarchy(demo, "ARCH");
    }

    /// Opens the ARCH releases from the sidebar and waits for them to load.
    fn open_releases_from_the_sidebar(demo: &mut DemoWorkspace) {
        wait_for_workspace_loaded(demo);
        click(demo, "proj-rel-ARCH".to_owned());
        wait_for_releases(demo, "ARCH");
    }

    /// The issue list's selection, open tab and detail request, which Hierarchy and Releases
    /// keys must leave alone.
    fn issue_list_state(demo: &mut DemoWorkspace) -> (Option<usize>, Option<IssueKey>, Generation) {
        demo.read(|view| {
            (
                view.selected_index,
                view.active_tab_key.clone(),
                view.detail_generation,
            )
        })
    }

    /// The hierarchy tree's issue rows as drawn, from top to bottom.
    fn drawn_tree_rows(demo: &mut DemoWorkspace) -> Vec<IssueKey> {
        let keys = demo.read(|view| {
            view.hierarchy_state
                .issues()
                .iter()
                .map(|i| i.key.clone())
                .collect::<Vec<_>>()
        });
        let mut rows = Vec::new();
        for key in keys {
            for prefix in ["tr-epic-", "tr-kid-", "tr-sub-", "tr-orphan-"] {
                let selector: &'static str = format!("{prefix}{key}").leak();
                if let Some(bounds) = demo.cx.debug_bounds(selector) {
                    rows.push((bounds.top(), key.clone()));
                }
            }
        }
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        rows.into_iter().map(|(_, key)| key).collect()
    }

    #[gpui::test]
    fn drawing_a_large_hierarchy_does_not_rescan_its_issues(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        let template = demo
            .read(|view| view.hierarchy_state.issues().first().cloned())
            .expect("the demo hierarchy has issues");
        let typed = |key: String, epic: bool, parent: Option<String>| {
            let mut issue = template.clone();
            issue.key = IssueKey::new(key.clone());
            issue.id = IssueId::new(key);
            issue.parent_key = parent.map(IssueKey::new);
            issue.issue_type = IssueType {
                id: if epic { "epic" } else { "story" }.into(),
                name: if epic { "Epic" } else { "Story" }.into(),
                subtask: false,
                hierarchy_level: Some(if epic { 1 } else { 0 }),
            };
            issue
        };
        // 100 epics of 19 stories each, and 100 stories with no epic.
        let mut issues = Vec::new();
        for e in 0..100 {
            let epic = format!("BIG-{}", e * 100);
            issues.push(typed(epic.clone(), true, None));
            for s in 1..20 {
                issues.push(typed(
                    format!("BIG-{}", e * 100 + s),
                    false,
                    Some(epic.clone()),
                ));
            }
        }
        for o in 0..100 {
            issues.push(typed(format!("BIG-{}", 50_000 + o), false, None));
        }
        assert_eq!(issues.len(), 2_100);
        update_and_redraw(&mut demo, |view| {
            view.hierarchy_state.set_issues(issues);
            view.hierarchy_state.selected_epic_key = Some(IssueKey::new("BIG-0"));
            view.hierarchy_state.expand_no_epic = true;
        });

        let before = crate::hierarchy_view::full_scans();
        for _ in 0..3 {
            demo.cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(
            crate::hierarchy_view::full_scans(),
            before,
            "drawing reads the lookups built when the issues were loaded"
        );
        assert!(rendered(&mut demo, "tr-no-epic-toggle"));
    }

    /// The releases listed for the archived setting shown, in list order.
    fn listed_release_ids(demo: &mut DemoWorkspace) -> Vec<String> {
        demo.read(|view| {
            view.releases_state
                .listed_versions(local_today())
                .into_iter()
                .map(|v| v.id.clone())
                .collect()
        })
    }

    fn timeline_zoom(demo: &mut DemoWorkspace) -> TimelineZoom {
        demo.read(|view| view.releases_state.zoom)
    }

    /// The dates the Releases timeline shows.
    fn timeline_view(demo: &mut DemoWorkspace) -> DateRange {
        demo.read(|view| {
            let state = &view.releases_state;
            state.zoom.view(state.timeline_data_range(local_today()))
        })
    }

    /// Cmd/Ctrl with =, - and 0 zoom the timeline in, out and to fit (#9).
    #[gpui::test]
    fn zoom_keys_on_releases_zoom_the_timeline_in_out_and_to_fit(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        assert_eq!(timeline_zoom(&mut demo), TimelineZoom::FitAll);

        demo.press("secondary-=");
        assert!(timeline_zoom(&mut demo).is_zoomed(), "zoomed in");
        demo.press("secondary--");
        assert_eq!(timeline_zoom(&mut demo), TimelineZoom::FitAll, "zoomed out");

        demo.press("secondary-= secondary-=");
        assert!(timeline_zoom(&mut demo).is_zoomed());
        demo.press("secondary-0");
        assert_eq!(timeline_zoom(&mut demo), TimelineZoom::FitAll, "fitted");
    }

    /// Cmd/Ctrl-9 fits the timeline to the selected release, and the list then shows only the
    /// releases with dates in view.
    #[gpui::test]
    fn zoom_to_release_fits_the_selected_release_and_filters_the_list(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        let all = listed_release_ids(&mut demo);
        let selected = demo
            .read(|view| view.releases_state.selected_version_id.clone())
            .or_else(|| all.first().cloned())
            .expect("a release is shown");

        demo.press("secondary-9");

        let range = demo
            .read(|view| {
                view.releases_state
                    .versions
                    .iter()
                    .find(|v| v.id == selected)
                    .and_then(crate::timeline_zoom::version_range)
            })
            .expect("the selected release has dates");
        let view = timeline_view(&mut demo);
        assert!(
            view.contains(range.start) && view.contains(range.end),
            "{view:?} shows {range:?}"
        );
        let listed = listed_release_ids(&mut demo);
        assert!(listed.contains(&selected), "{listed:?}");
        assert!(listed.len() < all.len(), "{listed:?} of {all:?}");
    }

    /// The screen follows the zoom: releases outside the dates shown lose their row and bar, the
    /// header names the zoom, and a note offers Fit all, which brings them back.
    #[gpui::test]
    fn a_zoomed_releases_screen_draws_only_the_releases_in_view(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        let all = listed_release_ids(&mut demo);
        for id in &all {
            assert!(
                demo.cx
                    .debug_bounds(format!("ver-row-{id}").leak())
                    .is_some(),
                "{id}"
            );
        }
        assert!(demo.cx.debug_bounds("releases-zoom-note").is_none());

        demo.press("secondary-9");
        let listed = listed_release_ids(&mut demo);
        for id in &all {
            let shown = listed.contains(id);
            assert_eq!(
                demo.cx
                    .debug_bounds(format!("ver-row-{id}").leak())
                    .is_some(),
                shown,
                "row {id}"
            );
            assert_eq!(
                demo.cx
                    .debug_bounds(format!("tl-bar-{id}").leak())
                    .is_some(),
                shown,
                "bar {id}"
            );
        }
        assert!(demo.cx.debug_bounds("timeline-zoom-label").is_some());

        click(&mut demo, "releases-zoom-note-fit".to_owned());
        assert_eq!(timeline_zoom(&mut demo), TimelineZoom::FitAll);
        assert!(demo.cx.debug_bounds("releases-zoom-note").is_none());
    }

    /// The timeline header's buttons zoom without the keyboard.
    #[gpui::test]
    fn the_timeline_header_buttons_zoom_and_fit(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);

        click(&mut demo, "timeline-zoom-in".to_owned());
        assert!(timeline_zoom(&mut demo).is_zoomed());
        click(&mut demo, "timeline-today".to_owned());
        assert!(timeline_view(&mut demo).contains(local_today()));
        click(&mut demo, "timeline-zoom-out".to_owned());
        assert_eq!(timeline_zoom(&mut demo), TimelineZoom::FitAll);
        click(&mut demo, "timeline-zoom-in".to_owned());
        click(&mut demo, "timeline-fit".to_owned());
        assert_eq!(timeline_zoom(&mut demo), TimelineZoom::FitAll);
    }

    /// Focus timeline gives the timeline the Release Detail pane's width, and restores the pane
    /// when turned off, from its key or its button (#9).
    #[gpui::test]
    fn focus_timeline_hides_the_release_detail_and_restores_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        assert!(demo.cx.debug_bounds("releases-detail-pane").is_some());
        let before = drawn_width(&mut demo, "releases-timeline");

        demo.press("secondary-shift-t");
        assert!(
            demo.cx.debug_bounds("releases-detail-pane").is_none(),
            "detail hidden"
        );
        let focused = drawn_width(&mut demo, "releases-timeline");
        assert!(focused > before + 400.0, "{before} -> {focused}");

        demo.press("secondary-shift-t");
        assert!(
            demo.cx.debug_bounds("releases-detail-pane").is_some(),
            "detail restored"
        );

        click(&mut demo, "timeline-focus".to_owned());
        assert!(demo.cx.debug_bounds("releases-detail-pane").is_none());
        click(&mut demo, "timeline-focus".to_owned());
        assert!(demo.cx.debug_bounds("releases-detail-pane").is_some());
    }

    /// Focus timeline stays on when another project's releases are opened.
    #[gpui::test]
    fn focus_timeline_carries_over_to_another_project(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        demo.press("secondary-shift-t");

        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("PLAT"), window, cx));
        wait_for_releases(&mut demo, "PLAT");
        assert!(demo.cx.debug_bounds("releases-detail-pane").is_none());
    }

    fn drawn_bounds(demo: &mut DemoWorkspace, selector: String) -> gpui::Bounds<gpui::Pixels> {
        let selector: &'static str = selector.leak();
        demo.cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"))
    }

    /// A release other than the selected one that has a bar on the fitted timeline.
    fn another_dated_release(demo: &mut DemoWorkspace) -> String {
        let selected = demo.read(|view| view.releases_state.selected_version_id.clone());
        listed_release_ids(demo)
            .into_iter()
            .find(|id| {
                Some(id) != selected.as_ref()
                    && demo
                        .cx
                        .debug_bounds(format!("tl-bar-{id}").leak())
                        .is_some()
            })
            .expect("another release with a bar")
    }

    /// Cmd/Ctrl and the scroll wheel over the timeline zoom it.
    #[gpui::test]
    fn secondary_scroll_over_the_timeline_zooms_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        let timeline = drawn_bounds(&mut demo, "releases-timeline".to_owned());
        let secondary = demo.cx.update(|_, cx| gpui::Modifiers::secondary_key(cx));

        demo.cx.simulate_event(gpui::ScrollEvent {
            position: timeline.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(120.0))),
            modifiers: secondary,
            ..Default::default()
        });
        demo.cx.run_until_parked();
        assert!(timeline_zoom(&mut demo).is_zoomed());
    }

    /// Dragging a zoomed timeline to the left shows later dates.
    #[gpui::test]
    fn dragging_a_zoomed_timeline_pans_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        demo.press("secondary-=");
        let before = timeline_view(&mut demo);
        let timeline = drawn_bounds(&mut demo, "releases-timeline".to_owned());
        let start = gpui::point(timeline.center().x, timeline.bottom() - px(4.0));
        let end = gpui::point(start.x - px(200.0), start.y);

        demo.cx
            .simulate_mouse_down(start, gpui::MouseButton::Left, gpui::Modifiers::none());
        demo.cx
            .simulate_mouse_move(end, gpui::MouseButton::Left, gpui::Modifiers::none());
        demo.cx
            .simulate_mouse_up(end, gpui::MouseButton::Left, gpui::Modifiers::none());
        demo.cx.run_until_parked();

        assert!(
            timeline_view(&mut demo).start > before.start,
            "panned later"
        );
    }

    /// Double-clicking a bar zooms to its release and selects it.
    #[gpui::test]
    fn double_clicking_a_bar_zooms_to_its_release(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        let id = another_dated_release(&mut demo);
        let at = drawn_bounds(&mut demo, format!("tl-bar-{id}")).center();

        demo.cx.simulate_click(at, gpui::Modifiers::none());
        demo.cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: at,
            click_count: 2,
            ..Default::default()
        });
        demo.cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: at,
            click_count: 2,
            ..Default::default()
        });
        demo.cx.run_until_parked();

        assert_eq!(
            demo.read(|view| view.releases_state.selected_version_id.clone()),
            Some(id)
        );
        assert!(matches!(
            timeline_zoom(&mut demo),
            TimelineZoom::Zoomed {
                level: crate::timeline_zoom::ZoomLevel::Release,
                ..
            }
        ));
    }

    /// Right-clicking a bar or a release row offers Zoom to release.
    #[gpui::test]
    fn the_release_context_menu_zooms_to_the_release(cx: &mut TestAppContext) {
        for target in ["tl-bar", "ver-row"] {
            let mut demo = DemoWorkspace::open(cx);
            open_releases_from_the_sidebar(&mut demo);
            let id = another_dated_release(&mut demo);
            let at = drawn_bounds(&mut demo, format!("{target}-{id}")).center();

            demo.cx
                .simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
            demo.cx.run_until_parked();
            assert!(
                demo.read(|view| view.release_menu.is_some()),
                "{target}: menu open"
            );
            demo.press("down enter");

            assert_eq!(
                demo.read(|view| view.releases_state.selected_version_id.clone()),
                Some(id),
                "{target}"
            );
            assert!(timeline_zoom(&mut demo).is_zoomed(), "{target}");
            assert!(
                demo.read(|view| view.release_menu.is_none()),
                "{target}: menu closed"
            );
        }
    }

    #[gpui::test]
    fn left_and_right_pan_a_zoomed_releases_timeline(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        demo.press("secondary-=");
        let before = timeline_view(&mut demo);

        demo.press("right");
        assert!(
            timeline_view(&mut demo).start > before.start,
            "panned later"
        );
        demo.press("left");
        assert_eq!(timeline_view(&mut demo), before, "panned back");
    }

    /// The timeline's Left and Right keys leave a text field on Releases alone.
    #[gpui::test]
    fn left_and_right_still_move_the_cursor_in_quick_lookup_on_releases(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        demo.press("secondary-=");
        let zoom = timeline_zoom(&mut demo);

        demo.press("secondary-k");
        demo.cx.simulate_input("ab");
        demo.press("left");
        demo.cx.simulate_input("X");
        demo.cx.run_until_parked();

        let input = demo.read(|view| view.quick_lookup_input.clone());
        assert_eq!(
            demo.cx.update(|_, cx| input.read(cx).value().to_string()),
            "aXb"
        );
        assert_eq!(timeline_zoom(&mut demo), zoom, "the timeline did not pan");
    }

    /// Each project keeps its own zoom while the app runs.
    #[gpui::test]
    fn each_project_keeps_its_own_timeline_zoom(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        demo.press("secondary-9");
        let arch = timeline_zoom(&mut demo);
        assert!(arch.is_zoomed());

        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("PLAT"), window, cx));
        wait_for_releases(&mut demo, "PLAT");
        assert_eq!(
            timeline_zoom(&mut demo),
            TimelineZoom::FitAll,
            "PLAT starts fitted"
        );

        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("ARCH"), window, cx));
        wait_for_releases(&mut demo, "ARCH");
        assert_eq!(timeline_zoom(&mut demo), arch, "ARCH keeps its zoom");
    }

    #[gpui::test]
    fn after_the_filter_shortcut_on_hierarchy_workspace_shortcuts_still_work(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);

        demo.press("secondary-f");
        demo.press("secondary-k");

        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should open quick lookup after secondary-f on Hierarchy"
        );
    }

    #[gpui::test]
    fn the_filter_shortcut_on_hierarchy_focuses_the_tree_filter(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);

        demo.press("secondary-f");
        demo.cx.simulate_input("plat");
        demo.cx.run_until_parked();

        assert_eq!(
            input_text(&mut demo, |view| view.tree_filter_input.clone()),
            "plat",
            "secondary-f on Hierarchy should focus the tree filter"
        );
    }

    #[gpui::test]
    fn after_the_filter_shortcut_on_releases_workspace_shortcuts_still_work(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);

        demo.press("secondary-f");
        demo.press("secondary-k");

        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should open quick lookup after secondary-f on Releases"
        );
    }

    #[gpui::test]
    fn the_filter_shortcut_is_ignored_while_settings_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-,");

        demo.press("secondary-f");
        demo.cx.simulate_input("x");
        demo.cx.run_until_parked();

        assert!(
            !focused(&mut demo, |view| view.local_filter_input.clone()),
            "secondary-f should not move focus behind Settings"
        );
        assert_eq!(
            input_text(&mut demo, |view| view.local_filter_input.clone()),
            "",
            "typing should not reach the filter behind Settings"
        );
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
    }

    #[gpui::test]
    fn down_and_up_on_hierarchy_move_through_the_tree(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        let before = issue_list_state(&mut demo);
        let rows = drawn_tree_rows(&mut demo);
        let start = demo
            .read(|view| view.hierarchy_state.selected_node_key.clone())
            .expect("the hierarchy selects a row when it loads");
        let at = rows
            .iter()
            .position(|key| key == &start)
            .expect("the selected row is drawn");
        assert!(at + 1 < rows.len(), "a row follows the selected one");

        demo.press("down");
        assert_eq!(
            demo.read(|view| view.hierarchy_state.selected_node_key.clone()),
            Some(rows[at + 1].clone()),
            "down should select the next tree row"
        );
        assert_eq!(
            issue_list_state(&mut demo),
            before,
            "down on Hierarchy should not move or open issues in the list"
        );
        assert_eq!(
            demo.read(|view| view.active_view.clone()),
            ActiveView::Hierarchy(ProjectKey::new("ARCH"))
        );

        demo.press("up");
        assert_eq!(
            demo.read(|view| view.hierarchy_state.selected_node_key.clone()),
            Some(start),
            "up should select the previous tree row"
        );
        assert_eq!(issue_list_state(&mut demo), before);
    }

    #[gpui::test]
    fn down_and_up_on_releases_move_through_the_releases(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        let before = issue_list_state(&mut demo);
        let listed = listed_release_ids(&mut demo);
        let start = demo
            .read(|view| view.releases_state.selected_version_id.clone())
            .or_else(|| listed.first().cloned())
            .expect("a release is shown");
        let at = listed
            .iter()
            .position(|id| id == &start)
            .expect("the selected release is listed");
        assert!(at + 1 < listed.len(), "a release follows the selected one");

        demo.press("down");
        assert_eq!(
            demo.read(|view| view.releases_state.selected_version_id.clone()),
            Some(listed[at + 1].clone()),
            "down should select the next release"
        );
        assert_eq!(
            issue_list_state(&mut demo),
            before,
            "down on Releases should not move or open issues in the list"
        );
        assert_eq!(
            demo.read(|view| view.active_view.clone()),
            ActiveView::Releases(ProjectKey::new("ARCH"))
        );

        demo.press("up");
        assert_eq!(
            demo.read(|view| view.releases_state.selected_version_id.clone()),
            Some(start),
            "up should select the previous release"
        );
        assert_eq!(issue_list_state(&mut demo), before);
    }

    /// Drags the divider `selector` to `to_x`, as base's own tests drive a resize handle: down
    /// on the band, a small move to start the drag, a move to the target, then up.
    fn drag_divider(demo: &mut DemoWorkspace, selector: &'static str, to_x: f32) {
        drag_divider_without_release(demo, selector, to_x);
        let at = gpui::point(px(to_x), px(300.0));
        demo.cx
            .simulate_mouse_up(at, gpui::MouseButton::Left, gpui::Modifiers::none());
        demo.cx.run_until_parked();
    }

    fn drag_divider_without_release(demo: &mut DemoWorkspace, selector: &'static str, to_x: f32) {
        let band = demo
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        let start = gpui::point(band.center().x, px(300.0));
        demo.cx
            .simulate_mouse_down(start, gpui::MouseButton::Left, gpui::Modifiers::none());
        demo.cx.simulate_mouse_move(
            gpui::point(start.x + px(10.0), start.y),
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        demo.cx.simulate_mouse_move(
            gpui::point(px(to_x), start.y),
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        demo.cx.run_until_parked();
    }

    /// The Issues screen draws the sidebar and issue panel at their stored widths (#21).
    #[gpui::test]
    fn the_issues_screen_draws_its_panes_at_the_stored_widths(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 232.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);

        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.pane_widths.sidebar = 300;
            prefs.pane_widths.issue_panel = 700;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 300.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 700.0);
    }

    /// Dragging the issue panel's divider resizes it as the pointer moves, and stores the width
    /// when the button is released, not before.
    #[gpui::test]
    fn dragging_the_issue_panel_divider_resizes_it_and_saves_on_release(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        demo.cx.run_until_parked();

        drag_divider_without_release(&mut demo, "divider-side", 1000.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 600.0);
        let service = demo.read(|view| view.service.clone());
        let stored = demo
            .runtime
            .block_on(service.load_preferences())
            .expect("load");
        assert_eq!(stored.pane_widths.issue_panel, 560, "not saved mid-drag");

        demo.cx.simulate_mouse_up(
            gpui::point(px(1000.0), px(300.0)),
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        stored_preferences_when(&mut demo, "the issue panel width", |prefs| {
            prefs.pane_widths.issue_panel == 600
        });
    }

    /// The Release Detail pane has its own width, which its divider changes; the sidebar is the
    /// one the Issues screen uses.
    #[gpui::test]
    fn the_release_detail_divider_resizes_only_that_pane(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.pane_widths.sidebar = 300;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        open_releases_from_the_sidebar(&mut demo);
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 300.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 520.0);

        drag_divider(&mut demo, "divider-side", 1000.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 600.0);
        assert_eq!(
            drawn_width(&mut demo, "releases-detail-pane"),
            600.0,
            "the detail fills its pane"
        );
        let saved = stored_preferences_when(&mut demo, "the release detail width", |prefs| {
            prefs.pane_widths.release_detail == 600
        });
        assert_eq!(
            saved.pane_widths.issue_panel, 560,
            "the issue panel keeps its width"
        );
    }

    /// On Hierarchy the resizable pane is the tree, on the left, after the sidebar.
    #[gpui::test]
    fn the_hierarchy_tree_divider_resizes_the_tree(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        open_hierarchy_from_the_sidebar(&mut demo);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 380.0);
        let tree = demo.cx.debug_bounds("pane-side").expect("tree");
        let sidebar = demo.cx.debug_bounds("pane-sidebar").expect("sidebar");
        assert!(
            tree.left() >= sidebar.right(),
            "the tree follows the sidebar"
        );

        // Rail 52 + sidebar 232 + tree 500.
        drag_divider(&mut demo, "divider-side", 784.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 500.0);
        assert_eq!(
            drawn_width(&mut demo, "hierarchy-tree-pane"),
            500.0,
            "the tree fills its pane"
        );
        stored_preferences_when(&mut demo, "the tree width", |prefs| {
            prefs.pane_widths.hierarchy_tree == 500
        });
    }

    fn double_click_divider(demo: &mut DemoWorkspace, selector: &'static str) {
        let at = demo
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"))
            .center();
        demo.cx.simulate_click(at, gpui::Modifiers::none());
        demo.cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: at,
            click_count: 2,
            ..Default::default()
        });
        demo.cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: at,
            click_count: 2,
            ..Default::default()
        });
        demo.cx.run_until_parked();
    }

    /// Double-clicking a divider gives its pane back its default width, and stores it.
    #[gpui::test]
    fn double_clicking_a_divider_restores_the_default_width(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.pane_widths.sidebar = 300;
            prefs.pane_widths.issue_panel = 700;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        demo.cx.run_until_parked();

        double_click_divider(&mut demo, "divider-side");
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);
        assert_eq!(
            drawn_width(&mut demo, "pane-sidebar"),
            300.0,
            "only that pane"
        );
        stored_preferences_when(&mut demo, "the default issue panel width", |prefs| {
            prefs.pane_widths.issue_panel == 560 && prefs.pane_widths.sidebar == 300
        });

        double_click_divider(&mut demo, "divider-sidebar");
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 232.0);
    }

    /// Cmd/Ctrl+Alt+= and - widen and narrow the screen's side pane by a step, and store it.
    #[gpui::test]
    fn keys_widen_and_narrow_the_side_pane_on_each_screen(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);

        demo.press("secondary-alt-=");
        assert_eq!(drawn_width(&mut demo, "pane-side"), 600.0, "issue panel");
        stored_preferences_when(&mut demo, "the wider issue panel", |prefs| {
            prefs.pane_widths.issue_panel == 600
        });

        open_hierarchy_from_the_sidebar(&mut demo);
        demo.press("secondary-alt--");
        assert_eq!(drawn_width(&mut demo, "pane-side"), 340.0, "tree");
        stored_preferences_when(&mut demo, "the narrower tree", |prefs| {
            prefs.pane_widths.hierarchy_tree == 340 && prefs.pane_widths.issue_panel == 600
        });
    }

    /// With Focus timeline on, Release Detail is hidden, so its width keys leave it alone.
    #[gpui::test]
    fn side_pane_keys_leave_a_hidden_release_detail_alone(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        open_releases_from_the_sidebar(&mut demo);
        demo.press("secondary-shift-t");
        demo.press("secondary-alt-=");
        assert_eq!(demo.read(|view| view.pane_widths.release_detail), 520);
        demo.press("secondary-shift-t");
        assert_eq!(drawn_width(&mut demo, "pane-side"), 520.0);
    }

    /// View › Widen and Narrow sidebar resize the sidebar, and Reset layout gives every pane
    /// its default width back.
    #[gpui::test]
    fn the_view_menu_resizes_the_sidebar_and_resets_the_layout(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.pane_widths.issue_panel = 700;
            prefs.pane_widths.hierarchy_tree = 600;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);

        demo.cx.dispatch_action(WidenSidebar);
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 272.0);
        demo.cx.dispatch_action(NarrowSidebar);
        demo.cx.dispatch_action(NarrowSidebar);
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 192.0);

        demo.cx.dispatch_action(ResetLayout);
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 232.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);
        stored_preferences_when(&mut demo, "the default layout", |prefs| {
            prefs.pane_widths == PaneWidths::default()
        });
    }

    /// A narrower window takes width from the issue list first, then from the issue panel and
    /// the sidebar down to their minimums, and a wider one gives it back.
    #[gpui::test]
    fn the_panes_follow_the_window_as_it_is_resized(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        let list = drawn_width(&mut demo, "issue-list-pane");

        demo.cx.simulate_resize(size(px(1300.0), px(900.0)));
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);
        assert_eq!(drawn_width(&mut demo, "issue-list-pane"), list - 300.0);

        demo.cx.simulate_resize(size(px(1000.0), px(900.0)));
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-side"), 400.0);
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 188.0);
        assert_eq!(drawn_width(&mut demo, "issue-list-pane"), 360.0);

        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 232.0);
    }

    /// At their narrowest the panes' contents still fit their panes, rather than spilling over
    /// their neighbours.
    #[gpui::test]
    fn pane_contents_fit_their_panes_at_the_narrowest(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.pane_widths = PaneWidths {
                sidebar: 180,
                issue_panel: 400,
                release_detail: 360,
                hierarchy_tree: 260,
                ..PaneWidths::default()
            };
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        assert_eq!(drawn_width(&mut demo, "workspace-sidebar"), 180.0);
        assert_eq!(drawn_width(&mut demo, "inspector-pane"), 400.0);
        open_releases_from_the_sidebar(&mut demo);
        assert_eq!(drawn_width(&mut demo, "releases-detail-pane"), 360.0);
        open_hierarchy_from_the_sidebar(&mut demo);
        assert_eq!(drawn_width(&mut demo, "hierarchy-tree-pane"), 260.0);
    }

    /// In a narrow window every screen's panes end at the window's edge, with nothing pushed
    /// past it.
    #[gpui::test]
    fn no_screen_overflows_a_narrow_window(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1000.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        let edge = |demo: &mut DemoWorkspace, selector: &'static str| {
            f32::from(
                demo.cx
                    .debug_bounds(selector)
                    .unwrap_or_else(|| panic!("{selector} was not rendered"))
                    .right(),
            )
        };
        assert!(edge(&mut demo, "pane-side") <= 1000.0, "Issues");

        open_releases_from_the_sidebar(&mut demo);
        assert!(edge(&mut demo, "pane-side") <= 1000.0, "Releases");
        assert!(drawn_width(&mut demo, "releases-middle-pane") >= 360.0);

        open_hierarchy_from_the_sidebar(&mut demo);
        assert!(
            edge(&mut demo, "hierarchy-graph-pane") <= 1000.0,
            "Hierarchy"
        );
        assert!(drawn_width(&mut demo, "hierarchy-graph-pane") >= 360.0);
    }

    /// A divider stops at its pane's limits.
    #[gpui::test]
    fn dragging_the_sidebar_divider_stops_at_its_widest(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        demo.cx.run_until_parked();

        drag_divider(&mut demo, "divider-sidebar", 1000.0);
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 480.0);
        stored_preferences_when(&mut demo, "the sidebar width", |prefs| {
            prefs.pane_widths.sidebar == 480
        });
    }

    /// The width of the element tagged `selector`, which must be drawn.
    fn drawn_width(demo: &mut DemoWorkspace, selector: &'static str) -> f32 {
        f32::from(
            demo.cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} was not rendered"))
                .size
                .width,
        )
    }

    // -------------------------------------------------------------------------
    // Settings › Layout (#21)
    // -------------------------------------------------------------------------

    /// Each Settings › Layout option is stored as soon as it is changed.
    #[gpui::test]
    fn each_layout_setting_is_stored_when_changed(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("secondary-,");

        click(&mut demo, "set-sidebar-per-screen".to_owned());
        stored_preferences_when(&mut demo, "a sidebar width per screen", |prefs| {
            prefs.layout.sidebar_width == SidebarWidth::PerScreen
        });
        click(&mut demo, "set-remember-widths".to_owned());
        stored_preferences_when(&mut demo, "widths not remembered", |prefs| {
            !prefs.layout.remember_pane_widths
        });
        click(&mut demo, "set-collapse-panes".to_owned());
        stored_preferences_when(&mut demo, "every option changed", |prefs| {
            prefs.layout
                == LayoutSettings {
                    sidebar_width: SidebarWidth::PerScreen,
                    remember_pane_widths: false,
                    collapse_past_minimum: true,
                }
        });
    }

    /// With a sidebar width per screen, each screen draws and changes its own. Switching back
    /// to one width keeps the shown screen's.
    #[gpui::test]
    fn with_a_sidebar_width_per_screen_each_screen_keeps_its_own(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.layout.sidebar_width = SidebarWidth::PerScreen;
            prefs.pane_widths.sidebar_issues = 300;
            prefs.pane_widths.sidebar_releases = 200;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 300.0);

        open_releases_from_the_sidebar(&mut demo);
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 200.0);
        drag_divider(&mut demo, "divider-sidebar", 52.0 + 250.0);
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 250.0);
        stored_preferences_when(&mut demo, "the Releases sidebar width", |prefs| {
            prefs.pane_widths.sidebar_releases == 250 && prefs.pane_widths.sidebar_issues == 300
        });

        click(&mut demo, "proj-all-ARCH".to_owned());
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 300.0);

        open_releases_from_the_sidebar(&mut demo);
        demo.press("secondary-,");
        click(&mut demo, "set-sidebar-per-screen".to_owned());
        click(&mut demo, "close-settings".to_owned());
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 250.0);
        stored_preferences_when(&mut demo, "one sidebar width again", |prefs| {
            prefs.layout.sidebar_width == SidebarWidth::SameOnEveryScreen
                && prefs.pane_widths.sidebar == 250
        });
        click(&mut demo, "proj-all-ARCH".to_owned());
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 250.0);
    }

    /// With pane widths not remembered, a start uses the default widths and a resize is not
    /// stored. Turning remembering back on stores the widths on screen.
    #[gpui::test]
    fn with_widths_not_remembered_each_start_uses_the_default_layout(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.layout.remember_pane_widths = false;
            prefs.pane_widths.issue_panel = 700;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);

        drag_divider(&mut demo, "divider-side", 1000.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 600.0);
        demo.press("secondary-b");
        let stored = stored_preferences_when(&mut demo, "the sidebar hidden", |prefs| {
            prefs.sidebar_collapsed
        });
        assert_eq!(
            stored.pane_widths.issue_panel, 700,
            "the drag is not stored"
        );

        demo.press("secondary-,");
        click(&mut demo, "set-remember-widths".to_owned());
        stored_preferences_when(&mut demo, "the widths on screen", |prefs| {
            prefs.layout.remember_pane_widths && prefs.pane_widths.issue_panel == 600
        });
    }

    /// With collapsing on, a pane dragged past its minimum collapses to a strip holding its
    /// divider, inside the window. Double-clicking the divider, dragging it back out or Reset
    /// layout opens the pane again, and so does `secondary-b` for the sidebar.
    #[gpui::test]
    fn with_collapsing_on_a_pane_dragged_past_its_minimum_collapses(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.layout.collapse_past_minimum = true;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);

        drag_divider(&mut demo, "divider-side", 1580.0);
        assert_eq!(
            drawn_width(&mut demo, "pane-side"),
            pane_layout::COLLAPSED_WIDTH
        );
        assert!(demo.cx.debug_bounds("inspector-pane").is_none());
        let divider = demo.cx.debug_bounds("divider-side").expect("divider drawn");
        assert!(
            divider.left() >= px(1500.0) && divider.right() <= px(1600.0),
            "the divider {divider:?} should stay inside the window"
        );
        stored_preferences_when(&mut demo, "the collapsed issue panel", |prefs| {
            prefs.pane_widths.issue_panel == 0
        });

        double_click_divider(&mut demo, "divider-side");
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);
        drag_divider(&mut demo, "divider-side", 1580.0);
        drag_divider(&mut demo, "divider-side", 1000.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 600.0);

        drag_divider(&mut demo, "divider-sidebar", 60.0);
        assert_eq!(
            drawn_width(&mut demo, "pane-sidebar"),
            pane_layout::COLLAPSED_WIDTH
        );
        assert!(demo.cx.debug_bounds("workspace-sidebar").is_none());
        demo.press("secondary-b");
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 232.0);

        drag_divider(&mut demo, "divider-sidebar", 60.0);
        demo.cx.dispatch_action(ResetLayout);
        demo.cx.run_until_parked();
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 232.0);
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);
    }

    /// A sidebar both hidden and collapsed comes back at its default width with one press.
    #[gpui::test]
    fn showing_a_collapsed_sidebar_opens_it_at_its_default_width(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.layout.collapse_past_minimum = true;
            prefs.sidebar_collapsed = true;
            prefs.pane_widths.sidebar = 0;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        assert!(demo.cx.debug_bounds("pane-sidebar").is_none());

        demo.press("secondary-b");
        assert_eq!(drawn_width(&mut demo, "pane-sidebar"), 232.0);
        stored_preferences_when(&mut demo, "the sidebar shown at its default", |prefs| {
            !prefs.sidebar_collapsed && prefs.pane_widths.sidebar == 232
        });
    }

    /// With collapsing on, Narrow side pane collapses a pane already at its minimum, as a drag
    /// does. Turning collapsing off opens every collapsed pane again.
    #[gpui::test]
    fn turning_collapsing_off_opens_collapsed_panes(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.layout.collapse_past_minimum = true;
            prefs.pane_widths.issue_panel = 400;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);

        demo.press("secondary-alt--");
        assert_eq!(
            drawn_width(&mut demo, "pane-side"),
            pane_layout::COLLAPSED_WIDTH
        );

        demo.press("secondary-,");
        click(&mut demo, "set-collapse-panes".to_owned());
        click(&mut demo, "close-settings".to_owned());
        assert_eq!(drawn_width(&mut demo, "pane-side"), 560.0);
        stored_preferences_when(&mut demo, "the issue panel open again", |prefs| {
            !prefs.layout.collapse_past_minimum && prefs.pane_widths.issue_panel == 560
        });
    }

    /// Collapsing the pane that holds keyboard focus moves focus to the workspace, so its
    /// shortcuts keep working.
    #[gpui::test]
    fn collapsing_the_focused_pane_moves_focus_to_the_workspace(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.layout.collapse_past_minimum = true;
            prefs.pane_widths.hierarchy_tree = 260;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        let view = demo.view.clone();
        let workspace_focused = |demo: &mut DemoWorkspace| {
            demo.cx
                .update(|window, cx| view.read(cx).focus_handle.is_focused(window))
        };
        let inspector = demo.read(|view| view.inspector_focus_handle.clone());
        demo.cx.update(|window, cx| window.focus(&inspector, cx));
        drag_divider(&mut demo, "divider-side", 1580.0);
        assert!(
            workspace_focused(&mut demo),
            "dragging the issue panel shut should move focus to the workspace"
        );
        double_click_divider(&mut demo, "divider-side");

        open_hierarchy_from_the_sidebar(&mut demo);
        let tree = demo.read(|view| view.tree_focus_handle.clone());
        demo.cx.update(|window, cx| window.focus(&tree, cx));
        assert!(tree_focused(&mut demo));

        demo.press("secondary-alt--");
        assert_eq!(
            drawn_width(&mut demo, "pane-side"),
            pane_layout::COLLAPSED_WIDTH
        );
        assert!(
            workspace_focused(&mut demo),
            "focus should move to the workspace"
        );
        demo.press("secondary-alt-=");
        assert_eq!(drawn_width(&mut demo, "pane-side"), 260.0);
    }

    /// Opening Hierarchy with its tree collapsed gives focus to the workspace, not the tree
    /// that is not drawn. Focusing the tree filter opens the tree first. Focus in an input of
    /// the issue panel moves to the workspace when the panel is dragged shut.
    #[gpui::test]
    fn focus_never_goes_to_a_collapsed_pane(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
            prefs.layout.collapse_past_minimum = true;
            prefs.pane_widths.hierarchy_tree = 0;
        });
        demo.cx.simulate_resize(size(px(1600.0), px(900.0)));
        wait_for_workspace_loaded(&mut demo);
        let view = demo.view.clone();
        let workspace_focused = |demo: &mut DemoWorkspace| {
            demo.cx
                .update(|window, cx| view.read(cx).focus_handle.is_focused(window))
        };

        let comment = demo.read(|view| view.comment_input.clone());
        demo.cx
            .update(|window, cx| window.focus(&comment.focus_handle(cx), cx));
        drag_divider(&mut demo, "divider-side", 1580.0);
        assert!(workspace_focused(&mut demo), "focus left the comment box");

        open_hierarchy_from_the_sidebar(&mut demo);
        assert_eq!(
            drawn_width(&mut demo, "pane-side"),
            pane_layout::COLLAPSED_WIDTH
        );
        assert!(
            workspace_focused(&mut demo),
            "focus is not in the hidden tree"
        );

        demo.press("secondary-f");
        assert_eq!(drawn_width(&mut demo, "pane-side"), 380.0);
        let filter = demo.read(|view| view.tree_filter_input.clone());
        assert!(
            demo.cx
                .update(|window, cx| filter.focus_handle(cx).is_focused(window)),
            "the tree filter has focus"
        );
    }

    // -------------------------------------------------------------------------
    // Notifications (#32)
    // -------------------------------------------------------------------------

    /// Waits for the start-up load and the demo's notifications.
    fn wait_for_notifications(demo: &mut DemoWorkspace) {
        wait_for_workspace_loaded(demo);
        demo.run_until("the demo notifications", |view| {
            view.notifications.len() >= 3
        });
    }

    fn unread_keys(demo: &mut DemoWorkspace) -> Vec<String> {
        demo.read(|view| {
            view.notifications
                .iter()
                .filter(|n| n.is_unread())
                .map(|n| n.issue_key.as_str().to_owned())
                .collect()
        })
    }

    fn badge_text(demo: &mut DemoWorkspace) -> Option<String> {
        demo.cx.debug_bounds("notifications-badge")?;
        Some(demo.read(|view| view.unread_notifications().to_string()))
    }

    /// The bell's badge counts the unread notifications, and its accessible name says the
    /// count in words, not by colour alone.
    #[gpui::test]
    fn the_bell_counts_unread_notifications(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        assert!(demo.cx.debug_bounds("rail-notifications").is_some());
        assert_eq!(badge_text(&mut demo).as_deref(), Some("3"));
        assert_eq!(bell_label(3, false), "Notifications, 3 unread");
        assert_eq!(bell_label(0, false), "Notifications");
    }

    /// The panel opens from its key or the bell, lists the newest first, marks the unread,
    /// and closes with Esc.
    #[gpui::test]
    fn the_notifications_panel_opens_from_its_key_and_the_bell(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);

        demo.press("secondary-shift-n");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Notifications);
        let rows: Vec<f32> = ["ARCH-119", "ARCH-124", "ARCH-116"]
            .iter()
            .map(|key| {
                let selector: &'static str = format!("notification-{key}").leak();
                f32::from(demo.cx.debug_bounds(selector).expect("row drawn").top())
            })
            .collect();
        assert!(
            rows.windows(2).all(|w| w[0] < w[1]),
            "newest first: {rows:?}"
        );
        assert!(
            demo.cx
                .debug_bounds("notification-unread-ARCH-119")
                .is_some()
        );

        demo.press("escape");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        click(&mut demo, "rail-notifications".to_owned());
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Notifications);
    }

    /// Enter opens the selected notification's issue in a tab, marks it read and closes the
    /// panel.
    #[gpui::test]
    fn opening_a_notification_opens_its_issue_and_marks_it_read(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        demo.press("secondary-shift-n");
        demo.press("down");
        demo.press("enter");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(IssueKey::new("ARCH-124"))
        );
        assert_eq!(unread_keys(&mut demo), vec!["ARCH-119", "ARCH-116"]);
        assert_eq!(badge_text(&mut demo).as_deref(), Some("2"));
        let service = demo.read(|view| view.service.clone());
        demo.run_until("the read to be stored", |_| true);
        let stored = demo
            .runtime
            .block_on(service.notifications())
            .expect("stored");
        assert!(
            stored
                .iter()
                .any(|n| n.issue_key.as_str() == "ARCH-124" && !n.is_unread())
        );
    }

    /// `r` marks the selected notification read, and unread again. It does nothing while the
    /// panel is closed.
    #[gpui::test]
    fn r_marks_the_selected_notification_read_or_unread(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        demo.press("r");
        assert_eq!(unread_keys(&mut demo).len(), 3, "the panel is closed");

        demo.press("secondary-shift-n");
        demo.press("r");
        assert_eq!(unread_keys(&mut demo), vec!["ARCH-124", "ARCH-116"]);
        assert!(
            demo.cx
                .debug_bounds("notification-unread-ARCH-119")
                .is_none()
        );
        demo.press("r");
        assert_eq!(unread_keys(&mut demo).len(), 3);
    }

    /// Mark all read clears the badge; filtering by kind shows only that kind.
    #[gpui::test]
    fn the_panel_marks_all_read_and_filters_by_kind(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        demo.press("secondary-shift-n");

        click(&mut demo, "notifications-filter-StatusChanged".to_owned());
        assert!(demo.cx.debug_bounds("notification-ARCH-116").is_some());
        assert!(demo.cx.debug_bounds("notification-ARCH-119").is_none());
        click(&mut demo, "notifications-filter-all".to_owned());
        assert!(demo.cx.debug_bounds("notification-ARCH-119").is_some());

        click(&mut demo, "notifications-mark-all".to_owned());
        assert!(unread_keys(&mut demo).is_empty());
        assert_eq!(badge_text(&mut demo), None);
    }

    /// A check's result as the check loop receives it, with the notifications listed after it.
    fn checked(
        result: Result<NotificationCheck, JiraError>,
        activity: Vec<NewActivity>,
    ) -> CheckedNotifications {
        (CheckReport { activity, result }, Ok(Vec::new()))
    }

    fn rate_limited() -> Result<NotificationCheck, JiraError> {
        Err(JiraError::RateLimited {
            retry_after_secs: Some(600),
        })
    }

    /// New activity on the demo's notification for `key`, as a check would report it.
    fn demo_activity(demo: &mut DemoWorkspace, key: &str) -> NewActivity {
        let notification = demo
            .read(|view| {
                view.notifications
                    .iter()
                    .find(|n| n.issue_key.as_str() == key)
                    .cloned()
            })
            .expect("a demo notification");
        NewActivity {
            kinds: notification.kinds.clone(),
            notification,
        }
    }

    /// Applies a complete check that found `activity`, as the check loop does, keeping the
    /// listed notifications as they are.
    fn apply_found(demo: &mut DemoWorkspace, activity: Vec<NewActivity>) {
        let listed = demo.read(|view| view.notifications.clone());
        let report = CheckReport {
            activity,
            result: Ok(NotificationCheck::Checked { complete: true }),
        };
        demo.update_in(|view, _, cx| view.apply_notification_check(Ok((report, Ok(listed))), cx));
    }

    fn set_notification_settings(
        demo: &mut DemoWorkspace,
        edit: impl FnOnce(&mut NotificationSettings),
    ) {
        demo.update(|view| edit(&mut view.notification_settings));
    }

    /// With desktop alerts on, each issue with new activity raises an alert tagged with its
    /// key, and clicking the alert opens the issue and marks it read.
    #[gpui::test]
    fn a_desktop_alert_opens_its_issue_when_clicked(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        set_notification_settings(&mut demo, |s| s.desktop_alerts = Some(true));
        let found = demo_activity(&mut demo, "ARCH-124");
        apply_found(&mut demo, vec![found]);

        let shown = demo.cx.shown_system_notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].tag.as_ref(), "ARCH-124");
        assert_eq!(
            shown[0].title.as_ref(),
            "ARCH-124: Design event integration for the order lifecycle"
        );

        demo.cx
            .simulate_system_notification_response(gpui::SystemNotificationResponse {
                tag: "ARCH-124".into(),
                action_id: None,
            });
        demo.cx.run_until_parked();
        assert_eq!(
            demo.read(|view| view.active_tab_key.clone()),
            Some(IssueKey::new("ARCH-124"))
        );
        assert!(!unread_keys(&mut demo).contains(&"ARCH-124".to_owned()));
    }

    /// A check stopped by a rate limit still alerts what it kept, and says it is delayed.
    #[gpui::test]
    fn a_failed_check_still_alerts_what_it_kept(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        set_notification_settings(&mut demo, |s| s.desktop_alerts = Some(true));
        let found = demo_activity(&mut demo, "ARCH-124");
        let limited = checked(rate_limited(), vec![found]);
        demo.update_in(|view, _, cx| view.apply_notification_check(Ok(limited), cx));
        assert_eq!(demo.cx.shown_system_notifications().len(), 1);
        assert!(demo.read(|view| view.notification_status.is_some()));
    }

    /// No alerts while desktop alerts are off, not yet asked about, paused, or the kind is
    /// not ticked; the panel still lists the activity.
    #[gpui::test]
    fn desktop_alerts_follow_the_settings(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        let found = demo_activity(&mut demo, "ARCH-116");

        apply_found(&mut demo, vec![found.clone()]);
        set_notification_settings(&mut demo, |s| s.desktop_alerts = Some(false));
        apply_found(&mut demo, vec![found.clone()]);
        set_notification_settings(&mut demo, |s| {
            s.desktop_alerts = Some(true);
            s.pause = NotificationPause::UntilResumed;
        });
        apply_found(&mut demo, vec![found.clone()]);
        set_notification_settings(&mut demo, |s| {
            s.pause = NotificationPause::Off;
            s.alert_kinds.status_changed = false;
        });
        apply_found(&mut demo, vec![found.clone()]);
        assert!(demo.cx.shown_system_notifications().is_empty());

        set_notification_settings(&mut demo, |s| s.alert_kinds.status_changed = true);
        apply_found(&mut demo, vec![found]);
        assert_eq!(demo.cx.shown_system_notifications().len(), 1);
    }

    /// Clicking an alert for an issue the workspace no longer lists, as after a site change,
    /// opens nothing.
    #[gpui::test]
    fn an_alert_from_another_site_opens_nothing(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        let before = demo.read(|view| view.active_tab_key.clone());
        demo.cx
            .simulate_system_notification_response(gpui::SystemNotificationResponse {
                tag: "OTHER-1".into(),
                action_id: None,
            });
        demo.cx.run_until_parked();
        assert_eq!(demo.read(|view| view.active_tab_key.clone()), before);
    }

    /// While paused, checks stop and the bell says so; resuming starts them again on the next
    /// tick.
    #[gpui::test]
    fn pausing_stops_checks_and_the_bell_says_so(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        demo.press("secondary-,");
        click(&mut demo, "set-pause-resumed".to_owned());
        stored_preferences_when(&mut demo, "the pause", |prefs| {
            prefs.notifications.pause == NotificationPause::UntilResumed
        });
        assert_eq!(bell_label(3, true), "Notifications paused, 3 unread");
        assert_eq!(bell_label(0, true), "Notifications paused");

        let service = demo.read(|view| view.service.clone());
        demo.runtime
            .block_on(service.mark_all_notifications_read())
            .expect("read elsewhere");
        let sent = demo.read(|view| view.notification_checks_sent);
        demo.cx.executor().advance_clock(Duration::from_secs(180));
        demo.cx.run_until_parked();
        assert_eq!(
            demo.read(|view| view.notification_checks_sent),
            sent,
            "no check while paused"
        );
        assert_eq!(unread_keys(&mut demo).len(), 3);

        demo.press("escape");
        demo.press("secondary-shift-n");
        assert!(demo.cx.debug_bounds("notifications-paused").is_some());
        click(&mut demo, "notifications-resume".to_owned());
        demo.cx.executor().advance_clock(Duration::from_secs(60));
        demo.run_until("a check after resuming", |view| {
            view.unread_notifications() == 0
        });
        assert!(demo.cx.debug_bounds("notifications-paused").is_none());
    }

    /// The Settings › Notifications options are stored as they are clicked: desktop alerts,
    /// the kinds, what alerts show and a pause until 08:00.
    #[gpui::test]
    fn the_notification_settings_are_stored(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        demo.press("secondary-,");
        click(&mut demo, "set-desktop-alerts-on".to_owned());
        click(&mut demo, "toggle-alert-commented".to_owned());
        click(&mut demo, "set-alert-content-key-only".to_owned());
        click(&mut demo, "set-pause-morning".to_owned());
        let prefs = stored_preferences_when(&mut demo, "the notification settings", |prefs| {
            prefs.notifications.desktop_alerts == Some(true)
                && !prefs.notifications.alert_kinds.commented
                && prefs.notifications.alert_content == AlertContent::KeyOnly
                && matches!(prefs.notifications.pause, NotificationPause::Until(_))
        });
        let NotificationPause::Until(until) = prefs.notifications.pause else {
            unreachable!("matched above");
        };
        assert!(until > Utc::now());
        assert!(
            prefs.notifications.alert_kinds.mentioned,
            "only the one kind"
        );

        click(&mut demo, "set-pause-off".to_owned());
        stored_preferences_when(&mut demo, "resumed", |prefs| {
            prefs.notifications.pause == NotificationPause::Off
        });
    }

    /// Where desktop alerts cannot be shown, as on macOS outside an app bundle, none is
    /// posted and Settings says why.
    #[gpui::test]
    fn where_alerts_cannot_show_none_is_posted_or_asked_about(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        set_notification_settings(&mut demo, |s| s.desktop_alerts = Some(true));
        let found = demo_activity(&mut demo, "ARCH-116");
        demo.update(|view| view.desktop_alerts_available = false);
        apply_found(&mut demo, vec![found.clone()]);
        assert!(demo.cx.shown_system_notifications().is_empty());
        demo.press("secondary-,");
        assert!(demo.cx.debug_bounds("desktop-alerts-unavailable").is_some());
        assert!(demo.cx.debug_bounds("set-desktop-alerts-on").is_none());

        demo.update(|view| view.desktop_alerts_available = true);
        apply_found(&mut demo, vec![found]);
        assert_eq!(demo.cx.shown_system_notifications().len(), 1);
    }

    /// The demo workspace never asks about desktop alerts.
    #[gpui::test]
    fn the_demo_never_asks_about_desktop_alerts(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        assert!(!demo.read(|view| view.desktop_alert_prompt));
        assert!(demo.cx.debug_bounds("desktop-alert-prompt").is_none());
    }

    fn wait_for_live_site(demo: &mut DemoWorkspace) {
        demo.run_until("the saved site to load", |view| {
            view.connection
                .as_ref()
                .is_some_and(|c| !c.is_demo && !c.offline)
                && view.busy_label.is_none()
                && view.issues.iter().any(|i| i.key.as_str() == LIVE_ISSUE)
        });
    }

    /// The first time a live site loads, a bar asks about desktop alerts, once: asking leaves
    /// them off, so ignoring it keeps them off. Turn on turns them on.
    #[gpui::test]
    fn the_first_live_load_asks_once_and_turn_on_enables_alerts(cx: &mut TestAppContext) {
        let (mut demo, _jira) = restart_with_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        wait_for_live_site(&mut demo);
        assert!(demo.read(|view| view.desktop_alert_prompt));
        assert!(demo.cx.debug_bounds("desktop-alert-prompt").is_some());
        stored_preferences_when(&mut demo, "asked, so off", |prefs| {
            prefs.notifications.desktop_alerts == Some(false)
        });

        click(&mut demo, "desktop-alert-prompt-turn-on".to_owned());
        assert!(demo.cx.debug_bounds("desktop-alert-prompt").is_none());
        assert!(demo.read(|view| view.notification_settings.desktop_alerts_on()));
        stored_preferences_when(&mut demo, "turned on", |prefs| {
            prefs.notifications.desktop_alerts == Some(true)
        });

        demo.update_in(|view, window, cx| {
            view.leave_site(window, cx);
            view.bootstrap_load(None, window, cx);
        });
        wait_for_live_site(&mut demo);
        demo.cx.run_until_parked();
        assert!(!demo.read(|view| view.desktop_alert_prompt), "asked once");
    }

    /// A live site asks about desktop alerts only where they can be shown, and not while
    /// offline on its cache; neither uses up the one asking.
    #[gpui::test]
    fn a_site_asks_only_online_and_where_alerts_can_show(cx: &mut TestAppContext) {
        let (mut demo, _jira) = restart_with_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        wait_for_live_site(&mut demo);
        let unasked = |view: &mut WorkspaceView| {
            view.desktop_alert_prompt = false;
            view.notification_settings.desktop_alerts = None;
        };
        let ask = |demo: &mut DemoWorkspace| {
            demo.update_in(|view, window, cx| view.ask_about_desktop_alerts(window, cx));
            demo.read(|view| {
                (
                    view.desktop_alert_prompt,
                    view.notification_settings.desktop_alerts,
                )
            })
        };

        demo.update(|view| {
            unasked(view);
            view.desktop_alerts_available = false;
        });
        assert_eq!(ask(&mut demo), (false, None), "alerts cannot show");

        demo.update(|view| {
            view.desktop_alerts_available = true;
            if let Some(connection) = view.connection.as_mut() {
                connection.offline = true;
            }
        });
        assert_eq!(ask(&mut demo), (false, None), "offline");

        demo.update(|view| {
            if let Some(connection) = view.connection.as_mut() {
                connection.offline = false;
            }
        });
        assert_eq!(
            ask(&mut demo),
            (true, Some(false)),
            "online, where alerts show"
        );
    }

    /// Leaving a site withdraws its desktop alerts, so none still shows its issues.
    #[gpui::test]
    fn leaving_a_site_withdraws_its_desktop_alerts(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        set_notification_settings(&mut demo, |s| s.desktop_alerts = Some(true));
        let found = demo_activity(&mut demo, "ARCH-124");
        apply_found(&mut demo, vec![found]);
        assert_eq!(demo.cx.shown_system_notifications().len(), 1);

        demo.update_in(|view, window, cx| view.leave_site(window, cx));
        let dismissed: Vec<String> = demo
            .cx
            .dismissed_system_notifications()
            .iter()
            .map(|tag| tag.to_string())
            .collect();
        assert_eq!(dismissed, vec!["ARCH-124"]);
    }

    /// Closing the bar leaves desktop alerts off, as Not now does.
    #[gpui::test]
    fn closing_the_bar_leaves_desktop_alerts_off(cx: &mut TestAppContext) {
        let (mut demo, _jira) = restart_with_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        wait_for_live_site(&mut demo);
        click(&mut demo, "desktop-alert-prompt-close".to_owned());
        assert!(demo.cx.debug_bounds("desktop-alert-prompt").is_none());
        assert_eq!(
            demo.read(|view| view.notification_settings.desktop_alerts),
            Some(false)
        );
    }

    /// Not now closes the bar and leaves desktop alerts off, and loading the site again does
    /// not ask again.
    #[gpui::test]
    fn not_now_leaves_desktop_alerts_off(cx: &mut TestAppContext) {
        let (mut demo, _jira) = restart_with_saved_site(
            cx,
            Some(live_myself()),
            Arc::new(InMemoryCredentialStore::new()),
        );
        wait_for_live_site(&mut demo);
        click(&mut demo, "desktop-alert-prompt-not-now".to_owned());
        assert!(demo.cx.debug_bounds("desktop-alert-prompt").is_none());
        assert!(!demo.read(|view| view.notification_settings.desktop_alerts_on()));

        demo.update_in(|view, window, cx| {
            view.leave_site(window, cx);
            view.bootstrap_load(None, window, cx);
        });
        wait_for_live_site(&mut demo);
        demo.cx.run_until_parked();
        assert!(!demo.read(|view| view.desktop_alert_prompt));
        let prefs = stored_preferences_when(&mut demo, "off", |_| true);
        assert_eq!(prefs.notifications.desktop_alerts, Some(false));
    }

    /// A rate-limited check waits at least as long as Jira asks, says so in the panel rather
    /// than as an error banner, and the next good check clears it and returns to the interval.
    #[gpui::test]
    fn a_rate_limited_check_waits_and_says_so_in_the_panel(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        demo.update(|view| view.busy_label = Some("Loading tickets…".into()));
        let limited = checked(rate_limited(), Vec::new());
        let delay = demo.update_in(|view, _, cx| view.apply_notification_check(Ok(limited), cx));
        assert!(delay >= Duration::from_secs(600), "{delay:?}");
        demo.read(|view| {
            assert!(view.notification_status.is_some());
            assert_eq!(view.error_banner, None);
            assert!(
                view.busy_label.is_some(),
                "another task's busy state is left alone"
            );
        });
        demo.press("secondary-shift-n");
        assert!(demo.cx.debug_bounds("notifications-status").is_some());

        let done = checked(Ok(NotificationCheck::Skipped), Vec::new());
        let delay = demo.update_in(|view, _, cx| view.apply_notification_check(Ok(done), cx));
        assert_eq!(delay, Duration::from_secs(60));
        assert_eq!(demo.read(|view| view.notification_status.clone()), None);
    }

    /// A check whose task fails is treated as a failed check: said in the panel, never as an
    /// error banner, and the busy state of whatever else is running is left alone.
    #[gpui::test]
    fn a_failed_check_task_backs_off_without_a_banner(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        demo.update(|view| view.busy_label = Some("Loading tickets…".into()));
        let joined = demo.runtime.block_on(demo.runtime.spawn(async {
            panic!("a check task failed");
            #[allow(unreachable_code)]
            checked(Ok(NotificationCheck::Skipped), Vec::new())
        }));
        let delay = demo.update_in(|view, _, cx| view.apply_notification_check(joined, cx));
        assert_eq!(delay, Duration::from_secs(120));
        demo.read(|view| {
            assert!(view.notification_status.is_some());
            assert_eq!(view.error_banner, None);
            assert!(view.busy_label.is_some());
        });
    }

    /// Loading the same site again does not restart the checks, so it cannot cut short a
    /// back-off; a site change starts them afresh.
    #[gpui::test]
    fn reloading_the_site_keeps_the_check_back_off(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        let limited = checked(rate_limited(), Vec::new());
        demo.update_in(|view, _, cx| view.apply_notification_check(Ok(limited), cx));
        let started = demo.read(|view| view.notification_loops_started);
        assert_eq!(started, 1);
        // The report is recorded once the reload's result has been applied.
        demo.update_in(|view, window, cx| view.bootstrap_load(Some("reloaded".into()), window, cx));
        demo.run_until("the site to load again", |view| {
            view.error_banner.as_deref() == Some("reloaded")
        });
        demo.cx.run_until_parked();
        assert_eq!(demo.read(|view| view.notification_loops_started), started);
        assert!(demo.read(|view| view.notification_status.is_some()));

        click(&mut demo, "rail-issues".to_owned());
        demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
        demo.run_until("the checks to start afresh", |view| {
            view.notification_loops_started == started + 1
        });
    }

    /// Checks repeat every interval, picking up changes made since; the interval is a
    /// Settings choice, stored with the preferences.
    #[gpui::test]
    fn checks_repeat_every_interval_and_the_interval_is_a_setting(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_notifications(&mut demo);
        let service = demo.read(|view| view.service.clone());
        demo.runtime
            .block_on(service.mark_all_notifications_read())
            .expect("read elsewhere");
        assert_eq!(unread_keys(&mut demo).len(), 3, "not yet checked again");

        demo.cx.executor().advance_clock(Duration::from_secs(60));
        demo.run_until("the next check", |view| view.unread_notifications() == 0);

        demo.press("secondary-,");
        click(&mut demo, "set-check-interval-120".to_owned());
        stored_preferences_when(&mut demo, "the two-minute interval", |prefs| {
            prefs.notifications.check_interval_secs == 120
        });
    }

    /// The timeline spans its pane, less the pane's padding, and widens with the window (#9).
    #[gpui::test]
    fn the_releases_timeline_fills_its_pane_as_the_window_widens(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        let padding = 32.0;

        let pane = drawn_width(&mut demo, "releases-middle-pane");
        let timeline = drawn_width(&mut demo, "releases-timeline");
        assert!(
            (timeline - (pane - padding)).abs() < 2.0,
            "timeline {timeline} in a {pane} pane"
        );

        demo.cx.simulate_resize(size(px(2400.0), px(900.0)));
        demo.cx.run_until_parked();
        let wider_pane = drawn_width(&mut demo, "releases-middle-pane");
        let wider = drawn_width(&mut demo, "releases-timeline");
        assert!(wider_pane > pane + 500.0, "{pane} -> {wider_pane}");
        assert!(
            (wider - (wider_pane - padding)).abs() < 2.0,
            "timeline {wider} in a {wider_pane} pane"
        );
    }

    #[gpui::test]
    fn enter_on_releases_leaves_the_issue_list_alone(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        demo.update(|view| view.selected_index = Some(1));
        let before = issue_list_state(&mut demo);

        demo.press("enter");

        assert_eq!(
            issue_list_state(&mut demo),
            before,
            "enter on Releases should not open the issue selected in the hidden list"
        );
    }

    /// Selects the hierarchy's first epic, which the loaded tree shows expanded.
    fn select_expanded_epic(demo: &mut DemoWorkspace) -> IssueKey {
        update_and_redraw(demo, |view| {
            let state = &mut view.hierarchy_state;
            if let Some(epic) = state.epics().first().map(|e| e.key.clone()) {
                state.expanded_epics.insert(epic.clone());
                state.selected_node_key = Some(epic);
            }
        });
        demo.read(|view| view.hierarchy_state.selected_node_key.clone())
            .expect("the demo hierarchy has an epic")
    }

    /// Left collapses the selected epic and right expands it again, by key alone.
    fn assert_left_and_right_work_on_the_tree(demo: &mut DemoWorkspace) {
        let epic = select_expanded_epic(demo);
        demo.press("left");
        assert!(
            demo.read(|view| !view.hierarchy_state.expanded_epics.contains(&epic)),
            "left should collapse the selected epic without a click"
        );
        demo.press("right");
        assert!(
            demo.read(|view| view.hierarchy_state.expanded_epics.contains(&epic)),
            "right should expand the selected epic"
        );
    }

    #[gpui::test]
    fn opening_the_hierarchy_from_the_sidebar_focuses_the_tree(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);

        assert!(tree_focused(&mut demo), "the tree should take focus");
        assert_left_and_right_work_on_the_tree(&mut demo);
    }

    #[gpui::test]
    fn opening_the_hierarchy_from_the_row_menu_focuses_the_tree(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        select_second_row(&mut demo);
        demo.press("shift-f10");
        assert!(row_menu_issue(&mut demo).is_some());

        // Items: Open, Open in Hierarchy, Copy link.
        demo.press("down down enter");
        demo.run_until("the hierarchy to load", |view| {
            matches!(view.active_view, ActiveView::Hierarchy(_))
                && view.hierarchy_state.fetched_at.is_some()
                && view.busy_label.is_none()
        });

        assert!(tree_focused(&mut demo), "the tree should take focus");
        assert_left_and_right_work_on_the_tree(&mut demo);
    }

    #[gpui::test]
    fn closing_settings_on_hierarchy_gives_focus_back_to_the_tree(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        demo.press("secondary-,");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);

        demo.press("escape");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert!(tree_focused(&mut demo), "focus should return to the tree");
        assert_left_and_right_work_on_the_tree(&mut demo);
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    }

    #[gpui::test]
    fn settings_takes_focus_so_typing_stays_out_of_the_comment_box(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        type_comment(&mut demo, "Draft");

        demo.press("secondary-,");
        demo.cx.simulate_input("x");
        demo.cx.run_until_parked();

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert_eq!(
            comment_text(&mut demo),
            "Draft",
            "typing with Settings open should not reach the comment box behind it"
        );
        assert!(
            focused(&mut demo, |view| view.settings_url_input.clone()),
            "Settings should focus its first field"
        );

        demo.press("escape");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        assert!(
            workspace_focused(&mut demo),
            "focus should return to the workspace"
        );
        demo.press("secondary-k");
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::QuickLookup);
    }

    #[gpui::test]
    fn settings_opened_over_the_app_menu_takes_focus(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        // Focus-change events carry focus paths only for an active window, as on a desktop.
        demo.cx.update(|window, _| window.activate_window());
        demo.cx.run_until_parked();
        click(&mut demo, "app-menu".to_owned());

        demo.press("secondary-,");

        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
        assert_eq!(open_menu(&mut demo), None, "Settings replaces the menu");
        assert!(
            focused(&mut demo, |view| view.settings_url_input.clone()),
            "Settings should keep focus once the menu has gone"
        );
    }

    #[gpui::test]
    fn the_title_bar_settings_buttons_give_settings_focus(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        for button in ["hdr-settings", "brand-icon"] {
            click(&mut demo, button.to_owned());
            assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
            assert!(
                focused(&mut demo, |view| view.settings_url_input.clone()),
                "{button} should open Settings with focus in its first field"
            );
            demo.press("escape");
            assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
        }
    }

    #[gpui::test]
    fn the_close_tab_shortcut_is_ignored_while_settings_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let open_tabs = |view: &WorkspaceView| {
            (
                view.open_tabs
                    .iter()
                    .map(|t| t.key.clone())
                    .collect::<Vec<_>>(),
                view.active_tab_key.clone(),
            )
        };
        let tabs = demo.read(open_tabs);
        demo.press("secondary-,");

        demo.press("secondary-w");

        assert_eq!(
            demo.read(open_tabs),
            tabs,
            "secondary-w with Settings open should not close the tab behind it"
        );
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
    }

    #[gpui::test]
    fn the_save_shortcut_is_ignored_while_settings_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let _gate = hold_writes(&mut demo);
        type_into_summary(&mut demo, " edited");
        demo.press("secondary-,");

        demo.press("secondary-s");

        assert_eq!(
            writes_sent(&mut demo),
            0,
            "secondary-s with Settings open should not save the edit behind it"
        );
    }

    #[gpui::test]
    fn the_submit_shortcut_is_ignored_in_a_settings_field(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let _gate = hold_writes(&mut demo);
        type_comment(&mut demo, "Not yet");
        demo.press("secondary-,");
        focus_input(&mut demo, |view| view.settings_url_input.clone());

        demo.press("secondary-enter");

        assert_eq!(
            writes_sent(&mut demo),
            0,
            "secondary-enter in Settings should not submit the comment behind it"
        );
    }

    #[gpui::test]
    fn secondary_enter_in_the_comment_box_submits_it_once_without_a_new_line(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let before = shown_comments(&mut demo).len();
        let gate = hold_writes(&mut demo);
        type_comment(&mut demo, "Ship it");

        demo.press("secondary-enter");

        assert_eq!(writes_sent(&mut demo), 1, "the comment is submitted once");
        assert_eq!(
            comment_text(&mut demo),
            "Ship it",
            "secondary-enter should not add a new line"
        );
        gate.add_permits(1);
        demo.run_until("the comment to be posted", comment_posted);
        assert_eq!(shown_comments(&mut demo).len(), before + 1);
    }

    #[gpui::test]
    fn enter_in_the_comment_box_adds_a_new_line_without_submitting(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let _gate = hold_writes(&mut demo);
        type_comment(&mut demo, "First");

        demo.press("enter");
        demo.cx.simulate_input("Second");
        demo.cx.run_until_parked();

        assert_eq!(comment_text(&mut demo), "First\nSecond");
        assert_eq!(writes_sent(&mut demo), 0, "enter should not submit");
    }

    #[gpui::test]
    fn secondary_enter_in_an_empty_comment_box_does_nothing(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let _gate = hold_writes(&mut demo);
        focus_textarea(&mut demo, |view| view.comment_input.clone());

        demo.press("secondary-enter");

        assert_eq!(comment_text(&mut demo), "", "no new line is added");
        assert_eq!(writes_sent(&mut demo), 0, "nothing is submitted");
    }

    /// Presses `secondary-k` and checks quick lookup opens, so the workspace shortcuts work.
    fn assert_shortcuts_work(demo: &mut DemoWorkspace, after: &str) {
        demo.press("secondary-k");
        assert_eq!(
            demo.read(|view| view.overlay),
            ActiveOverlay::QuickLookup,
            "secondary-k should open quick lookup after {after}"
        );
    }

    #[gpui::test]
    fn enter_on_a_hierarchy_row_opens_it_and_keeps_shortcuts_working(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);

        demo.press("enter");
        assert!(
            matches!(
                demo.read(|view| view.active_view.clone()),
                ActiveView::Project { .. }
            ),
            "the issue opens on the issue list"
        );

        assert_shortcuts_work(&mut demo, "enter opened a hierarchy row");
    }

    #[gpui::test]
    fn enter_in_the_tree_filter_opens_the_row_and_keeps_shortcuts_working(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        demo.press("secondary-f");

        demo.press("enter");
        assert!(
            matches!(
                demo.read(|view| view.active_view.clone()),
                ActiveView::Project { .. }
            ),
            "the issue opens on the issue list"
        );

        assert_shortcuts_work(&mut demo, "enter in the tree filter opened a row");
    }

    #[gpui::test]
    fn a_quick_lookup_project_from_hierarchy_keeps_shortcuts_working(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        open_quick_lookup_with_hits(&mut demo);

        click(&mut demo, "ql-proj-PLAT".to_owned());
        assert!(
            matches!(
                demo.read(|view| view.active_view.clone()),
                ActiveView::Project { .. }
            ),
            "the project's issue list is shown"
        );

        assert_shortcuts_work(&mut demo, "quick lookup left Hierarchy for a project");
    }

    #[gpui::test]
    fn using_the_demo_from_settings_on_hierarchy_keeps_shortcuts_working(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_hierarchy_from_the_sidebar(&mut demo);
        demo.press("secondary-,");
        let session = demo.read(|view| view.session_generation);

        demo.cx.dispatch_action(UseDemoWorkspace);
        // The demo reopens its last view, the Hierarchy (#6).
        demo.run_until("the demo workspace to load", |view| {
            view.overlay == ActiveOverlay::None
                && view.session_generation != session
                && view.connection.is_some()
                && matches!(view.active_view, ActiveView::Hierarchy(_))
                && view.busy_label.is_none()
        });

        assert_shortcuts_work(&mut demo, "the demo replaced Hierarchy");
    }

    #[gpui::test]
    fn the_filter_shortcut_is_ignored_while_help_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("f1");

        demo.press("secondary-f");

        assert!(
            !focused(&mut demo, |view| view.local_filter_input.clone()),
            "secondary-f should not move focus behind Help"
        );
        assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Help);
    }

    #[gpui::test]
    fn the_copy_link_shortcut_is_ignored_while_help_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("f1");

        demo.press("secondary-shift-c");

        assert_eq!(
            demo.cx.read_from_clipboard().and_then(|item| item.text()),
            None,
            "secondary-shift-c with Help open should not copy the issue behind it"
        );
    }

    #[gpui::test]
    fn the_sidebar_shortcut_is_ignored_while_help_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let before = demo.read(|view| view.sidebar_collapsed);
        demo.press("f1");

        demo.press("secondary-b");

        assert_eq!(
            demo.read(|view| view.sidebar_collapsed),
            before,
            "secondary-b with Help open should not change the sidebar behind it"
        );
    }

    #[gpui::test]
    fn the_refresh_shortcut_is_ignored_while_help_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("f1");

        demo.press("secondary-r");

        // A sync of the demo finishes well within this, so give one the time to report.
        let synced = |view: &WorkspaceView| {
            view.busy_label
                .as_deref()
                .is_some_and(|b| b.starts_with("Syncing"))
                || view
                    .toast_banner
                    .as_deref()
                    .is_some_and(|t| t.starts_with("Synced"))
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && !demo.read(synced) {
            std::thread::sleep(Duration::from_millis(10));
            demo.cx.run_until_parked();
        }
        assert!(
            !demo.read(synced),
            "secondary-r with Help open should not sync behind it"
        );
    }

    // -------------------------------------------------------------------------
    // Cached, refused and failed reads (issue #18)
    // -------------------------------------------------------------------------

    /// Sets whether the active site may be read from the cache without Jira.
    fn allow_offline_reads(demo: &mut DemoWorkspace, allow: bool) {
        let service = demo.read(|view| view.service.clone());
        demo.runtime
            .block_on(async {
                let mut config = service.connection_snapshot().await.site.cache_config;
                config.allow_offline_reads = allow;
                service.update_cache_config(config).await
            })
            .expect("store the cache settings");
    }

    #[gpui::test]
    fn a_refused_project_list_is_shown_in_the_sidebar_not_left_empty(cx: &mut TestAppContext) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(&demo, LiveSite::default());
        demo.runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/search"))
                .respond_with(ResponseTemplate::new(403))
                .with_priority(1)
                .mount(&server),
        );

        connect_from_settings(&mut demo, &server);

        demo.read(|view| {
            assert!(view.projects.is_empty());
            let error = view.projects_error.clone().unwrap_or_default();
            assert!(
                error.contains("permission") || error.contains("403"),
                "the sidebar says why there are no projects: {error:?}"
            );
        });
        assert!(rendered(&mut demo, "sidebar-projects-error"));
    }

    #[gpui::test]
    fn projects_listed_from_the_cache_say_so(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(!rendered(&mut demo, "sidebar-projects-cached"));
        go_offline(&mut demo);

        demo.update_in(|view, window, cx| view.bootstrap_load(None, window, cx));
        demo.run_until("the cached project list", |view| {
            view.projects_source == Some(DataSource::LocalCache) && view.busy_label.is_none()
        });

        demo.read(|view| assert!(!view.projects.is_empty() && view.projects_error.is_none()));
        assert!(rendered(&mut demo, "sidebar-projects-cached"));
    }

    #[gpui::test]
    fn cached_comments_say_so(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(!rendered(&mut demo, "comments-cached"));
        let key = demo
            .read(|view| view.active_tab_key.clone())
            .expect("an issue is open");
        go_offline(&mut demo);

        let generation = demo.read(|view| view.detail_generation);
        demo.update_in(|view, window, cx| view.open_issue_in_tab(key, None, window, cx));
        demo.run_until("the cached detail", |view| {
            view.detail_generation != generation
                && view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.comments_source == DataSource::LocalCache)
        });

        assert!(rendered(&mut demo, "comments-cached"));
    }

    #[gpui::test]
    fn an_issue_whose_comments_fail_is_shown_with_the_comments_error(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // The site lists the issue but has no comment endpoint, so its comments fail.
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        allow_offline_reads(&mut demo, false);
        let errors = demo.read(|view| view.error_count);

        demo.update_in(|view, window, cx| {
            view.open_issue_in_tab(IssueKey::new(LIVE_ISSUE), None, window, cx)
        });
        demo.run_until("the live issue to load", |view| {
            view.busy_label.is_none()
                && view
                    .active_detail
                    .as_ref()
                    .is_some_and(|d| d.issue.key.as_str() == LIVE_ISSUE)
        });

        demo.read(|view| {
            let detail = view.active_detail.as_ref().expect("detail shown");
            assert!(detail.comments_error.is_some());
            assert_eq!(
                view.error_count, errors,
                "the issue loaded, so no load error is recorded"
            );
        });
        assert!(rendered(&mut demo, "comments-error"));
    }

    #[gpui::test]
    fn a_quick_lookup_refused_offline_clears_old_hits_and_says_why(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_quick_lookup_with_hits(&mut demo);
        demo.press("escape");
        go_offline(&mut demo);
        allow_offline_reads(&mut demo, false);

        demo.press("secondary-k");
        demo.read(|view| {
            assert!(
                view.quick_lookup_hits.is_empty(),
                "hits from an earlier lookup must not show while the new one runs"
            )
        });
        demo.run_until("the refused lookup", |view| {
            view.quick_lookup_error.is_some()
        });

        demo.read(|view| assert!(view.quick_lookup_hits.is_empty()));
        assert!(rendered(&mut demo, "quick-lookup-error"));
    }

    // -------------------------------------------------------------------------
    // Partial reads and lists (issue #20)
    // -------------------------------------------------------------------------

    fn sync_report(truncated: bool) -> rusty_jira_application::SyncReport {
        rusty_jira_application::SyncReport {
            scope: "project:ARCH".into(),
            projects_synced: 0,
            issues_synced: 500,
            comments_synced: 12,
            issues_evicted: 0,
            completed_at: Utc::now(),
            truncated,
        }
    }

    #[test]
    fn a_truncated_sync_says_it_was_partial_and_will_resume() {
        let arch = ProjectKey::new("ARCH");
        let partial = sync_toast(&arch, &sync_report(true));
        assert!(partial.contains("partial"), "{partial}");
        assert!(partial.contains("resume"), "{partial}");
        assert!(!partial.starts_with("Synced"), "{partial}");

        let whole = sync_toast(&arch, &sync_report(false));
        assert!(whole.starts_with("Synced ARCH"), "{whole}");
        assert!(!whole.contains("partial"), "{whole}");
    }

    /// Answers every issue search with one new issue and a token for more, so a reader that
    /// follows tokens stops only at its own bound.
    struct EndlessSearch(std::sync::atomic::AtomicUsize);

    impl wiremock::Respond for EndlessSearch {
        fn respond(&self, _: &wiremock::Request) -> wiremock::ResponseTemplate {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issues": [live_issue_json(&format!("ARCH-{}", 1000 + n), &format!("{}", 70000 + n))],
                "nextPageToken": format!("page-{}", n + 1),
                "isLast": false
            }))
        }
    }

    /// Connects to a live site whose project searches never end.
    fn connect_to_an_endless_project(demo: &mut DemoWorkspace) -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let server = mock_live_site(demo, LiveSite::default());
        connect_from_settings(demo, &server);
        demo.runtime.block_on(async {
            Mock::given(method("POST"))
                .and(path("/rest/api/3/search/jql"))
                .respond_with(EndlessSearch(Default::default()))
                .with_priority(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/ARCH/versions"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
                .mount(&server)
                .await;
        });
        server
    }

    #[gpui::test]
    fn a_hierarchy_cut_off_at_its_bound_says_it_shows_the_first_issues(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let _server = connect_to_an_endless_project(&mut demo);
        assert!(!rendered(&mut demo, "hierarchy-incomplete"));

        demo.update_in(|view, window, cx| {
            view.open_hierarchy(ProjectKey::new("ARCH"), None, window, cx)
        });
        demo.run_until("the hierarchy to load", |view| {
            view.busy_label.is_none() && !view.hierarchy_state.issues().is_empty()
        });

        demo.read(|view| assert!(view.hierarchy_state.incomplete));
        assert!(rendered(&mut demo, "hierarchy-incomplete"));
    }

    #[gpui::test]
    fn releases_cut_off_at_their_bound_say_they_show_the_first_issues(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let _server = connect_to_an_endless_project(&mut demo);

        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("ARCH"), window, cx));
        demo.run_until("the releases to load", |view| {
            view.busy_label.is_none() && !view.releases_state.project_issues.is_empty()
        });

        demo.read(|view| assert!(view.releases_state.incomplete));
        assert!(rendered(&mut demo, "releases-incomplete"));
    }

    #[gpui::test]
    fn a_complete_demo_hierarchy_does_not_say_it_is_cut_off(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.open_hierarchy(ProjectKey::new("ARCH"), None, window, cx)
        });
        wait_for_hierarchy(&mut demo, "ARCH");
        demo.read(|view| assert!(!view.hierarchy_state.incomplete));
        assert!(!rendered(&mut demo, "hierarchy-incomplete"));
    }

    #[gpui::test]
    fn the_issue_detail_says_when_comments_or_history_are_incomplete(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(!rendered(&mut demo, "comments-incomplete"));
        update_and_redraw(&mut demo, |view| view.activity_tab = ActivityTab::History);
        assert!(
            !rendered(&mut demo, "history-incomplete"),
            "the demo's history is complete"
        );

        update_and_redraw(&mut demo, |view| {
            if let Some(detail) = view.active_detail.as_mut() {
                detail.history_complete = false;
                detail.comments_complete = false;
            }
        });
        assert!(rendered(&mut demo, "history-incomplete"));
        update_and_redraw(&mut demo, |view| view.activity_tab = ActivityTab::Comments);
        assert!(rendered(&mut demo, "comments-incomplete"));
    }

    /// Opens the assignee picker on the issue shown and waits for its first results.
    fn open_assignee_picker(demo: &mut DemoWorkspace) {
        demo.update_in(|view, window, cx| view.open_assignee_picker(window, cx));
        demo.run_until("the first assignees", |view| {
            !view.assignee_results.is_empty()
        });
    }

    #[gpui::test]
    fn the_assignee_picker_searches_with_the_typed_text(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_assignee_picker(&mut demo);
        let everyone = demo.read(|view| view.assignee_results.len());
        assert!(everyone > 1);

        focus_input(&mut demo, |view| view.assignee_query_input.clone());
        demo.cx.simulate_input("mei");
        demo.cx.run_until_parked();

        demo.run_until("the narrowed assignees", |view| {
            view.assignee_results.len() < everyone
        });
        demo.read(|view| {
            assert!(
                view.assignee_results
                    .iter()
                    .all(|u| u.display_name.to_lowercase().contains("mei")),
                "{:?}",
                view.assignee_results
            );
            assert!(view.assignee_error.is_none());
        });
    }

    #[gpui::test]
    fn a_superseded_assignee_search_is_dropped(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        open_assignee_picker(&mut demo);

        // A slow (debounced) search for everyone, then an immediate one for Mei: the first
        // would land last and list everyone again unless it is dropped.
        demo.update_in(|view, window, cx| {
            view.search_assignees(String::new(), true, window, cx);
            view.search_assignees("mei".into(), false, window, cx);
        });
        let started = Instant::now();
        while started.elapsed() < SEARCH_DELAY * 3 {
            demo.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        demo.read(|view| {
            assert_eq!(
                view.assignee_results
                    .iter()
                    .map(|u| u.display_name.as_str())
                    .collect::<Vec<_>>(),
                vec!["Mei Lin"]
            )
        });
    }

    #[gpui::test]
    fn going_offline_reloads_the_list_without_the_online_page_token(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update(|view| view.next_page_token = Some("jira-token".into()));
        let generation = demo.read(|view| view.list_generation);

        demo.update_in(|view, window, cx| view.set_network_offline(true, window, cx));
        demo.read(|view| {
            assert!(
                view.next_page_token.is_none(),
                "a Jira token must not be sent to the cache"
            )
        });
        demo.run_until("the list to reload offline", |view| {
            view.connection.as_ref().is_some_and(|c| c.offline)
                && view.list_generation != generation
                && view.busy_label.is_none()
        });

        demo.read(|view| {
            assert_eq!(view.issues_source, DataSource::LocalCache);
            assert!(!view.issues.is_empty());
        });
    }

    #[gpui::test]
    fn recent_lists_the_cached_issues_and_says_they_are_cached(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        assert!(
            !rendered(&mut demo, "list-source-note"),
            "the project list was just read"
        );
        let viewed = demo
            .read(|view| view.active_tab_key.clone())
            .expect("start-up opens an issue, which is recorded as viewed");
        let generation = demo.read(|view| view.list_generation);

        click(&mut demo, "nav-recent".to_owned());
        demo.run_until("Recent to list the viewed issues", |view| {
            view.list_generation != generation
                && view.busy_label.is_none()
                && view.issues.iter().any(|i| i.key == viewed)
        });

        assert_eq!(demo.read(|view| view.issues_source), DataSource::LocalCache);
        assert!(rendered(&mut demo, "list-source-note"));
    }

    #[gpui::test]
    fn opening_recent_does_not_load_each_issue_or_mark_it_viewed(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let service = demo.read(|view| view.service.clone());
        let recents = |demo: &mut DemoWorkspace| {
            demo.runtime
                .block_on(service.list_recent_issues(50))
                .expect("recents")
        };
        let before = recents(&mut demo);
        assert!(!before.is_empty(), "start-up opens an issue");
        let generation = demo.read(|view| view.list_generation);

        click(&mut demo, "nav-recent".to_owned());
        demo.run_until("Recent to be listed", |view| {
            view.list_generation != generation
                && view.busy_label.is_none()
                && !view.issues.is_empty()
        });

        assert_eq!(
            recents(&mut demo),
            before,
            "listing Recent reads no issue's details, so none is recorded as viewed again"
        );
    }

    /// Takes the workspace offline with the Settings switch's method and waits for it to show.
    fn switch_offline(demo: &mut DemoWorkspace) {
        demo.update_in(|view, window, cx| view.set_network_offline(true, window, cx));
        demo.run_until("the workspace to show it is offline", |view| {
            view.connection.as_ref().is_some_and(|c| c.offline) && view.busy_label.is_none()
        });
    }

    #[gpui::test]
    fn offline_the_write_controls_are_disabled_with_a_reason_and_text_is_kept(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // Edits and a comment begun online.
        click(&mut demo, "summary-heading".to_owned());
        demo.cx.simulate_input(" edited");
        click(&mut demo, "edit-labels-btn".to_owned());
        demo.cx.simulate_input(", offline-label");
        click(&mut demo, "toggle-desc-edit".to_owned());
        demo.cx.simulate_input("Offline note");
        focus_textarea(&mut demo, |view| view.comment_input.clone());
        demo.cx.simulate_input("Typed before going offline");
        demo.cx.run_until_parked();
        let texts = |demo: &mut DemoWorkspace| {
            (
                input_text(demo, |view| view.summary_input.clone()),
                input_text(demo, |view| view.labels_input.clone()),
                description_text(demo),
                comment_text(demo),
            )
        };
        let typed = texts(&mut demo);

        switch_offline(&mut demo);
        let sent = writes_sent(&mut demo);

        assert!(
            rendered(&mut demo, "offline-writes-note"),
            "the inspector says in words why changes cannot be made"
        );
        assert!(OFFLINE_WRITES_REASON.contains("offline"));
        for control in [
            "save-summary-inline-offline",
            "save-labels-btn-offline",
            "save-desc-btn-offline",
            "comment-offline",
            "card-status-offline",
            "card-priority-offline",
            "card-assignee-offline",
        ] {
            assert!(rendered(&mut demo, control), "{control} is shown disabled");
            click(&mut demo, control.to_owned());
        }
        assert_eq!(writes_sent(&mut demo), sent, "nothing is sent offline");
        assert_eq!(texts(&mut demo), typed, "what was typed is kept");
        demo.read(|view| {
            assert!(view.editing_summary && view.editing_labels && view.editing_description);
            assert_eq!(view.open_dropdown, ActiveDropdown::None);
        });

        // With the editors closed, starting an edit is disabled too.
        update_and_redraw(&mut demo, |view| {
            view.editing_summary = false;
            view.editing_labels = false;
            view.editing_description = false;
        });
        for control in [
            "summary-heading-offline",
            "edit-labels-offline",
            "toggle-desc-edit-offline",
        ] {
            assert!(rendered(&mut demo, control), "{control} is shown disabled");
            click(&mut demo, control.to_owned());
        }
        demo.read(|view| {
            assert!(!view.editing_summary && !view.editing_labels && !view.editing_description);
        });
    }

    // -------------------------------------------------------------------------
    // Late results of settings and saved views, and a failed switch to the demo (issue #48)
    // -------------------------------------------------------------------------

    /// Runs `start`, then leaves the site in the same update, as a site switch that finishes
    /// before `start`'s result arrives. Waits for that result to be dropped, or to be applied
    /// as `applied` shows, and fails unless it was dropped.
    fn start_then_leave_site(
        demo: &mut DemoWorkspace,
        start: impl FnOnce(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>),
        applied: impl Fn(&WorkspaceView) -> bool,
    ) {
        let dropped = demo.read(|view| view.stale_writes_dropped);
        demo.update_in(|view, window, cx| {
            start(view, window, cx);
            view.leave_site(window, cx);
        });
        demo.run_until("the late result to arrive", move |view| {
            view.stale_writes_dropped > dropped || applied(view)
        });
        assert_eq!(
            demo.read(|view| view.stale_writes_dropped),
            dropped + 1,
            "the result for the site left was applied"
        );
    }

    #[gpui::test]
    fn a_view_saved_before_a_site_switch_is_not_shown_after_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.save_view_name_input
                .update(cx, |s, cx| s.set_value("Saved on the old site", window, cx));
            view.jql_input
                .update(cx, |s, cx| s.set_value("project = ARCH", window, cx));
        });

        start_then_leave_site(
            &mut demo,
            |view, window, cx| view.save_view_from_inputs(window, cx),
            |view| view.toast_banner.as_deref() == Some("Saved search view."),
        );

        demo.read(|view| {
            assert!(
                view.saved_views.is_empty(),
                "the old site's views are listed"
            );
            assert_ne!(view.toast_banner.as_deref(), Some("Saved search view."));
        });
    }

    #[gpui::test]
    fn a_cache_policy_chosen_before_a_site_switch_is_not_shown_after_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        start_then_leave_site(
            &mut demo,
            |view, window, cx| {
                view.choose_cache_policy(CachePolicy::FullSelectedProjects, window, cx)
            },
            |view| view.coverage.is_some(),
        );

        demo.read(|view| {
            assert!(view.coverage.is_none(), "the old site's coverage is shown");
            assert!(
                !view
                    .toast_banner
                    .as_deref()
                    .is_some_and(|t| t.starts_with("Cache policy")),
                "{:?}",
                view.toast_banner
            );
        });
    }

    #[gpui::test]
    fn going_offline_before_a_site_switch_is_not_shown_after_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        start_then_leave_site(
            &mut demo,
            |view, window, cx| view.set_network_offline(true, window, cx),
            |view| view.connection.as_ref().is_some_and(|c| c.offline),
        );

        assert!(
            demo.read(|view| view.connection.as_ref().is_some_and(|c| !c.offline)),
            "the old site's offline snapshot was applied"
        );
    }

    #[gpui::test]
    fn a_failed_switch_to_the_demo_is_reported_and_leaves_nothing_of_the_site(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));
        assert!(!non_demo_state(&mut demo).is_empty());

        demo.update(|view| view.demo_seed_fails = true);
        demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
        wait_for_demo_loaded(&mut demo);

        assert_eq!(non_demo_state(&mut demo), Vec::<String>::new());
        let error = demo
            .read(|view| view.error_banner.clone())
            .unwrap_or_default();
        assert!(error.contains("demo workspace"), "{error}");
    }

    // -------------------------------------------------------------------------
    // Saves shown only once the service confirms them (issue #28)
    // -------------------------------------------------------------------------

    /// Runs GPUI tasks until a save started by `start` has reported back, by error or by toast.
    fn start_failing_save(
        demo: &mut DemoWorkspace,
        start: impl FnOnce(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>),
    ) {
        demo.update(|view| {
            view.local_saves_fail = true;
            view.error_banner = None;
            view.toast_banner = None;
        });
        demo.update_in(start);
        demo.run_until("the save to report back", |view| {
            view.error_banner.is_some() || view.toast_banner.is_some()
        });
    }

    #[gpui::test]
    fn a_cache_policy_that_cannot_be_saved_is_reported_and_the_control_reverts(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let (shown, picked) =
            demo.read(|view| (view.settings_cache_policy, view.picked_cache_policy));
        let tenant = demo
            .read(|view| view.connection.as_ref().map(|c| c.site.tenant_key()))
            .expect("the demo is connected");
        assert_ne!(shown, CachePolicy::FullSelectedProjects);

        start_failing_save(&mut demo, |view, window, cx| {
            view.choose_cache_policy(CachePolicy::FullSelectedProjects, window, cx)
        });

        demo.read(|view| {
            let error = view.error_banner.as_deref().unwrap_or_default();
            assert!(error.contains("cache policy"), "{error:?}");
            assert_eq!(
                view.toast_banner, None,
                "the failed save was shown as saved"
            );
            assert_eq!(
                view.settings_cache_policy, shown,
                "the control kept the failed pick"
            );
            assert_eq!(
                view.picked_cache_policy, picked,
                "the failed pick would be used for the next connection"
            );
        });
        assert_eq!(stored_policy(&demo, &tenant), Some(shown));
    }

    #[gpui::test]
    fn a_cache_policy_is_shown_and_picked_once_it_has_been_saved(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let tenant = demo
            .read(|view| view.connection.as_ref().map(|c| c.site.tenant_key()))
            .expect("the demo is connected");
        let target = CachePolicy::FullSelectedProjects;
        assert_ne!(demo.read(|view| view.settings_cache_policy), target);

        demo.update_in(|view, window, cx| view.choose_cache_policy(target, window, cx));
        demo.run_until("the policy to be saved", |view| {
            view.error_banner.is_some() || view.toast_banner.is_some()
        });

        demo.read(|view| {
            assert_eq!(view.error_banner, None);
            assert_eq!(
                view.settings_cache_policy, target,
                "Settings shows the old policy"
            );
            assert_eq!(view.picked_cache_policy, Some(target));
        });
        assert_eq!(stored_policy(&demo, &tenant), Some(target));
    }

    #[gpui::test]
    fn a_view_that_cannot_be_saved_is_not_listed_and_keeps_what_was_typed(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.save_view_name_input
                .update(cx, |s, cx| s.set_value("Not saved", window, cx));
            view.jql_input
                .update(cx, |s, cx| s.set_value("project = ARCH", window, cx));
        });
        let listed = demo.read(|view| view.saved_views.clone());

        start_failing_save(&mut demo, |view, window, cx| {
            view.save_view_from_inputs(window, cx)
        });

        let typed = demo.cx.update(|_, cx| {
            demo.view
                .read(cx)
                .save_view_name_input
                .read(cx)
                .value()
                .to_string()
        });
        demo.read(|view| {
            let error = view.error_banner.as_deref().unwrap_or_default();
            assert!(error.contains("view could not be saved"), "{error:?}");
            assert_eq!(
                view.toast_banner, None,
                "the failed save was shown as saved"
            );
            assert_eq!(view.saved_views, listed, "the sidebar changed");
        });
        assert_eq!(typed, "Not saved", "the name typed was cleared");
    }

    // -------------------------------------------------------------------------
    // Full resync and evicted issues and projects (issue #22)
    // -------------------------------------------------------------------------

    /// Makes `server` answer its issue searches with no issues, as when Jira no longer has them.
    fn list_no_issues(demo: &DemoWorkspace, server: &wiremock::MockServer) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        demo.runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/rest/api/3/search/jql"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "issues": [], "isLast": true })),
                )
                .with_priority(1)
                .mount(server),
        );
    }

    #[gpui::test]
    fn full_resync_closes_removed_issues_but_keeps_one_with_unsaved_text(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE, LIVE_OTHER_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        let (kept, closed) = (IssueKey::new(LIVE_ISSUE), IssueKey::new(LIVE_OTHER_ISSUE));
        open_tab_and_wait(&mut demo, &closed);
        open_tab_and_wait(&mut demo, &kept);
        type_comment(&mut demo, "Unsent note");
        list_no_issues(&demo, &server);

        demo.update_in(|view, window, cx| view.full_resync(window, cx));
        demo.run_until("the resync to remove the issues", |view| {
            view.busy_label.is_none() && view.open_tabs.iter().all(|t| t.key != closed)
        });

        demo.read(|view| {
            let tab = view.open_tabs.iter().find(|t| t.key == kept);
            assert!(
                tab.is_some_and(|t| t.unavailable),
                "the tab with unsaved text stays, marked as no longer available"
            );
            assert_eq!(view.active_tab_key.as_ref(), Some(&kept));
            let toast = view.toast_banner.clone().unwrap_or_default();
            assert!(toast.contains(LIVE_OTHER_ISSUE), "{toast}");
            assert!(toast.contains(LIVE_ISSUE), "{toast}");
        });
        assert_eq!(comment_text(&mut demo), "Unsent note");
        assert!(rendered(&mut demo, "issue-unavailable"));

        let writes = demo.read(|view| view.writes_sent);
        demo.update_in(|view, window, cx| view.submit_comment(window, cx));
        assert_eq!(
            demo.read(|view| view.writes_sent),
            writes,
            "nothing is sent for an issue Jira no longer has"
        );
        assert_eq!(comment_text(&mut demo), "Unsent note");
    }

    #[gpui::test]
    fn full_resync_of_a_project_removed_from_jira_moves_off_it(cx: &mut TestAppContext) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        assert_eq!(
            demo.read(|view| view.active_project_key()),
            Some(ProjectKey::new("ARCH"))
        );
        // Jira now lists only another project, and none of ARCH's issues.
        demo.runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/search"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "values": [{ "id": "10002", "key": "OPS", "name": "Operations" }],
                    "isLast": true
                })))
                .with_priority(1)
                .mount(&server),
        );
        list_no_issues(&demo, &server);

        demo.update_in(|view, window, cx| view.full_resync(window, cx));
        demo.run_until("the workspace to move off the removed project", |view| {
            view.busy_label.is_none()
                && view.active_view
                    == ActiveView::Project {
                        key: ProjectKey::new("OPS"),
                        preset: ProjectPreset::All,
                    }
        });

        demo.read(|view| {
            assert_eq!(
                view.projects
                    .iter()
                    .map(|p| p.key.as_str())
                    .collect::<Vec<_>>(),
                vec!["OPS"]
            );
            assert!(
                view.open_tabs.iter().all(|t| t.key.as_str() != LIVE_ISSUE),
                "the removed project's issue, with nothing unsaved, is closed"
            );
            let toast = view.toast_banner.clone().unwrap_or_default();
            assert!(toast.contains("ARCH"), "{toast}");
        });
    }

    #[gpui::test]
    fn secondary_shift_r_runs_a_full_resync_of_the_active_project(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        // Holding the one Tokio worker keeps the resync in flight, so its label can be read.
        let release = hold_tokio_worker(&demo);

        demo.press("secondary-shift-r");
        let busy = demo.read(|view| view.busy_label.clone());
        let _ = release.send(());

        assert_eq!(busy.as_deref(), Some("Full resync of ARCH…"));
        demo.run_until("the resync to finish", |view| {
            view.busy_label.is_none()
                && view
                    .toast_banner
                    .as_deref()
                    .is_some_and(|t| t.starts_with("Synced ARCH"))
        });
    }

    #[gpui::test]
    fn full_resync_away_from_a_project_view_does_not_report_a_project_removed(
        cx: &mut TestAppContext,
    ) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(&demo, LiveSite::default());
        // The site lists no projects at all.
        demo.runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/search"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "values": [], "isLast": true })),
                )
                .with_priority(1)
                .mount(&server),
        );
        connect_from_settings(&mut demo, &server);
        assert_eq!(
            demo.read(|view| view.active_view.clone()),
            ActiveView::MyWork
        );

        demo.update_in(|view, window, cx| view.full_resync(window, cx));
        demo.run_until("the resync to finish", |view| view.busy_label.is_none());

        demo.read(|view| {
            assert_eq!(view.active_view, ActiveView::MyWork);
            let toast = view.toast_banner.clone().unwrap_or_default();
            assert!(!toast.contains("no longer available"), "{toast}");
        });
    }

    #[gpui::test]
    fn with_no_project_listed_sync_says_so_and_asks_jira_nothing(cx: &mut TestAppContext) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(&demo, LiveSite::default());
        // The site lists no projects at all.
        demo.runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/rest/api/3/project/search"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "values": [], "isLast": true })),
                )
                .with_priority(1)
                .mount(&server),
        );
        connect_from_settings(&mut demo, &server);
        assert_eq!(demo.read(|view| view.active_project_key()), None);
        let requests = |demo: &DemoWorkspace, wanted: (&str, &str)| {
            demo.runtime
                .block_on(server.received_requests())
                .unwrap_or_default()
                .iter()
                .filter(|r| r.method.as_str() == wanted.0 && r.url.path() == wanted.1)
                .count()
        };
        let searches = ("POST", "/rest/api/3/search/jql");
        let listings = ("GET", "/rest/api/3/project/search");
        let (searched, listed) = (requests(&demo, searches), requests(&demo, listings));

        for full in [false, true] {
            demo.update(|view| view.toast_banner = None);
            demo.update_in(|view, window, cx| view.run_sync(full, window, cx));
            demo.run_until("the sync to end", |view| view.busy_label.is_none());

            let toast = demo.read(|view| view.toast_banner.clone().unwrap_or_default());
            assert!(toast.contains("No project is selected"), "{toast}");
        }
        assert_eq!(
            requests(&demo, searches),
            searched,
            "Jira was asked to sync a project"
        );
        assert_eq!(
            requests(&demo, listings),
            listed + 1,
            "a full resync still lists the projects again"
        );
    }

    #[gpui::test]
    fn before_the_workspace_loads_no_project_site_or_connection_is_claimed(
        cx: &mut TestAppContext,
    ) {
        let runtime = DemoWorkspace::runtime(cx);
        let storage = SqliteStorage::open_in_memory().expect("in-memory storage");
        let service = Arc::new(
            runtime
                .block_on(WorkspaceService::bootstrap(
                    storage,
                    Arc::new(InMemoryCredentialStore::new()),
                ))
                .expect("bootstrap demo workspace"),
        );
        // Holding the one Tokio worker keeps the start-up load from delivering.
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        runtime.spawn(async move {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        });
        started_rx
            .recv_timeout(DemoWorkspace::WAIT_LIMIT)
            .expect("tokio worker held");

        let (view, vcx) = open_view(cx, service, runtime.handle().clone());
        let (projects, key, identity, label) = vcx.update(|_, cx| {
            let view = view.read(cx);
            (
                view.projects.len(),
                view.active_project_key(),
                view.title_bar_identity(),
                view.connection_label(),
            )
        });
        drop(release_tx);

        assert_eq!(projects, 0, "the projects are not listed yet");
        assert_eq!(key, None);
        assert_eq!(
            identity,
            TitleBarIdentity {
                site: "Rusty Jira".into(),
                host: "Loading workspace…".into(),
                user: None,
            }
        );
        assert_eq!(label, "Loading…", "nothing is connected yet");
    }

    #[gpui::test]
    fn returning_to_an_unavailable_tab_shows_its_kept_text_without_reading_jira(
        cx: &mut TestAppContext,
    ) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE, LIVE_OTHER_ISSUE],
                ..Default::default()
            },
        );
        connect_from_settings(&mut demo, &server);
        let (gone, other) = (IssueKey::new(LIVE_ISSUE), IssueKey::new(LIVE_OTHER_ISSUE));
        open_tab_and_wait(&mut demo, &other);
        open_tab_and_wait(&mut demo, &gone);
        type_comment(&mut demo, "Unsent note");
        // Jira no longer has LIVE_ISSUE: searches leave it out and reading it fails.
        demo.runtime.block_on(async {
            Mock::given(method("POST"))
                .and(path("/rest/api/3/search/jql"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "issues": [live_issue_json(LIVE_OTHER_ISSUE, "50002")],
                    "isLast": true
                })))
                .with_priority(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/rest/api/3/issue/{LIVE_ISSUE}")))
                .respond_with(ResponseTemplate::new(404))
                .with_priority(1)
                .mount(&server)
                .await;
        });
        demo.update_in(|view, window, cx| view.full_resync(window, cx));
        demo.run_until("the resync to mark the tab", |view| {
            view.busy_label.is_none()
                && view
                    .open_tabs
                    .iter()
                    .any(|t| t.key == IssueKey::new(LIVE_ISSUE) && t.unavailable)
        });

        open_tab_and_wait(&mut demo, &other);
        let reads = requests_naming(&demo, &server, LIVE_ISSUE);
        let target = gone.clone();
        demo.update_in(|view, window, cx| view.open_issue_in_tab(target, None, window, cx));
        demo.cx.run_until_parked();

        demo.read(|view| {
            assert_eq!(view.active_tab_key.as_ref(), Some(&gone));
            assert!(
                view.active_detail
                    .as_ref()
                    .is_none_or(|d| d.issue.key == gone),
                "the inspector must not show (and send for) another issue under this tab"
            );
        });
        assert_eq!(
            requests_naming(&demo, &server, LIVE_ISSUE),
            reads,
            "an issue Jira no longer has is not read again"
        );
        assert!(rendered(&mut demo, "issue-unavailable"));
        assert!(rendered(&mut demo, "unavailable-draft"));
        demo.update_in(|view, _, cx| view.copy_unavailable_draft(cx));
        let copied = demo
            .cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        assert!(copied.contains("Unsent note"), "{copied}");

        let writes = demo.read(|view| view.writes_sent);
        demo.update_in(|view, window, cx| view.submit_comment(window, cx));
        assert_eq!(demo.read(|view| view.writes_sent), writes);
    }

    #[gpui::test]
    fn the_full_resync_shortcut_is_ignored_while_help_is_open(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.press("f1");
        let release = hold_tokio_worker(&demo);

        demo.press("secondary-shift-r");
        let busy = demo.read(|view| view.busy_label.clone());
        let _ = release.send(());

        assert_eq!(busy, None, "no resync runs behind Help");
    }

    #[gpui::test]
    fn shortcuts_work_after_the_assignee_picker_closes(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        open_assignee_picker(&mut demo);
        demo.press("escape");
        assert_shortcuts_work(&mut demo, "closing the assignee picker with Escape");

        open_assignee_picker(&mut demo);
        let person = demo.read(|view| view.assignee_results[0].account_id.clone());
        click(&mut demo, format!("assign-drop-{person}"));
        assert_shortcuts_work(&mut demo, "assigning from the picker");
    }

    // -------------------------------------------------------------------------
    // Late and carried-over Releases and Hierarchy screens (issue #26)
    // -------------------------------------------------------------------------

    /// Opens a project screen with `open` for ARCH and holds its finished load, then opens it
    /// for PLAT and waits until `loaded` says PLAT's has been applied. ARCH's result then
    /// arrives last; waits until it has been dropped, or applied as `applied` shows.
    fn arch_load_arrives_after_plats(
        demo: &mut DemoWorkspace,
        open: fn(&mut WorkspaceView, ProjectKey, &mut Window, &mut Context<WorkspaceView>),
        loaded: impl Fn(&WorkspaceView) -> bool,
        applied: impl Fn(&WorkspaceView) -> bool,
    ) {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let held = gate.clone();
        demo.update(|view| view.project_screen_gate = Some((ProjectKey::new("ARCH"), held)));
        demo.update_in(|view, window, cx| open(view, ProjectKey::new("ARCH"), window, cx));
        demo.run_until("ARCH's load to finish", |view| {
            view.project_screen_results_held == 1
        });

        demo.update_in(|view, window, cx| open(view, ProjectKey::new("PLAT"), window, cx));
        demo.run_until("PLAT's load to be applied", loaded);
        let dropped = demo.read(|view| view.stale_reads_dropped);
        gate.add_permits(1);
        demo.run_until("ARCH's late result", move |view| {
            view.stale_reads_dropped > dropped || applied(view)
        });
    }

    #[gpui::test]
    fn a_slower_hierarchy_load_of_the_previous_project_is_not_shown(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let arch = ProjectKey::new("ARCH");
        let plat = ProjectKey::new("PLAT");

        arch_load_arrives_after_plats(
            &mut demo,
            |view, key, window, cx| view.open_hierarchy(key, None, window, cx),
            |view| {
                view.active_view == ActiveView::Hierarchy(ProjectKey::new("PLAT"))
                    && view.hierarchy_state.fetched_at.is_some()
                    && view.busy_label.is_none()
            },
            |view| {
                view.hierarchy_state
                    .issues()
                    .iter()
                    .any(|i| i.project_key == arch)
            },
        );

        demo.read(|view| {
            let state = &view.hierarchy_state;
            assert_eq!(view.active_view, ActiveView::Hierarchy(plat.clone()));
            assert_eq!(state.project_key.as_ref(), Some(&plat));
            assert!(!state.issues().is_empty(), "PLAT's hierarchy is shown");
            assert!(
                state.issues().iter().all(|i| i.project_key == plat),
                "the previous project's hierarchy replaced PLAT's"
            );
            assert_eq!(view.busy_label, None);
            assert_eq!(view.error_banner, None);
        });
    }

    #[gpui::test]
    fn a_slower_releases_load_of_the_previous_project_is_not_shown(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let arch = ProjectKey::new("ARCH");
        let plat = ProjectKey::new("PLAT");

        arch_load_arrives_after_plats(
            &mut demo,
            |view, key, window, cx| view.open_releases(key, window, cx),
            |view| {
                view.active_view == ActiveView::Releases(ProjectKey::new("PLAT"))
                    && view.releases_state.fetched_at.is_some()
                    && view.busy_label.is_none()
            },
            |view| {
                let state = &view.releases_state;
                state.versions.iter().any(|v| v.project_key == arch)
                    || state.project_issues.iter().any(|i| i.project_key == arch)
            },
        );

        demo.read(|view| {
            let state = &view.releases_state;
            assert_eq!(view.active_view, ActiveView::Releases(plat.clone()));
            assert_eq!(state.project_key.as_ref(), Some(&plat));
            assert!(!state.versions.is_empty(), "PLAT's releases are shown");
            assert!(
                state.versions.iter().all(|v| v.project_key == plat)
                    && state.project_issues.iter().all(|i| i.project_key == plat),
                "the previous project's releases replaced PLAT's"
            );
            assert_eq!(view.busy_label, None);
            assert_eq!(view.error_banner, None);
        });
    }

    #[gpui::test]
    fn project_screen_reads_record_their_in_flight_task(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let release = hold_tokio_worker(&demo);
        let view = demo.view.clone();
        let (earlier, latest) = demo.cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.open_releases(ProjectKey::new("ARCH"), window, cx);
                view.open_hierarchy(ProjectKey::new("ARCH"), None, window, cx);
                let earlier = (view.releases_task.clone(), view.hierarchy_task.clone());
                view.open_releases(ProjectKey::new("PLAT"), window, cx);
                view.open_hierarchy(ProjectKey::new("PLAT"), None, window, cx);
                (
                    earlier,
                    (view.releases_task.clone(), view.hierarchy_task.clone()),
                )
            })
        });
        release.send(()).expect("release tokio worker");

        for (kind, earlier, latest) in [
            ("releases", earlier.0, latest.0),
            ("hierarchy", earlier.1, latest.1),
        ] {
            let earlier = earlier.unwrap_or_else(|| panic!("{kind} read recorded"));
            let latest = latest.unwrap_or_else(|| panic!("{kind} read recorded"));
            assert_ne!(
                earlier.id(),
                latest.id(),
                "{kind} slot holds the newest read"
            );
            demo.run_until("both reads to finish", |_| {
                earlier.is_finished() && latest.is_finished()
            });
        }
    }

    /// An issue of a mock live site's project hierarchy.
    fn hierarchy_issue_json(
        key: &str,
        id: &str,
        project: &str,
        issue_type: &str,
        parent: Option<&str>,
    ) -> serde_json::Value {
        let mut issue = serde_json::json!({
            "id": id,
            "key": key,
            "fields": {
                "summary": format!("Live ticket {key}"),
                "project": { "id": format!("1{id}"), "key": project },
                "status": { "id": "1", "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "id": "10", "name": issue_type, "subtask": false },
                "labels": []
            }
        });
        if let Some(parent) = parent {
            issue["fields"]["parent"] = serde_json::json!({ "key": parent });
        }
        issue
    }

    /// Connects to a live site with projects ALPHA and BETA, each an epic with a story under it.
    fn connect_to_two_projects_with_epics(demo: &mut DemoWorkspace) -> wiremock::MockServer {
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, ResponseTemplate};
        let server = mock_live_site(demo, LiveSite::default());
        connect_from_settings(demo, &server);
        demo.runtime.block_on(async {
            for (project, first_id) in [("ALPHA", 61001), ("BETA", 62001)] {
                let issues = serde_json::json!({
                    "issues": [
                        hierarchy_issue_json(
                            &format!("{project}-1"),
                            &format!("{first_id}"),
                            project,
                            "Epic",
                            None,
                        ),
                        hierarchy_issue_json(
                            &format!("{project}-2"),
                            &format!("{}", first_id + 1),
                            project,
                            "Story",
                            Some(&format!("{project}-1")),
                        ),
                    ],
                    "isLast": true
                });
                Mock::given(method("POST"))
                    .and(path("/rest/api/3/search/jql"))
                    .and(body_string_contains(project))
                    .respond_with(ResponseTemplate::new(200).set_body_json(issues))
                    .with_priority(1)
                    .mount(&server)
                    .await;
            }
        });
        server
    }

    #[gpui::test]
    fn revealing_an_issue_whose_parent_is_in_another_project_names_that_parent(
        cx: &mut TestAppContext,
    ) {
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, ResponseTemplate};
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(&demo, LiveSite::default());
        connect_from_settings(&mut demo, &server);
        demo.runtime.block_on(async {
            // ALPHA-3's parent, PLAT-5, is in a project whose issues the hierarchy does not load.
            let issues = serde_json::json!({
                "issues": [
                    hierarchy_issue_json("ALPHA-1", "61001", "ALPHA", "Epic", None),
                    hierarchy_issue_json("ALPHA-2", "61002", "ALPHA", "Story", Some("ALPHA-1")),
                    hierarchy_issue_json("ALPHA-3", "61003", "ALPHA", "Story", Some("PLAT-5")),
                ],
                "isLast": true
            });
            Mock::given(method("POST"))
                .and(path("/rest/api/3/search/jql"))
                .and(body_string_contains("ALPHA"))
                .respond_with(ResponseTemplate::new(200).set_body_json(issues))
                .with_priority(1)
                .mount(&server)
                .await;
        });

        demo.update_in(|view, window, cx| {
            view.open_hierarchy(
                ProjectKey::new("ALPHA"),
                Some(IssueKey::new("ALPHA-3")),
                window,
                cx,
            )
        });
        wait_for_hierarchy(&mut demo, "ALPHA");
        demo.cx.run_until_parked();

        let (selected, toast, error) = demo.read(|view| {
            (
                view.hierarchy_state.selected_node_key.clone(),
                view.toast_banner.clone(),
                view.error_banner.clone(),
            )
        });
        assert_eq!(selected, Some(IssueKey::new("ALPHA-3")));
        assert_eq!(error, None);
        let toast = toast.expect("a status message should say where the issue is");
        assert!(
            toast.contains("ALPHA-3")
                && toast.contains("PLAT-5")
                && toast.contains("another project"),
            "{toast}"
        );
        assert!(!toast.contains("no epic"), "{toast}");
        assert!(rendered(&mut demo, "tr-other-project-ALPHA-3"));
        assert!(!rendered(&mut demo, "tr-orphan-ALPHA-3"));
        assert!(
            !rendered(&mut demo, "g-epic-ALPHA-1"),
            "ALPHA-1 is not ALPHA-3's epic"
        );
        assert!(rendered(&mut demo, "hierarchy-graph-note"));

        click(&mut demo, "tr-other-project-toggle".to_owned());
        assert!(!demo.read(|view| view.hierarchy_state.expand_other_project));
        assert!(
            !rendered(&mut demo, "tr-other-project-ALPHA-3"),
            "its heading closes the group"
        );
    }

    #[gpui::test]
    fn switching_the_hierarchy_to_another_project_expands_its_first_epic(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let _server = connect_to_two_projects_with_epics(&mut demo);
        demo.update_in(|view, window, cx| {
            view.open_hierarchy(ProjectKey::new("ALPHA"), None, window, cx)
        });
        wait_for_hierarchy(&mut demo, "ALPHA");
        assert_eq!(
            demo.read(|view| view.hierarchy_state.selected_epic_key.clone()),
            Some(IssueKey::new("ALPHA-1"))
        );

        demo.update_in(|view, window, cx| {
            view.open_hierarchy(ProjectKey::new("BETA"), None, window, cx)
        });
        wait_for_hierarchy(&mut demo, "BETA");

        let state = demo.read(|view| view.hierarchy_state.clone());
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("BETA-1")));
        assert_eq!(state.selected_node_key, Some(IssueKey::new("BETA-2")));
        assert!(state.expanded_epics.contains(&IssueKey::new("BETA-1")));
        assert!(
            !state.expanded_epics.contains(&IssueKey::new("ALPHA-1")),
            "the previous project's epic is still expanded"
        );
    }

    #[gpui::test]
    fn the_selected_release_does_not_carry_over_to_another_project(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        open_releases_from_the_sidebar(&mut demo);
        let last = listed_release_ids(&mut demo)
            .last()
            .cloned()
            .expect("ARCH has releases");
        demo.update(|view| {
            view.releases_state.selected_version_id = Some(last.clone());
            view.releases_state.show_done_issues = true;
        });

        // Reloading the project shown keeps the release selected.
        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("ARCH"), window, cx));
        wait_for_releases(&mut demo, "ARCH");
        assert_eq!(
            demo.read(|view| view.releases_state.selected_version_id.clone()),
            Some(last)
        );

        demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("PLAT"), window, cx));
        wait_for_releases(&mut demo, "PLAT");
        demo.read(|view| {
            let state = &view.releases_state;
            assert_eq!(
                state.selected_version_id.as_deref(),
                Some("v-p12"),
                "PLAT's own release is selected"
            );
            assert!(!state.show_done_issues, "done issues are shown for PLAT");
        });
    }

    #[gpui::test]
    fn a_second_sync_while_one_runs_is_reported_and_not_started(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update(|view| view.toast_banner = None);

        // Both requests arrive before the first sync's result can, as two quick presses do.
        // The notice is read in the same update: the first sync's own toast replaces it later.
        let notices = demo.update_in(|view, window, cx| {
            view.sync_active_project(window, cx);
            let mut notices = Vec::new();
            view.sync_active_project(window, cx);
            notices.push(view.toast_banner.clone());
            view.full_resync(window, cx);
            notices.push(view.toast_banner.clone());
            notices
        });
        assert_eq!(demo.read(|view| view.syncs_started), 1);
        assert_eq!(
            notices,
            vec![Some(SYNC_ALREADY_RUNNING.to_owned()); 2],
            "each ignored request is reported"
        );

        demo.run_until("the sync to end", |view| {
            view.sync_session.is_none() && view.busy_label.is_none()
        });
        demo.update_in(|view, window, cx| view.sync_active_project(window, cx));
        assert_eq!(
            demo.read(|view| view.syncs_started),
            2,
            "a sync can start again once the last one has ended"
        );
        demo.run_until("the second sync to end", |view| {
            view.sync_session.is_none() && view.busy_label.is_none()
        });
    }

    #[gpui::test]
    fn a_sync_left_behind_by_a_site_switch_does_not_block_the_next_one(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update_in(|view, window, cx| {
            view.sync_active_project(window, cx);
            view.leave_site(window, cx);
        });
        demo.update_in(|view, window, cx| view.full_resync(window, cx));
        assert_eq!(
            demo.read(|view| view.syncs_started),
            2,
            "the old site's sync does not count as running on the next one"
        );
        demo.run_until("both syncs to end", |view| view.sync_session.is_none());
    }

    /// Runs `start`, a read, then leaves the site in the same update, as a site switch that
    /// finishes before the read's result arrives. Waits for that result to be dropped, or to be
    /// applied as `applied` shows, and fails unless it was dropped.
    fn start_read_then_leave_site(
        demo: &mut DemoWorkspace,
        start: impl FnOnce(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>),
        applied: impl Fn(&WorkspaceView) -> bool,
    ) {
        let dropped = demo.read(|view| view.stale_reads_dropped);
        demo.update_in(|view, window, cx| {
            start(view, window, cx);
            view.leave_site(window, cx);
        });
        demo.run_until("the late result to arrive", move |view| {
            view.stale_reads_dropped > dropped || applied(view)
        });
        assert_eq!(
            demo.read(|view| view.stale_reads_dropped),
            dropped + 1,
            "the result for the site left was applied"
        );
    }

    #[gpui::test]
    fn a_workspace_load_started_before_a_site_switch_is_not_shown_after_it(
        cx: &mut TestAppContext,
    ) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);

        start_read_then_leave_site(
            &mut demo,
            |view, window, cx| view.bootstrap_load(None, window, cx),
            |view| !view.projects.is_empty(),
        );

        demo.read(|view| {
            assert!(
                view.projects.is_empty(),
                "the old site's projects are listed"
            );
            assert!(view.issues.is_empty(), "the old site's issues are listed");
        });
    }

    #[gpui::test]
    fn a_sync_started_before_a_site_switch_is_not_shown_after_it(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        demo.update(|view| view.toast_banner = None);

        start_read_then_leave_site(
            &mut demo,
            |view, window, cx| view.sync_active_project(window, cx),
            |view| view.coverage.is_some() || view.toast_banner.is_some(),
        );

        demo.read(|view| {
            assert!(view.coverage.is_none(), "the old site's coverage is shown");
            assert_eq!(view.toast_banner, None);
        });
    }

    /// Makes `server` answer `editmeta` for `key`: a priority field allowing `priorities`,
    /// or no priority field at all when `priorities` is `None`.
    fn mount_priority_editmeta(
        demo: &DemoWorkspace,
        server: &wiremock::MockServer,
        key: &str,
        priorities: Option<&[&str]>,
    ) {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let fields = match priorities {
            Some(names) => {
                let allowed: Vec<_> = names
                    .iter()
                    .enumerate()
                    .map(|(n, name)| json!({ "id": format!("{}", 10 + n), "name": name }))
                    .collect();
                json!({ "priority": { "name": "Priority", "allowedValues": allowed } })
            }
            None => json!({ "summary": { "name": "Summary", "required": true } }),
        };
        demo.runtime.block_on(
            Mock::given(method("GET"))
                .and(path(format!("/rest/api/3/issue/{key}/editmeta")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "fields": fields })))
                .mount(server),
        );
    }

    /// Clicks the priority card of the issue shown and waits until its picker has read the
    /// issue's edit screen.
    fn open_priority_picker_and_wait(demo: &mut DemoWorkspace) {
        click(demo, "card-priority".to_owned());
        assert_eq!(
            demo.read(|view| view.open_dropdown),
            ActiveDropdown::Priority
        );
        demo.run_until("the priority picker to read the edit screen", |view| {
            view.priority_choices != PriorityChoices::Loading
        });
    }

    #[gpui::test]
    fn the_priority_picker_offers_the_priorities_editmeta_allows(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        mount_priority_editmeta(
            &demo,
            &server,
            LIVE_ISSUE,
            Some(&["P0 - Drop everything", "P1", "Whenever"]),
        );
        connect_from_settings(&mut demo, &server);
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));

        open_priority_picker_and_wait(&mut demo);

        assert_eq!(
            demo.read(|view| view.priority_choices.clone()),
            PriorityChoices::Loaded(vec![
                "P0 - Drop everything".into(),
                "P1".into(),
                "Whenever".into()
            ])
        );
        assert!(rendered(&mut demo, "prio-drop-P0 - Drop everything"));
        assert!(rendered(&mut demo, "prio-drop-Whenever"));
        assert!(
            !rendered(&mut demo, "prio-drop-Highest"),
            "a priority the site does not allow is offered"
        );
    }

    #[gpui::test]
    fn the_priority_picker_says_so_when_priority_cannot_be_edited(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE],
                ..Default::default()
            },
        );
        mount_priority_editmeta(&demo, &server, LIVE_ISSUE, None);
        connect_from_settings(&mut demo, &server);
        open_tab_and_wait(&mut demo, &IssueKey::new(LIVE_ISSUE));

        open_priority_picker_and_wait(&mut demo);

        assert_eq!(
            demo.read(|view| view.priority_choices.clone()),
            PriorityChoices::NotEditable
        );
        assert!(rendered(&mut demo, "prio-drop-unavailable"));
        assert!(!rendered(&mut demo, "prio-drop-Highest"));
    }

    #[gpui::test]
    fn a_late_priority_answer_for_another_issue_is_not_shown(cx: &mut TestAppContext) {
        let mut demo = DemoWorkspace::open(cx);
        wait_for_workspace_loaded(&mut demo);
        let server = mock_live_site(
            &demo,
            LiveSite {
                listed: vec![LIVE_ISSUE, LIVE_OTHER_ISSUE],
                ..Default::default()
            },
        );
        mount_priority_editmeta(&demo, &server, LIVE_ISSUE, Some(&["Alpha"]));
        mount_priority_editmeta(&demo, &server, LIVE_OTHER_ISSUE, Some(&["Beta"]));
        connect_from_settings(&mut demo, &server);
        let (first, other) = (IssueKey::new(LIVE_ISSUE), IssueKey::new(LIVE_OTHER_ISSUE));
        open_tab_and_wait(&mut demo, &first);
        open_priority_picker_and_wait(&mut demo);
        let first_generation = demo.read(|view| view.priority_generation);

        open_tab_and_wait(&mut demo, &other);
        open_priority_picker_and_wait(&mut demo);
        // The first issue's answer arrives only now.
        demo.update(|view| {
            view.apply_priority_choices(first_generation, &first, Ok(Some(vec!["Alpha".into()])))
        });

        assert_eq!(
            demo.read(|view| view.priority_choices.clone()),
            PriorityChoices::Loaded(vec!["Beta".into()])
        );
    }
}
