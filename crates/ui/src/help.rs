//! Help content for connecting Rusty Jira to a Jira Cloud site, shown by the Help overlay.

use crate::actions::shortcut_label;

/// Atlassian's API token page for the signed-in Atlassian account.
pub const API_TOKEN_URL: &str = "https://id.atlassian.com/manage-profile/security/api-tokens";

/// `text` as Help shows it: each `{keys}` marker, such as `{secondary-r}`, replaced by the
/// shortcut as the platform names it (`Ctrl+R`, or `Cmd+R` on macOS).
pub fn help_text(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        shown.push_str(&rest[..start]);
        shown.push_str(&shortcut_label(&rest[start + 1..start + len]));
        rest = &rest[start + len + 1..];
    }
    shown.push_str(rest);
    shown
}

/// One line of a help section. Text may name shortcuts with `{keys}` markers, which
/// [`help_text`] replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpLine {
    /// A paragraph of plain text.
    Text(&'static str),
    /// A link that opens in the browser only when clicked.
    Link {
        label: &'static str,
        url: &'static str,
    },
}

/// A titled section of the Help overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelpSection {
    pub heading: &'static str,
    pub lines: &'static [HelpLine],
}

/// The Help overlay's sections, in order.
pub const HELP_SECTIONS: &[HelpSection] = &[
    HelpSection {
        heading: "What you need",
        lines: &[
            HelpLine::Text(
                "Your Jira Cloud site address, such as https://your-site.atlassian.net.",
            ),
            HelpLine::Text("The email address of your Atlassian account."),
            HelpLine::Text(
                "An API token for that account. Use a personal token only where your \
                 organisation allows it. Signing in through Atlassian (OAuth) is not available \
                 in Rusty Jira yet.",
            ),
        ],
    },
    HelpSection {
        heading: "Create an API token",
        lines: &[
            HelpLine::Link {
                label: "Open your Atlassian API token page in the browser",
                url: API_TOKEN_URL,
            },
            HelpLine::Text(
                "Select Create API token, not the option with scopes: scoped tokens need a \
                 different address that Rusty Jira does not use.",
            ),
            HelpLine::Text(
                "Name the token, choose when it expires (up to a year), select Create, then \
                 Copy to clipboard. Treat it like a password.",
            ),
        ],
    },
    HelpSection {
        heading: "Connect in Settings",
        lines: &[
            HelpLine::Text(
                "Open Settings ({secondary-,} or Connect to Jira in the File menu) and enter \
                 the site address, email and token.",
            ),
            HelpLine::Text(
                "Select Verify to check them without connecting: it shows who you are signed in \
                 as, how many projects you can see, and whether you have the permissions Rusty \
                 Jira uses (browse projects, create, edit, transition and assign issues, and add \
                 comments). Nothing is stored.",
            ),
            HelpLine::Text(
                "Jira reports a permission as held when you have it in at least one project, so \
                 it may still be refused for particular projects or issues.",
            ),
            HelpLine::Text(
                "Select Connect to start using the site. Rusty Jira asks Jira who you are before \
                 it stores anything. The address must start with https://.",
            ),
        ],
    },
    HelpSection {
        heading: "Where your token is kept",
        lines: &[
            HelpLine::Text(
                "Only in your operating system's credential store (Keychain, Windows Credential \
                 Manager or the Secret Service keyring). It is never written to the local \
                 database or to logs, and the token field is cleared once you are connected.",
            ),
            HelpLine::Text(
                "If the credential store is locked or unavailable, connecting fails rather than \
                 keeping the token anywhere else.",
            ),
        ],
    },
    HelpSection {
        heading: "What is kept on this device",
        lines: &[
            HelpLine::Text("Choose a cache policy in Settings:"),
            HelpLine::Text(
                "Disabled: no issues or comments are stored. Choosing it deletes this site's \
                 cached issues, comments, drafts and search index.",
            ),
            HelpLine::Text(
                "Metadata only (the default): projects and issue details such as summary, \
                 status and assignee, without descriptions or comments.",
            ),
            HelpLine::Text(
                "Full selected projects: descriptions and comments too, indexed for content \
                 search.",
            ),
            HelpLine::Text(
                "The local cache is encrypted, with a key kept in your operating system's \
                 credential store. Signing out overwrites what it removes, and on Linux and \
                 macOS its folder and files can be read only by your user account.",
            ),
            HelpLine::Text(
                "\"Not saving to disk\" in the status bar means the credential store did not \
                 give Rusty Jira the cache key when it started, or the cache from an earlier \
                 version could not be converted to an encrypted one; hover over it for why. \
                 Nothing is kept after you quit, your saved sites, preferences and stored Jira \
                 token are not available, and you cannot sign in to a site, though the demo \
                 workspace still works. If the credential store was the cause, unlock or start \
                 it, then restart Rusty Jira. A cache that could not be converted is left as it \
                 was, and converting it is tried again at the next start.",
            ),
            HelpLine::Text(
                "Refresh ({secondary-r}) fetches what changed in the active project. Full \
                 resync ({secondary-shift-r}, or View › Full resync) lists the \
                 projects again and re-reads every issue of the active project, removing from \
                 this device the projects and issues Jira no longer has. A removed issue's tab \
                 is closed, unless it holds unsaved text: it then stays open, marked \
                 Unavailable, so you can copy the text.",
            ),
        ],
    },
    HelpSection {
        heading: "Working offline",
        lines: &[
            HelpLine::Text(
                "The Network switch in Settings takes Rusty Jira offline. Offline, it shows only \
                 issues already cached on this device (none when the cache policy is Disabled) \
                 and does not send edits or comments to Jira.",
            ),
            HelpLine::Text(
                "Cached issues stay readable offline even if your Jira access has since been \
                 revoked. Sign out to remove them.",
            ),
            HelpLine::Text(
                "At start-up Rusty Jira opens the demo workspace at once and reconnects to the \
                 last site you used in the background; the status bar shows Connecting to and \
                 the site's name until it is done. If the site cannot be reached, it opens \
                 offline from its cache when the site allows offline reads, and the demo \
                 workspace stays otherwise. If Jira rejects the saved token, the demo workspace \
                 stays and you are asked to sign in again in Settings.",
            ),
        ],
    },
    HelpSection {
        heading: "Back to the demo workspace",
        lines: &[
            HelpLine::Text(
                "Use Demo Workspace in Settings switches to the built-in sample data. The demo \
                 is kept as you left it during this session.",
            ),
            HelpLine::Text(
                "Switching does not sign you out of your site: its stored token and cached data \
                 stay on this device, and Rusty Jira reconnects to the site when it next starts.",
            ),
        ],
    },
    HelpSection {
        heading: "Signing out",
        lines: &[HelpLine::Text(
            "Sign Out & Purge Local Data in Settings, while connected to your site, deletes its \
             stored token and its cached issues, comments, drafts and search index, then returns \
             to the demo workspace. Used in the demo workspace, it clears only the demo.",
        )],
    },
    HelpSection {
        heading: "Troubleshooting",
        lines: &[
            HelpLine::Text(
                "Not sure what is wrong? In Settings, select Verify: it names the problem \
                 without connecting or storing anything.",
            ),
            HelpLine::Text(
                "Authentication rejected (401): check that the email and token belong to the \
                 same account and that the token has not expired or been revoked.",
            ),
            HelpLine::Text(
                "No permission (403): you are connected, but your account cannot see that \
                 project or make that change. Ask your Jira administrator.",
            ),
            HelpLine::Text(
                "\"Jira site URL must use HTTPS\" or \"Invalid site URL\": enter the full \
                 address, starting with https://.",
            ),
            HelpLine::Text(
                "Rate limit reached (429): Jira is limiting requests. Rusty Jira waits and \
                 retries reads by itself; wait a moment before trying again.",
            ),
            HelpLine::Text(
                "The status bar's first light blinks green while Rusty Jira sends requests to \
                 Jira, and turns amber near a rate limit and red while one is in force. Hover \
                 over it for which limit, and how long Jira said to wait. Jira says how much of \
                 a limit is left only when little is.",
            ),
            HelpLine::Text(
                "The second light is green when connected, amber offline, and red with the \
                 reason when Jira rejects the sign-in or cannot be reached.",
            ),
            HelpLine::Text(
                "When either light turns amber or red, a bar under the title bar says why, \
                 and again if it worsens; it goes when the light is back to normal. If Jira rejected the \
                 sign-in, its Sign in again button opens the connection form. Settings › \
                 Notifications can also show a desktop alert for rate limits and connection \
                 problems; it is off at first.",
            ),
            HelpLine::Text(
                "\"OS credential store unavailable\": unlock your keychain or keyring (on \
                 Linux, make sure a Secret Service provider is running), then connect again.",
            ),
        ],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn all_text() -> String {
        HELP_SECTIONS
            .iter()
            .flat_map(|section| {
                std::iter::once(section.heading).chain(section.lines.iter().map(
                    |line| match line {
                        HelpLine::Text(text) => *text,
                        HelpLine::Link { label, .. } => *label,
                    },
                ))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn help_covers_each_connection_topic_in_order() {
        let headings: Vec<&str> = HELP_SECTIONS.iter().map(|s| s.heading).collect();
        assert_eq!(
            headings,
            [
                "What you need",
                "Create an API token",
                "Connect in Settings",
                "Where your token is kept",
                "What is kept on this device",
                "Working offline",
                "Back to the demo workspace",
                "Signing out",
                "Troubleshooting",
            ]
        );
    }

    #[test]
    fn help_names_what_a_connection_needs_and_its_failures() {
        let text = all_text();
        for expected in [
            "https://your-site.atlassian.net",
            "email",
            "API token",
            "OAuth",
            "credential store",
            "Disabled",
            "Metadata only",
            "Full selected projects",
            "revoked",
            "401",
            "403",
            "https://",
            "429",
            "Sign in again",
            "desktop alert for rate limits and connection problems",
        ] {
            assert!(text.contains(expected), "help should mention {expected:?}");
        }
    }

    /// The cache is encrypted with a key kept in the credential store (#35), Help says what
    /// "Not saving to disk" means, and it still names the default policy (#16).
    #[test]
    fn what_is_kept_says_the_cache_is_encrypted_and_metadata_only_is_the_default() {
        let kept = HELP_SECTIONS
            .iter()
            .find(|s| s.heading == "What is kept on this device")
            .map(|s| {
                s.lines
                    .iter()
                    .filter_map(|line| match line {
                        HelpLine::Text(text) => Some(*text),
                        HelpLine::Link { .. } => None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let line_for = |policy: &str| {
            kept.iter()
                .find(|line| line.starts_with(policy))
                .copied()
                .unwrap_or_default()
        };
        assert!(line_for("Metadata only").contains("(the default)"));
        assert!(!line_for("Full selected projects").contains("(the default)"));
        assert!(
            !kept
                .iter()
                .any(|line| line.contains("unencrypted") || line.contains("not encrypted")),
            "{kept:?}"
        );
        assert!(
            kept.iter()
                .any(|line| line.contains("encrypted") && line.contains("credential store")),
            "{kept:?}"
        );
        let not_saving = line_for("\"Not saving to disk\"").to_lowercase();
        for expected in [
            "after you quit",
            "token",
            "sign in",
            "restart",
            "earlier version",
            "could not be converted",
            "next start",
        ] {
            assert!(not_saving.contains(expected), "{not_saving:?}: {expected}");
        }
    }

    #[test]
    fn connect_in_settings_explains_verify_and_connect() {
        let connect = HELP_SECTIONS
            .iter()
            .find(|s| s.heading == "Connect in Settings")
            .map(|s| {
                s.lines
                    .iter()
                    .filter_map(|line| match line {
                        HelpLine::Text(text) => Some(*text),
                        HelpLine::Link { .. } => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        for expected in [
            "Verify",
            "permissions",
            "at least one project",
            "Connect",
            "File menu",
        ] {
            assert!(connect.contains(expected), "should mention {expected:?}");
        }
        assert!(
            !all_text().contains("Connect & Verify"),
            "the button is now called Connect"
        );
        assert!(
            all_text().contains("select Verify"),
            "troubleshooting points at Verify"
        );
    }

    /// Startup reopens the last site used, offline from its cache when Jira cannot be reached
    /// and offline reads are allowed, and the demo otherwise (#23).
    #[test]
    fn working_offline_explains_what_opens_when_jira_cannot_be_reached_at_start() {
        let offline = HELP_SECTIONS
            .iter()
            .find(|s| s.heading == "Working offline")
            .map(|s| {
                s.lines
                    .iter()
                    .filter_map(|line| match line {
                        HelpLine::Text(text) => Some(*text),
                        HelpLine::Link { .. } => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        for expected in [
            "last site you used",
            "Connecting to",
            "cannot be reached",
            "offline reads",
            "demo workspace",
            "sign in again",
        ] {
            assert!(offline.contains(expected), "should mention {expected:?}");
        }
    }

    /// Shortcuts in Help are named as the platform names them, through `shortcut_label`.
    #[test]
    fn help_text_names_shortcuts_as_the_platform_does() {
        use crate::actions::shortcut_label;
        let shown: Vec<String> = HELP_SECTIONS
            .iter()
            .flat_map(|s| s.lines.iter())
            .filter_map(|line| match line {
                HelpLine::Text(text) => Some(help_text(text)),
                HelpLine::Link { .. } => None,
            })
            .collect();
        let shown = shown.join("\n");
        for keys in ["secondary-,", "secondary-r", "secondary-shift-r"] {
            let label = shortcut_label(keys);
            assert!(shown.contains(&label), "help should name {label}");
        }
        assert!(
            !shown.contains('{') && !shown.contains('}'),
            "every shortcut marker is replaced"
        );
        assert_eq!(
            help_text("Press {secondary-k}."),
            format!("Press {}.", shortcut_label("secondary-k"))
        );
    }

    #[test]
    fn the_only_link_is_the_api_token_page() {
        let links: Vec<&str> = HELP_SECTIONS
            .iter()
            .flat_map(|s| s.lines.iter())
            .filter_map(|line| match line {
                HelpLine::Link { url, .. } => Some(*url),
                HelpLine::Text(_) => None,
            })
            .collect();
        assert_eq!(links, [API_TOKEN_URL]);
        assert_eq!(
            HELP_SECTIONS.first().map(|s| s.heading),
            Some("What you need")
        );
    }
}
