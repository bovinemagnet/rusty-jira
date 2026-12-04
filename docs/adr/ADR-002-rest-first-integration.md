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
