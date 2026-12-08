# ADR-013: Creating Issues

- **Status:** Accepted
- **Date:** 2026-12-08

## Context

[#107](https://github.com/bovinemagnet/rusty-jira/issues/107) asks for issues to be created without leaving the workspace: from a project in the sidebar, as a child of an item in Hierarchy, and with links to other issues. `JiraGateway::create_issue` already existed, but nothing in the UI called it, and Rusty Jira had no way to learn which issue types a project offers or which fields each type requires. The issue was delivered in several pull requests: the create metadata and New issue from the project sidebar, child issues and sub-issues from Hierarchy, links, then the command palette entry ([ADR-014](ADR-014-command-palette.md)) and keyboard access to the sidebar's projects.

Creating an issue is a write that cannot be repeated safely. A create sent twice makes two issues, so the rules for ambiguous writes in AGENTS.md and [ADR-008](ADR-008-synchronization-and-conflict-policy.md) apply.

## Decision

- **Create metadata.** The project's issue types come from `GET /issue/createmeta/{projectIdOrKey}/issuetypes`, and a type's fields from `GET /issue/createmeta/{projectIdOrKey}/issuetypes/{issueTypeId}`. The older all-in-one `GET /issue/createmeta` is deprecated, and is not used.
  - Both lists are paged with `startAt` and `maxResults`. Paging advances by the number of items returned, stops at `total` or an empty page, and reads at most 20 pages.
  - Jira names the list `issueTypes` or `createMetaIssueType`, and `fields` or `results`. Both names are read.
  - A field's id is `fieldId`, falling back to `key`.
  - A required field Jira fills by default (`hasDefaultValue`, such as the reporter) is treated as optional.
- **Issue type by id.** A new issue names its type by the metadata's id, not its name, since names are not unique across a site.
- **Checked before sending.** The service fetches the chosen type's create fields itself, and checks the request against them:
  - every required field must be filled in;
  - `fields` may set only fields the type lists, and none of the seven the request carries itself (project, type, parent, summary, description, priority, labels);
  - each problem is reported against its field.

  A request without a type id may set no extra fields, since there is nothing to check them against. This applies the same rule to creating that [#82](https://github.com/bovinemagnet/rusty-jira/issues/82) applied to `IssuePatch::custom_fields`. As with editing, the jira-cloud adapter also refuses `fields` that would overwrite one of the seven, even when it is called directly.
- **Permission.** Whether the user may create issues comes from `GET /mypermissions?projectKey=…&permissions=CREATE_ISSUES`, asked when the form opens. It is not inferred from an empty type list. The answer is remembered for the session.
  - While the answer is unknown, the project menu offers New issue.
  - Once Jira has said no, the menu item is disabled and says why, and the form names the missing permission.
- **Same site, same session.** The form records the session and site it was opened in. A create, or a draft save, from an earlier session or another site is refused before anything is sent (`WrongSiteForNewIssue`), as writes to existing issues are ([#48](https://github.com/bovinemagnet/rusty-jira/issues/48)).
- **Drafts.** A new issue is kept as a draft, one per project, in the existing `drafts` table. Its kind is `new_issue`, and it is keyed by a synthetic id (`new-issue:{project}`), so no schema change is needed.
  - The draft is written before anything else is asked of Jira, and removed once Jira confirms the issue.
  - The form reads the draft from this device as soon as it opens, without waiting for Jira, and fills only the fields still empty, so nothing typed meanwhile is lost. Until the draft has been read, closing the form leaves the stored draft alone. Closed before the type's fields have loaded (offline, say), the form keeps the draft's type, priority and extra fields, with the text typed since laid over them.
  - Offline, the form explains that nothing can be created, and the draft is kept.
  - Closing the form keeps the draft, or discards it if everything was cleared.
  - Drafts follow the cache policy: none are kept under `Disabled`.
  - Sign-out removes them with the rest of the site's data.
- **Ambiguous creates.** When Jira does not say whether it created the issue (a gateway error, a timeout, or a 201 answer without a key), the create is never sent again. Instead, the service searches `project = "…" AND creator = currentUser() AND created >= -15m ORDER BY created DESC`, reading at most 20 issues, and compares summary and type exactly.
  - The summary is compared in code, not put into JQL, because JQL's `~` is a fuzzy text match.
  - The issue must also have been created no earlier than two minutes before the create was sent, by this device's clock, so an identical issue made a little earlier is not taken for it.
  - A match is the issue Jira created, and is treated as success.
  - Search lags behind creation, so finding none is inconclusive. The user is told the outcome is unknown and to check the project before submitting again, and the draft is kept.
- **The form.** The form shows the summary and the description, plus the priority and labels when the type has them. It also asks for other required fields it can set: allowed values chosen by id, and single-line text, as the transition prompt does.
  - A required field it cannot set (a user picker, rich text, a cascading select) is named, and the issue cannot be created there.
  - Sub-tasks are not offered at the top of a project, because they need a parent. Types are recognised by `subtask` or by hierarchy level −1, not by name.
  - Jira's field errors are shown against the fields the form shows. Errors for any other field go in the form's general message, so none is dropped.
- **Child issues.** A Hierarchy node's context menu offers a new issue under it. The menu opens by right-clicking a row of the tree or a card of the graph, or with `Shift+F10` or the Menu key on the selected node, as the issue row's menu does. Right-clicking selects the node, and closing the menu returns focus to the tree.
  - **The item fits the node's level:** **New child issue…** under an epic (level 1 or higher), **Add sub-issue…** under a standard issue (level 0). Under a sub-task it is disabled, and says that a sub-task has none. It is also disabled offline, or once Jira has refused `CREATE_ISSUES`, saying which.
  - **Types offered:** only those one level below the parent, by hierarchy level and never by name: standard types under an epic, sub-task types under a standard issue. A type without a level counts as -1 if it is a sub-task and 0 otherwise. A parent without a level counts as -1 for a sub-task, 1 for a type named "Epic" (as `IssueType::is_epic` already falls back on the name) and 0 otherwise.
  - **The request** carries `parent_key`, sent as `"parent": {"key": …}` for both epic children and sub-tasks. `parent` is one of the request's own fields: `fields` may not set it, and a create screen that requires it (as sub-task screens do) is satisfied by `parent_key`. The parent is kept on the issue returned when the created issue cannot be read back.
  - **Drafts** are kept per project and parent, under `new-issue:{project}:{parent}`, so a child's draft never shows on the project's form or another parent's, and discarding one leaves the others.
  - **Reconciling** an ambiguous create also requires the same parent.
  - **The demo gateway** refuses a sub-task without a parent, and a parent that is not in the project or not one level up, against the `parent` field.
- **Afterwards.** When the issue's project is on screen as a list, the list is reloaded, keeping the selected issue, and the issue Jira returns is opened in a tab.
  - When the project's Hierarchy is on screen, the issue is added to it at once. An issue created under a parent is selected there, with its parent expanded, and is not opened in a tab; one created at the top of the project is opened in a tab, as elsewhere. The hierarchy is then reloaded.
  - Jira's search, which the hierarchy is loaded from, can lag behind a create. So the issue is kept in the hierarchy until a reload returns it. It is dropped once a reload includes it, after 15 minutes (it may since have been deleted), when another project's hierarchy is loaded, or when the site is left.
- **Keyboard.** New issue is `Ctrl/Cmd+N` and File › New issue…, and opens the form for the project on screen, or the last one shown, with focus in the summary. gpui-component's root moves focus with `Tab` through every tab stop in the window, which behind a dialog includes the workspace, and its multi-line input takes `Tab` to indent. So the form has keys of its own, which work while typing: `Tab` and `Shift+Tab` move through its fields (summary, description, labels when the type has them, then each extra field) and round again, also out of the description, as they are bound for `NewIssue > Input` as well as `NewIssue`; an extra choice field takes focus as a whole, outlined, and `Left` and `Right` choose among its values; `Ctrl/Cmd+Alt+Up` and `Down` change the issue type, `Ctrl/Cmd+Alt+Left` and `Right` the priority, and `Ctrl/Cmd+Enter` creates the issue. `Esc` closes the form, keeping the draft. On Hierarchy, `Shift+F10` and the Menu key open the selected node's menu, below its row (kept within the tree), or at the top of the tree when the row is not shown (its parent collapsed, say, or filtered out). Closing the menu returns focus to the tree, or to the workspace while the tree pane is collapsed.
- **Demo.** The demo gateway offers its seeded types (Epic, Story, Task, Bug, Sub-task) with their hierarchy levels. A bug requires a priority, and a sub-task its parent, so the required-field paths can be tried without Jira.

### Linking issues

#107 also asks for issues to be linked, from a Hierarchy node and from an issue row's menu.

- **Opening.** **Link issue…** is the last item of both menus. It is disabled offline, and once Jira has said the user lacks Link Issues in the issue's project, naming the reason. The form lists the site's link types (`GET /issueLinkType`; a `404` there means linking is turned off) and asks for `LINK_ISSUES` on the issue's project.
- **Relation.** Each type is offered both ways, outward wording first ("blocks", "is blocked by"); a type whose two wordings are the same ("relates to") is offered once. `Ctrl/Cmd+Alt+Up` and `Down` change it.
- **The other issue.** It is found with the quick lookup (exact key or summary), which the form runs with its own hits and request generation, so it never disturbs the workspace's lookup. `Up`/`Down` move the highlight and `Enter` picks it; a key typed in full with no hit can be picked too. Changing the text forgets the pick, so the link never goes to an issue no longer shown. Each new lookup aborts the one before. The issue itself is never offered, and the service refuses a link from an issue to itself.
- **Sending.** `Ctrl/Cmd+Enter` sends `POST /issueLink` with the type's id. The link is made through the same session and site check as other writes, so a link started before the site changed is refused, and it is refused offline before anything is sent. Like a save or comment, it waits while another change to the same issue is being sent. A `404` is reported as Jira refusing the request, naming its possible causes, not as the issue being gone.
- **Direction.** Jira's request names an `inwardIssue` and an `outwardIssue`. The specification calls the `outwardIssue` the "from" issue and says to label the `inwardIssue` with the type's inward wording, so `{"inwardIssue": A, "outwardIssue": B}` of type Blocks reads "A blocks B". "X blocks Y" therefore sends X as `inwardIssue`, and "X is blocked by Y" sends Y. This mapping is in one function in the adapter.
- **Afterwards.** Jira answers `201` with no body (it also answers so for a link that already exists, without making a second). Both issues are read back and cached, and replaced in the list, the open inspector and a loaded hierarchy, so the inspector shows the link and the graph its edges; unsaved field edits are kept. The issue read back is compared with what was asked: a link that shows the other way round, or not at all, is reported as a warning naming it, rather than as linked.
- **Ambiguous failures.** A link Jira does not confirm is never sent again. The issue is read back; if it shows the link, it is taken as made, and otherwise the user is told to check the issue before linking again.
- **Demo.** The demo gateway offers Blocks, Duplicate and Relates, adds each link to both issues with the right wording, keeps one link however often it is asked for, and refuses unknown issues and types and links from an issue to itself.

## Sources and caveats

The endpoints were checked against the published REST v3 OpenAPI specification:

- the two createmeta paths, their `startAt` and `maxResults` parameters, the page schemas with both list names and `total`, and `FieldCreateMetadata` with `fieldId`, `required`, `hasDefaultValue` and `allowedValues`;
- `mypermissions` with `projectKey`.

`creator` is a user field in Atlassian's Jira Cloud JQL fields reference. The relative `created >= -15m` form has the same caveat as in [ADR-012](ADR-012-notifications-by-polling.md): it is documented for Server and Data Center and widely used on Cloud.

- **The sidebar's projects from the keyboard.** gpui has no Tab focus order, so the projects take focus with `Ctrl/Cmd+Shift+E` (Go › Projects), as Zed's project panel does, at the project on screen; a hidden sidebar is shown first. The focus, with a `ProjectSidebar` key context inside `Workspace`, sits on the PROJECTS heading rather than around the projects, so clicking a project or one of its screens leaves focus where it was; and the workspace's `Up`/`Down`, `Enter` and `Shift+F10`/Menu bindings act on them: they move the highlight (outlined while the projects have focus), open the project's issues and give them focus, and open its menu just below its name. A menu opened so returns focus to the projects when it closes; `Esc` gives focus back to the workspace. The highlight is not scrolled into view, which matters only in a sidebar of more projects than fit.
- New issue is in the command palette ([ADR-014](ADR-014-command-palette.md)) as File › New issue…, since the palette offers what the menus offer.
- Optional fields other than description, priority and labels are left to Jira's defaults.
- #107 asks both for the new issue to be "selected in Hierarchy" and for the selection to be kept. A new child issue is selected, with its parent expanded; the epic shown in the graph is its own epic, which is the one it was created from.
- Whether a site's create screen lists `parent` for every type that can take one was not checked against a live site. Nothing is refused when it is not listed, and Jira's answer about `parent`, if any, is shown in the form's general message.
- **Link direction has not been confirmed on a live site.** It follows the specification's wording above. Should a site record a link the other way round, the issue read back shows it, and the user is warned rather than told it was linked. To confirm it on a test site, link two issues as "X blocks Y" and check that X's view in Jira says "blocks Y".
- Jira checks Link Issues on the "from" (outward) issue's project, which for "X blocks Y" is Y's. The form asks about X's project only; a refusal for Y's is shown as Jira's error.
- `POST /issueLink`'s `404` covers linking being turned off, a missing permission, and an issue or type that no longer exists, so its message names all of them.
- A tab character cannot be typed in the New issue form's description, as `Tab` moves to the next field there.

## Consequences

- Opening the form costs two requests (the types and the permission), and choosing a type at least one more, for its fields. The draft is read from this device. Creating fetches the type's fields again to check the request, then sends it.
- An issue created during an ambiguous failure, but not yet searchable, is reported as unknown rather than as created. The user checks before resubmitting.
- A new issue's draft can outlive a revoked permission or a deleted project; submitting it then fails with Jira's error, and the draft is kept.
- Linking costs one request, then one read of each issue. Opening the link form costs two (the types and the permission), and each lookup one local or remote search.
- A link has no draft: closing the form forgets it.
