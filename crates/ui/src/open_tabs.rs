//! The issue tabs' rules (#55): which tabs are kept for the next start, which a close action
//! closes, and which tab is active afterwards, kept apart from GPUI so they can be unit-tested.

use rusty_jira_domain::IssueKey;

/// The most tabs kept for the next start.
pub const MAX_SAVED_TABS: usize = 20;

/// The tabs kept for the next start, in tab order: at most [`MAX_SAVED_TABS`], dropping the
/// oldest opened first, `pinned` ones only when there are no others, but never the active one.
/// Tabs are opened at the end of the strip, so the oldest are the first.
pub fn tabs_to_save(
    keys: &[IssueKey],
    active: Option<&IssueKey>,
    pinned: &[IssueKey],
) -> Vec<IssueKey> {
    let is_pinned = |key: &IssueKey| pinned.contains(key);
    // Oldest first, pinned ones after the rest.
    let droppable = |pin: bool| {
        keys.iter()
            .filter(move |key| Some(*key) != active && is_pinned(key) == pin)
    };
    let dropped: Vec<&IssueKey> = droppable(false)
        .chain(droppable(true))
        .take(keys.len().saturating_sub(MAX_SAVED_TABS))
        .collect();
    keys.iter()
        .filter(|key| !dropped.contains(key))
        .cloned()
        .collect()
}

/// Which tabs a multi-close action closes, as chosen on one tab's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseScope {
    /// Every tab but the chosen one.
    Others,
    /// The tabs before the chosen one.
    ToTheLeft,
    /// The tabs after the chosen one.
    ToTheRight,
    /// Every tab.
    All,
}

/// The tabs `scope` closes, in tab order, when chosen on `target`'s menu. `None` when the
/// target is not open, except for [`CloseScope::All`], which needs none. A `pinned` tab is
/// closed only by [`CloseScope::All`], or on its own.
pub fn tabs_to_close(
    keys: &[IssueKey],
    target: Option<&IssueKey>,
    scope: CloseScope,
    pinned: &[IssueKey],
) -> Vec<IssueKey> {
    let at = target.and_then(|target| keys.iter().position(|key| key == target));
    let closes = |index: usize| match (scope, at) {
        (CloseScope::All, _) => true,
        (_, None) => false,
        (CloseScope::Others, Some(at)) => index != at,
        (CloseScope::ToTheLeft, Some(at)) => index < at,
        (CloseScope::ToTheRight, Some(at)) => index > at,
    };
    keys.iter()
        .enumerate()
        .filter(|(index, key)| {
            closes(*index) && (scope == CloseScope::All || !pinned.contains(key))
        })
        .map(|(_, key)| key.clone())
        .collect()
}

/// The answer to closing several tabs when some have unsaved edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseChoice {
    /// Close them all, unsaved edits too.
    CloseAll,
    /// Close only the tabs with nothing unsaved.
    KeepUnsaved,
    /// Close none.
    Cancel,
}

/// The tabs closed when `choice` answers closing `closing`, of which `unsaved` have unsaved
/// edits.
pub fn closed_by_choice(
    closing: &[IssueKey],
    unsaved: &[IssueKey],
    choice: CloseChoice,
) -> Vec<IssueKey> {
    match choice {
        CloseChoice::CloseAll => closing.to_vec(),
        CloseChoice::KeepUnsaved => closing
            .iter()
            .filter(|key| !unsaved.contains(key))
            .cloned()
            .collect(),
        CloseChoice::Cancel => Vec::new(),
    }
}

/// The active tab once tabs have closed, `remaining` being the open tabs in order, each with
/// whether it can be loaded. The active tab stays if open; otherwise `target`, the tab whose
/// menu was used, if it can be loaded; otherwise the last tab that can be.
pub fn next_active(
    remaining: &[(IssueKey, bool)],
    active: Option<&IssueKey>,
    target: Option<&IssueKey>,
) -> Option<IssueKey> {
    let active = active?;
    if remaining.iter().any(|(key, _)| key == active) {
        return Some(active.clone());
    }
    let loadable = |key: &IssueKey| remaining.iter().any(|(k, can_load)| k == key && *can_load);
    target
        .filter(|target| loadable(target))
        .cloned()
        .or_else(|| {
            remaining
                .iter()
                .rev()
                .find(|(_, can_load)| *can_load)
                .map(|(key, _)| key.clone())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(names: &[&str]) -> Vec<IssueKey> {
        names.iter().map(|name| IssueKey::new(*name)).collect()
    }

    fn key(name: &str) -> IssueKey {
        IssueKey::new(name)
    }

    #[test]
    fn up_to_twenty_tabs_are_kept_dropping_the_oldest() {
        let few = keys(&["A-1", "A-2", "A-3"]);
        assert_eq!(tabs_to_save(&few, Some(&key("A-2")), &[]), few);
        assert_eq!(tabs_to_save(&[], None, &[]), Vec::<IssueKey>::new());

        let names: Vec<String> = (1..=25).map(|n| format!("A-{n}")).collect();
        let many: Vec<IssueKey> = names.iter().map(|n| IssueKey::new(n.as_str())).collect();
        let kept = tabs_to_save(&many, Some(&key("A-25")), &[]);
        assert_eq!(kept.len(), MAX_SAVED_TABS);
        assert_eq!(kept, many[5..].to_vec(), "the five oldest are dropped");
    }

    #[test]
    fn the_active_tab_is_kept_however_old() {
        let names: Vec<String> = (1..=25).map(|n| format!("A-{n}")).collect();
        let many: Vec<IssueKey> = names.iter().map(|n| IssueKey::new(n.as_str())).collect();
        let kept = tabs_to_save(&many, Some(&key("A-2")), &[]);
        assert_eq!(kept.len(), MAX_SAVED_TABS);
        let mut expected = vec![key("A-2")];
        expected.extend(many[6..].iter().cloned());
        assert_eq!(
            kept, expected,
            "the active one keeps its place; the next oldest go"
        );
    }

    #[test]
    fn pinned_tabs_are_the_last_to_be_dropped() {
        let names: Vec<String> = (1..=23).map(|n| format!("A-{n}")).collect();
        let many: Vec<IssueKey> = names.iter().map(|n| IssueKey::new(n.as_str())).collect();
        let kept = tabs_to_save(&many, Some(&key("A-2")), &keys(&["A-1"]));
        assert_eq!(kept.len(), MAX_SAVED_TABS);
        let mut expected = keys(&["A-1", "A-2"]);
        expected.extend(many[5..].iter().cloned());
        assert_eq!(
            kept, expected,
            "A-3 to A-5 go, the oldest neither pinned nor active"
        );

        // With nothing else to drop, pinned ones go too, oldest first.
        let kept = tabs_to_save(&many, Some(&key("A-1")), &many);
        assert_eq!(kept.len(), MAX_SAVED_TABS);
        assert_eq!(kept.first(), Some(&key("A-1")), "never the active one");
        assert_eq!(kept.get(1), Some(&key("A-5")));
    }

    #[test]
    fn a_pinned_tab_is_closed_only_with_every_tab() {
        let open = keys(&["A-1", "A-2", "A-3", "A-4"]);
        let pinned = keys(&["A-1", "A-4"]);
        let on = key("A-3");
        let closes = |scope| tabs_to_close(&open, Some(&on), scope, &pinned);
        assert_eq!(closes(CloseScope::Others), keys(&["A-2"]));
        assert_eq!(closes(CloseScope::ToTheLeft), keys(&["A-2"]));
        assert!(closes(CloseScope::ToTheRight).is_empty());
        assert_eq!(closes(CloseScope::All), open);
    }

    #[test]
    fn each_scope_closes_its_own_tabs() {
        let open = keys(&["A-1", "A-2", "A-3", "A-4"]);
        let b = key("A-2");
        assert_eq!(
            tabs_to_close(&open, Some(&b), CloseScope::Others, &[]),
            keys(&["A-1", "A-3", "A-4"])
        );
        assert_eq!(
            tabs_to_close(&open, Some(&b), CloseScope::ToTheLeft, &[]),
            keys(&["A-1"])
        );
        assert_eq!(
            tabs_to_close(&open, Some(&b), CloseScope::ToTheRight, &[]),
            keys(&["A-3", "A-4"])
        );
        assert_eq!(tabs_to_close(&open, Some(&b), CloseScope::All, &[]), open);
        assert_eq!(tabs_to_close(&open, None, CloseScope::All, &[]), open);
        // At either end, nothing lies beyond.
        assert!(tabs_to_close(&open, Some(&key("A-1")), CloseScope::ToTheLeft, &[]).is_empty());
        assert!(tabs_to_close(&open, Some(&key("A-4")), CloseScope::ToTheRight, &[]).is_empty());
        // A tab that is no longer open closes nothing but, for All, the rest.
        for scope in [
            CloseScope::Others,
            CloseScope::ToTheLeft,
            CloseScope::ToTheRight,
        ] {
            assert!(
                tabs_to_close(&open, Some(&key("A-9")), scope, &[]).is_empty(),
                "{scope:?}"
            );
            assert!(
                tabs_to_close(&open, None, scope, &[]).is_empty(),
                "{scope:?}"
            );
        }
    }

    #[test]
    fn the_three_choices_close_all_the_saved_tabs_or_none() {
        let closing = keys(&["A-1", "A-2", "A-3"]);
        let unsaved = keys(&["A-2"]);
        assert_eq!(
            closed_by_choice(&closing, &unsaved, CloseChoice::CloseAll),
            closing
        );
        assert_eq!(
            closed_by_choice(&closing, &unsaved, CloseChoice::KeepUnsaved),
            keys(&["A-1", "A-3"])
        );
        assert!(closed_by_choice(&closing, &unsaved, CloseChoice::Cancel).is_empty());
    }

    #[test]
    fn the_active_tab_stays_or_gives_way_to_the_chosen_one() {
        let remaining = vec![(key("A-1"), true), (key("A-3"), true), (key("A-4"), false)];
        // Still open: it stays.
        assert_eq!(
            next_active(&remaining, Some(&key("A-3")), Some(&key("A-1"))),
            Some(key("A-3"))
        );
        // Closed: the tab whose menu was used.
        assert_eq!(
            next_active(&remaining, Some(&key("A-2")), Some(&key("A-1"))),
            Some(key("A-1"))
        );
        // No such tab, or one that cannot load: the last that can.
        assert_eq!(
            next_active(&remaining, Some(&key("A-2")), None),
            Some(key("A-3"))
        );
        assert_eq!(
            next_active(&remaining, Some(&key("A-2")), Some(&key("A-4"))),
            Some(key("A-3"))
        );
        // None open, or none that can load.
        assert_eq!(next_active(&[], Some(&key("A-2")), None), None);
        assert_eq!(
            next_active(&[(key("A-4"), false)], Some(&key("A-2")), None),
            None
        );
        // No active tab before stays so.
        assert_eq!(next_active(&remaining, None, Some(&key("A-1"))), None);
    }
}
