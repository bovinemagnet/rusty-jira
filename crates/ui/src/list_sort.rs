//! Sorting the issue list by its column headings (#4): what choosing a heading does, how the
//! headings and the Sort button show the sort, and which headings a list can sort by, kept
//! apart from GPUI so they can be unit-tested.

use rusty_jira_domain::{Issue, RememberListSort, RememberedListSorts, SortDirection, SortField};

/// An issue list's sort: the field and its direction.
pub type ListSort = (SortField, SortDirection);

/// How a list is sorted until a heading or the Sort button changes it: most recently updated
/// first.
pub const DEFAULT_SORT: ListSort = (SortField::Updated, SortDirection::Desc);

/// A column of the issue list, in heading order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Key,
    Type,
    Summary,
    Status,
    Priority,
    Assignee,
    Updated,
}

impl SortColumn {
    /// Every column, in the order the heading row shows them.
    pub const ALL: [Self; 7] = [
        Self::Key,
        Self::Type,
        Self::Summary,
        Self::Status,
        Self::Priority,
        Self::Assignee,
        Self::Updated,
    ];

    /// The field the column sorts by.
    pub fn field(self) -> SortField {
        match self {
            Self::Key => SortField::Key,
            Self::Type => SortField::IssueType,
            Self::Summary => SortField::Summary,
            Self::Status => SortField::Status,
            Self::Priority => SortField::Priority,
            Self::Assignee => SortField::Assignee,
            Self::Updated => SortField::Updated,
        }
    }

    /// The column that shows `field`, if the list has one.
    pub fn of(field: SortField) -> Option<Self> {
        Self::ALL.into_iter().find(|column| column.field() == field)
    }

    /// The column's name in words, lower case, as labels and messages use it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Type => "type",
            Self::Summary => "summary",
            Self::Status => "status",
            Self::Priority => "priority",
            Self::Assignee => "assignee",
            Self::Updated => "updated",
        }
    }

    /// The heading row's text for the column. The narrow icon columns have a letter, which
    /// their tooltip and accessible name spell out.
    pub fn heading(self) -> &'static str {
        match self {
            Self::Key => "KEY",
            Self::Type => "T",
            Self::Summary => "SUMMARY",
            Self::Status => "STATUS",
            Self::Priority => "P",
            Self::Assignee => "A",
            Self::Updated => "UPD.",
        }
    }

    /// The direction a column sorts in when it is first chosen: newest and highest priority
    /// first, and the rest ascending.
    pub fn first_direction(self) -> SortDirection {
        match self {
            Self::Updated | Self::Priority => SortDirection::Desc,
            _ => SortDirection::Asc,
        }
    }

    /// Whether the cache can sort by the column while offline. Jira orders status, priority
    /// and type by its administrators' settings, which the cache does not have.
    pub fn sorts_offline(self) -> bool {
        !matches!(self, Self::Type | Self::Status | Self::Priority)
    }
}

/// The width of `column`'s heading and cells, in pixels, the same in the heading row and every
/// row so they line up. `None` for the summary, which takes the width left over.
pub fn column_width(column: SortColumn) -> Option<f32> {
    match column {
        SortColumn::Key => Some(74.0),
        SortColumn::Type => Some(24.0),
        SortColumn::Summary => None,
        SortColumn::Status => Some(104.0),
        SortColumn::Priority => Some(24.0),
        SortColumn::Assignee => Some(24.0),
        SortColumn::Updated => Some(44.0),
    }
}

/// The sort after choosing `column`'s heading: the column in its first direction, or the
/// other direction when it is already the sorted column.
pub fn choose_heading(current: Option<ListSort>, column: SortColumn) -> ListSort {
    match current {
        Some((field, direction)) if field == column.field() => (field, reversed(direction)),
        _ => (column.field(), column.first_direction()),
    }
}

fn reversed(direction: SortDirection) -> SortDirection {
    match direction {
        SortDirection::Asc => SortDirection::Desc,
        SortDirection::Desc => SortDirection::Asc,
    }
}

/// Why a list cannot be sorted from the cache by a column, while offline.
pub const OFFLINE_SORT_REASON: &str = "Can't sort by this column while offline: Jira orders it by its site settings, which this \
     device doesn't have.";

/// Whether a heading can be chosen, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadingState {
    Sortable,
    Unavailable(&'static str),
}

/// Whether `column`'s heading sorts the list: not when the list keeps its own order (with the
/// reason given as `own_order`), nor offline for a column the cache cannot sort.
pub fn heading_state(
    own_order: Option<&'static str>,
    cache_only: Option<&'static str>,
    column: SortColumn,
) -> HeadingState {
    match (own_order, cache_only) {
        (Some(reason), _) => HeadingState::Unavailable(reason),
        (None, Some(reason)) if !column.sorts_offline() => HeadingState::Unavailable(reason),
        _ => HeadingState::Sortable,
    }
}

/// Why a list kept on this device cannot be sorted by a column.
pub const LOCAL_SORT_REASON: &str = "This list is kept on this device, which can't sort it by \
     this column: Jira orders it by its site settings.";

/// The sort a list kept on this device can be put in: `sort`, or its own order when the
/// device cannot sort by that column.
pub fn local_sort(sort: Option<ListSort>) -> Option<ListSort> {
    sort.filter(|(field, _)| SortColumn::of(*field).is_some_and(SortColumn::sorts_offline))
}

/// Sorts `issues` on this device by `sort`, as the cache sorts offline lists.
pub fn sort_issues_locally(issues: &mut [Issue], sort: ListSort) {
    use std::cmp::Ordering;
    let (field, direction) = sort;
    let directed = |order: Ordering| match direction {
        SortDirection::Asc => order,
        SortDirection::Desc => order.reverse(),
    };
    // A key's project, then its number, as the cache orders keys.
    let key_order = |a: &Issue, b: &Issue| {
        a.project_key
            .as_str()
            .cmp(b.project_key.as_str())
            .then_with(|| key_number(a).cmp(&key_number(b)))
    };
    // As SQLite's NOCASE, which folds ASCII letters only.
    let folded = |text: &str| text.to_ascii_lowercase();
    issues.sort_by(|a, b| match field {
        SortField::Key => directed(key_order(a, b)),
        SortField::Updated => {
            directed(a.updated_at.cmp(&b.updated_at)).then_with(|| key_order(a, b))
        }
        SortField::Created => {
            directed(a.created_at.cmp(&b.created_at)).then_with(|| key_order(a, b))
        }
        SortField::Summary => {
            directed(folded(&a.summary).cmp(&folded(&b.summary))).then_with(|| key_order(a, b))
        }
        // Unassigned last in ascending order, as Jira puts them.
        SortField::Assignee => {
            let name = |issue: &Issue| issue.assignee.as_ref().map(|u| folded(&u.display_name));
            let unassigned = a.assignee.is_none().cmp(&b.assignee.is_none());
            directed(unassigned.then_with(|| name(a).cmp(&name(b)))).then_with(|| key_order(a, b))
        }
        // Not offered for lists kept on this device; see [`local_sort`].
        SortField::Priority | SortField::Status | SortField::IssueType => key_order(a, b),
    });
}

/// The number after a key's project, `0` if it has none.
fn key_number(issue: &Issue) -> u64 {
    issue
        .key
        .as_str()
        .split_once('-')
        .and_then(|(_, number)| number.parse().ok())
        .unwrap_or(0)
}

/// The sort a view opens in: as remembered under `remember`, or `default`. `view` names the
/// view; a view with none, as a typed query, is never remembered.
pub fn remembered_sort(
    remember: RememberListSort,
    sorts: &RememberedListSorts,
    view: Option<&str>,
    default: Option<ListSort>,
) -> Option<ListSort> {
    let Some(view) = view else {
        return default;
    };
    let remembered = match remember {
        RememberListSort::PerView => sorts.by_view.get(view).copied(),
        RememberListSort::OneForAllLists => sorts.all_lists,
        RememberListSort::DontRemember => None,
    };
    remembered.or(default)
}

/// Remembers `sort` as chosen for `view`, as `remember` says, `None` being the view's own
/// order. Whether anything remembered changed, so it needs storing.
pub fn remember_sort(
    remember: RememberListSort,
    sorts: &mut RememberedListSorts,
    view: Option<&str>,
    sort: Option<ListSort>,
) -> bool {
    let Some(view) = view else {
        return false;
    };
    match remember {
        RememberListSort::PerView => {
            let before = sorts.by_view.get(view).copied();
            match sort {
                Some(sort) => sorts.by_view.insert(view.to_owned(), sort),
                None => sorts.by_view.remove(view),
            };
            before != sort
        }
        RememberListSort::OneForAllLists => {
            let changed = sorts.all_lists != sort;
            sorts.all_lists = sort;
            changed
        }
        RememberListSort::DontRemember => false,
    }
}

/// The heading's text, with ▲ or ▼ after the sorted column's, so the sort is shown by more
/// than colour. An unavailable heading has none: its list is not in the list's sort.
pub fn heading_text(current: Option<ListSort>, column: SortColumn, state: HeadingState) -> String {
    let Some(current) = current.filter(|sort| sort.0 == column.field()) else {
        return column.heading().to_owned();
    };
    if state != HeadingState::Sortable {
        return column.heading().to_owned();
    }
    let arrow = match current.1 {
        SortDirection::Asc => "▲",
        SortDirection::Desc => "▼",
    };
    format!("{} {arrow}", column.heading())
}

/// The heading's accessible name and tooltip.
pub fn heading_label(current: Option<ListSort>, column: SortColumn, state: HeadingState) -> String {
    if let HeadingState::Unavailable(reason) = state {
        return format!("{}: {reason}", capitalised(column.name()));
    }
    let Some(current) = current.filter(|sort| sort.0 == column.field()) else {
        return format!("Sort by {}", column.name());
    };
    let (now, next) = match current.1 {
        SortDirection::Asc => ("ascending", "descending"),
        SortDirection::Desc => ("descending", "ascending"),
    };
    format!(
        "Sorted by {}, {now}. Choose again to sort {next}.",
        column.name()
    )
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The Sort button's label for `sort`.
pub fn sort_button_label(sort: ListSort) -> String {
    let name = match SortColumn::of(sort.0) {
        Some(column) => column.name(),
        None => "created",
    };
    let arrow = match sort.1 {
        SortDirection::Asc => "↑",
        SortDirection::Desc => "↓",
    };
    format!("Sort: {} {arrow}", capitalised(name))
}

/// The sort after the Sort button: it steps through its presets (Updated ↓, Priority ↓ and
/// Key ↑), and from any other sort back to the first.
pub fn next_preset(current: ListSort) -> ListSort {
    match current.0 {
        SortField::Updated => (SortField::Priority, SortDirection::Desc),
        SortField::Priority => (SortField::Key, SortDirection::Asc),
        _ => DEFAULT_SORT,
    }
}

/// The sort a list is read in: `sort`, unless offline and the cache cannot sort by it, when it
/// is [`DEFAULT_SORT`] instead.
pub fn sort_for_reading(sort: ListSort, offline: bool) -> ListSort {
    match SortColumn::of(sort.0) {
        Some(column) if offline && !column.sorts_offline() => DEFAULT_SORT,
        _ => sort,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SortDirection::{Asc, Desc};

    #[test]
    fn each_column_sorts_by_its_own_field() {
        let fields: Vec<SortField> = SortColumn::ALL.iter().map(|c| c.field()).collect();
        assert_eq!(
            fields,
            [
                SortField::Key,
                SortField::IssueType,
                SortField::Summary,
                SortField::Status,
                SortField::Priority,
                SortField::Assignee,
                SortField::Updated,
            ]
        );
        for column in SortColumn::ALL {
            assert_eq!(SortColumn::of(column.field()), Some(column));
        }
        assert_eq!(SortColumn::of(SortField::Created), None);
    }

    #[test]
    fn a_first_choice_sorts_newest_and_highest_first_and_the_rest_a_to_z() {
        for column in SortColumn::ALL {
            let expected = match column {
                SortColumn::Updated | SortColumn::Priority => Desc,
                _ => Asc,
            };
            assert_eq!(
                choose_heading(Some(DEFAULT_SORT), column),
                if column == SortColumn::Updated {
                    // Already sorted by Updated ↓, so choosing it reverses it.
                    (SortField::Updated, Asc)
                } else {
                    (column.field(), expected)
                },
                "{column:?}"
            );
            assert_eq!(column.first_direction(), expected, "{column:?}");
        }
    }

    #[test]
    fn choosing_the_sorted_heading_again_reverses_it() {
        let status_up = choose_heading(Some(DEFAULT_SORT), SortColumn::Status);
        assert_eq!(status_up, (SortField::Status, Asc));
        let status_down = choose_heading(Some(status_up), SortColumn::Status);
        assert_eq!(status_down, (SortField::Status, Desc));
        assert_eq!(
            choose_heading(Some(status_down), SortColumn::Status),
            status_up
        );
        // Another heading starts in its own first direction, whatever the current one.
        assert_eq!(
            choose_heading(Some(status_down), SortColumn::Key),
            (SortField::Key, Asc)
        );
        // A sort no heading shows is replaced, as any other column's would be.
        assert_eq!(
            choose_heading(Some((SortField::Created, Asc)), SortColumn::Priority),
            (SortField::Priority, Desc)
        );
    }

    #[test]
    fn only_the_sorted_heading_shows_its_direction() {
        let sort = (SortField::Status, Asc);
        assert_eq!(
            heading_text(Some(sort), SortColumn::Status, HeadingState::Sortable),
            "STATUS ▲"
        );
        assert_eq!(
            heading_text(
                Some((SortField::Status, Desc)),
                SortColumn::Status,
                HeadingState::Sortable
            ),
            "STATUS ▼"
        );
        assert_eq!(
            heading_text(Some(sort), SortColumn::Key, HeadingState::Sortable),
            "KEY"
        );
        assert_eq!(
            heading_text(Some(sort), SortColumn::Updated, HeadingState::Sortable),
            "UPD."
        );
        assert_eq!(
            heading_text(
                Some((SortField::Priority, Desc)),
                SortColumn::Priority,
                HeadingState::Sortable
            ),
            "P ▼"
        );
    }

    #[test]
    fn an_unavailable_heading_shows_no_direction() {
        // A list in its own order is not sorted by the list's sort, so no heading claims it.
        let unavailable = HeadingState::Unavailable("Own order.");
        assert_eq!(
            heading_text(Some(DEFAULT_SORT), SortColumn::Updated, unavailable),
            "UPD."
        );
        assert_eq!(
            heading_text(
                Some(DEFAULT_SORT),
                SortColumn::Updated,
                HeadingState::Sortable
            ),
            "UPD. ▼"
        );
    }

    #[test]
    fn every_heading_has_text_and_a_name() {
        for column in SortColumn::ALL {
            assert!(!column.heading().is_empty(), "{column:?}");
            assert!(!column.name().is_empty(), "{column:?}");
        }
        assert_eq!(SortColumn::Type.name(), "type");
        assert_eq!(SortColumn::Updated.name(), "updated");
    }

    #[test]
    fn heading_labels_say_the_sort_in_words() {
        let sort = (SortField::Status, Asc);
        assert_eq!(
            heading_label(Some(sort), SortColumn::Status, HeadingState::Sortable),
            "Sorted by status, ascending. Choose again to sort descending."
        );
        assert_eq!(
            heading_label(
                Some((SortField::Status, Desc)),
                SortColumn::Status,
                HeadingState::Sortable
            ),
            "Sorted by status, descending. Choose again to sort ascending."
        );
        assert_eq!(
            heading_label(Some(sort), SortColumn::Assignee, HeadingState::Sortable),
            "Sort by assignee"
        );
        assert_eq!(
            heading_label(
                Some(sort),
                SortColumn::Priority,
                HeadingState::Unavailable("Why.")
            ),
            "Priority: Why."
        );
    }

    #[test]
    fn the_sort_button_names_any_sort() {
        assert_eq!(sort_button_label(DEFAULT_SORT), "Sort: Updated ↓");
        assert_eq!(
            sort_button_label((SortField::Priority, Desc)),
            "Sort: Priority ↓"
        );
        assert_eq!(sort_button_label((SortField::Key, Asc)), "Sort: Key ↑");
        // A heading's sort is named too, not reported as Updated.
        assert_eq!(
            sort_button_label((SortField::Status, Asc)),
            "Sort: Status ↑"
        );
        assert_eq!(
            sort_button_label((SortField::Assignee, Desc)),
            "Sort: Assignee ↓"
        );
        assert_eq!(
            sort_button_label((SortField::Created, Desc)),
            "Sort: Created ↓"
        );
    }

    #[test]
    fn the_sort_button_steps_through_its_presets() {
        let priority = next_preset(DEFAULT_SORT);
        assert_eq!(priority, (SortField::Priority, Desc));
        let key = next_preset(priority);
        assert_eq!(key, (SortField::Key, Asc));
        assert_eq!(next_preset(key), DEFAULT_SORT);
        // From a heading's sort, back to the first preset.
        assert_eq!(next_preset((SortField::Status, Asc)), DEFAULT_SORT);
        assert_eq!(
            next_preset((SortField::Updated, Asc)),
            (SortField::Priority, Desc)
        );
    }

    #[test]
    fn offline_only_columns_the_cache_can_order_are_sortable() {
        let offline: Vec<SortColumn> = SortColumn::ALL
            .into_iter()
            .filter(|c| c.sorts_offline())
            .collect();
        assert_eq!(
            offline,
            [
                SortColumn::Key,
                SortColumn::Summary,
                SortColumn::Assignee,
                SortColumn::Updated
            ]
        );
        assert_eq!(
            heading_state(None, Some(OFFLINE_SORT_REASON), SortColumn::Status),
            HeadingState::Unavailable(OFFLINE_SORT_REASON)
        );
        assert_eq!(
            heading_state(None, Some(OFFLINE_SORT_REASON), SortColumn::Key),
            HeadingState::Sortable
        );
        assert_eq!(
            heading_state(None, None, SortColumn::Status),
            HeadingState::Sortable
        );
        assert_eq!(
            heading_state(Some("Own order."), None, SortColumn::Key),
            HeadingState::Unavailable("Own order.")
        );
    }

    #[test]
    fn only_the_summary_takes_the_width_left_over() {
        for column in SortColumn::ALL {
            match column_width(column) {
                None => assert_eq!(column, SortColumn::Summary),
                // Wide enough for the heading and its arrow.
                Some(width) => assert!(width >= 24.0, "{column:?} is {width} px wide"),
            }
        }
        assert!(column_width(SortColumn::Key).is_some());
    }

    #[test]
    fn a_list_read_offline_falls_back_to_a_sort_the_cache_has() {
        let by_status = (SortField::Status, Asc);
        assert_eq!(sort_for_reading(by_status, false), by_status);
        assert_eq!(sort_for_reading(by_status, true), DEFAULT_SORT);
        let by_summary = (SortField::Summary, Desc);
        assert_eq!(sort_for_reading(by_summary, true), by_summary);
        let by_created = (SortField::Created, Asc);
        assert_eq!(sort_for_reading(by_created, true), by_created);
    }

    #[test]
    fn a_list_in_its_own_order_shows_no_sort_and_starts_a_heading_in_its_first_direction() {
        for column in SortColumn::ALL {
            assert_eq!(
                choose_heading(None, column),
                (column.field(), column.first_direction())
            );
            assert_eq!(
                heading_text(None, column, HeadingState::Sortable),
                column.heading()
            );
            assert_eq!(
                heading_label(None, column, HeadingState::Sortable),
                format!("Sort by {}", column.name())
            );
        }
    }

    #[test]
    fn a_list_kept_on_this_device_sorts_only_what_the_cache_can() {
        assert_eq!(
            heading_state(None, Some(LOCAL_SORT_REASON), SortColumn::Priority),
            HeadingState::Unavailable(LOCAL_SORT_REASON)
        );
        assert_eq!(
            heading_state(None, Some(LOCAL_SORT_REASON), SortColumn::Summary),
            HeadingState::Sortable
        );
        assert_eq!(local_sort(Some((SortField::Status, Asc))), None);
        assert_eq!(
            local_sort(Some((SortField::Assignee, Desc))),
            Some((SortField::Assignee, Desc))
        );
        assert_eq!(local_sort(None), None);
    }

    fn issue(key: &str, summary: &str, assignee: Option<&str>, minutes_ago: i64) -> Issue {
        use rusty_jira_domain::*;
        let project = key.split('-').next().unwrap_or_default();
        Issue {
            site_id: SiteId::new("s"),
            id: IssueId::new(key),
            key: IssueKey::new(key),
            project_id: ProjectId::new(project),
            project_key: ProjectKey::new(project),
            summary: summary.into(),
            description_adf: None,
            status: Status {
                id: StatusId::new("1"),
                name: "To Do".into(),
                category: StatusCategory::ToDo,
            },
            issue_type: IssueType {
                id: "t".into(),
                name: "Task".into(),
                subtask: false,
                hierarchy_level: None,
            },
            priority: None,
            assignee: assignee.map(|name| UserRef {
                account_id: UserAccountId::new(name),
                display_name: name.into(),
                email_address: None,
                avatar_url: None,
            }),
            reporter: None,
            labels: Vec::new(),
            fix_versions: Vec::new(),
            parent_key: None,
            due_date: None,
            created_at: chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
            updated_at: chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
            fetched_at: chrono::Utc::now(),
            custom_fields: Default::default(),
            links: Vec::new(),
            comment_count: 0,
            capabilities: IssueCapabilities::default(),
        }
    }

    fn keys(issues: &[Issue]) -> Vec<&str> {
        issues.iter().map(|i| i.key.as_str()).collect()
    }

    /// Recent and Favourites are sorted on this device as the cache sorts offline lists: keys
    /// by project then number, text ignoring case, unassigned last, and the key breaking ties.
    #[test]
    fn local_lists_sort_as_the_cache_does() {
        let mut issues = vec![
            issue("ARCH-10", "beta", Some("Zed"), 3),
            issue("ARCH-9", "Alpha", None, 1),
            issue("OPS-2", "beta", Some("ana"), 2),
            issue("ARCH-100", "gamma", Some("ana"), 4),
        ];
        sort_issues_locally(&mut issues, (SortField::Key, Asc));
        assert_eq!(keys(&issues), ["ARCH-9", "ARCH-10", "ARCH-100", "OPS-2"]);
        sort_issues_locally(&mut issues, (SortField::Key, Desc));
        assert_eq!(keys(&issues), ["OPS-2", "ARCH-100", "ARCH-10", "ARCH-9"]);
        sort_issues_locally(&mut issues, (SortField::Summary, Asc));
        assert_eq!(keys(&issues), ["ARCH-9", "ARCH-10", "OPS-2", "ARCH-100"]);
        sort_issues_locally(&mut issues, (SortField::Assignee, Asc));
        assert_eq!(keys(&issues), ["ARCH-100", "OPS-2", "ARCH-10", "ARCH-9"]);
        sort_issues_locally(&mut issues, (SortField::Assignee, Desc));
        assert_eq!(keys(&issues), ["ARCH-9", "ARCH-10", "ARCH-100", "OPS-2"]);
        sort_issues_locally(&mut issues, (SortField::Updated, Desc));
        assert_eq!(keys(&issues), ["ARCH-9", "OPS-2", "ARCH-10", "ARCH-100"]);
    }

    #[test]
    fn each_view_remembers_its_own_sort_by_default() {
        use rusty_jira_domain::{RememberListSort::PerView, RememberedListSorts};
        let mut sorts = RememberedListSorts::default();
        let status = (SortField::Status, Asc);
        assert!(remember_sort(
            PerView,
            &mut sorts,
            Some("project:ARCH"),
            Some(status)
        ));
        assert_eq!(
            remembered_sort(PerView, &sorts, Some("project:ARCH"), Some(DEFAULT_SORT)),
            Some(status)
        );
        // Another view keeps its default.
        assert_eq!(
            remembered_sort(PerView, &sorts, Some("project:OPS"), Some(DEFAULT_SORT)),
            Some(DEFAULT_SORT)
        );
        assert_eq!(
            remembered_sort(PerView, &sorts, Some("saved:sv-1"), None),
            None
        );
        // Back to its own order: forgotten.
        assert!(remember_sort(
            PerView,
            &mut sorts,
            Some("project:ARCH"),
            None
        ));
        assert!(sorts.by_view.is_empty());
        // A list with no name, as a typed query, is never remembered.
        assert!(!remember_sort(PerView, &mut sorts, None, Some(status)));
        assert_eq!(remembered_sort(PerView, &sorts, None, None), None);
        assert_eq!(sorts, RememberedListSorts::default());
    }

    #[test]
    fn one_sort_can_serve_every_list() {
        use rusty_jira_domain::{RememberListSort::OneForAllLists, RememberedListSorts};
        let mut sorts = RememberedListSorts::default();
        let key = (SortField::Key, Desc);
        assert!(remember_sort(
            OneForAllLists,
            &mut sorts,
            Some("recent"),
            Some(key)
        ));
        for view in ["project:ARCH", "my_work", "saved:sv-1", "recent"] {
            assert_eq!(
                remembered_sort(OneForAllLists, &sorts, Some(view), None),
                Some(key),
                "{view}"
            );
        }
        // A typed query still opens in its own order.
        assert_eq!(remembered_sort(OneForAllLists, &sorts, None, None), None);
        assert!(sorts.by_view.is_empty());
    }

    #[test]
    fn nothing_is_remembered_when_the_setting_says_so() {
        use rusty_jira_domain::{RememberListSort::DontRemember, RememberedListSorts};
        let mut sorts = RememberedListSorts::default();
        assert!(!remember_sort(
            DontRemember,
            &mut sorts,
            Some("project:ARCH"),
            Some((SortField::Key, Asc))
        ));
        assert_eq!(sorts, RememberedListSorts::default());
        sorts.all_lists = Some((SortField::Key, Asc));
        sorts
            .by_view
            .insert("project:ARCH".into(), (SortField::Key, Asc));
        assert_eq!(
            remembered_sort(
                DontRemember,
                &sorts,
                Some("project:ARCH"),
                Some(DEFAULT_SORT)
            ),
            Some(DEFAULT_SORT)
        );
    }
}
