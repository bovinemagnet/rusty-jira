//! The pages of the Jira site that an issue leads to, for opening in a browser (#29): the
//! issue itself, its parent, its project and the project's boards. Each page's address is built
//! only from the connected site's address and the page's key or number.

use crate::error::JiraError;
use crate::ids::{IssueKey, ProjectKey};
use crate::models::site_link;

/// A Jira Software board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub id: u64,
    pub name: String,
}

/// A page of the Jira site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JiraPage {
    Issue(IssueKey),
    /// The epic or issue above it.
    Parent(IssueKey),
    Project(ProjectKey),
    Board(Board),
}

impl JiraPage {
    /// The pages an issue leads to, the issue's own first. Its boards are not among them, as
    /// Jira has to be asked for those.
    pub fn for_issue(key: &IssueKey, parent: Option<&IssueKey>) -> Vec<Self> {
        let project = key.project_key();
        [
            Some(Self::Issue(key.clone())),
            parent.cloned().map(Self::Parent),
            project.map(Self::Project),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// The page's name in a menu, such as `Issue ARCH-124`.
    pub fn label(&self) -> String {
        match self {
            Self::Issue(key) => format!("Issue {key}"),
            Self::Parent(key) => format!("Parent {key}"),
            Self::Project(key) => format!("Project {key}"),
            Self::Board(board) => board.name.clone(),
        }
    }

    /// The page's address on the site at `site_base_url`. See [`site_link`].
    pub fn url(&self, site_base_url: &str) -> Result<String, JiraError> {
        match self {
            Self::Issue(key) | Self::Parent(key) => {
                site_link(site_base_url, &["browse", key.as_str()])
            }
            Self::Project(key) => site_link(site_base_url, &["browse", key.as_str()]),
            // One form for every kind of project, needing only the board's number (ADR-002).
            Self::Board(board) => site_link(site_base_url, &["secure", "RapidBoard.jspa"])
                .map(|link| format!("{link}?rapidView={}", board.id)),
        }
    }
}

/// Refuses to open `link` in a browser unless it is an `https` page of the site at
/// `site_base_url`: the same host and port, with no user name or password.
pub fn check_opens_on_site(link: &str, site_base_url: &str) -> Result<(), JiraError> {
    let refused =
        |reason: &str| JiraError::InvalidConfiguration(format!("Jira link not opened: {reason}"));
    let parse = |address: &str| {
        url::Url::parse(address.trim()).map_err(|_| refused("the address is not a valid URL"))
    };
    let (page, site) = (parse(link)?, parse(site_base_url)?);
    if page.scheme() != "https" {
        return Err(refused("only https addresses are opened"));
    }
    if page.origin() != site.origin() {
        return Err(refused("it is not on the connected site"));
    }
    if !page.username().is_empty() || page.password().is_some() {
        return Err(refused("it carries a user name or password"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "https://example.atlassian.net";

    fn key(name: &str) -> IssueKey {
        IssueKey::new(name)
    }

    fn board(id: u64, name: &str) -> JiraPage {
        JiraPage::Board(Board {
            id,
            name: name.into(),
        })
    }

    #[test]
    fn an_issue_leads_to_itself_its_parent_and_its_project() {
        assert_eq!(
            JiraPage::for_issue(&key("ARCH-124"), Some(&key("PLAT-7"))),
            vec![
                JiraPage::Issue(key("ARCH-124")),
                JiraPage::Parent(key("PLAT-7")),
                JiraPage::Project(ProjectKey::new("ARCH")),
            ]
        );
    }

    #[test]
    fn a_page_the_issue_does_not_have_is_left_out() {
        assert_eq!(
            JiraPage::for_issue(&key("ARCH-124"), None),
            vec![
                JiraPage::Issue(key("ARCH-124")),
                JiraPage::Project(ProjectKey::new("ARCH")),
            ]
        );
        assert_eq!(
            JiraPage::for_issue(&key("odd"), None),
            vec![JiraPage::Issue(key("odd"))],
            "a key that names no project"
        );
    }

    #[test]
    fn each_page_is_named_for_the_menu() {
        let names: Vec<String> = JiraPage::for_issue(&key("ARCH-124"), Some(&key("ARCH-100")))
            .iter()
            .chain([&board(84, "Architecture sprint")])
            .map(JiraPage::label)
            .collect();
        assert_eq!(
            names,
            vec![
                "Issue ARCH-124",
                "Parent ARCH-100",
                "Project ARCH",
                "Architecture sprint"
            ]
        );
    }

    #[test]
    fn each_page_has_its_address_on_the_site() {
        for (page, expected) in [
            (JiraPage::Issue(key("ARCH-124")), "/browse/ARCH-124"),
            (JiraPage::Parent(key("PLAT-7")), "/browse/PLAT-7"),
            (JiraPage::Project(ProjectKey::new("ARCH")), "/browse/ARCH"),
            (board(84, "Any"), "/secure/RapidBoard.jspa?rapidView=84"),
        ] {
            assert_eq!(
                page.url("https://dev:secret@example.atlassian.net/?next=/evil#frag")
                    .ok(),
                Some(format!("{SITE}{expected}")),
                "{page:?}"
            );
        }
    }

    #[test]
    fn a_key_cannot_lead_to_another_page() {
        let url = JiraPage::Issue(key("../admin?x=1#y"))
            .url(SITE)
            .expect("a link");
        assert!(
            url.starts_with("https://example.atlassian.net/browse/"),
            "{url}"
        );
        assert!(!url.contains('?') && !url.contains('#'), "{url}");
        assert_eq!(url.matches('/').count(), 4, "{url}");
    }

    #[test]
    fn only_an_https_page_of_the_site_may_be_opened() {
        for ok in [
            "https://example.atlassian.net/browse/ARCH-1",
            "https://example.atlassian.net:443/browse/ARCH-1",
        ] {
            assert!(check_opens_on_site(ok, SITE).is_ok(), "{ok}");
        }
        for refused in [
            "http://example.atlassian.net/browse/ARCH-1",
            "https://example.atlassian.net.evil.example/browse/ARCH-1",
            "https://evil.example/browse/ARCH-1",
            "https://example.atlassian.net:8443/browse/ARCH-1",
            "https://dev:secret@example.atlassian.net/browse/ARCH-1",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "not a url",
            "",
        ] {
            assert!(
                matches!(
                    check_opens_on_site(refused, SITE),
                    Err(JiraError::InvalidConfiguration(_))
                ),
                "{refused}"
            );
        }
        // An address the site itself gives over http is refused as well.
        assert!(
            check_opens_on_site(
                "http://example.atlassian.net/browse/ARCH-1",
                "http://example.atlassian.net"
            )
            .is_err()
        );
    }
}
