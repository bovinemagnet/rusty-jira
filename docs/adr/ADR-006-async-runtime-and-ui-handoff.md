# ADR-006: Async Runtime and UI Handoff

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
GPUI runs its own UI event loop and entity graph on the main thread, whereas HTTP (`reqwest`), sync schedulers, and cancellation use Tokio, and SQLite operations are synchronous/blocking.

## Decision
Run a multi-threaded Tokio runtime in `crates/desktop`. Isolate SQLite work behind a dedicated writer and bounded read workers. Deliver typed results via GPUI's foreground executor. Cancel superseded selection and search requests and tag each request with a monotonic generation. Check the generation before updating UI state so late results are discarded even if cancellation races with completion.

## Consequences

- Keep network and SQLite calls off the GPUI UI thread. Measure scrolling and interaction latency during background work.
- Verify that a late success or failure from an earlier request leaves the current selection or search intact.
- The writer, read pool and keyring calls are described in [proposed ADR-011](ADR-011-storage-writer-read-pool-and-blocking-calls.md).

## AdocFoundry reference

AdocFoundry runs image decoding in the background and checks the load generation before updating the GPUI entity. Its headless test delivers an older result after a newer load starts. Follow that pattern for issue selection and search, and exercise it through Rusty Jira's Tokio and SQLite handoff. [GPUI entity update](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adocfoundry/src/image_view.rs#L166-L190) · [Late-result test](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adocfoundry/src/ui_tests.rs#L6422-L6458)
