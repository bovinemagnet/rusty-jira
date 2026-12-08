//! Favourites (#3): the rules behind the sidebar's Favourites section, the project and issue
//! menus' favourite items and the favourites My Work › Favourites cannot list, kept apart from
//! GPUI so they can be unit-tested.
//!
//! A project is listed under Favourites when it is the app's own favourite, kept on this
//! device, or starred in Jira. Jira's REST API can read a star but not change it, so the menu
//! changes only the app's favourite and says where a Jira star is changed. Jira has no issue
//! favourites, so those are the app's alone.

use rusty_jira_application::FavouriteUnavailable;
use rusty_jira_domain::Project;

/// The label of the issue menu's favourite item.
pub fn issue_favourite_item(is_favourite: bool) -> &'static str {
    if is_favourite {
        "Remove from favourites"
    } else {
        "Add to favourites"
    }
}

/// What My Work › Favourites says about a favourite it cannot list.
pub fn unavailable_favourite_text(why: FavouriteUnavailable) -> &'static str {
    match why {
        FavouriteUnavailable::NotReturned => {
            "Jira did not return it: it may have been deleted or moved, or you can no longer see it."
        }
        FavouriteUnavailable::NotRead => {
            "Not cached on this device, and it could not be read from Jira."
        }
    }
}

/// What the project menu says about favourites for a project: the label of the item that
/// adds or removes the app's own favourite, and, for a project starred in Jira, a note shown
/// disabled below it.
pub fn project_favourite_items(project: &Project) -> (&'static str, Option<&'static str>) {
    let label = if project.is_favourite {
        "Remove from favourites"
    } else {
        "Add to favourites"
    };
    let note = project
        .starred_in_jira
        .then_some("Starred in Jira: change it in Jira");
    (label, note)
}

/// The projects listed under the sidebar's Favourites, in the order of `projects`.
pub fn favourite_projects(projects: &[Project]) -> Vec<&Project> {
    projects
        .iter()
        .filter(|p| p.is_listed_favourite())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_jira_domain::{ProjectId, ProjectKey};

    fn project(key: &str, is_favourite: bool, starred_in_jira: bool) -> Project {
        Project {
            id: ProjectId::new(key),
            key: ProjectKey::new(key),
            name: key.to_owned(),
            project_type_key: None,
            style: None,
            avatar_url: None,
            is_favourite,
            starred_in_jira,
        }
    }

    #[test]
    fn the_menu_adds_or_removes_the_apps_favourite_and_names_a_jira_star() {
        assert_eq!(
            project_favourite_items(&project("A", false, false)),
            ("Add to favourites", None)
        );
        assert_eq!(
            project_favourite_items(&project("A", true, false)),
            ("Remove from favourites", None)
        );
        let jira_note = Some("Starred in Jira: change it in Jira");
        assert_eq!(
            project_favourite_items(&project("A", false, true)),
            ("Add to favourites", jira_note)
        );
        assert_eq!(
            project_favourite_items(&project("A", true, true)),
            ("Remove from favourites", jira_note)
        );
    }

    #[test]
    fn the_issue_menu_adds_or_removes_a_favourite() {
        assert_eq!(issue_favourite_item(false), "Add to favourites");
        assert_eq!(issue_favourite_item(true), "Remove from favourites");
    }

    #[test]
    fn an_unavailable_favourite_says_why() {
        assert!(unavailable_favourite_text(FavouriteUnavailable::NotReturned).contains("deleted"));
        assert!(unavailable_favourite_text(FavouriteUnavailable::NotRead).contains("Not cached"));
    }

    #[test]
    fn favourites_are_the_apps_and_jiras_in_list_order() {
        let projects = [
            project("ARCH", false, true),
            project("INT", false, false),
            project("OPS", true, true),
            project("PLAT", true, false),
        ];
        let keys: Vec<&str> = favourite_projects(&projects)
            .iter()
            .map(|p| p.key.as_str())
            .collect();
        assert_eq!(keys, ["ARCH", "OPS", "PLAT"]);
    }
}
