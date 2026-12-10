# ADR-002: REST-First Integration with Jira Cloud v3

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Jira Cloud remains the authoritative source of truth for issues, permissions, and workflows. Browser scraping or LLM-driven mutations are unreliable and unsafe for deterministic CRUD operations.

## Decision
Build all deterministic operations on Jira Cloud REST API v3 via `crates/jira-cloud`, using relative paths beneath the authenticated REST base (`/rest/api/3`). Use enhanced cursor-based JQL search (`POST /search/jql` with opaque `nextPageToken`) instead of deprecated offset `/search`. Fetch `editmeta` and `transitions?expand=transitions.fields` dynamically before edits and status changes. Represent IDs as opaque strings and never hardcode workflow states or custom field schemas.

## Consequences
- Preserves native Jira permissions, workflow rules, and server validation.
- Isolates transport/DTO concerns from domain models via the `JiraGateway` port, leaving room for a future Data Center adapter behind a feature flag.

## Decision update: the hierarchy's searches in other projects (2026-12-08)

Loading a project's hierarchy also looks up, with the same `POST /search/jql`, the issues in other projects it refers to ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124)):

- **Parents.** The parents that the project's issues, other than epics, name in another project and that were not loaded are searched with `key in ("A-1", …)`, 50 keys a search, at most 100 parents. A 400 on several keys splits them in halves; a 400 on one key records it as refused, since Jira may answer 400 for a key that does not exist or cannot be seen. Parents of epics are not looked up, as the tree has nothing above an epic.
- **Epics above those parents.** Once, the parents in other projects of the parents found that are not epics, such as the epic above a sub-task's parent story, are searched the same way, within the same 100 keys, so the sub-task sits under its story and epic. Nothing above them is looked up.
- **Children.** The children the project's epics have in other projects are searched with `parent in ("E-1", …) AND project != "P" ORDER BY key ASC`, 50 epics a search, at most 200 children. This runs on every load, not behind a setting: it is one bounded search when the project has epics, asks only for metadata, and its failure is isolated.
- Each search asks only for `summary`, `status`, `issuetype`, `parent`, `project`, `assignee` and `issuelinks`, 100 issues a page. Each lookup makes at most 8 requests, pages included; the two lookups run together and stop after 20 s. Results are kept only if they match what was asked.
- A failed, refused or slow lookup is not an error: the project's own issues are shown, the parents not loaded are named with why, and a note says what was not loaded. Retries follow the gateway's usual rules for reads. Both lookups run in the same request as the project's issues, so a superseded load, or one for a site that has since been left, is dropped with them.

## Decision update: reading listed issues by key (2026-12-09)

Favourites, Recent and the reopened issue tabs read the issues they name that are not cached with `POST /issue/bulkfetch`, not with a `key in (…)` search ([#141](https://github.com/bovinemagnet/rusty-jira/issues/141)):

- **Why.** Jira refuses a whole `key in` search with 400 when one key names an issue that was deleted or can no longer be seen, so one such issue stopped every other uncached issue from loading. The bulk fetch leaves those issues out of its answer instead, so the issues left out are exactly the ones Jira no longer has or shows.
- **The request.** One call names up to 100 keys (the lists' `KEYED_LIST_LIMIT`) and asks for the same fields as an issue list's search. It is a read, so it is retried under the gateway's usual rules for reads.
- **Issues Jira could not return.** Jira lists in `issueErrors` the issues it could not return for another reason, such as a temporary error, by issue ID. While that list is not empty, a key left out may still exist: the issues returned are shown, but none of the rest is taken for deleted. Favourites marks them "could not be read", and their tabs are kept.
- **Moved issues** are returned under their new key. As with the search before, an issue whose key no longer matches the one asked for is not listed under the old key.
- The hierarchy's look-ups in other projects (above) still use `key in` searches, with their own handling of 400.

## Decision update: a project's boards, and the pages opened in Jira (2026-12-10)

The **Open in Jira** menus offer the boards of an issue's project ([#29](https://github.com/bovinemagnet/rusty-jira/issues/29)). Boards are not part of the platform REST API v3, so this is the one call made to the Jira Software Agile API:

- **The request.** `GET /rest/agile/1.0/board?projectKeyOrId={key}`, 50 boards a page, beside the `/rest/api/3` base and with the same sign-in, retries and limits as other reads. Pages are followed with `startAt` until `isLast`, or by `total` when `isLast` is missing, up to the limit on pages every collection has.
- **When.** Only when a **Board** submenu is shown. The answer is kept in memory for the project until the next sync or until the site is left. A failure is not kept: the submenu says why, and the next one asks again.
- **Access.** Atlassian documents 401 for a rejected sign-in and 403 for a user without a valid Jira Software licence. Personal API tokens work with it. A future OAuth flow would need the granular scopes `read:board-scope:jira-software` and `read:project:jira`, as the Agile API has no classic scopes.
- **A board's page.** The API gives a board's REST address but not its web address, and Atlassian's developer documentation does not give the format. Pages are opened at `/secure/RapidBoard.jspa?rapidView={id}`, the form in [Atlassian's support documentation](https://support.atlassian.com/migration/kb/issue-source-of-type-board-with-value-board_id-could-not-be-found/) for Cloud. The newer `/jira/software/c/projects/{key}/boards/{id}` form depends on the kind of project, which the board list alone does not settle.
- **A project's page** is opened at `/browse/{key}`. That Jira leads from there to the project is widely reported but not officially documented.
- **Not confirmed on a live site.** Both addresses come from the sources above and have yet to be checked against a test site. If one is wrong, `JiraPage::url` in the `domain` crate is the only place to change.
- **What may be opened.** Every page goes through one check: it must be `https`, on the connected site's origin and without user information. Nothing is opened from the demo workspace.

Sources: [boards](https://developer.atlassian.com/cloud/jira/software/rest/api-group-board/), [scopes](https://developer.atlassian.com/cloud/jira/software/scopes-for-oauth-2-3LO-and-forge-apps/).
