//! Zoom and pan for the Releases timeline (#9): the range of dates the timeline shows, and how
//! zooming, panning and zooming to a release change it. Everything here is pure date arithmetic,
//! so it is tested without a window.

use chrono::{Duration, NaiveDate};
use rusty_jira_domain::ProjectVersion;

/// A range of calendar dates, from `start` to `end`, with `end` after `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRange {
    pub start: NaiveDate,
    pub end: NaiveDate,
}

impl DateRange {
    /// The range from `start` to `end`, or `None` unless `end` is after `start`.
    pub fn new(start: NaiveDate, end: NaiveDate) -> Option<Self> {
        (end > start).then_some(Self { start, end })
    }

    /// Its length in days, at least 1.
    pub fn days(&self) -> i64 {
        (self.end - self.start).num_days().max(1)
    }

    /// Where `date` falls, as a fraction of the range: 0 at `start`, 1 at `end`, and outside
    /// 0 to 1 for dates outside it.
    pub fn frac_of(&self, date: NaiveDate) -> f32 {
        (date - self.start).num_days() as f32 / self.days() as f32
    }

    /// The date `frac` of the way through the range, rounded to the nearest day.
    pub fn date_at(&self, frac: f32) -> NaiveDate {
        shift(self.start, (frac * self.days() as f32).round() as i64)
    }

    /// Whether `date` lies in the range, both ends included.
    pub fn contains(&self, date: NaiveDate) -> bool {
        (self.start..=self.end).contains(&date)
    }

    /// `date`, moved into the range if it lies outside it.
    pub fn clamp(&self, date: NaiveDate) -> NaiveDate {
        date.clamp(self.start, self.end)
    }

    /// Whether the two ranges share at least one day.
    pub fn overlaps(&self, other: &DateRange) -> bool {
        self.start <= other.end && other.start <= self.end
    }

    /// The range moved by `days`, as far as it can go without leaving `bounds`. A range at least
    /// as long as `bounds` becomes `bounds`.
    fn shifted_within(&self, days: i64, bounds: &DateRange) -> DateRange {
        if self.days() >= bounds.days() {
            return *bounds;
        }
        let span = self.days();
        let start = shift(self.start, days).clamp(bounds.start, shift(bounds.end, -span));
        DateRange {
            start,
            end: shift(start, span),
        }
    }
}

/// `date` moved by `days`, stopping at the earliest or latest date a date can hold.
fn shift(date: NaiveDate, days: i64) -> NaiveDate {
    date.checked_add_signed(Duration::days(days))
        .unwrap_or(if days < 0 {
            NaiveDate::MIN
        } else {
            NaiveDate::MAX
        })
}

/// A zoom level, named in the timeline header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomLevel {
    Year,
    Quarter,
    Month,
    /// Fitted to one release's start and release dates.
    Release,
}

impl ZoomLevel {
    /// The levels zooming in and out steps through, widest first.
    pub const STEPS: [ZoomLevel; 3] = [ZoomLevel::Year, ZoomLevel::Quarter, ZoomLevel::Month];

    /// How many days the level shows; `None` for [`ZoomLevel::Release`], which shows the release.
    pub fn days(self) -> Option<i64> {
        match self {
            ZoomLevel::Year => Some(365),
            ZoomLevel::Quarter => Some(91),
            ZoomLevel::Month => Some(30),
            ZoomLevel::Release => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ZoomLevel::Year => "Year",
            ZoomLevel::Quarter => "Quarter",
            ZoomLevel::Month => "Month",
            ZoomLevel::Release => "Release",
        }
    }
}

/// The fewest days the timeline shows, so a release of a day or two still has room around it.
pub const MIN_VIEW_DAYS: i64 = 7;

/// How a version without a start date is drawn: this many days before its release.
pub const DEFAULT_RELEASE_DAYS: i64 = 14;

/// What part of the timeline's dates is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimelineZoom {
    /// Every date: the timeline fits the whole data range.
    #[default]
    FitAll,
    /// Part of the data range, chosen by zooming, panning or zooming to a release.
    Zoomed { level: ZoomLevel, view: DateRange },
}

impl TimelineZoom {
    /// Whether only part of the data range is shown.
    pub fn is_zoomed(&self) -> bool {
        matches!(self, TimelineZoom::Zoomed { .. })
    }

    /// The dates shown, given the full `data` range: all of it when fitted, otherwise the
    /// zoomed range, moved inside `data` if the data has changed since.
    pub fn view(&self, data: DateRange) -> DateRange {
        match self {
            TimelineZoom::FitAll => data,
            TimelineZoom::Zoomed { view, .. } => view.shifted_within(0, &data),
        }
    }

    /// Zoomed to `level`, keeping the date `anchor` of the way across the timeline where it is.
    /// A level that would show all of `data` fits it instead.
    fn at_level(&self, data: DateRange, level: ZoomLevel, days: i64, anchor: f32) -> Self {
        if days >= data.days() {
            return TimelineZoom::FitAll;
        }
        let current = self.view(data);
        let anchor = anchor.clamp(0.0, 1.0);
        let anchor_date = current.date_at(anchor);
        let start = shift(anchor_date, -((anchor * days as f32).round() as i64));
        let view = DateRange {
            start,
            end: shift(start, days),
        }
        .shifted_within(0, &data);
        TimelineZoom::Zoomed { level, view }
    }

    /// One level closer, around the date `anchor` (0 to 1) of the way across the timeline. At
    /// the closest level nothing changes.
    pub fn zoom_in(&self, data: DateRange, anchor: f32) -> Self {
        let shown = self.view(data).days();
        ZoomLevel::STEPS
            .into_iter()
            .filter_map(|level| Some((level, level.days()?)))
            .find(|(_, days)| *days < shown)
            .map_or(*self, |(level, days)| {
                self.at_level(data, level, days, anchor)
            })
    }

    /// One level further out, around the date `anchor` of the way across the timeline, or
    /// fitted when no level is wider than what is shown.
    pub fn zoom_out(&self, data: DateRange, anchor: f32) -> Self {
        if !self.is_zoomed() {
            return *self;
        }
        let shown = self.view(data).days();
        ZoomLevel::STEPS
            .into_iter()
            .rev()
            .filter_map(|level| Some((level, level.days()?)))
            .find(|(_, days)| *days > shown)
            .map_or(TimelineZoom::FitAll, |(level, days)| {
                self.at_level(data, level, days, anchor)
            })
    }

    /// The same zoom moved by `days`, staying inside `data`. Fitted timelines do not move.
    pub fn pan_days(&self, data: DateRange, days: i64) -> Self {
        match self {
            TimelineZoom::FitAll => *self,
            TimelineZoom::Zoomed { level, view } => TimelineZoom::Zoomed {
                level: *level,
                view: view.shifted_within(0, &data).shifted_within(days, &data),
            },
        }
    }

    /// The same zoom moved by `frac` of what is shown: a quarter of the view is `0.25`.
    pub fn pan_frac(&self, data: DateRange, frac: f32) -> Self {
        let days = (frac * self.view(data).days() as f32).round() as i64;
        self.pan_days(data, days)
    }

    /// The same zoom with `date` in the middle, as far as `data` allows. Fitted timelines
    /// already show every date and do not move.
    pub fn centred_on(&self, data: DateRange, date: NaiveDate) -> Self {
        let view = self.view(data);
        let target = shift(date, -(view.days() / 2));
        self.pan_days(data, (target - view.start).num_days())
    }

    /// Fitted to `range` with a margin either side, at least [`MIN_VIEW_DAYS`] long. Parts of
    /// `range` outside `data` are left out; a range that would show all of `data` fits it.
    pub fn fitted_to(range: DateRange, data: DateRange) -> Self {
        let start = data.clamp(range.start);
        let end = data.clamp(range.end);
        let span = (end - start).num_days().max(0);
        let margin = (span / 10).max(2);
        let mut view_start = shift(start, -margin);
        let mut view_end = shift(end, margin);
        let short = MIN_VIEW_DAYS - (view_end - view_start).num_days();
        if short > 0 {
            view_start = shift(view_start, -(short / 2));
            view_end = shift(view_end, short - short / 2);
        }
        let view = DateRange {
            start: view_start,
            end: view_end,
        };
        if view.days() >= data.days() {
            return TimelineZoom::FitAll;
        }
        TimelineZoom::Zoomed {
            level: ZoomLevel::Release,
            view: view.shifted_within(0, &data),
        }
    }

    /// The zoom level and the dates shown, as the timeline header says it, for example
    /// "Quarter · 15 Dec 2026 – 16 Mar 2027".
    pub fn label(&self, data: DateRange) -> String {
        match self {
            TimelineZoom::FitAll => "Fit all".to_owned(),
            TimelineZoom::Zoomed { level, .. } => {
                let view = self.view(data);
                format!(
                    "{} · {} – {}",
                    level.label(),
                    view.start.format("%-d %b %Y"),
                    view.end.format("%-d %b %Y")
                )
            }
        }
    }
}

/// The dates a version's bar covers: its start date, or [`DEFAULT_RELEASE_DAYS`] before its
/// release when it has none, to its release date. `None` without a release date.
pub fn version_range(version: &ProjectVersion) -> Option<DateRange> {
    let release = version.release_date?;
    let start = version
        .start_date
        .unwrap_or_else(|| shift(release, -DEFAULT_RELEASE_DAYS))
        .min(release);
    Some(DateRange {
        start,
        end: release.max(shift(start, 1)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn range(start: NaiveDate, end: NaiveDate) -> DateRange {
        DateRange::new(start, end).unwrap()
    }

    /// Two years of releases, 1 Jan 2026 to 1 Jan 2028 (730 days).
    fn two_years() -> DateRange {
        range(date(2026, 1, 1), date(2028, 1, 1))
    }

    fn view_of(zoom: TimelineZoom) -> DateRange {
        match zoom {
            TimelineZoom::Zoomed { view, .. } => view,
            TimelineZoom::FitAll => panic!("expected a zoomed timeline"),
        }
    }

    fn level_of(zoom: TimelineZoom) -> ZoomLevel {
        match zoom {
            TimelineZoom::Zoomed { level, .. } => level,
            TimelineZoom::FitAll => panic!("expected a zoomed timeline"),
        }
    }

    #[test]
    fn zooming_in_steps_through_year_quarter_and_month_then_stops() {
        let data = two_years();
        let year = TimelineZoom::FitAll.zoom_in(data, 0.5);
        assert_eq!(level_of(year), ZoomLevel::Year);
        assert_eq!(view_of(year).days(), 365);
        let quarter = year.zoom_in(data, 0.5);
        assert_eq!(level_of(quarter), ZoomLevel::Quarter);
        assert_eq!(view_of(quarter).days(), 91);
        let month = quarter.zoom_in(data, 0.5);
        assert_eq!(level_of(month), ZoomLevel::Month);
        assert_eq!(view_of(month).days(), 30);
        assert_eq!(
            month.zoom_in(data, 0.5),
            month,
            "Month is the closest level"
        );
    }

    #[test]
    fn zooming_in_skips_levels_wider_than_the_data() {
        // 143 days of data: a year would show everything, so the first step is a quarter.
        let data = range(date(2026, 10, 1), date(2027, 2, 21));
        assert_eq!(
            level_of(TimelineZoom::FitAll.zoom_in(data, 0.5)),
            ZoomLevel::Quarter
        );
    }

    #[test]
    fn zooming_keeps_the_anchor_date_where_it_is() {
        let data = two_years();
        let anchor_date = data.date_at(0.25);
        let year = TimelineZoom::FitAll.zoom_in(data, 0.25);
        let view = view_of(year);
        assert!(
            (view.frac_of(anchor_date) - 0.25).abs() < 0.01,
            "the date under the pointer stays under it: {view:?}"
        );
        let anchor_date = view.date_at(0.8);
        let quarter = view_of(year.zoom_in(data, 0.8));
        assert!(
            (quarter.frac_of(anchor_date) - 0.8).abs() < 0.02,
            "{quarter:?}"
        );
    }

    #[test]
    fn zooming_near_an_edge_stays_inside_the_data() {
        let data = two_years();
        for anchor in [0.0, 1.0] {
            let view = view_of(TimelineZoom::FitAll.zoom_in(data, anchor));
            assert!(view.start >= data.start && view.end <= data.end, "{view:?}");
            assert_eq!(view.days(), 365);
        }
    }

    #[test]
    fn zooming_out_steps_back_and_then_fits_all() {
        let data = two_years();
        let month = TimelineZoom::FitAll
            .zoom_in(data, 0.5)
            .zoom_in(data, 0.5)
            .zoom_in(data, 0.5);
        let quarter = month.zoom_out(data, 0.5);
        assert_eq!(level_of(quarter), ZoomLevel::Quarter);
        let year = quarter.zoom_out(data, 0.5);
        assert_eq!(level_of(year), ZoomLevel::Year);
        assert_eq!(year.zoom_out(data, 0.5), TimelineZoom::FitAll);
        assert_eq!(
            TimelineZoom::FitAll.zoom_out(data, 0.5),
            TimelineZoom::FitAll
        );
    }

    #[test]
    fn panning_moves_the_view_and_stops_at_the_data_edges() {
        let data = two_years();
        let quarter = TimelineZoom::FitAll.zoom_in(data, 0.0).zoom_in(data, 0.0);
        let start = view_of(quarter);
        assert_eq!(start.start, data.start);

        let later = view_of(quarter.pan_days(data, 10));
        assert_eq!(later.start, date(2026, 1, 11));
        assert_eq!(later.days(), 91);

        assert_eq!(
            view_of(quarter.pan_days(data, -10)),
            start,
            "already at the start"
        );
        let end = view_of(quarter.pan_days(data, 10_000));
        assert_eq!(end.end, data.end, "stops at the end");
        assert_eq!(end.days(), 91);

        let quarter_step = view_of(quarter.pan_frac(data, 0.25));
        assert_eq!((quarter_step.start - start.start).num_days(), 23);
    }

    #[test]
    fn a_fitted_timeline_does_not_pan() {
        let data = two_years();
        assert_eq!(
            TimelineZoom::FitAll.pan_days(data, 30),
            TimelineZoom::FitAll
        );
        assert_eq!(
            TimelineZoom::FitAll.centred_on(data, date(2026, 6, 1)),
            TimelineZoom::FitAll
        );
    }

    #[test]
    fn centring_on_today_keeps_the_level() {
        let data = two_years();
        let quarter = TimelineZoom::FitAll.zoom_in(data, 0.0).zoom_in(data, 0.0);
        let today = date(2027, 3, 1);
        let centred = quarter.centred_on(data, today);
        assert_eq!(level_of(centred), ZoomLevel::Quarter);
        assert!((view_of(centred).frac_of(today) - 0.5).abs() < 0.02);
    }

    #[test]
    fn zooming_to_a_release_fits_its_dates_with_a_margin() {
        let data = two_years();
        let release = range(date(2026, 11, 1), date(2026, 12, 11));
        let zoom = TimelineZoom::fitted_to(release, data);
        assert_eq!(level_of(zoom), ZoomLevel::Release);
        let view = view_of(zoom);
        // A 40-day release gets 4 days either side.
        assert_eq!(view.start, date(2026, 10, 28));
        assert_eq!(view.end, date(2026, 12, 15));
    }

    #[test]
    fn a_release_with_only_a_release_date_starts_two_weeks_before_it() {
        let version = ProjectVersion {
            release_date: Some(date(2026, 12, 20)),
            start_date: None,
            ..test_version()
        };
        assert_eq!(
            version_range(&version),
            Some(range(date(2026, 12, 6), date(2026, 12, 20)))
        );
        let no_release = ProjectVersion {
            release_date: None,
            start_date: Some(date(2026, 12, 6)),
            ..test_version()
        };
        assert_eq!(version_range(&no_release), None);
    }

    #[test]
    fn a_one_day_release_still_shows_at_least_a_week() {
        let data = two_years();
        let day = range(date(2026, 6, 10), date(2026, 6, 11));
        let view = view_of(TimelineZoom::fitted_to(day, data));
        assert!(view.days() >= MIN_VIEW_DAYS, "{view:?}");
        assert!(view.contains(day.start) && view.contains(day.end));
    }

    #[test]
    fn zooming_to_a_someday_release_stays_inside_the_data() {
        let data = two_years();
        let someday = range(date(2027, 12, 1), date(9999, 12, 31));
        let view = view_of(TimelineZoom::fitted_to(someday, data));
        assert!(view.end <= data.end && view.start >= data.start, "{view:?}");
        let whole = range(date(1900, 1, 1), date(9999, 12, 31));
        assert_eq!(TimelineZoom::fitted_to(whole, data), TimelineZoom::FitAll);
    }

    #[test]
    fn a_zoomed_view_moves_back_inside_data_that_has_shrunk() {
        let zoom = TimelineZoom::Zoomed {
            level: ZoomLevel::Month,
            view: range(date(2027, 11, 1), date(2027, 12, 1)),
        };
        let data = range(date(2026, 1, 1), date(2027, 6, 1));
        let view = zoom.view(data);
        assert_eq!(view.end, data.end);
        assert_eq!(view.days(), 30);
        assert_eq!(
            zoom.view(range(date(2027, 11, 5), date(2027, 11, 20)))
                .days(),
            15
        );
    }

    #[test]
    fn the_label_names_the_level_and_the_dates_shown() {
        let data = two_years();
        assert_eq!(TimelineZoom::FitAll.label(data), "Fit all");
        let zoom = TimelineZoom::Zoomed {
            level: ZoomLevel::Quarter,
            view: range(date(2026, 12, 15), date(2027, 3, 16)),
        };
        assert_eq!(zoom.label(data), "Quarter · 15 Dec 2026 – 16 Mar 2027");
    }

    fn test_version() -> ProjectVersion {
        ProjectVersion {
            id: "v".into(),
            project_key: rusty_jira_domain::ProjectKey::new("ARCH"),
            name: "v".into(),
            description: None,
            archived: false,
            released: false,
            start_date: None,
            release_date: None,
            overdue: false,
        }
    }
}
