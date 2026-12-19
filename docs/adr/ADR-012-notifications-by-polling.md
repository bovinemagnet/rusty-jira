# ADR-012: Notifications by Polling Jira

- **Status:** Accepted
- **Date:** 2026-12-08

## Context

[#32](https://github.com/bovinemagnet/rusty-jira/issues/32) asks Rusty Jira to tell the signed-in user when someone else changes an issue they care about: an assignment, a mention, a comment, a status change or another edit. Jira Cloud has no push channel a desktop client can use. Webhooks need a public HTTPS endpoint registered by an app or an administrator, which a desktop client cannot provide. Jira's own notification feed has no public REST API. So the client has to ask Jira what changed, at an interval, without exceeding the site's rate limits or keeping more on disk than the cache policy allows ([ADR-004](ADR-004-sqlite-fts5-and-cache-policy.md)).

The first pull request covers issues the user is assigned to, reported or watches. Desktop alerts, more Settings, the first-connect prompt and an app-icon badge followed in later pull requests; saved-view and favourite-project sources are covered by the decision update of 2026-12-18.

## Decision

- **What is checked.** One enhanced JQL search ([ADR-002](ADR-002-rest-first-integration.md)) per check:
  `(assignee = currentUser() OR reporter = currentUser() OR watcher = currentUser()) AND updated >= -Nm ORDER BY updated DESC`.
  It asks only for `summary`, `assignee`, `reporter`, `created` and `updated`, reads at most 4 pages of 50 issues, and caches none of them. For each issue found, the check reads the newest changelog page (`GET /issue/{key}/changelog`, which is oldest first, so it reads the last page using `total`) and the 20 newest comments (`GET /issue/{key}/comment?orderBy=-created`).
- **Window and cutoff.** `N` is the whole minutes since the last complete check, by the local clock, plus a 5-minute overlap, capped at 24 hours. An event counts only if it is newer than the checkpoint's `seen_through` (the newest Jira `updated` time seen) less 5 minutes, or than the issue's existing notification, whichever is later. The overlap absorbs clock skew between the device and Jira and indexing delay in search, and the cutoff stops the overlap repeating notifications.
- **First check.** The first check on a site only records a checkpoint. There is no backfill of older activity, so connecting does not produce a burst of old notifications.
- **Detection.** Detection is a pure function of the issue, its recent history and comments, the user's account ID and the cutoff:
  - the assignee changed to the user: *Assigned to you*; from the user: *Unassigned from you*;
  - a status change: *Status changed*, with "Status: from → to";
  - a comment: *Commented*, and *Mentioned you* if its ADF has a `mention` node whose `attrs.id` is the user's account ID;
  - a description change whose new text gains `[~accountid:<user>]`: *Mentioned you*;
  - any other field: *Updated*, naming the fields;
  - an issue created since the cutoff, assigned to the user and reported by someone else: *Assigned to you*.

  The user's own changes are ignored. The newest event gives the notification's actor and time.
- **One notification per issue.** Kinds accumulate while a notification is unread. New activity on a notification that has been read makes it unread again and marks it *Updated since read*. Opening an issue from the panel marks it read.
- **Checkpoint.** The checkpoint advances only after a complete pass. An issue that answers 403 or 404 is skipped. A rate limit or any other failure stops the check, keeps the notifications already found and leaves the checkpoint where it was, so the next check covers the same window.
- **Scheduling.** Checks run in the background from the time a site has loaded: at once, then every interval chosen in Settings › Notifications (1 minute by default, never less than 30 seconds). After a failure the wait doubles each time, up to 15 minutes, and after a rate limit it is never shorter than Jira's `Retry-After` (`send_read` already retries a 429 a bounded number of times first). A failure is shown in the panel, not as an error banner. Checks never overlap, and none runs offline or in the demo workspace. Results are dropped if the session changed while a check ran.
- **Storage.** Notifications are kept per site and account in a `notifications` table, newest 200 (and, since #149, separately the newest 100 that only a saved search or favourite project brought in), with the checkpoint in `notification_checkpoints`. Both are scoped by `TenantKey`, and are removed with the rest of the site's data on sign-out. A notification holds the issue key and summary, the kinds, the actor, a short detail (a status change or field names) and timestamps, never comment or description text. With the cache policy `Disabled`, and in the demo workspace, notifications are kept in memory only.

## Rate-limit cost

At the default interval a quiet site costs one search request a minute. Each issue that changed costs two more requests in that check (its changelog and its comments), or three when its changelog has more than 100 entries and the newest page has to be read separately. A check is bounded at 4 search pages plus 200 × 3 = 604 requests, before `send_read`'s bounded retries of a 429, and only after a long gap, such as the device sleeping for a day, does a check come close to it. Longer intervals in Settings cut the cost in proportion.

## Sources and caveats

The endpoints, `nextPageToken` paging, the changelog's oldest-first order with `total` and `isLast`, its items' `from` and `to`, and `orderBy=-created` for comments were checked against the published REST v3 OpenAPI specification. The ADF `mention` node and its required `attrs.id` were checked against the ADF JSON schema. `watcher = currentUser()` is listed among the fields of Atlassian's Jira Cloud JQL reference.

- Relative minutes (`updated >= -Nm`) are documented for Jira Server and Data Center and widely used on Cloud, but the Cloud JQL page does not state them explicitly.
- The `[~accountid:…]` form of a mention in a description's changelog text is not documented. Detection of description mentions depends on it; comment mentions use the ADF and do not.
- Because each check reads at most 200 issues, and the window is capped at 24 hours, activity beyond either bound is not reported.

## Decision update: desktop alerts and pausing (2026-12-08)

- **Alerts.** New activity can raise a desktop alert through gpui's system notifications (`App::show_system_notification`), one per issue, tagged with the issue key so later activity on the issue replaces its alert. Clicking an alert opens the issue, but only if it is among the current site's notifications. Leaving a site withdraws the alerts posted for it.
- **What raises one.** A check reports the activity it kept with the kinds that check found, not every kind gathered while the notification was unread, so an alert names only what is new. A check stopped by a failure still reports what it kept, since the next check will not find it again. The panel lists every kind; Settings › Notifications chooses which kinds raise an alert (assigned, which includes unassigned; mentions; comments; status changes; other updates). When an issue's new activity includes a kind left out, its alert names only the kinds chosen and shows no detail or actor, which may describe the change left out.
- **Content.** Alerts can appear on a locked screen, so Settings chooses what they show: the issue key and the kinds only; the key, summary and what changed (the default); or all of that and who changed it. Alert text is never logged.
- **Asking first.** Desktop alerts are off until the user turns them on. The first time a live site loads online, a non-modal bar asks; asking is recorded as off, so the bar shows once per site and ignoring it leaves alerts off. The demo workspace never asks.
- **Availability.** gpui shows macOS notifications only for an app run from its `.app` bundle, and the release ships a bare binary. Where alerts cannot show, Rusty Jira neither asks nor posts, and Settings says why. Delivery by a real operating system has not yet been verified on any platform; only gpui's test platform, which records the alerts posted, has been exercised. A notification permission denied in the operating system cannot be detected, so turning alerts on may show nothing. The app sets its identity (`App::set_app_identity`) at start-up, which Windows needs for notifications.
- **Pausing.** Notifications can be paused for an hour, until the next 08:00 (local time; a day later if that time does not exist), or until resumed. Every Settings › Notifications option, the pause included, is kept per site and account. While paused, the check loop sends no checks and leaves any back-off as it is, and no alerts are posted. After the pause the next check covers the time since the last complete check, so activity during a pause of up to 24 hours is caught up, and may raise several alerts at once.

## Decision update: only changes that count as updates (2026-12-11)

[#33](https://github.com/bovinemagnet/rusty-jira/issues/33) decided that an issue is *updated* only by a meaningful change, and that this means the same for notifications as for highlights in lists. The rule above, that any other field is *Updated*, is replaced by one list, `UPDATE_FIELDS`: status, assignee, priority, summary, description, resolution, fix versions and due date. Comments, mentions and assignments are reported as before. A change to anything else, such as rank, labels, components, watchers, logged work or a custom field, is neither reported nor taken as an issue's newest change. Fields are matched by the changelog's `fieldId`, because the names it shows differ (`Fix Version` for `fixVersions`).

What a check reads about an issue the user has opened is also recorded for the lists ([ADR-004](ADR-004-sqlite-fts5-and-cache-policy.md)), which then need not read it again.

## Decision update: saved searches and favourite projects (2026-12-18)

[#149](https://github.com/bovinemagnet/rusty-jira/issues/149) lets the user turn the bell on for a saved search or a favourite project, so the panel also reports what others change there, not only on issues the user is assigned to, reported or watches.

- **Sources and their search.** Each enabled source adds one search to a check: `(filter) AND updated >= -Nm ORDER BY updated DESC`, where `N` is the minutes since the last complete check, as for "For you". A saved search's filter is its JQL alone, with its own trailing `ORDER BY` removed, which matches what the view shows when opened. A favourite project's filter is `project = "KEY"`. The issues found are read for their changes as "For you" issues are.
- **One page of 20 per source.** A source's search asks for one page of 20 issues, newest first. Further matches in the window are not reported, and the check still counts as complete, so a busy project cannot hold back the checkpoint for "For you". This trades coverage of a very busy source for a bounded cost.
- **A cap of 10 sources.** At most 10 sources can be on at once. Each issue found costs two or three reads, as above (its changelog, a second changelog page when the history is long, and its comments), so the worst case per source is 1 search + 20 issues × 3 reads = 61 requests, and 10 × 61 = 610 requests per check more than today's, before retries of a 429; an issue found by several searches is read once. A quiet source costs one search.
- **A source Jira refuses.** A search answered with a validation error or a 400, typically a saved search whose JQL is no longer valid, is skipped for that check. The check goes on and stays complete, and the panel's status line names the source. Any other failure of a source's search, such as a rate limit, a server error or a lost connection, stops the whole check like any other failure: the issues the searches found are not read, nothing is kept and the checkpoint stays, so the "For you" check waits for the next one too.
- **A source that no longer exists** (the saved search was deleted, or the project is no longer a favourite) is not searched. It stays in Settings, marked as no longer available, until turned off, and still counts towards the cap. Unfavouriting a project in the app also turns its source off.
- **One notification per issue.** An issue matched by several sources is stored and shown once, in the first section in panel order: For you, favourite projects (by key), then saved searches. Within a section, unread notifications come first. Section headers show only when the panel holds more than one section, and collapsing one lasts for the session. Sources accumulate while a notification is unread; new activity on a read one starts again from that check's sources.
- **New issues.** An issue someone else creates is reported by "For you" only if it is assigned to the user, and a new issue has no changelog or comments, so a source would never report it. A new kind, `Created`, covers an issue created after the cutoff by someone other than the user. It applies to "For you" too, so an issue created assigned to the user gets both `Assigned` and `Created`. Settings › Notifications offers it as `New issues`, on by default. Other changes that bring an issue into a saved search, such as a label, are not reported, as for "For you" ([#33](https://github.com/bovinemagnet/rusty-jira/issues/33)).
- **Desktop alerts per source.** Alerts for a saved search or a favourite project are off by default and chosen per source; a source raises an alert only when its own switch is on. The kinds and detail settings above apply to them unchanged.
- **The notifications kept.** "For you" notifications and those only a source brought in are kept to separate limits: the newest 200 of the first (`NOTIFICATIONS_KEPT`, as before) and, apart from them, the newest 100 of the second (`SOURCE_NOTIFICATIONS_KEPT`). A busy source cannot push out the user's own, and a full "For you" list cannot stop a source's new notifications from being kept. A notification matched by "For you" and a source counts as "For you". Migration `0006_notification_sources.sql` adds `notifications.for_you` (default 1), and each write trims both groups in the same transaction. Notifications stored before this change have no sources and load as "For you".
- **Nothing changes with every source off.** A check then sends exactly the requests it sent before.

## Decision update: the unread count on the app icon (2026-12-19)

[#150](https://github.com/bovinemagnet/rusty-jira/issues/150) shows the bell's unread count on the app's dock or taskbar icon, with a setting that is on by default. GPUI 0.3.11 has no API for it.

- **Where it lives.** `ui` decides the count and passes each change to an `AppBadge` trait; `desktop` implements the trait for each platform (`crates/desktop/src/app_badge.rs`). The count is brought up to date whenever the workspace's state changes rather than when it is drawn, as a minimised window may not be drawn.
- **No `unsafe` code.** macOS uses `NSDockTile` through `objc2-app-kit`, whose calls for this are safe. Linux sends the Unity `LauncherEntry` signal through `zbus`, from its own thread so that a slow session bus cannot hold up the window. GPUI already depends on both crates.
- **Windows shows nothing for now.** The taskbar overlay (`ITaskbarList3::SetOverlayIcon`) is an `unsafe` COM call, which the workspace lint forbids. The WinRT badge API needs none, but whether Windows shows its badge for an app without package identity has to be tried on Windows first.

## Consequences

- Notifications arrive within one interval of the change while checks succeed, not at once.
- Polling costs requests even when nothing changed; the interval is the user's control over that cost.
- After 24 hours without a complete check, older activity is not reported.
- Notifications kept in memory, for `Disabled` and the demo, are forgotten when the app quits.
