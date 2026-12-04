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
        Quit,
    ]
);

/// Registers proposed default keyboard shortcuts (PRD §5.2 & Workspace UI Design Spec §4).
/// Uses `secondary` which maps to Cmd on macOS and Ctrl on Linux/Windows.
///
/// Bindings are resolved with [`KeyBinding::load`] so that `secondary` is mapped using the host
/// operating system reported by the platform. A binding that fails to parse is logged and skipped
/// rather than aborting start-up.
pub fn register_keybindings(cx: &mut App) {
    let mut defaults: Vec<(&str, Box<dyn Action>, &str)> = vec![
        ("secondary-k", Box::new(OpenQuickLookup), "Workspace"),
        (
            "secondary-shift-f",
            Box::new(OpenContentSearch),
            "Workspace",
        ),
        ("secondary-f", Box::new(FocusLocalFilter), "Workspace"),
        ("down", Box::new(SelectNextIssue), "Workspace"),
        ("up", Box::new(SelectPrevIssue), "Workspace"),
        ("enter", Box::new(OpenSelectedIssue), "Workspace"),
        ("left", Box::new(TreeCollapseNode), "HierarchyTree"),
        ("right", Box::new(TreeExpandNode), "HierarchyTree"),
        ("secondary-t", Box::new(NewTab), "Workspace"),
        ("secondary-w", Box::new(CloseActiveTab), "Workspace"),
        ("secondary-s", Box::new(SaveActiveEdit), "Workspace"),
        ("secondary-enter", Box::new(SubmitComment), "Workspace"),
        ("secondary-shift-c", Box::new(CopyIssueLink), "Workspace"),
        ("escape", Box::new(DismissOverlay), "Workspace"),
        ("secondary-b", Box::new(ToggleSidebar), "Workspace"),
        ("secondary-r", Box::new(RefreshWorkspace), "Workspace"),
        ("secondary-,", Box::new(OpenSettings), "Workspace"),
    ];
    // Windows quits with Alt-F4, which closes the window, and gives Quit no key of its own.
    if !cfg!(target_os = "windows") {
        defaults.push(("secondary-q", Box::new(Quit), "Workspace"));
    }

    let mut bindings = Vec::with_capacity(defaults.len());
    for (keystrokes, action, context) in defaults {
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

/// Sets the app menu in macOS's menu bar, which shows the keys bound when it is set, so call it
/// after [`register_keybindings`]. Other platforms have no app menu, and this does nothing there.
pub fn set_app_menus(cx: &mut App) {
    if cfg!(target_os = "macos") {
        use gpui::{Menu, MenuItem, SystemMenuType};
        cx.set_menus([Menu::new("Rusty Jira").items([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit Rusty Jira", Quit),
        ])]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[test]
    fn register_keybindings_binds_every_action() {
        let cx = TestAppContext::single();
        cx.update(|cx| {
            register_keybindings(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let actions: [&dyn Action; 17] = [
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
            ];
            for action in actions {
                assert!(
                    keymap.bindings_for_action(action).next().is_some(),
                    "no key binding registered for {}",
                    action.name()
                );
            }
            // Windows quits with Alt-F4, which closes the window, so Quit has no key there.
            assert_eq!(
                keymap.bindings_for_action(&Quit).next().is_some(),
                !cfg!(target_os = "windows"),
                "Quit should be bound everywhere except Windows"
            );
        });
    }
}
