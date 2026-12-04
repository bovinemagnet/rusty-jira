# ADR-006: Async Runtime and UI Handoff

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
GPUI runs its own UI event loop and entity graph on the main thread, whereas HTTP (`reqwest`), sync schedulers, and cancellation use Tokio, and SQLite operations are synchronous/blocking.

## Decision
Run a multi-threaded Tokio runtime inside the composition root (`crates/desktop`), isolate SQLite operations behind a dedicated single-writer/bounded-worker boundary, and bridge results into GPUI via typed channels/futures scheduled on GPUI's foreground executor. Tag every selection and search request with a monotonic generation counter so stale responses are discarded before touching UI state.

## Consequences
- Zero network or SQLite calls on the GPUI UI thread (preserving 60 FPS scrolling).
- Eliminates stale-request race conditions during rapid keyboard navigation.
