# Workspace UI design specification

**Status:** proposed · **Date:** 2026-12-04 · **Author:** Paul Snow · **Version:** 0.0.0

This specification records the visual design for five screens of the Rusty Jira workspace. It refines the PRD section 5 sketch and stays within the PRD's functional requirements. All names, keys and content in examples are synthetic and match the demo workspace.

Screens:

1. Workspace: three panes, title bar and status bar.
2. Quick lookup overlay (`Ctrl/Cmd+K`).
3. Content search overlay (`Ctrl/Cmd+Shift+F`).
4. Releases: project fix versions.
5. Epic hierarchy: tree and node graph.

The screen design source files are in [`workspace-ui/`](workspace-ui/README.md); exact colours, spacing, copy and sample data can be read from them.

`docs/images/Screenshot_20261204_121448.png` is a reference for the hierarchy graph's structure lines, dependency arrows, key and detail panel.

## 1. Visual language

The design is dark first, with a dense native layout like an editor. One rust accent marks focus, selection, primary actions and progress. Status is always shown as a dot, a text label and a colour, never colour alone. Icons are stroke icons, with no emoji.

### 1.1 Colour tokens (dark theme)

| Token | Hex | Use |
|---|---|---|
| `bg.window` | `#0F1012` | window background |
| `bg.chrome` | `#121316` | title bar, sidebar |
| `bg.list` | `#15171A` | centre pane |
| `bg.list.alt` | subtle `#111316` / strong `#0C0D10` | every other row of a long list (zebra stripes) |
| `bg.new` | `#0A1E20` | a row new to its list |
| `new.text` | `#5CC8D0` | the NEW marker's text and outline |
| `bg.updated` | `#221C0A` | a row others changed since it was opened |
| `updated.text` | `#E0BC4C` | the UPDATED marker's text and outline |
| `bg.inspector` | `#131417` | right pane |
| `bg.graph` | `#111214` | graph canvas (20 px dot grid in `#23262B`) |
| `bg.raised` | `#16181B` | field cards, linked-issue rows |
| `bg.input` | `#17191C` | search field, overlay dialogs |
| `bg.selected` | `#20242A` | selected row |
| `bg.hover` | `#1C1F23` | hover |
| `border` | `#24272C` | pane and row dividers |
| `border.control` | `#2A2E34` | buttons, inputs |
| `text.primary` | `#E6E7E9` | body |
| `text.strong` | `#F4F5F6` | active item |
| `text.secondary` | `#C5CAD0` | secondary labels |
| `text.muted` | `#9AA1A9` | metadata (passes 4.5:1 on every surface above) |
| `text.caption` | `#8A9199` | section captions (11 px, 600, letter-spaced) |
| `accent` | `#F08A4B` | focus ring, selection bar, primary button, progress |
| `accent.on` | `#1A0E06` | text on an accent background |
| `warning` | `#F0954A` / text `#F6C08F` / bg `#33240F` | overdue, blocking arrows |
| `success` | `#4CB57A` / text `#8FD8AE` | connected, done |

The selection treatment is `bg.selected` plus an inset 2 px left bar in `accent`, and an issue key drawn in `accent`. Focus is shown by a 2 px `accent` outline.

Zebra stripes alternate `bg.list` and `bg.list.alt` by a row's position, in the issue list, the releases and a release's issues, the Hierarchy tree and content search results. Settings › Appearance offers *Off*, *Subtle* (default) and *Strong*; with stripes off, each list keeps its own background. A release's issues are cards on `bg.inspector`, which a stripe can nearly match, so stripes also give them a 1 px `border.row` outline (`#1E2125` dark, `#E7EAEF` light). `bg.selected` always wins over a stripe. The dark stripes are darker than `bg.list`, because `bg.hover` and `bg.selected` are lighter and leave little room between.

A row of the issue list that is new to it is drawn on `bg.new`, with a `NEW` marker (9.5 px, 600, outlined) before the summary, and its accessible label reads `{KEY}, new: {summary}`. The marker is not in the KEY column, which has no room for it beside a key at its default 74 px and can be collapsed. The order is selected, then new, then stripe: a selected new row is drawn on `bg.selected` and keeps its marker. `bg.new` is a blue to teal, away from the accent, and is at least 6 apart in CIELAB from the list, both stripes, hover, selection, `warning.bg` and the status pills drawn on it. `Mark all as seen` shows in the chip row while anything in the list is highlighted.

A row someone else changed since the user opened it is drawn the same way on `bg.updated`, an amber, with an `UPDATED` marker and the label `{KEY}, updated: {summary}`. An issue is never both, as only one that has been opened can be updated. `bg.updated` keeps the same distances, and also from `bg.new`.

### 1.2 Colour tokens (light theme)

The light theme has the same tokens and roles as §1.1. The surfaces are cool greys around a white list pane, and text is near-black. The rust accent keeps its hue but is deeper (`#AD4E1A`), because it must work both as issue-key text on `bg.selected` and behind white button labels.

| Token | Hex | Use |
|---|---|---|
| `bg.window` | `#F6F7F9` | window background |
| `bg.chrome` | `#EFF1F4` | title bar, sidebar |
| `bg.list` | `#FFFFFF` | centre pane |
| `bg.list.alt` | subtle `#FAFBFC` / strong `#F5F7F9` | every other row of a long list (zebra stripes) |
| `bg.new` | `#E2F8FC` | a row new to its list |
| `new.text` | `#0B6670` | the NEW marker's text and outline |
| `bg.updated` | `#FEFAD9` | a row others changed since it was opened |
| `updated.text` | `#6F5500` | the UPDATED marker's text and outline |
| `bg.inspector` | `#FAFAFB` | right pane |
| `bg.graph` | `#F4F5F7` | graph canvas (20 px dot grid in `#D4D8DF`) |
| `bg.raised` | `#F2F4F7` | field cards, linked-issue rows |
| `bg.input` | `#FFFFFF` | search field, overlay dialogs |
| `bg.selected` | `#E9EDF3` | selected row |
| `bg.hover` | `#F1F3F6` | hover |
| `border` | `#D8DCE3` | pane and row dividers |
| `border.control` | `#C7CDD7` | buttons, inputs |
| `text.primary` | `#1B1F24` | body |
| `text.strong` | `#0D1014` | active item |
| `text.secondary` | `#3B434E` | secondary labels |
| `text.muted` | `#57606A` | metadata |
| `text.caption` | `#636C76` | section captions (11 px, 600, letter-spaced) |
| `accent` | `#AD4E1A` | focus ring, selection bar, primary button, progress, issue keys |
| `accent.on` | `#FFFFFF` | text on an accent background |
| `warning` | `#C96C1D` / text `#8C450A` / bg `#FDF1E3` | overdue, blocking arrows |
| `success` | `#2B8A56` / text `#1B633C` | connected, done |
| `danger` | `#BA2E22` | errors, failed sync |
| graph structure line | `#808894` | hierarchy tree lines |

Contrast rules, for both themes:

- **Text:** every text token reaches 4.5:1 on each surface it is drawn on. This includes `accent` as issue-key and link text, `accent.on` on `accent`, the status and pill text colours, and inline code. The large-text allowance of 3:1 is not used: the only large text, the 21 px issue summary, is `text.strong`, which clears 4.5:1.
- **Graphics:** meaningful non-text marks reach 3:1 against their surface. These are status dots, issue-type and priority icons, the focus ring, the selection bar, graph structure lines and blocking arrows.
- **Exempt:** pane dividers and control borders are decorative. A control is also identified by its label and fill, so its border has no minimum.
- **Tests:** `crates/ui/src/tokens.rs` checks these pairs in both themes. One dark pair is below its minimum: the graph structure line `#4A5059` on `bg.graph` measures 2.3:1. It is recorded for a design decision, because the §1.1 values are fixed.

gpui-component widgets (inputs, buttons, scrollbars and popovers) use the theme set in `crates/ui/themes/rusty-jira.json`, whose `Rusty Jira Light` and `Rusty Jira Dark` themes take their colours from these tokens. The theme preference is `Dark` (default), `Light` or `System`, where `System` follows the desktop appearance. It is stored with the workspace preferences, the settings theme toggle saves an explicit `Light` or `Dark`, and the *Follow system appearance* choice beside it saves `System`.

### 1.3 Semantic maps

Status colour follows `StatusCategory`; the label is the issue's actual status name. Each cell gives the dark value, then the light value.

| Category | Dot | Text | Pill background |
|---|---|---|---|
| `ToDo`, `Unknown` | `#8B949E` / `#6E7781` | `#C9CED4` / `#424A53` | `#23262B` / `#EAEEF2` |
| `InProgress` | `#5A9BF6` / `#286AD4` | `#9EC5FF` / `#1C4E9E` | `#17243A` / `#E7F0FD` |
| `Done` | `#4CB57A` / `#2B8A56` | `#8FD8AE` / `#1B633C` | `#16291F` / `#E6F5EC` |

| Issue type | Dark | Light | Icon shape |
|---|---|---|---|
| Epic | `#B48EF0` | `#8250DF` | lightning bolt |
| Story | `#4CB57A` | `#2B8A56` | bookmark |
| Task | `#5A9BF6` | `#286AD4` | checked square |
| Bug | `#F06A5A` | `#BA2E22` | circle with exclamation mark |
| Sub-task / other | `#8B949E` | `#6E7781` | plain square |

| Priority | Dark | Light | Icon |
|---|---|---|---|
| Highest | `#F06A5A` | `#BA2E22` | double chevron up |
| High | `#F0954A` | `#C96C1D` | chevron up |
| Medium | `#D9B24A` | `#9A6700` | equals |
| Low, Lowest | `#6EA8FE` | `#3B78E7` | chevron down |

| Version state | Dot | Text | Background |
|---|---|---|---|
| Unreleased | `#5A9BF6` / `#286AD4` | `#9EC5FF` / `#1C4E9E` | `#17243A` / `#E7F0FD` |
| Overdue | `#F0954A` / `#C96C1D` | `#F6C08F` / `#8C450A` | `#33240F` / `#FDF1E3` |
| Released | `#4CB57A` / `#2B8A56` | `#8FD8AE` / `#1B633C` | `#16291F` / `#E6F5EC` |
| Archived | `#8B949E` / `#6E7781` | `#C9CED4` / `#424A53` | `#23262B` / `#EAEEF2` |

Project initial tiles and user avatars use one of four tints, chosen from a hash of the project key or user name. In the light theme they are pale tints with dark text, the reverse of the dark theme:

- **Project tiles (background / initial):** `#FBE3D3` / `#8A3A0E`, `#DDE9FC` / `#1C4E9E`, `#DDF2E5` / `#1B633C`, `#EDE3FA` / `#5B2E9E`.
- **Avatars (background, initials in `text.primary`):** `#D6E2F5`, `#D5EBDD`, `#E4D9F3`, `#F3DDCB`.
- **Inline code:** in descriptions and comments it is `#8A3A0E` on `bg.hover` (dark theme: `#E9C9A8`).

### 1.4 Type and sizing

- **Fonts:** the theme's UI sans font, and the theme's mono font for issue keys, version names, JQL and code. The mono font is the installed family gpui-component resolves for the theme, never the generic name `monospace`, which Linux cannot load.
- **Text sizes:** 13 px body, 12 px metadata, 11 px captions, 15 px pane titles, 21 px issue summary.
- **Chrome:** title bar 48 px, status bar 28 px, inspector tab strip 38 px.
- **Panes:**
  - sidebar 232 px basis (200 px minimum);
  - issue list 520 px minimum;
  - inspector 560 px minimum;
  - icon rail 52 px, always shown at the far left, with the sidebar panel to its right when open.
- **Controls:** list rows 32 px (compact) or 40 px (comfortable); sidebar rows 30 px; radius 6 px on controls and 8 px on cards.

## 2. Screens

### 2.1 Workspace

- **Title bar:**
  - an application menu button (three bars, labelled "Menu") at the far left, as in Zed: it opens the File menu and shows every menu's name (File, Edit, View, Go, Help) in its place; pointing at a name opens that menu, choosing an item or `Esc` folds the names back into the button, and each item shows its shortcut. On macOS the same menus also fill the native menu bar, and Quit lives in its app menu;
  - a workspace switcher showing the app icon (accessible label "Rusty Jira"), the site name and host;
  - a centred search button reading `Search issues, keys, commands…` with `Ctrl K` key caps, which opens Quick lookup;
  - content search, sync and settings icon buttons, each with an accessible label and a tooltip ("Content search", "Sync", "Settings"); Settings shows a toothed gear, not a sun-like shape that could be read as a theme toggle;
  - a `?` button, also `F1` or `Ctrl/Cmd+/`, opening Help on connecting to Jira Cloud (also linked as `How to connect` beside the Settings connection form); Help ends with a keyboard shortcut list built from the key-binding table, which Help › Keyboard shortcuts opens directly;
  - the signed-in user's initials.
- **Settings connection form:** `Connect` and, beside it, `Verify`, which checks the site address, email and token without connecting or storing anything. While it runs it reads `Verifying…`; it then shows `Signed in as {name}`, `{n} projects visible` (or `Project count unavailable`), a row per checked permission (Browse projects, Create issues, Edit issues, Transition issues, Assign issues, Add comments) with a tick or cross and the word `granted` or `missing`, and a summary: `Ready: can read and edit`, `Read-only: missing …`, `Can read and make some changes: missing …` or `Cannot browse projects — ask your Jira admin`. A note says permissions are checked across the user's projects and may differ for particular projects or issues. A rejected token, refused access, rate limit or network failure is shown as plain copy, never Jira's own message or the token. Editing any field clears the result. The `APPEARANCE & OFFLINE` chips (theme, follow system appearance, network) wrap onto a second line rather than run past the dialog's edge; below them, `Zebra stripes in long lists:` offers `Off`, `Subtle` and `Strong`, then `Highlight issues new to a list:` is `On` or `Off`, `Show highlights with:` offers `Tint and marker`, `Marker only` and `Tint only`, and `Clear highlights:` offers `When opened`, `Also after 7 days` and `Also after 30 days`.
- **Icon rail (activity bar):**
  - the button for the screen on show is lit, and Content search is lit as well while its overlay is open; opening Content search never lights another screen's button;
  - shown on every screen (project lists, presets, My work, saved searches, Releases and Hierarchy), with the same buttons in the same place: Issues, Hierarchy, Releases and Content search, then a chevron at the bottom;
  - each button has an accessible label and a tooltip ("Issues", "Hierarchy", "Releases", "Content search", and "Hide sidebar" or "Show sidebar" on the chevron);
  - Hierarchy and Releases open the project on screen, else the last project shown, else the first project; with no projects they stay put and say so in the status message. Issues returns from Hierarchy or Releases to that project's list and leaves an issue list that is already showing;
  - the chevron points left while the sidebar panel is open and right while it is hidden.
- **Sidebar panel:**
  - shown or hidden only by the user, with `Ctrl/Cmd+B`, the rail's chevron or View › Toggle sidebar; moving between screens never changes it, and the choice is stored with the workspace preferences;
  - sections `MY WORK` (Assigned to me, Recent, Favourites), `PROJECTS` and `SAVED SEARCHES`;
  - each project row has a coloured initial tile, a name and its key in mono;
  - an expanded project shows All issues, In progress, Open bugs, Releases and Hierarchy;
  - a `Local index` card at the bottom shows the policy state, an accent progress bar and `{issues} issues · {comments} comments`.
- **Issue list:**
  - breadcrumb `Project / View`, followed by the loaded-results summary (section 3);
  - a filter chip row and a `Sort: Updated ↓` control; a chip reads `Status ▾`, `Type ▾` or `Assignee ▾` while it filters nothing and `Status: {value} ▾` once it does (the assignee is `Me` or `Unassigned`), and the local filter input between the chips and Sort reads `Filter (Ctrl+F)` (`Cmd+F` on macOS), which is never narrower than that text (152 px): the row wraps first, and on a project list takes two lines beside the open sidebar panel at 1440 px (one line on other lists, which have no Status, Type, Assignee or Sort);
  - a column header row: KEY, type, SUMMARY, STATUS, priority, assignee, UPD.;
  - each row shows the key (mono), type icon, a summary truncated with an ellipsis, the status pill, priority icon, assignee initials and a relative age;
  - the footer shows the loaded summary, `↑ ↓ move · Enter open` and a `Load next page` button;
  - right-clicking a row, or `Shift+F10` or the Menu key on the selected row, opens a menu with `Open`, `Open in Hierarchy` (selects and scrolls to the issue in its project's hierarchy), `Copy link` and, last, an `Open in Jira` submenu: the issue, its parent, its project and a `Board` submenu.
- **Inspector:**
  - the tab strip shows issue keys; a tab with a retained draft shows an `accent` dot labelled "Unsaved draft", and a pinned tab a pin before its key, labelled "Pinned"; a `+` button opens a new tab;
  - a tab's menu closes it or others, pins it, opens its issue in Jira (the same submenu) or Hierarchy, reveals it in the issue list, and copies its key, link, or key and summary;
  - the header shows a type icon, `{Type} · {Project} /`, the key, and `Copy link` and `Open in Jira ↗` buttons; right-clicking `Open in Jira ↗` opens the same submenu's pages, and in the demo workspace the button is dimmed and says why;
  - the summary is a heading;
  - three field cards (Status, Priority, Assignee) act as dropdown buttons: Status opens the valid transitions, Assignee opens assignable users;
  - a labels row ends with `Reporter {name} · Updated {age} ago`;
  - `DESCRIPTION` renders the ADF;
  - unsupported nodes render as a dashed placeholder: `Unsupported block: {node type}` and `not shown, preserved unchanged on save`;
  - `LINKED ISSUES` rows show the relation, key, summary and status;
  - a `Comments {n}` / `History` tab pair sits beside a freshness label (section 3);
  - the comment composer has a visible label, the hint `Kept while this tab is open, until you submit`, `Ctrl Enter` and a `Comment` button.
- **Status bar:**
  - activity light and label: `Idle`, `Fetching` (`success`, blinking every 400 ms), `Near limit` (`warning`, blinking while fetching) or `Rate limited` (`danger`, steady); hovering shows the details. Off, and the dim half of a blink, is `border.control`;
  - connection light and label: `success` when connected or in the demo, `warning` offline, `danger` with the problem as its label, and off while loading or connecting;
  - when either light turns amber or red, a bar under the title bar (`warning.bg`, text in `warning.text` or `danger`) says why when the light turns or worsens, with **Sign in again** for a rejected sign-in and × to close; its text follows the light as it eases, and it is not drawn once the light is back to normal;
  - `Last sync {age} ago`;
  - per-project index state (section 3);
  - the busy label while sync runs;
  - `{n} errors`;
  - the policy label on the right.

### 2.2 Quick lookup

A 640 px dialog sits 96 px from the top over a dimmed workspace (`rgba(6,7,8,.62)`), with an input in mono.

Its groups are:

- **`ISSUES · CACHED`:** each row shows the key with the matched prefix in `accent`, the summary, the status and its age.
- **`NOT CACHED`:** `Look up {QUERY} on {host}`, labelled `Server fallback`, shown only when the query looks like an issue key.
- **`COMMANDS`:** `Search content for “{query}”` with `Ctrl Shift F`, and `Go to project: {name}` for each project whose key or name starts with the query.

The footer shows `↑ ↓ navigate`, `Enter open in tab` and the index freshness.

### 2.3 Content search

A 1040 × 720 px dialog sits 64 px from the top. A segmented `Local index` / `Live Jira (JQL)` control separates the two sources; they are never merged.

- **Filter row:** `Projects`, `Fields`, `Status` and `Updated` chips, plus a summary: `{n} matches in {m} issues · {ms} ms · ranked by relevance`.
- **Local results:**
  - the left column groups excerpts by issue, with a header showing the key, summary and status;
  - each excerpt shows its field caption (`SUMMARY`, `DESCRIPTION`, `COMMENT`), its author and date, and the snippet with the matched term highlighted (`#4A2E19` background, `#FFD2B0` text);
  - the right column previews the selected excerpt in context, with `Open at match` and `Open in new tab`;
  - a `Coverage of this search` panel lists each indexed project's state and ends with `Cached content only — not every issue on the server. Use Live Jira for server-wide text search.`
- **Live results:**
  - the generated JQL is shown in mono;
  - then `Results from {host} · page {n} · Jira matches whole words, not substrings`;
  - then result rows.

### 2.4 Releases

The middle pane has the header `{Project} / Releases` and an `Active & recent` / `Archived {n}` toggle.

- **Timeline:**
  - month labels, and one lane per dated version;
  - each bar runs from start date to release date in its state colour; the selected bar is filled and ringed;
  - a 2 px `accent` today line with a `Today · {d MMM}` tag;
  - clicking a bar selects that version.
- **List:** VERSION (name in mono, description below), STATE pill, PROGRESS (a split bar, done `#4CB57A` then in progress `#5A9BF6` on `#24272C`, captioned `{done} of {total} done`), RELEASE DATE (date plus timing label).
- **Detail pane:**
  - state pill, `{Project} · fix version` and `Open in Jira ↗`;
  - the name in mono, with the description;
  - date cards for Start, Release date and Timing;
  - a 10 px split progress bar with a legend: Done, In progress, To do;
  - `{total} issues · counted from Jira {hh:mm}`;
  - a warning box for unreleased versions with open issues: `{n} issues are not done.`;
  - a `NOT DONE` list, then `Show {n} done issues`;
  - `RELEASE NOTES`, built from issue summaries and grouped by type, with `Copy as Markdown`.

### 2.5 Epic hierarchy

The icon rail stays as on every other screen, and the sidebar panel stays open or hidden as the user left it. The left pane (380 px basis) shows `{Project} / Hierarchy`, `{e} epics · {n} issues`, followed by `· {m} from other projects` when there are any, a tree filter and `Expand all`. The tree has epics at level 1, child issues at level 2 and sub-tasks at level 3; each row shows a chevron, type icon, key, summary and status.

The hierarchy also loads, from other projects, the parents its issues name, the epic above such a parent that is not an epic, and the children its epics have. An epic from another project is listed after the project's own epics, with this project's issues under it (a sub-task whose parent story is in another project sits under that story, under its epic), and a child from another project is listed under this project's epic. Their rows end with `other project`, in words, not colour alone. Issues whose parent is in another project and was not loaded, or was loaded but is not an epic, and the sub-tasks under them, are listed in a `Parent in another project` group after the epics. Each row names the parent and says why it is not shown: `not found`, `Jira would not look it up`, `not looked up` (over the limit), `lookup failed`, `not cached` (offline), or `no epic here` for a parent that was loaded. A `No epic` group comes last; a row there whose parent in this project was not loaded says `parent {key} not loaded`. The tree filter matches the parent key shown on group rows.

When the lookups in other projects fail, are cut off at their limit, or run offline, a `warning` note under the header says what was not loaded and why, or how old the cached issues are. The tree is still shown; no error banner replaces it.

The epic graph has a header showing the epic key, summary, `{done} of {total} done` and a key: a solid line for child, a dashed `warning` line for blocks. An epic from another project has `(other project)` after its summary and `· other project` after its status, and a child card from another project has `· other project` after its status. The epic graph is drawn while an epic is selected; any other selected issue gets its connection graph (below). Revealing an issue under an epic in another project still names that epic in the status bar, and selecting the epic draws it. Hiding or showing the sidebar panel keeps the graph's scroll position: a wider pane scrolls the graph only as far as it still overflows, and the position comes back when the pane narrows again, unless the user has scrolled or changed epic in between.

The graph's geometry, in logical pixels, is:

| Element | Rule |
|---|---|
| Epic card | 260 × 72, top 40, centred horizontally |
| Child cards | 150 × 76, top 176, gap 36, row centred |
| Graph width | `max(children·150 + (children−1)·36 + 56, 700)` |
| Tree lines | epic bottom-centre down to y 144; a bus at y 144 from the first to the last child centre; a drop at each child centre from 144 to 176 |
| Sub-tasks | 112 × 32, left = child left + 22, top = 272 + 42·j |
| Sub-task rail | x = child left + 10, from y 252 to the last sub-task's centre, with a tick into each sub-task's centre |
| Adjacent block (left to right) | a straight arrow at y = child top + 50, from the source's right edge to 1 px before the target's left edge |
| Any other block | leaves the source at x = left + 142 (a strip kept clear of sub-tasks), runs down to lane y = content bottom + 16 + 12·k, across to x = target left + 142, then up to the target's bottom edge |
| Graph height | last lane y (or content bottom when there are no lanes) + 28 |

Block arrows are 2 px, dashed 5/4, `#F0954A`, with a filled head. Tree lines are 1.5 px `#4A5059`.

Clicking the epic card selects it and gives it a 2 px `accent` ring. Clicking a child or sub-task card selects that issue, so the pane then draws its connection graph. While an epic is selected, the epic graph draws that epic, even when it was selected from another issue's card. Under the epic graph, the bottom detail panel shows:

- key, type, status and assignee;
- the summary;
- `Blocked by` and `Blocks` lists, which include links outside the epic, marked `outside this epic`, and an `Other links` list of the remaining links, each labelled with its relation in Jira's words, as in the inspector's Linked issues;
- an `Open in tab` button.

Links to issues in another project are marked `(other project)`. Each link is a button, announced as `{relation} {key}: {summary}. Opens in a tab.`, that opens its issue in a tab; right-clicking one opens the linked issue's node menu when it is in the hierarchy. From the tree, `Tab` moves focus to the links, on the first; `Up` and `Down`, or `Left` and `Right`, step through them in the order shown, `Enter` opens one, `Shift+F10` or the Menu key opens the linked issue's node menu (or the status bar says it is not in the hierarchy), and `Shift+Tab` returns to the tree. The link the keyboard is on is outlined in `accent` and its key is preceded by `›`.

#### Connection graph

When the selected issue is not an epic, whatever its type, the graph pane shows how it is connected instead of the epic graph. Its header gives the issue's type, key and summary, `· how it is connected`, and a key: a solid line for `parent · child`, a thin line for `link`, a dashed `warning` line for `blocks`. Below the graph, the bottom panel shows the issue's key, type, status, assignee, summary and `Open in tab`; its links are the graph's cards, so they are not listed again.

- **The issue** is the focus card, in the middle.
- **Its parent chain** is above it, nearest first, in a centred column: its parent, then that parent's parent, as far up as is loaded. The first parent that was not loaded ends the chain. At most 5 parents are drawn, a drawing bound, and a chain that loops ends where it comes back round.
- **Its children** are in a row below it, each with its own children stacked under it on a rail, as sub-tasks are on the epic graph.
- **Its links**, of every type, are beside it in two columns, grouped by relation (case ignored) and in the order the issue lists them. Each group has a heading naming the relation in Jira's words from the issue's side, the same wording as the inspector's Linked issues. `is blocked by` goes on the left and `blocks` on the right; every other relation goes on whichever side has fewer cards, the left on a tie. Each link's line leaves the focus card's side, runs along a trunk in the gap and into the card.
- **Bounds:** a relation's group takes at most 5 places and all link groups at most 15 link cards, about eight a side, which is about the graph pane's height on a 1080p screen. Children take at most 6 places and a child's children 3. Where there are more, the last place is an `N more` card (dashed border) saying how many and of what, such as `7 more relates to links`; a relation with no room left is still drawn, as one such card.
- **Cards** show the issue's type icon, key, summary, status and, in words, `not loaded`, why a parent in another project was not loaded (as on its tree row), and `other project`. A card for an issue the hierarchy has not loaded is drawn from what the selected issue carries: a link's key, summary and status, or a parent's key. Each card is a button announced as `{relation} {key}: {summary} ({marks}). Opens in a tab.`, with `parent`, `child` or `Selected issue` as the relation for the chain, the children and the focus. An `N more` card is announced as `{what}, not drawn. Opens {key} in a tab, which lists them all.`
- **Opening:** a click opens the card's issue in a tab; an `N more` card opens the issue whose tab lists what it stands for. A right-click opens the issue's node menu, as on the tree, when it is in the hierarchy; otherwise the status bar says why there is none and that `Enter` opens it.
- **Keyboard:** from the tree, `Tab` puts the keyboard on the focus card. `Up`, `Down`, `Left` and `Right` move to the nearest card that way, counting distance across the way twice, and stay put when there is none. `Enter` opens the card's issue, `Shift+F10` or the Menu key opens its node menu as a right-click does, and `Shift+Tab` returns to the tree. The card the keyboard is on is outlined in `accent`, its key is preceded by `›`, and the graph scrolls to bring it into view.

The connection graph's geometry, in logical pixels, is:

| Element | Rule |
|---|---|
| Margin | 28 around the graph |
| Focus card | 240 × 76, centred horizontally, top = 28 + parents·(64 + 40) |
| Parent cards | 180 × 64, centred, 40 apart, the furthest at top 28 |
| Link columns | 180 wide, 80 from the focus card's sides, from the focus card's top; a 22 px heading per group, cards 64 tall and 10 apart, groups 18 apart |
| Link lines | from the focus card's side at its middle, along a trunk 40 from it, into the card's inner edge at its middle |
| Children | 180 × 64, 20 apart, row centred, top = the lower of the focus card's and the link columns' bottoms + 48; a bus 20 above them, joined to the focus card's bottom centre |
| Children's children | 160 × 32, left = child left + 20, top = child bottom + 14 + 42·j, on a rail at child left + 10 |
| Graph width | `max(top row, children row) + 56`, at least 640; the top row is 760 with links (240 + 2·(80 + 180)) and 240 without; the children row is `places·180 + (places−1)·20` |
| Graph height | the lowest card's bottom + 28 |

## 3. Copy derived from data

| Situation | Copy |
|---|---|
| More pages on the server, total unknown | `{loaded} loaded · more on server` |
| Last page reached | `{loaded} loaded · all results` |
| Approximate total known | `{loaded} of {total} loaded` |
| Relative age | under 1 minute `now`; under 1 hour `{m}m`; under 1 day `{h}h`; under 7 days `{d}d`; under 8 weeks `{w}w`; otherwise `{d} {Mon}` |
| Freshness: live | `Fresh from server · {HH:MM}` |
| Freshness: cache | `Cached · {age} old` |
| Freshness: demo | `Demo data` |
| Project index: complete | `{KEY} full` |
| Project index: comments partial | `{KEY} comments partial` |
| Project index: last sync failed | `{KEY} sync failed` |
| Timing: unreleased | `in {n} days`, `tomorrow`, `today` |
| Timing: overdue | `{n} days overdue`, `1 day overdue` |
| Timing: released or archived | `released` |
| Timing: no release date | `no release date` |

## 4. Accessibility

- **Real controls:** every clickable element is a real control with keyboard focus, and icon-only buttons carry accessible labels.
- **Colour:** status, version state and priority always carry text or an accessible label as well as colour.
- **Overlays:** they trap focus and close with `Esc`.
- **Keyboard:** the tree supports arrow-key expand and collapse; `Tab` moves to the graph, where the arrow keys move between the connection graph's cards (or an epic's links) and `Enter` opens one in a tab.
- **Narrow windows:** panes stack in wrapping order; the graph scrolls horizontally.

## 5. Deviations from the canvas mock-ups

These are deliberate, because the data the mock-ups showed is not available through the API:

- **Status colours:** "In review" shares the `InProgress` colours, because Jira guarantees only status categories.
- **Totals:** list totals like "50 of 128" appear only when the server returns an approximate total.
- **Coverage figures:** a percentage such as "PLAT 62%" is replaced by complete, partial or failed, because the server total is unknown to the cache.
- **Sidebar counts:** shown only for views whose results are already loaded.
- **Release writes:** `Release…`, `Archive…` and `Edit dates` are deferred to a later plan; the first slice is read-only.
- **Graph tools:** zoom and Fit are deferred, so the graph renders at 100% and scrolls.
- **Other deferred controls:** `Group`, `Columns`, `Run as JQL` and `open beside` in Quick lookup, and `Add child issue`.
