# ADR-003: Authentication and Distribution Boundary

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Atlassian's guidelines allow personal API tokens for individual/internal tools, while prohibiting distributed commercial apps from collecting customer API tokens or embedding confidential OAuth 3LO client secrets in desktop binaries.

## Decision
1. MVP supports personal/internal Jira Cloud authentication (email + personal API token) and bearer/OAuth access tokens supplied through an approved flow, stored exclusively in OS credential storage (`crates/credentials` via `keyring` + `secrecy`/`zeroize`).
2. Fail closed if OS credential storage is unavailable; never persist secrets in SQLite, plaintext config files, or logs.
3. Enforce strict HTTPS URL validation and never forward Authorization headers across cross-origin redirects.
4. Broad customer distribution requires a reviewed OAuth 2.0 (3LO) public-client/PKCE flow or minimal trusted token broker before release.

## Consequences
- Zero secrets on disk in application databases or logs.
- Clear release boundary between personal/internal MVP and commercial distribution.
