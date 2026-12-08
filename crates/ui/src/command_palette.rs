//! The command palette (#107): every command the menus offer, found by typing words from its
//! menu or name, with its shortcut. Kept free of GPUI views so it can be tested on its own; the
//! workspace renders it and runs the command chosen.

use crate::actions::{OpenCommandPalette, default_bindings, shortcut_label};
use crate::menus::{MenuItem, menus};
use gpui::Action;

/// A command the palette offers: a menu item, with the shortcut that runs it, if any.
pub struct Command {
    /// The menu it is in, such as "File".
    pub menu: &'static str,
    /// Its name in that menu, such as "New issue…".
    pub label: &'static str,
    pub action: Box<dyn Action>,
    /// Its shortcut as the platform names it, such as `Ctrl+N`.
    pub keys: Option<String>,
}

/// Every command the menus offer, in menu order, other than opening the palette.
pub fn commands() -> Vec<Command> {
    let bindings = default_bindings();
    menus()
        .into_iter()
        .flat_map(|menu| {
            let name = menu.name;
            menu.items.into_iter().filter_map(move |item| match item {
                MenuItem::Action { label, action } => Some((name, label, action)),
                MenuItem::Separator => None,
            })
        })
        .filter(|(_, _, action)| !action.partial_eq(&OpenCommandPalette))
        .map(|(menu, label, action)| {
            let keys = bindings
                .iter()
                .find(|b| b.action.partial_eq(action.as_ref()))
                .map(|b| shortcut_label(b.keys));
            Command {
                menu,
                label,
                action,
                keys,
            }
        })
        .collect()
}

/// The positions in `commands` of those matching `query`: each of its words appears in the
/// command's menu or name, ignoring case. Those whose name starts with `query` come first;
/// otherwise menu order is kept.
pub fn matching(commands: &[Command], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut found: Vec<usize> = commands
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            let text = format!("{} {}", c.menu, c.label).to_lowercase();
            words.iter().all(|w| text.contains(w.as_str()))
        })
        .map(|(at, _)| at)
        .collect();
    let typed = query.trim().to_lowercase();
    found.sort_by_key(|&at| !commands[at].label.to_lowercase().starts_with(&typed));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{NewIssue, ToggleSidebar};

    fn labels(commands: &[Command], at: &[usize]) -> Vec<&'static str> {
        at.iter().map(|&i| commands[i].label).collect()
    }

    /// The palette offers what the menus offer, under their menu's name and with the shortcut
    /// shown, except the palette itself.
    #[test]
    fn the_palette_offers_every_menu_command_with_its_shortcut() {
        let commands = commands();
        let menu_items: usize = menus()
            .iter()
            .map(|m| {
                m.items
                    .iter()
                    .filter(|i| matches!(i, MenuItem::Action { .. }))
                    .count()
            })
            .sum();
        assert_eq!(commands.len(), menu_items - 1, "all but the palette");
        assert!(
            !commands
                .iter()
                .any(|c| c.action.partial_eq(&OpenCommandPalette))
        );
        let new_issue = commands
            .iter()
            .find(|c| c.action.partial_eq(&NewIssue))
            .expect("New issue");
        assert_eq!((new_issue.menu, new_issue.label), ("File", "New issue…"));
        assert_eq!(new_issue.keys, Some(shortcut_label("secondary-n")));
        let toggle = commands
            .iter()
            .find(|c| c.action.partial_eq(&ToggleSidebar))
            .expect("Toggle sidebar");
        assert_eq!(toggle.keys, Some(shortcut_label("secondary-b")));
    }

    /// Every word typed must appear in the command's menu or name, in any case and order;
    /// commands whose name starts with what is typed come first, and nothing typed lists all.
    #[test]
    fn typed_words_find_commands() {
        let commands = commands();
        assert_eq!(matching(&commands, "").len(), commands.len());
        assert_eq!(
            labels(&commands, &matching(&commands, "NEW iss")),
            ["New issue…"]
        );
        assert_eq!(
            labels(&commands, &matching(&commands, "file new")),
            ["New issue…"]
        );
        let tab = labels(&commands, &matching(&commands, "tab"));
        assert!(
            tab.contains(&"New tab") && tab.contains(&"Close tab"),
            "{tab:?}"
        );
        let sidebar = labels(&commands, &matching(&commands, "sidebar"));
        assert_eq!(sidebar.first(), Some(&"Toggle sidebar"), "{sidebar:?}");
        let narrow = labels(&commands, &matching(&commands, "narrow"));
        assert_eq!(narrow.first(), Some(&"Narrow sidebar"), "{narrow:?}");
        assert!(matching(&commands, "zzz").is_empty());
    }
}
