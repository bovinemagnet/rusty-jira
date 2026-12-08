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
