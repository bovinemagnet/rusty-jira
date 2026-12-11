//! Screen 4 — Releases: project fix versions timeline, list, and detail pane
//! (docs/design/2026-12-04-workspace-ui-design.md §2.4 & §5).

use crate::actions::{
    FitTimeline, ToggleTimelineFocus, ZoomTimelineIn, ZoomTimelineOut, ZoomToRelease,
    default_bindings, shortcut_label,
};
use crate::appearance::mono_font;
use crate::icons::{StrokeIcon, stroke_icon};
use crate::timeline_zoom::{DateRange, TimelineZoom, version_range};
use crate::tokens::{
    Palette, format_clock_time, incomplete_snapshot_note, local_date, local_offset, row_background,
    status_pill_colors, version_state_colors,
};
use chrono::{DateTime, Datelike, Duration, FixedOffset, Months, NaiveDate, Utc};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point,
    ScrollEvent, SharedString, StatefulInteractiveElement, Styled, Window, canvas, div, px,
    relative,
};
use gpui_component::Sizable;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::tooltip::Tooltip;
use rusty_jira_domain::*;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Debug, Clone, Default)]
pub struct ReleasesState {
    pub project_key: Option<ProjectKey>,
    pub project_name: String,
    pub versions: Vec<ProjectVersion>,
    pub project_issues: Vec<Issue>,
    pub fetched_at: Option<DateTime<Utc>>,
    /// Whether `project_issues` holds only the first part of the project's issues, cut off at
    /// the read's bound.
    pub incomplete: bool,
    pub show_archived: bool,
    pub selected_version_id: Option<String>,
    pub show_done_issues: bool,
    /// What part of the timeline's dates is shown (#9).
    pub zoom: TimelineZoom,
    /// Whether the timeline has the Release Detail pane's width, with the pane hidden.
    pub focus_timeline: bool,
    /// Scrolling and dragging on the timeline, carried between pointer events.
    gesture: TimelineGesture,
    /// Where the timeline was last drawn, in window coordinates, for placing the pointer.
    pub timeline_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// Scrolling and dragging on the timeline, carried between pointer events.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct TimelineGesture {
    /// Cmd/Ctrl-scroll not yet used for a zoom step, in pixels; up is positive.
    zoom_scroll: f32,
    /// Scroll not yet used for a whole day of panning, in pixels; later is positive.
    pan_scroll: f32,
    /// Where a drag started, and the zoom then.
    drag: Option<(f32, TimelineZoom)>,
}

/// How far a Cmd/Ctrl-scroll goes for one zoom step, in pixels.
const SCROLL_ZOOM_STEP: f32 = 40.0;

/// The pixels a mouse wheel's line of scrolling counts for.
const SCROLL_LINE_HEIGHT: f32 = 20.0;

/// A change to the Releases timeline's zoom, from a key, menu item, button or mouse gesture.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineCommand {
    /// One level closer, around the date `anchor` (0 to 1) of the way across.
    ZoomIn { anchor: f32 },
    /// One level further out, around the date `anchor` of the way across.
    ZoomOut { anchor: f32 },
    /// Show every date.
    FitAll,
    /// Select the release with this id and fit the timeline to its dates.
    ZoomToRelease(String),
    /// Fit the timeline to the selected release, or the first listed one.
    ZoomToSelected,
    /// Centre the zoomed timeline on today.
    Today,
    /// Move the zoomed timeline by this fraction of what is shown; negative is earlier.
    Pan(f32),
    /// Hide the Release Detail pane to give the timeline its width, or bring the pane back.
    ToggleFocus,
    /// A scroll over the timeline, in pixels (up and left are positive): with Cmd/Ctrl it zooms
    /// around the date `anchor` of the way across, otherwise it pans a zoomed timeline `width`
    /// pixels wide by its sideways movement or, when it has none, its up and down movement
    /// (Shift and the wheel arrive as either, by platform).
    Scroll {
        dx: f32,
        dy: f32,
        secondary: bool,
        anchor: f32,
        width: f32,
    },
    /// The primary button went down `x` pixels from the timeline's left edge.
    DragStart { x: f32 },
    /// The pointer moved to `x` pixels from the left edge of a timeline `width` pixels wide,
    /// with the button down.
    DragTo { x: f32, width: f32 },
    /// The button came up, or moved without being down.
    DragEnd,
    /// Open the context menu of the release with this id at `position` in the window. The
    /// workspace opens menus; the state leaves this alone.
    OpenReleaseMenu {
        version_id: String,
        position: Point<Pixels>,
    },
}

/// Today's date where the user is, as the Releases screen counts it.
pub fn local_today() -> NaiveDate {
    let now = Utc::now();
    local_date(now, local_offset(now))
}

/// Whether `version` has a bar among the dates `view` shows, with dates outside `data` counted
/// at its edge, as the timeline draws them.
fn shows_in(version: &ProjectVersion, data: DateRange, view: DateRange) -> bool {
    version_range(version).is_some_and(|range| {
        data.clamp(range.end) >= view.start && data.clamp(range.start) <= view.end
    })
}

impl ReleasesState {
    /// The releases in the tab shown: archived ones or the rest.
    fn tab_versions(&self) -> impl Iterator<Item = &ProjectVersion> {
        self.versions
            .iter()
            .filter(|v| v.archived == self.show_archived)
    }

    /// The dates the whole timeline covers for the tab shown (see [`timeline_data_range`]).
    pub fn timeline_data_range(&self, today: NaiveDate) -> DateRange {
        let tab: Vec<ProjectVersion> = self.tab_versions().cloned().collect();
        timeline_data_range(&tab, today)
    }

    /// The releases the list shows: the tab's releases, and while the timeline is zoomed only
    /// those with a bar among the dates shown.
    pub fn listed_versions(&self, today: NaiveDate) -> Vec<&ProjectVersion> {
        if !self.zoom.is_zoomed() {
            return self.tab_versions().collect();
        }
        let data = self.timeline_data_range(today);
        let view = self.zoom.view(data);
        self.tab_versions()
            .filter(|v| shows_in(v, data, view))
            .collect()
    }

    /// Applies `command` to the timeline's zoom. Zooming to a release selects it, as clicking
    /// it would; a release without a release date has nothing to zoom to and changes nothing.
    pub fn apply_timeline(&mut self, command: TimelineCommand, today: NaiveDate) {
        let data = self.timeline_data_range(today);
        self.zoom = match command {
            TimelineCommand::ZoomIn { anchor } => self.zoom.zoom_in(data, anchor),
            TimelineCommand::ZoomOut { anchor } => self.zoom.zoom_out(data, anchor),
            TimelineCommand::FitAll => TimelineZoom::FitAll,
            TimelineCommand::Today => self.zoom.centred_on(data, today),
            TimelineCommand::Pan(frac) => self.zoom.pan_frac(data, frac),
            TimelineCommand::ToggleFocus => {
                self.focus_timeline = !self.focus_timeline;
                return;
            }
            TimelineCommand::Scroll {
                dx,
                dy,
                secondary,
                anchor,
                width,
            } => {
                if secondary {
                    self.scroll_zoom(dy, anchor, data)
                } else {
                    let moved = if dx != 0.0 { dx } else { dy };
                    self.scroll_pan(-moved, width, data)
                }
            }
            TimelineCommand::DragStart { x } => {
                self.gesture.drag = self.zoom.is_zoomed().then_some((x, self.zoom));
                return;
            }
            TimelineCommand::DragTo { x, width } => match self.gesture.drag {
                Some((start, zoom)) if width > 0.0 => zoom.pan_frac(data, (start - x) / width),
                _ => return,
            },
            TimelineCommand::DragEnd => {
                self.gesture.drag = None;
                return;
            }
            TimelineCommand::OpenReleaseMenu { .. } => return,
            TimelineCommand::ZoomToSelected => {
                let listed = self.listed_versions(today);
                let id = self
                    .selected_version_id
                    .as_deref()
                    .and_then(|id| self.tab_versions().find(|v| v.id == id))
                    .or_else(|| listed.first().copied())
                    .map(|v| v.id.clone());
                if let Some(id) = id {
                    self.apply_timeline(TimelineCommand::ZoomToRelease(id), today);
                }
                return;
            }
            TimelineCommand::ZoomToRelease(id) => {
                let Some(range) = self
                    .tab_versions()
                    .find(|v| v.id == id)
                    .and_then(version_range)
                else {
                    return;
                };
                self.selected_version_id = Some(id);
                self.show_done_issues = false;
                TimelineZoom::fitted_to(range, data)
            }
        };
    }

    /// The zoom after a Cmd/Ctrl-scroll of `dy` pixels: one step in or out around `anchor` once
    /// the scrolls since the last step add up to [`SCROLL_ZOOM_STEP`].
    fn scroll_zoom(&mut self, dy: f32, anchor: f32, data: DateRange) -> TimelineZoom {
        self.gesture.zoom_scroll += dy;
        let step = self.gesture.zoom_scroll;
        if step.abs() < SCROLL_ZOOM_STEP {
            return self.zoom;
        }
        self.gesture.zoom_scroll = 0.0;
        if step > 0.0 {
            self.zoom.zoom_in(data, anchor)
        } else {
            self.zoom.zoom_out(data, anchor)
        }
    }

    /// The zoom after panning by `later` pixels of a timeline `width` pixels wide, in whole days,
    /// keeping the rest for the next scroll. A fitted timeline does not pan.
    fn scroll_pan(&mut self, later: f32, width: f32, data: DateRange) -> TimelineZoom {
        if !self.zoom.is_zoomed() || width <= 0.0 {
            return self.zoom;
        }
        let days_per_px = self.zoom.view(data).days() as f32 / width;
        self.gesture.pan_scroll += later;
        let days = (self.gesture.pan_scroll * days_per_px).trunc();
        self.gesture.pan_scroll -= days / days_per_px;
        self.zoom.pan_days(data, days as i64)
    }

    /// Selects the listed release after the selected one, or before it when `forward` is false,
    /// staying put at either end, as clicking it would. A selection outside the tab counts as the
    /// first listed release, which is the one shown for it; a selection in the tab that a zoomed
    /// timeline leaves out of the list moves to the first listed release.
    pub fn step_selection(&mut self, forward: bool, today: NaiveDate) {
        let listed: Vec<String> = self
            .listed_versions(today)
            .into_iter()
            .map(|v| v.id.clone())
            .collect();
        let selected = self.selected_version_id.as_deref();
        let next = match selected.and_then(|id| listed.iter().position(|l| l == id)) {
            Some(at) if forward => (at + 1).min(listed.len().saturating_sub(1)),
            Some(at) => at.saturating_sub(1),
            None if selected.is_some_and(|id| self.tab_versions().any(|v| v.id == id)) => 0,
            None if forward => 1.min(listed.len().saturating_sub(1)),
            None => 0,
        };
        if let Some(id) = listed.get(next) {
            self.selected_version_id = Some(id.clone());
            self.show_done_issues = false;
        }
    }
}

#[derive(Debug, Clone)]
pub struct VersionStats<'a> {
    pub version: &'a ProjectVersion,
    pub state: VersionState,
    pub done: Vec<&'a Issue>,
    pub in_progress: Vec<&'a Issue>,
    pub to_do: Vec<&'a Issue>,
}

impl<'a> VersionStats<'a> {
    pub fn total(&self) -> usize {
        self.done.len() + self.in_progress.len() + self.to_do.len()
    }

    pub fn open_issues(&self) -> Vec<&'a Issue> {
        let mut out = Vec::with_capacity(self.in_progress.len() + self.to_do.len());
        out.extend(self.in_progress.iter().copied());
        out.extend(self.to_do.iter().copied());
        out
    }
}

pub fn compute_version_stats<'a>(
    version: &'a ProjectVersion,
    issues: &'a [Issue],
    today: NaiveDate,
) -> VersionStats<'a> {
    let mut done = Vec::new();
    let mut in_progress = Vec::new();
    let mut to_do = Vec::new();
    for issue in issues {
        if issue
            .fix_versions
            .iter()
            .any(|v| v.eq_ignore_ascii_case(&version.name))
        {
            match issue.status.category {
                StatusCategory::Done => done.push(issue),
                StatusCategory::InProgress => in_progress.push(issue),
                StatusCategory::ToDo | StatusCategory::Unknown => to_do.push(issue),
            }
        }
    }
    VersionStats {
        version,
        state: version.state(today),
        done,
        in_progress,
        to_do,
    }
}

/// Builds Markdown release notes grouped by issue type (§2.4).
pub fn build_release_notes_markdown(issues: &[&Issue]) -> String {
    if issues.is_empty() {
        return "_No issues assigned to this fix version._".to_owned();
    }
    let mut groups: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for issue in issues {
        let bucket = match issue.issue_type.name.to_ascii_lowercase().as_str() {
            "story" | "epic" => "Features",
            "bug" => "Fixes",
            "task" | "sub-task" => "Tasks",
            _ => "Other",
        };
        groups
            .entry(bucket)
            .or_default()
            .push(format!("- {} ({})", issue.summary, issue.key));
    }

    let order = ["Features", "Fixes", "Tasks", "Other"];
    let mut sections = Vec::new();
    for heading in order {
        if let Some(items) = groups.get(heading) {
            sections.push(format!("### {heading}\n{}", items.join("\n")));
        }
    }
    sections.join("\n\n")
}

#[derive(Debug, Clone)]
pub struct TimelinePlacement {
    pub version_id: String,
    pub name: String,
    pub state: VersionState,
    pub left_frac: f32,
    pub width_frac: f32,
    pub lane: usize,
    /// The real start or release date, as text, of a version that falls outside the drawn range
    /// and is shown at its edge instead.
    pub edge_note: Option<String>,
    /// Where the label goes, so that it stays inside the timeline.
    pub label_side: TimelineLabelSide,
    /// Whether the bar starts before the dates shown, and is cut at the left edge.
    pub continues_before: bool,
    /// Whether the bar ends after the dates shown, and is cut at the right edge.
    pub continues_after: bool,
}

impl TimelinePlacement {
    /// The bar's label: the version name, followed by the real date when it is outside the range.
    pub fn label(&self) -> String {
        match &self.edge_note {
            Some(note) => format!("{} · {note}", self.name),
            None => self.name.clone(),
        }
    }
}

/// Where a timeline bar's label is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineLabelSide {
    /// To the right of the bar.
    After,
    /// To the left of the bar, which is pinned to the right edge.
    Before,
    /// Over the bar, which reaches the right edge from the left half of the timeline.
    Inside,
}

/// The most month ticks the timeline draws; longer ranges tick every few months or years.
pub const MAX_TIMELINE_TICKS: usize = 36;

#[derive(Debug, Clone)]
pub struct TimelineGeometry {
    /// Labelled ticks, at a fraction of the way across the dates shown.
    pub ticks: Vec<(String, f32)>,
    /// Where today falls, or `None` when it is outside the dates shown.
    pub today_frac: Option<f32>,
    pub today_label: String,
    pub bars: Vec<TimelinePlacement>,
}

/// How far either side of today a date may lie and still set the timeline's range. Release plans
/// rarely reach more than a few years ahead, and ten years either side keeps the history of a
/// long-lived project; dates beyond that (such as 9999-12-31 for "someday") are shown at the edge.
pub const TIMELINE_WINDOW_YEARS: u32 = 10;

/// The narrowest bar, as a fraction of the timeline.
const MIN_BAR_FRAC: f32 = 0.02;

/// The dates the whole timeline covers: from the first of the month of the earliest start or
/// release date to 20 days after the latest, including today, and at least 30 days. Only dates
/// within [`TIMELINE_WINDOW_YEARS`] of today count; a version with a date outside that is drawn
/// at the edge, with the real date in its `edge_note`.
pub fn timeline_data_range(versions: &[ProjectVersion], today: NaiveDate) -> DateRange {
    let window = Months::new(TIMELINE_WINDOW_YEARS * 12);
    let window_start = today.checked_sub_months(window).unwrap_or(NaiveDate::MIN);
    let window_end = today.checked_add_months(window).unwrap_or(NaiveDate::MAX);
    let mut dates: Vec<NaiveDate> = vec![today];
    dates.extend(
        versions
            .iter()
            .flat_map(|v| [v.start_date, v.release_date])
            .flatten()
            .filter(|d| (window_start..=window_end).contains(d)),
    );
    let min_raw = dates.iter().copied().min().unwrap_or(today);
    let max_raw = dates.iter().copied().max().unwrap_or(today);
    let start = min_raw.with_day(1).unwrap_or(min_raw);
    let end = max_raw
        .checked_add_signed(Duration::days(20))
        .unwrap_or(max_raw)
        .max(
            start
                .checked_add_signed(Duration::days(30))
                .unwrap_or(start),
        );
    DateRange { start, end }
}

/// Places the dated versions on a timeline that fits every date (see [`timeline_data_range`]).
pub fn compute_timeline(versions: &[ProjectVersion], today: NaiveDate) -> TimelineGeometry {
    compute_timeline_in(versions, today, &TimelineZoom::FitAll)
}

/// Places the dated versions on the timeline as `zoom` shows it. Only versions with a release
/// date and some of their dates in view get a bar, in lanes `0..n` in the order given; a bar
/// that runs past an edge of the view is cut there and marked as continuing.
pub fn compute_timeline_in(
    versions: &[ProjectVersion],
    today: NaiveDate,
    zoom: &TimelineZoom,
) -> TimelineGeometry {
    let data = timeline_data_range(versions, today);
    let view = zoom.view(data);
    let frac = |d: NaiveDate| view.frac_of(d).clamp(0.0, 1.0);

    let ticks = timeline_ticks(view)
        .into_iter()
        .map(|(label, d)| (label, frac(d)))
        .collect();

    let mut bars = Vec::new();
    for v in versions {
        let Some(rd) = v.release_date else {
            continue;
        };
        let sd = v
            .start_date
            .unwrap_or_else(|| rd.checked_sub_signed(Duration::days(14)).unwrap_or(rd));
        if !shows_in(v, data, view) {
            continue;
        }
        // Dates outside the data range are drawn at its edge.
        let (shown_start, shown_end) = (data.clamp(sd), data.clamp(rd));
        let left_frac = frac(shown_start).min(1.0 - MIN_BAR_FRAC);
        let right_frac = frac(shown_end).max(left_frac + MIN_BAR_FRAC).min(1.0);

        let mut notes = Vec::new();
        if let Some(start) = v.start_date.filter(|d| !data.contains(*d)) {
            notes.push(format!("start {}", start.format("%-d %b %Y")));
        }
        if !data.contains(rd) {
            notes.push(format!("release {}", rd.format("%-d %b %Y")));
        }

        bars.push(TimelinePlacement {
            version_id: v.id.clone(),
            name: v.name.clone(),
            state: v.state(today),
            left_frac,
            width_frac: right_frac - left_frac,
            lane: bars.len(),
            edge_note: (!notes.is_empty()).then(|| notes.join(" · ")),
            label_side: if rd <= view.end {
                TimelineLabelSide::After
            } else if left_frac >= 0.5 {
                TimelineLabelSide::Before
            } else {
                TimelineLabelSide::Inside
            },
            continues_before: shown_start < view.start,
            continues_after: shown_end > view.end,
        });
    }

    TimelineGeometry {
        ticks,
        today_frac: view.contains(today).then(|| frac(today)),
        today_label: format!("Today · {}", today.format("%-d %b")),
        bars,
    }
}

/// Labelled ticks for the dates in `view`, at most [`MAX_TIMELINE_TICKS`] of them: months for
/// views longer than a quarter (see [`month_ticks`]), Mondays for views longer than three weeks,
/// and every day for closer views. Day and week ticks name the month, and the year on the first
/// tick and where it changes (`28 Dec`, `4 Jan 2027`).
pub fn timeline_ticks(view: DateRange) -> Vec<(String, NaiveDate)> {
    let days = view.days();
    if days > 92 {
        return month_ticks(view.start, view.end);
    }
    let (first, step) = if days > 21 {
        let to_monday = (7 - view.start.weekday().num_days_from_monday()) % 7;
        (
            view.start
                .checked_add_signed(Duration::days(i64::from(to_monday))),
            7,
        )
    } else {
        (Some(view.start), 1)
    };
    let mut ticks: Vec<(String, NaiveDate)> = Vec::new();
    let mut next = first;
    while let Some(tick) = next.filter(|d| *d <= view.end) {
        if ticks.len() >= MAX_TIMELINE_TICKS {
            break;
        }
        let year_changes = ticks
            .last()
            .is_none_or(|(_, prev)| prev.year() != tick.year());
        let month_changes = ticks
            .last()
            .is_none_or(|(_, prev)| prev.month() != tick.month());
        let format = if year_changes {
            "%-d %b %Y"
        } else if step == 7 || month_changes {
            "%-d %b"
        } else {
            "%-d"
        };
        ticks.push((tick.format(format).to_string(), tick));
        next = tick.checked_add_signed(Duration::days(step));
    }
    ticks
}

/// Labelled ticks on the first of a month from `start` to `end`, at most [`MAX_TIMELINE_TICKS`]
/// of them. Every month is ticked when that fits, labelled `Feb`, or `Jan 2027` on the first tick
/// and in January; otherwise every 2, 3 or 6 months (`Jan 2027`), or every whole number of years
/// (`2027`), aligned to the calendar.
pub fn month_ticks(start: NaiveDate, end: NaiveDate) -> Vec<(String, NaiveDate)> {
    let month_index = |d: NaiveDate| i64::from(d.year()) * 12 + i64::from(d.month0());
    let first = month_index(start) + i64::from(start.day() > 1);
    let last = month_index(end);
    if last < first {
        return Vec::new();
    }
    let cap = MAX_TIMELINE_TICKS as i64;
    // Both are positive and far from overflow: a date spans fewer than 7 million months.
    let needed = (last - first + cap) / cap;
    let stride = [1, 2, 3, 6, 12]
        .into_iter()
        .find(|s| *s >= needed)
        .unwrap_or((needed + 11) / 12 * 12);
    let format = match stride {
        1 => "%b",
        2..=11 => "%b %Y",
        _ => "%Y",
    };

    let mut ticks = Vec::new();
    let mut m = first + (stride - first.rem_euclid(stride)) % stride;
    while m <= last && ticks.len() < MAX_TIMELINE_TICKS {
        let tick = i32::try_from(m.div_euclid(12))
            .ok()
            .and_then(|year| NaiveDate::from_ymd_opt(year, (m.rem_euclid(12) + 1) as u32, 1));
        let Some(tick) = tick else {
            break;
        };
        let format = if stride == 1 && (ticks.is_empty() || tick.month() == 1) {
            "%b %Y"
        } else {
            format
        };
        ticks.push((tick.format(format).to_string(), tick));
        m += stride;
    }
    ticks
}

/// A release's name for assistive technology: its name, dates and state, so that its bar does
/// not rely on colour alone.
pub(crate) fn release_accessible_name(version: &ProjectVersion, state: VersionState) -> String {
    let day = |d: NaiveDate| d.format("%-d %b %Y").to_string();
    let dates = match (version.start_date, version.release_date) {
        (Some(start), Some(release)) => format!("{} to {}", day(start), day(release)),
        (None, Some(release)) => format!("release date {}", day(release)),
        (Some(start), None) => format!("from {}", day(start)),
        (None, None) => "no dates".to_owned(),
    };
    format!("{}, {dates}, {}", version.name, state.label())
}

/// A timeline button's tooltip: its name, and its key from the binding table when it has one.
fn timeline_tooltip(label: &str, command: &TimelineCommand) -> String {
    let action: Option<Box<dyn gpui::Action>> = match command {
        TimelineCommand::ZoomIn { .. } => Some(Box::new(ZoomTimelineIn)),
        TimelineCommand::ZoomOut { .. } => Some(Box::new(ZoomTimelineOut)),
        TimelineCommand::FitAll => Some(Box::new(FitTimeline)),
        TimelineCommand::ZoomToSelected | TimelineCommand::ZoomToRelease(_) => {
            Some(Box::new(ZoomToRelease))
        }
        TimelineCommand::ToggleFocus => Some(Box::new(ToggleTimelineFocus)),
        TimelineCommand::Today
        | TimelineCommand::Pan(_)
        | TimelineCommand::Scroll { .. }
        | TimelineCommand::DragStart { .. }
        | TimelineCommand::DragTo { .. }
        | TimelineCommand::DragEnd
        | TimelineCommand::OpenReleaseMenu { .. } => None,
    };
    let keys = action.and_then(|action| {
        default_bindings()
            .into_iter()
            .find(|binding| binding.action.partial_eq(action.as_ref()))
            .map(|binding| shortcut_label(binding.keys))
    });
    match keys {
        Some(keys) => format!("{label} ({keys})"),
        None => label.to_owned(),
    }
}

/// The detail pane's start date, release date and the time the issues were counted. Start and
/// release are calendar dates and shown as they are; the count time is an instant, shown at
/// `offset`.
fn detail_time_labels(
    ver: &ProjectVersion,
    fetched_at: Option<DateTime<Utc>>,
    offset: FixedOffset,
) -> (String, String, String) {
    let date_label = |d: Option<NaiveDate>| {
        d.map(|d| d.format("%-d %b %Y").to_string())
            .unwrap_or_else(|| "—".to_owned())
    };
    let fetched = fetched_at
        .map(|t| format_clock_time(t, offset))
        .unwrap_or_else(|| "now".to_owned());
    (
        date_label(ver.start_date),
        date_label(ver.release_date),
        fetched,
    )
}

/// Renders Screen 4: (middle Releases Timeline + List pane, right Release Detail pane).
/// `jira_closed` says why a release cannot be opened in Jira, if so; its button is then dimmed.
#[allow(clippy::too_many_arguments)]
pub fn render_releases_panes<V: 'static>(
    state: &ReleasesState,
    site_base_url: &str,
    jira_closed: Option<&'static str>,
    pal: &Palette,
    dark: bool,
    stripes: ZebraStripes,
    cx: &mut Context<V>,
    on_toggle_archived: impl Fn(bool, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_select_version: impl Fn(String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_toggle_done: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_open_issue: impl Fn(IssueKey, String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_copy_md: impl Fn(String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_open_url: impl Fn(Result<String, JiraError>, &mut V, &mut Window, &mut Context<V>)
    + Clone
    + 'static,
    on_timeline: impl Fn(TimelineCommand, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
) -> (AnyElement, AnyElement) {
    let mono = mono_font(cx);
    let now = Utc::now();
    let now_offset = local_offset(now);
    let today = local_date(now, now_offset);
    let archived_count = state.versions.iter().filter(|v| v.archived).count();
    let visible_versions: Vec<&ProjectVersion> = state
        .versions
        .iter()
        .filter(|v| v.archived == state.show_archived)
        .collect();

    // The list follows the timeline's zoom; the detail pane keeps showing a selected release
    // that panning has moved out of the list.
    let listed_versions = state.listed_versions(today);
    let selected = state
        .selected_version_id
        .as_deref()
        .and_then(|id| visible_versions.iter().copied().find(|v| v.id == id))
        .or_else(|| listed_versions.first().copied())
        .or_else(|| visible_versions.first().copied());

    let visible_owned: Vec<ProjectVersion> = visible_versions.iter().copied().cloned().collect();
    let timeline = compute_timeline_in(&visible_owned, today, &state.zoom);
    let zoom_label = state.zoom.label(state.timeline_data_range(today));

    // The timeline header: what is shown, and buttons for every zoom key.
    let timeline_button = |id: &'static str, label: &'static str, command: TimelineCommand| {
        let on_timeline = on_timeline.clone();
        div().debug_selector(move || id.to_owned()).child(
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .tooltip(timeline_tooltip(label, &command))
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_timeline(command.clone(), this, window, cx);
                })),
        )
    };
    let timeline_header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .debug_selector(|| "timeline-zoom-label".to_owned())
                .text_size(px(12.0))
                .text_color(pal.text_secondary)
                .child(zoom_label),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(timeline_button(
                    "timeline-zoom-out",
                    "Zoom out",
                    TimelineCommand::ZoomOut { anchor: 0.5 },
                ))
                .child(timeline_button(
                    "timeline-zoom-in",
                    "Zoom in",
                    TimelineCommand::ZoomIn { anchor: 0.5 },
                ))
                .child(timeline_button(
                    "timeline-fit",
                    "Fit all",
                    TimelineCommand::FitAll,
                ))
                .child(timeline_button(
                    "timeline-today",
                    "Today",
                    TimelineCommand::Today,
                ))
                .child(timeline_button(
                    "timeline-focus",
                    if state.focus_timeline {
                        "Show details"
                    } else {
                        "Focus timeline"
                    },
                    TimelineCommand::ToggleFocus,
                )),
        );
    let lane_h = 22.0_f32;
    let timeline_h = (timeline.bars.len().max(2) as f32 * lane_h + 24.0).max(96.0);

    // The timeline spans its pane: ticks, bars and today's marker are placed as fractions of
    // its width, so they follow the pane as the window or panes are resized.
    let mut tick_labels = div().relative().h(px(18.0)).w_full().overflow_hidden();
    let bounds_cell = state.timeline_bounds.clone();
    // Where the pointer is across the timeline, from 0 at its left edge, and its width.
    let across = move |position: Point<Pixels>| {
        bounds_cell.get().map(|bounds: Bounds<Pixels>| {
            let width = f32::from(bounds.size.width);
            (f32::from(position.x - bounds.origin.x), width)
        })
    };
    let mut timeline_canvas = div()
        .id("releases-timeline")
        .debug_selector(|| "releases-timeline".to_owned())
        .role(gpui::Role::Group)
        .aria_label("Releases timeline")
        .relative()
        .h(px(timeline_h))
        .w_full()
        .overflow_hidden()
        .child({
            let cell = state.timeline_bounds.clone();
            canvas(move |bounds, _, _| cell.set(Some(bounds)), |_, _, _, _| {})
                .absolute()
                .size_full()
        })
        .on_scroll({
            let on_timeline = on_timeline.clone();
            let across = across.clone();
            let zoomed = state.zoom.is_zoomed();
            cx.listener(move |this, event: &ScrollEvent, window, cx| {
                let Some((x, width)) = across(event.position) else {
                    return;
                };
                let secondary = event.modifiers.secondary(cx);
                if !secondary && !zoomed {
                    return;
                }
                let delta = event.delta.pixel_delta(px(SCROLL_LINE_HEIGHT));
                let command = TimelineCommand::Scroll {
                    dx: f32::from(delta.x),
                    dy: f32::from(delta.y),
                    secondary,
                    anchor: if width > 0.0 {
                        (x / width).clamp(0.0, 1.0)
                    } else {
                        0.5
                    },
                    width,
                };
                on_timeline(command, this, window, cx);
                cx.stop_propagation();
            })
        })
        .on_mouse_down(MouseButton::Left, {
            let on_timeline = on_timeline.clone();
            let across = across.clone();
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                if let Some((x, _)) = across(event.position) {
                    on_timeline(TimelineCommand::DragStart { x }, this, window, cx);
                }
            })
        })
        .on_mouse_move({
            let on_timeline = on_timeline.clone();
            cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
                let command = match (event.pressed_button, across(event.position)) {
                    (Some(MouseButton::Left), Some((x, width))) => {
                        TimelineCommand::DragTo { x, width }
                    }
                    _ => TimelineCommand::DragEnd,
                };
                on_timeline(command, this, window, cx);
            })
        })
        .on_mouse_up(MouseButton::Left, {
            let on_timeline = on_timeline.clone();
            cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                on_timeline(TimelineCommand::DragEnd, this, window, cx);
            })
        });

    for (label, f) in &timeline.ticks {
        tick_labels = tick_labels.child(
            div()
                .absolute()
                .left(relative(*f))
                .top(px(0.0))
                .whitespace_nowrap()
                .text_size(px(11.0))
                .text_color(pal.text_caption)
                .child(label.clone()),
        );
        timeline_canvas = timeline_canvas.child(
            div()
                .absolute()
                .left(relative(*f))
                .top(px(0.0))
                .bottom(px(0.0))
                .w(px(1.0))
                .bg(pal.border_row),
        );
    }

    // Today vertical line + badge, when today is among the dates shown.
    if let Some(today_frac) = timeline.today_frac {
        timeline_canvas = timeline_canvas
            .child(
                div()
                    .absolute()
                    .left(relative(today_frac))
                    .top(px(0.0))
                    .bottom(px(14.0))
                    .w(px(2.0))
                    .bg(pal.accent),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(today_frac))
                    // Centred on the line, except near the left edge where it would be cut off.
                    .when(today_frac > 0.1, |badge| badge.ml(px(-36.0)))
                    .bottom(px(0.0))
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(pal.accent)
                    .whitespace_nowrap()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.accent_on)
                    .child(timeline.today_label.clone()),
            );
    }

    for bar in &timeline.bars {
        let is_sel = selected.is_some_and(|s| s.id == bar.version_id);
        let sc = version_state_colors(bar.state, dark);
        let by = bar.lane as f32 * lane_h + 2.0;
        let vid = bar.version_id.clone();
        let select_cb = on_select_version.clone();
        let zoom_cb = on_timeline.clone();
        let menu_vid = bar.version_id.clone();
        let menu_cb = on_timeline.clone();
        let bar_tip = bar.label();
        let bar_name = visible_versions
            .iter()
            .find(|v| v.id == bar.version_id)
            .map(|v| release_accessible_name(v, bar.state))
            .unwrap_or_else(|| bar.label());
        let label_el = div().absolute().top(px(by)).whitespace_nowrap();
        let label_el = match bar.label_side {
            TimelineLabelSide::After => label_el
                .left(relative(bar.left_frac + bar.width_frac))
                .ml(px(6.0)),
            TimelineLabelSide::Before => label_el.right(relative(1.0 - bar.left_frac)).mr(px(6.0)),
            TimelineLabelSide::Inside => label_el.left(relative(bar.left_frac)).ml(px(6.0)),
        };

        timeline_canvas = timeline_canvas
            .child(
                div()
                    .id(SharedString::from(format!("tl-bar-{}", bar.version_id)))
                    .role(gpui::Role::Button)
                    .aria_label(bar_name)
                    .aria_selected(is_sel)
                    .debug_selector({
                        let id = bar.version_id.clone();
                        move || format!("tl-bar-{id}")
                    })
                    .absolute()
                    .left(relative(bar.left_frac))
                    .top(px(by))
                    .w(relative(bar.width_frac))
                    .min_w(px(12.0))
                    .h(px(14.0))
                    .rounded(px(4.0))
                    // A bar cut by the edge of the dates shown has a square end there.
                    .when(bar.continues_before, |b| b.rounded_l(px(0.0)))
                    .when(bar.continues_after, |b| b.rounded_r(px(0.0)))
                    .cursor_pointer()
                    .bg(if is_sel { sc.dot } else { sc.bg })
                    .border_1()
                    .border_color(if is_sel { pal.accent } else { sc.dot })
                    .tooltip(move |window, cx| {
                        Tooltip::new(format!("{bar_tip}. Double-click to zoom to it."))
                            .build(window, cx)
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            zoom_cb(
                                TimelineCommand::ZoomToRelease(vid.clone()),
                                this,
                                window,
                                cx,
                            );
                        } else {
                            select_cb(vid.clone(), this, window, cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            let command = TimelineCommand::OpenReleaseMenu {
                                version_id: menu_vid.clone(),
                                position: event.position,
                            };
                            menu_cb(command, this, window, cx);
                            cx.stop_propagation();
                        }),
                    ),
            )
            .child(
                label_el
                    .text_size(px(11.0))
                    .font_family(mono.clone())
                    .text_color(if is_sel {
                        pal.text_strong
                    } else {
                        pal.text_secondary
                    })
                    .child(bar.label()),
            );
    }

    // Build Version List rows
    let rows_col = render_release_rows(
        state,
        &listed_versions,
        selected,
        today,
        pal,
        dark,
        stripes,
        cx,
        on_select_version.clone(),
        on_timeline.clone(),
    );

    let toggle_active_cb = on_toggle_archived.clone();
    let toggle_arch_cb = on_toggle_archived;

    // Middle Releases pane
    let middle_pane = div()
        .debug_selector(|| "releases-middle-pane".to_owned())
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(pal.bg_list)
        .border_r_1()
        .border_color(pal.border)
        .when(state.incomplete, |pane| {
            pane.child(
                div()
                    .debug_selector(|| "releases-incomplete".to_owned())
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(pal.border)
                    .text_size(px(12.0))
                    .text_color(pal.warning_text)
                    .child(incomplete_snapshot_note(state.project_issues.len())),
            )
        })
        .child(
            // Header: {Project} / Releases + Active & recent / Archived {n}
            div()
                .px_4()
                .py_3()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(pal.border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(pal.text_muted)
                                .child(state.project_name.clone()),
                        )
                        .child(div().text_color(pal.text_caption).child("/"))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_strong)
                                .child("Releases"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .p(px(2.0))
                        .gap(px(2.0))
                        .rounded(px(7.0))
                        .bg(pal.bg_tab_bar)
                        .border_1()
                        .border_color(pal.border)
                        .child(
                            div()
                                .id("rel-tab-active")
                                .h(px(24.0))
                                .px(px(10.0))
                                .rounded(px(5.0))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .bg(if !state.show_archived {
                                    pal.border_control
                                } else {
                                    pal.bg_tab_bar
                                })
                                .text_color(if !state.show_archived {
                                    pal.text_strong
                                } else {
                                    pal.text_muted
                                })
                                .child("Active & recent")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    toggle_active_cb(false, this, window, cx);
                                })),
                        )
                        .child(
                            div()
                                .id("rel-tab-archived")
                                .h(px(24.0))
                                .px(px(10.0))
                                .rounded(px(5.0))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .bg(if state.show_archived {
                                    pal.border_control
                                } else {
                                    pal.bg_tab_bar
                                })
                                .text_color(if state.show_archived {
                                    pal.text_strong
                                } else {
                                    pal.text_muted
                                })
                                .child(format!("Archived {archived_count}"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    toggle_arch_cb(true, this, window, cx);
                                })),
                        ),
                ),
        )
        .child(
            // Timeline panel
            div()
                .id("rel-timeline")
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(pal.border)
                .flex()
                .flex_col()
                .gap_1()
                .child(timeline_header)
                .child(tick_labels)
                .child(timeline_canvas),
        )
        .when(listed_versions.len() < visible_versions.len(), |pane| {
            // A zoomed timeline lists only the releases with dates in view; say so, and offer
            // the way back to every release.
            let note = if listed_versions.is_empty() {
                "No releases have dates in view.".to_owned()
            } else {
                format!(
                    "Showing {} of {} releases, those with dates in view.",
                    listed_versions.len(),
                    visible_versions.len()
                )
            };
            let on_fit = on_timeline.clone();
            pane.child(
                div()
                    .debug_selector(|| "releases-zoom-note".to_owned())
                    .px_4()
                    .py_2()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .border_b_1()
                    .border_color(pal.border)
                    .text_size(px(12.0))
                    .text_color(pal.text_muted)
                    .child(note)
                    .child(
                        div()
                            .debug_selector(|| "releases-zoom-note-fit".to_owned())
                            .child(
                                Button::new("releases-zoom-note-fit")
                                    .ghost()
                                    .xsmall()
                                    .label("Fit all")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        on_fit(TimelineCommand::FitAll, this, window, cx);
                                    })),
                            ),
                    ),
            )
        })
        .child(
            // Column headers
            div()
                .h(px(30.0))
                .px_4()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .border_b_1()
                .border_color(pal.border)
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_caption)
                .child(div().flex_1().child("VERSION"))
                .child(div().w(px(94.0)).child("STATE"))
                .child(div().w(px(144.0)).child("PROGRESS"))
                .child(div().w(px(92.0)).text_right().child("RELEASE DATE")),
        )
        .child(rows_col)
        .into_any_element();

    // Right Release Detail pane
    let detail_pane = render_release_detail(
        state,
        selected,
        site_base_url,
        jira_closed,
        today,
        now_offset,
        pal,
        dark,
        stripes,
        cx,
        on_toggle_done,
        on_open_issue,
        on_copy_md,
        on_open_url,
    );

    // Focus timeline hides the detail pane, and the middle pane takes its width.
    let detail_pane = if state.focus_timeline {
        div().into_any_element()
    } else {
        div()
            .debug_selector(|| "releases-detail-pane".to_owned())
            .w_full()
            .h_full()
            .flex()
            .child(detail_pane)
            .into_any_element()
    };

    (middle_pane, detail_pane)
}

/// The Release Detail pane for the selected release, or a prompt when none is selected. Built
/// apart from [`render_releases_panes`] so its debug-build frame stays small (#151).
#[allow(clippy::too_many_arguments)]
fn render_release_detail<V: 'static>(
    state: &ReleasesState,
    selected: Option<&ProjectVersion>,
    site_base_url: &str,
    jira_closed: Option<&'static str>,
    today: NaiveDate,
    now_offset: FixedOffset,
    pal: &Palette,
    dark: bool,
    stripes: ZebraStripes,
    cx: &mut Context<V>,
    on_toggle_done: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_open_issue: impl Fn(IssueKey, String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_copy_md: impl Fn(String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_open_url: impl Fn(Result<String, JiraError>, &mut V, &mut Window, &mut Context<V>)
    + Clone
    + 'static,
) -> AnyElement {
    let mono = mono_font(cx);
    match selected {
        None => div()
            .w_full()
            .h_full()
            .bg(pal.bg_inspector)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .text_color(pal.text_muted)
            .child("No versions in this view.")
            .into_any_element(),
        Some(ver) => {
            let stats = compute_version_stats(ver, &state.project_issues, today);
            let sc = version_state_colors(stats.state, dark);
            let total = stats.total();
            let open_issues = stats.open_issues();
            let all_issues: Vec<&Issue> = stats
                .done
                .iter()
                .chain(stats.in_progress.iter())
                .chain(stats.to_do.iter())
                .copied()
                .collect();
            let notes_md = build_release_notes_markdown(&all_issues);
            let notes_for_copy = notes_md.clone();
            let open_url = ver.browser_url(site_base_url);
            let timing = ver.timing_label(today);
            let timing_color = match stats.state {
                VersionState::Overdue => pal.warning_text,
                VersionState::Released => pal.success_text,
                _ => pal.text_primary,
            };
            let (start_str, rel_str, fetched_hhmm) = detail_time_labels(
                ver,
                state.fetched_at,
                state.fetched_at.map_or(now_offset, local_offset),
            );

            let bar_total = 460.0_f32;
            let done_w = if total > 0 {
                (stats.done.len() as f32 / total as f32) * bar_total
            } else {
                0.0
            };
            let prog_w = if total > 0 {
                (stats.in_progress.len() as f32 / total as f32) * bar_total
            } else {
                0.0
            };

            // A stripe can be nearly the pane's colour, so the border keeps each issue a card.
            let outlined = stripes != ZebraStripes::Off;
            let mut open_col = div().flex().flex_col().gap(px(4.0)).child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_caption)
                    .mb_1()
                    .child("NOT DONE"),
            );

            if open_issues.is_empty() {
                open_col = open_col.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(6.0))
                        .bg(pal.bg_raised)
                        .text_size(px(12.5))
                        .text_color(pal.success_text)
                        .child("Every issue in this version is done."),
                );
            } else {
                for (position, issue) in open_issues.iter().enumerate() {
                    let isc = status_pill_colors(issue.status.category, dark);
                    let k = issue.key.clone();
                    let s = issue.summary.clone();
                    let open_cb = on_open_issue.clone();
                    open_col = open_col.child(
                        div()
                            .id(SharedString::from(format!("rel-open-{}", issue.key)))
                            .debug_selector(|| format!("rel-open-{}", issue.key))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .bg(row_background(
                                position,
                                false,
                                None,
                                pal.bg_raised,
                                stripes,
                                pal,
                            ))
                            .when(outlined, |row| row.border_1().border_color(pal.border_row))
                            .cursor_pointer()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                open_cb(k.clone(), s.clone(), this, window, cx);
                            }))
                            .child(
                                div()
                                    .w(px(70.0))
                                    .font_family(mono.clone())
                                    .text_size(px(12.0))
                                    .text_color(pal.accent)
                                    .child(issue.key.as_str().to_owned()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .text_color(pal.text_primary)
                                    .child(issue.summary.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(11.5))
                                    .text_color(isc.text)
                                    .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(isc.dot))
                                    .child(issue.status.name.clone()),
                            ),
                    );
                }
            }

            if !stats.done.is_empty() {
                let toggle_done_cb = on_toggle_done.clone();
                open_col = open_col.child(
                    div()
                        .id("rel-toggle-done")
                        .mt_1()
                        .h(px(28.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .text_color(pal.text_secondary)
                        .child(if state.show_done_issues {
                            format!("Hide {} done issues ▴", stats.done.len())
                        } else {
                            format!("Show {} done issues ▾", stats.done.len())
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            toggle_done_cb(this, window, cx);
                        })),
                );
                if state.show_done_issues {
                    // The stripes carry on from the issues not done, listed above.
                    for (position, issue) in (open_issues.len()..).zip(&stats.done) {
                        let k = issue.key.clone();
                        let s = issue.summary.clone();
                        let open_cb = on_open_issue.clone();
                        open_col = open_col.child(
                            div()
                                .id(SharedString::from(format!("rel-done-{}", issue.key)))
                                .debug_selector(|| format!("rel-done-{}", issue.key))
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(row_background(
                                    position,
                                    false,
                                    None,
                                    pal.bg_raised,
                                    stripes,
                                    pal,
                                ))
                                .when(outlined, |row| row.border_1().border_color(pal.border_row))
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    open_cb(k.clone(), s.clone(), this, window, cx);
                                }))
                                .child(
                                    div()
                                        .w(px(70.0))
                                        .font_family(mono.clone())
                                        .text_size(px(12.0))
                                        .text_color(pal.text_muted)
                                        .child(issue.key.as_str().to_owned()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(pal.text_secondary)
                                        .child(issue.summary.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(pal.success_text)
                                        .child(issue.status.name.clone()),
                                ),
                        );
                    }
                }
            }

            div()
                .id("rel-detail-scroll")
                .w_full()
                .h_full()
                .overflow_y_scroll()
                .px_6()
                .py_5()
                .bg(pal.bg_inspector)
                .flex()
                .flex_col()
                .gap(px(18.0))
                .child(
                    // Header row + title
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .h(px(22.0))
                                                .px(px(8.0))
                                                .rounded(px(11.0))
                                                .bg(sc.bg)
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(sc.text)
                                                .child(
                                                    div()
                                                        .w(px(6.0))
                                                        .h(px(6.0))
                                                        .rounded(px(3.0))
                                                        .bg(sc.dot),
                                                )
                                                .child(stats.state.label()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(pal.text_muted)
                                                .child(format!(
                                                    "{} · fix version",
                                                    state.project_name
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("rel-open-jira")
                                        .debug_selector(|| "rel-open-jira".to_owned())
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(pal.border_control)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(pal.text_secondary)
                                        .when_some(jira_closed, |el, reason| {
                                            el.text_color(pal.text_muted)
                                                .aria_description(reason)
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(reason).build(window, cx)
                                                })
                                        })
                                        .child("Open in Jira ↗")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_open_url(open_url.clone(), this, window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_baseline()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_size(px(22.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(pal.text_strong)
                                        .child(ver.name.clone()),
                                )
                                .when_some(ver.description.clone(), |el, d| {
                                    el.child(
                                        div()
                                            .text_size(px(17.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_secondary)
                                            .child(d),
                                    )
                                }),
                        ),
                )
                // 3 date cards: Start, Release date, Timing
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(date_card("Start", &start_str, pal.text_primary, pal))
                        .child(date_card("Release date", &rel_str, pal.text_primary, pal))
                        .child(date_card("Timing", &timing, timing_color, pal)),
                )
                // 10 px split progress bar + legend + counted from Jira {hh:mm}
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .w_full()
                                .h(px(10.0))
                                .rounded(px(5.0))
                                .bg(pal.border)
                                .overflow_hidden()
                                .flex()
                                .flex_row()
                                .child(div().h_full().w(px(done_w)).bg(pal.success))
                                .child(div().h_full().w(px(prog_w)).bg(pal.info)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(px(12.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_3()
                                        .text_color(pal.text_secondary)
                                        .child(legend_swatch(
                                            pal.success,
                                            &format!("Done {}", stats.done.len()),
                                        ))
                                        .child(legend_swatch(
                                            pal.info,
                                            &format!("In progress {}", stats.in_progress.len()),
                                        ))
                                        .child(legend_swatch(
                                            pal.border_control,
                                            &format!("To do {}", stats.to_do.len()),
                                        )),
                                )
                                .child(div().text_color(pal.text_muted).child(format!(
                                    "{total} issues · counted from Jira {fetched_hhmm}"
                                ))),
                        ),
                )
                // Warning box for unreleased versions with open issues (§2.4)
                .when(!ver.released && !open_issues.is_empty(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(pal.warning_bg)
                            .border_1()
                            .border_color(pal.warning_border)
                            .child(stroke_icon(StrokeIcon::Warning, 16.0, pal.warning_text))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(pal.warning_text)
                                    .child(format!("{} issues are not done.", open_issues.len())),
                            ),
                    )
                })
                .child(open_col)
                // RELEASE NOTES with Copy as Markdown
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(pal.text_caption)
                                                .child("RELEASE NOTES"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(pal.text_muted)
                                                .child(
                                                    "· built from issue summaries, grouped by type",
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("rel-copy-md")
                                        .h(px(26.0))
                                        .px(px(10.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(pal.border_control)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(pal.text_secondary)
                                        .child("Copy as Markdown")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            on_copy_md(notes_for_copy.clone(), this, window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .p_3()
                                .rounded(px(8.0))
                                .bg(pal.bg_tab_bar)
                                .border_1()
                                .border_color(pal.border)
                                .font_family(mono.clone())
                                .text_size(px(12.0))
                                .text_color(pal.text_secondary)
                                .child(notes_md),
                        ),
                )
                .into_any_element()
        }
    }
}

/// The release list's rows, one per listed release. Built apart from
/// [`render_releases_panes`] so its debug-build frame stays small (#151).
#[allow(clippy::too_many_arguments)]
fn render_release_rows<V: 'static>(
    state: &ReleasesState,
    listed_versions: &[&ProjectVersion],
    selected: Option<&ProjectVersion>,
    today: NaiveDate,
    pal: &Palette,
    dark: bool,
    stripes: ZebraStripes,
    cx: &mut Context<V>,
    on_select_version: impl Fn(String, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_timeline: impl Fn(TimelineCommand, &mut V, &mut Window, &mut Context<V>) + Clone + 'static,
) -> gpui::Stateful<gpui::Div> {
    let mono = mono_font(cx);
    let mut rows_col = div()
        .id("releases-list-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col();

    for (position, ver) in listed_versions.iter().enumerate() {
        let stats = compute_version_stats(ver, &state.project_issues, today);
        let total = stats.total();
        let is_sel = selected.is_some_and(|s| s.id == ver.id);
        let sc = version_state_colors(stats.state, dark);
        let timing = ver.timing_label(today);
        let timing_color = match stats.state {
            VersionState::Overdue => pal.warning_text,
            VersionState::Released => pal.success_text,
            _ => pal.text_muted,
        };
        let date_str = ver
            .release_date
            .map(|d| d.format("%-d %b %Y").to_string())
            .unwrap_or_else(|| "—".to_owned());

        let done_w = if total > 0 {
            (stats.done.len() as f32 / total as f32) * 140.0
        } else {
            0.0
        };
        let prog_w = if total > 0 {
            (stats.in_progress.len() as f32 / total as f32) * 140.0
        } else {
            0.0
        };

        let vid = ver.id.clone();
        let select_cb = on_select_version.clone();
        let menu_vid = ver.id.clone();
        let menu_cb = on_timeline.clone();

        rows_col = rows_col.child(
            div()
                .id(SharedString::from(format!("ver-row-{}", ver.id)))
                .debug_selector({
                    let id = ver.id.clone();
                    move || format!("ver-row-{id}")
                })
                .w_full()
                .px_4()
                .py_3()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .cursor_pointer()
                .bg(row_background(
                    position,
                    is_sel,
                    None,
                    pal.bg_list,
                    stripes,
                    pal,
                ))
                .border_b_1()
                .border_color(pal.border_row)
                .when(is_sel, |el| el.border_l_2().border_color(pal.accent))
                .on_click(cx.listener(move |this, _, window, cx| {
                    select_cb(vid.clone(), this, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        let command = TimelineCommand::OpenReleaseMenu {
                            version_id: menu_vid.clone(),
                            position: event.position,
                        };
                        menu_cb(command, this, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_sel { pal.accent } else { pal.text_primary })
                                .child(ver.name.clone()),
                        )
                        .when_some(ver.description.clone(), |el, desc| {
                            el.child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_muted)
                                    .truncate()
                                    .child(desc),
                            )
                        }),
                )
                .child(
                    div().w(px(94.0)).child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .h(px(22.0))
                            .px(px(8.0))
                            .rounded(px(11.0))
                            .bg(sc.bg)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(sc.text)
                            .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(sc.dot))
                            .child(stats.state.label()),
                    ),
                )
                .child(
                    div()
                        .w(px(144.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w(px(140.0))
                                .h(px(6.0))
                                .rounded(px(3.0))
                                .bg(pal.border)
                                .overflow_hidden()
                                .flex()
                                .flex_row()
                                .child(div().h_full().w(px(done_w)).bg(pal.success))
                                .child(div().h_full().w(px(prog_w)).bg(pal.info)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(pal.text_muted)
                                .child(format!("{} of {total} done", stats.done.len())),
                        ),
                )
                .child(
                    div()
                        .w(px(92.0))
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(pal.text_primary)
                                .child(date_str),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(timing_color)
                                .child(timing),
                        ),
                ),
        );
    }
    rows_col
}

fn date_card(label: &str, value: &str, value_color: gpui::Rgba, pal: &Palette) -> AnyElement {
    div()
        .flex_1()
        .px_3()
        .py(px(10.0))
        .rounded(px(8.0))
        .bg(pal.bg_raised)
        .border_1()
        .border_color(pal.border)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(pal.text_caption)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(value_color)
                .child(value.to_owned()),
        )
        .into_any_element()
}

fn legend_swatch(color: gpui::Rgba, label: &str) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(div().w(px(8.0)).h(px(8.0)).rounded(px(2.0)).bg(color))
        .child(label.to_owned())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline_zoom::ZoomLevel;

    fn version(id: &str, archived: bool) -> ProjectVersion {
        ProjectVersion {
            id: id.into(),
            project_key: ProjectKey::new("ARCH"),
            name: id.into(),
            description: None,
            archived,
            released: false,
            start_date: None,
            release_date: None,
            overdue: false,
        }
    }

    fn releases(selected: Option<&str>) -> ReleasesState {
        ReleasesState {
            versions: vec![
                version("1", false),
                version("2", true),
                version("3", false),
                version("4", false),
            ],
            selected_version_id: selected.map(Into::into),
            ..ReleasesState::default()
        }
    }

    #[test]
    fn stepping_the_selection_moves_through_the_listed_releases() {
        let mut state = releases(Some("1"));
        state.show_done_issues = true;

        state.step_selection(true, TODAY);
        assert_eq!(
            state.selected_version_id.as_deref(),
            Some("3"),
            "archived releases are not listed"
        );
        assert!(!state.show_done_issues, "as when a release is clicked");

        state.step_selection(true, TODAY);
        state.step_selection(true, TODAY);
        assert_eq!(
            state.selected_version_id.as_deref(),
            Some("4"),
            "the last stays selected"
        );

        state.step_selection(false, TODAY);
        state.step_selection(false, TODAY);
        state.step_selection(false, TODAY);
        assert_eq!(
            state.selected_version_id.as_deref(),
            Some("1"),
            "the first stays selected"
        );
    }

    #[test]
    fn stepping_without_a_listed_selection_starts_from_the_first_shown() {
        let mut state = releases(None);
        state.step_selection(true, TODAY);
        assert_eq!(state.selected_version_id.as_deref(), Some("3"));

        let mut state = releases(Some("2"));
        state.step_selection(true, TODAY);
        assert_eq!(
            state.selected_version_id.as_deref(),
            Some("3"),
            "an archived selection is shown as the first listed release"
        );

        let mut state = releases(Some("2"));
        state.show_archived = true;
        state.step_selection(true, TODAY);
        assert_eq!(
            state.selected_version_id.as_deref(),
            Some("2"),
            "the only archived release stays selected"
        );
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn dated(id: &str, start: Option<NaiveDate>, release: Option<NaiveDate>) -> ProjectVersion {
        ProjectVersion {
            start_date: start,
            release_date: release,
            ..version(id, false)
        }
    }

    /// A release's bar is named for assistive technology by its name, dates and state, so it
    /// does not rely on colour alone (#9).
    #[test]
    fn a_release_is_named_by_its_dates_and_state() {
        let both = dated("2.5.0", Some(date(2026, 12, 15)), Some(date(2027, 1, 30)));
        assert_eq!(
            release_accessible_name(&both, VersionState::Unreleased),
            "2.5.0, 15 Dec 2026 to 30 Jan 2027, Unreleased"
        );
        let release_only = dated("1.2.0", None, Some(date(2026, 12, 1)));
        assert_eq!(
            release_accessible_name(&release_only, VersionState::Overdue),
            "1.2.0, release date 1 Dec 2026, Overdue"
        );
        let start_only = dated("0.9", Some(date(2026, 11, 3)), None);
        assert_eq!(
            release_accessible_name(&start_only, VersionState::Released),
            "0.9, from 3 Nov 2026, Released"
        );
    }

    #[test]
    fn release_dates_stay_put_while_the_count_time_follows_the_offset() {
        let ver = dated("1", Some(date(2026, 11, 2)), Some(date(2026, 12, 7)));
        let counted = DateTime::parse_from_rfc3339("2026-12-07T05:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        for (hours, clock) in [(-12, "17:00"), (0, "05:00"), (10, "15:00"), (14, "19:00")] {
            let offset = FixedOffset::east_opt(hours * 3600).unwrap();
            let (start, release, fetched) = detail_time_labels(&ver, Some(counted), offset);
            assert_eq!(start, "2 Nov 2026", "start date at UTC{hours:+}");
            assert_eq!(release, "7 Dec 2026", "release date at UTC{hours:+}");
            assert_eq!(fetched, clock, "count time at UTC{hours:+}");
        }
    }

    fn assert_close(actual: f32, expected: f32, what: &str) {
        assert!(
            (actual - expected).abs() < 1e-5,
            "{what}: expected {expected}, got {actual}"
        );
    }

    /// A project whose dates span October 2026 to February 2027, seen on 7 December 2026.
    fn normal_versions() -> Vec<ProjectVersion> {
        vec![
            dated("A", Some(date(2026, 10, 1)), Some(date(2026, 11, 15))),
            dated("B", None, Some(date(2027, 2, 1))),
        ]
    }

    fn assert_normal_range(timeline: &TimelineGeometry) {
        // 1 Oct 2026 to 21 Feb 2027 (20 days after the last date) is 143 days.
        let labels: Vec<&str> = timeline.ticks.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["Oct 2026", "Nov", "Dec", "Jan 2027", "Feb"]);
        for ((_, f), days) in timeline.ticks.iter().zip([0.0, 31.0, 61.0, 92.0, 123.0]) {
            assert_close(*f, days / 143.0, "month tick");
        }
        assert_close(
            timeline.today_frac.expect("today is shown"),
            67.0 / 143.0,
            "today",
        );
        let a = &timeline.bars[0];
        assert_eq!((a.version_id.as_str(), a.lane), ("A", 0));
        assert_close(a.left_frac, 0.0, "A left");
        assert_close(a.width_frac, 45.0 / 143.0, "A width");
        let b = &timeline.bars[1];
        assert_eq!((b.version_id.as_str(), b.lane), ("B", 1));
        assert_close(
            b.left_frac,
            109.0 / 143.0,
            "B left (14 days before release)",
        );
        assert_close(b.width_frac, 14.0 / 143.0, "B width");
    }

    #[test]
    fn a_normal_timeline_range_is_unchanged() {
        let timeline = compute_timeline(&normal_versions(), date(2026, 12, 7));
        assert_eq!(timeline.bars.len(), 2);
        assert_normal_range(&timeline);
    }

    fn bar<'t>(timeline: &'t TimelineGeometry, id: &str) -> &'t TimelinePlacement {
        timeline.bars.iter().find(|b| b.version_id == id).unwrap()
    }

    fn assert_within_canvas(placement: &TimelinePlacement) {
        assert!(placement.left_frac >= 0.0, "{placement:?}");
        assert!(placement.width_frac > 0.0, "{placement:?}");
        assert!(
            placement.left_frac + placement.width_frac <= 1.0 + 1e-6,
            "{placement:?}"
        );
    }

    #[test]
    fn a_someday_release_date_is_shown_at_the_right_edge_with_bounded_ticks() {
        let mut versions = normal_versions();
        versions.push(dated("Someday", None, Some(date(9999, 12, 31))));
        let timeline = compute_timeline(&versions, date(2026, 12, 7));

        assert!(
            timeline.ticks.len() <= MAX_TIMELINE_TICKS,
            "{} ticks",
            timeline.ticks.len()
        );
        // The far-future date does not stretch the range of the dated versions.
        assert_normal_range(&timeline);

        let someday = bar(&timeline, "Someday");
        assert_eq!(someday.lane, 2);
        assert_within_canvas(someday);
        assert_close(
            someday.left_frac + someday.width_frac,
            1.0,
            "pinned to the right edge",
        );
        assert_eq!(
            someday.label_side,
            TimelineLabelSide::Before,
            "its label stays inside the timeline"
        );
        let note = someday.edge_note.as_deref().unwrap_or_default();
        assert!(
            note.contains("31 Dec 9999"),
            "real date shown as text: {note:?}"
        );
        assert_eq!(someday.label(), "Someday · release 31 Dec 9999");
        assert!(bar(&timeline, "A").edge_note.is_none());
        assert_eq!(bar(&timeline, "A").label(), "A");
        assert!(bar(&timeline, "B").edge_note.is_none());
    }

    #[test]
    fn a_bar_spanning_the_timeline_to_someday_keeps_its_label_inside() {
        let mut versions = normal_versions();
        versions.push(dated(
            "Backlog",
            Some(date(2026, 10, 1)),
            Some(date(9999, 12, 31)),
        ));
        let timeline = compute_timeline(&versions, date(2026, 12, 7));

        let backlog = bar(&timeline, "Backlog");
        assert_within_canvas(backlog);
        assert_close(backlog.left_frac, 0.0, "starts at its start date");
        assert_close(backlog.width_frac, 1.0, "reaches the right edge");
        assert_eq!(
            backlog.label_side,
            TimelineLabelSide::Inside,
            "neither side of a full-width bar has room for the label"
        );
        assert_eq!(backlog.label(), "Backlog · release 31 Dec 9999");
    }

    #[test]
    fn far_past_dates_are_shown_at_the_left_edge_with_bounded_ticks() {
        let mut versions = normal_versions();
        versions.push(dated("Ancient", None, Some(date(1900, 6, 1))));
        versions.push(dated(
            "Long",
            Some(date(1900, 1, 1)),
            Some(date(2026, 11, 15)),
        ));
        let timeline = compute_timeline(&versions, date(2026, 12, 7));

        assert!(
            timeline.ticks.len() <= MAX_TIMELINE_TICKS,
            "{} ticks",
            timeline.ticks.len()
        );
        assert_normal_range(&timeline);

        let ancient = bar(&timeline, "Ancient");
        assert_within_canvas(ancient);
        assert_close(ancient.left_frac, 0.0, "pinned to the left edge");
        assert_eq!(ancient.label_side, TimelineLabelSide::After);
        let note = ancient.edge_note.as_deref().unwrap_or_default();
        assert!(
            note.contains("1 Jun 1900"),
            "real date shown as text: {note:?}"
        );

        let long = bar(&timeline, "Long");
        assert_close(long.left_frac, 0.0, "starts at the left edge");
        assert_close(long.width_frac, 45.0 / 143.0, "ends at its release date");
        let note = long.edge_note.as_deref().unwrap_or_default();
        assert!(
            note.contains("1 Jan 1900"),
            "real start shown as text: {note:?}"
        );
    }

    #[test]
    fn the_extreme_dates_a_date_can_hold_do_not_panic() {
        let versions = vec![
            dated("Min", None, Some(NaiveDate::MIN)),
            dated("Max", Some(NaiveDate::MAX), Some(NaiveDate::MAX)),
        ];
        let timeline = compute_timeline(&versions, date(2026, 12, 7));
        assert!(timeline.ticks.len() <= MAX_TIMELINE_TICKS);
        for placement in &timeline.bars {
            assert_within_canvas(placement);
            assert!(placement.edge_note.is_some(), "{placement:?}");
        }
    }

    #[test]
    fn month_ticks_are_capped_but_still_span_a_long_range() {
        let start = date(1900, 1, 1);
        let end = date(2100, 1, 1);
        let ticks = month_ticks(start, end);
        assert!(ticks.len() <= MAX_TIMELINE_TICKS, "{} ticks", ticks.len());
        assert!(
            ticks.len() >= MAX_TIMELINE_TICKS / 2,
            "{} ticks",
            ticks.len()
        );
        let (_, first) = ticks[0];
        let (_, last) = ticks[ticks.len() - 1];
        assert!(first >= start && first < date(1910, 1, 1), "{first}");
        assert!(last <= end && last > date(2090, 1, 1), "{last}");
        assert!(
            ticks.iter().all(|(label, _)| label.len() == 4),
            "a tick every few years is labelled with its year: {ticks:?}"
        );

        let extreme = month_ticks(NaiveDate::MIN, NaiveDate::MAX);
        assert!(
            extreme.len() <= MAX_TIMELINE_TICKS,
            "{} ticks",
            extreme.len()
        );

        let three_years = month_ticks(date(2026, 1, 1), date(2028, 12, 31));
        assert_eq!(three_years.len(), 36, "every month up to the cap");
    }

    #[test]
    fn only_dated_versions_take_a_lane() {
        let versions = vec![
            dated("undated-1", None, None),
            dated("one", None, Some(date(2026, 12, 20))),
            dated("start-only", Some(date(2026, 12, 1)), None),
            dated("two", Some(date(2026, 12, 1)), Some(date(2027, 1, 10))),
        ];
        let timeline = compute_timeline(&versions, date(2026, 12, 7));
        let lanes: Vec<(&str, usize)> = timeline
            .bars
            .iter()
            .map(|b| (b.version_id.as_str(), b.lane))
            .collect();
        assert_eq!(lanes, [("one", 0), ("two", 1)]);
    }

    /// 1 Nov to 1 Dec 2026, a 30-day view of [`normal_versions`].
    fn november() -> TimelineZoom {
        TimelineZoom::Zoomed {
            level: ZoomLevel::Month,
            view: DateRange::new(date(2026, 11, 1), date(2026, 12, 1)).unwrap(),
        }
    }

    /// Bars are placed against the dates shown, not the whole range: one cut by the view's
    /// edge reaches that edge and says it continues, and one outside it is left out, so the
    /// lanes close up.
    #[test]
    fn a_zoomed_timeline_places_bars_relative_to_the_view() {
        let timeline = compute_timeline_in(&normal_versions(), date(2026, 12, 7), &november());

        assert_eq!(
            timeline.bars.len(),
            1,
            "B (18 Jan to 1 Feb) is outside the view"
        );
        let a = bar(&timeline, "A");
        assert_eq!(a.lane, 0);
        assert_close(a.left_frac, 0.0, "A is cut at the left edge");
        assert_close(a.width_frac, 14.0 / 30.0, "A ends on 15 Nov");
        assert!(a.continues_before, "A started before the view");
        assert!(!a.continues_after);
        assert!(a.edge_note.is_none(), "zooming adds no date note");
        assert_eq!(a.label_side, TimelineLabelSide::After);
        assert_eq!(timeline.today_frac, None, "7 Dec is outside the view");
    }

    #[test]
    fn a_fitted_timeline_is_the_same_as_before() {
        let versions = normal_versions();
        let fitted = compute_timeline_in(&versions, date(2026, 12, 7), &TimelineZoom::FitAll);
        assert_normal_range(&fitted);
        assert!(
            fitted
                .bars
                .iter()
                .all(|b| !b.continues_before && !b.continues_after)
        );
    }

    /// A bar that runs past the right edge of the view keeps its label inside the timeline.
    #[test]
    fn a_bar_running_past_the_view_keeps_its_label_inside() {
        let zoom = TimelineZoom::Zoomed {
            level: ZoomLevel::Month,
            view: DateRange::new(date(2026, 10, 20), date(2026, 11, 10)).unwrap(),
        };
        let timeline = compute_timeline_in(&normal_versions(), date(2026, 12, 7), &zoom);
        let a = bar(&timeline, "A");
        assert!(a.continues_before && a.continues_after);
        assert_eq!(a.label_side, TimelineLabelSide::Inside);
    }

    /// Whatever the zoom, every tick lies in the view and there are never more than
    /// [`MAX_TIMELINE_TICKS`].
    #[test]
    fn ticks_lie_inside_the_view_and_are_bounded_at_every_zoom() {
        let start = date(2026, 12, 3);
        for days in [7, 14, 30, 60, 91, 200, 365, 3650, 36500] {
            let view = DateRange::new(start, start + Duration::days(days)).unwrap();
            let ticks = timeline_ticks(view);
            assert!(!ticks.is_empty(), "{days} days");
            assert!(
                ticks.len() <= MAX_TIMELINE_TICKS,
                "{days} days: {}",
                ticks.len()
            );
            for (label, tick) in &ticks {
                assert!(view.contains(*tick), "{days} days: {label} on {tick}");
            }
        }
    }

    #[test]
    fn close_zooms_tick_weeks_naming_the_year_where_it_changes() {
        let view = DateRange::new(date(2026, 12, 1), date(2027, 1, 12)).unwrap();
        let labels: Vec<String> = timeline_ticks(view).into_iter().map(|(l, _)| l).collect();
        // Mondays.
        assert_eq!(
            labels,
            [
                "7 Dec 2026",
                "14 Dec",
                "21 Dec",
                "28 Dec",
                "4 Jan 2027",
                "11 Jan"
            ]
        );
    }

    #[test]
    fn the_closest_zooms_tick_days() {
        let view = DateRange::new(date(2026, 12, 29), date(2027, 1, 4)).unwrap();
        let labels: Vec<String> = timeline_ticks(view).into_iter().map(|(l, _)| l).collect();
        assert_eq!(
            labels,
            ["29 Dec 2026", "30", "31", "1 Jan 2027", "2", "3", "4"]
        );
    }

    #[test]
    fn month_ticks_name_the_year_on_the_first_tick_and_in_january() {
        let labels: Vec<String> = month_ticks(date(2026, 11, 1), date(2027, 3, 1))
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(labels, ["Nov 2026", "Dec", "Jan 2027", "Feb", "Mar"]);
    }

    /// The date the state tests are seen on.
    const TODAY: NaiveDate = match NaiveDate::from_ymd_opt(2026, 12, 7) {
        Some(d) => d,
        None => panic!("a valid date"),
    };

    /// [`normal_versions`], an undated release and C (20 to 25 Nov), with A selected.
    fn zoomable() -> ReleasesState {
        let mut versions = normal_versions();
        versions.push(dated("U", None, None));
        versions.push(dated(
            "C",
            Some(date(2026, 11, 20)),
            Some(date(2026, 11, 25)),
        ));
        ReleasesState {
            versions,
            selected_version_id: Some("A".into()),
            ..ReleasesState::default()
        }
    }

    fn listed_ids(state: &ReleasesState) -> Vec<String> {
        state
            .listed_versions(TODAY)
            .iter()
            .map(|v| v.id.clone())
            .collect()
    }

    /// Fitted, the list shows every release in the tab; zoomed, only those with dates in view,
    /// which leaves out undated releases (#9).
    #[test]
    fn a_zoomed_list_shows_only_the_releases_with_dates_in_view() {
        let mut state = zoomable();
        assert_eq!(listed_ids(&state), ["A", "B", "U", "C"]);
        state.zoom = november();
        assert_eq!(listed_ids(&state), ["A", "C"]);
    }

    #[test]
    fn up_and_down_move_through_the_listed_releases_only() {
        let mut state = zoomable();
        state.zoom = november();
        state.step_selection(true, TODAY);
        assert_eq!(state.selected_version_id.as_deref(), Some("C"));
        state.step_selection(true, TODAY);
        assert_eq!(
            state.selected_version_id.as_deref(),
            Some("C"),
            "C is the last listed"
        );
        state.step_selection(false, TODAY);
        assert_eq!(state.selected_version_id.as_deref(), Some("A"));
    }

    /// Panning can leave the selected release out of the list while the detail pane still shows
    /// it; Up or Down then selects the first listed release rather than skipping it.
    #[test]
    fn stepping_from_a_release_outside_the_view_selects_the_first_listed() {
        for forward in [true, false] {
            let mut state = zoomable();
            state.zoom = november();
            state.selected_version_id = Some("B".into());
            state.step_selection(forward, TODAY);
            assert_eq!(
                state.selected_version_id.as_deref(),
                Some("A"),
                "forward: {forward}"
            );
        }
    }

    #[test]
    fn timeline_commands_zoom_fit_and_pan() {
        let mut state = zoomable();
        state.apply_timeline(TimelineCommand::ZoomIn { anchor: 0.5 }, TODAY);
        assert!(state.zoom.is_zoomed());
        let data = state.timeline_data_range(TODAY);
        let before = state.zoom.view(data);

        state.apply_timeline(TimelineCommand::Pan(0.25), TODAY);
        assert!(state.zoom.view(data).start > before.start, "panned later");
        state.apply_timeline(TimelineCommand::Pan(-0.25), TODAY);
        assert_eq!(state.zoom.view(data), before);

        state.apply_timeline(TimelineCommand::ZoomOut { anchor: 0.5 }, TODAY);
        assert_eq!(state.zoom, TimelineZoom::FitAll);
        state.apply_timeline(TimelineCommand::ZoomIn { anchor: 0.5 }, TODAY);
        state.apply_timeline(TimelineCommand::FitAll, TODAY);
        assert_eq!(state.zoom, TimelineZoom::FitAll);
    }

    /// Zooming to a release selects it and fits the timeline to its dates; a release without
    /// a release date has nothing to zoom to.
    #[test]
    fn zooming_to_a_release_selects_it_and_fits_its_dates() {
        let mut state = zoomable();
        state.show_done_issues = true;
        state.apply_timeline(TimelineCommand::ZoomToRelease("C".into()), TODAY);
        assert_eq!(state.selected_version_id.as_deref(), Some("C"));
        assert!(!state.show_done_issues);
        let view = state.zoom.view(state.timeline_data_range(TODAY));
        assert!(view.contains(date(2026, 11, 20)) && view.contains(date(2026, 11, 25)));
        assert!(view.days() < 30, "{view:?}");

        state.apply_timeline(TimelineCommand::ZoomToSelected, TODAY);
        assert_eq!(state.zoom.view(state.timeline_data_range(TODAY)), view);

        let zoomed = state.zoom;
        state.apply_timeline(TimelineCommand::ZoomToRelease("U".into()), TODAY);
        assert_eq!(
            state.zoom, zoomed,
            "an undated release leaves the zoom alone"
        );
        assert_eq!(state.selected_version_id.as_deref(), Some("C"));
    }

    fn scroll(dx: f32, dy: f32, secondary: bool, anchor: f32) -> TimelineCommand {
        TimelineCommand::Scroll {
            dx,
            dy,
            secondary,
            anchor,
            width: 1000.0,
        }
    }

    /// Scrolling up with Cmd/Ctrl zooms in around the pointer and down zooms out; small scrolls,
    /// as a trackpad sends, add up to one step (#9).
    #[test]
    fn scrolling_with_the_secondary_key_zooms_around_the_pointer() {
        let mut state = zoomable();
        let data = state.timeline_data_range(TODAY);
        let under_pointer = data.date_at(0.25);

        state.apply_timeline(scroll(0.0, 10.0, true, 0.25), TODAY);
        assert_eq!(
            state.zoom,
            TimelineZoom::FitAll,
            "one small scroll is not a step"
        );
        for _ in 0..4 {
            state.apply_timeline(scroll(0.0, 10.0, true, 0.25), TODAY);
        }
        assert!(state.zoom.is_zoomed(), "small scrolls add up to a step");
        let view = state.zoom.view(data);
        assert!(
            (view.frac_of(under_pointer) - 0.25).abs() < 0.02,
            "{view:?}"
        );

        state.apply_timeline(scroll(0.0, -120.0, true, 0.25), TODAY);
        assert_eq!(state.zoom, TimelineZoom::FitAll, "scrolling down zooms out");
    }

    /// Without Cmd/Ctrl, scrolling pans a zoomed timeline: by its sideways movement, or up and
    /// down when it has none. Scrolls of less than a day add up.
    #[test]
    fn scrolling_pans_a_zoomed_timeline() {
        let mut state = zoomable();
        state.zoom = november();
        let data = state.timeline_data_range(TODAY);
        let before = state.zoom.view(data);

        // 30 days over 1000 px: 10 px is a third of a day.
        state.apply_timeline(scroll(-10.0, 0.0, false, 0.5), TODAY);
        assert_eq!(state.zoom.view(data), before, "less than a day");
        state.apply_timeline(scroll(-25.0, 0.0, false, 0.5), TODAY);
        assert_eq!(
            state.zoom.view(data).start,
            before.start + Duration::days(1)
        );

        state.apply_timeline(scroll(0.0, 100.0, false, 0.5), TODAY);
        assert!(
            state.zoom.view(data).start < before.start,
            "up pans earlier"
        );

        let mut fitted = zoomable();
        fitted.apply_timeline(scroll(-500.0, 0.0, false, 0.5), TODAY);
        assert_eq!(
            fitted.zoom,
            TimelineZoom::FitAll,
            "a fitted timeline does not pan"
        );
    }

    /// Dragging a zoomed timeline moves its dates with the pointer.
    #[test]
    fn dragging_pans_a_zoomed_timeline_with_the_pointer() {
        let mut state = zoomable();
        state.zoom = november();
        let data = state.timeline_data_range(TODAY);
        let before = state.zoom.view(data);

        state.apply_timeline(TimelineCommand::DragStart { x: 600.0 }, TODAY);
        state.apply_timeline(
            TimelineCommand::DragTo {
                x: 500.0,
                width: 1000.0,
            },
            TODAY,
        );
        assert_eq!(
            state.zoom.view(data).start,
            before.start + Duration::days(3),
            "dragging left by a tenth shows later dates"
        );
        state.apply_timeline(TimelineCommand::DragEnd, TODAY);
        let after = state.zoom.view(data);
        state.apply_timeline(
            TimelineCommand::DragTo {
                x: 0.0,
                width: 1000.0,
            },
            TODAY,
        );
        assert_eq!(
            state.zoom.view(data),
            after,
            "no drag after the button is released"
        );
    }

    #[test]
    fn today_centres_a_zoomed_timeline_on_today() {
        let mut state = zoomable();
        state.zoom = november();
        state.apply_timeline(TimelineCommand::Today, TODAY);
        let view = state.zoom.view(state.timeline_data_range(TODAY));
        assert!(view.contains(TODAY), "{view:?}");
    }

    #[test]
    fn release_notes_groups_by_type() {
        let now = Utc::now();
        let mk = |key: &str, kind: &str, sum: &str| Issue {
            site_id: SiteId::new("s"),
            id: IssueId::new(key),
            key: IssueKey::new(key),
            project_id: ProjectId::new("p"),
            project_key: ProjectKey::new("ARCH"),
            summary: sum.into(),
            description_adf: None,
            status: Status {
                id: StatusId::new("5"),
                name: "Done".into(),
                category: StatusCategory::Done,
            },
            issue_type: IssueType {
                id: kind.into(),
                name: kind.into(),
                subtask: false,
                hierarchy_level: None,
            },
            priority: None,
            assignee: None,
            reporter: None,
            labels: Vec::new(),
            fix_versions: vec!["2.4.0".into()],
            parent_key: None,
            due_date: None,
            created_at: now,
            updated_at: now,
            fetched_at: now,
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
        };
        let a = mk("ARCH-1", "Story", "Order events");
        let b = mk("ARCH-2", "Bug", "Deadlock fix");
        let md = build_release_notes_markdown(&[&a, &b]);
        assert!(md.contains("### Features\n- Order events (ARCH-1)"));
        assert!(md.contains("### Fixes\n- Deadlock fix (ARCH-2)"));
    }
}
