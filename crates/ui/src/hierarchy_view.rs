//! Screen 5 — Epic hierarchy: 3-level tree and GPUI canvas node graph
//! implementing the exact logical-pixel geometry table from
//! docs/design/2026-12-04-workspace-ui-design.md §2.5.

use crate::appearance::mono_font;
use crate::icons::{StrokeIcon, issue_type_icon, stroke_icon};
use crate::tokens::{
    Palette, format_relative_age, incomplete_snapshot_note, row_background, status_pill_colors,
    user_avatar_bg, user_initials,
};
use chrono::{DateTime, Utc};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Bounds, Context, Entity, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    ParentElement, PathBuilder, Pixels, Point, Rgba, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, point, px, size,
};
use gpui_component::Sizable;
use gpui_component::input::{Input, InputState};
use rusty_jira_application::{CrossProjectRelatives, MissingParent, RelativesLookup};
use rusty_jira_domain::*;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

mod connection_graph;
pub use connection_graph::*;

#[derive(Debug, Clone, Default)]
pub struct HierarchyState {
    pub project_key: Option<ProjectKey>,
    pub project_name: String,
    /// The project's own issues. Set with [`HierarchyState::set_issues`] or
    /// [`HierarchyState::set_hierarchy`], which rebuild `index` to match.
    issues: Vec<Issue>,
    /// Issues in other projects that `issues` refer to: parents they name and children of
    /// their epics. Set with [`HierarchyState::set_hierarchy`].
    relatives: Vec<Issue>,
    /// How the relatives' lookups went, without their issues: with the parents in other
    /// projects that `issues` name and that are not in `relatives`, and why.
    relatives_lookup: CrossProjectRelatives,
    /// Parent and child lookups for `issues` followed by `relatives`.
    index: HierarchyIndex,
    pub fetched_at: Option<DateTime<Utc>>,
    /// Whether `issues` holds only the first part of the project's issues, cut off at the
    /// read's bound.
    pub incomplete: bool,
    pub expanded_epics: HashSet<IssueKey>,
    pub expanded_children: HashSet<IssueKey>,
    pub expand_no_epic: bool,
    /// Whether the "Parent in another project" group's rows are shown.
    pub expand_other_project: bool,
    pub selected_epic_key: Option<IssueKey>,
    pub selected_node_key: Option<IssueKey>,
    /// Scroll state of the tree pane's rows.
    pub tree_scroll: ScrollHandle,
    /// Scroll state of the graph canvas.
    pub graph_scroll: ScrollHandle,
    /// The graph offset the user chose, and the epic it was for, as of the last
    /// [`HierarchyState::keep_graph_scroll`].
    graph_scroll_kept: Option<(Option<IssueKey>, Point<Pixels>)>,
    /// Set by [`HierarchyState::reveal`]; the next render scrolls the selected row into view and
    /// clears it.
    pub scroll_to_selected: Cell<bool>,
    /// What the keyboard is on in the graph pane, for the issue named: a card of its connection
    /// graph, or a row of its links under the epic graph. Only counts while that issue is
    /// selected and the graph it belongs to is drawn.
    graph_cursor: Option<(IssueKey, GraphCursor)>,
    /// Set when the graph cursor moves; the next render scrolls its card into view and clears
    /// it.
    pub scroll_to_cursor: Cell<bool>,
    /// Where the card or link at the graph cursor was drawn, for a menu opened on it from the
    /// keyboard.
    pub link_menu_anchor: Rc<Cell<Option<Point<Pixels>>>>,
}

/// Where the graph cursor is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GraphCursor {
    /// A row of the selected epic's links under the epic graph, in the order
    /// [`LinkGroups::in_order`] lists them.
    Row(usize),
    /// The connection graph card with this id.
    Card(String),
}

/// What Enter, a click or the menu key acts on at the graph cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphTarget {
    /// The issue it opens.
    pub key: IssueKey,
    /// Its summary, when known.
    pub summary: Option<String>,
    /// For an "N more" card, what it stands for, as "7 more relates to links": it opens `key`,
    /// whose tab lists them all, and has no menu of its own.
    pub stands_for: Option<String>,
}

impl GraphTarget {
    /// The issue `key`, as a tree row or an epic graph card names it.
    pub fn of(key: IssueKey) -> Self {
        Self {
            key,
            summary: None,
            stands_for: None,
        }
    }
}

/// What a connection graph card says, in words: colour only repeats it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardText {
    /// The issue's key; `None` on an "N more" card.
    pub key: Option<IssueKey>,
    /// The issue's type, when loaded.
    pub issue_type: Option<IssueType>,
    pub summary: String,
    /// The status's name, when known, and its category, when loaded.
    pub status: Option<String>,
    pub category: Option<StatusCategory>,
    /// "not loaded", why a parent was not loaded, and "other project", as apply.
    pub marks: Vec<String>,
    /// What assistive technology announces for the card.
    pub aria_label: String,
}

/// Where [`HierarchyState::reveal`] found an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reveal {
    /// The issue is an epic, or sits under one; its epic is shown in the graph.
    InEpic,
    /// The issue sits under `epic`, an epic in another project, which is shown in the tree
    /// and the graph.
    UnderOtherProjectEpic { epic: IssueKey },
    /// The issue has no epic and is listed in the "No epic" group.
    NoEpic,
    /// The issue sits under `parent`, an issue in another project, which the hierarchy does
    /// not load: directly, or `via` its own parent in this project. It is listed in the
    /// "Parent in another project" group.
    ParentInOtherProject {
        parent: IssueKey,
        via: Option<IssueKey>,
    },
    /// The issue has no epic among the loaded issues because `parent`, an issue in this
    /// project, was not loaded, as when the load was cut off: directly, or `via` its own
    /// parent. It is listed in the "No epic" group.
    ParentNotLoaded {
        parent: IssueKey,
        via: Option<IssueKey>,
    },
    /// The issue is not among the issues loaded for the hierarchy.
    NotLoaded,
}

impl HierarchyState {
    /// Selects and expands the first epic, and its first child, unless something is already
    /// selected, as on a reload of the hierarchy shown.
    pub fn seed_defaults(&mut self) {
        if self.selected_epic_key.is_some() || self.selected_node_key.is_some() {
            return;
        }
        let Some(first) = self.epics().first().map(|e| e.key.clone()) else {
            return;
        };
        self.selected_epic_key = Some(first.clone());
        self.expanded_epics.insert(first.clone());
        // Default select first child if available, else the epic itself
        let children: Vec<IssueKey> = self
            .children_of(&first)
            .into_iter()
            .map(|c| c.key.clone())
            .collect();
        if let Some(first_child) = children.first() {
            self.selected_node_key = Some(first_child.clone());
            self.expanded_children.extend(children);
        } else {
            self.selected_node_key = Some(first);
        }
    }

    /// Selects `key` in the tree, expanding the rows above it and showing its epic in the
    /// graph, or no epic when it has none, and asks the next render to scroll it into view.
    pub fn reveal(&mut self, key: &IssueKey) -> Reveal {
        let Some(issue) = self.issue(key) else {
            return Reveal::NotLoaded;
        };
        if let Some(parent) = self.other_project_parent(key) {
            let via = issue.parent_key.clone().filter(|p| p != parent);
            let parent = parent.clone();
            self.expand_other_project = true;
            // Any epic drawn before is not this issue's.
            self.selected_epic_key = None;
            self.selected_node_key = Some(key.clone());
            self.scroll_to_selected.set(true);
            return Reveal::ParentInOtherProject { parent, via };
        }
        let parent = issue.parent_key.as_ref().and_then(|k| self.issue(k));
        let grandparent = parent
            .and_then(|p| p.parent_key.as_ref())
            .and_then(|k| self.issue(k));
        // The tree shows an epic, its children, and their children (sub-tasks).
        let (epic, expanded_child) = if is_epic(issue) {
            (Some(issue.key.clone()), None)
        } else {
            match (parent, grandparent) {
                (Some(p), _) if is_epic(p) => (Some(p.key.clone()), None),
                (Some(p), Some(g)) if is_epic(g) => (Some(g.key.clone()), Some(p.key.clone())),
                _ => (None, None),
            }
        };
        let outcome = match epic {
            Some(epic) => {
                let outcome =
                    if self.is_from_other_project(&epic) && !self.is_from_other_project(key) {
                        Reveal::UnderOtherProjectEpic { epic: epic.clone() }
                    } else {
                        Reveal::InEpic
                    };
                self.expanded_epics.insert(epic.clone());
                if let Some(child) = expanded_child {
                    self.expanded_children.insert(child);
                }
                self.selected_epic_key = Some(epic);
                outcome
            }
            None => {
                let outcome = match self.unloaded_parent(key) {
                    Some(parent) => Reveal::ParentNotLoaded {
                        parent: parent.clone(),
                        via: issue.parent_key.clone().filter(|p| p != parent),
                    },
                    None => Reveal::NoEpic,
                };
                self.expand_no_epic = true;
                // Any epic drawn before is not this issue's.
                self.selected_epic_key = None;
                outcome
            }
        };
        self.selected_node_key = Some(key.clone());
        self.scroll_to_selected.set(true);
        outcome
    }

    /// The issue in another project that loaded `key` sits under, directly or through its
    /// parent, when it is in the "Parent in another project" group.
    fn other_project_parent(&self, key: &IssueKey) -> Option<&IssueKey> {
        let at = *self.index.by_key.get(key)?;
        self.index
            .other_project
            .iter()
            .find(|(member, _)| *member == at)
            .map(|(_, parent)| parent)
    }

    /// The issue in this project that loaded `key` sits under, directly or through its parent,
    /// that was not loaded, when `key` is in the "No epic" group because of it.
    pub fn unloaded_parent(&self, key: &IssueKey) -> Option<&IssueKey> {
        let at = self.index.by_key.get(key)?;
        self.index.unloaded_parent.get(at)
    }

    /// Call before the graph pane is resized, as by hiding or showing the sidebar. A pane wide
    /// enough to need less scrolling pulls the graph's offset towards the start; this gives back
    /// the offset the user chose once the pane narrows again, unless they have since scrolled
    /// or changed epic.
    pub fn keep_graph_scroll(&mut self) {
        let current = self.graph_scroll.offset();
        let max = self.graph_scroll.max_offset();
        let wanted = match &self.graph_scroll_kept {
            Some((epic, wanted))
                if *epic == self.selected_epic_key
                    && point(
                        wanted.x.clamp(-max.x, px(0.0)),
                        wanted.y.clamp(-max.y, px(0.0)),
                    ) == current =>
            {
                *wanted
            }
            _ => current,
        };
        self.graph_scroll_kept = Some((self.selected_epic_key.clone(), wanted));
        // Drawing clamps this to what the resized pane can scroll.
        self.graph_scroll.set_offset(wanted);
    }

    pub fn expand_all(&mut self) {
        for issue in self.issues.iter().chain(&self.relatives) {
            if is_epic(issue) {
                self.expanded_epics.insert(issue.key.clone());
            } else if !issue.issue_type.subtask {
                self.expanded_children.insert(issue.key.clone());
            }
        }
        self.expand_no_epic = true;
        self.expand_other_project = true;
    }

    pub fn collapse_selected(&mut self) {
        let Some(sel) = self.selected_node_key.clone() else {
            return;
        };
        if !self.expanded_children.remove(&sel) {
            self.expanded_epics.remove(&sel);
        }
    }

    pub fn expand_selected(&mut self) {
        let Some(sel) = self.selected_node_key.clone() else {
            return;
        };
        if self.issue(&sel).is_some_and(is_epic) {
            self.expanded_epics.insert(sel.clone());
            self.selected_epic_key = Some(sel);
        } else {
            self.expanded_children.insert(sel);
        }
    }

    /// The project's own issues, as loaded.
    pub fn issues(&self) -> &[Issue] {
        &self.issues
    }

    /// The issues in other projects the project's issues refer to, as loaded.
    pub fn relatives(&self) -> &[Issue] {
        &self.relatives
    }

    /// Replaces the project's own issues with a newly loaded set, keeping the issues from other
    /// projects, and builds the parent and child lookups the tree and graph read, so drawing
    /// never searches the issues.
    pub fn set_issues(&mut self, issues: Vec<Issue>) {
        self.index = HierarchyIndex::build(&issues, &self.relatives);
        self.issues = issues;
    }

    /// Replaces the project's own issues and the issues in other projects they refer to with a
    /// newly loaded hierarchy, building the lookups once.
    pub fn set_hierarchy(&mut self, issues: Vec<Issue>, mut relatives: CrossProjectRelatives) {
        self.relatives = std::mem::take(&mut relatives.issues);
        self.relatives_lookup = relatives;
        self.set_issues(issues);
    }

    /// Replaces the loaded issue with `updated`'s key, if there is one, as when it has been
    /// read again after a change.
    pub fn replace_issue(&mut self, updated: Issue) {
        if let Some(&at) = self.index.by_key.get(&updated.key) {
            let mut issues = std::mem::take(&mut self.issues);
            match at.checked_sub(issues.len()) {
                None => issues[at] = updated,
                Some(other) => self.relatives[other] = updated,
            }
            self.set_issues(issues);
        }
    }

    /// The loaded issue with `key`, in this project or another, if any.
    pub fn issue(&self, key: &IssueKey) -> Option<&Issue> {
        self.index.by_key.get(key).map(|&at| self.nth(at))
    }

    /// The issue at `at` among the project's issues followed by the relatives.
    fn nth(&self, at: usize) -> &Issue {
        match at.checked_sub(self.issues.len()) {
            None => &self.issues[at],
            Some(other) => &self.relatives[other],
        }
    }

    /// Whether `key` is a loaded issue from another project.
    pub fn is_from_other_project(&self, key: &IssueKey) -> bool {
        self.index
            .by_key
            .get(key)
            .is_some_and(|&at| at >= self.issues.len())
    }

    /// Why `parent`, a parent in another project named by the project's issues, was not
    /// loaded, if it was looked up and not found.
    pub fn missing_parent(&self, parent: &IssueKey) -> Option<MissingParent> {
        self.relatives_lookup.missing_parents.get(parent).copied()
    }

    /// How many epics and issues of its own the project has, and how many issues from other
    /// projects are shown with them.
    pub fn counts(&self) -> HierarchyCounts {
        let epics = self
            .index
            .epics
            .iter()
            .filter(|&&at| at < self.issues.len())
            .count();
        HierarchyCounts {
            epics,
            issues: self.issues.len(),
            other_project: self.relatives.len(),
        }
    }

    /// What the row of `key` says besides its key, summary and status, in words: that it is
    /// from another project, or which parent it sits under that is not shown, and why.
    pub fn row_note(&self, key: &IssueKey) -> Option<String> {
        if self.is_from_other_project(key) {
            return Some(OTHER_PROJECT_MARK.to_owned());
        }
        let direct = |parent: &IssueKey| {
            self.issue(key)
                .is_some_and(|i| i.parent_key.as_ref() == Some(parent))
        };
        if let Some(parent) = self.other_project_parent(key) {
            let named = if direct(parent) {
                format!("parent {parent}")
            } else {
                format!("under {parent}")
            };
            return Some(match self.missing_parent(parent) {
                Some(why) => format!("{named} · {}", missing_parent_short(why)),
                None if self.issue(parent).is_some() => format!("{named} · no epic here"),
                None => named,
            });
        }
        self.unloaded_parent(key).map(|parent| {
            if direct(parent) {
                format!("parent {parent} not loaded")
            } else {
                format!("under {parent}, not loaded")
            }
        })
    }

    /// The note to show beside the tree about the issues from other projects: what could not
    /// be loaded and why, or how old the cached ones are offline. `None` when there is nothing
    /// to say.
    pub fn relatives_note(&self, now: DateTime<Utc>) -> Option<String> {
        relatives_note(&self.relatives_lookup, now)
    }

    /// The selected issue's links, in the order the graph lists them.
    fn selected_links(&self) -> Vec<&IssueLink> {
        self.selected_node_key
            .as_ref()
            .and_then(|key| self.issue(key))
            .map(|issue| group_links(&issue.links).in_order())
            .unwrap_or_default()
    }

    /// The issue the graph pane draws the connection graph for: the selected issue, when it is
    /// loaded and is not an epic. An epic gets the epic graph.
    pub fn connection_subject(&self) -> Option<&Issue> {
        self.selected_node_key
            .as_ref()
            .and_then(|key| self.issue(key))
            .filter(|issue| !is_epic(issue))
    }

    /// What the connection graph of `focus` is drawn from: its parent chain as far up as is
    /// loaded (the first parent not loaded ends it), its children and theirs, and its links.
    pub fn connection_input(&self, focus: &Issue) -> ConnectionInput {
        let mut parents: Vec<IssueKey> = Vec::new();
        let mut next = focus.parent_key.as_ref();
        while let Some(key) = next {
            if parents.len() == PARENT_CHAIN_MAX || key == &focus.key || parents.contains(key) {
                break;
            }
            parents.push(key.clone());
            next = self
                .issue(key)
                .and_then(|parent| parent.parent_key.as_ref());
        }
        let children = self
            .children_of(&focus.key)
            .into_iter()
            .map(|child| {
                let theirs = self
                    .children_of(&child.key)
                    .into_iter()
                    .map(|c| c.key.clone())
                    .collect();
                (child.key.clone(), theirs)
            })
            .collect();
        let links = group_links(&focus.links)
            .in_order()
            .into_iter()
            .map(|link| LinkInput {
                id: link.id.clone(),
                relation: link_label(link).to_owned(),
                target: link.target_key.clone(),
            })
            .collect();
        ConnectionInput {
            focus: focus.key.clone(),
            parents,
            children,
            links,
        }
    }

    /// The connection graph's subject and layout, when the connection graph is drawn.
    pub fn connection_layout(&self) -> Option<(&Issue, ConnectionLayout)> {
        let focus = self.connection_subject()?;
        Some((
            focus,
            compute_connection_graph_layout(&self.connection_input(focus)),
        ))
    }

    /// Whether `key` is in another project than the hierarchy's: by where it was loaded from,
    /// or, for an issue not loaded, by its key.
    fn in_other_project(&self, key: &IssueKey) -> bool {
        match self.issue(key) {
            Some(_) => self.is_from_other_project(key),
            None => self
                .project_key
                .as_ref()
                .is_some_and(|project| key.project_key().is_some_and(|p| p != *project)),
        }
    }

    /// What `card` of `focus`'s connection graph says: from the hierarchy's issue when it is
    /// loaded, and otherwise from what `focus` carries about it.
    pub fn card_text(&self, focus: &Issue, card: &ConnectionCard) -> CardText {
        let (key, relation) = match &card.role {
            CardRole::More { of, count } => {
                let (what, opens) = match of {
                    MoreOf::Links(relation) => {
                        (format!("{count} more {relation} links"), &focus.key)
                    }
                    MoreOf::Children => (format!("{count} more children"), &focus.key),
                    MoreOf::ChildrenOf(child) => {
                        (format!("{count} more children of {child}"), child)
                    }
                };
                return CardText {
                    key: None,
                    issue_type: None,
                    aria_label: format!(
                        "{what}, not drawn. Opens {opens} in a tab, which lists them all."
                    ),
                    summary: what,
                    status: None,
                    category: None,
                    marks: Vec::new(),
                };
            }
            CardRole::Focus(key) => (key, "Selected issue"),
            CardRole::Parent { key, .. } => (key, "parent"),
            CardRole::Child(key) | CardRole::Grandchild { key, .. } => (key, "child"),
            CardRole::Link {
                target, relation, ..
            } => (target, relation.as_str()),
        };
        let link = match &card.role {
            CardRole::Link { id, .. } => focus.links.iter().find(|l| &l.id == id),
            _ => None,
        };
        let loaded = self.issue(key);
        let mut marks = Vec::new();
        if loaded.is_none() {
            marks.push("not loaded".to_owned());
            if matches!(card.role, CardRole::Parent { .. })
                && let Some(why) = self.missing_parent(key)
            {
                marks.push(missing_parent_short(why).to_owned());
            }
        }
        if self.in_other_project(key) {
            marks.push(OTHER_PROJECT_MARK.to_owned());
        }
        let summary = match (loaded, link) {
            (Some(issue), _) => issue.summary.clone(),
            (None, Some(link)) => link.target_summary.clone(),
            (None, None) => String::new(),
        };
        let status = match (loaded, link) {
            (Some(issue), _) => Some(issue.status.name.clone()),
            (None, Some(link)) => link.target_status.clone(),
            (None, None) => None,
        };
        let named = if summary.is_empty() {
            format!("{relation} {key}")
        } else {
            format!("{relation} {key}: {summary}")
        };
        let aria_label = if marks.is_empty() {
            format!("{named}. Opens in a tab.")
        } else {
            format!("{named} ({}). Opens in a tab.", marks.join(", "))
        };
        CardText {
            key: Some(key.clone()),
            issue_type: loaded.map(|issue| issue.issue_type.clone()),
            summary,
            status,
            category: loaded.map(|issue| issue.status.category),
            marks,
            aria_label,
        }
    }

    /// Puts the graph cursor on the connection graph's focus card, or under the epic graph on
    /// the selected epic's first link. Says whether there is anything to be on.
    pub fn start_graph_cursor(&mut self) -> bool {
        let Some(key) = self.selected_node_key.clone() else {
            return false;
        };
        let cursor = if let Some((_, layout)) = self.connection_layout() {
            match layout.cards.first() {
                Some(card) => GraphCursor::Card(card.id.clone()),
                None => return false,
            }
        } else if self.selected_links().is_empty() {
            return false;
        } else {
            GraphCursor::Row(0)
        };
        self.graph_cursor = Some((key, cursor));
        self.scroll_to_cursor.set(true);
        true
    }

    /// Where the graph cursor is, if it is on the selected issue's graph as drawn.
    fn graph_cursor(&self) -> Option<&GraphCursor> {
        let (key, cursor) = self.graph_cursor.as_ref()?;
        if self.selected_node_key.as_ref() != Some(key) {
            return None;
        }
        let on_cards = self.connection_subject().is_some();
        match cursor {
            GraphCursor::Card(_) if on_cards => Some(cursor),
            GraphCursor::Row(_) if !on_cards => Some(cursor),
            _ => None,
        }
    }

    /// The row of the selected epic's links the graph cursor is on, if it is on one.
    fn graph_cursor_row(&self) -> Option<usize> {
        match self.graph_cursor()? {
            GraphCursor::Row(at) => Some(*at),
            GraphCursor::Card(_) => None,
        }
    }

    /// The id of the connection graph card the graph cursor is on, if it is on one.
    pub fn graph_cursor_card(&self) -> Option<&str> {
        match self.graph_cursor()? {
            GraphCursor::Card(id) => Some(id),
            GraphCursor::Row(_) => None,
        }
    }

    /// Moves the graph cursor: between cards by direction, or along the link rows, down and
    /// right to the next and up and left to the previous, stopping at either end.
    pub fn step_graph_cursor(&mut self, step: CardStep) {
        let next = match self.graph_cursor() {
            Some(GraphCursor::Card(id)) => {
                let Some((_, layout)) = self.connection_layout() else {
                    return;
                };
                let Some(at) = layout.position(id) else {
                    return;
                };
                GraphCursor::Card(layout.cards[step_card(&layout.cards, at, step)].id.clone())
            }
            Some(GraphCursor::Row(at)) => {
                let last = self.selected_links().len().saturating_sub(1);
                GraphCursor::Row(match step {
                    CardStep::Down | CardStep::Right => (at + 1).min(last),
                    CardStep::Up | CardStep::Left => at.saturating_sub(1),
                })
            }
            None => return,
        };
        if let Some((_, cursor)) = &mut self.graph_cursor {
            *cursor = next;
        }
        self.scroll_to_cursor.set(true);
    }

    /// What the graph cursor is on, if it is on something.
    pub fn graph_target_at_cursor(&self) -> Option<GraphTarget> {
        match self.graph_cursor()? {
            GraphCursor::Row(at) => {
                let link = *self.selected_links().get(*at)?;
                Some(GraphTarget {
                    key: link.target_key.clone(),
                    summary: Some(link.target_summary.clone()),
                    stands_for: None,
                })
            }
            GraphCursor::Card(id) => {
                let (focus, layout) = self.connection_layout()?;
                let card = layout.cards.iter().find(|card| &card.id == id)?;
                Some(self.card_target(focus, card))
            }
        }
    }

    /// What `card` of `focus`'s connection graph opens: its issue, or for an "N more" card the
    /// issue whose tab lists what it stands for.
    pub fn card_target(&self, focus: &Issue, card: &ConnectionCard) -> GraphTarget {
        let summary_of = |key: &IssueKey| self.issue(key).map(|issue| issue.summary.clone());
        match &card.role {
            CardRole::More { of, .. } => {
                let opens = match of {
                    MoreOf::ChildrenOf(child) => child,
                    MoreOf::Links(_) | MoreOf::Children => &focus.key,
                };
                GraphTarget {
                    key: opens.clone(),
                    summary: summary_of(opens),
                    stands_for: Some(self.card_text(focus, card).summary),
                }
            }
            CardRole::Link { id, target, .. } => GraphTarget {
                key: target.clone(),
                summary: summary_of(target).or_else(|| {
                    focus
                        .links
                        .iter()
                        .find(|l| &l.id == id)
                        .map(|l| l.target_summary.clone())
                }),
                stands_for: None,
            },
            CardRole::Focus(key)
            | CardRole::Parent { key, .. }
            | CardRole::Child(key)
            | CardRole::Grandchild { key, .. } => GraphTarget {
                key: key.clone(),
                summary: summary_of(key),
                stands_for: None,
            },
        }
    }

    /// The epic the epic graph draws: the selected issue when it is an epic, as when its node
    /// menu was opened from a card, otherwise the epic kept for the graph, otherwise the first.
    pub fn epic_drawn(&self) -> Option<&Issue> {
        let epic = |key: Option<&IssueKey>| key.and_then(|k| self.issue(k)).filter(|i| is_epic(i));
        epic(self.selected_node_key.as_ref())
            .or_else(|| epic(self.selected_epic_key.as_ref()))
            .or_else(|| self.epics().first().copied())
    }

    /// The epics, in load order.
    pub fn epics(&self) -> Vec<&Issue> {
        self.at(&self.index.epics)
    }

    /// The issues other than epics whose parent is `parent_key`, in load order.
    pub fn children_of(&self, parent_key: &IssueKey) -> Vec<&Issue> {
        self.index
            .children
            .get(parent_key)
            .map_or_else(Vec::new, |children| self.at(children))
    }

    /// The "No epic" group for the tree filter `filter`, or `None` when it has no rows to show.
    /// A filter keeps only the issues it matches, by their key, summary or the parent named on
    /// their row, and opens the group as it opens the epics.
    pub fn no_epic_group(&self, filter: &str) -> Option<NoEpicGroup<'_>> {
        let filter_q = filter.trim().to_lowercase();
        let issues: Vec<&Issue> = self
            .at(&self.index.no_epic)
            .into_iter()
            .filter(|i| {
                matches_tree_filter(i, &filter_q)
                    || self
                        .unloaded_parent(&i.key)
                        .is_some_and(|parent| key_matches(parent, &filter_q))
            })
            .collect();
        (!issues.is_empty()).then_some(NoEpicGroup {
            issues,
            open: self.expand_no_epic || !filter_q.is_empty(),
        })
    }

    /// The "Parent in another project" group for the tree filter `filter`, or `None` when it
    /// has no rows to show. A filter keeps only the issues it matches, by their key, summary or
    /// the parent named on their row, and opens the group as it opens the epics.
    pub fn other_project_group(&self, filter: &str) -> Option<OtherProjectGroup<'_>> {
        let filter_q = filter.trim().to_lowercase();
        let issues: Vec<(&Issue, &IssueKey)> = self
            .index
            .other_project
            .iter()
            .map(|(at, parent)| (self.nth(*at), parent))
            .filter(|(i, parent)| {
                matches_tree_filter(i, &filter_q) || key_matches(parent, &filter_q)
            })
            .collect();
        (!issues.is_empty()).then_some(OtherProjectGroup {
            issues,
            open: self.expand_other_project || !filter_q.is_empty(),
        })
    }

    /// The issues at `positions` in `issues`.
    fn at(&self, positions: &[usize]) -> Vec<&Issue> {
        positions.iter().map(|&at| self.nth(at)).collect()
    }

    /// Where the row of `key` is among the tree's rows for the tree filter `filter`, if it is
    /// shown.
    pub fn tree_row_index(&self, filter: &str, key: &IssueKey) -> Option<usize> {
        self.tree_rows(filter).iter().position(|row| match row {
            TreeRow::Epic { issue, .. }
            | TreeRow::Child { issue, .. }
            | TreeRow::SubTask { issue, .. }
            | TreeRow::OtherProject { issue, .. }
            | TreeRow::NoEpic { issue } => &issue.key == key,
            TreeRow::OtherProjectHeader { .. } | TreeRow::NoEpicHeader { .. } => false,
        })
    }

    /// The tree's rows, top to bottom, for the tree filter `filter`: what
    /// [`render_hierarchy_panes`] draws and the selection keys step through.
    fn tree_rows(&self, filter: &str) -> Vec<TreeRow<'_>> {
        let filter_q = filter.trim().to_lowercase();
        let filtering = !filter_q.is_empty();
        let matches = |issue: &Issue| matches_tree_filter(issue, &filter_q);
        let mut rows = Vec::new();
        for epic in self.epics() {
            let kids = self.children_of(&epic.key);
            let any_kid_matches = kids
                .iter()
                .any(|k| matches(k) || self.children_of(&k.key).iter().any(|s| matches(s)));
            if !matches(epic) && !any_kid_matches {
                continue;
            }
            let open = self.expanded_epics.contains(&epic.key) || filtering;
            rows.push(TreeRow::Epic { issue: epic, open });
            if !open {
                continue;
            }
            for kid in kids {
                let subs = self.children_of(&kid.key);
                if !matches(kid) && !subs.iter().any(|s| matches(s)) {
                    continue;
                }
                let kid_open = self.expanded_children.contains(&kid.key) || filtering;
                rows.push(TreeRow::Child {
                    issue: kid,
                    epic: &epic.key,
                    open: (!subs.is_empty()).then_some(kid_open),
                });
                if kid_open {
                    rows.extend(subs.into_iter().filter(|s| matches(s)).map(|s| {
                        TreeRow::SubTask {
                            issue: s,
                            epic: &epic.key,
                        }
                    }));
                }
            }
        }
        if let Some(group) = self.other_project_group(filter) {
            rows.push(TreeRow::OtherProjectHeader {
                count: group.issues.len(),
                open: group.open,
            });
            if group.open {
                rows.extend(
                    group
                        .issues
                        .into_iter()
                        .map(|(issue, _)| TreeRow::OtherProject { issue }),
                );
            }
        }
        if let Some(group) = self.no_epic_group(filter) {
            rows.push(TreeRow::NoEpicHeader {
                count: group.issues.len(),
                open: group.open,
            });
            if group.open {
                rows.extend(
                    group
                        .issues
                        .into_iter()
                        .map(|issue| TreeRow::NoEpic { issue }),
                );
            }
        }
        rows
    }

    /// The tree's issue rows, top to bottom, for the tree filter `filter`, each with the epic
    /// it sits under.
    fn shown_rows(&self, filter: &str) -> Vec<(IssueKey, Option<IssueKey>)> {
        self.tree_rows(filter)
            .into_iter()
            .filter_map(|row| match row {
                TreeRow::Epic { issue, .. } => Some((issue.key.clone(), Some(issue.key.clone()))),
                TreeRow::Child { issue, epic, .. } | TreeRow::SubTask { issue, epic } => {
                    Some((issue.key.clone(), Some(epic.clone())))
                }
                TreeRow::OtherProject { issue, .. } | TreeRow::NoEpic { issue } => {
                    Some((issue.key.clone(), None))
                }
                TreeRow::OtherProjectHeader { .. } | TreeRow::NoEpicHeader { .. } => None,
            })
            .collect()
    }

    /// The keys of the tree's issue rows, top to bottom, for the tree filter `filter`.
    pub fn shown_row_keys(&self, filter: &str) -> Vec<IssueKey> {
        self.shown_rows(filter)
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    }

    /// Selects the tree row after the selected one, or before it when `forward` is false,
    /// staying put at either end, and scrolls it into view. A selection that is not shown moves
    /// to the first row. The graph shows the new row's epic, if it has one.
    pub fn step_selection(&mut self, filter: &str, forward: bool) {
        let rows = self.shown_rows(filter);
        let current = self
            .selected_node_key
            .as_ref()
            .and_then(|sel| rows.iter().position(|(key, _)| key == sel));
        let next = match current {
            Some(at) if forward => (at + 1).min(rows.len().saturating_sub(1)),
            Some(at) => at.saturating_sub(1),
            None => 0,
        };
        let Some((key, epic)) = rows.into_iter().nth(next) else {
            return;
        };
        if epic.is_some() {
            self.selected_epic_key = epic;
        }
        self.selected_node_key = Some(key);
        self.scroll_to_selected.set(true);
    }
}

/// The parent and child lookups of a loaded hierarchy, built once per load by
/// [`HierarchyState::set_issues`]. Positions index the state's `issues` followed by its
/// `relatives`. Only the project's own issues are put in the groups at the foot of the tree.
#[derive(Debug, Clone, Default)]
struct HierarchyIndex {
    /// Each issue's position, by key.
    by_key: HashMap<IssueKey, usize>,
    /// The epics' positions, in load order.
    epics: Vec<usize>,
    /// The positions of the issues other than epics under each parent, by the parent's key, in
    /// load order.
    children: HashMap<IssueKey, Vec<usize>>,
    /// The positions of the issues with no epic above them, in load order: not epics, not
    /// directly under an epic, not under an issue that is, and not in `other_project`.
    no_epic: Vec<usize>,
    /// The positions of the issues other than epics under an issue in another project, in
    /// load order, each with that issue's key: their parent was not loaded and its key names
    /// another project, or their parent is such an issue. A parent in this project that was
    /// not loaded, as when the load was cut off, is not taken to be elsewhere.
    other_project: Vec<(usize, IssueKey)>,
    /// For the issues in `no_epic` that are there because an issue in this project above
    /// them was not loaded (their parent, or their parent's parent), that issue's key, by the
    /// issue's position.
    unloaded_parent: HashMap<usize, IssueKey>,
}

impl HierarchyIndex {
    fn build(issues: &[Issue], relatives: &[Issue]) -> Self {
        note_full_scan();
        let mut index = Self::default();
        let mut epic_keys: HashSet<&IssueKey> = HashSet::new();
        let own = issues.len();
        for (at, issue) in issues.iter().chain(relatives).enumerate() {
            if index.by_key.contains_key(&issue.key) {
                continue;
            }
            index.by_key.insert(issue.key.clone(), at);
            if is_epic(issue) {
                index.epics.push(at);
                epic_keys.insert(&issue.key);
            } else if let Some(parent) = &issue.parent_key {
                index.children.entry(parent.clone()).or_default().push(at);
            }
        }
        note_full_scan();
        // Any issue, epics included, directly under a loaded epic.
        let under_epic = |issue: &Issue| {
            issue
                .parent_key
                .as_ref()
                .is_some_and(|p| epic_keys.contains(p))
        };
        // Whether `key` is one of the project's own loaded issues.
        let is_own = |key: &IssueKey| index.by_key.get(key).is_some_and(|&at| at < own);
        // The parent of `issue` when it is not one of the project's issues and its key names
        // another project, whether it was loaded from there or not.
        let parent_elsewhere = |issue: &Issue| {
            issue
                .parent_key
                .as_ref()
                .filter(|p| !is_own(p) && p.project_key() != issue.key.project_key())
                .cloned()
        };
        let nth = |at: usize| match at.checked_sub(own) {
            None => &issues[at],
            Some(other) => &relatives[other],
        };
        // The parent of `issue` when it was not loaded.
        let unloaded = |issue: &Issue| {
            issue
                .parent_key
                .as_ref()
                .filter(|p| !index.by_key.contains_key(*p))
                .cloned()
        };
        let mut no_epic = Vec::new();
        let mut other_project = Vec::new();
        let mut unloaded_parent = HashMap::new();
        for (at, issue) in issues.iter().enumerate() {
            if is_epic(issue) || under_epic(issue) {
                continue;
            }
            let parent = issue
                .parent_key
                .as_ref()
                .and_then(|p| index.by_key.get(p))
                .map(|&parent| nth(parent));
            if parent.is_some_and(under_epic) {
                continue;
            }
            let own_parent = parent.filter(|p| is_own(&p.key));
            let elsewhere =
                parent_elsewhere(issue).or_else(|| own_parent.and_then(parent_elsewhere));
            if let Some(elsewhere) = elsewhere {
                other_project.push((at, elsewhere));
            } else {
                no_epic.push(at);
                if let Some(missing) = unloaded(issue).or_else(|| parent.and_then(unloaded)) {
                    unloaded_parent.insert(at, missing);
                }
            }
        }
        index.no_epic = no_epic;
        index.other_project = other_project;
        index.unloaded_parent = unloaded_parent;
        index
    }
}

/// One row of the hierarchy tree.
#[derive(Debug, Clone, Copy)]
enum TreeRow<'a> {
    /// An epic, open when its children are shown.
    Epic { issue: &'a Issue, open: bool },
    /// An issue under `epic`; `open` is whether its sub-tasks are shown, `None` with none.
    Child {
        issue: &'a Issue,
        epic: &'a IssueKey,
        open: Option<bool>,
    },
    /// A sub-task of a child of `epic`.
    SubTask {
        issue: &'a Issue,
        epic: &'a IssueKey,
    },
    /// The "Parent in another project" group's heading, with how many of its issues the filter
    /// shows.
    OtherProjectHeader { count: usize, open: bool },
    /// An issue in the "Parent in another project" group; its row names the parent.
    OtherProject { issue: &'a Issue },
    /// The "No epic" group's heading, with how many of its issues the filter shows.
    NoEpicHeader { count: usize, open: bool },
    /// An issue in the "No epic" group.
    NoEpic { issue: &'a Issue },
}

#[cfg(test)]
thread_local! {
    /// How many passes over a hierarchy's issues this thread has made, for tests that check
    /// building and drawing a hierarchy stays linear.
    static FULL_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts one pass over all of a hierarchy's issues (tests only).
fn note_full_scan() {
    #[cfg(test)]
    FULL_SCANS.with(|scans| scans.set(scans.get() + 1));
}

/// The passes over a hierarchy's issues this thread has made so far.
#[cfg(test)]
pub(crate) fn full_scans() -> usize {
    FULL_SCANS.with(std::cell::Cell::get)
}

/// The "No epic" group as the tree shows it for a filter.
#[derive(Debug)]
pub struct NoEpicGroup<'a> {
    /// The issues without an epic that match the filter, in load order.
    pub issues: Vec<&'a Issue>,
    /// Whether the group's rows are shown.
    pub open: bool,
}

/// The "Parent in another project" group as the tree shows it for a filter.
#[derive(Debug)]
pub struct OtherProjectGroup<'a> {
    /// The issues under a parent in another project that match the filter, in load order,
    /// each with that parent's key.
    pub issues: Vec<(&'a Issue, &'a IssueKey)>,
    /// Whether the group's rows are shown.
    pub open: bool,
}

/// The 20 px dot grid's points (§1.1), in graph coordinates, for a graph `width` by `height`.
/// Only the points inside the visible part, from `visible_min` to `visible_max` in graph
/// coordinates, are returned.
pub fn visible_grid_dots(
    width: f32,
    height: f32,
    visible_min: (f32, f32),
    visible_max: (f32, f32),
) -> Vec<(f32, f32)> {
    const FIRST: f32 = 10.0;
    const STEP: f32 = 20.0;
    const DOT: f32 = 1.5;
    if visible_max.0 <= visible_min.0 || visible_max.1 <= visible_min.1 {
        return Vec::new();
    }
    // The grid points along one axis whose dot overlaps `min..max`, and lies before `end`.
    let axis = |min: f32, max: f32, end: f32| {
        let first = ((min - DOT - FIRST) / STEP).floor().max(0.0) as usize;
        (first..)
            .map(|k| FIRST + k as f32 * STEP)
            .skip_while(move |&p| p + DOT <= min)
            .take_while(move |&p| p < max.min(end))
    };
    let xs: Vec<f32> = axis(visible_min.0, visible_max.0, width).collect();
    axis(visible_min.1, visible_max.1, height)
        .flat_map(|y| xs.iter().map(move |&x| (x, y)))
        .collect()
}

/// Whether `issue` is shown for the lower-cased tree filter `filter_q`: by key or summary.
fn matches_tree_filter(issue: &Issue, filter_q: &str) -> bool {
    key_matches(&issue.key, filter_q) || issue.summary.to_lowercase().contains(filter_q)
}

/// Whether `key` matches the lower-cased tree filter `filter_q`.
fn key_matches(key: &IssueKey, filter_q: &str) -> bool {
    filter_q.is_empty() || key.as_str().to_lowercase().contains(filter_q)
}

/// The tree header's counts: the project's own epics and issues, and those from other
/// projects shown with them.
fn counts_label(counts: HierarchyCounts) -> String {
    let own = format!("{} epics · {} issues", counts.epics, counts.issues);
    if counts.other_project == 0 {
        own
    } else {
        format!("{own} · {} from other projects", counts.other_project)
    }
}

/// An issue's links as the graph lists them: what blocks it, what it blocks, and the rest.
pub struct LinkGroups<'a> {
    pub blocked_by: Vec<&'a IssueLink>,
    pub blocks: Vec<&'a IssueLink>,
    pub others: Vec<&'a IssueLink>,
}

impl<'a> LinkGroups<'a> {
    /// The links in the order they are listed and stepped through.
    pub fn in_order(&self) -> Vec<&'a IssueLink> {
        self.blocked_by
            .iter()
            .chain(&self.blocks)
            .chain(&self.others)
            .copied()
            .collect()
    }
}

/// Sorts `links` into [`LinkGroups`], keeping their order within each group.
pub fn group_links(links: &[IssueLink]) -> LinkGroups<'_> {
    let mut groups = LinkGroups {
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        others: Vec::new(),
    };
    for link in links {
        if link.relation.eq_ignore_ascii_case("blocks") {
            groups.blocks.push(link);
        } else if link.relation.to_ascii_lowercase().contains("blocked by") {
            groups.blocked_by.push(link);
        } else {
            groups.others.push(link);
        }
    }
    groups
}

/// How a link is labelled: its relation, in Jira's words, as the issue's Linked issues list
/// shows it.
pub fn link_label(link: &IssueLink) -> &str {
    &link.relation
}

/// What assistive technology announces for a link's row, which opens its issue.
pub fn link_aria_label(link: &IssueLink) -> String {
    format!(
        "{} {}: {}. Opens in a tab.",
        link_label(link),
        link.target_key,
        link.target_summary
    )
}

/// The words that mark a row, card or panel as showing an issue from another project, so it
/// is not told by colour alone.
pub const OTHER_PROJECT_MARK: &str = "other project";

/// How many epics and issues of its own a hierarchy has, and how many from other projects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HierarchyCounts {
    pub epics: usize,
    pub issues: usize,
    pub other_project: usize,
}

/// Why a parent in another project was not loaded, in a few words for a tree row.
pub fn missing_parent_short(why: MissingParent) -> &'static str {
    match why {
        MissingParent::NotFound => "not found",
        MissingParent::Refused => "Jira would not look it up",
        MissingParent::OverLimit => "not looked up",
        MissingParent::LookupFailed => "lookup failed",
        MissingParent::NotCached => "not cached",
    }
}

/// Why a parent in another project was not loaded, in a sentence's clause.
pub fn missing_parent_reason(why: MissingParent) -> &'static str {
    match why {
        MissingParent::NotFound => {
            "Jira did not return it: it may have been deleted or moved, or you may not be \
             allowed to see it"
        }
        MissingParent::Refused => {
            "Jira would not look it up: it may not exist, or you may not be allowed to see it"
        }
        MissingParent::OverLimit => "there were more parents than the hierarchy looks up",
        MissingParent::LookupFailed => "looking it up failed",
        MissingParent::NotCached => "it is not in this device's cache",
    }
}

/// What the hierarchy says about the issues from other projects `relatives` describes, as of
/// `now`: what could not be loaded and why, or, offline, how old the cached ones are. `None`
/// when everything asked for was loaded.
pub fn relatives_note(relatives: &CrossProjectRelatives, now: DateTime<Utc>) -> Option<String> {
    let mut parts = Vec::new();
    if relatives.from_cache {
        match relatives.cached_as_of {
            Some(as_of) => parts.push(format!(
                "Offline: issues from other projects are from this device's cache, {} old; \
                 any not cached are named only.",
                format_relative_age(as_of, now)
            )),
            // Said only when the hierarchy names one: most projects refer to none.
            None if !relatives.missing_parents.is_empty() => parts.push(
                "Offline: parents in other projects are named only, as none is cached.".to_owned(),
            ),
            None => {}
        }
    }
    for (what, lookup) in [
        ("parents", &relatives.parents),
        ("children", &relatives.children),
    ] {
        match lookup {
            RelativesLookup::Failed(error) => parts.push(format!(
                "The {what} in other projects could not be loaded: {}.",
                lookup_failure(error)
            )),
            RelativesLookup::Capped => parts.push(format!(
                "Only the first {what} in other projects are shown; there are more."
            )),
            RelativesLookup::NotNeeded | RelativesLookup::Complete => {}
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Why a lookup of issues in other projects failed, in a clause.
fn lookup_failure(error: &JiraError) -> String {
    match error {
        JiraError::RateLimited {
            retry_after_secs: Some(secs),
        } => format!("Jira asked to wait {secs} s"),
        JiraError::RateLimited { .. } => "Jira is limiting requests".to_owned(),
        JiraError::Unauthorized(_) => "Jira did not accept the sign-in".to_owned(),
        JiraError::Forbidden(_) => "Jira refused access".to_owned(),
        JiraError::Transient { .. } => "Jira did not answer in time".to_owned(),
        JiraError::UnreadableResponse(_) => "Jira's answer could not be read".to_owned(),
        JiraError::Offline { .. } => "offline".to_owned(),
        _ => "Jira refused the search".to_owned(),
    }
}

/// Whether `issue` is an epic, by its type's hierarchy level (see [`IssueType::is_epic`]).
pub fn is_epic(issue: &Issue) -> bool {
    issue.issue_type.is_epic()
}

// -----------------------------------------------------------------------------
// Exact Graph Geometry Engine (§2.5 Table)
// -----------------------------------------------------------------------------

pub const EPIC_W: f32 = 260.0;
pub const EPIC_H: f32 = 72.0;
pub const EPIC_TOP: f32 = 40.0;
pub const BUS_Y: f32 = 144.0;
pub const CHILD_W: f32 = 150.0;
pub const CHILD_H: f32 = 76.0;
pub const CHILD_TOP: f32 = 176.0;
pub const CHILD_GAP: f32 = 36.0;
pub const SUB_W: f32 = 112.0;
pub const SUB_H: f32 = 32.0;
pub const SUB_TOP_BASE: f32 = 272.0;
pub const SUB_ROW_STEP: f32 = 42.0;
pub const SUB_LEFT_OFFSET: f32 = 22.0;
pub const SUB_RAIL_OFFSET: f32 = 10.0;
pub const BLOCK_LANE_X_OFFSET: f32 = 142.0;
pub const ADJACENT_BLOCK_Y: f32 = CHILD_TOP + 50.0; // 226.0

#[derive(Debug, Clone)]
pub struct ChildCardPos {
    pub key: IssueKey,
    pub left: f32,
    pub top: f32,
}

#[derive(Debug, Clone)]
pub struct SubCardPos {
    pub key: IssueKey,
    pub parent_index: usize,
    pub left: f32,
    pub top: f32,
}

#[derive(Debug, Clone)]
pub enum BlockEdgeGeometry {
    /// Adjacent left-to-right block: straight horizontal line at y = 226.
    Adjacent { x1: f32, x2: f32, y: f32 },
    /// Non-adjacent or right-to-left block: routed via lane below sub-tasks at x = left + 142.
    Routed {
        src_x: f32,
        dst_x: f32,
        card_bottom_y: f32,
        lane_y: f32,
    },
}

#[derive(Debug, Clone)]
pub struct EpicGraphLayout {
    pub width: f32,
    pub height: f32,
    pub epic_left: f32,
    pub epic_center_x: f32,
    pub children: Vec<ChildCardPos>,
    pub subtasks: Vec<SubCardPos>,
    pub tree_segments: Vec<((f32, f32), (f32, f32))>,
    pub block_edges: Vec<BlockEdgeGeometry>,
}

/// Computes exact logical-pixel coordinates for an epic's child cards, sub-tasks,
/// tree lines, sub-task rails, and intra-epic blocking arrows per §2.5.
pub fn compute_epic_graph_layout(
    child_keys: &[IssueKey],
    subtasks_by_child: &[Vec<IssueKey>],
    intra_epic_blocks: &[(usize, usize)],
) -> EpicGraphLayout {
    let n = child_keys.len();
    let row_w = if n == 0 {
        0.0
    } else {
        n as f32 * CHILD_W + (n - 1) as f32 * CHILD_GAP
    };
    let width = (row_w + 56.0).max(700.0);
    let epic_center_x = width / 2.0;
    let epic_left = epic_center_x - EPIC_W / 2.0;
    let x0 = (width - row_w) / 2.0;

    let mut tree_segments: Vec<((f32, f32), (f32, f32))> = Vec::new();
    let mut children = Vec::with_capacity(n);
    let mut subtasks = Vec::new();
    let mut max_sub_count = 0usize;

    if n > 0 {
        // Stem from epic bottom-centre (y = 112) down to bus (y = 144)
        tree_segments.push(((epic_center_x, EPIC_TOP + EPIC_H), (epic_center_x, BUS_Y)));
        let first_cx = x0 + CHILD_W / 2.0;
        let last_cx = x0 + row_w - CHILD_W / 2.0;
        if n > 1 {
            tree_segments.push(((first_cx, BUS_Y), (last_cx, BUS_Y)));
        }
    }

    for (i, key) in child_keys.iter().enumerate() {
        let left = x0 + i as f32 * (CHILD_W + CHILD_GAP);
        let cx = left + CHILD_W / 2.0;
        tree_segments.push(((cx, BUS_Y), (cx, CHILD_TOP)));
        children.push(ChildCardPos {
            key: key.clone(),
            left,
            top: CHILD_TOP,
        });

        let subs = subtasks_by_child.get(i).map(Vec::as_slice).unwrap_or(&[]);
        if !subs.is_empty() {
            max_sub_count = max_sub_count.max(subs.len());
            let rail_x = left + SUB_RAIL_OFFSET;
            let last_y = SUB_TOP_BASE + (subs.len() - 1) as f32 * SUB_ROW_STEP + SUB_H / 2.0;
            tree_segments.push(((rail_x, CHILD_TOP + CHILD_H), (rail_x, last_y)));

            for (j, sk) in subs.iter().enumerate() {
                let top = SUB_TOP_BASE + j as f32 * SUB_ROW_STEP;
                let cy = top + SUB_H / 2.0;
                tree_segments.push(((rail_x, cy), (left + SUB_LEFT_OFFSET, cy)));
                subtasks.push(SubCardPos {
                    key: sk.clone(),
                    parent_index: i,
                    left: left + SUB_LEFT_OFFSET,
                    top,
                });
            }
        }
    }

    let content_bottom = if max_sub_count == 0 {
        CHILD_TOP + CHILD_H
    } else {
        SUB_TOP_BASE + (max_sub_count - 1) as f32 * SUB_ROW_STEP + SUB_H
    };

    let mut block_edges = Vec::new();
    let mut routed_lane = 0usize;
    let mut last_lane_y = content_bottom;

    for &(src, dst) in intra_epic_blocks {
        if src >= n || dst >= n || src == dst {
            continue;
        }
        let src_left = children[src].left;
        let dst_left = children[dst].left;
        if dst == src + 1 {
            block_edges.push(BlockEdgeGeometry::Adjacent {
                x1: src_left + CHILD_W,
                x2: dst_left - 1.0,
                y: ADJACENT_BLOCK_Y,
            });
        } else {
            let lane_y = content_bottom + 16.0 + 12.0 * routed_lane as f32;
            routed_lane += 1;
            last_lane_y = lane_y;
            block_edges.push(BlockEdgeGeometry::Routed {
                src_x: src_left + BLOCK_LANE_X_OFFSET,
                dst_x: dst_left + BLOCK_LANE_X_OFFSET,
                card_bottom_y: CHILD_TOP + CHILD_H,
                lane_y,
            });
        }
    }

    let height = last_lane_y + 28.0;

    EpicGraphLayout {
        width,
        height,
        epic_left,
        epic_center_x,
        children,
        subtasks,
        tree_segments,
        block_edges,
    }
}

/// Renders Screen 5: (left Issue Tree pane, right Epic Graph + Bottom Detail pane).
#[allow(clippy::too_many_arguments)]
pub fn render_hierarchy_panes<V: 'static>(
    state: &HierarchyState,
    tree_filter_input: &Entity<InputState>,
    tree_filter_text: &str,
    tree_focus_handle: &FocusHandle,
    links_focus_handle: &FocusHandle,
    links_focused: bool,
    pal: &Palette,
    dark: bool,
    stripes: ZebraStripes,
    cx: &mut Context<V>,
    on_select_epic: impl Fn(IssueKey, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_toggle_epic: impl Fn(IssueKey, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_toggle_child: impl Fn(IssueKey, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_select_node: impl Fn(IssueKey, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_toggle_no_epic: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_toggle_other_project: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_expand_all: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_open_in_tab: impl Fn(IssueKey, String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_node_menu: impl Fn(GraphTarget, Point<Pixels>, &mut V, &mut Window, &mut Context<V>)
    + Clone
    + 'static,
) -> (AnyElement, AnyElement) {
    let mono = mono_font(cx);
    let links_focus = LinksFocus {
        handle: links_focus_handle,
        cursor: links_focused.then(|| state.graph_cursor_row()).flatten(),
        project: state.project_key.as_ref(),
        menu_anchor: state.link_menu_anchor.clone(),
    };

    // -------------------------------------------------------------------------
    // Left Issue Tree Pane (380 px basis)
    // -------------------------------------------------------------------------
    let mut tree_rows = div()
        .id("hierarchy-tree-scroll")
        .debug_selector(|| "hierarchy-tree-scroll".to_owned())
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&state.tree_scroll)
        .p(px(6.0))
        .flex()
        .flex_col()
        .gap(px(1.0));

    // Scrolls a revealed selection into view.
    let scroll_pending = state.scroll_to_selected.replace(false);
    let is_selected = |key: &IssueKey| state.selected_node_key.as_ref() == Some(key);

    for (row_ix, row) in state.tree_rows(tree_filter_text).into_iter().enumerate() {
        let row_key = match row {
            TreeRow::Epic { issue, .. }
            | TreeRow::Child { issue, .. }
            | TreeRow::SubTask { issue, .. }
            | TreeRow::OtherProject { issue, .. }
            | TreeRow::NoEpic { issue } => Some(&issue.key),
            TreeRow::OtherProjectHeader { .. } | TreeRow::NoEpicHeader { .. } => None,
        };
        if scroll_pending && row_key.is_some_and(is_selected) {
            state.tree_scroll.scroll_to_item(row_ix);
        }
        let background =
            |selected| row_background(row_ix, selected, None, pal.bg_list, stripes, pal);
        tree_rows = tree_rows.child(match row {
            TreeRow::Epic { issue: epic, open } => {
                let ek = epic.key.clone();
                let sel_epic_cb = on_select_epic.clone();
                let tog_epic_cb = on_toggle_epic.clone();
                tree_row(
                    SharedString::from(format!("tr-epic-{}", epic.key)),
                    1,
                    epic,
                    is_selected(&epic.key),
                    background(is_selected(&epic.key)),
                    Some(open),
                    state.row_note(&epic.key),
                    pal,
                    dark,
                    &mono,
                    node_menu_listener(GraphTarget::of(epic.key.clone()), on_node_menu.clone(), cx),
                    cx.listener(move |this, _, window, cx| {
                        tog_epic_cb(ek.clone(), this, window, cx);
                        sel_epic_cb(ek.clone(), this, window, cx);
                    }),
                )
            }
            TreeRow::Child {
                issue: kid, open, ..
            } => {
                let kk = kid.key.clone();
                let has_subs = open.is_some();
                let sel_node_cb = on_select_node.clone();
                let tog_child_cb = on_toggle_child.clone();
                tree_row(
                    SharedString::from(format!("tr-kid-{}", kid.key)),
                    2,
                    kid,
                    is_selected(&kid.key),
                    background(is_selected(&kid.key)),
                    open,
                    state.row_note(&kid.key),
                    pal,
                    dark,
                    &mono,
                    node_menu_listener(GraphTarget::of(kid.key.clone()), on_node_menu.clone(), cx),
                    cx.listener(move |this, _, window, cx| {
                        if has_subs {
                            tog_child_cb(kk.clone(), this, window, cx);
                        }
                        sel_node_cb(kk.clone(), this, window, cx);
                    }),
                )
            }
            TreeRow::SubTask { issue: sub, .. } => {
                let sk = sub.key.clone();
                let sel_sub_cb = on_select_node.clone();
                tree_row(
                    SharedString::from(format!("tr-sub-{}", sub.key)),
                    3,
                    sub,
                    is_selected(&sub.key),
                    background(is_selected(&sub.key)),
                    None,
                    state.row_note(&sub.key),
                    pal,
                    dark,
                    &mono,
                    node_menu_listener(GraphTarget::of(sub.key.clone()), on_node_menu.clone(), cx),
                    cx.listener(move |this, _, window, cx| {
                        sel_sub_cb(sk.clone(), this, window, cx);
                    }),
                )
            }
            // No epic group at bottom (§2.5)
            TreeRow::OtherProjectHeader { count, open } => {
                let toggle = on_toggle_other_project.clone();
                group_header(
                    "tr-other-project-toggle",
                    "Parent in another project",
                    count,
                    open,
                    pal,
                    cx.listener(move |this, _, window, cx| toggle(this, window, cx)),
                )
            }
            TreeRow::OtherProject { issue, .. } => {
                let ik = issue.key.clone();
                let sel_cb = on_select_node.clone();
                // Named by key, with why it is not shown, as the parent is not in the tree.
                let note = state.row_note(&issue.key);
                tree_row(
                    SharedString::from(format!("tr-other-project-{}", issue.key)),
                    2,
                    issue,
                    is_selected(&issue.key),
                    background(is_selected(&issue.key)),
                    None,
                    note,
                    pal,
                    dark,
                    &mono,
                    node_menu_listener(
                        GraphTarget::of(issue.key.clone()),
                        on_node_menu.clone(),
                        cx,
                    ),
                    cx.listener(move |this, _, window, cx| {
                        sel_cb(ik.clone(), this, window, cx);
                    }),
                )
            }
            TreeRow::NoEpicHeader { count, open } => {
                let tog_no_epic = on_toggle_no_epic.clone();
                group_header(
                    "tr-no-epic-toggle",
                    "No epic",
                    count,
                    open,
                    pal,
                    cx.listener(move |this, _, window, cx| tog_no_epic(this, window, cx)),
                )
            }
            TreeRow::NoEpic { issue } => {
                let ik = issue.key.clone();
                let sel_cb = on_select_node.clone();
                // Said in words, so a cut-off load is not taken for an issue without an epic.
                let note = state.row_note(&issue.key);
                tree_row(
                    SharedString::from(format!("tr-orphan-{}", issue.key)),
                    2,
                    issue,
                    is_selected(&issue.key),
                    background(is_selected(&issue.key)),
                    None,
                    note,
                    pal,
                    dark,
                    &mono,
                    node_menu_listener(
                        GraphTarget::of(issue.key.clone()),
                        on_node_menu.clone(),
                        cx,
                    ),
                    cx.listener(move |this, _, window, cx| {
                        sel_cb(ik.clone(), this, window, cx);
                    }),
                )
            }
        });
    }

    let tree_pane = div()
        .debug_selector(|| "hierarchy-tree-pane".to_owned())
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .bg(pal.bg_list)
        .border_r_1()
        .border_color(pal.border)
        .key_context("HierarchyTree")
        .track_focus(tree_focus_handle)
        .child(
            div()
                .p(px(14.0))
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
                                        .child(state.project_name.clone()),
                                )
                                .child(div().text_color(pal.text_caption).child("/"))
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_strong)
                                        .child("Hierarchy"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(pal.text_muted)
                                .child(counts_label(state.counts())),
                        ),
                )
                .when(state.incomplete, |header| {
                    header.child(
                        div()
                            .debug_selector(|| "hierarchy-incomplete".to_owned())
                            .text_size(px(12.0))
                            .text_color(pal.warning_text)
                            .child(incomplete_snapshot_note(state.issues().len())),
                    )
                })
                // Beside the tree, never in place of it: the project's own issues are shown.
                .when_some(state.relatives_note(Utc::now()), |header, note| {
                    header.child(
                        div()
                            .debug_selector(|| "hierarchy-relatives-note".to_owned())
                            .text_size(px(12.0))
                            .text_color(pal.warning_text)
                            .child(note),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .child(div().flex_1().child(Input::new(tree_filter_input).small()))
                        .child(
                            div()
                                .id("hierarchy-expand-all")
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
                                .child("Expand all")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_expand_all(this, window, cx);
                                })),
                        ),
                ),
        )
        .child(tree_rows)
        .into_any_element();

    // -------------------------------------------------------------------------
    // Right Epic Graph + Bottom Detail Panel
    // -------------------------------------------------------------------------
    let active_epic = state.epic_drawn();

    let graph_pane = match (state.connection_layout(), active_epic) {
        (Some((focus, layout)), _) => connection_graph_pane(
            state,
            focus,
            &layout,
            &links_focus,
            links_focused,
            pal,
            dark,
            &mono,
            on_open_in_tab.clone(),
            on_node_menu.clone(),
            cx,
        ),
        (None, None) => div()
            .flex_1()
            .h_full()
            .bg(pal.bg_graph)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .text_color(pal.text_muted)
            .child("No epics found in this project.")
            .into_any_element(),
        (None, Some(epic)) => {
            let kids = state.children_of(&epic.key);
            let kid_keys: Vec<IssueKey> = kids.iter().map(|k| k.key.clone()).collect();
            let kid_index: HashMap<&IssueKey, usize> =
                kid_keys.iter().enumerate().map(|(i, k)| (k, i)).collect();
            let subs_by_child: Vec<Vec<IssueKey>> = kids
                .iter()
                .map(|k| {
                    state
                        .children_of(&k.key)
                        .into_iter()
                        .map(|s| s.key.clone())
                        .collect()
                })
                .collect();

            // Discover intra-epic `blocks` links
            let mut intra_blocks = Vec::new();
            for (src_idx, kid) in kids.iter().enumerate() {
                for lnk in &kid.links {
                    if lnk.relation.eq_ignore_ascii_case("blocks")
                        && let Some(&dst_idx) = kid_index.get(&lnk.target_key)
                    {
                        intra_blocks.push((src_idx, dst_idx));
                    }
                }
            }

            let layout = compute_epic_graph_layout(&kid_keys, &subs_by_child, &intra_blocks);
            let done_count = kids
                .iter()
                .filter(|k| k.status.category == StatusCategory::Done)
                .count();
            let total_kids = kids.len();
            let done_bar_w = if total_kids > 0 {
                (done_count as f32 / total_kids as f32) * 72.0
            } else {
                0.0
            };

            // Paint 20 px dot grid + 1.5 px tree lines + 2 px dashed block arrows via GPUI canvas
            let tree_segs = layout.tree_segments.clone();
            let block_edges = layout.block_edges.clone();
            let dot_color = pal.bg_graph_dot;
            let tree_color = pal.graph_tree_line;
            let warn_color = pal.warning;
            let gw = layout.width;
            let gh = layout.height;

            let graph_bg_canvas = canvas(
                move |_bounds, _window, _cx| (),
                move |bounds, (), window, _cx| {
                    let ox = f32::from(bounds.origin.x);
                    let oy = f32::from(bounds.origin.y);

                    // 20 px dot grid (§1.1), only where the graph pane shows the canvas.
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    let min_x = f32::from(visible.origin.x) - ox;
                    let min_y = f32::from(visible.origin.y) - oy;
                    let max = (
                        min_x + f32::from(visible.size.width),
                        min_y + f32::from(visible.size.height),
                    );
                    for (gx, gy) in visible_grid_dots(gw, gh, (min_x, min_y), max) {
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(px(ox + gx), px(oy + gy)), size(px(1.5), px(1.5))),
                            dot_color,
                        ));
                    }

                    // 1.5 px solid tree lines & sub-task rails (§2.5)
                    let mut tb = PathBuilder::stroke(px(1.5));
                    for &((x1, y1), (x2, y2)) in &tree_segs {
                        tb.move_to(point(px(ox + x1), px(oy + y1)));
                        tb.line_to(point(px(ox + x2), px(oy + y2)));
                    }
                    if let Ok(path) = tb.build() {
                        window.paint_path(path, tree_color);
                    }

                    // 2 px dashed (5 px dash / 4 px gap) #F0954A block arrows + filled heads
                    let mut db = PathBuilder::stroke(px(2.0));
                    let mut heads = PathBuilder::fill();
                    for edge in &block_edges {
                        match *edge {
                            BlockEdgeGeometry::Adjacent { x1, x2, y } => {
                                add_dashed_segment(&mut db, ox + x1, oy + y, ox + x2 - 6.0, oy + y);
                                // Right-pointing filled arrowhead
                                heads.move_to(point(px(ox + x2 - 8.0), px(oy + y - 5.0)));
                                heads.line_to(point(px(ox + x2), px(oy + y)));
                                heads.line_to(point(px(ox + x2 - 8.0), px(oy + y + 5.0)));
                                heads.close();
                            }
                            BlockEdgeGeometry::Routed {
                                src_x,
                                dst_x,
                                card_bottom_y,
                                lane_y,
                            } => {
                                add_dashed_segment(
                                    &mut db,
                                    ox + src_x,
                                    oy + card_bottom_y,
                                    ox + src_x,
                                    oy + lane_y,
                                );
                                add_dashed_segment(
                                    &mut db,
                                    ox + src_x,
                                    oy + lane_y,
                                    ox + dst_x,
                                    oy + lane_y,
                                );
                                add_dashed_segment(
                                    &mut db,
                                    ox + dst_x,
                                    oy + lane_y,
                                    ox + dst_x,
                                    oy + card_bottom_y + 7.0,
                                );
                                // Upward filled arrowhead into target bottom edge
                                heads.move_to(point(
                                    px(ox + dst_x - 5.0),
                                    px(oy + card_bottom_y + 8.0),
                                ));
                                heads.line_to(point(px(ox + dst_x), px(oy + card_bottom_y + 1.0)));
                                heads.line_to(point(
                                    px(ox + dst_x + 5.0),
                                    px(oy + card_bottom_y + 8.0),
                                ));
                                heads.close();
                            }
                        }
                    }
                    if let Ok(path) = db.build() {
                        window.paint_path(path, warn_color);
                    }
                    if let Ok(path) = heads.build() {
                        window.paint_path(path, warn_color);
                    }
                },
            )
            .absolute()
            .inset_0()
            .w(px(gw))
            .h(px(gh));

            // Positioned graph host containing canvas + cards
            let epic_selected = state.selected_node_key.as_ref() == Some(&epic.key);
            let epic_key_click = epic.key.clone();
            let sel_epic_node_cb = on_select_node.clone();

            let mut host = div()
                .relative()
                .w(px(gw))
                .h(px(gh))
                .mx_auto()
                .child(graph_bg_canvas)
                // Epic card: 260 × 72, top 40, centred horizontally
                .child(
                    div()
                        .id(SharedString::from(format!("g-epic-{}", epic.key)))
                        .debug_selector({
                            let selector = format!("g-epic-{}", epic.key);
                            move || selector
                        })
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            node_menu_listener(
                                GraphTarget::of(epic.key.clone()),
                                on_node_menu.clone(),
                                cx,
                            ),
                        )
                        .absolute()
                        .left(px(layout.epic_left))
                        .top(px(EPIC_TOP))
                        .w(px(EPIC_W))
                        .h(px(EPIC_H))
                        .px(px(14.0))
                        .rounded(px(10.0))
                        .bg(pal.epic_bg)
                        .border_2()
                        .border_color(if epic_selected {
                            pal.accent
                        } else {
                            pal.epic_border
                        })
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(4.0))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            sel_epic_node_cb(epic_key_click.clone(), this, window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .text_size(px(11.0))
                                .text_color(pal.epic_text)
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div().font_weight(FontWeight::SEMIBOLD).child("EPIC"),
                                        )
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .child(epic.key.as_str().to_owned()),
                                        ),
                                )
                                .child(if state.is_from_other_project(&epic.key) {
                                    div()
                                        .debug_selector(|| "g-epic-other-project".to_owned())
                                        .child(format!(
                                            "{} · {OTHER_PROJECT_MARK}",
                                            epic.status.name
                                        ))
                                } else {
                                    div().child(epic.status.name.clone())
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_strong)
                                .truncate()
                                .child(epic.summary.clone()),
                        ),
                );

            // Child cards: 150 × 76, top 176
            for cpos in &layout.children {
                let Some(issue) = state.issue(&cpos.key) else {
                    continue;
                };
                let is_sel = state.selected_node_key.as_ref() == Some(&issue.key);
                let sc = status_pill_colors(issue.status.category, dark);
                let initials = issue
                    .assignee
                    .as_ref()
                    .map(|a| user_initials(&a.display_name))
                    .unwrap_or_else(|| "–".to_owned());
                let av_bg = issue
                    .assignee
                    .as_ref()
                    .map(|a| user_avatar_bg(&a.display_name, pal.dark))
                    .unwrap_or(pal.border);
                let k_click = issue.key.clone();
                let sel_cb = on_select_node.clone();

                host = host.child(
                    div()
                        .id(SharedString::from(format!("g-child-{}", issue.key)))
                        .debug_selector({
                            let selector = format!("g-child-{}", issue.key);
                            move || selector
                        })
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            node_menu_listener(
                                GraphTarget::of(issue.key.clone()),
                                on_node_menu.clone(),
                                cx,
                            ),
                        )
                        .absolute()
                        .left(px(cpos.left))
                        .top(px(cpos.top))
                        .w(px(CHILD_W))
                        .h(px(CHILD_H))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(pal.bg_raised)
                        .border_2()
                        .border_color(if is_sel {
                            pal.accent
                        } else {
                            pal.border_control
                        })
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            sel_cb(k_click.clone(), this, window, cx);
                        }))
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
                                        .gap(px(5.0))
                                        .child(issue_type_icon(
                                            &issue.issue_type.name,
                                            issue.issue_type.subtask,
                                            13.0,
                                            pal.dark,
                                        ))
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .text_size(px(11.0))
                                                .text_color(if is_sel {
                                                    pal.accent
                                                } else {
                                                    pal.text_secondary
                                                })
                                                .child(issue.key.as_str().to_owned()),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(18.0))
                                        .h(px(18.0))
                                        .rounded(px(9.0))
                                        .bg(av_bg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(8.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child(initials),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(pal.text_primary)
                                .truncate()
                                .child(issue.summary.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(10.5))
                                .text_color(sc.text)
                                .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(sc.dot))
                                .child(issue.status.name.clone())
                                .when(state.is_from_other_project(&issue.key), |row| {
                                    row.child(
                                        div()
                                            .debug_selector({
                                                let selector =
                                                    format!("g-child-other-project-{}", issue.key);
                                                move || selector
                                            })
                                            .text_color(pal.text_muted)
                                            .child(format!("· {OTHER_PROJECT_MARK}")),
                                    )
                                }),
                        ),
                );
            }

            // Sub-task cards: 112 × 32, left = child left + 22, top = 272 + 42*j
            for spos in &layout.subtasks {
                let Some(sub) = state.issue(&spos.key) else {
                    continue;
                };
                let is_sel = state.selected_node_key.as_ref() == Some(&sub.key);
                let sc = status_pill_colors(sub.status.category, dark);
                let k_click = sub.key.clone();
                let sel_cb = on_select_node.clone();

                host = host.child(
                    div()
                        .id(SharedString::from(format!("g-sub-{}", sub.key)))
                        .debug_selector({
                            let selector = format!("g-sub-{}", sub.key);
                            move || selector
                        })
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            node_menu_listener(
                                GraphTarget::of(sub.key.clone()),
                                on_node_menu.clone(),
                                cx,
                            ),
                        )
                        .absolute()
                        .left(px(spos.left))
                        .top(px(spos.top))
                        .w(px(SUB_W))
                        .h(px(SUB_H))
                        .px(px(8.0))
                        .rounded(px(7.0))
                        .bg(pal.bg_raised)
                        .border_2()
                        .border_color(if is_sel {
                            pal.accent
                        } else {
                            pal.border_control
                        })
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            sel_cb(k_click.clone(), this, window, cx);
                        }))
                        .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(sc.dot))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(pal.text_secondary)
                                .child(sub.summary.clone()),
                        ),
                );
            }

            // Bottom detail panel for selected card (§2.5)
            let selected_issue = state
                .selected_node_key
                .as_ref()
                .and_then(|k| state.issue(k))
                .unwrap_or(epic);

            let mut epic_member_keys: HashSet<&IssueKey> = HashSet::new();
            epic_member_keys.insert(&epic.key);
            for k in &kid_keys {
                epic_member_keys.insert(k);
            }
            for subs in &subs_by_child {
                for s in subs {
                    epic_member_keys.insert(s);
                }
            }
            let detail_panel = selected_issue_panel(
                selected_issue,
                Some(&epic_member_keys),
                Some(&links_focus),
                pal,
                dark,
                &mono,
                on_open_in_tab.clone(),
                on_node_menu.clone(),
                cx,
            );

            div()
                .debug_selector(|| "hierarchy-graph-pane".to_owned())
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(pal.bg_graph)
                // Graph header with epic key, summary, progress, and legend
                .child(
                    div()
                        .min_h(px(48.0))
                        .px_4()
                        .py_2()
                        .border_b_1()
                        .border_color(pal.border)
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(issue_type_icon("Epic", false, 16.0, pal.dark))
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_size(px(12.0))
                                        .text_color(pal.text_secondary)
                                        .child(epic.key.as_str().to_owned()),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.text_strong)
                                        .child(epic.summary.clone()),
                                )
                                .when(state.is_from_other_project(&epic.key), |row| {
                                    row.child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(pal.text_muted)
                                            .child(format!("({OTHER_PROJECT_MARK})")),
                                    )
                                })
                                .child(
                                    div()
                                        .ml_2()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .w(px(72.0))
                                                .h(px(5.0))
                                                .rounded(px(3.0))
                                                .bg(pal.border_control)
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(px(done_bar_w))
                                                        .bg(pal.success),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(pal.text_muted)
                                                .child(format!(
                                                    "{done_count} of {total_kids} done"
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            // Key: solid child line + dashed warning blocks line
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .text_size(px(11.5))
                                .text_color(pal.text_muted)
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(div().w(px(18.0)).h(px(2.0)).bg(pal.graph_tree_line))
                                        .child("child"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .w(px(18.0))
                                                .h(px(2.0))
                                                .border_t_2()
                                                .border_dashed()
                                                .border_color(pal.warning),
                                        )
                                        .child("blocks"),
                                ),
                        ),
                )
                // Scrollable graph canvas at 100% (§5 deviation: zoom/Fit deferred)
                .child(
                    div()
                        .id("hierarchy-graph-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_scroll()
                        .track_scroll(&state.graph_scroll)
                        .child(host),
                )
                // Bottom detail panel (§2.5)
                .child(detail_panel)
                .into_any_element()
        }
    };

    (tree_pane, graph_pane)
}

/// The graph pane for an issue that is not an epic (#128): how `focus` is connected, as the
/// cards and labelled edges [`compute_connection_graph_layout`] places, with the issue's
/// details and Open in tab below. Tab from the tree puts the keyboard on the cards, which the
/// arrow keys move between; a card opens its issue on a click or Enter, and its node menu on
/// a right-click, Shift+F10 or the Menu key.
#[allow(clippy::too_many_arguments)]
fn connection_graph_pane<V: 'static>(
    state: &HierarchyState,
    focus: &Issue,
    layout: &ConnectionLayout,
    links_focus: &LinksFocus<'_>,
    links_focused: bool,
    pal: &Palette,
    dark: bool,
    mono: &SharedString,
    on_open_in_tab: impl Fn(IssueKey, String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_node_menu: impl Fn(GraphTarget, Point<Pixels>, &mut V, &mut Window, &mut Context<V>)
    + Clone
    + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let cursor = if links_focused {
        state.graph_cursor_card()
    } else {
        None
    };
    // Brings the card the keyboard moved to into view.
    if let Some(card) = cursor.and_then(|id| layout.cards.iter().find(|c| c.id == id))
        && state.scroll_to_cursor.replace(false)
    {
        let view = state.graph_scroll.bounds().size;
        let offset = state.graph_scroll.offset();
        let (x, y) = offset_to_show(
            card,
            (f32::from(view.width), f32::from(view.height)),
            (f32::from(offset.x), f32::from(offset.y)),
        );
        state.graph_scroll.set_offset(point(px(x), px(y)));
    }

    // Lines, then the dot grid behind them, painted on one canvas.
    let edges = layout.edges.clone();
    let (gw, gh) = (layout.width, layout.height);
    let (dot_color, tree_color, link_color, warn_color) = (
        pal.bg_graph_dot,
        pal.graph_tree_line,
        pal.text_caption,
        pal.warning,
    );
    let lines = canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let visible = bounds.intersect(&window.content_mask().bounds);
            let min_x = f32::from(visible.origin.x) - ox;
            let min_y = f32::from(visible.origin.y) - oy;
            let max = (
                min_x + f32::from(visible.size.width),
                min_y + f32::from(visible.size.height),
            );
            for (gx, gy) in visible_grid_dots(gw, gh, (min_x, min_y), max) {
                window.paint_quad(gpui::fill(
                    Bounds::new(point(px(ox + gx), px(oy + gy)), size(px(1.5), px(1.5))),
                    dot_color,
                ));
            }
            // Parent and child lines solid, as the epic graph's tree lines; links thinner, and
            // dashed in the warning colour when they block, as the epic graph's block arrows.
            let mut tree = PathBuilder::stroke(px(1.5));
            let mut links = PathBuilder::stroke(px(1.0));
            let mut blocks = PathBuilder::stroke(px(2.0));
            for edge in &edges {
                let blocking = is_blocks(&edge.label) || is_blocked_by(&edge.label);
                for pair in edge.points.windows(2) {
                    let ((x1, y1), (x2, y2)) = (pair[0], pair[1]);
                    match (edge.kind, blocking) {
                        (EdgeKind::Link, true) => {
                            add_dashed_segment(&mut blocks, ox + x1, oy + y1, ox + x2, oy + y2)
                        }
                        (EdgeKind::Link, false) => {
                            links.move_to(point(px(ox + x1), px(oy + y1)));
                            links.line_to(point(px(ox + x2), px(oy + y2)));
                        }
                        (EdgeKind::Parent | EdgeKind::Child, _) => {
                            tree.move_to(point(px(ox + x1), px(oy + y1)));
                            tree.line_to(point(px(ox + x2), px(oy + y2)));
                        }
                    }
                }
            }
            for (path, color) in [
                (tree, tree_color),
                (links, link_color),
                (blocks, warn_color),
            ] {
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .w(px(gw))
    .h(px(gh));

    let mut host = div().relative().w(px(gw)).h(px(gh)).mx_auto().child(lines);
    for label in &layout.labels {
        host = host.child(
            div()
                .absolute()
                .left(px(label.left))
                .top(px(label.top))
                .w(px(label.width))
                .truncate()
                .text_size(px(11.0))
                .text_color(pal.text_muted)
                .child(label.text.clone()),
        );
    }
    for card in &layout.cards {
        host = host.child(connection_card(
            card,
            state.card_text(focus, card),
            state.card_target(focus, card),
            cursor == Some(card.id.as_str()),
            links_focus.menu_anchor.clone(),
            pal,
            dark,
            mono,
            on_open_in_tab.clone(),
            on_node_menu.clone(),
            cx,
        ));
    }

    div()
        .debug_selector(|| "hierarchy-graph-pane".to_owned())
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(pal.bg_graph)
        .child(connection_header(state, focus, pal, mono))
        .child(
            // Reached from the tree with Tab; the arrows move between the cards.
            div()
                .id("hierarchy-graph-scroll")
                .debug_selector(|| "hierarchy-connection-graph".to_owned())
                .key_context("HierarchyLinks")
                .track_focus(links_focus.handle)
                .flex_1()
                .min_h_0()
                .overflow_scroll()
                .track_scroll(&state.graph_scroll)
                .child(host),
        )
        .child(selected_issue_panel(
            focus,
            None,
            None,
            pal,
            dark,
            mono,
            on_open_in_tab,
            on_node_menu,
            cx,
        ))
        .into_any_element()
}

/// The connection graph's header: the issue's type, key and summary, and a key to its lines,
/// in words.
fn connection_header(
    state: &HierarchyState,
    focus: &Issue,
    pal: &Palette,
    mono: &SharedString,
) -> AnyElement {
    let swatch = |line: gpui::Div, words: &'static str| {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(line)
            .child(words)
    };
    div()
        .min_h(px(48.0))
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(pal.border)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(issue_type_icon(
                    &focus.issue_type.name,
                    focus.issue_type.subtask,
                    16.0,
                    pal.dark,
                ))
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_size(px(12.0))
                        .text_color(pal.text_secondary)
                        .child(focus.key.as_str().to_owned()),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_strong)
                        .child(focus.summary.clone()),
                )
                .when(state.is_from_other_project(&focus.key), |row| {
                    row.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(pal.text_muted)
                            .child(format!("({OTHER_PROJECT_MARK})")),
                    )
                })
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(pal.text_muted)
                        .child("· how it is connected"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .text_size(px(11.5))
                .text_color(pal.text_muted)
                .child(swatch(
                    div().w(px(18.0)).h(px(2.0)).bg(pal.graph_tree_line),
                    "parent · child",
                ))
                .child(swatch(
                    div().w(px(18.0)).h(px(1.0)).bg(pal.text_caption),
                    "link",
                ))
                .child(swatch(
                    div()
                        .w(px(18.0))
                        .h(px(2.0))
                        .border_t_2()
                        .border_dashed()
                        .border_color(pal.warning),
                    "blocks",
                )),
        )
        .into_any_element()
}

/// One card of the connection graph, as a button labelled for assistive technology: its key,
/// summary, status and marks in words; outlined, with its key preceded by `›`, while the
/// keyboard is on it, when it also records where a menu opened from the keyboard goes.
#[allow(clippy::too_many_arguments)]
fn connection_card<V: 'static>(
    card: &ConnectionCard,
    text: CardText,
    target: GraphTarget,
    at_cursor: bool,
    menu_anchor: Rc<Cell<Option<Point<Pixels>>>>,
    pal: &Palette,
    dark: bool,
    mono: &SharedString,
    on_open_in_tab: impl Fn(IssueKey, String, &mut V, &mut Window, &mut Context<V>) + 'static,
    on_node_menu: impl Fn(GraphTarget, Point<Pixels>, &mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let id = card.id.clone();
    let small = card.height < CG_CARD_H;
    let is_focus = matches!(card.role, CardRole::Focus(_));
    let colours = text
        .category
        .map(|category| status_pill_colors(category, dark));
    let (open_key, open_summary) = (
        target.key.clone(),
        target
            .summary
            .clone()
            .unwrap_or_else(|| target.key.as_str().to_owned()),
    );
    let key_line = {
        let shown = match &text.key {
            Some(key) => key.as_str().to_owned(),
            None => "More".to_owned(),
        };
        let shown = if at_cursor {
            format!("› {shown}")
        } else {
            shown
        };
        let selector = if at_cursor {
            format!("cg-cursor-{id}")
        } else {
            format!("cg-key-{id}")
        };
        div()
            .debug_selector(move || selector)
            .flex_shrink_0()
            .font_family(mono.clone())
            .text_size(px(11.0))
            .text_color(if at_cursor {
                pal.accent
            } else {
                pal.text_secondary
            })
            .child(shown)
    };
    let status_line = {
        let mut words: Vec<String> = text.status.iter().cloned().collect();
        words.extend(text.marks.iter().cloned());
        let marks_selector = format!("cg-marks-{id}");
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .min_w_0()
            .text_size(px(10.5))
            .text_color(colours.map_or(pal.text_muted, |c| c.text))
            .when_some(colours, |row, c| {
                row.child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(c.dot))
            })
            .when(!words.is_empty(), |row| {
                row.child(
                    div()
                        .when(!text.marks.is_empty(), |marks| {
                            marks.debug_selector(move || marks_selector)
                        })
                        .truncate()
                        .child(words.join(" · ")),
                )
            })
    };
    let selector = id.clone();
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || selector)
        .role(gpui::Role::Button)
        .aria_label(text.aria_label.clone())
        .absolute()
        .left(px(card.left))
        .top(px(card.top))
        .w(px(card.width))
        .h(px(card.height))
        .px(px(if small { 8.0 } else { 10.0 }))
        .py(px(if small { 0.0 } else { 6.0 }))
        .rounded(px(if small { 7.0 } else { 9.0 }))
        .bg(if is_focus {
            pal.bg_selected
        } else {
            pal.bg_raised
        })
        .border_2()
        .when(text.key.is_none(), |card| card.border_dashed())
        .border_color(if at_cursor {
            pal.accent
        } else if is_focus {
            pal.epic_border
        } else {
            pal.border_control
        })
        .cursor_pointer()
        .flex()
        .map(|card| {
            if small {
                card.flex_row().items_center().gap(px(6.0))
            } else {
                card.flex_col().justify_between()
            }
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            on_open_in_tab(open_key.clone(), open_summary.clone(), this, window, cx);
        }))
        .on_mouse_down(
            gpui::MouseButton::Right,
            node_menu_listener(target, on_node_menu, cx),
        )
        .map(|el| {
            if small {
                // A child's child: its key and summary on one line.
                el.child(key_line).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(pal.text_secondary)
                        .child(text.summary.clone()),
                )
            } else {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .when_some(text.issue_type.as_ref(), |row, kind| {
                            row.child(issue_type_icon(&kind.name, kind.subtask, 13.0, pal.dark))
                        })
                        .child(key_line),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(pal.text_primary)
                        .truncate()
                        .child(text.summary.clone()),
                )
                .child(status_line)
            }
        })
        .when(at_cursor, |el| {
            el.child(
                canvas(
                    move |bounds, _, _| menu_anchor.set(Some(bounds.bottom_left())),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
        })
        .into_any_element()
}

/// The bottom panel (§2.5) for `selected_issue`: its key, type, status, assignee, summary,
/// with `links_focus` what blocks it, what it blocks and its other links, and Open in tab.
/// With `epic_members`, the epic drawn above, dependencies outside that epic are marked. Each
/// link opens its issue on a click, and on Enter at the keyboard's link cursor. Without
/// `links_focus`, as under the connection graph, whose cards are the links, none are listed.
#[allow(clippy::too_many_arguments)]
fn selected_issue_panel<V: 'static>(
    selected_issue: &Issue,
    epic_members: Option<&HashSet<&IssueKey>>,
    links_focus: Option<&LinksFocus<'_>>,
    pal: &Palette,
    dark: bool,
    mono: &SharedString,
    on_open_in_tab: impl Fn(IssueKey, String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_node_menu: impl Fn(GraphTarget, Point<Pixels>, &mut V, &mut Window, &mut Context<V>)
    + Clone
    + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let sel_sc = status_pill_colors(selected_issue.status.category, dark);
    let assignee_name = selected_issue
        .assignee
        .as_ref()
        .map(|a| a.display_name.as_str())
        .unwrap_or("Unassigned");
    let outside = |key: &IssueKey| epic_members.is_some_and(|members| !members.contains(key));
    let other_project = |key: &IssueKey| {
        links_focus
            .and_then(|focus| focus.project)
            .is_some_and(|project| key.project_key().is_some_and(|p| p != *project))
    };

    let groups = group_links(&selected_issue.links);
    let mut columns = Vec::new();
    let mut first = 0;
    for (title, links, show_relation) in [
        ("Blocked by", &groups.blocked_by, false),
        ("Blocks", &groups.blocks, false),
        ("Other links", &groups.others, true),
    ] {
        let Some(links_focus) = links_focus else {
            break;
        };
        if links.is_empty() && show_relation {
            continue;
        }
        let rows: Vec<AnyElement> = links
            .iter()
            .enumerate()
            .map(|(at, link)| {
                let at_cursor = links_focus.cursor == Some(first + at);
                link_row(
                    link,
                    LinkRowMarks {
                        show_relation,
                        at_cursor,
                        outside: outside(&link.target_key),
                        other_project: other_project(&link.target_key),
                    },
                    at_cursor.then(|| links_focus.menu_anchor.clone()),
                    pal,
                    mono,
                    on_open_in_tab.clone(),
                    on_node_menu.clone(),
                    cx,
                )
            })
            .collect();
        first += links.len();
        columns.push(link_column(title, rows, pal));
    }

    let open_key = selected_issue.key.clone();
    let open_sum = selected_issue.summary.clone();

    div()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(pal.border)
        .bg(pal.bg_inspector)
        .flex()
        .flex_row()
        .items_start()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.0))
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
                                .text_color(pal.accent)
                                .child(selected_issue.key.as_str().to_owned()),
                        )
                        .child(selected_issue.issue_type.name.clone())
                        .child("·")
                        .child(
                            div()
                                .text_color(sel_sc.text)
                                .child(selected_issue.status.name.clone()),
                        )
                        .child("·")
                        .child(assignee_name.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_strong)
                        .child(selected_issue.summary.clone()),
                )
                .when_some(links_focus, |panel, links_focus| {
                    panel.child(
                        // Reached from the tree with Tab; the arrows step through the links.
                        div()
                            .debug_selector(|| "hierarchy-links".to_owned())
                            .key_context("HierarchyLinks")
                            .track_focus(links_focus.handle)
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_4()
                            .mt_1()
                            .text_size(px(12.0))
                            .children(columns),
                    )
                }),
        )
        .child(
            div()
                .id("hierarchy-open-tab")
                .debug_selector(|| "hierarchy-open-tab".to_owned())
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
                .child("Open in tab")
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_open_in_tab(open_key.clone(), open_sum.clone(), this, window, cx);
                })),
        )
        .into_any_element()
}

/// What the selected issue panel's links need from the hierarchy besides the issue.
struct LinksFocus<'a> {
    /// Focused while the keyboard is in the links.
    handle: &'a FocusHandle,
    /// The link the keyboard is on, while the links have focus, in
    /// [`LinkGroups::in_order`]'s order.
    cursor: Option<usize>,
    /// The hierarchy's project, so links to issues in others are marked.
    project: Option<&'a ProjectKey>,
    /// Where a menu opened from the keyboard on the link at the cursor goes, as drawn.
    menu_anchor: Rc<Cell<Option<Point<Pixels>>>>,
}

/// A titled list of link rows, or "None".
fn link_column(title: &str, rows: Vec<AnyElement>, pal: &Palette) -> AnyElement {
    let empty = rows.is_empty();
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_caption)
                .child(format!("{title}:")),
        )
        .when(empty, |col| {
            col.child(div().text_color(pal.text_muted).child("None"))
        })
        .children(rows)
        .into_any_element()
}

/// What a link's row says besides its issue's key and summary, in words.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkRowMarks {
    /// Its relation, in Jira's words, where the list's title does not say it.
    pub show_relation: bool,
    /// Whether the keyboard is on it: outlined and marked "›".
    pub at_cursor: bool,
    /// Whether its issue is outside the epic drawn above.
    pub outside: bool,
    /// Whether its issue is in another project.
    pub other_project: bool,
}

/// One link of the selected issue, as a button that opens the linked issue in a tab, labelled
/// for assistive technology by [`link_aria_label`]. A right-click opens the linked issue's
/// node menu, when it is in the hierarchy. `menu_anchor`, given at the cursor, records where a
/// menu opened from the keyboard goes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn link_row<V: 'static>(
    link: &IssueLink,
    marks: LinkRowMarks,
    menu_anchor: Option<Rc<Cell<Option<Point<Pixels>>>>>,
    pal: &Palette,
    mono: &SharedString,
    on_open: impl Fn(IssueKey, String, &mut V, &mut Window, &mut Context<V>) + 'static,
    on_node_menu: impl Fn(GraphTarget, Point<Pixels>, &mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let selector = format!("g-link-{}", link.id);
    let key_selector = if marks.at_cursor {
        format!("g-link-cursor-{}", link.id)
    } else {
        format!("g-link-key-{}", link.id)
    };
    let (key, summary) = (link.target_key.clone(), link.target_summary.clone());
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .role(gpui::Role::Button)
        .aria_label(link_aria_label(link))
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .bg(pal.bg_raised)
        .border_1()
        .border_color(if marks.at_cursor {
            pal.accent
        } else {
            pal.border
        })
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            on_open(key.clone(), summary.clone(), this, window, cx);
        }))
        .on_mouse_down(
            gpui::MouseButton::Right,
            node_menu_listener(GraphTarget::of(link.target_key.clone()), on_node_menu, cx),
        )
        .when(marks.show_relation, |row| {
            row.child(
                div()
                    .text_size(px(11.5))
                    .text_color(pal.text_muted)
                    .child(link_label(link).to_owned()),
            )
        })
        .child(
            div()
                .debug_selector(move || key_selector)
                .font_family(mono.clone())
                .text_size(px(11.5))
                .text_color(pal.warning_text)
                .child(if marks.at_cursor {
                    format!("› {}", link.target_key)
                } else {
                    link.target_key.as_str().to_owned()
                }),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(pal.text_secondary)
                .child(link.target_summary.clone()),
        )
        .when(marks.other_project, |row| {
            row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(pal.text_muted)
                    .child(format!("({OTHER_PROJECT_MARK})")),
            )
        })
        .when(marks.outside, |row| {
            row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(pal.text_muted)
                    .child("(outside this epic)"),
            )
        })
        .when_some(menu_anchor, |row, anchor| {
            row.child(
                canvas(
                    move |bounds, _, _| anchor.set(Some(bounds.bottom_left())),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
        })
        .into_any_element()
}

/// A right-click handler that opens `target`'s node menu where the pointer is.
fn node_menu_listener<V: 'static>(
    target: GraphTarget,
    on_node_menu: impl Fn(GraphTarget, Point<Pixels>, &mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
        cx.stop_propagation();
        on_node_menu(target.clone(), event.position, this, window, cx);
    })
}

/// The heading of a group of issues at the foot of the tree, such as "No epic": a chevron
/// for whether its rows are shown, its label, and how many issues it shows.
fn group_header(
    id: &'static str,
    label: &'static str,
    count: usize,
    open: bool,
    pal: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .mt_2()
        .h(px(34.0))
        .px(px(10.0))
        .border_t_1()
        .border_color(pal.border)
        .cursor_pointer()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .text_size(px(12.5))
        .text_color(pal.text_muted)
        .on_click(on_click)
        .child(stroke_icon(
            if open {
                StrokeIcon::ChevronDown
            } else {
                StrokeIcon::ChevronRight
            },
            12.0,
            pal.text_caption,
        ))
        .child(div().flex_1().child(label))
        .child(div().text_size(px(11.0)).child(format!("{count} issues")))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn tree_row(
    id: SharedString,
    level: u8,
    issue: &Issue,
    selected: bool,
    background: Rgba,
    expanded: Option<bool>,
    note: Option<String>,
    pal: &Palette,
    dark: bool,
    mono: &SharedString,
    on_right_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let sc = status_pill_colors(issue.status.category, dark);
    let indent = 10.0 + (level.saturating_sub(1) as f32) * 20.0;
    let height = if level == 1 { 36.0 } else { 30.0 };

    let selector = id.to_string();
    let note_selector = format!("{selector}-note");
    div()
        .id(id)
        .debug_selector(move || selector)
        .w_full()
        .h(px(height))
        .pl(px(indent))
        .pr(px(10.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(background)
        .when(selected, |el| el.border_l_2().border_color(pal.accent))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .on_mouse_down(gpui::MouseButton::Right, on_right_click)
        .on_click(on_click)
        .child(match expanded {
            Some(true) => stroke_icon(StrokeIcon::ChevronDown, 12.0, pal.text_caption),
            Some(false) => stroke_icon(StrokeIcon::ChevronRight, 12.0, pal.text_caption),
            None => div()
                .w(px(12.0))
                .h(px(12.0))
                .flex_shrink_0()
                .into_any_element(),
        })
        .child(issue_type_icon(
            &issue.issue_type.name,
            issue.issue_type.subtask,
            14.0,
            pal.dark,
        ))
        .child(
            div()
                .font_family(mono.clone())
                .text_size(px(11.5))
                .text_color(if selected { pal.accent } else { pal.text_muted })
                .flex_shrink_0()
                .child(issue.key.as_str().to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .font_weight(if level == 1 {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(pal.text_primary)
                .child(issue.summary.clone()),
        )
        .when_some(note, |row, note| {
            row.child(
                div()
                    .debug_selector(move || note_selector)
                    .flex_shrink_0()
                    .font_family(mono.clone())
                    .text_size(px(11.0))
                    .text_color(pal.text_muted)
                    .child(note),
            )
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(sc.text)
                .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(sc.dot))
                .child(issue.status.name.clone()),
        )
        .into_any_element()
}

/// Adds a 5 px dash / 4 px gap axis-aligned dashed segment to `PathBuilder` (§2.5).
fn add_dashed_segment(pb: &mut PathBuilder, x1: f32, y1: f32, x2: f32, y2: f32) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.5 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let dash = 5.0_f32;
    let gap = 4.0_f32;
    let mut dist = 0.0_f32;
    while dist < len {
        let end = (dist + dash).min(len);
        pb.move_to(point(px(x1 + ux * dist), px(y1 + uy * dist)));
        pb.line_to(point(px(x1 + ux * end), px(y1 + uy * end)));
        dist += dash + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The scans the hierarchy made before its lookups were built once per load, kept as the
    // reference the lookups are checked against.

    fn collect_epics(issues: &[Issue]) -> Vec<&Issue> {
        issues.iter().filter(|i| is_epic(i)).collect()
    }

    fn collect_children_of<'a>(issues: &'a [Issue], parent_key: &IssueKey) -> Vec<&'a Issue> {
        issues
            .iter()
            .filter(|i| !is_epic(i) && i.parent_key.as_ref() == Some(parent_key))
            .collect()
    }

    /// The issues other than epics under a parent that is not loaded and whose key names
    /// another project, directly or through their loaded parent, each with that parent.
    fn collect_other_project_issues(issues: &[Issue]) -> Vec<(&Issue, IssueKey)> {
        let outside = |issue: &Issue| -> Option<IssueKey> {
            let parent = issue.parent_key.as_ref()?;
            (!issues.iter().any(|i| &i.key == parent)
                && parent.project_key() != issue.key.project_key())
            .then(|| parent.clone())
        };
        issues
            .iter()
            .filter(|i| !is_epic(i))
            .filter_map(|i| {
                let via_parent = || {
                    let parent = i.parent_key.as_ref()?;
                    let parent = issues.iter().find(|p| &p.key == parent)?;
                    (!is_epic(parent)).then(|| outside(parent)).flatten()
                };
                outside(i).or_else(via_parent).map(|o| (i, o))
            })
            .collect()
    }

    fn collect_no_epic_issues(issues: &[Issue]) -> Vec<&Issue> {
        let elsewhere: HashSet<&IssueKey> = collect_other_project_issues(issues)
            .into_iter()
            .map(|(i, _)| &i.key)
            .collect();
        let epic_keys: HashSet<&IssueKey> = issues
            .iter()
            .filter(|i| is_epic(i))
            .map(|i| &i.key)
            .collect();
        let child_keys: HashSet<&IssueKey> = issues
            .iter()
            .filter(|i| i.parent_key.as_ref().is_some_and(|p| epic_keys.contains(p)))
            .map(|i| &i.key)
            .collect();
        issues
            .iter()
            .filter(|i| {
                !is_epic(i)
                    && !elsewhere.contains(&i.key)
                    && !child_keys.contains(&i.key)
                    && !i
                        .parent_key
                        .as_ref()
                        .is_some_and(|p| child_keys.contains(p))
            })
            .collect()
    }

    fn issue(key: &str, type_name: &str, parent: Option<&str>) -> Issue {
        let now = Utc::now();
        Issue {
            site_id: SiteId::new("test-site"),
            id: IssueId::new(key),
            key: IssueKey::new(key),
            project_id: ProjectId::new("10000"),
            project_key: ProjectKey::new("ARCH"),
            summary: format!("{key} summary"),
            description_adf: None,
            status: Status {
                id: StatusId::new("1"),
                name: "To Do".into(),
                category: StatusCategory::ToDo,
            },
            issue_type: IssueType {
                id: type_name.to_owned(),
                name: type_name.to_owned(),
                subtask: type_name == "Sub-task",
                hierarchy_level: None,
            },
            priority: None,
            assignee: None,
            reporter: None,
            labels: Vec::new(),
            fix_versions: Vec::new(),
            parent_key: parent.map(IssueKey::new),
            due_date: None,
            created_at: now,
            updated_at: now,
            fetched_at: now,
            custom_fields: Default::default(),
            links: Vec::new(),
            comment_count: 0,
        }
    }

    /// Two epics (the first one seeded by default), a story with a sub-task under the second,
    /// and a story with no epic.
    fn loaded_state() -> HierarchyState {
        let mut state = HierarchyState::default();
        state.set_issues(vec![
            issue("ARCH-1", "Epic", None),
            issue("ARCH-2", "Story", Some("ARCH-1")),
            issue("ARCH-10", "Epic", None),
            issue("ARCH-11", "Story", Some("ARCH-10")),
            issue("ARCH-12", "Sub-task", Some("ARCH-11")),
            issue("ARCH-20", "Story", None),
        ]);
        state.seed_defaults();
        state
    }

    /// `issue`, with the hierarchy level Jira gives its type.
    fn levelled(key: &str, type_name: &str, level: i32, parent: Option<&str>) -> Issue {
        let mut issue = issue(key, type_name, parent);
        issue.issue_type.hierarchy_level = Some(level);
        issue.issue_type.subtask = level < 0;
        issue
    }

    #[test]
    fn epics_are_found_by_hierarchy_level_not_by_name() {
        let mut state = HierarchyState::default();
        state.set_issues(vec![
            levelled("ES-1", "Épica", 1, None),
            levelled("ES-2", "Historia", 0, Some("ES-1")),
            levelled("ES-3", "Subtarea", -1, Some("ES-2")),
            // A standard type that happens to be called Epic.
            levelled("ES-4", "Epic", 0, None),
        ]);
        state.seed_defaults();

        let epics: Vec<&str> = state.epics().iter().map(|i| i.key.as_str()).collect();
        assert_eq!(epics, vec!["ES-1"]);
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ES-1")));
        assert_eq!(state.reveal(&IssueKey::new("ES-3")), Reveal::InEpic);
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ES-1")));
        assert_eq!(state.reveal(&IssueKey::new("ES-4")), Reveal::NoEpic);
    }

    #[test]
    fn revealing_a_sub_task_expands_its_epic_and_parent_and_selects_it() {
        let mut state = loaded_state();

        let outcome = state.reveal(&IssueKey::new("ARCH-12"));

        assert_eq!(outcome, Reveal::InEpic);
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ARCH-10")));
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-12")));
        assert!(state.expanded_epics.contains(&IssueKey::new("ARCH-10")));
        assert!(state.expanded_children.contains(&IssueKey::new("ARCH-11")));
        assert!(
            state.scroll_to_selected.get(),
            "the tree should scroll to it"
        );
    }

    #[test]
    fn revealing_a_story_or_an_epic_selects_it_under_its_epic() {
        let mut state = loaded_state();

        assert_eq!(state.reveal(&IssueKey::new("ARCH-11")), Reveal::InEpic);
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ARCH-10")));
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-11")));
        assert!(state.expanded_epics.contains(&IssueKey::new("ARCH-10")));

        state.expanded_epics.clear();
        assert_eq!(state.reveal(&IssueKey::new("ARCH-1")), Reveal::InEpic);
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ARCH-1")));
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-1")));
        assert!(state.expanded_epics.contains(&IssueKey::new("ARCH-1")));
    }

    #[test]
    fn revealing_an_issue_without_an_epic_opens_the_no_epic_group() {
        let mut state = loaded_state();

        let outcome = state.reveal(&IssueKey::new("ARCH-20"));

        assert_eq!(outcome, Reveal::NoEpic);
        assert!(state.expand_no_epic);
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-20")));
        assert_eq!(
            state.selected_epic_key, None,
            "the graph no longer shows an epic the issue is not under"
        );
        assert_eq!(
            subject(&state).as_deref(),
            Some("ARCH-20"),
            "the graph shows how it is connected"
        );
    }

    #[test]
    fn a_reload_keeps_a_revealed_issue_without_an_epic_selected() {
        let mut state = loaded_state();
        state.reveal(&IssueKey::new("ARCH-20"));

        let issues = state.issues().to_vec();
        state.set_issues(issues);
        state.seed_defaults();

        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-20")));
        assert_eq!(state.selected_epic_key, None);
        assert_eq!(subject(&state).as_deref(), Some("ARCH-20"));
    }

    /// `loaded_state`, with a story whose parent is in another project and a sub-task under
    /// it, a story whose parent in this project was not loaded, and an epic under another
    /// project's issue.
    fn state_with_parents_elsewhere() -> HierarchyState {
        let mut state = HierarchyState::default();
        state.set_issues(vec![
            issue("ARCH-1", "Epic", None),
            issue("ARCH-2", "Story", Some("ARCH-1")),
            issue("ARCH-20", "Story", None),
            issue("ARCH-30", "Story", Some("PLAT-5")),
            issue("ARCH-31", "Sub-task", Some("ARCH-30")),
            issue("ARCH-40", "Story", Some("ARCH-999")),
            issue("ARCH-50", "Epic", Some("INIT-1")),
        ]);
        state.seed_defaults();
        state
    }

    #[test]
    fn an_issue_whose_parent_is_in_another_project_is_not_listed_as_having_no_epic() {
        let state = state_with_parents_elsewhere();

        let no_epic: Vec<IssueKey> = state
            .no_epic_group("")
            .map(|g| g.issues.iter().map(|i| i.key.clone()).collect())
            .unwrap_or_default();
        assert_eq!(
            no_epic,
            keys(&["ARCH-20", "ARCH-40"]),
            "a parent in this project that was not loaded is not known to be elsewhere"
        );
        let group = state
            .other_project_group("")
            .expect("two issues sit under PLAT-5");
        let listed: Vec<(&str, &str)> = group
            .issues
            .iter()
            .map(|(i, parent)| (i.key.as_str(), parent.as_str()))
            .collect();
        assert_eq!(listed, vec![("ARCH-30", "PLAT-5"), ("ARCH-31", "PLAT-5")]);
        assert!(!group.open, "closed until opened");
        let epics: Vec<&str> = state.epics().iter().map(|e| e.key.as_str()).collect();
        assert_eq!(epics, vec!["ARCH-1", "ARCH-50"], "an epic stays an epic");
    }

    #[test]
    fn the_other_project_group_is_shown_filtered_and_stepped_through() {
        let mut state = state_with_parents_elsewhere();
        state.expand_all();
        assert!(state.expand_other_project, "Expand all opens it");
        assert_eq!(
            state.shown_row_keys(""),
            keys(&[
                "ARCH-1", "ARCH-2", "ARCH-50", "ARCH-30", "ARCH-31", "ARCH-20", "ARCH-40"
            ]),
            "the group comes after the epics and before No epic"
        );
        // Its heading is a row too, so the issue rows' positions count it.
        assert_eq!(state.tree_row_index("", &IssueKey::new("ARCH-30")), Some(4));

        state.expand_other_project = false;
        state.expand_no_epic = false;
        assert_eq!(
            state.shown_row_keys("arch-31"),
            keys(&["ARCH-31"]),
            "a filter opens the group to its matches"
        );

        state.selected_node_key = Some(IssueKey::new("ARCH-50"));
        state.selected_epic_key = Some(IssueKey::new("ARCH-50"));
        state.expand_other_project = true;
        state.step_selection("", true);
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-30")));

        // Left and Right on one of its rows leave the tree as it is.
        let rows = state.shown_row_keys("");
        state.collapse_selected();
        assert_eq!(state.shown_row_keys(""), rows);
        state.expand_selected();
        assert_eq!(state.shown_row_keys(""), rows);
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-30")));
    }

    #[test]
    fn revealing_an_issue_whose_parent_is_in_another_project_names_the_parent() {
        let mut state = state_with_parents_elsewhere();

        let outcome = state.reveal(&IssueKey::new("ARCH-30"));

        assert_eq!(
            outcome,
            Reveal::ParentInOtherProject {
                parent: IssueKey::new("PLAT-5"),
                via: None,
            }
        );
        assert!(state.expand_other_project);
        assert!(!state.expand_no_epic, "No epic is not opened for it");
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-30")));
        assert_eq!(state.selected_epic_key, None, "no unrelated epic is drawn");
        assert_eq!(
            parents_drawn(&state),
            vec!["PLAT-5"],
            "its parent is drawn above it"
        );

        assert_eq!(
            state.reveal(&IssueKey::new("ARCH-31")),
            Reveal::ParentInOtherProject {
                parent: IssueKey::new("PLAT-5"),
                via: Some(IssueKey::new("ARCH-30")),
            }
        );
        assert!(matches!(
            state.reveal(&IssueKey::new("ARCH-40")),
            Reveal::ParentNotLoaded { .. }
        ));
    }

    #[test]
    fn a_parent_in_this_project_that_was_not_loaded_is_named_not_called_no_epic() {
        let mut state = state_with_parents_elsewhere();

        let outcome = state.reveal(&IssueKey::new("ARCH-40"));

        assert_eq!(
            outcome,
            Reveal::ParentNotLoaded {
                parent: IssueKey::new("ARCH-999"),
                via: None,
            }
        );
        assert!(state.expand_no_epic, "it is still listed under No epic");
        assert_eq!(state.selected_epic_key, None);
        assert_eq!(
            state.unloaded_parent(&IssueKey::new("ARCH-40")),
            Some(&IssueKey::new("ARCH-999"))
        );
        assert_eq!(parents_drawn(&state), vec!["ARCH-999"]);
        assert_eq!(
            parent_marks(&state, "ARCH-999"),
            vec!["not loaded"],
            "its card says so, and nothing of another project"
        );

        assert_eq!(state.reveal(&IssueKey::new("ARCH-20")), Reveal::NoEpic);
        assert_eq!(state.unloaded_parent(&IssueKey::new("ARCH-20")), None);
    }

    #[test]
    fn the_tree_filter_matches_the_parent_key_shown_on_group_rows() {
        let state = state_with_parents_elsewhere();

        assert_eq!(
            state.shown_row_keys("plat-5"),
            keys(&["ARCH-30", "ARCH-31"]),
            "both rows show PLAT-5"
        );
        assert_eq!(
            state.other_project_group("plat-5").map(|g| g.issues.len()),
            Some(2)
        );
        assert_eq!(
            state.shown_row_keys("arch-999"),
            keys(&["ARCH-40"]),
            "the row shows its parent that was not loaded"
        );
    }

    /// `issue`, in the project its key names.
    fn elsewhere(key: &str, type_name: &str, parent: Option<&str>) -> Issue {
        let mut issue = issue(key, type_name, parent);
        issue.project_key = ProjectKey::new(key.split('-').next().unwrap_or(key));
        issue
    }

    /// ARCH's issues, with a parent and a child found in other projects: ARCH-30 under PLAT-5,
    /// an epic; PLAT-12 under ARCH-1; ARCH-41 under PLAT-7, a story whose epic was not
    /// loaded; and ARCH-40 under OPS-2, which Jira did not return.
    fn state_with_relatives() -> HierarchyState {
        let mut state = HierarchyState::default();
        state.set_hierarchy(
            vec![
                issue("ARCH-1", "Epic", None),
                issue("ARCH-2", "Story", Some("ARCH-1")),
                issue("ARCH-30", "Story", Some("PLAT-5")),
                issue("ARCH-31", "Sub-task", Some("ARCH-30")),
                issue("ARCH-40", "Story", Some("OPS-2")),
                issue("ARCH-41", "Story", Some("PLAT-7")),
            ],
            CrossProjectRelatives {
                issues: vec![
                    elsewhere("PLAT-5", "Epic", None),
                    elsewhere("PLAT-12", "Task", Some("ARCH-1")),
                    elsewhere("PLAT-7", "Story", Some("PLAT-1")),
                ],
                missing_parents: [(IssueKey::new("OPS-2"), MissingParent::NotFound)].into(),
                parents: RelativesLookup::Complete,
                children: RelativesLookup::Complete,
                cached_as_of: None,
                from_cache: false,
            },
        );
        state.seed_defaults();
        state
    }

    /// Offline, the note speaks only of issues from other projects the hierarchy refers to.
    #[test]
    fn offline_the_relatives_note_is_only_shown_when_other_projects_are_referred_to() {
        let now = Utc::now();
        let offline = |missing: &[(&str, MissingParent)]| CrossProjectRelatives {
            missing_parents: missing
                .iter()
                .map(|(key, why)| (IssueKey::new(*key), *why))
                .collect(),
            parents: if missing.is_empty() {
                RelativesLookup::NotNeeded
            } else {
                RelativesLookup::Complete
            },
            children: RelativesLookup::Complete,
            from_cache: true,
            ..CrossProjectRelatives::default()
        };
        let mut state = HierarchyState::default();

        state.set_hierarchy(vec![issue("ARCH-1", "Epic", None)], offline(&[]));
        assert_eq!(
            state.relatives_note(now),
            None,
            "nothing from other projects"
        );

        state.set_hierarchy(
            vec![issue("ARCH-2", "Story", Some("OPS-2"))],
            offline(&[("OPS-2", MissingParent::NotCached)]),
        );
        let note = state.relatives_note(now).expect("a parent is not cached");
        assert!(note.contains("Offline"), "{note}");
    }

    #[test]
    fn parents_and_children_in_other_projects_take_their_place_in_the_tree() {
        let mut state = state_with_relatives();

        let epics: Vec<&str> = state.epics().iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            epics,
            vec!["ARCH-1", "PLAT-5"],
            "the other project's epic is an epic"
        );
        let children = |state: &HierarchyState, key: &str| -> Vec<IssueKey> {
            state
                .children_of(&IssueKey::new(key))
                .iter()
                .map(|i| i.key.clone())
                .collect()
        };
        assert_eq!(children(&state, "ARCH-1"), keys(&["ARCH-2", "PLAT-12"]));
        assert_eq!(children(&state, "PLAT-5"), keys(&["ARCH-30"]));
        let other: Vec<(&str, &str)> = state
            .other_project_group("")
            .map(|g| g.issues)
            .unwrap_or_default()
            .into_iter()
            .map(|(i, parent)| (i.key.as_str(), parent.as_str()))
            .collect();
        assert_eq!(
            other,
            vec![("ARCH-40", "OPS-2"), ("ARCH-41", "PLAT-7")],
            "a parent not found, or with no epic here, keeps the group"
        );
        assert!(state.no_epic_group("").is_none());

        assert!(state.is_from_other_project(&IssueKey::new("PLAT-5")));
        assert!(state.is_from_other_project(&IssueKey::new("PLAT-12")));
        assert!(!state.is_from_other_project(&IssueKey::new("ARCH-30")));
        assert_eq!(
            state.missing_parent(&IssueKey::new("OPS-2")),
            Some(MissingParent::NotFound)
        );
        assert_eq!(state.issues().len(), 6, "the project's own issues");
        assert!(
            state.issue(&IssueKey::new("PLAT-12")).is_some(),
            "found by key"
        );
        assert_eq!(
            state.counts(),
            HierarchyCounts {
                epics: 1,
                issues: 6,
                other_project: 3
            }
        );

        state.expand_all();
        assert_eq!(
            state.shown_row_keys(""),
            keys(&[
                "ARCH-1", "ARCH-2", "PLAT-12", "PLAT-5", "ARCH-30", "ARCH-31", "ARCH-40", "ARCH-41"
            ])
        );
        assert_eq!(
            state.shown_row_keys("plat-12"),
            keys(&["ARCH-1", "PLAT-12"])
        );
        assert_eq!(state.shown_row_keys("ops-2"), keys(&["ARCH-40"]));

        state.selected_node_key = Some(IssueKey::new("ARCH-2"));
        state.step_selection("", true);
        assert_eq!(state.selected_node_key, Some(IssueKey::new("PLAT-12")));
        state.step_selection("", true);
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("PLAT-5")));
    }

    /// A sub-task whose parent story and that story's epic are both in another project sits
    /// under them, three levels deep, as in that project.
    #[test]
    fn a_sub_task_under_a_story_and_epic_in_another_project_sits_under_them() {
        let mut state = HierarchyState::default();
        state.set_hierarchy(
            vec![
                issue("ARCH-1", "Epic", None),
                issue("ARCH-50", "Sub-task", Some("PLAT-7")),
            ],
            CrossProjectRelatives {
                issues: vec![
                    elsewhere("PLAT-7", "Story", Some("PLAT-1")),
                    elsewhere("PLAT-1", "Epic", None),
                ],
                parents: RelativesLookup::Complete,
                ..CrossProjectRelatives::default()
            },
        );
        let keys_of = |issues: Vec<&Issue>| -> Vec<String> {
            issues.iter().map(|i| i.key.as_str().to_owned()).collect()
        };

        assert_eq!(keys_of(state.epics()), ["ARCH-1", "PLAT-1"]);
        assert_eq!(
            keys_of(state.children_of(&IssueKey::new("PLAT-1"))),
            ["PLAT-7"]
        );
        assert_eq!(
            keys_of(state.children_of(&IssueKey::new("PLAT-7"))),
            ["ARCH-50"]
        );
        assert!(state.other_project_group("").is_none());
        assert!(state.no_epic_group("").is_none());
        assert_eq!(
            state.reveal(&IssueKey::new("ARCH-50")),
            Reveal::UnderOtherProjectEpic {
                epic: IssueKey::new("PLAT-1")
            }
        );
        assert_eq!(
            state.row_note(&IssueKey::new("PLAT-7")).as_deref(),
            Some("other project")
        );
    }

    #[test]
    fn revealing_an_issue_under_another_projects_epic_shows_that_epic() {
        let mut state = state_with_relatives();

        assert_eq!(
            state.reveal(&IssueKey::new("ARCH-31")),
            Reveal::UnderOtherProjectEpic {
                epic: IssueKey::new("PLAT-5")
            }
        );
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("PLAT-5")));
        assert!(state.expanded_epics.contains(&IssueKey::new("PLAT-5")));
        assert!(state.expanded_children.contains(&IssueKey::new("ARCH-30")));
        assert_eq!(
            parents_drawn(&state),
            vec!["ARCH-30", "PLAT-5"],
            "its story and that story's epic are drawn above it"
        );

        assert_eq!(state.reveal(&IssueKey::new("ARCH-2")), Reveal::InEpic);
        assert_eq!(
            state.reveal(&IssueKey::new("ARCH-40")),
            Reveal::ParentInOtherProject {
                parent: IssueKey::new("OPS-2"),
                via: None
            }
        );
        state.project_key = Some(ProjectKey::new("ARCH"));
        assert_eq!(parents_drawn(&state), vec!["OPS-2"]);
        assert_eq!(
            parent_marks(&state, "OPS-2"),
            vec!["not loaded", "not found", "other project"]
        );
    }

    #[test]
    fn rows_from_other_projects_and_parents_not_found_say_so_in_words() {
        let state = state_with_relatives();
        let note = |key: &str| state.row_note(&IssueKey::new(key));

        assert_eq!(note("PLAT-5").as_deref(), Some("other project"));
        assert_eq!(note("PLAT-12").as_deref(), Some("other project"));
        assert_eq!(note("ARCH-2"), None);
        assert_eq!(note("ARCH-40").as_deref(), Some("parent OPS-2 · not found"));
        assert_eq!(
            note("ARCH-41").as_deref(),
            Some("parent PLAT-7 · no epic here")
        );
    }

    #[test]
    fn a_new_set_of_the_projects_issues_keeps_its_relatives() {
        let mut state = state_with_relatives();

        let mut issues = state.issues().to_vec();
        issues.push(issue("ARCH-50", "Story", Some("PLAT-5")));
        state.set_issues(issues);

        assert_eq!(
            state
                .children_of(&IssueKey::new("PLAT-5"))
                .iter()
                .map(|i| i.key.as_str())
                .collect::<Vec<_>>(),
            vec!["ARCH-30", "ARCH-50"]
        );
        assert_eq!(
            state.issues().len(),
            7,
            "the relatives are not added to them"
        );
        assert!(
            state.is_from_other_project(&IssueKey::new("PLAT-5")),
            "the relatives are kept"
        );
    }

    fn link(id: &str, relation: &str, target: &str) -> IssueLink {
        IssueLink {
            id: id.into(),
            relation: relation.into(),
            target_key: IssueKey::new(target),
            target_summary: format!("Summary of {target}"),
            target_status: None,
            link_type_id: None,
            direction: None,
        }
    }

    fn link_ids(links: &[&IssueLink]) -> Vec<String> {
        links.iter().map(|l| l.id.clone()).collect()
    }

    /// The key of the issue the connection graph is drawn for, if it is drawn.
    fn subject(state: &HierarchyState) -> Option<String> {
        state
            .connection_subject()
            .map(|issue| issue.key.as_str().to_owned())
    }

    /// The parent chain the selected issue's connection graph draws, nearest first.
    fn parents_drawn(state: &HierarchyState) -> Vec<String> {
        let focus = state.connection_subject().expect("a connection graph");
        state
            .connection_input(focus)
            .parents
            .iter()
            .map(|k| k.as_str().to_owned())
            .collect()
    }

    /// What the connection graph's card for `id` says, in words.
    fn text_of(state: &HierarchyState, id: &str) -> CardText {
        let (focus, layout) = state.connection_layout().expect("a connection graph");
        let card = layout
            .cards
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("{id} is drawn"));
        state.card_text(focus, card)
    }

    /// The marks on the card of the parent `key` in the connection graph.
    fn parent_marks(state: &HierarchyState, key: &str) -> Vec<String> {
        text_of(state, &format!("cg-parent-{key}")).marks
    }

    #[test]
    fn the_connection_graph_is_drawn_for_a_selected_issue_that_is_not_an_epic() {
        let mut state = loaded_state();
        assert_eq!(
            state.selected_node_key,
            Some(IssueKey::new("ARCH-2")),
            "seeded"
        );
        assert_eq!(subject(&state).as_deref(), Some("ARCH-2"), "a story");

        state.selected_node_key = Some(IssueKey::new("ARCH-12"));
        assert_eq!(subject(&state).as_deref(), Some("ARCH-12"), "a sub-task");

        state.selected_node_key = Some(IssueKey::new("ARCH-10"));
        assert_eq!(subject(&state), None, "an epic");

        state.selected_node_key = Some(IssueKey::new("ARCH-999"));
        assert_eq!(subject(&state), None, "not loaded");
        assert!(state.connection_layout().is_none());

        state.selected_node_key = None;
        assert_eq!(subject(&state), None, "nothing selected");
    }

    #[test]
    fn the_epic_graph_draws_the_selected_epic_before_the_one_kept_for_the_graph() {
        let mut state = loaded_state();
        let drawn = |state: &HierarchyState| state.epic_drawn().map(|e| e.key.as_str().to_owned());
        assert_eq!(drawn(&state).as_deref(), Some("ARCH-1"), "seeded");

        // As when an epic's menu is opened from its card, which selects only the node.
        state.selected_node_key = Some(IssueKey::new("ARCH-10"));
        assert_eq!(drawn(&state).as_deref(), Some("ARCH-10"));

        state.selected_node_key = Some(IssueKey::new("ARCH-20"));
        assert_eq!(
            drawn(&state).as_deref(),
            Some("ARCH-1"),
            "kept for the graph"
        );

        state.selected_epic_key = None;
        state.selected_node_key = None;
        assert_eq!(drawn(&state).as_deref(), Some("ARCH-1"), "the first epic");
    }

    #[test]
    fn the_connection_graph_follows_the_parent_chain_children_and_links() {
        let mut story = issue("ARCH-11", "Story", Some("ARCH-10"));
        story.links = vec![
            link("1", "relates to", "ARCH-20"),
            link("2", "is blocked by", "PLAT-4"),
        ];
        let mut state = HierarchyState::default();
        state.set_issues(vec![
            issue("ARCH-10", "Epic", Some("ARCH-5")),
            story,
            issue("ARCH-12", "Sub-task", Some("ARCH-11")),
            issue("ARCH-13", "Sub-task", Some("ARCH-11")),
            issue("ARCH-20", "Story", None),
        ]);
        let input = |state: &HierarchyState, key: &str| {
            let focus = state.issue(&IssueKey::new(key)).expect("loaded");
            state.connection_input(focus)
        };
        let keys = |keys: &[IssueKey]| -> Vec<String> {
            keys.iter().map(|k| k.as_str().to_owned()).collect()
        };

        let story = input(&state, "ARCH-11");
        assert_eq!(
            keys(&story.parents),
            vec!["ARCH-10", "ARCH-5"],
            "up through the epic, to the parent it names that was not loaded"
        );
        let children: Vec<String> = story
            .children
            .iter()
            .map(|(k, _)| k.as_str().to_owned())
            .collect();
        assert_eq!(children, vec!["ARCH-12", "ARCH-13"]);
        let links: Vec<(&str, &str)> = story
            .links
            .iter()
            .map(|l| (l.relation.as_str(), l.target.as_str()))
            .collect();
        assert_eq!(
            links,
            vec![("is blocked by", "PLAT-4"), ("relates to", "ARCH-20")],
            "in the order the links are listed"
        );
        assert_eq!(
            keys(&input(&state, "ARCH-12").parents),
            vec!["ARCH-11", "ARCH-10", "ARCH-5"]
        );

        // A loop in the chain ends where it comes back round.
        state.set_issues(vec![
            issue("ARCH-1", "Story", Some("ARCH-2")),
            issue("ARCH-2", "Story", Some("ARCH-3")),
            issue("ARCH-3", "Story", Some("ARCH-1")),
        ]);
        assert_eq!(
            keys(&input(&state, "ARCH-1").parents),
            vec!["ARCH-2", "ARCH-3"]
        );

        // A long chain is cut off at its bound.
        let chain: Vec<Issue> = (1..=9)
            .map(|n| {
                let parent = format!("ARCH-{}", n + 1);
                issue(&format!("ARCH-{n}"), "Story", Some(parent.as_str()))
            })
            .collect();
        state.set_issues(chain);
        assert_eq!(input(&state, "ARCH-1").parents.len(), PARENT_CHAIN_MAX);
    }

    /// Cards for issues not loaded are drawn from what the issue carries about them, and say
    /// in words that they are not loaded, why a parent was not, and which are in another
    /// project.
    #[test]
    fn connection_cards_say_in_words_what_is_not_loaded_or_in_another_project() {
        let mut state = state_with_relatives();
        state.project_key = Some(ProjectKey::new("ARCH"));
        let mut arch_40 = issue("ARCH-40", "Story", Some("OPS-2"));
        let mut far = link("8", "is blocked by", "PLAT-77");
        far.target_status = Some("In Progress".into());
        arch_40.links = vec![far, link("9", "relates to", "ARCH-2")];
        state.replace_issue(arch_40);
        state.selected_node_key = Some(IssueKey::new("ARCH-40"));

        let parent = text_of(&state, "cg-parent-OPS-2");
        assert_eq!(parent.key, Some(IssueKey::new("OPS-2")));
        assert_eq!(
            parent.marks,
            vec!["not loaded", "not found", "other project"]
        );
        assert_eq!(parent.status, None, "nothing is known of it but its key");
        assert_eq!(
            parent.aria_label,
            "parent OPS-2 (not loaded, not found, other project). Opens in a tab."
        );

        let far = text_of(&state, "cg-link-8");
        assert_eq!(far.summary, "Summary of PLAT-77", "the link's own summary");
        assert_eq!(far.status.as_deref(), Some("In Progress"), "and status");
        assert_eq!(far.category, None);
        assert_eq!(far.marks, vec!["not loaded", "other project"]);
        assert_eq!(
            far.aria_label,
            "is blocked by PLAT-77: Summary of PLAT-77 (not loaded, other project). Opens in a \
             tab."
        );

        let near = text_of(&state, "cg-link-9");
        assert_eq!(near.summary, "ARCH-2 summary", "the loaded issue's summary");
        assert_eq!(near.status.as_deref(), Some("To Do"));
        assert_eq!(near.category, Some(StatusCategory::ToDo));
        assert!(near.marks.is_empty(), "{:?}", near.marks);
        assert_eq!(
            near.aria_label,
            "relates to ARCH-2: ARCH-2 summary. Opens in a tab."
        );

        let focus = text_of(&state, "cg-focus-ARCH-40");
        assert_eq!(
            focus.aria_label,
            "Selected issue ARCH-40: ARCH-40 summary. Opens in a tab."
        );

        // A loaded relative in another project: from the hierarchy, marked.
        state.selected_node_key = Some(IssueKey::new("ARCH-30"));
        let epic = text_of(&state, "cg-parent-PLAT-5");
        assert_eq!(epic.summary, "PLAT-5 summary");
        assert_eq!(epic.marks, vec!["other project"]);
        assert_eq!(epic.issue_type.map(|t| t.name).as_deref(), Some("Epic"));
    }

    #[test]
    fn the_graph_cursor_moves_between_cards_and_says_what_each_opens() {
        let mut story = issue("ARCH-11", "Story", Some("ARCH-10"));
        story.links = (0..7)
            .map(|n| link(&n.to_string(), "relates to", &format!("ARCH-{}", 30 + n)))
            .collect();
        let mut state = HierarchyState::default();
        state.set_issues(vec![
            issue("ARCH-10", "Epic", None),
            story,
            issue("ARCH-12", "Sub-task", Some("ARCH-11")),
        ]);
        state.selected_node_key = Some(IssueKey::new("ARCH-11"));
        let target = |state: &HierarchyState| state.graph_target_at_cursor();

        assert_eq!(target(&state), None, "not until the graph is entered");
        assert!(state.start_graph_cursor());
        assert_eq!(state.graph_cursor_card(), Some("cg-focus-ARCH-11"));
        assert!(state.scroll_to_cursor.replace(false), "brought into view");
        assert_eq!(
            target(&state),
            Some(GraphTarget {
                key: IssueKey::new("ARCH-11"),
                summary: Some("ARCH-11 summary".into()),
                stands_for: None,
            })
        );

        state.step_graph_cursor(CardStep::Up);
        assert_eq!(state.graph_cursor_card(), Some("cg-parent-ARCH-10"));
        assert!(state.scroll_to_cursor.get());
        state.step_graph_cursor(CardStep::Down);
        state.step_graph_cursor(CardStep::Down);
        assert_eq!(state.graph_cursor_card(), Some("cg-child-ARCH-12"));
        state.step_graph_cursor(CardStep::Up);
        state.step_graph_cursor(CardStep::Left);
        assert_eq!(state.graph_cursor_card(), Some("cg-link-0"));
        assert_eq!(
            target(&state).map(|t| t.key),
            Some(IssueKey::new("ARCH-30"))
        );
        for _ in 0..4 {
            state.step_graph_cursor(CardStep::Down);
        }
        // Seven links: four cards and "3 more", which opens the issue, whose tab lists them.
        assert_eq!(state.graph_cursor_card(), Some("cg-more-links-relates to"));
        assert_eq!(
            target(&state),
            Some(GraphTarget {
                key: IssueKey::new("ARCH-11"),
                summary: Some("ARCH-11 summary".into()),
                stands_for: Some("3 more relates to links".into()),
            })
        );
        assert_eq!(
            text_of(&state, "cg-more-links-relates to").aria_label,
            "3 more relates to links, not drawn. Opens ARCH-11 in a tab, which lists them all."
        );

        // Another issue selected: the cursor was not on its graph.
        state.selected_node_key = Some(IssueKey::new("ARCH-12"));
        assert_eq!(target(&state), None);
        assert_eq!(state.graph_cursor_card(), None);
        // An epic selected: the epic graph is drawn, and its links have no cards.
        state.selected_node_key = Some(IssueKey::new("ARCH-10"));
        assert!(!state.start_graph_cursor(), "it has no links");
        assert_eq!(state.graph_cursor_card(), None);
    }

    #[test]
    fn links_are_listed_blocked_by_then_blocks_then_the_rest_in_jiras_words() {
        let links = vec![
            link("1", "relates to", "ARCH-9"),
            link("2", "blocks", "ARCH-3"),
            link("3", "is blocked by", "PLAT-4"),
            link("4", "Blocks", "ARCH-5"),
            link("5", "is cloned by", "ARCH-6"),
        ];
        let groups = group_links(&links);
        assert_eq!(link_ids(&groups.blocked_by), ["3"]);
        assert_eq!(link_ids(&groups.blocks), ["2", "4"]);
        assert_eq!(link_ids(&groups.others), ["1", "5"]);
        assert_eq!(link_ids(&groups.in_order()), ["3", "2", "4", "1", "5"]);
        assert_eq!(link_label(&links[4]), "is cloned by");
        assert_eq!(link_label(&links[3]), "Blocks", "Jira's words, as given");
        assert_eq!(
            link_aria_label(&links[2]),
            "is blocked by PLAT-4: Summary of PLAT-4. Opens in a tab."
        );
    }

    #[test]
    fn the_graph_cursor_steps_through_a_selected_epics_link_rows_only() {
        let mut first = issue("ARCH-1", "Epic", None);
        first.links = vec![
            link("1", "blocks", "ARCH-2"),
            link("2", "relates to", "ARCH-3"),
        ];
        let mut state = HierarchyState::default();
        state.set_issues(vec![first, issue("ARCH-2", "Story", None)]);
        state.selected_node_key = Some(IssueKey::new("ARCH-1"));
        let at = |state: &HierarchyState| {
            state
                .graph_target_at_cursor()
                .map(|t| t.key.as_str().to_owned())
        };

        assert_eq!(at(&state), None, "no link until the links are entered");
        assert!(state.start_graph_cursor());
        assert_eq!(at(&state).as_deref(), Some("ARCH-2"));
        assert_eq!(state.graph_cursor_row(), Some(0));
        state.step_graph_cursor(CardStep::Down);
        assert_eq!(at(&state).as_deref(), Some("ARCH-3"));
        state.step_graph_cursor(CardStep::Right);
        assert_eq!(at(&state).as_deref(), Some("ARCH-3"), "stays on the last");
        state.step_graph_cursor(CardStep::Up);
        state.step_graph_cursor(CardStep::Left);
        assert_eq!(at(&state).as_deref(), Some("ARCH-2"), "stays on the first");

        state.selected_node_key = Some(IssueKey::new("ARCH-2"));
        assert_eq!(at(&state), None, "another issue's links are not stepped");
        state.set_issues(vec![issue("ARCH-1", "Epic", None)]);
        state.selected_node_key = Some(IssueKey::new("ARCH-1"));
        assert!(
            !state.start_graph_cursor(),
            "an epic without links has none"
        );
    }

    #[test]
    fn the_relatives_note_says_what_was_not_loaded_and_why() {
        let now = Utc::now();
        let mut relatives = CrossProjectRelatives::default();
        assert_eq!(relatives_note(&relatives, now), None);
        relatives.parents = RelativesLookup::Complete;
        relatives.children = RelativesLookup::Complete;
        assert_eq!(relatives_note(&relatives, now), None, "all found");

        relatives.parents = RelativesLookup::Failed(JiraError::RateLimited {
            retry_after_secs: Some(30),
        });
        let note = relatives_note(&relatives, now).expect("a note");
        assert!(note.contains("parents") && note.contains("30 s"), "{note}");

        // An answer that was not Jira's is not taken for a slow one (#145).
        relatives.parents = RelativesLookup::Failed(JiraError::UnreadableResponse("x".into()));
        let note = relatives_note(&relatives, now).expect("a note");
        assert!(note.contains("could not be read"), "{note}");

        relatives.parents = RelativesLookup::Failed(JiraError::Forbidden("no".into()));
        relatives.children = RelativesLookup::Capped;
        let note = relatives_note(&relatives, now).expect("a note");
        assert!(note.contains("refused"), "{note}");
        assert!(
            note.contains("children") && note.contains("first"),
            "{note}"
        );

        let offline = CrossProjectRelatives {
            from_cache: true,
            cached_as_of: Some(now - chrono::Duration::hours(3)),
            parents: RelativesLookup::Complete,
            ..CrossProjectRelatives::default()
        };
        let note = relatives_note(&offline, now).expect("a note offline");
        assert!(note.contains("Offline") && note.contains("3h"), "{note}");
    }

    #[test]
    fn selecting_an_epic_after_a_reveal_without_one_draws_it_again() {
        let mut state = loaded_state();
        state.reveal(&IssueKey::new("ARCH-20"));

        state.step_selection("", false);

        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-10")));
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ARCH-10")));
        assert_eq!(subject(&state), None, "an epic gets the epic graph");
    }

    fn keys(rows: &[&str]) -> Vec<IssueKey> {
        rows.iter().map(|k| IssueKey::new(*k)).collect()
    }

    #[test]
    fn the_shown_rows_follow_the_open_groups_and_the_filter() {
        let mut state = loaded_state();
        assert_eq!(
            state.shown_row_keys(""),
            keys(&["ARCH-1", "ARCH-2", "ARCH-10"]),
            "the second epic and No epic are closed"
        );

        state.expand_no_epic = true;
        state.expanded_epics.insert(IssueKey::new("ARCH-10"));
        state.expanded_children.insert(IssueKey::new("ARCH-11"));
        assert_eq!(
            state.shown_row_keys(""),
            keys(&[
                "ARCH-1", "ARCH-2", "ARCH-10", "ARCH-11", "ARCH-12", "ARCH-20"
            ])
        );

        state.expanded_epics.clear();
        assert_eq!(
            state.shown_row_keys("arch-12"),
            keys(&["ARCH-10", "ARCH-11", "ARCH-12"]),
            "a filter opens the rows leading to a match"
        );
    }

    #[test]
    fn stepping_the_selection_moves_through_the_shown_rows_and_their_epics() {
        let mut state = loaded_state();
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-2")));

        state.step_selection("", true);
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-10")));
        assert_eq!(
            state.selected_epic_key,
            Some(IssueKey::new("ARCH-10")),
            "the graph follows the selected row's epic"
        );
        assert!(state.scroll_to_selected.get(), "the row is scrolled to");

        state.step_selection("", true);
        assert_eq!(
            state.selected_node_key,
            Some(IssueKey::new("ARCH-10")),
            "the last row stays selected"
        );

        state.step_selection("", false);
        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-2")));
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ARCH-1")));
    }

    #[test]
    fn stepping_from_a_hidden_selection_selects_the_first_shown_row() {
        let mut state = loaded_state();

        state.step_selection("arch-12", true);

        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-10")));
    }

    #[test]
    fn stepping_to_an_issue_without_an_epic_keeps_the_graph_epic() {
        let mut state = loaded_state();
        state.expand_no_epic = true;
        state.selected_node_key = Some(IssueKey::new("ARCH-10"));
        state.selected_epic_key = Some(IssueKey::new("ARCH-10"));

        state.step_selection("", true);

        assert_eq!(state.selected_node_key, Some(IssueKey::new("ARCH-20")));
        assert_eq!(state.selected_epic_key, Some(IssueKey::new("ARCH-10")));
    }

    #[test]
    fn revealing_an_issue_that_was_not_loaded_changes_nothing() {
        let mut state = loaded_state();
        let selected_before = state.selected_node_key.clone();

        let outcome = state.reveal(&IssueKey::new("ARCH-999"));

        assert_eq!(outcome, Reveal::NotLoaded);
        assert_eq!(state.selected_node_key, selected_before);
        assert!(!state.scroll_to_selected.get());
    }

    #[test]
    fn epic_graph_geometry_matches_spec_table() {
        let kids = vec![
            IssueKey::new("ARCH-124"),
            IssueKey::new("ARCH-121"),
            IssueKey::new("ARCH-119"),
            IssueKey::new("ARCH-126"),
            IssueKey::new("ARCH-112"),
        ];
        let subs = vec![
            vec![
                IssueKey::new("ARCH-140"),
                IssueKey::new("ARCH-141"),
                IssueKey::new("ARCH-142"),
            ],
            vec![IssueKey::new("ARCH-143")],
            vec![],
            vec![IssueKey::new("ARCH-144"), IssueKey::new("ARCH-145")],
            vec![],
        ];
        // One adjacent left-to-right (0->1), one non-adjacent (0->3)
        let layout = compute_epic_graph_layout(&kids, &subs, &[(0, 1), (0, 3)]);

        // Width = max(5*150 + 4*36 + 56, 700) = max(950, 700) = 950
        assert_eq!(layout.width, 950.0);
        // Epic centred horizontally
        assert_eq!(layout.epic_left, 950.0 / 2.0 - 130.0);
        // Sub-task positions: left = child left + 22, top = 272 + 42*j
        assert_eq!(layout.subtasks[0].left, layout.children[0].left + 22.0);
        assert_eq!(layout.subtasks[0].top, 272.0);
        assert_eq!(layout.subtasks[2].top, 272.0 + 84.0);
        // Content bottom = 272 + 2*42 + 32 = 388; first routed lane = 388 + 16 = 404; height = 432
        assert_eq!(layout.height, 432.0);
        assert!(matches!(
            layout.block_edges[0],
            BlockEdgeGeometry::Adjacent { y, .. } if (y - 226.0).abs() < 0.01
        ));
        assert!(matches!(
            layout.block_edges[1],
            BlockEdgeGeometry::Routed { lane_y, .. } if (lane_y - 404.0).abs() < 0.01
        ));
    }

    #[test]
    fn a_kept_graph_scroll_yields_to_a_new_scroll_or_epic() {
        let mut state = HierarchyState {
            selected_epic_key: Some(IssueKey::new("ARCH-1")),
            ..HierarchyState::default()
        };
        let chosen = point(px(-100.0), px(0.0));
        state.graph_scroll.set_offset(chosen);
        state.keep_graph_scroll();
        assert_eq!(state.graph_scroll.offset(), chosen);

        // Scrolled by the user since: that offset is kept instead.
        let scrolled = point(px(-30.0), px(0.0));
        state.graph_scroll.set_offset(scrolled);
        state.keep_graph_scroll();
        assert_eq!(state.graph_scroll.offset(), scrolled);

        // Pulled to the start while another epic is shown: the old offset is not brought back.
        state.graph_scroll.set_offset(point(px(0.0), px(0.0)));
        state.selected_epic_key = Some(IssueKey::new("ARCH-2"));
        state.keep_graph_scroll();
        assert_eq!(state.graph_scroll.offset(), point(px(0.0), px(0.0)));
    }

    #[test]
    fn the_no_epic_group_follows_the_filter() {
        let state = loaded_state();
        assert!(!state.expand_no_epic, "No epic starts closed");

        let unfiltered = state.no_epic_group("").expect("ARCH-20 has no epic");
        assert_eq!(unfiltered.issues.len(), 1);
        assert!(!unfiltered.open, "closed until opened");

        let matching = state
            .no_epic_group("arch-20")
            .expect("ARCH-20 matches the filter");
        assert_eq!(matching.issues.len(), 1);
        assert!(matching.open, "a filter opens it, as it opens the epics");
        assert_eq!(
            state.shown_row_keys("arch-20"),
            keys(&["ARCH-20"]),
            "the match is a shown row"
        );

        assert!(
            state.no_epic_group("arch-12").is_none(),
            "no issue without an epic matches, so the group is not shown"
        );
    }

    /// A project of `epics` epics, each with `stories` stories, the first story of each with
    /// `subtasks` sub-tasks, and `orphans` stories with no epic.
    fn large_project(epics: usize, stories: usize, subtasks: usize, orphans: usize) -> Vec<Issue> {
        let mut issues = Vec::new();
        for e in 0..epics {
            let epic = format!("BIG-{}", e * 1000);
            issues.push(issue(&epic, "Epic", None));
            for s in 1..=stories {
                let story = format!("BIG-{}", e * 1000 + s);
                issues.push(issue(&story, "Story", Some(&epic)));
                if s == 1 {
                    for t in 0..subtasks {
                        let sub = format!("BIG-{}", e * 1000 + 500 + t);
                        issues.push(issue(&sub, "Sub-task", Some(&story)));
                    }
                }
            }
        }
        for o in 0..orphans {
            issues.push(issue(&format!("BIG-{}", 900_000 + o), "Story", None));
        }
        issues
    }

    #[test]
    fn building_and_reading_a_large_hierarchy_does_not_rescan_its_issues() {
        let issues = large_project(95, 15, 4, 100);
        assert_eq!(issues.len(), 2_000);
        let mut state = HierarchyState::default();

        let before = full_scans();
        state.set_issues(issues);
        state.seed_defaults();
        let built = full_scans() - before;
        assert!(
            built <= 3,
            "a load makes a fixed number of passes, not {built}"
        );

        state.expand_all();
        let all_rows = state.shown_row_keys("");
        assert_eq!(all_rows.len(), 2_000, "every issue is a shown row");
        state.shown_row_keys("big-1");
        state.no_epic_group("big-9");
        state.other_project_group("big-9");
        state.step_selection("", true);
        state.reveal(&IssueKey::new("BIG-94502"));
        state.expand_selected();
        assert_eq!(
            full_scans() - before,
            built,
            "rows, the No epic group, selection and reveal read the load's lookups"
        );
    }

    #[test]
    fn the_lookups_match_a_scan_of_the_issues() {
        let mut issues = large_project(3, 4, 2, 2);
        // A story under a story, and an epic under an epic, as Jira can return.
        issues.push(issue("BIG-7000", "Story", Some("BIG-1")));
        issues.push(issue("BIG-7001", "Epic", Some("BIG-0")));
        issues.push(issue("BIG-7002", "Story", Some("GONE-1")));
        // A sub-task under that, a story whose parent in this project was not loaded, and an
        // epic under another project's issue.
        issues.push(issue("BIG-7003", "Sub-task", Some("BIG-7002")));
        issues.push(issue("BIG-7004", "Story", Some("BIG-99999")));
        issues.push(issue("BIG-7005", "Epic", Some("GONE-2")));
        let mut state = HierarchyState::default();
        state.set_issues(issues.clone());

        let keys_of = |list: Vec<&Issue>| -> Vec<IssueKey> {
            list.into_iter().map(|i| i.key.clone()).collect()
        };
        assert_eq!(keys_of(state.epics()), keys_of(collect_epics(&issues)));
        for parent in &issues {
            assert_eq!(
                keys_of(state.children_of(&parent.key)),
                keys_of(collect_children_of(&issues, &parent.key)),
                "children of {}",
                parent.key
            );
        }
        let no_epic = state
            .no_epic_group("")
            .map(|g| g.issues)
            .unwrap_or_default();
        assert_eq!(keys_of(no_epic), keys_of(collect_no_epic_issues(&issues)));
        let other_project: Vec<(IssueKey, IssueKey)> = state
            .other_project_group("")
            .map(|g| g.issues)
            .unwrap_or_default()
            .into_iter()
            .map(|(i, parent)| (i.key.clone(), parent.clone()))
            .collect();
        let expected: Vec<(IssueKey, IssueKey)> = collect_other_project_issues(&issues)
            .into_iter()
            .map(|(i, parent)| (i.key.clone(), parent))
            .collect();
        assert_eq!(other_project, expected);
        assert_eq!(expected.len(), 2, "BIG-7002 and its sub-task");
    }

    #[test]
    fn only_the_visible_dots_of_a_large_graph_are_drawn() {
        let dots = visible_grid_dots(4_000.0, 4_000.0, (100.0, 200.0), (500.0, 500.0));
        assert!(
            dots.len() <= 21 * 16,
            "{} dots drawn for a 400 by 300 view",
            dots.len()
        );
        assert!(dots.contains(&(110.0, 210.0)));
        assert!(dots.contains(&(490.0, 490.0)));
        for &(x, y) in &dots {
            assert!((98.5..=500.0).contains(&x) && (198.5..=500.0).contains(&y));
            assert_eq!((x - 10.0) % 20.0, 0.0, "on the grid: {x}");
            assert_eq!((y - 10.0) % 20.0, 0.0, "on the grid: {y}");
        }

        assert!(
            visible_grid_dots(700.0, 400.0, (800.0, 0.0), (900.0, 400.0)).is_empty(),
            "nothing of the graph is visible"
        );
        assert_eq!(
            visible_grid_dots(700.0, 400.0, (0.0, 0.0), (700.0, 400.0)).len(),
            35 * 20,
            "a graph in full view draws its whole grid"
        );
    }
}
