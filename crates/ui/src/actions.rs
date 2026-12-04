use gpui::{App, KeyBinding, actions};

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
    ]
);

/// Registers proposed default keyboard shortcuts (PRD §5.2 & Workspace UI Design Spec §4).
/// Uses `secondary` which maps to Cmd on macOS and Ctrl on Linux/Windows.
pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("secondary-k", OpenQuickLookup, Some("Workspace")),
        KeyBinding::new("secondary-shift-f", OpenContentSearch, Some("Workspace")),
        KeyBinding::new("secondary-f", FocusLocalFilter, Some("Workspace")),
        KeyBinding::new("down", SelectNextIssue, Some("Workspace")),
        KeyBinding::new("up", SelectPrevIssue, Some("Workspace")),
        KeyBinding::new("enter", OpenSelectedIssue, Some("Workspace")),
        KeyBinding::new("left", TreeCollapseNode, Some("HierarchyTree")),
        KeyBinding::new("right", TreeExpandNode, Some("HierarchyTree")),
        KeyBinding::new("secondary-t", NewTab, Some("Workspace")),
        KeyBinding::new("secondary-w", CloseActiveTab, Some("Workspace")),
        KeyBinding::new("secondary-s", SaveActiveEdit, Some("Workspace")),
        KeyBinding::new("secondary-enter", SubmitComment, Some("Workspace")),
        KeyBinding::new("secondary-shift-c", CopyIssueLink, Some("Workspace")),
        KeyBinding::new("escape", DismissOverlay, Some("Workspace")),
        KeyBinding::new("secondary-b", ToggleSidebar, Some("Workspace")),
        KeyBinding::new("secondary-r", RefreshWorkspace, Some("Workspace")),
        KeyBinding::new("secondary-,", OpenSettings, Some("Workspace")),
    ]);
}
