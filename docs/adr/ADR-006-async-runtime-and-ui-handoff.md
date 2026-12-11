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

## Decision update: following the requests to Jira (2026-12-12)

The status bar's lights ([#46](https://github.com/bovinemagnet/rusty-jira/issues/46)) need values that change many times a second and have no single request to belong to, so they do not follow the pattern above:

- **Where it comes from.** `JiraCloudClient` counts its requests and reads the rate-limit headers of every answer into a `JiraStatus`, plain data in `domain`. A request is counted for as long as its guard is held, so one that is cancelled or superseded stops counting at once.
- **How it arrives.** `JiraGateway::status` gives a `tokio::sync::watch` receiver, or `None` for a gateway that sends nothing, such as the demo's. `domain` depends on Tokio for this type only. A receiver always reads the latest status, so a slow screen skips changes rather than queueing them.
- **Which site.** The receiver belongs to one client. `WorkspaceService::jira_status` gives the active session's, and the screen asks again after each change of site and drops the old one. There is no generation to check, as an old client can only change its own status. Requests sent before a client becomes the session's, while connecting, are counted but not shown live.
- **Drawing.** The screen is drawn again only when a light changes, not for each request. The blink has one timer, which starts with the first request and ends within 400 ms of the last. No timer waits for an amber light to lapse, so it goes out when the screen is next drawn after the five minutes.
- **Rate limits.** Only an HTTP 429 counts as a limit reached. Jira's headers that begin `Beta-` or `X-Beta-` describe limits it does not enforce, so only the quotas are read from them, and for information. A quota is near when Jira reports under a fifth of it left; the limit per second never is, as it is full again a second later. See [Atlassian's rate limiting page](https://developer.atlassian.com/cloud/jira/platform/rate-limiting/), read on 2026-12-12.
