# ADR-009: Rovo MCP Connection and Session Lifecycle

- **Status:** Proposed
- **Date:** 2026-12-04

## Context

[ADR-007](ADR-007-optional-mcp-ai-trust-boundary.md) sets the tool and mutation policy. The current adapter returns its configured tool allowlist in place of server discovery and has no authorized Rovo connection. Rusty Jira can participate in MCP in two directions. [Current adapter](../../crates/mcp-client/src/lib.rs)

| Direction | Role and scope |
| --- | --- |
| Rusty Jira → Atlassian Rovo MCP → Jira Cloud | Rusty Jira is an MCP client for optional semantic retrieval. Core Jira workflows use REST under [ADR-002](ADR-002-rest-first-integration.md). |
| External tool → Rusty Jira MCP → Rusty Jira use cases | Rusty Jira would expose selected workspace capabilities as a local MCP server. This is a separate follow-on with independent opt-in and authorization. |

## Proposed outbound connection

- Use `rmcp` over Streamable HTTP at the documented `https://mcp.atlassian.com/v2/mcp` endpoint. Limit the first release to that endpoint and keep alternate endpoints in test configuration. Validate the OAuth issuer and redirect destinations. Send credentials only to their intended endpoints. [Atlassian setup guide](https://developer.atlassian.com/cloud/rovo-mcp/guides/getting-started/)
- Use independent, user-initiated OAuth 2.1 consent in the system browser with the minimum read and search scopes. Verify the supported native client registration and callback flow during the spike. Store any persisted Rovo credentials in the OS credential store under a separate purpose scoped to the account and site. Use a supported refresh flow when available and require consent again when renewal fails. [Atlassian OAuth guide](https://developer.atlassian.com/cloud/rovo-mcp/guides/configuring-oauth-2-1/) · [MCP authorization specification](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)
- Verify the Rovo account and authorized `cloudId` against the active Jira workspace before enabling search. Validate how to resolve the cloud ID for personal-token profiles that only store a Jira site URL. Treat an unverifiable or mismatched account or site as unavailable. Recheck the binding after reconnect or reauthorization. [Atlassian identity and resource tools](https://developer.atlassian.com/cloud/rovo-mcp/guides/supported-tools/#common-tools)
- Use the protocol revision supported by both `rmcp` and Rovo. A Rusty Jira connection represents an authorized account and site even when the protocol is stateless. Discover tool schemas at runtime and intersect them with the ADR-007 allowlist. If a deferred tool requires `executeRead`, allow only the specific validated read operation. [MCP versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning) · [Atlassian tool discovery](https://developer.atlassian.com/cloud/rovo-mcp/guides/supported-tools/)
- Cancel outstanding MCP work and clear discovered capabilities when the account or site changes, on sign-out, or when MCP is disabled. Drop late results using a connection generation. Remove stored Rovo credentials when the user disconnects Rovo or signs out. Surface authorization, quota and connectivity failures separately from Jira REST status. Rediscover tools on reconnect and require a new user action after an ambiguous tool timeout.

## Inbound follow-on

Start with an explicitly enabled, local-only, read-only server. Route external tool calls through Rusty Jira application use cases and enforce the authorized workspace scope on each call. Keep Jira and Rovo credentials inside Rusty Jira. Decide how external clients authenticate, how they select a workspace, and whether to use stdio or loopback transport before implementing the server. Enabling either direction grants no access to the other.

## Acceptance checks

- Demonstrate native OAuth consent, account and site verification, and one scoped read with source links on a dedicated Jira Cloud test site. Record the Rovo protocol revision and supported registration and renewal behavior.
- Use a controlled MCP server to exercise expired credentials, site mismatch, changed tool schemas, disallowed tools, quota errors, and a result arriving after a workspace switch. Verify that sign-out removes Rovo credentials and that core Jira workflows remain available with MCP disabled or unavailable.
