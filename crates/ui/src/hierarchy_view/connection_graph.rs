//! The connection graph (#128): how an issue that is not an epic is connected, drawn in the
//! Hierarchy's graph pane in place of the epic graph. Only plain data goes in and out, so the
//! layout and the keyboard's movement between cards are tested without a window.
//!
//! The shape, in logical pixels:
//!
//! - the issue itself (the focus card) in the middle;
//! - its parent chain above it, nearest first, in one centred column, as far up as is known;
//! - its children in a row below, centred, each with its own children stacked under it;
//! - its links beside it, grouped by relation in Jira's words: `is blocked by` on the left,
//!   `blocks` on the right, and each other relation on whichever side has fewer cards.
//!
//! Large link and child counts are collapsed into an "N more" card; see the bounds below.

use rusty_jira_domain::IssueKey;

/// Space around the graph.
pub const CG_MARGIN: f32 = 28.0;
/// The focus card: the issue the graph is drawn for.
pub const CG_FOCUS_W: f32 = 240.0;
pub const CG_FOCUS_H: f32 = 76.0;
/// Parent, child, link and "N more" cards.
pub const CG_CARD_W: f32 = 180.0;
pub const CG_CARD_H: f32 = 64.0;
/// Between a parent card and the card below it.
pub const CG_ROW_GAP: f32 = 40.0;
/// From the lowest of the focus card and the link columns to the children's tops; the bus
/// runs 20 px above the children.
pub const CG_CHILD_DROP: f32 = 48.0;
pub const CG_BUS_ABOVE_CHILD: f32 = 20.0;
/// Between children in their row.
pub const CG_CHILD_GAP: f32 = 20.0;
/// Between the focus card and a link column; the links' trunk runs down its middle.
pub const CG_SIDE_GAP: f32 = 80.0;
/// A link group's heading, which names its relation, above its cards.
pub const CG_HEADING_H: f32 = 22.0;
/// Between cards in a link column, and between link groups.
pub const CG_LINK_GAP: f32 = 10.0;
pub const CG_GROUP_GAP: f32 = 18.0;
/// A child's children: small cards stacked under it on a rail, as sub-tasks are on the epic
/// graph.
pub const CG_SUB_W: f32 = 160.0;
pub const CG_SUB_H: f32 = 32.0;
pub const CG_SUB_TOP: f32 = 14.0;
pub const CG_SUB_STEP: f32 = 42.0;
pub const CG_SUB_INDENT: f32 = 20.0;
pub const CG_SUB_RAIL: f32 = 10.0;
/// The narrowest the graph is drawn, as the epic graph's 700 px, less its wider margins.
pub const CG_MIN_WIDTH: f32 = 640.0;

/// The most cards a relation's group takes, its "N more" card included: most issues have one
/// to three links of a kind, and five cards (about 370 px) keep one busy relation from pushing
/// the others out of view.
pub const LINKS_SHOWN_PER_RELATION: usize = 5;
/// The most link cards drawn in all, not counting "N more" cards: about eight a side, which is
/// about the height of the graph pane on a 1080p screen, so the links stay in view and the
/// arrow keys reach any of them in a few presses. A relation past this bound is drawn as one
/// "N more" card, so every relation is still named.
pub const LINKS_SHOWN_IN_ALL: usize = 15;
/// The most cards in the children's row, its "N more" card included: six cards are about
/// 1,180 px wide, a wide graph pane.
pub const CHILDREN_SHOWN: usize = 6;
/// The most cards stacked under a child, its "N more" card included.
pub const GRANDCHILDREN_SHOWN: usize = 3;
/// How far up the parent chain is drawn: a sub-task, its story, their epic and two levels
/// above that. A drawing bound, not a claim about Jira: a longer chain shows nothing above the
/// fifth parent. A chain that loops ends where it comes back round.
pub const PARENT_CHAIN_MAX: usize = 5;

/// What the connection graph is drawn from: keys and relations only.
#[derive(Debug, Clone)]
pub struct ConnectionInput {
    /// The issue the graph is drawn for.
    pub focus: IssueKey,
    /// Its parent chain, its parent first, then that parent's parent and so on.
    pub parents: Vec<IssueKey>,
    /// Its children, in order, each with its own children.
    pub children: Vec<(IssueKey, Vec<IssueKey>)>,
    /// Its links, in the order they are listed.
    pub links: Vec<LinkInput>,
}

/// One of the focus issue's links.
#[derive(Debug, Clone)]
pub struct LinkInput {
    /// The link's id, which names its card.
    pub id: String,
    /// Its relation from the focus issue's side, in Jira's words.
    pub relation: String,
    /// The issue at its other end.
    pub target: IssueKey,
}

/// What a card stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardRole {
    /// The issue the graph is drawn for.
    Focus(IssueKey),
    /// An issue in its parent chain; `depth` 1 is its parent.
    Parent { key: IssueKey, depth: usize },
    /// One of its children.
    Child(IssueKey),
    /// A child of the child `parent`.
    Grandchild { key: IssueKey, parent: IssueKey },
    /// The issue at the other end of a link.
    Link {
        id: String,
        relation: String,
        target: IssueKey,
    },
    /// `count` more issues of a kind, not drawn.
    More { of: MoreOf, count: usize },
}

/// What an "N more" card stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoreOf {
    /// Links with this relation.
    Links(String),
    /// The focus issue's children.
    Children,
    /// The children of this child.
    ChildrenOf(IssueKey),
}

/// A card's place in the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionCard {
    /// Unique within the graph: names the card's element and keeps the keyboard on it.
    pub id: String,
    pub role: CardRole,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl ConnectionCard {
    /// The card's centre.
    pub fn centre(&self) -> (f32, f32) {
        (self.left + self.width / 2.0, self.top + self.height / 2.0)
    }

    /// The issue the card shows, if it shows one.
    pub fn key(&self) -> Option<&IssueKey> {
        match &self.role {
            CardRole::Focus(key)
            | CardRole::Parent { key, .. }
            | CardRole::Child(key)
            | CardRole::Grandchild { key, .. }
            | CardRole::Link { target: key, .. } => Some(key),
            CardRole::More { .. } => None,
        }
    }
}

/// How a card is related to the one its edge comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    Parent,
    Child,
    Link,
}

/// A line from a card to the card it is related to, as points to join in order.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionEdge {
    pub kind: EdgeKind,
    /// The relation from the focus issue's side: `parent`, `child`, or a link's relation.
    pub label: String,
    /// The id of the card the edge leads to.
    pub to: String,
    pub points: Vec<(f32, f32)>,
}

/// Words drawn on the graph that say what its edges are: a link group's relation, or
/// `parent` and `child` beside those lines.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeLabel {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub width: f32,
}

/// Where everything in the connection graph goes.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionLayout {
    pub width: f32,
    pub height: f32,
    /// The focus card first, then its parents, links, children and their children.
    pub cards: Vec<ConnectionCard>,
    pub edges: Vec<ConnectionEdge>,
    pub labels: Vec<EdgeLabel>,
}

impl ConnectionLayout {
    /// The card with `id`, by position.
    pub fn position(&self, id: &str) -> Option<usize> {
        self.cards.iter().position(|card| card.id == id)
    }
}

/// A direction the arrow keys move between cards in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardStep {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// A relation's links, as drawn: those shown, and how many more there are.
struct LinkGroup<'a> {
    relation: &'a str,
    shown: Vec<&'a LinkInput>,
    more: usize,
    side: Side,
}

impl LinkGroup<'_> {
    /// How many cards it takes, its "N more" card included.
    fn slots(&self) -> usize {
        self.shown.len() + usize::from(self.more > 0)
    }
}

/// Whether `relation` is the blocking side of a Blocks link.
pub(crate) fn is_blocks(relation: &str) -> bool {
    relation.eq_ignore_ascii_case("blocks")
}

/// Whether `relation` is the blocked side of a Blocks link.
pub(crate) fn is_blocked_by(relation: &str) -> bool {
    relation.to_ascii_lowercase().contains("blocked by")
}

/// Groups `links` by relation, ignoring case, in the order the relations first appear, with
/// what blocks the issue first and what it blocks next; bounds each group and all of them;
/// and puts each on a side.
fn link_groups(links: &[LinkInput]) -> Vec<LinkGroup<'_>> {
    let mut by_relation: Vec<(&str, Vec<&LinkInput>)> = Vec::new();
    for link in links {
        match by_relation
            .iter_mut()
            .find(|(relation, _)| relation.eq_ignore_ascii_case(&link.relation))
        {
            Some((_, group)) => group.push(link),
            None => by_relation.push((&link.relation, vec![link])),
        }
    }
    let rank = |relation: &str| {
        if is_blocked_by(relation) {
            0
        } else if is_blocks(relation) {
            1
        } else {
            2
        }
    };
    by_relation.sort_by_key(|(relation, _)| rank(relation));

    let mut room = LINKS_SHOWN_IN_ALL;
    let (mut left, mut right) = (0, 0);
    let mut groups = Vec::with_capacity(by_relation.len());
    for (relation, mut links) in by_relation {
        let allowed = LINKS_SHOWN_PER_RELATION.min(room);
        let shown = if links.len() <= allowed {
            links.len()
        } else {
            // One of its places goes to the "N more" card.
            allowed.saturating_sub(1)
        };
        let more = links.len() - shown;
        links.truncate(shown);
        room -= shown;
        let mut group = LinkGroup {
            relation,
            shown: links,
            more,
            side: Side::Left,
        };
        group.side = if is_blocked_by(relation) {
            Side::Left
        } else if is_blocks(relation) || right < left {
            Side::Right
        } else {
            Side::Left
        };
        match group.side {
            Side::Left => left += group.slots(),
            Side::Right => right += group.slots(),
        }
        groups.push(group);
    }
    groups
}

/// Lays out the connection graph of `input`'s focus issue; see the module's documentation for
/// its shape.
pub fn compute_connection_graph_layout(input: &ConnectionInput) -> ConnectionLayout {
    let groups = link_groups(&input.links);
    let on = |side: Side| groups.iter().filter(move |g| g.side == side);
    let has_side = !groups.is_empty();

    // Children: up to CHILDREN_SHOWN places, the last an "N more" card when they do not fit.
    let (shown_children, more_children) = bounded(&input.children, CHILDREN_SHOWN);
    let child_slots = shown_children.len() + usize::from(more_children > 0);
    let row_w = if child_slots == 0 {
        0.0
    } else {
        child_slots as f32 * CG_CARD_W + (child_slots - 1) as f32 * CG_CHILD_GAP
    };
    let side_extent = if has_side {
        CG_SIDE_GAP + CG_CARD_W
    } else {
        0.0
    };
    let top_w = CG_FOCUS_W + 2.0 * side_extent;
    let width = (top_w.max(row_w) + 2.0 * CG_MARGIN).max(CG_MIN_WIDTH);
    let centre_x = width / 2.0;

    let mut cards = Vec::new();
    let mut edges = Vec::new();
    let mut labels = Vec::new();

    // The focus card, under its parents.
    let parents = input.parents.len();
    let focus_left = centre_x - CG_FOCUS_W / 2.0;
    let focus_top = CG_MARGIN + parents as f32 * (CG_CARD_H + CG_ROW_GAP);
    let focus_mid = focus_top + CG_FOCUS_H / 2.0;
    cards.push(ConnectionCard {
        id: format!("cg-focus-{}", input.focus),
        role: CardRole::Focus(input.focus.clone()),
        left: focus_left,
        top: focus_top,
        width: CG_FOCUS_W,
        height: CG_FOCUS_H,
    });

    // The parent chain, nearest just above the focus card.
    let mut below_top = focus_top;
    for (at, key) in input.parents.iter().enumerate() {
        let top = below_top - CG_ROW_GAP - CG_CARD_H;
        let id = format!("cg-parent-{key}");
        let bottom = top + CG_CARD_H;
        edges.push(ConnectionEdge {
            kind: EdgeKind::Parent,
            label: "parent".to_owned(),
            to: id.clone(),
            points: vec![(centre_x, below_top), (centre_x, bottom)],
        });
        labels.push(EdgeLabel {
            text: "parent".to_owned(),
            left: centre_x + 8.0,
            top: bottom + (CG_ROW_GAP - 16.0) / 2.0,
            width: 60.0,
        });
        cards.push(ConnectionCard {
            id,
            role: CardRole::Parent {
                key: key.clone(),
                depth: at + 1,
            },
            left: centre_x - CG_CARD_W / 2.0,
            top,
            width: CG_CARD_W,
            height: CG_CARD_H,
        });
        below_top = top;
    }

    // The links, in a column each side, from the focus card's edge along a trunk.
    let mut lowest = focus_top + CG_FOCUS_H;
    for side in [Side::Left, Side::Right] {
        let (column_left, from_x, trunk_x, inner_x) = match side {
            Side::Left => {
                let column_left = focus_left - CG_SIDE_GAP - CG_CARD_W;
                (
                    column_left,
                    focus_left,
                    focus_left - CG_SIDE_GAP / 2.0,
                    column_left + CG_CARD_W,
                )
            }
            Side::Right => {
                let column_left = focus_left + CG_FOCUS_W + CG_SIDE_GAP;
                (
                    column_left,
                    focus_left + CG_FOCUS_W,
                    focus_left + CG_FOCUS_W + CG_SIDE_GAP / 2.0,
                    column_left,
                )
            }
        };
        let mut top = focus_top;
        for (at, group) in on(side).enumerate() {
            if at > 0 {
                top += CG_GROUP_GAP;
            }
            labels.push(EdgeLabel {
                text: group.relation.to_owned(),
                left: column_left,
                top,
                width: CG_CARD_W,
            });
            top += CG_HEADING_H;
            let more = (group.more > 0).then(|| {
                (
                    format!("cg-more-links-{}", group.relation),
                    CardRole::More {
                        of: MoreOf::Links(group.relation.to_owned()),
                        count: group.more,
                    },
                )
            });
            let shown = group.shown.iter().map(|link| {
                (
                    format!("cg-link-{}", link.id),
                    CardRole::Link {
                        id: link.id.clone(),
                        relation: link.relation.clone(),
                        target: link.target.clone(),
                    },
                )
            });
            for (slot, (id, role)) in shown.chain(more).enumerate() {
                if slot > 0 {
                    top += CG_LINK_GAP;
                }
                let mid = top + CG_CARD_H / 2.0;
                edges.push(ConnectionEdge {
                    kind: EdgeKind::Link,
                    label: group.relation.to_owned(),
                    to: id.clone(),
                    points: vec![
                        (from_x, focus_mid),
                        (trunk_x, focus_mid),
                        (trunk_x, mid),
                        (inner_x, mid),
                    ],
                });
                cards.push(ConnectionCard {
                    id,
                    role,
                    left: column_left,
                    top,
                    width: CG_CARD_W,
                    height: CG_CARD_H,
                });
                top += CG_CARD_H;
            }
        }
        lowest = lowest.max(top);
    }

    // The children in a row below, each with its children stacked under it.
    let mut bottom = lowest;
    if child_slots > 0 {
        let children_top = lowest + CG_CHILD_DROP;
        let bus_y = children_top - CG_BUS_ABOVE_CHILD;
        let first_left = centre_x - row_w / 2.0;
        labels.push(EdgeLabel {
            text: "child".to_owned(),
            left: centre_x + 8.0,
            top: focus_top + CG_FOCUS_H + 4.0,
            width: 60.0,
        });
        let more = (more_children > 0).then(|| {
            (
                "cg-more-children".to_owned(),
                CardRole::More {
                    of: MoreOf::Children,
                    count: more_children,
                },
                &[][..],
            )
        });
        let shown = shown_children.iter().map(|(key, grandchildren)| {
            (
                format!("cg-child-{key}"),
                CardRole::Child(key.clone()),
                grandchildren.as_slice(),
            )
        });
        for (slot, (id, role, grandchildren)) in shown.chain(more).enumerate() {
            let left = first_left + slot as f32 * (CG_CARD_W + CG_CHILD_GAP);
            let child_x = left + CG_CARD_W / 2.0;
            edges.push(ConnectionEdge {
                kind: EdgeKind::Child,
                label: "child".to_owned(),
                to: id.clone(),
                points: vec![
                    (centre_x, focus_top + CG_FOCUS_H),
                    (centre_x, bus_y),
                    (child_x, bus_y),
                    (child_x, children_top),
                ],
            });
            let child_key = match &role {
                CardRole::Child(key) => Some(key.clone()),
                _ => None,
            };
            cards.push(ConnectionCard {
                id,
                role,
                left,
                top: children_top,
                width: CG_CARD_W,
                height: CG_CARD_H,
            });
            bottom = bottom.max(children_top + CG_CARD_H);
            let Some(child_key) = child_key else {
                continue;
            };
            let (shown_subs, more_subs) = bounded(grandchildren, GRANDCHILDREN_SHOWN);
            let more = (more_subs > 0).then(|| {
                (
                    format!("cg-more-children-{child_key}"),
                    CardRole::More {
                        of: MoreOf::ChildrenOf(child_key.clone()),
                        count: more_subs,
                    },
                )
            });
            let shown = shown_subs.iter().map(|key| {
                (
                    format!("cg-grandchild-{key}"),
                    CardRole::Grandchild {
                        key: key.clone(),
                        parent: child_key.clone(),
                    },
                )
            });
            let rail_x = left + CG_SUB_RAIL;
            for (j, (id, role)) in shown.chain(more).enumerate() {
                let top = children_top + CG_CARD_H + CG_SUB_TOP + j as f32 * CG_SUB_STEP;
                let mid = top + CG_SUB_H / 2.0;
                edges.push(ConnectionEdge {
                    kind: EdgeKind::Child,
                    label: "child".to_owned(),
                    to: id.clone(),
                    points: vec![
                        (rail_x, children_top + CG_CARD_H),
                        (rail_x, mid),
                        (left + CG_SUB_INDENT, mid),
                    ],
                });
                cards.push(ConnectionCard {
                    id,
                    role,
                    left: left + CG_SUB_INDENT,
                    top,
                    width: CG_SUB_W,
                    height: CG_SUB_H,
                });
                bottom = bottom.max(top + CG_SUB_H);
            }
        }
    }

    ConnectionLayout {
        width,
        height: bottom + CG_MARGIN,
        cards,
        edges,
        labels,
    }
}

/// The first of `items` that fit in `places`, and how many more there are: all of them when
/// they fit, and otherwise one fewer than `places`, leaving one for an "N more" card.
fn bounded<T>(items: &[T], places: usize) -> (&[T], usize) {
    if items.len() <= places {
        (items, 0)
    } else {
        let shown = places.saturating_sub(1);
        (&items[..shown], items.len() - shown)
    }
}

/// The scroll offset that brings `card` into a `viewport` (width, height) scrolled to
/// `offset`, moving as little as it can; offsets are zero or negative, as the graph is moved
/// up and left to scroll it. Leaves `offset` as it is when the card is in view.
pub fn offset_to_show(
    card: &ConnectionCard,
    viewport: (f32, f32),
    offset: (f32, f32),
) -> (f32, f32) {
    // Along one axis: where the card starts, its size, the view's size and the offset.
    let axis = |near: f32, size: f32, view: f32, offset: f32| {
        if near < -offset || size > view {
            -near
        } else if near + size > view - offset {
            view - (near + size)
        } else {
            offset
        }
    };
    (
        axis(card.left, card.width, viewport.0, offset.0),
        axis(card.top, card.height, viewport.1, offset.1),
    )
}

/// The card the arrow key `step` moves to from `cards[from]`: the nearest whose centre lies
/// that way, counting distance across the way twice, so the card straight ahead wins over one
/// nearer but off to the side. Stays put when there is none.
pub fn step_card(cards: &[ConnectionCard], from: usize, step: CardStep) -> usize {
    let Some(start) = cards.get(from) else {
        return from;
    };
    let (fx, fy) = start.centre();
    let mut best: Option<(f32, usize)> = None;
    for (at, card) in cards.iter().enumerate() {
        if at == from {
            continue;
        }
        let (cx, cy) = card.centre();
        let (dx, dy) = (cx - fx, cy - fy);
        let (ahead, across) = match step {
            CardStep::Up => (-dy, dx.abs()),
            CardStep::Down => (dy, dx.abs()),
            CardStep::Left => (-dx, dy.abs()),
            CardStep::Right => (dx, dy.abs()),
        };
        if ahead < 0.5 {
            continue;
        }
        let score = ahead + 2.0 * across;
        if best.is_none_or(|(best, _)| score < best) {
            best = Some((score, at));
        }
    }
    best.map_or(from, |(_, at)| at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(k: &str) -> IssueKey {
        IssueKey::new(k)
    }

    fn link(id: &str, relation: &str, target: &str) -> LinkInput {
        LinkInput {
            id: id.to_owned(),
            relation: relation.to_owned(),
            target: key(target),
        }
    }

    /// `focus`, with no parent, children or links.
    fn alone(focus: &str) -> ConnectionInput {
        ConnectionInput {
            focus: key(focus),
            parents: Vec::new(),
            children: Vec::new(),
            links: Vec::new(),
        }
    }

    fn card<'a>(layout: &'a ConnectionLayout, id: &str) -> &'a ConnectionCard {
        layout
            .cards
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("{id} is drawn: {:?}", ids(layout)))
    }

    fn ids(layout: &ConnectionLayout) -> Vec<&str> {
        layout.cards.iter().map(|c| c.id.as_str()).collect()
    }

    fn right(c: &ConnectionCard) -> f32 {
        c.left + c.width
    }

    fn bottom(c: &ConnectionCard) -> f32 {
        c.top + c.height
    }

    fn overlap(a: &ConnectionCard, b: &ConnectionCard) -> bool {
        a.left < right(b) && b.left < right(a) && a.top < bottom(b) && b.top < bottom(a)
    }

    /// No two cards overlap, every card is inside the graph, and every card but the focus has
    /// exactly one edge leading to it.
    fn assert_well_formed(layout: &ConnectionLayout) {
        for (i, a) in layout.cards.iter().enumerate() {
            assert!(
                a.left >= 0.0 && a.top >= 0.0,
                "{} starts inside the graph",
                a.id
            );
            assert!(
                right(a) <= layout.width && bottom(a) <= layout.height,
                "{} ends inside the graph",
                a.id
            );
            for b in &layout.cards[i + 1..] {
                assert!(!overlap(a, b), "{} overlaps {}", a.id, b.id);
            }
            let edges = layout.edges.iter().filter(|e| e.to == a.id).count();
            let expected = usize::from(!matches!(a.role, CardRole::Focus(_)));
            assert_eq!(edges, expected, "edges leading to {}", a.id);
        }
    }

    fn edge<'a>(layout: &'a ConnectionLayout, to: &str) -> &'a ConnectionEdge {
        layout
            .edges
            .iter()
            .find(|e| e.to == to)
            .unwrap_or_else(|| panic!("an edge leads to {to}"))
    }

    fn labels(layout: &ConnectionLayout) -> Vec<&str> {
        layout.labels.iter().map(|l| l.text.as_str()).collect()
    }

    /// A sub-task's graph: its story and the story's epic above, two children (one with its
    /// own child) below, and links of four kinds beside it.
    #[test]
    fn parents_go_above_children_below_and_links_beside_grouped_by_relation() {
        let input = ConnectionInput {
            focus: key("ARCH-12"),
            parents: vec![key("ARCH-11"), key("ARCH-10")],
            children: vec![
                (key("ARCH-20"), vec![key("ARCH-30")]),
                (key("ARCH-21"), Vec::new()),
            ],
            links: vec![
                link("1", "is blocked by", "ARCH-40"),
                link("2", "blocks", "ARCH-41"),
                link("3", "blocks", "INT-42"),
                link("4", "relates to", "ARCH-43"),
                link("5", "duplicates", "ARCH-44"),
            ],
        };

        let layout = compute_connection_graph_layout(&input);

        assert_well_formed(&layout);
        let focus = card(&layout, "cg-focus-ARCH-12");
        assert_eq!(
            layout.cards[0].id, "cg-focus-ARCH-12",
            "the focus comes first"
        );
        let (fx, _) = focus.centre();
        // The parent chain, nearest just above, the epic above that, centred on the focus.
        let parent = card(&layout, "cg-parent-ARCH-11");
        let grandparent = card(&layout, "cg-parent-ARCH-10");
        assert_eq!(
            parent.role,
            CardRole::Parent {
                key: key("ARCH-11"),
                depth: 1
            }
        );
        assert!(bottom(grandparent) < parent.top && bottom(parent) < focus.top);
        assert_eq!(parent.centre().0, fx);
        assert_eq!(grandparent.centre().0, fx);
        assert_eq!(grandparent.top, CG_MARGIN, "the chain starts at the top");
        // Children below, their child below them.
        let first = card(&layout, "cg-child-ARCH-20");
        let second = card(&layout, "cg-child-ARCH-21");
        let grandchild = card(&layout, "cg-grandchild-ARCH-30");
        assert!(first.top > bottom(focus) && first.top == second.top);
        assert!(right(first) < second.left);
        assert_eq!(
            (first.centre().0 + second.centre().0) / 2.0,
            fx,
            "the row is centred"
        );
        assert!(grandchild.top > bottom(first) && grandchild.left > first.left);
        // Links: what blocks it on the left, what it blocks on the right, the others on the
        // side with fewer cards.
        let blocked_by = card(&layout, "cg-link-1");
        assert!(right(blocked_by) < focus.left);
        for id in ["cg-link-2", "cg-link-3"] {
            assert!(card(&layout, id).left > right(focus), "{id} on the right");
        }
        assert!(
            right(card(&layout, "cg-link-4")) < focus.left,
            "relates to: the left had one card, the right two"
        );
        assert!(
            right(card(&layout, "cg-link-5")) < focus.left,
            "duplicates: two a side, so the left"
        );
        assert!(
            card(&layout, "cg-link-2").top < card(&layout, "cg-link-3").top,
            "a group's cards keep their order"
        );
        // Edges, labelled from the focus issue's side.
        assert_eq!(edge(&layout, "cg-parent-ARCH-11").label, "parent");
        assert_eq!(edge(&layout, "cg-parent-ARCH-10").kind, EdgeKind::Parent);
        assert_eq!(edge(&layout, "cg-child-ARCH-20").label, "child");
        assert_eq!(edge(&layout, "cg-grandchild-ARCH-30").label, "child");
        assert_eq!(edge(&layout, "cg-link-1").label, "is blocked by");
        assert_eq!(edge(&layout, "cg-link-3").label, "blocks");
        assert_eq!(edge(&layout, "cg-link-5").label, "duplicates");
        let link = edge(&layout, "cg-link-2");
        assert_eq!(link.points.first(), Some(&(right(focus), focus.centre().1)));
        assert_eq!(
            link.points.last(),
            Some(&(
                card(&layout, "cg-link-2").left,
                card(&layout, "cg-link-2").centre().1
            ))
        );
        // Each relation is named once, above its group, as are the parent and child lines.
        for text in [
            "is blocked by",
            "blocks",
            "relates to",
            "duplicates",
            "parent",
            "child",
        ] {
            assert!(
                labels(&layout).contains(&text),
                "{text}: {:?}",
                labels(&layout)
            );
        }
        assert_eq!(
            labels(&layout).iter().filter(|t| **t == "blocks").count(),
            1,
            "one heading for the group"
        );
    }

    #[test]
    fn an_issue_with_only_relations_is_drawn_at_the_top_with_its_links_either_side() {
        let input = ConnectionInput {
            focus: key("ARCH-118"),
            links: vec![
                link("1", "relates to", "ARCH-124"),
                link("2", "Relates to", "ARCH-9"),
                link("3", "is cloned by", "ARCH-7"),
            ],
            ..alone("ARCH-118")
        };

        let layout = compute_connection_graph_layout(&input);

        assert_well_formed(&layout);
        let focus = card(&layout, "cg-focus-ARCH-118");
        assert_eq!(focus.top, CG_MARGIN, "no parent above it");
        assert!(
            !layout
                .cards
                .iter()
                .any(|c| matches!(c.role, CardRole::Child(_) | CardRole::Parent { .. })),
            "no parent or child cards: {:?}",
            ids(&layout)
        );
        assert!(
            !layout.edges.iter().any(|e| e.kind != EdgeKind::Link),
            "only link edges"
        );
        // "relates to" and "Relates to" are one relation, named as it first appears.
        assert!(right(card(&layout, "cg-link-1")) < focus.left);
        assert!(right(card(&layout, "cg-link-2")) < focus.left);
        assert_eq!(edge(&layout, "cg-link-2").label, "relates to");
        assert!(
            card(&layout, "cg-link-3").left > right(focus),
            "the other side"
        );
        assert_eq!(labels(&layout), vec!["relates to", "is cloned by"]);
        assert_eq!(
            layout.height,
            CG_MARGIN + CG_HEADING_H + 2.0 * CG_CARD_H + CG_LINK_GAP + CG_MARGIN,
            "as tall as its longest column"
        );
    }

    #[test]
    fn an_issue_with_no_connections_is_one_card() {
        let layout = compute_connection_graph_layout(&alone("ARCH-118"));

        assert_eq!(ids(&layout), vec!["cg-focus-ARCH-118"]);
        assert!(layout.edges.is_empty() && layout.labels.is_empty());
        assert_eq!(layout.width, CG_MIN_WIDTH);
        assert_eq!(layout.height, CG_MARGIN + CG_FOCUS_H + CG_MARGIN);
    }

    /// Cards for issues in other projects, or not loaded, are laid out as any other: what
    /// they say about it is the hierarchy's to tell, not the layout's.
    #[test]
    fn targets_in_another_project_are_laid_out_as_any_other() {
        let input = ConnectionInput {
            focus: key("ARCH-150"),
            parents: vec![key("PLAT-5")],
            children: Vec::new(),
            links: vec![link("7", "relates to", "PLAT-77")],
        };

        let layout = compute_connection_graph_layout(&input);

        assert_well_formed(&layout);
        assert_eq!(
            ids(&layout),
            vec!["cg-focus-ARCH-150", "cg-parent-PLAT-5", "cg-link-7"]
        );
        assert_eq!(
            card(&layout, "cg-link-7").key(),
            Some(&key("PLAT-77")),
            "the card names its issue"
        );
    }

    /// The shown cards and the "N more" cards of each relation account for all its links.
    fn shown_and_more(layout: &ConnectionLayout, relation: &str) -> (usize, Option<usize>) {
        let shown = layout
            .cards
            .iter()
            .filter(|c| matches!(&c.role, CardRole::Link { relation: r, .. } if r == relation))
            .count();
        let more = layout.cards.iter().find_map(|c| match &c.role {
            CardRole::More {
                of: MoreOf::Links(r),
                count,
            } if r == relation => Some(*count),
            _ => None,
        });
        (shown, more)
    }

    #[test]
    fn very_many_links_are_bounded_and_the_rest_collapsed_into_n_more() {
        let mut links = Vec::new();
        let mut add = |relation: &str, count: usize| {
            for n in 0..count {
                let id = format!("{relation}-{n}");
                links.push(link(&id, relation, &format!("ARCH-{}", 1000 + links.len())));
            }
        };
        add("relates to", 40);
        add("blocks", 3);
        add("is blocked by", 6);
        add("duplicates", 5);
        add("clones", 5);
        add("is cloned by", 2);
        add("causes", 1);
        let total = links.len();
        let children: Vec<(IssueKey, Vec<IssueKey>)> = (0..9)
            .map(|n| {
                let grandchildren = (0..5).map(|g| key(&format!("SUB-{n}{g}"))).collect();
                (key(&format!("KID-{n}")), grandchildren)
            })
            .collect();

        let layout = compute_connection_graph_layout(&ConnectionInput {
            focus: key("ARCH-1"),
            parents: Vec::new(),
            children,
            links,
        });

        assert_well_formed(&layout);
        // Blocked by first: 6 is more than 5 places, so 4 cards and "2 more".
        assert_eq!(shown_and_more(&layout, "is blocked by"), (4, Some(2)));
        assert_eq!(shown_and_more(&layout, "blocks"), (3, None));
        assert_eq!(shown_and_more(&layout, "relates to"), (4, Some(36)));
        // 4 + 3 + 4 = 11 of 15 used: 5 duplicates do not fit in the 4 left, so 3 and "2 more".
        assert_eq!(shown_and_more(&layout, "duplicates"), (3, Some(2)));
        // One place left: too few for a relation's cards, which collapse into one card saying
        // how many, so every relation is still named; a single link still fits.
        assert_eq!(shown_and_more(&layout, "clones"), (0, Some(5)));
        assert_eq!(shown_and_more(&layout, "is cloned by"), (0, Some(2)));
        assert_eq!(shown_and_more(&layout, "causes"), (1, None));
        let link_cards = layout
            .cards
            .iter()
            .filter(|c| matches!(c.role, CardRole::Link { .. }))
            .count();
        assert!(link_cards <= LINKS_SHOWN_IN_ALL, "{link_cards} link cards");
        let accounted: usize = [
            "is blocked by",
            "blocks",
            "relates to",
            "duplicates",
            "clones",
            "is cloned by",
            "causes",
        ]
        .iter()
        .map(|r| {
            let (shown, more) = shown_and_more(&layout, r);
            shown + more.unwrap_or(0)
        })
        .sum();
        assert_eq!(accounted, total, "every link is drawn or counted");
        assert_eq!(
            edge(&layout, "cg-more-links-relates to").label,
            "relates to"
        );
        // Nine children: five cards and "4 more"; three places under each child.
        let children = layout
            .cards
            .iter()
            .filter(|c| matches!(c.role, CardRole::Child(_)))
            .count();
        assert_eq!(children, CHILDREN_SHOWN - 1);
        assert!(layout.cards.iter().any(|c| c.role
            == CardRole::More {
                of: MoreOf::Children,
                count: 4
            }));
        let under_first = layout
            .cards
            .iter()
            .filter(|c| matches!(&c.role, CardRole::Grandchild { parent, .. } if parent.as_str() == "KID-0"))
            .count();
        assert_eq!(under_first, GRANDCHILDREN_SHOWN - 1);
        assert!(layout.cards.iter().any(|c| c.role
            == CardRole::More {
                of: MoreOf::ChildrenOf(key("KID-0")),
                count: 3
            }));
    }

    #[test]
    fn the_graph_scrolls_only_as_far_as_brings_a_card_into_view() {
        let card = ConnectionCard {
            id: "c".into(),
            role: CardRole::Focus(key("ARCH-1")),
            left: 500.0,
            top: 300.0,
            width: 100.0,
            height: 50.0,
        };
        let viewport = (400.0, 200.0);

        assert_eq!(
            offset_to_show(&card, viewport, (-300.0, -200.0)),
            (-300.0, -200.0),
            "in view already"
        );
        assert_eq!(
            offset_to_show(&card, viewport, (0.0, 0.0)),
            (-(600.0 - 400.0), -(350.0 - 200.0)),
            "beyond the bottom right: its far edges come into view"
        );
        assert_eq!(
            offset_to_show(&card, viewport, (-700.0, -400.0)),
            (-500.0, -300.0),
            "above and left: its near edges come into view"
        );
        let wide = ConnectionCard {
            width: 600.0,
            ..card
        };
        assert_eq!(
            offset_to_show(&wide, viewport, (0.0, -300.0)).0,
            -500.0,
            "wider than the view: its start is shown"
        );
    }

    #[test]
    fn the_arrow_keys_move_to_the_nearest_card_that_way() {
        let layout = compute_connection_graph_layout(&ConnectionInput {
            focus: key("ARCH-124"),
            parents: vec![key("ARCH-125")],
            children: vec![
                (key("ARCH-140"), Vec::new()),
                (key("ARCH-141"), Vec::new()),
                (key("ARCH-142"), Vec::new()),
            ],
            links: vec![
                link("lnk-1", "blocks", "ARCH-121"),
                link("lnk-2", "blocks", "INT-42"),
                link("lnk-3", "relates to", "ARCH-118"),
            ],
        });
        let at = |id: &str| layout.position(id).unwrap_or_else(|| panic!("{id}"));
        let step = |from: &str, way| {
            layout.cards[step_card(&layout.cards, at(from), way)]
                .id
                .clone()
        };

        assert_eq!(
            step("cg-focus-ARCH-124", CardStep::Up),
            "cg-parent-ARCH-125"
        );
        assert_eq!(
            step("cg-focus-ARCH-124", CardStep::Down),
            "cg-child-ARCH-141"
        );
        assert_eq!(step("cg-focus-ARCH-124", CardStep::Right), "cg-link-lnk-1");
        assert_eq!(step("cg-focus-ARCH-124", CardStep::Left), "cg-link-lnk-3");
        assert_eq!(step("cg-link-lnk-1", CardStep::Down), "cg-link-lnk-2");
        assert_eq!(step("cg-link-lnk-2", CardStep::Up), "cg-link-lnk-1");
        assert_eq!(step("cg-link-lnk-1", CardStep::Left), "cg-focus-ARCH-124");
        assert_eq!(step("cg-link-lnk-3", CardStep::Right), "cg-focus-ARCH-124");
        assert_eq!(step("cg-child-ARCH-141", CardStep::Up), "cg-focus-ARCH-124");
        assert_eq!(
            step("cg-child-ARCH-140", CardStep::Right),
            "cg-child-ARCH-141"
        );
        assert_eq!(
            step("cg-child-ARCH-142", CardStep::Left),
            "cg-child-ARCH-141"
        );
        assert_eq!(
            step("cg-parent-ARCH-125", CardStep::Down),
            "cg-focus-ARCH-124"
        );
        // Nothing further that way: it stays put.
        assert_eq!(
            step("cg-parent-ARCH-125", CardStep::Up),
            "cg-parent-ARCH-125"
        );
        assert_eq!(
            step("cg-child-ARCH-140", CardStep::Down),
            "cg-child-ARCH-140"
        );
        assert_eq!(
            step_card(&layout.cards, 99, CardStep::Up),
            99,
            "no such card"
        );
    }
}
