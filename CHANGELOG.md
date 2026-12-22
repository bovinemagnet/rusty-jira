# Changelog

All notable changes to Rusty Jira are recorded in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-23

### Added

- **Notifications for saved searches and favourite projects** ([#149](https://github.com/bovinemagnet/rusty-jira/issues/149)):
  the bell can be turned on for a saved search or a favourite project, from its sidebar row, the
  project menu or Toggle notifications for this view, and in Settings › Notifications. The panel
  groups notifications into sections (For you, favourite projects, saved searches), and an issue
  found by several sources is listed once. Each source checks one page of its 20 newest changed
  issues, and at most 10 sources can be on. A source Jira refuses is skipped and named in the
  panel. Desktop alerts are off by default for each source. A new `Created` kind, with a
  `New issues` alert option, reports issues others create. The newest 200 "For you" notifications
  are kept as before and, separately, the newest 100 that come only from a source. With every
  source off, checks are unchanged.
- **Unread count on the app icon** ([#150](https://github.com/bovinemagnet/rusty-jira/issues/150)):
  the Dock icon on macOS, and the app's icon on Linux docks that follow the Unity `LauncherEntry`
  API, show how many notifications are unread and clear at zero. Settings › Notifications › Show
  unread count on the app icon turns it off. Windows does not show it yet.
- **The cache is encrypted** ([#35](https://github.com/bovinemagnet/rusty-jira/issues/35)):
  the local cache, its search index and its `-wal` file are encrypted with SQLCipher. The key is
  32 random bytes kept in the operating system's credential store, never in the cache folder.
  An existing plaintext cache is converted on the first start, checked, and its plaintext file is
  overwritten with zeros and removed. If the conversion fails for a reason that does not show the
  old cache is damaged, such as a full disk or a permission error, nothing is removed: the app
  runs without saving to disk and tries again at the next start. Only an old cache found damaged
  is replaced with a new one, and its saved sites' tokens removed. Overwriting is best effort on
  SSDs and copy-on-write file systems. The cipher settings are pinned to SQLCipher 4's.
- **Not saving to disk**: when the credential store is unavailable, does not answer within
  30 seconds or cannot keep the key, or the cache from an earlier version could not be converted,
  the app runs on an in-memory cache and leaves any cache on disk alone. The status bar shows
  "Not saving to disk" with the reason, and Help explains it. Signing in to a Jira site is
  refused for the rest of that session.
- **About Rusty Jira** (Help menu, command palette, and the app menu on macOS): shows the
  version and the app's licence, then the third-party licence notices, every open-source
  library the app is built from with its licence's full text. The same notices,
  `THIRD-PARTY-LICENSES.txt`, ship in the Linux and Windows archives and in the macOS app. They
  are generated with cargo-about from `packaging/about.toml`, and the packaging tests fail when
  a dependency change leaves them out of date.
- **Documentation site**: the user and developer guides are at
  <https://bovinemagnet.github.io/rusty-jira/>.
- **Continuous integration**: on every pull request, the tests run on macOS, Linux and Windows,
  and formatting, clippy, a check with every feature, `cargo deny` and the packaging tests run on
  Ubuntu.

### Changed

- **New issues raise desktop alerts** ([#149](https://github.com/bovinemagnet/rusty-jira/issues/149)):
  the new `Created` kind is reported for "For you" too, and its `New issues` alert option is on by
  default, even where you had limited the kinds that raise alerts. You may therefore see alerts
  for issues others create, such as one created assigned to you. Turn `New issues` off in
  Settings › Notifications to stop them.
- **Unread notifications first**: the notifications panel, including the single "For you" list,
  now shows unread notifications first, then the newest.
- **Windows main-thread stack** ([#153](https://github.com/bovinemagnet/rusty-jira/issues/153),
  ADR-015): the Windows executable reserves 8 MiB of stack for its main thread, where GPUI draws,
  as macOS and Linux give it, in place of Windows' 1 MiB, which a debug build's drawing outgrows.

## [0.1.0] - 2026-12-17

### Added

- **Install on macOS with Homebrew** ([#176](https://github.com/bovinemagnet/rusty-jira/issues/176)):
  the macOS release is now `Rusty Jira.app` in a DMG for Apple silicon, signed with a Developer
  ID and notarised when the release has the signing secrets, in place of the bare binary in a
  tarball. `brew install --cask bovinemagnet/tap/rusty-jira` installs it into `/Applications`.
  Desktop notifications work from the app, which they did not from the bare binary.
- **Alerts when Jira refuses requests or cannot be reached** ([#46](https://github.com/bovinemagnet/rusty-jira/issues/46)):
  when the activity or connection light turns amber or red, or from amber to red, a bar under
  the title bar says why. It keeps up as the light eases and goes when the light is back to
  normal. If Jira rejected the sign-in, its
  **Sign in again** button opens the connection form. Settings › Notifications can also show these
  as desktop alerts; that is off at first, and pausing notifications pauses them too.
- **See when Rusty Jira is talking to Jira** ([#46](https://github.com/bovinemagnet/rusty-jira/issues/46)):
  a new light at the left of the status bar blinks green while requests are sent, background
  checks and syncs included. It turns amber when a rate limit is near or was reached in the last
  few minutes, and red while Jira is refusing requests because of one. Hovering over it shows the
  requests under way, what Jira has reported about its limits and what the app has counted this
  hour. Settings › Appearance stops the blinking.
- **The connection light shows problems** ([#46](https://github.com/bovinemagnet/rusty-jira/issues/46)):
  it turns red, and says why, when Jira rejects the sign-in, cannot be reached or is unavailable,
  or something else answers for it, until a request succeeds. Before, it stayed green. It is off while the workspace loads or
  connects.
- **Highlight issues others have updated** ([#33](https://github.com/bovinemagnet/rusty-jira/issues/33)):
  an issue you have opened now has a light amber row and an UPDATED marker in every list once
  someone else changes its status, assignee, priority, summary, description, resolution, fix
  versions or due date, or comments on it, until you open it again or mark the list as seen.
  Settings › Appearance turns it off.
- **Highlight new issues in lists** ([#33](https://github.com/bovinemagnet/rusty-jira/issues/33)):
  an issue created since you first viewed a list now has a light blue-green row and a NEW marker
  there until you open it, from anywhere. **Mark all as seen**, above the list and in the View
  menu, clears the list shown. Nothing is highlighted the first time you view a list. Settings ›
  Appearance turns highlighting off, shows only the tint or only the marker, or also clears it
  after 7 or 30 days.
- **Zebra stripes in long lists** ([#34](https://github.com/bovinemagnet/rusty-jira/issues/34)):
  every other row of the issue list, the releases and a release's issues, the Hierarchy tree and
  content search results is now lightly shaded. The stripes stay even after filtering, sorting
  and loading more, and a selected row keeps its own colour. Settings › Appearance turns them
  off or makes them stronger.
- **Open in Jira from tabs, issue rows and the keyboard**
  ([#29](https://github.com/bovinemagnet/rusty-jira/issues/29)): `Ctrl/Cmd+Shift+O`, Go › Open in
  Jira, and `Ctrl/Cmd`+click on a row, a tab or the issue panel's key open the issue in your
  browser. Row and tab menus, and a right-click on **Open in Jira ↗**, also offer its parent, its
  project and the project's boards, which are read from Jira Software when first asked for. A
  tab's menu can now also pin the tab, so closing other tabs leaves it open, show the issue in
  Hierarchy or the issue list, and copy its key, link, or key and summary.
- **Filter a project's issues by assignee** ([#5](https://github.com/bovinemagnet/rusty-jira/issues/5)):
  the **Assignee** chip beside Status and Type steps through anyone, the issues assigned to you
  and the unassigned ones, as do View › Assigned to me and View › Unassigned issues. It works
  with the view, the other chips and the sort, stays on in other projects until turned off or the
  app closes, and filters cached issues offline. An empty list says whose issues it looked for.
  At the default window size a project list's chip row now takes two lines, so the filter box
  stays wide enough for its placeholder; other lists keep one line.
- **Resize the issue list's columns** ([#4](https://github.com/bovinemagnet/rusty-jira/issues/4)):
  drag the handle at the edge of the KEY, STATUS or UPD. heading to resize that column, or
  double-click it to restore the column's width; dragging never sorts. SUMMARY takes the width
  left over, and the rows stay in line with the headings. View › Widen and Narrow key, status
  and updated column do the same from the keyboard, and View › Reset layout restores the
  columns too. The widths are saved with the pane widths and follow Settings › Layout, which
  can hide a column dragged past its minimum.
- **Reopen the last session's issue tabs, and close several at once**
  ([#55](https://github.com/bovinemagnet/rusty-jira/issues/55)): the tabs open when the app
  closes come back on the next start, in order and with the same tab active, for each site and
  account. Only the active tab's issue loads at start; the others load when first chosen. Up to
  20 tabs are kept. Tabs whose issues are gone are dropped with one notice. A tab's context menu,
  opened by right-clicking it or with `Shift+F10` after Go › Tabs, closes it, the other tabs, those
  to its left or right, or all of them; View › Close all tabs and `Ctrl/Cmd+Shift+W` close all.
  Tabs with unsaved edits are closed only after one question that names them all.
- **Sort the issue list by its column headings** ([#4](https://github.com/bovinemagnet/rusty-jira/issues/4)):
  choose a heading to sort a project's issue list or My Work by key, type, summary, status,
  priority, assignee or updated, and choose it again to reverse it. The sorted heading shows ▲ or
  ▼, and View › Sort by offers the same from the keyboard. The list is read again from Jira in
  that order, keeping the selected issue, and the **Sort** button stays in step. Offline, status,
  priority and type cannot be sorted from the cache, so their headings are unavailable and a list
  sorted by one is listed by updated instead, with a message. The type, priority and assignee
  columns have headings (**T**, **P** and **A**) and are slightly wider.
- **Sort saved views, typed JQL, Recent and Favourites, and remember each list's sort**
  ([#4](https://github.com/bovinemagnet/rusty-jira/issues/4)): a heading sorts a saved view or
  typed JQL query by replacing its trailing `ORDER BY`, leaving the view as saved unchanged; when
  the `ORDER BY` cannot be found safely, or Jira does not accept the new order, the list keeps its
  own order and says why. Recent and Favourites are sorted on this device by key, summary,
  assignee or updated. View › Sort by own order puts these lists back in their own order. Each
  view's sort is remembered, including after a restart; Settings › Issue list offers one sort for
  all lists or none, and can keep saved views and typed queries in their own order.
- **Favourite projects** ([#3](https://github.com/bovinemagnet/rusty-jira/issues/3)): right-click
  a project in the sidebar, or press `Shift+F10` on it, to add it to or remove it from the
  favourites, which are listed under a new **Favourites** section above **Projects** and marked
  with ★. They are kept on this device for each site and account. Projects starred in Jira are
  listed there too, marked **Jira**: Jira's REST API can read a star but not change one, so the
  menu says to change it in Jira. Under the `Disabled` cache policy, where no project is stored,
  the app says a favourite cannot be kept rather than showing one that is not saved.
- **Favourite issues** ([#3](https://github.com/bovinemagnet/rusty-jira/issues/3)): add an issue
  to the favourites, or remove it, from its row's menu, the issue panel's **Favourite** button or
  `Ctrl/Cmd+D`. My Work › Favourites updates at once, selecting the next row when one is removed.
  A favourite it cannot list is named under **Not available**, saying whether Jira did not
  return it or it could not be read, and can be removed there or with Edit › Remove favourites
  Jira no longer has. The demo workspace starts with two favourite issues.
- **The last view reopens on start** ([#6](https://github.com/bovinemagnet/rusty-jira/issues/6)):
  a project's issue list with the same preset (All issues, In progress or Open bugs), its
  Releases or Hierarchy, My Work, or a saved view, with that project expanded in the sidebar.
  Each site and the demo workspace remember their own. If the project or saved view is no
  longer there, the app opens the first project, with no error. Recent, Favourites and typed
  JQL queries are not reopened; the view before them is.
- **New issue** ([#107](https://github.com/bovinemagnet/rusty-jira/issues/107), ADR-013): right-click
  a project in the sidebar, or press `Ctrl/Cmd+N` (File › New issue…) for the project on screen.
  The form lists the project's issue types from Jira's create metadata and asks for the chosen
  type's required fields; missing fields and Jira's field errors are shown against the fields.
  `Ctrl/Cmd+Alt+Up`/`Down` change the type and `Ctrl/Cmd+Alt+Left`/`Right` the priority, and
  `Ctrl/Cmd+Enter` creates the issue, which opens in a tab. What is typed is kept as the project's
  draft when the form is closed, offline or if creating fails. A create Jira does not confirm is never sent again: the
  project is searched for it first. The demo workspace can create issues too.
- **New child issue / Add sub-issue** from Hierarchy ([#107](https://github.com/bovinemagnet/rusty-jira/issues/107)):
  right-click a tree row or graph card, or press `Shift+F10` or the Menu key on the selected
  node. Only the types one hierarchy level down are offered, the parent is sent with the issue,
  and the new issue is selected under its parent. Drafts are kept per parent.
- **The New issue form from the keyboard** ([#107](https://github.com/bovinemagnet/rusty-jira/issues/107)):
  `Tab`/`Shift+Tab` move between its fields, including out of the description, and `Left`/`Right`
  choose a value in an extra required choice field, so an issue of any type can be created
  without the mouse.
- **The sidebar's projects from the keyboard** (`Ctrl/Cmd+Shift+E`, Go › Projects,
  [#107](https://github.com/bovinemagnet/rusty-jira/issues/107)): `Up`/`Down` move between
  projects, `Enter` opens one, `Shift+F10` or the Menu key opens its menu (New issue…), and `Esc`
  gives focus back. A hidden sidebar is shown first.
- **Command palette** (`Ctrl/Cmd+Shift+P`, View › Command palette…, ADR-014): lists every menu
  command with its shortcut, narrowed by the words typed. `Up`/`Down` choose and `Enter` runs the
  command from where focus was, so New issue and the rest are reachable by name
  ([#107](https://github.com/bovinemagnet/rusty-jira/issues/107)).
- **Link issue…** on an issue row's menu and a Hierarchy node's menu ([#107](https://github.com/bovinemagnet/rusty-jira/issues/107)):
  choose the relation from the site's link types ("blocks", "is blocked by", …) with
  `Ctrl/Cmd+Alt+Up`/`Down`, find the other issue by key or summary, and press `Ctrl/Cmd+Enter`.
  Both issues are read back, so the inspector and the hierarchy show the link. Disabled offline
  and without the Link Issues permission, saying why. A link Jira does not confirm is never sent
  again: the issue is read first. The demo workspace can link issues too.
- Pushing a version tag builds release binaries for Linux x86_64, macOS on Apple silicon and
  Windows x86_64, and publishes them as a GitHub release with checksums
  ([#1](https://github.com/bovinemagnet/rusty-jira/issues/1)).
- **Full resync** (View › Full resync, `Ctrl/Cmd+Shift+R`) lists the projects again and re-reads
  every issue of the active project, removing from this device the projects and issues Jira no
  longer has, instead of waiting for the weekly reconcile
  ([#22](https://github.com/bovinemagnet/rusty-jira/issues/22)).
- The Releases timeline fills its pane and can be zoomed and panned
  ([#9](https://github.com/bovinemagnet/rusty-jira/issues/9)). Zoom in and out through Year,
  Quarter and Month (`Ctrl/Cmd+=`, `Ctrl/Cmd+-`), fit every release (`Ctrl/Cmd+0`), zoom to the
  selected release (`Ctrl/Cmd+9`, double-click its bar, or right-click its bar or row) and pan with
  `Left` and `Right`, the scroll wheel or by dragging; `Ctrl/Cmd` and the scroll wheel zoom around
  the pointer. Today centres the timeline on today. Date labels follow the zoom and show the year
  where it changes. While zoomed, the list shows only the releases with dates in view. **Focus
  timeline** (`Ctrl/Cmd+Shift+T`) hides the Release Detail pane to give the timeline its width.
  Each project keeps its zoom until the app quits.
- The projects sidebar, the issue panel, Release Detail and the Hierarchy tree can be resized by
  dragging their divider, and from the keyboard: `Ctrl/Cmd+Alt+=` and `Ctrl/Cmd+Alt+-` widen and
  narrow the screen's side pane, and View › Widen sidebar and Narrow sidebar resize the sidebar.
  Double-clicking a divider restores its pane's default width, and View › Reset layout restores
  them all. Widths stay within each pane's limits and are saved for each site and account
  ([#21](https://github.com/bovinemagnet/rusty-jira/issues/21)).
- Settings › Layout has three options for the resizable panes
  ([#21](https://github.com/bovinemagnet/rusty-jira/issues/21)). **Sidebar width** is the same on
  every screen or kept per screen. **Remember pane widths between sessions** can be turned off, so
  every start uses the default layout. **Collapse panes dragged past their minimum**, off by default,
  lets a pane collapse to its divider when dragged, or narrowed from the keyboard, past its minimum;
  double-clicking the divider, dragging it back out or View › Reset layout opens it again, and
  `Ctrl/Cmd+B` does so for the sidebar.

- **Notifications** ([#32](https://github.com/bovinemagnet/rusty-jira/issues/32), ADR-012). A
  bell in the rail counts what others changed on issues you are assigned to, reported or watch:
  assignments, mentions, comments, status changes and other edits. It, Go › Notifications and
  `Ctrl/Cmd+Shift+N` open a panel where `Enter` opens the issue and marks it read, `R` marks it
  read or unread, chips filter by kind, and Mark all as read clears the badge. Rusty Jira checks
  Jira in the background every minute by default (Settings › Notifications: 30 seconds to 5
  minutes) and backs off after failures and rate limits.
- **Desktop notifications** for new activity, which open the issue when clicked
  ([#32](https://github.com/bovinemagnet/rusty-jira/issues/32), ADR-012). They are off until
  turned on: a bar asks once when a Jira site first loads. Settings › Notifications chooses which
  kinds raise one, whether they show the issue key only, the key and summary, or also who made the
  change, and pauses notifications for an hour, until 08:00 or until resumed, which stops
  checks too. On macOS they need Rusty Jira to run from an app bundle.
- **Parents and children in other projects** in the Hierarchy
  ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124), ADR-002, ADR-004). Loading a
  project's hierarchy also looks up, in bounded searches that ask only for the fields the tree
  needs, the parents its issues name in other projects, the epic above such a parent when it is
  not an epic itself (a sub-task's parent story, say), and the children its epics have in other
  projects. An epic from another project is shown in the tree with this project's issues under
  it, and a child from another project under this project's epic; both are marked "other project"
  in words, and the header counts them. Parents that could not be loaded stay under **Parent in
  another project**, saying why: not found, Jira would not look it up, over the limit, the lookup
  failed, or not cached. A failed or slow lookup never hides the hierarchy: the tree is shown with
  a note saying what was not loaded. Offline, only issues already cached are shown, with their age;
  the rest are named. These issues are not written to the cache.
- **Links in the Hierarchy graph's panel open their issues**
  ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124)). The panel under the graph lists
  what blocks the selected issue, what it blocks and, in Jira's words as in the inspector's Linked
  issues, its other links. Click one to open its issue in a tab. From the tree, `Tab` moves to the
  links, `Up`/`Down` step through them, `Enter` opens one, `Shift+F10` or the Menu key opens the
  linked issue's node menu when it is in the hierarchy, and `Shift+Tab` goes back to the tree.
  Links to issues in another project are marked.
- **The Hierarchy graph shows how any issue is connected**
  ([#128](https://github.com/bovinemagnet/rusty-jira/issues/128)). When the selected issue is not
  an epic, the graph pane draws it in the middle, its parent chain above it as far up as is known,
  its children (and theirs) below, and its links of every type beside it, grouped by relation and
  labelled in Jira's words from its side: what blocks it on the left, what it blocks on the right.
  This replaces the "no epic graph" note. Issues the hierarchy has not loaded are drawn from what
  the issue carries, and cards say in words when an issue is not loaded, why a parent was not, and
  when it is in another project. A relation shows at most five cards and all relations at most
  fifteen; the rest are collapsed into an "N more" card that says how many and of which relation,
  and opens the issue, whose tab lists them all. A click or `Enter` opens a card's issue in a tab,
  and a right-click, `Shift+F10` or the Menu key its node menu. `Tab` from the tree puts the
  keyboard on the issue's own card, the arrow keys move between cards by where they are, and
  `Shift+Tab` goes back. An epic still gets the epic graph, and its links stay listed as rows under
  it; the links of other issues are the graph's cards rather than rows.

### Changed

- **Notifications report only changes that matter** ([#33](https://github.com/bovinemagnet/rusty-jira/issues/33)): a change to an
  issue's rank, labels, components, watchers, logged work or any custom field no longer raises a
  notification. Changes to its status, assignee, priority, summary, description, resolution, fix
  versions and due date still do, as do comments and mentions.
- **The local cache is upgraded the first time this version opens it, and 0.0.1 cannot then use
  it** ([#156](https://github.com/bovinemagnet/rusty-jira/issues/156)): a column nothing used is
  dropped from the cached issues, and everything else is kept. An earlier version opened on the
  upgraded cache fails to read or save issues; to go back to one, delete `cache.db` first, which
  also removes drafts and settings kept only there.
- The demo workspace orders search results as the query's `ORDER BY` asks, as Jira does,
  rather than always by last update. Hierarchy, which is read in key order, now opens on the
  first epic by key.
- The sidebar lists projects by name, as favourites now have a section of their own; with no
  last view to reopen, start-up still opens the first favourite. `Ctrl/Cmd+R` now also reads
  the project list again, for Jira's stars, names and new projects, without removing any;
  only a full resync, and start-up, remove projects Jira no longer lists. Jira's star is no
  longer copied into the app's own favourite when a project is first listed
  ([#3](https://github.com/bovinemagnet/rusty-jira/issues/3)).
- Quick lookup and content search wait for typing to pause (250 ms, as the assignee picker
  already did) before searching, so typing a word sends one search rather than one a letter. In
  live JQL mode that was a Jira request per keystroke. Enter, and changing a filter, search at
  once; Enter in quick lookup before the lookup of what was typed has answered opens what that
  lookup finds, not a hit listed for the earlier text. Both say **Searching…** until the results
  for the text in the box arrive ([#120](https://github.com/bovinemagnet/rusty-jira/issues/120)).
- The default cache policy is now `MetadataOnly`, so new sites, and a new demo workspace, keep no
  descriptions, comments or custom fields on disk. Sites that already had a policy keep it. The
  local cache is not encrypted yet
  ([#35](https://github.com/bovinemagnet/rusty-jira/issues/35)), and choosing
  `FullSelectedProjects` stores issue content on disk unencrypted. Content search in a new demo
  workspace finds keys and summaries only
  ([#16](https://github.com/bovinemagnet/rusty-jira/issues/16)).

### Fixed

- **Signing out or changing site now stops a running sync**
  ([#169](https://github.com/bovinemagnet/rusty-jira/issues/169)): it used to carry on in the
  background, sending Jira requests with the sign-in you had just left, and could ask the next
  site for the old one's project. What it had already stored for a site you can go back to is
  kept, and the next sync there picks up from its last checkpoint.
- **One site's cached issues no longer change the order of another's search results**
  ([#92](https://github.com/bovinemagnet/rusty-jira/issues/92)): each account and site, the demo
  workspace included, now has a search index of its own. They shared one, so a word common in one
  site's issues could put a worse match first in another's. Signing out of a site now drops its
  whole index. The existing cache is indexed again, without reading Jira, the first time this
  version opens it. An earlier build then finds nothing when searching that cache, can fail to
  update issues in it, and cannot clear it when you sign out; opening it in this version again
  repairs it.
- The title bar's Content search, Sync, Help and Settings buttons no longer move left when the
  workspace finishes loading at start-up. A click on Help at that moment could do nothing or open
  Settings ([#159](https://github.com/bovinemagnet/rusty-jira/issues/159)).
- The **Status** and **Type** chips now update the query shown in the JQL bar, as sorting and the
  **Assignee** chip already did. Choosing the project list already open, which clears both chips,
  updates it too ([#158](https://github.com/bovinemagnet/rusty-jira/issues/158)).
- **Debug builds use much less stack to draw the issue panel and Releases screen**
  ([#151](https://github.com/bovinemagnet/rusty-jira/issues/151)): the two largest render
  functions are split into smaller parts. The deepest UI test needed 2.07 MB of stack and now the
  whole UI suite runs in about 1.25 MB, inside the 2 MiB each test thread gets. A new test runs
  the UI suite again on a 1.5 MiB stack, so a render function that grows too large fails that
  test, naming the test that overflowed, instead of crashing the whole test run.
- **The active issue tab is always in view** ([#21](https://github.com/bovinemagnet/rusty-jira/issues/21)):
  when more tabs are open than the issue panel shows, the tab strip now scrolls by itself to show
  the tab you choose or open, including once a new tab's summary has loaded. Before, a tab past
  the edge stayed hidden until scrolled to with the mouse wheel or trackpad. Scrolling the strip
  yourself is not undone.
- **One deleted issue no longer hides the rest of Favourites, Recent and the reopened tabs**
  ([#141](https://github.com/bovinemagnet/rusty-jira/issues/141)): the issues not cached are
  read with Jira's bulk fetch instead of a `key in` search, which Jira refuses outright when one
  key names an issue that was deleted or can no longer be seen. Now the other issues are listed,
  a deleted favourite shows as "Jira did not return it", so Edit › Remove favourites Jira no
  longer has removes it, Recent leaves out only that issue, and a saved tab whose issue was
  deleted is dropped at start. When Jira says it could not return some issues, none is taken for
  deleted.
- **Sign-in check** ([#145](https://github.com/bovinemagnet/rusty-jira/issues/145)):
  - An answer that is not Jira's, such as a proxy's or a network sign-in page, is no longer
    taken for a network failure. At start-up the saved site's cache is not opened offline in its
    place; the app stays in the demo and says that something other than Jira answered. Elsewhere
    the error says Jira's answer could not be read, not that Jira did not answer in time.
  - A signed-in account without a name now signs in, shown by its email or as "Unnamed account".
    One without an account id is reported as such instead of as an unreadable answer.
  - Verify names the status when Jira refuses the request for another reason (for example
    405), and says when something other than Jira answered, instead of a generic message.
- A time Jira sent unreadable, or left out, on an issue, comment or history entry is no longer
  taken as "now". Such an issue showed as just updated, and a comment or change with an
  unreadable time could be reported as new activity on every notification check, while moving
  the check past changes made since. These times are now unknown: shown as "–", sorted as the
  oldest, and never counted as new activity. An unreadable update time falls back to the
  creation time, as a missing one does
  ([#24](https://github.com/bovinemagnet/rusty-jira/issues/24)).
- Changing two settings at once, such as the theme and the sidebar, could store only one of
  them: each save wrote back a whole copy of the preferences read before the other's save.
  Each now changes only its own field, read and written in one storage job
  ([#6](https://github.com/bovinemagnet/rusty-jira/issues/6)).
- **Go › Open in Hierarchy** reveals the issue the inspector shows. It used to reveal the issue
  list's selected row instead, which is a different issue after opening one in a tab, through
  quick lookup, from a linked issue or a notification, or after switching tabs. The selected row
  is revealed only when no issue is open; the row menu's **Open in Hierarchy** still reveals the
  row that was right-clicked ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124)).
- Revealing an issue that has no epic in the Hierarchy no longer leaves another epic in the
  graph pane, where it looked as though that epic were the issue's. The pane says the issue has
  no epic, above the issue's details and **Open in tab**, until an epic is selected; a refresh
  keeps the issue selected ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124)).
- The Hierarchy no longer says an issue has no epic when its parent is in another project. Such
  issues, and the sub-tasks under them, are listed in a **Parent in another project** group, after
  the epics and before **No epic**, each naming the parent's key. Revealing one says that its
  parent is in another project, and the graph pane says so instead of drawing another epic
  ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124)).
- An issue under a parent in the same project that was not loaded, as when the hierarchy's load
  was cut off, is still listed under **No epic**, but its row, the reveal message and the graph
  pane now name that parent and say it was not loaded, rather than that the issue has no epic. The
  tree filter also matches the parent key shown on **No epic** and **Parent in another project**
  rows ([#124](https://github.com/bovinemagnet/rusty-jira/issues/124)).
- Lowering the cache policy now holds for work already running. A sync, list load, notification
  check or saved edit that started under the old policy could store descriptions, custom fields
  and comments again after the purge, or anything at all under **Disabled**. Each of its writes
  now keeps to the site's current policy. The purge after sign-out or a lowered policy also runs
  after the cache writes already waiting, so none of those can put purged content back
  ([#90](https://github.com/bovinemagnet/rusty-jira/issues/90), ADR-011).

- Settings no longer runs off the top and bottom of a short window: it fits the window, and its
  sections scroll between the title and the sign-out row.

- Only one copy of Rusty Jira can use a data directory at a time. A second copy started while
  another is running no longer opens the cache database, where the two could fail each other's
  writes or one could re-cache a site the other had just signed out of. It shows a notice that
  Rusty Jira is already running, naming the data directory, and exits with status 2 when the
  notice is closed, or at once with no display. A copy that crashed or was killed does not block
  the next launch: the lock on `instance.lock`, beside the cache, ends with the process
  ([#91](https://github.com/bovinemagnet/rusty-jira/issues/91), ADR-010).
- Offline issue lists no longer show cached issues that do not match the view. Project lists
  apply their preset, Status and Type filters and sort to the cache, and **My Work** lists only the
  signed-in user's unresolved issues. Views that cannot be filtered locally (saved views, custom
  JQL, live content search, and sorting by priority or status) say that they need a connection
  and show no issues, instead of an unfiltered list
  ([#7](https://github.com/bovinemagnet/rusty-jira/issues/7)).
- Writes whose outcome is unknown are no longer reported as safe to retry. A comment, edit,
  transition or new issue that fails with a server error (500 to 504), a connection dropped after
  sending, or a success response that cannot be read now asks you to refresh and check before
  retrying, instead of saying "Please try again", and is never resent automatically. A write
  that Jira confirmed is reported as successful even if re-reading the issue or updating the
  local cache fails afterwards, and a confirmed comment's draft is cleared so it is not posted
  twice ([#11](https://github.com/bovinemagnet/rusty-jira/issues/11)).
- Saving a description no longer flattens it into one paragraph or drops paragraph formatting.
  Saving unchanged text sends no description change, and an edit rewrites only the paragraphs
  whose text changed, leaving every other node, mark and attribute exactly as it was. Text added
  at the end becomes new paragraphs. Edits that cannot be applied without rewriting the
  description's structure, such as removing or inserting lines or changing formatted text, are
  refused with an error and the draft is kept. A description that cannot be read as ADF is no
  longer overwritten by the editor text. Paragraph-level marks and attributes now count as
  rich content, so such descriptions offer **Append note** instead of **Edit**
  ([#10](https://github.com/bovinemagnet/rusty-jira/issues/10)).
- Unsaved summary, label and description edits and a typed comment are no longer lost when
  switching issue tabs: each tab keeps its own until it is saved, submitted or closed, including
  across the reload after a transition. **Reload Server State** after a save conflict still
  replaces the conflicting edits but keeps a typed comment. A typed comment now counts as unsaved, so
  closing its tab asks first, and the comment box no longer claims the draft is kept locally.
  A tab's unsaved mark is worked out against the loaded issue, so changing a field back to its
  original value clears it. Switching from **Preview ADF** back to **Append note** keeps the
  typed note. Hiding the labels editor with **+** now discards its edit instead of saving it
  unseen with another field
  ([#13](https://github.com/bovinemagnet/rusty-jira/issues/13)).
- The result of a save, comment or transition is applied to the issue it was sent for, not to
  whichever tab is active when it finishes. Switching tabs while a write is in flight no longer
  switches back, adds the comment to the other issue or clears that tab's typed comment or
  edits. A tab in the background drops its saved edits or posted comment, so the text is not put
  back when you return, and a closed tab is not reopened. A save conflict is shown only on its
  own tab, and stays there across tab switches until **Reload Server State**, a successful
  **Overwrite Server** or closing the tab; while it is shown, **Save** is refused, so the kept
  edit is not sent over Jira's change unasked. Errors from a write to an issue that is not on
  screen name that issue. While a write to an issue is in flight, a second save, comment or
  transition for that issue is ignored with a notice, from the buttons and from `Ctrl/Cmd+S`,
  and the **Comment** button shows **Sending…**
  ([#12](https://github.com/bovinemagnet/rusty-jira/issues/12)).
- The `MetadataOnly` cache policy now keeps no issue content. Switching to it from
  `FullSelectedProjects`, or reconnecting a site with it, removes cached descriptions, custom
  fields, comments and their search entries in one step, while projects and issue metadata (key,
  summary, status, assignee and so on) stay. Content an earlier version left in a `MetadataOnly`
  cache is removed at start-up. Later syncs no longer keep an old description or
  store custom fields or comments, and content search no longer returns description or comment
  matches under this policy. Key and summary entries stay searchable. Drafts are unchanged
  ([#17](https://github.com/bovinemagnet/rusty-jira/issues/17)).
- The transition prompt no longer always asks for and sends **Resolution**. It asks for each
  required field of the chosen transition, labelled with the field's name: a choice of the
  field's allowed values, sent by id (as a one-item list for list fields such as Fix versions),
  or a text box for single-line text fields. Nothing is preselected, and **Confirm Transition**
  names the required fields still empty instead of sending them. A transition that needs a
  field the prompt cannot set yet, such as a user, date, number or multi-line text field, or a
  field with no allowed values, cannot be confirmed: the prompt names the field and offers
  **Open in Jira**. A value is never guessed. Transitions without required fields still run
  straight away. The demo's **In Review** transition now needs a **Review team**
  ([#14](https://github.com/bovinemagnet/rusty-jira/issues/14)).
- Signing out no longer stops when the OS keyring cannot delete the stored token: the site is
  left and its cached issues, comments, drafts and search index are deleted first, and the
  error then says the token may remain in the keyring. Signing out, connecting to a site or
  switching to the demo now clears everything shown for the previous site: tabs and their
  drafts, the open issue, the list, Releases, Hierarchy, search results, a save conflict and
  the transition prompt; signing out also clears the site URL and email in Settings. An issue,
  list, search, Releases or Hierarchy load for the previous site that finishes later is
  dropped, as is the result of a save, comment or transition sent for it. A save, comment or
  transition for an issue loaded from a site other than the active one is refused before
  anything is sent, so it can no longer reach the issue with the same key on another site
  ([#15](https://github.com/bovinemagnet/rusty-jira/issues/15)).
- A save, comment or transition is now also refused, before anything is sent, if you have
  connected, signed out or switched since its issue was loaded. This covers signing in to the
  same site as another account, and a site on the same host with another port. A saved view,
  the Network switch and the cache policy no longer show their result once you have moved to
  another site. A switch to the demo workspace that fails is now reported, and nothing of the
  previous site stays on screen
  ([#48](https://github.com/bovinemagnet/rusty-jira/issues/48)).
- The cache policy and the offline-reads setting now apply to every read. Offline, quick lookup
  (including the recent issues it shows for an empty query), content search and the recent issues
  list are refused when offline reads are off, and nothing is read from a `Disabled` cache. When Jira cannot list
  projects or load comments, the cached ones are shown only if offline reads are allowed, and are
  marked as cached. A rejected sign-in or missing permission (401 or 403) is reported instead of
  being hidden behind the cache. Under `Disabled` the project list comes straight from Jira
  instead of being empty
  ([#18](https://github.com/bovinemagnet/rusty-jira/issues/18)).
- Raising the cache policy no longer leaves older issues or their descriptions unfetched. A sync
  under `Disabled` keeps no sync checkpoint, and raising the policy, in Settings or by
  reconnecting, makes the next sync of each project a full scan
  ([#18](https://github.com/bovinemagnet/rusty-jira/issues/18)).
- Index coverage no longer overstates freshness or completeness. Staleness follows the least
  recently synced project, or the searched project when a search is limited to one. Comments
  count as complete only under `FullSelectedProjects` when every cached project has had a
  successful sync that fetched all its comments, so no project shows complete comments after a
  move to a lower policy. Each project's sync records that project's
  issue and comment counts. Offline releases and hierarchy views show when their issues were
  fetched instead of the current time, and report that nothing is cached when that is the case
  ([#18](https://github.com/bovinemagnet/rusty-jira/issues/18)).
- Projects and issues removed from Jira, or that the user can no longer see, no longer stay in
  the cache. A complete project listing evicts the cached projects it lacks, with their issues,
  comments, search entries, sync records, recent issues and favourites. A listing counts as
  complete only when Jira marks its last page and it holds as many projects as the total Jira
  reported. An incremental project sync now also runs a key-only scan of the whole project when
  the last complete scan is 7 days old or was never recorded, and evicts issues it does not
  list, with their recents and favourites. A failed, cancelled or capped scan evicts nothing and
  is tried again on the next sync. Drafts of evicted issues are kept, and evicted content is
  scrubbed from the database files
  ([#22](https://github.com/bovinemagnet/rusty-jira/issues/22)).
- Keyboard focus no longer gets stuck. Ctrl/Cmd+F on Hierarchy focuses the tree filter, and on
  Releases does nothing, instead of leaving every shortcut dead until a click. Up and Down move
  through the Hierarchy tree and the Releases list rather than the hidden issue list, and Enter
  on Releases no longer opens an issue from it. Opening Hierarchy focuses its tree, so Left and
  Right work without a click, and closing a dialog there gives focus back to the tree.
  Settings takes focus when it opens. While Settings, Help, quick lookup or content search is
  open, the shortcuts that act on the workspace behind it (filter, save, close tab, submit
  comment, copy link, sidebar and refresh) are ignored
  ([#25](https://github.com/bovinemagnet/rusty-jira/issues/25)).
- Ctrl/Cmd+Enter in the comment box submits the comment instead of adding a new line; Enter
  still adds a new line, and an empty comment is not sent
  ([#44](https://github.com/bovinemagnet/rusty-jira/issues/44)).
- Lists no longer stop early and look complete
  ([#20](https://github.com/bovinemagnet/rusty-jira/issues/20)):
  - An issue's comments are read page by page, up to 50 pages, instead of the first 100. The
    issue detail says when that bound cut them short, and only a complete list replaces the
    cached comments.
  - Releases and Hierarchy follow every page of a project's issues, up to 50 pages of 100,
    instead of one page. Offline they read up to the same bound from the cache instead of 500.
    New service methods say when the bound cut the project short.
  - Offline issue lists page through the cache 200 at a time and say truthfully whether more
    cached issues match, instead of returning the first 200 as the whole list.
  - Opening an issue no longer makes up to 20 requests in a row for assignable users, and a new
    service method searches assignable users with the typed text.
  - The issue detail says when the changelog was cut off at its page bound, which drops the
    newest entries.
  - A project sync that stops at the page cap reports itself as truncated, fetches comments only
    for the issues it reached, and the next sync resumes after the last issue it committed
    instead of fetching the same issues again. Project syncs now read issues oldest first.
- Connecting a new site no longer gives it the active site's cache policy. A new site starts
  from the default, `MetadataOnly`, and reconnecting a site keeps the policy stored for it,
  unless a policy is picked in Settings before connecting. A pick lasts until the workspace
  changes site. If the cache settings fail to load, Settings starts at the default rather than
  `FullSelectedProjects`
  ([#41](https://github.com/bovinemagnet/rusty-jira/issues/41)).
- The window opens straight away instead of waiting, up to about 80 seconds with no network,
  for the saved Jira site to answer. The demo workspace is shown while the site is restored in
  the background, with "Connecting to" and the site's name in the status bar; the attempt gives
  up after 30 seconds, and choosing another site or the demo meanwhile wins. If Jira cannot be
  reached, the site opens offline from its cache when its policy allows offline reads, rather
  than falling back to the demo. If Jira rejects the saved sign-in, the demo stays and an error
  asks you to sign in again instead of falling back silently. Startup restores the most recently
  used site rather than the oldest, and the app quits with an error if its window cannot be
  opened, or if there is no display server to show it on (Linux), rather than running with no
  window. A connection being typed in Settings is left alone when the saved site opens
  ([#23](https://github.com/bovinemagnet/rusty-jira/issues/23)).
- The workspace now says where its data came from and why it is missing
  ([#18](https://github.com/bovinemagnet/rusty-jira/issues/18)):
  - When Jira refuses or fails to list projects (including a 401 or 403), the sidebar says so
    and the error is reported, instead of showing an empty project list.
  - A project list or comments read from the cache are marked as cached in the sidebar and the
    comments tab.
  - Quick lookup no longer shows hits left from the last time it was open, and a lookup refused
    offline clears its hits and shows the reason in the dialog.
  - When only an issue's comments fail and the cache may not stand in, the issue is shown with
    the comments' error in the comments tab, instead of failing to open. A rejected comment
    read (401 or 403) is reported there and never replaced by cached comments.
- The workspace no longer presents partial lists as complete
  ([#20](https://github.com/bovinemagnet/rusty-jira/issues/20)):
  - A sync stopped by its page cap says it was partial and will resume, instead of "Synced".
  - Releases and Hierarchy say "Showing the first N issues only" when the project has more
    issues than were read.
  - The issue detail says when its comments were cut short, and when its change history was
    cut short, could not be read, or is not available offline.
  - The assignee picker searches Jira with the typed text, waiting for a pause in typing and
    dropping superseded searches, instead of offering only the first people Jira returned.
    Opening an issue no longer reads assignable users at all.
  - Turning the Network switch off or on reloads the issue list and drops the page token, so
    "load more" no longer sends a Jira token to the cache or a cache token to Jira.
- A project or issue removed from this device by a sync no longer stays on screen as if it
  were still there. A tab whose issue was removed is closed with a notice, unless it holds
  unsaved edits or a typed comment: it then stays open, marked Unavailable, is not read from
  Jira again, shows the kept text with a Copy text button, and refuses to send it. When a full
  resync removes the project on screen, the workspace moves to the first project left, or My
  Work, and says why
  ([#22](https://github.com/bovinemagnet/rusty-jira/issues/22)).
- A version dated far in the future or past, such as 9999-12-31 for "someday", no longer makes
  the Releases timeline draw one tick for every month in between (about 95,000 for 9999). The
  timeline covers today and the dates within ten years of it. A version outside that range is
  drawn at the edge, with its real start or release date written next to its name. The timeline
  draws at most 36 ticks: every month up to three years, then every few months, labelled with the
  year, or every few years. Versions without a release date no longer take a lane, so the dated
  versions' bars sit in consecutive rows inside the timeline. Dates at the very limits of the
  calendar no longer crash the view
  ([#30](https://github.com/bovinemagnet/rusty-jira/issues/30)).
- A 4xx answer from Jira other than 400, 401, 403, 404, 408, 425 or 429 (for example 405, 409,
  410 or 422) is no longer treated as a temporary failure and sent three times: it is reported
  once as a refused request with Jira's message. A TLS failure, such as a certificate that is
  not accepted, is no longer retried or reported as a network error: it is reported as a secure
  connection failure, and at startup the saved site is not opened offline in its place. A
  comment, history or assignable-user page with a deleted or anonymised user no longer fails
  as a whole: a user without a name shows as "Former user", and an assignable user without an
  account id is left out. A `null` where Jira may leave a field out, such as `allowedValues`,
  now reads as empty, and an issue link whose outward side is `null` keeps its inward issue
  ([#24](https://github.com/bovinemagnet/rusty-jira/issues/24)).
- Jira's answers are no longer read without limit. A response over 32 MiB, counted after
  decompression, is abandoned as soon as it passes the limit and reported once as too large,
  not retried; a small compressed answer that expands past the limit is stopped too. Error
  answers are read only far enough to find Jira's message. No more than the configured number
  of answers (6 by default) are downloaded at once, as each request now keeps its place until
  its answer has been read. An edit that changes the assignee and other fields is sent to Jira
  as one request, so it is applied whole or not at all; changing only the assignee still uses
  Jira's assign request, which needs only the Assign Issues permission. A `Retry-After` from
  Jira is now waited for with up to a second of random delay added, so clients do not all
  retry at once, and one over 30 seconds is not waited for at all: the read reports the rate
  limit at once instead of retrying before the time Jira gave, and says when to try again
  rather than claiming to be retrying. A comment now records its
  issue's id from Jira's answer, not the issue key, and issues read from Jira no longer claim
  that every action is permitted
  ([#67](https://github.com/bovinemagnet/rusty-jira/issues/67)).
- A cache policy or saved view that could not be stored is no longer shown as saved
  ([#28](https://github.com/bovinemagnet/rusty-jira/issues/28)). Settings shows a picked policy,
  and the next connection uses it, only once it has been stored; if storing fails, the error is
  shown and Settings keeps the previous policy. A view is listed in the sidebar only once it has
  been stored; if storing fails, the error is shown and the name typed is kept for a retry.
- Switching Releases or Hierarchy quickly from one project to another no longer lets the
  slower load of the first project replace the second's
  ([#26](https://github.com/bovinemagnet/rusty-jira/issues/26)). Each load is dropped once a
  newer one starts. Opening either screen for another project also starts it afresh: Hierarchy
  expands that project's first epic instead of keeping the previous project's, and Releases
  selects that project's release, shows its unarchived releases and hides its done issues.
  Reloading the project already shown keeps its selection.
- Hierarchy finds epics by the hierarchy level Jira gives their issue type, not by the English
  name "Epic", so sites in other languages, or with renamed types, get a hierarchy
  ([#27](https://github.com/bovinemagnet/rusty-jira/issues/27)). A type at level 1 is an epic
  whatever it is called. Issues cached before this change have no level stored, and are taken
  as epics by the name "Epic" until they are next read from Jira.
- The priority picker offers the priorities the issue's edit screen allows, read from Jira when
  the picker opens, rather than a fixed list of five
  ([#27](https://github.com/bovinemagnet/rusty-jira/issues/27)). A site's own priorities can
  now be chosen. If the edit screen has no priority, or the priorities cannot be read, the
  picker says so instead of offering any. The check against the edit screen before saving is
  unchanged.
- The Status, Type and Sort chips are shown only on project lists, the only lists they change
  ([#27](https://github.com/bovinemagnet/rusty-jira/issues/27)). On My Work, saved views,
  custom JQL, Recent and Favourites they could be clicked but did nothing; there, the chip row
  now says "Other filters: project lists only", with the reason in its tooltip and
  accessible description. The JQL chip and the local filter still work on every list.
- Sync no longer falls back to a project called "ARCH" when no project is listed
  ([#27](https://github.com/bovinemagnet/rusty-jira/issues/27)). Away from a project, Sync and
  Full resync still act on the first project listed. With none listed, or before the projects
  have loaded at start-up, they say that no project is selected and sync no issues; Full
  resync still lists the projects again.
- At start-up, before the workspace has loaded, the title bar no longer shows a made-up demo
  site and person, and the status bar no longer says "Connected"
  ([#27](https://github.com/bovinemagnet/rusty-jira/issues/27)). The title bar names the saved
  site being connected to, or the app, with no avatar, and the status bar says "Loading…" until
  the first workspace is shown.
- Local search is bounded, splits words as the index does, and ranks before it limits
  ([#72](https://github.com/bovinemagnet/rusty-jira/issues/72)):
  - Only the first 256 characters and 16 terms of a query are searched, so a pasted wall of
    text no longer holds the database for seconds. The response says when a query was
    shortened.
  - Punctuation the index treats as a separator now separates search terms too, so
    `user@company` finds "user@company.example". `.`, `_` and `-` still keep identifiers
    such as `ARCH-124` and `com.example.Service` whole.
  - Literal search ignores case for all letters, not just ASCII, so "ÉCLAIR" finds "éclair".
  - Field boosts are applied before results are limited, an exact key match always comes
    first, and the reported total counts every matching issue. An issue shows at most 10
    excerpts, so one issue with many matching comments no longer crowds out the page.
  - Quick lookup never returns more than its limit, and each hit says whether it came from
    the cache or from Jira.
- Sync and the local cache handle moved issues, clock steps, cancelled backfills and
  damaged data correctly ([#75](https://github.com/bovinemagnet/rusty-jira/issues/75)):
  - A moved issue's comments are found under its new key and project, not the old ones, and
    recently viewed issues show the new project.
  - A key that Jira has given to a different issue no longer fails the whole batch. The
    cached issue that held it is dropped and fetched again under its new key.
  - After the system clock steps back, an incremental sync still looks back at least five
    minutes instead of skipping every change since the last run.
  - Cancelling a sync during the comment backfill leaves its checkpoint where it was.
  - Upgrading an older cache reports any schema error other than a column that is already
    there, instead of ignoring it.
  - A damaged stored time is reported as a cache error instead of being read as the current
    time. A saved site or saved view with a damaged time is still listed, as unknown, so it
    no longer stops the app from starting or connecting. A site whose times are damaged is
    restored only when no other saved site is left.
  - Numbered lists that start at a very large number no longer crash in debug builds or
    show wrong numbers.
- Display fixes ([#80](https://github.com/bovinemagnet/rusty-jira/issues/80)):
  - Times are shown in your local time zone instead of UTC: when an issue was fetched, the
    date of an older update, when a release's issues were counted, and which day the
    Releases view treats as today. Release start and release dates are calendar dates and
    are shown as they are, never moved to another day.
  - The application menu no longer gets a negative height in a window shorter than the
    title bar.
  - Strike-through and underlined text in descriptions and comments is drawn with a line
    through or under it, instead of as plain text.
- Keyboard and state fixes ([#77](https://github.com/bovinemagnet/rusty-jira/issues/77)):
  - The issue list keeps the selected issue selected when the local filter, a reload or a new
    page changes the list. When it is no longer listed, a row that is listed is selected, so
    Enter and Shift+F10 work without pressing Down first.
  - Offline, the summary, labels and description editors, the Save buttons, Comment, the
    Status, Priority and Assignee cards, transition choices, Confirm Transition and Overwrite
    Server are disabled. A note in the inspector, and each control's tooltip and accessible
    description, say why. Text you type is kept, and the comment box can still be typed in.
  - Starting an inline edit puts focus in its field. Esc cancels a summary or labels edit, and
    leaves the description editor for its preview with the text kept; that Esc does nothing
    else, and focus stays in the inspector.
  - Shortcut text in the title bar, inspector, comment box, content search and Help names the
    keys as the platform does (Cmd on macOS) instead of always saying Ctrl.
  - A later page that repeats an issue already listed no longer adds it twice.
  - Sync or Full resync while a sync is running is not started; the status bar says a sync is
    already running.
- Issue list, Recent, Favourites and Hierarchy fixes
  ([#84](https://github.com/bovinemagnet/rusty-jira/issues/84)):
  - The list density (Compact or Comfortable) is saved with the other workspace preferences,
    so it survives a restart.
  - Recent and Favourites read their issues from the cache in one query, and fetch only the
    ones not cached, in one search for at most 100 issues, instead of loading each issue's full
    details one after another (five or more requests per issue). Opening Recent no longer marks
    every listed issue as just viewed. The list says when its rows came from this device's
    cache ("From this device's cache" or "Partly from this device's cache"), rather than
    labelling issues just read from Jira as cached. If Jira cannot answer, the cached issues are
    still listed and labelled cached; a rejected sign-in is reported instead.
  - Hierarchy builds its parent and child lookups once when the issues load, instead of
    searching every issue for each epic and child on every frame, so a large project no longer
    slows the window. The graph's dot grid is drawn only where the graph is visible.
  - The tree filter applies to the "No epic" group as it does to the epics: the group is shown
    only when an issue in it matches, its count is of the matching issues, and a filter opens
    it. The keyboard moves through the same rows that are drawn.
- OS keyring calls no longer block the async worker threads, so a keyring waiting to be unlocked
  no longer stalls other work. They run one at a time, and one that has started always finishes.
  This is the first part of [#90](https://github.com/bovinemagnet/rusty-jira/issues/90).

### Security

- The cache database overwrites deleted content and keeps temporary tables in memory. A purge on
  sign-out or when lowering the cache policy merges the search index, empties the write-ahead log
  and rebuilds the database file, so purged descriptions and comments no longer remain in
  `cache.db` or `cache.db-wal`. A failed search index merge during a purge is now reported instead
  of ignored. On Linux and macOS the data folder is created, or tightened, to `0700` and the
  database files to `0600`. If the local data directory cannot be found, the app exits with an
  error instead of keeping its cache in the current directory
  ([#16](https://github.com/bovinemagnet/rusty-jira/issues/16)).
- The Settings **Sign Out & Purge Local Data** button now asks first, as the menu's Sign out does,
  so one click no longer deletes the stored token, the cache and unsaved drafts. Connecting no
  longer logs the user's display name or the site host. Network errors no longer include the
  request URL, which named the site host, issue keys and query parameters, in logs or error
  messages. A keyring that matches more than one stored token now reports how many, not the items
  themselves, whose attributes name the site and account ID
  ([#19](https://github.com/bovinemagnet/rusty-jira/issues/19)).
- Issue and release links are built safely before they are opened or copied
  ([#84](https://github.com/bovinemagnet/rusty-jira/issues/84)). Each part of the path, such as
  the issue key, is percent-encoded, so a `/`, `?` or `#` in it cannot change which page opens.
  Any user name, password, query or fragment in the site address is dropped, and a site address
  that is not an `http` or `https` URL is refused with an error instead of being opened. Open in
  Jira, in the inspector, the transition prompt and Releases, hands the link to the platform
  instead of starting the browser on the UI thread; on Linux and Windows the browser is then
  launched in the background, so a slow launch no longer freezes the window. Copy link copies
  the same link Open in Jira opens.
- Hardening ([#82](https://github.com/bovinemagnet/rusty-jira/issues/82)):
  - On Linux, tokens now reach the Secret Service over an encrypted session rather than in plain
    text on the session bus.
  - Keyring entry names escape `%` and `:`, so no two sites, accounts or purposes can share an
    entry. Tokens saved by earlier versions are still read, move to the new name when next saved,
    and are removed on sign-out.
  - Buffers that hold the token while the request's `Authorization` header is built are wiped
    after use.
  - Tokens echoed in a Jira error message, including after a tab and JSON Web Tokens, are
    redacted before the message is logged or shown.
  - The app no longer accepts a plain `http://` site address, even for this computer; only tests
    can use one.
  - An issue edit can no longer pass a system field, such as summary, assignee or status, as a
    custom field to skip the conflict and edit-screen checks.
- `serde_json` is upgraded from 1.0.154 to 1.0.157 for
  [RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650), where crafted input using
  `RawValue` could get past the nesting-depth limit and overflow the stack. Rusty Jira does not
  use `RawValue`, but it parses untrusted Jira responses
  ([#88](https://github.com/bovinemagnet/rusty-jira/issues/88)).
- `rusqlite` is upgraded from 0.35 to 0.43, which brings the bundled SQLite from 3.49.1 to 3.54.1,
  for [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459) (CVE-2026-119375),
  where a crafted database and `-wal` file pair could return uninitialised memory. Rusty Jira only
  opens its own cache file. Existing caches open as before
  ([#161](https://github.com/bovinemagnet/rusty-jira/issues/161)).
- The optional Rovo MCP support, still a stub, now enforces its trust boundary before any
  AI-proposed write can be applied ([#93](https://github.com/bovinemagnet/rusty-jira/issues/93)):
  - An AI-proposed change can no longer be altered after it is built. It records the site it was
    proposed for, and approving or applying it is refused on another site, or when Jira returns
    the issue from another site or under another key.
  - Ticket text and tool output passed to an AI model are encoded, so no spelling of the closing
    tag, such as `</UNTRUSTED_DATA>` or `</untrusted_data >`, can end the untrusted-data wrapper,
    and the content cannot open a tag of its own.
  - Only the documented endpoint, `https://mcp.atlassian.com/v2/mcp`, is accepted; tests can use
    others.
  - MCP settings are kept for each account and site, so enabling MCP or changing its allowlist on
    one site no longer applies to the others. Signing out removes them.

## [0.0.1] - 2026-12-07

The first release: a native, keyboard-first desktop client for Jira Cloud built with GPUI.

### Added

- **Workspace**: a three-pane layout with a permanent icon rail (Issues, Hierarchy, Releases,
  Content search), a sidebar panel that can be shown or hidden with `Ctrl/Cmd+B` and remembers
  its state, a virtualised issue list and an issue inspector.
- **Issue tabs**: several issues open at once; closing a tab with unsaved edits asks first.
- **Keyboard navigation**: arrow keys and `Enter` in the issue list, quick lookup by key
  (`Ctrl/Cmd+K`), a local filter (`Ctrl/Cmd+F`), copy key and link (`Ctrl/Cmd+Shift+C`) and focus
  that returns to the workspace when an overlay closes.
- **Search**: content search (`Ctrl/Cmd+Shift+F`) across summaries, descriptions and comments in a
  local SQLite FTS5 index, ranked with field boosts, and live JQL search against the server using
  the enhanced `POST /search/jql` endpoint with cursor pagination.
- **Editing**: issue field edits checked against `editmeta`, assignment, workflow transitions
  fetched fresh before each change, and comments. Saving refreshes the issue first and reports
  conflicts against the loaded baseline while keeping the draft.
- **Descriptions and comments**: Atlassian Document Format is kept losslessly for round trips and
  rendered through a safe model, with unsupported content shown as placeholders.
- **Local cache**: a SQLite cache scoped to each site and account, with `Disabled`,
  `MetadataOnly` and `FullSelectedProjects` policies, cached offline reads with freshness shown,
  and a full purge of cached data and stored credentials on sign-out.
- **Synchronisation**: incremental sync (`Ctrl/Cmd+R`) with overlapping windows, paginated
  comment backfill and reconciliation after complete scans; checkpoints advance only after a full
  traversal.
- **Hierarchy view**: epics and their child issues as a graph; "Open in Hierarchy" reveals and
  selects an issue.
- **Releases view**: a project's fix versions as a timeline, list and detail.
- **Themes**: dark and light themes built from the design palette, with a System option; the
  choice is stored.
- **Demo workspace**: the app starts in a seeded demo workspace with synthetic data, and demo
  edits survive switching to a live site and back.
- **Connection**: Settings connects to a Jira Cloud site with an email address and personal API
  token kept in the operating system's credential store. `Verify` checks the site address,
  identity, visible projects and the permissions Rusty Jira uses without storing anything.
- **Application menu**: File, Edit, View, Go and Help, each item showing its shortcut, built from
  the same table as the key bindings and the macOS menu bar.
- **Row menu**: right-click, `Shift+F10` or the Menu key on an issue row offers Open, Open in
  Hierarchy and Copy link.
- **Help**: an overlay (`F1`, `Ctrl/Cmd+/`) on connecting to Jira, local data, offline use and
  troubleshooting, and a keyboard shortcut list.
- **Jira Cloud adapter**: strict HTTPS, no automatic redirects so credentials never reach another
  origin, encoded path segments, distinct handling of 401, 403, 404 and 429 responses, and
  jittered read retries that honour `Retry-After`. Writes are never retried blindly.
- **Packaging**: an app icon set (PNG and Windows ICO), a Linux desktop entry and AppStream
  metadata, a macOS `Info.plist` template, and the icon embedded in the Windows executable. The
  window uses the app id `io.github.bovinemagnet.RustyJira`.
- **Licence**: Apache License 2.0.

### Known limitations

- Jira Cloud only; Jira Data Center is not supported.
- Personal API tokens only; there is no OAuth 2.0 sign-in yet.
- Atlassian Rovo MCP semantic search is a stub: it sits behind the optional `mcp` Cargo feature
  and returns `Unauthorized`, as there is no OAuth session to call it with.
- The Windows build is unverified, and the icon embedding in the Windows executable is untested.
- There is no macOS `RustyJira.icns` yet; it has to be built on macOS.
- Offline access to cached data can outlast revocation of access on the server.
- `cargo deny check` fails on findings that predate this release:
  - licences not in `deny.toml`'s allow list: 0BSD (`enum-iterator` and `enum-iterator-derive`,
    through `gpui-component`) and CDLA-Permissive-2.0 (`webpki-roots`);
  - advisory RUSTSEC-2026-0459 (CVE-2026-119375) in the SQLite bundled by `libsqlite3-sys`
    0.33.0, through `rusqlite` 0.35. A crafted database and `-wal` file pair with different page
    sizes can return uninitialised memory; the attack is local and needs the app to open files a
    less trusted party wrote. The fix needs `rusqlite` 0.41;
  - nine unmaintained-crate advisories through dependencies (`chrono`, `instant`, `paste`,
    `rustls-pemfile`, `rustybuzz`, `ttf-parser`, `zbus_names`, `zvariant`, `zvariant_derive`);
  - wildcard bans on the workspace's own path dependencies, which declare no version.

[0.2.0]: https://github.com/bovinemagnet/rusty-jira/releases/tag/v0.2.0
[0.1.0]: https://github.com/bovinemagnet/rusty-jira/releases/tag/v0.1.0
[0.0.1]: https://github.com/bovinemagnet/rusty-jira/releases/tag/v0.0.1
