use std::rc::Rc;

use gpui::{Action, App, KeyBinding, KeyBindingContextPredicate, actions};
use tracing::warn;

actions!(
    rusty_jira,
    [
        OpenQuickLookup,
        OpenContentSearch,
        FocusLocalFilter,
        SelectNextIssue,
        SelectPrevIssue,
        OpenSelectedIssue,
        NewTab,
        CloseActiveTab,
        SaveActiveEdit,
        SubmitComment,
        CopyIssueLink,
        DismissOverlay,
        ToggleSidebar,
        RefreshWorkspace,
        OpenSettings,
        TreeCollapseNode,
        TreeExpandNode,
        OpenRowMenu,
        OpenHelp,
        Quit,
        ConnectToJira,
        VerifyConnection,
        UseDemoWorkspace,
        SignOut,
        UseLightTheme,
        UseDarkTheme,
        FollowSystemTheme,
        OpenInHierarchy,
        OpenInJira,
        ShowKeyboardShortcuts,
        FullResync,
        ZoomTimelineIn,
        ZoomTimelineOut,
        FitTimeline,
        ZoomToRelease,
        ShowTodayOnTimeline,
        PanTimelineEarlier,
        PanTimelineLater,
        ToggleTimelineFocus,
        WidenSidePane,
        NarrowSidePane,
        WidenSidebar,
        NarrowSidebar,
        WidenKeyColumn,
        NarrowKeyColumn,
        WidenStatusColumn,
        NarrowStatusColumn,
        WidenUpdatedColumn,
        NarrowUpdatedColumn,
        ResetLayout,
        OpenNotifications,
        SelectNextNotification,
        SelectPrevNotification,
        OpenSelectedNotification,
        ToggleNotificationRead,
        MarkAllNotificationsRead,
        NewIssue,
        SubmitNewIssue,
        NextNewIssueType,
        PrevNewIssueType,
        NextNewIssuePriority,
        PrevNewIssuePriority,
        NextLinkRelation,
        PrevLinkRelation,
        SubmitLink,
        FocusProjects,
        OpenCommandPalette,
        NextNewIssueField,
        PrevNewIssueField,
        NextNewIssueChoice,
        PrevNewIssueChoice,
        FocusHierarchyLinks,
        FocusHierarchyTree,
        GraphCursorLeft,
        GraphCursorRight,
        ToggleFavouriteIssue,
        RemoveUnavailableFavourites,
        SortByKey,
        SortByType,
        SortBySummary,
        SortByStatus,
        SortByPriority,
        SortByAssignee,
        SortByUpdated,
        CloseAllTabs,
        FocusTabs,
        SortInOwnOrder,
        ToggleAssignedToMe,
        ToggleUnassignedIssues,
        MarkAllSeen,
    ]
);

/// A default key binding: its keystrokes, the action, the key context it applies in, and what it
/// does, as the Help overlay's shortcut list says.
pub(crate) struct DefaultBinding {
    pub keys: &'static str,
    pub action: Box<dyn Action>,
    pub context: &'static str,
    pub description: &'static str,
}

/// The default key bindings (PRD §5.2 & Workspace UI Design Spec §4), the one table that
/// [`register_keybindings`], the menus' coverage test and the Help shortcut list are built from.
/// `secondary` is Cmd on macOS and Ctrl on Linux and Windows.
pub(crate) fn default_bindings() -> Vec<DefaultBinding> {
    let binding = |keys, action: Box<dyn Action>, context, description| DefaultBinding {
        keys,
        action,
        context,
        description,
    };
    let mut bindings = vec![
        binding(
            "secondary-k",
            Box::new(OpenQuickLookup),
            "Workspace",
            "Quick lookup: find an issue by key or summary",
        ),
        binding(
            "secondary-shift-f",
            Box::new(OpenContentSearch),
            "Workspace",
            "Search summaries, descriptions and comments",
        ),
        binding(
            "secondary-f",
            Box::new(FocusLocalFilter),
            "Workspace",
            "Filter the loaded issues",
        ),
        binding(
            "down",
            Box::new(SelectNextIssue),
            "Workspace",
            "Select the next issue",
        ),
        binding(
            "up",
            Box::new(SelectPrevIssue),
            "Workspace",
            "Select the previous issue",
        ),
        binding(
            "enter",
            Box::new(OpenSelectedIssue),
            "Workspace",
            "Open the selected issue",
        ),
        binding(
            "left",
            Box::new(TreeCollapseNode),
            "HierarchyTree",
            "Collapse the selected hierarchy row",
        ),
        binding(
            "right",
            Box::new(TreeExpandNode),
            "HierarchyTree",
            "Expand the selected hierarchy row",
        ),
        binding(
            "tab",
            Box::new(FocusHierarchyLinks),
            "HierarchyTree",
            "Move from the hierarchy tree to the graph: the issue's cards, or an epic's links",
        ),
        binding(
            "shift-tab",
            Box::new(FocusHierarchyTree),
            "HierarchyLinks",
            "Move from the graph back to the hierarchy tree",
        ),
        binding(
            "left",
            Box::new(GraphCursorLeft),
            "HierarchyLinks",
            "Move to the graph card on the left, or the previous link",
        ),
        binding(
            "right",
            Box::new(GraphCursorRight),
            "HierarchyLinks",
            "Move to the graph card on the right, or the next link",
        ),
        binding(
            "secondary-t",
            Box::new(NewTab),
            "Workspace",
            "New tab (opens quick lookup)",
        ),
        binding(
            "secondary-w",
            Box::new(CloseActiveTab),
            "Workspace",
            "Close the active tab",
        ),
        binding(
            "secondary-s",
            Box::new(SaveActiveEdit),
            "Workspace",
            "Save the issue edit",
        ),
        binding(
            "secondary-enter",
            Box::new(SubmitComment),
            "Workspace",
            "Submit the comment",
        ),
        binding(
            "secondary-shift-c",
            Box::new(CopyIssueLink),
            "Workspace",
            "Copy the open issue's link",
        ),
        binding(
            "secondary-shift-o",
            Box::new(OpenInJira),
            "Workspace",
            "Open the issue in Jira, in your browser",
        ),
        binding(
            "escape",
            Box::new(DismissOverlay),
            "Workspace",
            "Close the open panel, menu or message",
        ),
        binding(
            "secondary-b",
            Box::new(ToggleSidebar),
            "Workspace",
            "Show or hide the sidebar",
        ),
        binding(
            "secondary-r",
            Box::new(RefreshWorkspace),
            "Workspace",
            "Refresh from Jira",
        ),
        binding(
            "secondary-shift-r",
            Box::new(FullResync),
            "Workspace",
            "Full resync: re-read the whole project and drop what Jira no longer has",
        ),
        binding(
            "secondary-,",
            Box::new(OpenSettings),
            "Workspace",
            "Settings",
        ),
        // The selected issue row's context menu, as Shift-F10 and the Menu key open it elsewhere.
        binding(
            "shift-f10",
            Box::new(OpenRowMenu),
            "Workspace",
            "Open the selected issue's menu",
        ),
        binding(
            "menu",
            Box::new(OpenRowMenu),
            "Workspace",
            "Open the selected issue's menu",
        ),
        binding("f1", Box::new(OpenHelp), "Workspace", "Help"),
        binding("secondary-/", Box::new(OpenHelp), "Workspace", "Help"),
        // The Releases timeline's keys apply only while Releases is shown (#9).
        binding(
            "secondary-=",
            Box::new(ZoomTimelineIn),
            "Releases",
            "Zoom the timeline in",
        ),
        binding(
            "secondary--",
            Box::new(ZoomTimelineOut),
            "Releases",
            "Zoom the timeline out",
        ),
        binding(
            "secondary-0",
            Box::new(FitTimeline),
            "Releases",
            "Fit the timeline to every release",
        ),
        binding(
            "secondary-9",
            Box::new(ZoomToRelease),
            "Releases",
            "Zoom the timeline to the selected release",
        ),
        binding(
            "left",
            Box::new(PanTimelineEarlier),
            "Releases",
            "Show earlier dates on a zoomed timeline",
        ),
        binding(
            "right",
            Box::new(PanTimelineLater),
            "Releases",
            "Show later dates on a zoomed timeline",
        ),
        binding(
            "secondary-shift-t",
            Box::new(ToggleTimelineFocus),
            "Releases",
            "Give the timeline the Release Detail pane's width, or bring the pane back",
        ),
        binding(
            "secondary-alt-=",
            Box::new(WidenSidePane),
            "Workspace",
            "Widen the issue panel, Release Detail or Hierarchy tree",
        ),
        binding(
            "secondary-alt--",
            Box::new(NarrowSidePane),
            "Workspace",
            "Narrow the issue panel, Release Detail or Hierarchy tree",
        ),
        binding(
            "secondary-shift-n",
            Box::new(OpenNotifications),
            "Workspace",
            "Notifications: what others changed on your issues",
        ),
        binding(
            "secondary-shift-e",
            Box::new(FocusProjects),
            "Workspace",
            "Focus the sidebar's projects: Up / Down move, Enter opens, Shift+F10 opens the menu",
        ),
        binding(
            "secondary-shift-w",
            Box::new(CloseAllTabs),
            "Workspace",
            "Close all issue tabs, asking first about any with unsaved edits",
        ),
        binding(
            "secondary-shift-p",
            Box::new(OpenCommandPalette),
            "Workspace",
            "Command palette: run any menu command by name",
        ),
        binding(
            "secondary-n",
            Box::new(NewIssue),
            "Workspace",
            "New issue in the current project",
        ),
        binding(
            "secondary-d",
            Box::new(ToggleFavouriteIssue),
            "Workspace",
            "Add the open issue to your favourites, or remove it",
        ),
        binding(
            "secondary-enter",
            Box::new(SubmitNewIssue),
            "NewIssue",
            "Create the new issue",
        ),
        binding(
            "secondary-alt-down",
            Box::new(NextNewIssueType),
            "NewIssue",
            "New issue: next issue type",
        ),
        binding(
            "secondary-alt-up",
            Box::new(PrevNewIssueType),
            "NewIssue",
            "New issue: previous issue type",
        ),
        binding(
            "secondary-alt-right",
            Box::new(NextNewIssuePriority),
            "NewIssue",
            "New issue: next priority",
        ),
        binding(
            "secondary-alt-left",
            Box::new(PrevNewIssuePriority),
            "NewIssue",
            "New issue: previous priority",
        ),
        binding(
            "tab",
            Box::new(NextNewIssueField),
            "NewIssue",
            "New issue: next field",
        ),
        binding(
            "shift-tab",
            Box::new(PrevNewIssueField),
            "NewIssue",
            "New issue: previous field",
        ),
        binding(
            "tab",
            Box::new(NextNewIssueField),
            "NewIssue > Input",
            "New issue: next field",
        ),
        binding(
            "shift-tab",
            Box::new(PrevNewIssueField),
            "NewIssue > Input",
            "New issue: previous field",
        ),
        binding(
            "right",
            Box::new(NextNewIssueChoice),
            "NewIssueChoice",
            "New issue: next value of the choice field",
        ),
        binding(
            "left",
            Box::new(PrevNewIssueChoice),
            "NewIssueChoice",
            "New issue: previous value of the choice field",
        ),
        binding(
            "secondary-alt-down",
            Box::new(NextLinkRelation),
            "LinkIssue",
            "Link issue: next relation",
        ),
        binding(
            "secondary-alt-up",
            Box::new(PrevLinkRelation),
            "LinkIssue",
            "Link issue: previous relation",
        ),
        binding(
            "secondary-enter",
            Box::new(SubmitLink),
            "LinkIssue",
            "Link the issues",
        ),
        binding(
            "down",
            Box::new(SelectNextNotification),
            "Notifications",
            "Select the next notification",
        ),
        binding(
            "up",
            Box::new(SelectPrevNotification),
            "Notifications",
            "Select the previous notification",
        ),
        binding(
            "enter",
            Box::new(OpenSelectedNotification),
            "Notifications",
            "Open the selected notification's issue",
        ),
        binding(
            "r",
            Box::new(ToggleNotificationRead),
            "Notifications",
            "Mark the selected notification read or unread",
        ),
    ];
    // Windows quits with Alt-F4, which closes the window, and gives Quit no key of its own.
    if !cfg!(target_os = "windows") {
        bindings.push(binding("secondary-q", Box::new(Quit), "Workspace", "Quit"));
    }
    bindings
}

/// Registers the [`default_bindings`].
///
/// Bindings are resolved with [`KeyBinding::load`] so that `secondary` is mapped using the host
/// operating system reported by the platform. A binding that fails to parse is logged and skipped
/// rather than aborting start-up.
pub fn register_keybindings(cx: &mut App) {
    let defaults = default_bindings();
    let mut bindings = Vec::with_capacity(defaults.len());
    for DefaultBinding {
        keys: keystrokes,
        action,
        context,
        ..
    } in defaults
    {
        let predicate = match KeyBindingContextPredicate::parse(context) {
            Ok(predicate) => Rc::new(predicate),
            Err(error) => {
                warn!(context, %error, "skipping key binding with invalid context");
                continue;
            }
        };
        match KeyBinding::load(keystrokes, action, Some(predicate), false, None, cx) {
            Ok(binding) => bindings.push(binding),
            Err(error) => warn!(keystrokes, %error, "skipping invalid key binding"),
        }
    }
    cx.bind_keys(bindings);
}

/// A row of the Help overlay's shortcut list: every key for one thing, and what it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShortcutRow {
    pub keys: String,
    pub description: &'static str,
}

/// `keys` from the binding table as the platform names them, such as `Ctrl+Shift+F`.
pub(crate) fn shortcut_label(keys: &str) -> String {
    // The minus key is written `-`, like the separator, so a binding for it ends in `--`.
    let (modifiers, key) = match keys.strip_suffix("--") {
        Some(modifiers) => (Some(modifiers), "-"),
        None if keys == "-" => (None, "-"),
        None => match keys.rsplit_once('-') {
            Some((modifiers, key)) => (Some(modifiers), key),
            None => (None, keys),
        },
    };
    modifiers
        .into_iter()
        .flat_map(|modifiers| modifiers.split('-'))
        .chain(std::iter::once(key))
        .map(|part| match part {
            "secondary" if cfg!(target_os = "macos") => "Cmd".to_owned(),
            "secondary" => "Ctrl".to_owned(),
            "escape" => "Esc".to_owned(),
            other => {
                let mut chars = other.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// The shortcut list, in binding-table order, with each binding's alternatives in one row.
pub(crate) fn shortcut_rows() -> Vec<ShortcutRow> {
    let mut rows: Vec<ShortcutRow> = Vec::new();
    for binding in default_bindings() {
        let label = shortcut_label(binding.keys);
        // The same key for the same thing in another key context, such as Tab inside the New
        // issue form's inputs, is already listed.
        if rows.iter().any(|r| {
            r.description == binding.description && r.keys.split(" / ").any(|k| k == label)
        }) {
            continue;
        }
        match rows.last_mut() {
            Some(row) if row.description == binding.description => {
                row.keys = format!("{} / {label}", row.keys);
            }
            _ => rows.push(ShortcutRow {
                keys: label,
                description: binding.description,
            }),
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    /// Cmd on macOS, Ctrl elsewhere.
    fn secondary() -> &'static str {
        if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        }
    }

    #[test]
    fn shortcut_labels_name_keys_as_the_platform_does() {
        let ctrl = secondary();
        assert_eq!(
            shortcut_label("secondary-shift-f"),
            format!("{ctrl}+Shift+F")
        );
        assert_eq!(shortcut_label("secondary-,"), format!("{ctrl}+,"));
        assert_eq!(shortcut_label("secondary-/"), format!("{ctrl}+/"));
        assert_eq!(shortcut_label("secondary-enter"), format!("{ctrl}+Enter"));
        assert_eq!(shortcut_label("shift-f10"), "Shift+F10");
        assert_eq!(shortcut_label("escape"), "Esc");
        assert_eq!(shortcut_label("down"), "Down");
        assert_eq!(shortcut_label("menu"), "Menu");
        // The minus key is written as a hyphen, the separator, so it ends the binding with two.
        assert_eq!(shortcut_label("secondary--"), format!("{ctrl}+-"));
        assert_eq!(shortcut_label("secondary-="), format!("{ctrl}+="));
        assert_eq!(shortcut_label("-"), "-");
    }

    #[test]
    fn shortcut_rows_list_every_binding_once_with_alternatives_together() {
        let rows = shortcut_rows();
        let bindings = default_bindings();
        assert!(bindings.iter().all(|b| !b.description.is_empty()));
        let mut descriptions: Vec<&str> = Vec::new();
        for binding in &bindings {
            if !descriptions.contains(&binding.description) {
                descriptions.push(binding.description);
            }
        }
        assert_eq!(
            rows.iter().map(|row| row.description).collect::<Vec<_>>(),
            descriptions,
            "one row per description, in table order"
        );
        let keys = |description: &str| {
            rows.iter()
                .find(|row| row.description == description)
                .map(|row| row.keys.clone())
        };
        assert_eq!(
            keys("Open the selected issue's menu").as_deref(),
            Some("Shift+F10 / Menu")
        );
        assert_eq!(keys("Help"), Some(format!("F1 / {}+/", secondary())));
        assert_eq!(
            keys("Quick lookup: find an issue by key or summary"),
            Some(format!("{}+K", secondary()))
        );
    }

    #[test]
    fn register_keybindings_binds_every_action() {
        let cx = TestAppContext::single();
        cx.update(|cx| {
            register_keybindings(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let actions: [&dyn Action; 32] = [
                &OpenQuickLookup,
                &OpenContentSearch,
                &FocusLocalFilter,
                &SelectNextIssue,
                &SelectPrevIssue,
                &OpenSelectedIssue,
                &NewTab,
                &CloseActiveTab,
                &SaveActiveEdit,
                &SubmitComment,
                &CopyIssueLink,
                &DismissOverlay,
                &ToggleSidebar,
                &RefreshWorkspace,
                &OpenSettings,
                &TreeCollapseNode,
                &TreeExpandNode,
                &OpenRowMenu,
                &OpenHelp,
                &ZoomTimelineIn,
                &ZoomTimelineOut,
                &FitTimeline,
                &ZoomToRelease,
                &PanTimelineEarlier,
                &PanTimelineLater,
                &WidenSidePane,
                &NarrowSidePane,
                &OpenNotifications,
                &SelectNextNotification,
                &SelectPrevNotification,
                &OpenSelectedNotification,
                &ToggleNotificationRead,
            ];
            for action in actions {
                assert!(
                    keymap.bindings_for_action(action).next().is_some(),
                    "no key binding registered for {}",
                    action.name()
                );
            }
            assert_eq!(
                keymap.bindings_for_action(&OpenRowMenu).count(),
                2,
                "the row menu should open with both Shift-F10 and the Menu key"
            );
            // Windows quits with Alt-F4, which closes the window, so Quit has no key there.
            assert_eq!(
                keymap.bindings_for_action(&Quit).next().is_some(),
                !cfg!(target_os = "windows"),
                "Quit should be bound everywhere except Windows"
            );
        });
    }

    /// Shortcut text shown in the UI names Cmd/Ctrl through [`shortcut_label`], never as a
    /// literal. A rendered check cannot catch a literal on Linux or Windows, where
    /// `shortcut_label` also says Ctrl, so the crate's production source is scanned instead:
    /// every file under `src`, without comments or its test module, and without the one arm of
    /// `shortcut_label` that names the key.
    #[test]
    fn no_ui_text_names_the_secondary_key_except_shortcut_label() {
        // Built at run time so this test's own source does not hold the word it looks for.
        let needle = ["C", "trl"].concat();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<_> = std::fs::read_dir(&src)
            .map(|dir| dir.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        files.retain(|p| p.extension().is_some_and(|ext| ext == "rs"));
        assert!(files.len() > 5, "the scan found the source files");
        let mut found = Vec::new();
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let production = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
            let production = production
                .split("#[cfg(test)]\npub(crate) mod tests")
                .next()
                .unwrap_or("");
            for (n, line) in production.lines().enumerate() {
                let code = line.trim_start();
                if code.starts_with("//") || code.starts_with("\"secondary\" =>") {
                    continue;
                }
                if line.contains(&needle) {
                    found.push(format!("{}:{}: {}", path.display(), n + 1, code));
                }
            }
        }
        assert!(
            found.is_empty(),
            "hard-coded key names:\n{}",
            found.join("\n")
        );
    }

    /// The timeline's keys apply only while Releases is shown, so Left and Right, and the zoom
    /// keys, do nothing elsewhere (#9).
    #[test]
    fn timeline_keys_are_bound_only_on_releases() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| {
                [
                    &ZoomTimelineIn as &dyn Action,
                    &ZoomTimelineOut,
                    &FitTimeline,
                    &ZoomToRelease,
                    &PanTimelineEarlier,
                    &PanTimelineLater,
                    &ToggleTimelineFocus,
                ]
                .iter()
                .any(|action| b.action.partial_eq(*action))
            })
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(
            bound,
            vec![
                ("secondary-=", "Releases"),
                ("secondary--", "Releases"),
                ("secondary-0", "Releases"),
                ("secondary-9", "Releases"),
                ("left", "Releases"),
                ("right", "Releases"),
                ("secondary-shift-t", "Releases"),
            ]
        );
    }

    /// The notifications panel opens from anywhere in the workspace; its own keys apply only
    /// while it has focus, so a plain `r` or the arrows do nothing elsewhere (#32).
    #[test]
    fn notification_keys_are_bound_to_the_panel() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| {
                [
                    &OpenNotifications as &dyn Action,
                    &SelectNextNotification,
                    &SelectPrevNotification,
                    &OpenSelectedNotification,
                    &ToggleNotificationRead,
                    &MarkAllNotificationsRead,
                ]
                .iter()
                .any(|action| b.action.partial_eq(*action))
            })
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(
            bound,
            vec![
                ("secondary-shift-n", "Workspace"),
                ("down", "Notifications"),
                ("up", "Notifications"),
                ("enter", "Notifications"),
                ("r", "Notifications"),
            ]
        );
    }

    /// New issue opens from anywhere in the workspace. The form submits with the same keys as
    /// a comment, and its type and priority change from the keyboard, but only while the form
    /// has focus (#107).
    /// The Link issue form chooses its relation and links from the keyboard, only while the
    /// form has focus (#107).
    #[test]
    fn link_issue_keys_are_bound() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| {
                [
                    &NextLinkRelation as &dyn Action,
                    &PrevLinkRelation,
                    &SubmitLink,
                ]
                .iter()
                .any(|action| b.action.partial_eq(*action))
            })
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(
            bound,
            vec![
                ("secondary-alt-down", "LinkIssue"),
                ("secondary-alt-up", "LinkIssue"),
                ("secondary-enter", "LinkIssue"),
            ]
        );
    }

    /// In the Hierarchy's graph pane, Left and Right move between the connection graph's
    /// cards, or along an epic's link rows, only while the pane has focus; Tab and Shift+Tab
    /// move between it and the tree (#128).
    #[test]
    fn hierarchy_graph_keys_are_bound_to_the_graph_pane() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| {
                [
                    &FocusHierarchyLinks as &dyn Action,
                    &FocusHierarchyTree,
                    &GraphCursorLeft,
                    &GraphCursorRight,
                ]
                .iter()
                .any(|action| b.action.partial_eq(*action))
            })
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(
            bound,
            vec![
                ("tab", "HierarchyTree"),
                ("shift-tab", "HierarchyLinks"),
                ("left", "HierarchyLinks"),
                ("right", "HierarchyLinks"),
            ]
        );
    }

    /// The sidebar's projects take keyboard focus with Ctrl/Cmd+Shift+E, as Zed's project
    /// panel does (#107).
    #[test]
    fn the_projects_sidebar_key_is_bound() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| b.action.partial_eq(&FocusProjects))
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(bound, vec![("secondary-shift-e", "Workspace")]);
    }

    /// In the New issue form, Tab and Shift+Tab move between fields, and Left and Right
    /// choose a value while a choice field has focus (#107). Inside the form, Tab in a text
    /// input moves on too, rather than indenting the description as the input's own binding,
    /// matched at the same depth but registered earlier, would.
    #[test]
    fn new_issue_field_keys_are_bound() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| {
                [
                    &NextNewIssueField as &dyn Action,
                    &PrevNewIssueField,
                    &NextNewIssueChoice,
                    &PrevNewIssueChoice,
                ]
                .iter()
                .any(|action| b.action.partial_eq(*action))
            })
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(
            bound,
            vec![
                ("tab", "NewIssue"),
                ("shift-tab", "NewIssue"),
                ("tab", "NewIssue > Input"),
                ("shift-tab", "NewIssue > Input"),
                ("right", "NewIssueChoice"),
                ("left", "NewIssueChoice"),
            ]
        );
    }

    /// A key bound twice for the same thing, as Tab is in the New issue form, is listed once.
    #[test]
    fn help_lists_a_key_bound_twice_for_one_thing_once() {
        let rows: Vec<_> = shortcut_rows()
            .into_iter()
            .filter(|r| r.description == "New issue: next field")
            .collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].keys, "Tab");
    }

    #[test]
    fn new_issue_keys_are_bound() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| {
                [
                    &NewIssue as &dyn Action,
                    &SubmitNewIssue,
                    &NextNewIssueType,
                    &PrevNewIssueType,
                    &NextNewIssuePriority,
                    &PrevNewIssuePriority,
                ]
                .iter()
                .any(|action| b.action.partial_eq(*action))
            })
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(
            bound,
            vec![
                ("secondary-n", "Workspace"),
                ("secondary-enter", "NewIssue"),
                ("secondary-alt-down", "NewIssue"),
                ("secondary-alt-up", "NewIssue"),
                ("secondary-alt-right", "NewIssue"),
                ("secondary-alt-left", "NewIssue"),
            ]
        );
    }

    /// The side pane's width keys work on every screen; the sidebar's are in the menu (#21).
    #[test]
    fn side_pane_keys_are_bound_in_the_workspace() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| {
                [
                    &WidenSidePane as &dyn Action,
                    &NarrowSidePane,
                    &WidenSidebar,
                    &NarrowSidebar,
                    &ResetLayout,
                ]
                .iter()
                .any(|action| b.action.partial_eq(*action))
            })
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(
            bound,
            vec![
                ("secondary-alt-=", "Workspace"),
                ("secondary-alt--", "Workspace")
            ]
        );
        assert_eq!(
            shortcut_label("secondary-alt--"),
            format!("{}+Alt+-", secondary())
        );
    }

    #[test]
    fn full_resync_is_bound_to_secondary_shift_r_in_the_workspace() {
        let bound: Vec<(&str, &str)> = default_bindings()
            .iter()
            .filter(|b| b.action.partial_eq(&FullResync))
            .map(|b| (b.keys, b.context))
            .collect();
        assert_eq!(bound, vec![("secondary-shift-r", "Workspace")]);
    }
}
