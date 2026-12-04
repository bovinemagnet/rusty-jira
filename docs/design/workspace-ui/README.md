# Workspace UI screen designs

These are the source files of the screen designs that [`../2026-12-04-workspace-ui-design.md`](../2026-12-04-workspace-ui-design.md) specifies. All the data in them is synthetic and matches the demo workspace.

| File | Screen | Spec section |
|---|---|---|
| `Main.dc.html` | Workspace: three panes, title bar and status bar | §2.1 |
| `QuickLookup.dc.html` | Quick lookup overlay (`Ctrl/Cmd+K`) | §2.2 |
| `ContentSearch.dc.html` | Content search overlay (`Ctrl/Cmd+Shift+F`) | §2.3 |
| `Releases.dc.html` | Releases: project fix versions | §2.4 |
| `Hierarchy.dc.html` | Epic hierarchy: tree and node graph | §2.5 |
| `canvas.json` | Board layout: positions, frame sizes (1440 × 900) and titles | — |

## Reading the files

Each `.dc.html` file is one screen. The markup sits inside `<x-dc>` and uses inline styles. The `<script type="text/x-dc">` block at the end holds the sample data and the click behaviour; for example, `renderVals()` in `Main.dc.html` lists the issue rows.

The files rely on a design-canvas runtime that is not included here (`support.js`). Opened directly in a browser, they do not render as designed. Read them as a reference for exact colours, spacing, copy and sample data.

Where a file and the specification disagree, the specification wins: its §5 lists the deliberate deviations.
