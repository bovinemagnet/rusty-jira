//! The Link issue form (#107): the relations it offers, the issue it links to, and what it
//! says once Jira has answered. Kept free of GPUI so it can be tested on its own; the
//! workspace renders the form.

use rusty_jira_domain::{
    IssueKey, IssueLinkType, LinkDirection, LinkFound, NewIssueLink, is_valid_issue_key,
};

/// One way a link can read from the issue it is made on: a link type and the wording used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub link_type: IssueLinkType,
    pub direction: LinkDirection,
}

impl Relation {
    /// The wording the relation reads with, such as "is blocked by".
    pub fn label(&self) -> &str {
        match self.direction {
            LinkDirection::Outward => &self.link_type.outward,
            LinkDirection::Inward => &self.link_type.inward,
        }
    }
}

/// The relations offered for `types`: each type outward, then inward, except that a type
/// reading the same both ways is offered once.
pub fn relations(types: &[IssueLinkType]) -> Vec<Relation> {
    let mut offered = Vec::new();
    for link_type in types {
        offered.push(Relation {
            link_type: link_type.clone(),
            direction: LinkDirection::Outward,
        });
        if !link_type.is_symmetric() {
            offered.push(Relation {
                link_type: link_type.clone(),
                direction: LinkDirection::Inward,
            });
        }
    }
    offered
}

/// The issue to link `from` to: the lookup hit at `selected` among `hits`, or with none, the
/// key typed in full as `query`. Never `from` itself.
pub fn pick_target(
    query: &str,
    hits: &[(IssueKey, String)],
    selected: usize,
    from: &IssueKey,
) -> Option<(IssueKey, String)> {
    let picked = match hits.get(selected) {
        Some(hit) => hit.clone(),
        None => {
            let typed = query.trim().to_ascii_uppercase();
            if !is_valid_issue_key(&typed) {
                return None;
            }
            (IssueKey::new(typed), String::new())
        }
    };
    (&picked.0 != from).then_some(picked)
}

/// The label of a menu's Link issue item and whether it is enabled: disabled offline and
/// once Jira has said the user cannot link issues in the project, saying which.
pub fn link_menu_item(offline: bool, permission: Option<bool>) -> (&'static str, bool) {
    if offline {
        ("Link issue… (offline)", false)
    } else if permission == Some(false) {
        ("Link issue… (no permission here)", false)
    } else {
        ("Link issue…", true)
    }
}

/// What the status bar says once Jira has confirmed `link`, given how the issue read back
/// shows it, and whether that is a warning.
pub fn linked_message(link: &NewIssueLink, shown: LinkFound) -> (String, bool) {
    let asked = format!("{} {} {}", link.issue_key, link.relation(), link.other_key);
    match shown {
        LinkFound::AsAsked => (asked, false),
        LinkFound::Reversed => {
            let other_way = match link.direction {
                LinkDirection::Outward => &link.link_type.inward,
                LinkDirection::Inward => &link.link_type.outward,
            };
            (
                format!(
                    "Jira recorded the link the other way round: {} {other_way} {}, not \"{asked}\". \
                     Check it in Jira.",
                    link.issue_key, link.other_key
                ),
                true,
            )
        }
        LinkFound::Missing => (
            format!("Jira confirmed the link \"{asked}\", but does not show it yet."),
            true,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_type(id: &str, inward: &str, outward: &str) -> IssueLinkType {
        IssueLinkType {
            id: id.into(),
            name: id.into(),
            inward: inward.into(),
            outward: outward.into(),
        }
    }

    fn hit(key: &str) -> (IssueKey, String) {
        (IssueKey::new(key), format!("Summary of {key}"))
    }

    /// Each type is offered both ways, outward first; a type that reads the same both ways
    /// is offered once.
    #[test]
    fn each_type_is_offered_both_ways_once() {
        let types = [
            link_type("blocks", "is blocked by", "blocks"),
            link_type("relates", "relates to", "relates to"),
        ];
        let labels: Vec<_> = relations(&types)
            .iter()
            .map(|r| r.label().to_owned())
            .collect();
        assert_eq!(labels, ["blocks", "is blocked by", "relates to"]);
        assert_eq!(relations(&types)[1].direction, LinkDirection::Inward);
    }

    /// The issue linked to is the highlighted lookup hit, or failing that a key typed in
    /// full, but never the issue being linked from.
    #[test]
    fn the_target_is_a_hit_or_a_typed_key_but_not_the_issue_itself() {
        let from = IssueKey::new("ARCH-1");
        let hits = [hit("ARCH-2"), hit("ARCH-3")];
        assert_eq!(
            pick_target("arch", &hits, 1, &from),
            Some((IssueKey::new("ARCH-3"), "Summary of ARCH-3".to_owned()))
        );
        assert_eq!(
            pick_target("int-42", &[], 0, &from),
            Some((IssueKey::new("INT-42"), String::new()))
        );
        assert_eq!(pick_target("arch-1", &[hit("ARCH-1")], 0, &from), None);
        assert_eq!(pick_target("not a key", &[], 0, &from), None);
    }

    /// The menu item is disabled offline and once Jira has refused the permission, saying
    /// which.
    #[test]
    fn the_link_menu_item_says_why_it_is_disabled() {
        assert_eq!(link_menu_item(false, None), ("Link issue…", true));
        assert_eq!(
            link_menu_item(true, Some(true)),
            ("Link issue… (offline)", false)
        );
        assert_eq!(
            link_menu_item(false, Some(false)),
            ("Link issue… (no permission here)", false)
        );
    }

    /// Once linked, the status bar reads the link from the issue; a link Jira recorded the
    /// other way round, or does not show yet, is a warning that says so.
    #[test]
    fn the_message_after_linking_reads_the_link() {
        let link = NewIssueLink {
            issue_key: IssueKey::new("ARCH-1"),
            link_type: link_type("blocks", "is blocked by", "blocks"),
            direction: LinkDirection::Outward,
            other_key: IssueKey::new("ARCH-2"),
        };
        assert_eq!(
            linked_message(&link, LinkFound::AsAsked),
            ("ARCH-1 blocks ARCH-2".to_owned(), false)
        );
        let (reversed, warning) = linked_message(&link, LinkFound::Reversed);
        assert!(warning);
        assert!(
            reversed.contains("ARCH-1 is blocked by ARCH-2"),
            "{reversed}"
        );
        let (missing, warning) = linked_message(&link, LinkFound::Missing);
        assert!(warning);
        assert!(missing.contains("ARCH-1 blocks ARCH-2"), "{missing}");
    }
}
