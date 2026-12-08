# ADR-013: Creating Issues

- **Status:** Accepted
- **Date:** 2026-12-08

## Context

[#107](https://github.com/bovinemagnet/rusty-jira/issues/107) asks for issues to be created without leaving the workspace: from a project in the sidebar, as a child of an item in Hierarchy, and with links to other issues. `JiraGateway::create_issue` already existed, but nothing in the UI called it, and Rusty Jira had no way to learn which issue types a project offers or which fields each type requires. The issue is delivered in three pull requests. This record covers the first: the create metadata, and New issue from the project sidebar. Child issues and links will be recorded here as they are added.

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
  - `fields` may set only fields the type lists, and none of the six the request carries itself (project, type, summary, description, priority, labels);
  - each problem is reported against its field.

  A request without a type id may set no extra fields, since there is nothing to check them against. This applies the same rule to creating that [#82](https://github.com/bovinemagnet/rusty-jira/issues/82) applied to `IssuePatch::custom_fields`. As with editing, the jira-cloud adapter also refuses `fields` that would overwrite one of the six, even when it is called directly.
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
- **Afterwards.** The issue Jira returns is opened in a tab, rather than waiting for the list to include it. The list is reloaded if it shows the issue's project, keeping the selected issue.
- **Keyboard.** New issue is `Ctrl/Cmd+N` and File › New issue…, and opens the form for the project on screen, or the last one shown, with focus in the summary. Neither gpui nor gpui-component moves focus with Tab, so the form has keys of its own, which work while typing: `Ctrl/Cmd+Alt+Up` and `Down` change the issue type, `Ctrl/Cmd+Alt+Left` and `Right` the priority, and `Ctrl/Cmd+Enter` creates the issue. `Esc` closes the form, keeping the draft.
- **Demo.** The demo gateway offers its seeded types (Epic, Story, Task, Bug, Sub-task) with their hierarchy levels. A bug requires a priority, so the required-field path can be tried without Jira.

## Sources and caveats

The endpoints were checked against the published REST v3 OpenAPI specification:

- the two createmeta paths, their `startAt` and `maxResults` parameters, the page schemas with both list names and `total`, and `FieldCreateMetadata` with `fieldId`, `required`, `hasDefaultValue` and `allowedValues`;
- `mypermissions` with `projectKey`.

`creator` is a user field in Atlassian's Jira Cloud JQL fields reference. The relative `created >= -15m` form has the same caveat as in [ADR-012](ADR-012-notifications-by-polling.md): it is documented for Server and Data Center and widely used on Cloud.

- The project sidebar has no keyboard focus, so `Shift+F10` and the Menu key, which open the issue row's menu, have no project to act on. Keyboard users reach New issue with `Ctrl/Cmd+N` and the File menu instead.
- There is no command palette yet. The File menu entry stands in for the palette entry #107 asks for.
- Optional fields other than description, priority and labels are left to Jira's defaults.
- The description and labels inputs, and a type's extra required choice fields, are reached with the mouse; the keys above cover the summary, type and priority, which is enough to create an issue of any type without extra required fields.

## Consequences

- Opening the form costs two requests (the types and the permission), and choosing a type at least one more, for its fields. The draft is read from this device. Creating fetches the type's fields again to check the request, then sends it.
- An issue created during an ambiguous failure, but not yet searchable, is reported as unknown rather than as created. The user checks before resubmitting.
- A new issue's draft can outlive a revoked permission or a deleted project; submitting it then fails with Jira's error, and the draft is kept.
