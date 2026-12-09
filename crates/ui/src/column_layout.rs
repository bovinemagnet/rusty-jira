//! The widths of the issue list's resizable columns (#4): their limits, how the stored widths
//! are fitted to the list's width, and how a drag, a key or a reset changes them. Kept free of
//! GPUI so it can be tested on its own.
//!
//! KEY, STATUS and UPD. can be resized. SUMMARY takes the width left over, and the type,
//! priority and assignee icons keep fixed widths.

use rusty_jira_domain::ColumnWidths;

use crate::list_sort::SortColumn;

/// The space either side of the heading row and of every row.
pub const PADDING: f32 = 16.0;
/// The space between two columns.
pub const GAP: f32 = 12.0;
/// The width of the type, priority and assignee icon columns.
pub const ICON_WIDTH: f32 = 24.0;
/// The narrowest the summary is made to give way to the other columns.
pub const SUMMARY_MIN: f32 = 120.0;
/// How far one press of a widen or narrow command moves a column's edge.
pub const STEP: f32 = 16.0;
/// The width a hidden column is drawn at: a strip holding just its resize handle.
pub const COLLAPSED_WIDTH: f32 = 6.0;

/// The columns that can be resized.
pub const RESIZABLE: [SortColumn; 3] = [SortColumn::Key, SortColumn::Status, SortColumn::Updated];

/// The narrowest and widest a resizable column may be, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub min: f32,
    pub max: f32,
}

/// `column`'s limits, or `None` for a column that cannot be resized.
pub fn limits(column: SortColumn) -> Option<Limits> {
    match column {
        SortColumn::Key => Some(Limits {
            min: 56.0,
            max: 200.0,
        }),
        SortColumn::Status => Some(Limits {
            min: 72.0,
            max: 240.0,
        }),
        SortColumn::Updated => Some(Limits {
            min: 36.0,
            max: 120.0,
        }),
        SortColumn::Type | SortColumn::Summary | SortColumn::Priority | SortColumn::Assignee => {
            None
        }
    }
}

/// The widths the columns are drawn at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fitted {
    pub key: f32,
    pub status: f32,
    pub updated: f32,
}

impl Fitted {
    /// `column`'s width, or `None` for the summary, which takes what is left.
    pub fn width(&self, column: SortColumn) -> Option<f32> {
        match column {
            SortColumn::Key => Some(self.key),
            SortColumn::Status => Some(self.status),
            SortColumn::Updated => Some(self.updated),
            SortColumn::Type | SortColumn::Priority | SortColumn::Assignee => Some(ICON_WIDTH),
            SortColumn::Summary => None,
        }
    }

    fn width_mut(&mut self, column: SortColumn) -> Option<&mut f32> {
        match column {
            SortColumn::Key => Some(&mut self.key),
            SortColumn::Status => Some(&mut self.status),
            SortColumn::Updated => Some(&mut self.updated),
            _ => None,
        }
    }

    /// The width left for the summary in a list `list_width` pixels wide.
    fn summary(&self, list_width: f32) -> f32 {
        list_width
            - 2.0 * PADDING
            - 6.0 * GAP
            - 3.0 * ICON_WIDTH
            - self.key
            - self.status
            - self.updated
    }
}

/// The stored width of `column`, or `None` for a column that cannot be resized.
fn stored(widths: &ColumnWidths, column: SortColumn) -> Option<u32> {
    match column {
        SortColumn::Key => Some(widths.key),
        SortColumn::Status => Some(widths.status),
        SortColumn::Updated => Some(widths.updated),
        _ => None,
    }
}

/// `widths` with `column` set to `width`, rounded to a whole pixel; 0 hides it.
fn with_width(widths: &ColumnWidths, column: SortColumn, width: f32) -> ColumnWidths {
    let width = width.round().max(0.0) as u32;
    let mut widths = *widths;
    match column {
        SortColumn::Key => widths.key = width,
        SortColumn::Status => widths.status = width,
        SortColumn::Updated => widths.updated = width,
        _ => {}
    }
    widths
}

/// Whether `column` has been hidden, which is stored as a width of 0.
pub fn is_collapsed(widths: &ColumnWidths, column: SortColumn) -> bool {
    stored(widths, column) == Some(0)
}

/// The widths to draw the columns at in a list `list_width` pixels wide: the stored widths
/// within each column's limits, and a hidden column as a strip. When the list cannot fit them
/// and [`SUMMARY_MIN`] for the summary, STATUS gives way first, then KEY and then UPD., each
/// down to its minimum; past that the summary is narrower still.
pub fn fit(widths: &ColumnWidths, list_width: f32) -> Fitted {
    let shown = |column: SortColumn| match (stored(widths, column), limits(column)) {
        (Some(0), _) => COLLAPSED_WIDTH,
        (Some(width), Some(limits)) => (width as f32).clamp(limits.min, limits.max),
        _ => 0.0,
    };
    let mut fitted = Fitted {
        key: shown(SortColumn::Key),
        status: shown(SortColumn::Status),
        updated: shown(SortColumn::Updated),
    };
    let mut over = SUMMARY_MIN - fitted.summary(list_width);
    for column in [SortColumn::Status, SortColumn::Key, SortColumn::Updated] {
        if over <= 0.0 {
            break;
        }
        let min = limits(column).map_or(0.0, |limits| limits.min);
        if let Some(width) = fitted.width_mut(column) {
            let given = over.min(*width - min).max(0.0);
            *width -= given;
            over -= given;
        }
    }
    fitted
}

/// `column` set to `width`, kept within its limits and short of taking the summary below its
/// minimum; with `collapse`, a width below the minimum hides the column instead.
fn set_within(
    widths: &ColumnWidths,
    column: SortColumn,
    width: f32,
    list_width: f32,
    collapse: bool,
) -> ColumnWidths {
    let Some(limits) = limits(column) else {
        return *widths;
    };
    if width < limits.min && collapse {
        return with_width(widths, column, 0.0);
    }
    let fitted = fit(widths, list_width);
    let now = fitted.width(column).unwrap_or(0.0);
    let room = now + fitted.summary(list_width) - SUMMARY_MIN;
    let width = width.min(limits.max).min(room).max(limits.min);
    with_width(widths, column, width)
}

/// `widths` after `column`'s handle is dragged to `pointer_x`, in a list running from `left` to
/// `right` in window coordinates. KEY grows from its left edge; STATUS and UPD. from their
/// right edge, as their handle is on the side facing the summary. The width stops at the
/// column's limits and short of taking the summary below its minimum. With `collapse`, a
/// column dragged past its minimum is hidden instead.
pub fn dragged(
    widths: &ColumnWidths,
    column: SortColumn,
    pointer_x: f32,
    left: f32,
    right: f32,
    collapse: bool,
) -> ColumnWidths {
    let fitted = fit(widths, right - left);
    let width = match column {
        SortColumn::Key => pointer_x - left - PADDING,
        SortColumn::Updated => right - PADDING - pointer_x,
        SortColumn::Status => {
            right - PADDING - fitted.updated - 3.0 * GAP - 2.0 * ICON_WIDTH - pointer_x
        }
        _ => return *widths,
    };
    set_within(widths, column, width, right - left, collapse)
}

/// `widths` with `column` widened by `by` pixels (narrowed when negative), as one command does,
/// measured from the width shown. A hidden column is shown at its minimum when widened. With
/// `collapse`, narrowing a column already at its minimum hides it, as a drag past it does.
pub fn stepped(
    widths: &ColumnWidths,
    column: SortColumn,
    by: f32,
    list_width: f32,
    collapse: bool,
) -> ColumnWidths {
    let Some(limits) = limits(column) else {
        return *widths;
    };
    if is_collapsed(widths, column) {
        return if by > 0.0 {
            with_width(widths, column, limits.min)
        } else {
            *widths
        };
    }
    let now = fit(widths, list_width).width(column).unwrap_or(limits.min);
    if collapse && by < 0.0 && now <= limits.min {
        return with_width(widths, column, 0.0);
    }
    set_within(widths, column, now + by, list_width, false)
}

/// `widths` with `column` back at its default width.
pub fn reset(widths: &ColumnWidths, column: SortColumn) -> ColumnWidths {
    match stored(&ColumnWidths::default(), column) {
        Some(default) => with_width(widths, column, default as f32),
        None => *widths,
    }
}

/// `widths` with every hidden column shown at its default width.
pub fn expanded(widths: &ColumnWidths) -> ColumnWidths {
    RESIZABLE.into_iter().fold(*widths, |widths, column| {
        if is_collapsed(&widths, column) {
            reset(&widths, column)
        } else {
            widths
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widths(key: u32, status: u32, updated: u32) -> ColumnWidths {
        ColumnWidths {
            key,
            status,
            updated,
        }
    }

    /// The width taken by everything but the summary and the three resizable columns.
    const FIXED: f32 = 2.0 * PADDING + 6.0 * GAP + 3.0 * ICON_WIDTH;

    #[test]
    fn only_key_status_and_updated_can_be_resized() {
        for column in SortColumn::ALL {
            assert_eq!(
                limits(column).is_some(),
                RESIZABLE.contains(&column),
                "{column:?}"
            );
        }
        for column in RESIZABLE {
            let limits = limits(column).expect("limits");
            let default = fit(&ColumnWidths::default(), 2000.0)
                .width(column)
                .expect("a width");
            assert!(limits.min < default && default < limits.max, "{column:?}");
        }
    }

    #[test]
    fn a_wide_list_draws_the_stored_widths_and_the_icons_at_their_own() {
        let fitted = fit(&widths(90, 130, 60), 1200.0);
        assert_eq!(fitted.width(SortColumn::Key), Some(90.0));
        assert_eq!(fitted.width(SortColumn::Status), Some(130.0));
        assert_eq!(fitted.width(SortColumn::Updated), Some(60.0));
        for icon in [SortColumn::Type, SortColumn::Priority, SortColumn::Assignee] {
            assert_eq!(fitted.width(icon), Some(ICON_WIDTH));
        }
        assert_eq!(fitted.width(SortColumn::Summary), None);
    }

    #[test]
    fn stored_widths_are_kept_within_the_limits() {
        let fitted = fit(&widths(1, 1, 1), 1200.0);
        for column in RESIZABLE {
            assert_eq!(
                fitted.width(column),
                Some(limits(column).expect("limits").min)
            );
        }
        let fitted = fit(&widths(5000, 5000, 5000), 5000.0);
        for column in RESIZABLE {
            assert_eq!(
                fitted.width(column),
                Some(limits(column).expect("limits").max)
            );
        }
    }

    /// When the list cannot fit them and the summary's minimum, STATUS gives way first, then
    /// KEY and then UPD., each down to its minimum.
    #[test]
    fn a_narrow_list_takes_width_from_status_then_key_then_updated() {
        let stored = widths(150, 200, 100);
        let min = |c| limits(c).expect("limits").min;

        let list = FIXED + 150.0 + 200.0 + 100.0 + SUMMARY_MIN - 30.0;
        let fitted = fit(&stored, list);
        assert_eq!(fitted.width(SortColumn::Status), Some(170.0));
        assert_eq!(fitted.width(SortColumn::Key), Some(150.0));

        let list = FIXED + 150.0 + min(SortColumn::Status) + 100.0 + SUMMARY_MIN - 20.0;
        let fitted = fit(&stored, list);
        assert_eq!(
            fitted.width(SortColumn::Status),
            Some(min(SortColumn::Status))
        );
        assert_eq!(fitted.width(SortColumn::Key), Some(130.0));
        assert_eq!(fitted.width(SortColumn::Updated), Some(100.0));

        let fitted = fit(&stored, 100.0);
        for column in RESIZABLE {
            assert_eq!(fitted.width(column), Some(min(column)), "{column:?}");
        }
    }

    #[test]
    fn a_hidden_column_is_drawn_as_a_strip() {
        let stored = widths(0, 104, 44);
        assert!(is_collapsed(&stored, SortColumn::Key));
        assert!(!is_collapsed(&stored, SortColumn::Status));
        assert!(!is_collapsed(&stored, SortColumn::Summary));
        assert_eq!(
            fit(&stored, 1200.0).width(SortColumn::Key),
            Some(COLLAPSED_WIDTH)
        );
    }

    /// KEY grows from its left edge; STATUS and UPD. from their right edge, so their handle is
    /// on the side facing the summary.
    #[test]
    fn dragging_a_handle_sets_its_columns_width() {
        let (left, right) = (300.0, 1300.0);
        let stored = ColumnWidths::default();

        let after = dragged(
            &stored,
            SortColumn::Key,
            left + PADDING + 130.0,
            left,
            right,
            false,
        );
        assert_eq!(after, ColumnWidths { key: 130, ..stored });

        let after = dragged(
            &stored,
            SortColumn::Updated,
            right - PADDING - 80.0,
            left,
            right,
            false,
        );
        assert_eq!(
            after,
            ColumnWidths {
                updated: 80,
                ..stored
            }
        );

        let status_right = right - PADDING - 44.0 - GAP - ICON_WIDTH - GAP - ICON_WIDTH - GAP;
        let after = dragged(
            &stored,
            SortColumn::Status,
            status_right - 150.0,
            left,
            right,
            false,
        );
        assert_eq!(
            after,
            ColumnWidths {
                status: 150,
                ..stored
            }
        );

        // STATUS's right edge moves with UPD.'s width.
        let wide_updated = ColumnWidths {
            updated: 100,
            ..stored
        };
        let after = dragged(
            &wide_updated,
            SortColumn::Status,
            status_right - 56.0 - 150.0,
            left,
            right,
            false,
        );
        assert_eq!(after.status, 150);

        let after = dragged(&stored, SortColumn::Summary, 500.0, left, right, false);
        assert_eq!(after, stored);
    }

    #[test]
    fn a_drag_stops_at_the_limits_and_leaves_the_summary_its_minimum() {
        let (left, right) = (0.0, 1000.0);
        let stored = ColumnWidths::default();
        let key = |x| dragged(&stored, SortColumn::Key, x, left, right, false).key;

        assert_eq!(
            key(PADDING + 2.0) as f32,
            limits(SortColumn::Key).expect("l").min
        );
        assert_eq!(
            key(PADDING + 900.0) as f32,
            limits(SortColumn::Key).expect("l").max
        );

        // In a narrower list the summary's minimum is reached first, leaving the other
        // columns as they were.
        let right = 600.0;
        let room = right - FIXED - 104.0 - 44.0 - SUMMARY_MIN;
        let after = dragged(&stored, SortColumn::Key, PADDING + 400.0, 0.0, right, false);
        assert_eq!(after.key as f32, room);
        assert_eq!(after.status, 104);
    }

    #[test]
    fn with_collapse_a_drag_past_the_minimum_hides_the_column() {
        let stored = ColumnWidths::default();
        let after = dragged(&stored, SortColumn::Key, PADDING + 10.0, 0.0, 1000.0, true);
        assert_eq!(after.key, 0);
        let after = dragged(&after, SortColumn::Key, PADDING + 100.0, 0.0, 1000.0, true);
        assert_eq!(after.key, 100);
    }

    #[test]
    fn a_step_widens_or_narrows_within_the_limits() {
        let stored = ColumnWidths::default();
        let after = stepped(&stored, SortColumn::Status, STEP, 1200.0, false);
        assert_eq!(
            after,
            ColumnWidths {
                status: 104 + STEP as u32,
                ..stored
            }
        );
        let after = stepped(&stored, SortColumn::Status, -STEP, 1200.0, false);
        assert_eq!(
            after,
            ColumnWidths {
                status: 104 - STEP as u32,
                ..stored
            }
        );

        let min = limits(SortColumn::Updated).expect("l").min as u32;
        let at_min = ColumnWidths {
            updated: min,
            ..stored
        };
        assert_eq!(
            stepped(&at_min, SortColumn::Updated, -STEP, 1200.0, false),
            at_min
        );
        let hidden = stepped(&at_min, SortColumn::Updated, -STEP, 1200.0, true);
        assert_eq!(hidden.updated, 0);
        assert_eq!(
            stepped(&hidden, SortColumn::Updated, -STEP, 1200.0, true),
            hidden
        );
        assert_eq!(
            stepped(&hidden, SortColumn::Updated, STEP, 1200.0, true).updated,
            min
        );

        // A step is measured from the width shown, and leaves the summary its minimum.
        let narrow = FIXED + 74.0 + 104.0 + 44.0 + SUMMARY_MIN;
        assert_eq!(
            stepped(&stored, SortColumn::Key, STEP, narrow, false),
            stored
        );
        let wide_status = ColumnWidths {
            status: 200,
            ..stored
        };
        let shown = fit(&wide_status, narrow + 40.0).status;
        assert_eq!(shown, 144.0);
        let after = stepped(
            &wide_status,
            SortColumn::Status,
            -STEP,
            narrow + 40.0,
            false,
        );
        assert_eq!(after.status as f32, shown - STEP);

        assert_eq!(
            stepped(&stored, SortColumn::Type, STEP, 1200.0, false),
            stored
        );
    }

    #[test]
    fn reset_and_expanded_restore_the_defaults() {
        let changed = widths(0, 200, 0);
        assert_eq!(
            reset(&changed, SortColumn::Status),
            ColumnWidths {
                status: 104,
                ..changed
            }
        );
        assert_eq!(
            reset(&changed, SortColumn::Key),
            ColumnWidths { key: 74, ..changed }
        );
        assert_eq!(expanded(&changed), widths(74, 200, 44));
    }
}
