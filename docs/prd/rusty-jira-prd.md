# Rusty Jira — Product Requirements Document

**Product name:** Rusty Jira (unofficial Jira client)  
**Repository:** `rusty-jira`  
**Version:** 1.0 — proposed baseline  
**Research date:** 4 December 2026  
**Status:** Proposed for implementation  
**Target:** Native Rust desktop application using Zed's GPUI framework

## 1. Executive summary

Rusty Jira is a fast, keyboard-first alternative to Jira's browser interface for engineers, architects and technical teams. Provide a single workspace for navigating projects, reading and modifying tickets, finding historical technical decisions, and managing personal work. Jira remains the authoritative system; the desktop application is a client, not a replacement server.

Use GPUI for native rendering, Jira Cloud REST API v3 for deterministic operations, SQLite FTS5 for local content search, and optionally Atlassian Rovo MCP for semantic search and AI-assisted workflows. Core functionality must not require an LLM, MCP, a browser UI or a separate database service.

## 2. Problem and product goals

Jira's configurable browser interface can impose unnecessary navigation, visual noise, context switching and latency for users who primarily work with tickets. Historical information is often buried in descriptions and comment threads.

Goals:
- Browse projects and thousands of tickets without changing pages.
- Open a known ticket with one shortcut and a key.
- Read, edit, transition and comment without leaving the workspace.
- Search across ticket titles, descriptions and comments, with useful excerpts.
- Support advanced JQL without forcing users to learn JQL for ordinary filters.
- Preserve native Jira permissions, workflows, formatting and authoritative state.
- Keep AI optional and isolate it from normal operations.

Non-goals: reproduce Jira administration, replace Jira storage, support every Marketplace plugin, recreate all agile reporting, provide autonomous AI writes, or guarantee offline access to the entire organisation. No Electron/WebView for the main UI.

## 3. Assumptions and decisions

- Cloud first; Data Center adapter later because deployment, API schemas and authentication differ.
- macOS, Windows and Linux are target platforms. Start the native spike on Linux and validate each platform before claiming support. [ADR-001](../adr/ADR-001-gpui-native-desktop-framework.md)
- Single account/site in MVP; architecture partitions data by account and site from day one.
- Offline reads are optional and policy-controlled; offline writes are out of MVP.
- The GPUI and gpui-component versions are selected in ADR-001. Validate the resolved Rusty Jira stack, including its declared Rust minimum, in the compatibility spike. [ADR-001](../adr/ADR-001-gpui-native-desktop-framework.md)
- Initial intended use is personal/internal. Distribution to customers requires an approved OAuth architecture and compliance review.
- Illustrative performance targets are proposals, not measurements.

## 4. Personas and workflows

| Persona | Primary workflow |
|---|---|
| Developer | My work, quick status changes, comments, issue lookup |
| Architect | Cross-project search, investigation of design decisions, linked issues |
| Team lead | Filter by assignee/status, review blockers, triage |
| Analyst | Read requirements, search descriptions and comments, saved queries |

Core journey: authenticate → select project → filter list → select ticket → edit or comment → save → observe confirmed server state. Search journey: invoke global search → enter words or key → inspect results and matching excerpts → open ticket in a tab → return to previous results with selection and scroll preserved.

## 5. UX specification

```text
┌────────────────────────────────────────────────────────────────────────────┐
│ Workspace / Site             Search anything… Ctrl/Cmd+K       Settings   │
├────────────────┬─────────────────────────────┬─────────────────────────────┤
│ MY WORK        │ Architecture / All issues   │ ARCH-124     Open in Jira   │
│ Assigned to me │ Status | Assignee | Type    │ Design event integration    │
│ Recent         │ Sort | Group | Columns      │ In progress ▾  High ▾      │
│ Favourites     ├─────────────────────────────┤ Assignee ▾   Labels        │
│ PROJECTS       │ ARCH-124 Event integration  │ Description                 │
│ ▾ Architecture │ ARCH-123 API gateway       │ Rich text / code / tables   │
│   All tickets  │ ARCH-121 Data model        │                             │
│   In progress  │ ARCH-118 PostgreSQL review │ Related issues              │
│ ▸ Platform     │ ARCH-116 GraphQL federation│ Comments | History          │
│ ▸ Integration  │ ... virtualised rows ...   │ Add comment…                │
│ SAVED SEARCHES │                             │                             │
├────────────────┴─────────────────────────────┴─────────────────────────────┤
│ Connected | Last sync | Indexed coverage | Background tasks | Errors      │
└────────────────────────────────────────────────────────────────────────────┘
```

### 5.1 Workspace

- Resizable/collapsible project sidebar; favourites, my work, recents, saved searches and project tree.
- Project selection loads list in the existing workspace; no full page navigation.
- Centre pane supports compact table or comfortable two-line list. Columns: key, summary, status, type, priority, assignee, updated; optional labels, parent, due date and custom fields.
- Virtualised rows, stable selection, pagination, adjustable columns, sorting and grouping. Clearly distinguish sorting/filtering a loaded subset from server-wide results.
- Issue inspector supports editable fields, rich description, comments, related issues and history. Tabs preserve multiple open tickets, drafts and per-view state.
- Narrow windows collapse sidebar and switch between list/detail; expanded inspector supports long content. Light/dark/system themes, high contrast, scalable fonts, tooltips and accessible focus order.
- Status uses both label and colour. Never encode status solely by colour. Loading, stale, empty, unavailable and permission-denied states are distinct.

### 5.2 Keyboard actions (proposed defaults)

| Shortcut (Ctrl on Win/Linux, Cmd on macOS) | Action |
|---|---|
| Ctrl/Cmd+K | Global quick lookup / command palette |
| Ctrl/Cmd+Shift+F | Content search |
| Ctrl/Cmd+F | Find within current ticket/list context |
| Up/Down | Move through list when focused |
| Enter | Open focused issue |
| Ctrl/Cmd+T | New workspace tab |
| Ctrl/Cmd+W | Close tab, warn for unsaved changes |
| Ctrl/Cmd+S | Save active edit |
| Ctrl/Cmd+Shift+C | Copy ticket key/link (configurable) |
| Esc | Close palette/dialog or cancel current operation |

All shortcuts configurable; avoid conflicts with OS/text inputs. Command palette must be discoverable without keyboard use.

## 6. Functional requirements

Priority P0 = MVP release gate; P1 = follow-on; P2 = later.

| ID | Priority | Requirement and acceptance condition |
|---|---|---|
| FR-01 | P0 | Connect to configured Jira Cloud site; verify identity and show actionable authentication errors. |
| FR-02 | P0 | List accessible projects with pagination, search and favourites; show only returned projects. |
| FR-03 | P0 | List tickets by project, my work or saved JQL; support filtering and sort across server results. |
| FR-04 | P0 | Load ticket details on selection without blocking list interaction; cancel stale requests. |
| FR-05 | P0 | Edit summary, description, priority, labels and assignee where permitted; show field validation and confirmed state. |
| FR-06 | P0 | Fetch and execute currently valid workflow transitions, including required transition fields; never assume arbitrary status assignment. |
| FR-07 | P0 | Read paginated comments and add comments with explicit submit; retain draft on failure. |
| FR-08 | P0 | Quick lookup by exact key and cached partial key/title; exact key falls back to server lookup. |
| FR-09 | P0 | Execute JQL and display pagination, parse errors, supported fields and search scope. |
| FR-10 | P0 | Search cached summaries/descriptions/comments with ranked excerpts, matching field and issue key; show index coverage. |
| FR-11 | P0 | Save named local searches, favourite projects/issues, recent views and workspace layout. |
| FR-12 | P0 | Read cached issues if permitted offline; show last verified date; disable writes offline. |
| FR-13 | P0 | Open ticket in browser, copy link/key and preserve open tabs. |
| FR-14 | P0 | Respect permissions and never silently discard unsupported ADF nodes or server fields. |
| FR-15 | P0 | Clear local data, credentials and indexes on explicit sign-out/purge according to policy. |
| FR-16 | P1 | Create tickets with dynamically discovered required fields; no hardcoded project schemas. |
| FR-17 | P1 | View/edit supported custom fields, parent/child and linked issues; unsupported types read-only. |
| FR-18 | P1 | View history, attachments, versions, components and sprint/board data where API supports it. |
| FR-19 | P1 | Multiple Jira sites/accounts with isolated credentials/cache and explicit active site. |
| FR-20 | P1 | Import Jira saved filters; sharing remains controlled by Jira. |
| FR-21 | P1 | Bulk update with preview, confirmation, per-issue results and partial-failure reporting. |
| FR-22 | P2 | Connect to Rovo MCP, discover tools, perform semantic search, retrieve source links. |
| FR-23 | P2 | Optional model-assisted summaries and proposed edits with explicit confirmation and review. |
| FR-24 | P2 | Data Center adapter with version-specific contract tests. |

## 7. Jira research and integration

Jira Cloud REST v3 is the primary interface [3–7]. Use relative paths below the authenticated REST base. Cloud OAuth requests use `https://api.atlassian.com/ex/jira/{cloudId}/rest/api/3`. Personal direct API authentication uses the appropriate site or gateway endpoint for its token type. Do not assume scoped tokens and unscoped tokens share identical URL rules.

| Operation | Method and path relative to `/rest/api/3` |
|---|---|
| Identify user | GET `/myself` |
| Discover projects | GET `/project/search` |
| Search tickets | POST `/search/jql` |
| Get ticket | GET `/issue/{issueIdOrKey}` |
| Edit ticket | PUT `/issue/{issueIdOrKey}` |
| Edit metadata | GET `/issue/{issueIdOrKey}/editmeta` |
| Create | POST `/issue` |
| Creation metadata | GET `/issue/createmeta/{projectIdOrKey}/issuetypes` and per-type endpoint |
| Assign | PUT `/issue/{issueIdOrKey}/assignee` |
| Available transitions | GET `/issue/{issueIdOrKey}/transitions?expand=transitions.fields` |
| Execute transition | POST `/issue/{issueIdOrKey}/transitions` |
| Comments | GET/POST `/issue/{issueIdOrKey}/comment` |
| History | GET `/issue/{issueIdOrKey}/changelog` |
| Fields | GET `/field` |
| Favourite filters | GET `/filter/favourite` |
| Assignable users | GET `/user/assignable/search` |
| JQL suggestions | GET `/jql/autocompletedata` and `/jql/autocompletedata/suggestions` |
| JQL parsing | POST `/jql/parse` |

Validate each endpoint's current OAuth support, permissions and scopes before enabling it. Agile boards/sprints use separate Jira Software APIs and must be checked independently.

### 7.1 Search request example

```json
{
  "jql": "project = ARCH ORDER BY updated DESC, key ASC",
  "fields": ["summary", "status", "assignee", "priority", "issuetype", "updated", "project"],
  "maxResults": 50
}
```

Use enhanced JQL search and its opaque `nextPageToken`; do not build on older offset-based `/search` operations. Do not assume every endpoint uses the same pagination scheme or returns an exact total. Follow endpoint-specific page metadata. Search results may lag writes; where appropriate use enhanced search reconciliation options and direct issue reads.

### 7.2 Data model and workflows

Use site ID plus immutable issue ID as identity, not issue key alone (keys can change). Preserve raw custom field data. Represent account IDs, issue types, status IDs and transition IDs as opaque strings. Query allowed operations and fields instead of hardcoding a universal workflow. Fetch available transition IDs immediately before use; display required fields and server validation errors. Update only changed fields. Refresh issue after mutation; never replace an entire issue with an incomplete cached payload.

### 7.3 ADF rich text

REST v3 uses Atlassian Document Format JSON for rich descriptions and comments [3]. Render paragraphs, headings, links, lists, tables, code, quotes, mentions and inline formatting. Preserve original JSON and unknown nodes; unsupported media/extensions get explicit placeholders. ADF-to-plain-text extraction is separate from editing. Do not round-trip all ADF through Markdown; that can lose structure. MVP may restrict editing to supported node types and use browser fallback for unsupported documents. Build a lossless round-trip fixture suite before enabling rich description updates.

### 7.4 Authentication and distribution

For a strictly personal proof of concept, use the user's own API token if permitted by organisational policy [8]. Keep it in OS credential storage, never in SQLite or logs. This is not the product distribution strategy: Atlassian's guidance prohibits apps collecting customer API tokens or requiring customers to create individual 3LO applications [9]. For a distributed application, use approved OAuth 2.0 (3LO), browser consent, state validation, least-privilege scopes, accessible-resource discovery and secure token rotation. Atlassian's documented confidential-client exchange uses a client secret; never embed it in a desktop binary. Verify whether an approved public-client/PKCE flow is available; otherwise use a minimal trusted token broker, with explicit architecture review. If OAuth cannot be approved, personal-only prototype is the release boundary. MCP OAuth is independent of REST OAuth.

### 7.5 Resilience

Handle 400 field/JQL validation, 401 expired/invalid credentials, 403 restrictions, 404 unavailable/deleted items (not proof of deletion), 429 throttling and 5xx/transient failures. Honour Retry-After and relevant rate headers [10], cap concurrency, back off with jitter and deduplicate reads. Retry safe reads; never blindly repeat ambiguous mutations or comment submissions. After timeout reconcile with server and surface unknown outcome. Detect stale edits by refreshing and comparing relevant fields; offer merge/reload. This is best-effort conflict detection, not atomic compare-and-swap unless server explicitly supports it.

## 8. Search specification

| Mode | Backend | Behaviour |
|---|---|---|
| Quick lookup | Local key/title index + REST | Exact key first; fuzzy/prefix title suggestions; server fallback |
| Content search | SQLite FTS5 | Ranked matches and snippets, per-field and per-project filters |
| Live text search | Jira JQL | Broad server-visible text coverage, respecting Jira indexing semantics |
| Advanced | Jira JQL | Raw editor, validation, autocomplete, local saved queries |
| Semantic (optional) | Rovo MCP | Natural-language retrieval with source attribution and explicit scope |

Examples:
```jql
assignee = currentUser() AND resolution IS EMPTY ORDER BY updated DESC
project = ARCH AND statusCategory != Done ORDER BY priority DESC
project IN (ARCH, PLATFORM) AND text ~ "GraphQL"
comment ~ "deadlock" ORDER BY updated DESC
```

Jira text search follows its indexing/tokenisation rules and does not promise arbitrary substring matching or unlimited comment history [11]. Local FTS5 supports BM25, snippets and highlights [12]. For technical identifiers such as `NullPointerException`, `com.example.Service`, `ARCH-124` or `spring.graphql`, add exact identifier lookup and test punctuation/case handling. Consider a trigram index only if benchmarks justify it. Provide optional literal matching over a bounded local corpus; do not claim local JQL equivalence.

Index issue summaries, descriptions, supported text fields and each comment separately; group hits by issue and keep comment ID/author/time for excerpt provenance. Preserve filters for project, status, issue type, assignee, dates and source field. Boost exact issue keys and summary matches. Show match origin, freshness and whether comments were fully indexed. Search should debounce input, cancel stale queries and support pagination. Live text and local results are labelled separately; no hidden union masquerading as exhaustive results.

## 9. Local cache and synchronization

Use SQLite with migrations, foreign keys and WAL where compatible with chosen encryption. Use a single background database writer and bounded read workers. Keep persistence behind repository interfaces. Cache mode: disabled, metadata-only, or full selected-project cache; default to policy-approved minimum. Cache all data only with explicit scope and consent. Offline access can outlive server revocation, so use configurable expiry, periodic online revalidation and clearly labelled stale results; in restrictive environments disable offline persistence. No claim of immediate revocation offline.

Suggested logical schema:

| Table | Key/contents |
|---|---|
| accounts/sites | Local account ID, cloud ID, URL, policy; no secrets |
| projects | Site/account/project ID, key, name, metadata |
| issues | Site/account/issue ID, key, project, status, summary, ADF JSON, updated, fetched_at |
| comments | Site/account/issue/comment IDs, author, body ADF, updated, fetched_at |
| search_documents | Stable document ID, issue reference, source type, source ID, extracted text |
| search_indexes, search_fts_&lt;n&gt; | One FTS5 index per account and site, linked to its search_documents; transactional updates |
| sync_state | Scope, watermarks, last completion, coverage, errors |
| saved_views | JQL, columns, grouping, name, scope |
| drafts/preferences | Local unsent changes, favourites, layout and tabs |

Sync lifecycle: authenticate → fetch projects → fetch first visible page → prioritize open tickets → optionally backfill selected projects and paginated comments → incremental refresh of changed issues → periodic scoped reconciliation. Use overlapping timestamp windows and dedupe by stable ID; account for clock granularity and late indexing. Advance checkpoint only after successful committed traversal. Use bounded queues, cancellation and rate-aware scheduling. Refresh comments separately; do not assume issue updated timestamp detects every comment edit/deletion. Incremental queries cannot discover every deletion or permission change; reconcile visible membership periodically, evict unavailable data and update FTS atomically. Never treat incomplete or failed scans as deletion proof. Show last completed sync, progress, errors and coverage for each project. Default proposed online refresh: 60 seconds for active view, 5 minutes for selected scopes; adapt to quota and user settings.

MVP writes require online connection. Drafts may be saved locally under cache policy; they are never silently replayed. No outbox until idempotency/conflict handling is designed.

## 10. Technical architecture

```mermaid
flowchart TD
    UI[GPUI workspace] --> APP[Application services / commands]
    APP --> DOMAIN[Domain models and ports]
    APP --> SYNC[Sync coordinator]
    DOMAIN --> REST[Jira REST adapter]
    DOMAIN --> CACHE[SQLite repositories]
    DOMAIN --> SEARCH[Search service]
    SEARCH --> CACHE
    SEARCH --> REST
    SEARCH --> MCP[Optional Rovo MCP adapter]
    REST --> JIRA[Jira Cloud]
    MCP --> ROVO[Atlassian Rovo MCP]
    CACHE --> FTS[SQLite FTS5]
    REST --> AUTH[Credential service]
    MCP --> AUTH
    SYNC --> REST
    SYNC --> CACHE
```

Use a modular Cargo workspace, not microservices:
```text
rusty-jira/
  Cargo.toml
  Cargo.lock
  rust-toolchain.toml
  crates/
    desktop/          # entry point, GPUI runtime, composition root
    ui/               # workspace, navigation, list, inspector, palette
    domain/           # entities, identifiers, errors, capabilities
    application/      # use cases, ports, command handling
    jira-cloud/       # reqwest REST transport, DTO mapping, auth
    storage/          # SQLite repositories, migrations
    search/           # FTS query builder, ranking, snippets
    sync/             # refresh scheduling, reconciliation
    adf/              # parsing, rendering model, lossless edits
    credentials/      # OS secret storage abstraction
    mcp-client/       # optional rmcp integration
  migrations/
  fixtures/
  tests/
  docs/adr/
```

Dependencies flow toward domain and application abstractions. Keep GPUI entities and render state on the UI runtime. Run multi-threaded Tokio in `desktop` for network tasks and use a dedicated SQLite writer with bounded read workers. Deliver typed results through GPUI's foreground executor. Cancel superseded selection and search requests and check their generation before updating UI state. Keep HTTP DTOs and dynamic JSON out of core UI models. Use feature flags for MCP and Data Center. [ADR-006](../adr/ADR-006-async-runtime-and-ui-handoff.md)

Illustrative Rust port (not a compiled implementation):
```rust
#[async_trait::async_trait]
pub trait JiraGateway: Send + Sync {
    async fn projects(&self, page: PageRequest) -> Result<ProjectPage, JiraError>;
    async fn search(&self, query: IssueQuery) -> Result<IssuePage, JiraError>;
    async fn issue(&self, id: &IssueId) -> Result<Issue, JiraError>;
    async fn update(&self, id: &IssueId, patch: IssuePatch) -> Result<(), JiraError>;
    async fn transitions(&self, id: &IssueId) -> Result<Vec<Transition>, JiraError>;
    async fn transition(&self, id: &IssueId, request: TransitionRequest) -> Result<(), JiraError>;
    async fn add_comment(&self, id: &IssueId, body: AdfDocument) -> Result<Comment, JiraError>;
}
```

### 10.1 Libraries

| Library | Responsibility |
|---|---|
| gpui-pre, gpui-pre-platform | Zed GPU rendering, layout, entities, windows and actions [1] |
| gpui-component | Third-party GPUI widgets, virtual lists/tables, input and panels [2] |
| tokio, async-trait | Async worker runtime and object-safe service ports |
| reqwest, serde, serde_json | REST client and DTOs |
| rusqlite (bundled or approved encrypted build) | Embedded persistence; verify FTS5 compile support |
| keyring, secrecy | Credential storage and redaction; fail closed if backend unavailable |
| oauth2 | OAuth helpers where compatible with approved flow |
| rmcp | Optional official Rust MCP SDK [15] |
| tracing, thiserror | Structured logs and errors |
| wiremock, proptest | Integration mocks and property tests |
| cargo-deny, cargo-audit | Dependency licensing and security checks |

GPUI is pre-1.0; its package manifest declares Apache-2.0 [1]. Do not assume all Zed crates have that licence. Pin compatible revisions of GPUI and gpui-component, commit lockfile, check platform dependencies and licences, and use a thin UI abstraction around unstable widgets. Do not fork all of Zed. Keep Markdown renderer separate from ADF model. Verify GPUI accessibility, IME, clipboard, text selection and large lists in a spike.

## 11. MCP and AI capabilities

Atlassian Rovo MCP is a hosted integration for Atlassian Cloud, including Jira and Confluence [13–14]. Rusty Jira connects as an MCP client using the official Rust `rmcp` SDK and Streamable HTTP at `https://mcp.atlassian.com/v2/mcp`. Discover capabilities and validate tool schemas using the protocol revision supported by both client and server. Tool availability depends on authentication, permissions, organisation policy and entitlements. Some searches consume Rovo credits. Show the usage implications and avoid background AI calls. [Proposed ADR-009](../adr/ADR-009-rovo-mcp-connection-and-session-lifecycle.md)

MCP is not itself an LLM and should not replace direct REST pagination, normal filters or form submissions. Product can expose Rovo retrieval without an external model if the selected tool accepts the desired query and returns usable data. Multi-step natural language reasoning and summarization require a separately configured model or compatible AI service. Do not send ticket data to it without explicit organisational approval and user opt-in.

Use cases:
- Find issues discussing a technology, decision or incident across accessible projects.
- Retrieve related Confluence pages and source links if enabled.
- Summarize a ticket and its comments with source references, distinguish facts from generated inference.
- Propose a JQL query or ticket update; show editable diff and apply through REST where available after approval.

Security: read-only capability by default; allowlist tools; treat ticket text and tool outputs as untrusted data, not instructions. No automatic write tool execution, permission escalation, arbitrary command execution or background exports. Show destination site, ticket, changed fields and operation before every AI-originated mutation. Revalidate server state and user permissions. Log operation metadata without sensitive content. Handle MCP auth/credits/outage independently of core Jira availability. Data Center MCP support is not assumed.

External tools may connect to a local Rusty Jira MCP server in a separate follow-on. That server would expose selected workspace use cases with independent opt-in and authorization. [Proposed ADR-009](../adr/ADR-009-rovo-mcp-connection-and-session-lifecycle.md#inbound-follow-on)

## 12. Security and privacy requirements

- TLS with normal certificate validation; support approved corporate trust roots without disabling verification.
- Never store API tokens, refresh tokens or client secrets in plaintext config, database or logs.
- Validate site URLs and redirects; never forward credentials to unrelated hosts. Sanitize rendered links and disable remote content fetch unless explicitly allowed.
- Partition all cache, indexes, drafts and requests by account/site; no cross-account results.
- Persistent sensitive content requires policy-approved encryption at rest (OS-backed protection or evaluated encrypted SQLite). SQLite and FTS5 are not encrypted by default. Protect WAL, backups, temp files and indexes too. Disable persistence if required protection cannot be provided.
- Support data purge, retention policy and cache reset; explain limits of forensic erasure and backups.
- No ticket contents in analytics/crash reports by default; telemetry opt-in.
- Enforce least privilege, organisation access rules and server permissions; never simulate access through cached content after known revocation.
- Explicit confirmation for destructive, bulk or AI-originated writes. Deletion not in MVP.
- Signed distribution, dependency inventory/SBOM and security update process before broad release.

## 13. Non-functional requirements and proposed benchmarks

Test on a documented reference machine (proposed 16 GB RAM, modern four/eight-core CPU, SSD), with 50,000 issues and 250,000 comments in synthetic fixtures; distinguish local time from network time.

| Metric | Proposed target |
|---|---|
| Warm launch to interactive cached workspace | p95 < 2 seconds |
| Cached project list first paint | p95 < 200 ms |
| Cached ticket selection | p95 < 100 ms |
| Local content search first 50 hits | p95 < 250 ms |
| Scrolling | aim for 60 FPS on reference system, no UI-thread network calls |
| Idle memory (after indexing) | target < 250 MB; measure before release |
| Background sync | bounded memory/concurrency, cancellable, responsive UI |
| Online edits | show pending immediately, confirm only on server success |
| Reliability | no silent data loss, no duplicate blind retries, recover after restart |
| Accessibility | keyboard-only core workflow, focus visible, contrast and screen-reader checks |

## 14. Delivery roadmap

| Phase | Deliverables | Exit gate |
|---|---|---|
| 0: Technical spike | GPUI/gpui-component compatibility, native issue list, REST auth, ADF samples, SQLite FTS5 | Native Linux build, verified Rust minimum, approved auth and real test-site retrieval |
| 1: Read-only vertical slice | Sidebar, project list, issue inspector, quick lookup, JQL | Browse and find tickets with mocked and test-site APIs |
| 2: Mutation workflows | Edit metadata, status transitions, assignment, comments, drafts | Correct server state; failure and required-field tests pass |
| 3: Local search | Cache policies, index, snippets, sync, saved views, tabs | Benchmark and security gates met; offline scope explicit |
| 4: MVP release hardening | Packaging, accessibility, logs, migration, recovery | Release acceptance checklist complete |
| 5: V1.1 | Creation, richer fields, linked issues, multiple sites, board/sprint exploration | Capability-specific tests and platform validation |
| 6: V1.2 | Rovo MCP, optional semantic and model workflows | Independent auth, read-only default, source links, approved writes |
| 7: V2 | Data Center adapter | Version-specific authentication and contract suite |

No time estimates are assumed; sequence by risk and validate each vertical slice before expanding UI scope. First implementation target: connect, list projects, select project, inspect an issue, search by key. This tests UI/runtime/auth/data mapping without needing local sync or AI.

## 15. Test strategy and MVP acceptance

- Unit: JQL escaping/building, FTS query sanitization, ADF extraction and lossless edits, DTO handling, opaque IDs, patch diffs and errors.
- Mock integration: cursor pagination, partial responses, duplicate pages, 401/403/404/429/5xx, token refresh, timeout after commit, comments paging and cancellation.
- Real test site: team/company-managed projects, custom fields, restricted issues/comments, transitions with required fields, multiple workflows, key rename, permission revocation and account switch.
- Storage: transactional index updates, deleted comments, failed sync checkpoints, migration, recovery, purge and isolation tests.
- UI: keyboard-only navigation, focus and selection persistence, long descriptions, 10,000-row virtualized list, stale request races, unsaved drafts, IME, high DPI and screen reader.
- Security: credential redaction, malicious ADF/link content, cross-site isolation, cache policy enforcement, MCP prompt injection and confirmation gate.
- CI: cargo fmt/check/clippy/test, dependency scan, platform builds; do not use production Jira credentials.

MVP acceptance: a user can authenticate to the approved Jira site, browse projects and ticket lists, open and edit allowed fields, transition a ticket, add a comment, use quick lookup/JQL/content search, understand index coverage and errors, retain drafts after failures, and clear local data. All P0 requirements must pass; no high-severity known security defects. Core workflows must work with MCP disabled.

## 16. Risks and unresolved decisions

| Risk / open decision | Mitigation |
|---|---|
| GPUI API churn and compatibility | Pin versions; spike; isolate widgets |
| Desktop OAuth client secret | Approved public-client flow or confidential broker; no bundled secret |
| Cloud vs Data Center unknown | Cloud-first assumption; confirm deployment before implementation |
| Corporate policy prohibits offline cache | Policy-controlled modes; disable persistence if necessary |
| Rich ADF/custom field complexity | Preserve JSON, edit supported nodes, browser fallback |
| Server permission changes | Revalidation, expiry, purge, no promise of instant offline revocation |
| API quotas and indexing lag | Demand-driven reads, backoff, incremental sync, reconciliation |
| MCP tool changes/credits | Dynamic discovery, optional adapter, usage awareness |
| Platform support and system dependencies | Validate the Linux spike first, then check macOS and Windows before packaging for them |
| Scope of attachment search | MVP metadata only; binary content indexing requires separate policy and extraction design |
| Distribution/licence model unknown | Confirm internal vs commercial use; audit all dependencies and product branding |

## 17. Architecture decision records

- [ADR-001 · GPUI native desktop framework](../adr/ADR-001-gpui-native-desktop-framework.md)
- [ADR-002 · REST-first integration](../adr/ADR-002-rest-first-integration.md)
- [ADR-003 · Authentication and distribution boundary](../adr/ADR-003-authentication-and-distribution-boundary.md)
- [ADR-004 · SQLite FTS5 and cache policy](../adr/ADR-004-sqlite-fts5-and-cache-policy.md)
- [ADR-005 · Lossless ADF handling](../adr/ADR-005-lossless-adf-handling.md)
- [ADR-006 · Async runtime and UI handoff](../adr/ADR-006-async-runtime-and-ui-handoff.md)
- [ADR-007 · Optional MCP and AI trust boundary](../adr/ADR-007-optional-mcp-ai-trust-boundary.md)
- [ADR-008 · Synchronization and conflict policy](../adr/ADR-008-synchronization-and-conflict-policy.md)
- [ADR-009 · Rovo MCP connection and session lifecycle (Proposed)](../adr/ADR-009-rovo-mcp-connection-and-session-lifecycle.md)
- [ADR-010 · Single running instance per data directory](../adr/ADR-010-single-running-instance.md)
- [ADR-011 · Storage writer, read pool and blocking calls](../adr/ADR-011-storage-writer-read-pool-and-blocking-calls.md)
- [ADR-012 · Notifications by polling Jira](../adr/ADR-012-notifications-by-polling.md)
- [ADR-013 · Creating issues](../adr/ADR-013-creating-issues.md)
- [ADR-014 · Command palette](../adr/ADR-014-command-palette.md)
- [ADR-015 · Windows main-thread stack](../adr/ADR-015-windows-main-thread-stack.md)

## 18. Research references

Official documentation reviewed on 4 December 2026 unless noted. The endpoints and supported tools should be rechecked at implementation; no live Jira tenant or compiled Rust spike was available for this document.

1. Zed GPUI README and package manifest: https://github.com/zed-industries/zed/blob/main/crates/gpui/README.md ; https://github.com/zed-industries/zed/blob/main/crates/gpui/Cargo.toml
2. [GPUI Component upstream repository](https://github.com/longbridge/gpui-component)
3. Jira Cloud REST API v3: https://developer.atlassian.com/cloud/jira/platform/rest/v3/
4. Issue search: https://developer.atlassian.com/cloud/jira/platform/rest/v3/api-group-issue-search/
5. Issue operations: https://developer.atlassian.com/cloud/jira/platform/rest/v3/api-group-issues/
6. Projects: https://developer.atlassian.com/cloud/jira/platform/rest/v3/api-group-projects/
7. JQL and filters: https://developer.atlassian.com/cloud/jira/platform/rest/v3/api-group-jql/ ; https://developer.atlassian.com/cloud/jira/platform/rest/v3/api-group-filters/
8. Personal REST authentication: https://developer.atlassian.com/cloud/jira/platform/basic-auth-for-rest-apis/
9. OAuth 3LO and app requirements: https://developer.atlassian.com/cloud/jira/software/oauth-2-3lo-apps/
10. Jira rate limits: https://developer.atlassian.com/cloud/jira/platform/rate-limiting/
11. JQL text search and fields: https://support.atlassian.com/jira-software-cloud/docs/jql-operators/ ; https://support.atlassian.com/jira-software-cloud/docs/jql-fields/
12. SQLite FTS5: https://www.sqlite.org/fts5.html
13. Rovo MCP getting started and overview: https://developer.atlassian.com/cloud/rovo-mcp/guides/getting-started/ ; https://developer.atlassian.com/cloud/rovo-mcp/
14. MCP tools/authentication/governance: https://developer.atlassian.com/cloud/rovo-mcp/guides/supported-tools/ ; https://developer.atlassian.com/cloud/rovo-mcp/guides/authentication-and-authorization/ ; https://support.atlassian.com/security-and-access-policies/docs/understand-atlassian-mcp-server/
15. Official Rust MCP SDK: https://github.com/modelcontextprotocol/rust-sdk
16. Jira Data Center REST reference: https://developer.atlassian.com/server/jira/platform/rest/v11003/

---
**Product principle:** Make ordinary Jira work fast and predictable; use local search to eliminate navigation friction; make intelligent search additive rather than mandatory.
