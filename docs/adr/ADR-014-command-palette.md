# ADR-014: Command Palette

- **Status:** Accepted
- **Date:** 2026-12-08

## Context

AGENTS.md asks for keyboard navigation and a command palette, and [#107](https://github.com/bovinemagnet/rusty-jira/issues/107) asks for New issue to have a palette entry. Rusty Jira already had one table of commands: the application menus (`crates/ui/src/menus.rs`), whose items each dispatch an action, with their shortcuts from `default_bindings()` in `crates/ui/src/actions.rs`. A test keeps every action either in a menu or in a short list of keys that belong to one control, such as the arrow keys.

## Decision

- **What it offers.** The palette lists every item the menus offer, in menu order, under the menu's name, with its shortcut. It is built from `menus()`, so a command added to a menu is in the palette too, and nothing is offered there that the menus do not offer. Opening the palette is left out of its own list.
- **Opening.** `Ctrl/Cmd+Shift+P`, as in Zed, or View › Command palette…. Opening it closes any other dialog or context menu.
- **Finding a command.** Each word typed must appear in the command's menu name or name, ignoring case and order, so "file new" and "new iss" both find New issue…. Commands whose name starts with what is typed come first; otherwise menu order is kept. `Up`/`Down` move the highlight, and `Enter` or a click runs the command.
- **Running it.** The palette closes, gives focus back to where it was when it opened, and dispatches the command's action from there, as a menu does from the element focused when it opened. A command that depends on focus, such as Save edit while editing a field, therefore acts as its key would. If another dialog or a context menu was open, focus goes where it goes when they close. `Esc` closes the palette and gives focus back the same way.

## Consequences

- The palette has no separate registry to keep in step. A command reachable only from a context menu (Link issue…, New child issue…) is not in it, as it acts on one row or node.
- Commands are not disabled in the palette when they cannot act at the moment (Save edit with nothing to save); they do what their key would do, which is usually nothing, as in the menus.
- Matching is by words, not fuzzy, so "nwis" finds nothing.
