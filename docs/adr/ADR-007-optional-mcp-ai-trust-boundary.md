# ADR-007: Optional MCP and AI Trust Boundary

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Atlassian Rovo MCP enables optional semantic search and AI-assisted ticket analysis, but introduces prompt-injection risks, credit usage, separate OAuth governance, and availability dependencies.

## Decision
Isolate MCP integration in `crates/mcp-client` behind an optional Cargo feature (`mcp`). Core workflows must work identically with MCP disabled. When enabled:
- Discover tools dynamically via MCP initialization and `tools/list`.
- Operate strictly read-only by default with an explicit tool allowlist.
- Treat all ticket text and tool output as untrusted data, never executable instructions.
- Require explicit user confirmation showing destination site, issue key, and field diff before any AI-proposed write is applied via REST.
- Handle MCP auth/quota/outage errors independently of core Jira REST availability.

## Consequences
- Zero risk of autonomous AI mutations or core-workflow disruption.
