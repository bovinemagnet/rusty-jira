# ADR-005: Lossless Atlassian Document Format (ADF) Handling

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Jira Cloud REST API v3 represents descriptions and comments as Atlassian Document Format (ADF) JSON containing rich nodes, tables, mentions, smart links, media, and third-party extensions. Round-tripping ADF through Markdown silently destroys unsupported nodes and attributes.

## Decision
Implement `crates/adf` with three distinct layers:
1. **Lossless AST (`AdfDocument`)**: preserves original JSON structure, attributes, marks, and unknown node variants verbatim.
2. **Rendering Model (`AdfRenderBlock` / `AdfRenderInline`)**: projects ADF into safe UI primitives (headings, paragraphs, lists, code blocks, blockquotes, tables, mentions, sanitized links, and explicit placeholders for unsupported media/extensions).
3. **Plain-Text Extraction**: separate read-only extractor for SQLite FTS5 indexing.

Edits only mutate supported nodes or append safe blocks while preserving untouched nodes, backed by lossless round-trip fixture and property tests. Documents containing unsupported structures can be opened in Jira in the browser.

## Consequences
- Prevents silent corruption of rich Jira tickets.
- Separates search indexing from UI rendering and editing.

## Test reference

AdocFoundry keeps source text authoritative and tests that edits preserve untouched content. Use the same test invariant for ADF JSON nodes, attributes and marks outside the edit, including unknown structures. [AdocFoundry round-trip test](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adoc-model/tests/roundtrip.rs#L327-L343)
