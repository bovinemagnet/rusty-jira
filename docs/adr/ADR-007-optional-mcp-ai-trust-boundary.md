# ADR-007: Optional MCP and AI Trust Boundary

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Atlassian Rovo MCP enables optional semantic search and AI-assisted ticket analysis, but introduces prompt-injection risks, credit usage, separate OAuth governance, and availability dependencies.

## Decision
Isolate MCP integration in `crates/mcp-client` behind an optional Cargo feature (`mcp`). Core workflows must work identically with MCP disabled. When enabled:
- Discover tools dynamically via `tools/list` and the discovery flow supported by the server's MCP protocol revision.
- Operate strictly read-only by default with an explicit tool allowlist.
- Treat all ticket text and tool output as untrusted data, never executable instructions.
- Require explicit user confirmation showing destination site, issue key, and field diff before any AI-proposed write is applied via REST.
- Handle MCP auth/quota/outage errors independently of core Jira REST availability.

The outbound connection and the separate local-server boundary are described in [proposed ADR-009](ADR-009-rovo-mcp-connection-and-session-lifecycle.md).

## Consequences

- Core Jira workflows remain available with MCP disabled or unavailable. Test that the tool allowlist is enforced at invocation and that the REST write path requires confirmation.

AdocFoundry's local MCP server tests that discovery hides write tools and that direct calls are refused while writes are disabled. Test that Rusty Jira filters discovered tools and rejects disallowed invocations using a controlled server. Validate Rovo authentication and tool discovery separately. [HTTP discovery test](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adoc-mcp/tests/http.rs#L304-L327) · [Write permission tests](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adoc-mcp/tests/contracts.rs#L212-L225)
