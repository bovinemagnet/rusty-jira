//! Zebra stripes on the long lists (#34), checked by the colours painted.

use super::*;
use gpui::Hsla;
use rusty_jira_domain::ZebraStripes;

/// The demo workspace in a window tall enough to draw a whole release, with `stripes` stored
/// by an earlier session.
fn open_striped(cx: &mut TestAppContext, stripes: ZebraStripes) -> DemoWorkspace {
    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
        prefs.zebra_stripes = stripes;
    });
    demo.cx.simulate_resize(size(px(1440.0), px(2000.0)));
    wait_for_workspace_loaded(&mut demo);
    demo
}

/// The background painted for the element tagged `selector`, if it is drawn and has one.
fn painted(demo: &mut DemoWorkspace, selector: &str) -> Option<Hsla> {
    let selector: &'static str = selector.to_owned().leak();
    let bounds = demo.cx.debug_bounds(selector)?;
    demo.cx.update(|window, _| {
        let bounds = bounds.scale(window.scale_factor());
        window
            .painted_quads()
            .into_iter()
            .filter(|quad| quad.bounds == bounds)
            .filter_map(|quad| quad.background.as_solid())
            .find(|colour| colour.a > 0.0)
    })
}

/// Whether the element tagged `selector` has a border of `colour` on every side.
fn outlined(demo: &mut DemoWorkspace, selector: &str, colour: gpui::Rgba) -> bool {
    let selector: &'static str = selector.to_owned().leak();
    let bounds = demo.cx.debug_bounds(selector).expect("drawn");
    demo.cx.update(|window, _| {
        let bounds = bounds.scale(window.scale_factor());
        window.painted_quads().into_iter().any(|quad| {
            let widths = quad.border_widths;
            quad.bounds == bounds
                && quad.border_color == Hsla::from(colour)
                && [widths.top, widths.right, widths.bottom, widths.left]
                    .iter()
                    .all(|width| *width > gpui::ScaledPixels::default())
        })
    })
}

/// The rows tagged `selectors`, top to bottom, are all drawn, and alternate between the
/// list's background and `stripe`, starting with the first at `position`.
fn assert_striped(
    demo: &mut DemoWorkspace,
    selectors: &[String],
    position: usize,
    stripe: gpui::Rgba,
    context: &str,
) {
    assert!(selectors.len() > 1, "{context}: too few rows to alternate");
    for (at, selector) in (position..).zip(selectors) {
        let expected = if at % 2 == 1 {
            stripe
        } else {
            Palette::dark().bg_list
        };
        assert_eq!(
            painted(demo, selector),
            Some(Hsla::from(expected)),
            "{context}: {selector}, row {at}"
        );
    }
}

/// The selectors of the issue list's first rows, and whether each is selected.
fn listed_rows(demo: &mut DemoWorkspace) -> Vec<(String, bool)> {
    demo.read(|view| {
        (0..view.filtered_len().min(6))
            .filter_map(|at| Some((at, view.filtered_issue(at)?)))
            .map(|(at, issue)| {
                let selected = view.selected_index == Some(at)
                    || view.active_tab_key.as_ref() == Some(&issue.key);
                (format!("issue-row-{}", issue.key), selected)
            })
            .collect()
    })
}

/// Each of the issue list's first rows is painted as `expected` says for its position.
fn assert_issue_rows(
    demo: &mut DemoWorkspace,
    selected_colour: gpui::Rgba,
    expected: impl Fn(usize) -> gpui::Rgba,
    context: &str,
) {
    let rows = listed_rows(demo);
    assert!(rows.len() > 2, "{context}: too few rows to alternate");
    for (at, (selector, selected)) in rows.into_iter().enumerate() {
        let colour = if selected {
            selected_colour
        } else {
            expected(at)
        };
        assert_eq!(
            painted(demo, &selector),
            Some(Hsla::from(colour)),
            "{context}: {selector}, row {at}"
        );
    }
}

#[gpui::test]
fn issue_rows_alternate_by_position_and_a_selected_one_stays_selected(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let pal = Palette::dark();
    // Nothing is stored yet, so these are the default, subtle stripes.
    let subtle = |at: usize| [pal.bg_list, pal.bg_list_alt_subtle][at % 2];
    assert_issue_rows(&mut demo, pal.bg_selected, subtle, "the whole list");
    assert!(
        listed_rows(&mut demo).iter().any(|(_, selected)| *selected),
        "a row is selected"
    );

    // Filtering leaves out rows, so those left move to other positions.
    let before = listed_rows(&mut demo);
    let total = demo.read(|view| view.filtered_len());
    demo.press("secondary-f");
    type_quickly(&mut demo, "in");
    demo.cx.run_until_parked();
    assert!(
        demo.read(|view| view.filtered_len()) < total,
        "rows are left out"
    );
    assert_ne!(listed_rows(&mut demo), before);
    assert_issue_rows(&mut demo, pal.bg_selected, subtle, "the filtered list");
}

#[gpui::test]
fn issue_rows_follow_the_stored_setting_and_the_theme(cx: &mut TestAppContext) {
    let mut demo = open_striped(cx, ZebraStripes::Off);
    let pal = Palette::dark();
    assert_issue_rows(&mut demo, pal.bg_selected, |_| pal.bg_list, "off");
    drop(demo);

    let mut demo = DemoWorkspace::open_with_stored_preferences(cx, |prefs| {
        prefs.zebra_stripes = ZebraStripes::Strong;
        prefs.theme = ThemePreference::Light;
    });
    wait_for_workspace_loaded(&mut demo);
    let pal = Palette::light();
    let strong = |at: usize| [pal.bg_list, pal.bg_list_alt_strong][at % 2];
    assert_issue_rows(&mut demo, pal.bg_selected, strong, "strong, light theme");
}

#[gpui::test]
fn releases_and_their_issues_alternate(cx: &mut TestAppContext) {
    let mut demo = open_striped(cx, ZebraStripes::Strong);
    demo.update_in(|view, window, cx| view.open_releases(ProjectKey::new("ARCH"), window, cx));
    wait_for_releases(&mut demo, "ARCH");
    let pal = Palette::dark();

    // Top to bottom, whichever versions are listed and whatever order they are in.
    let mut versions: Vec<(f32, String, String)> = demo
        .read(|view| view.releases_state.versions.clone())
        .into_iter()
        .filter_map(|version| {
            let selector = format!("ver-row-{}", version.id);
            let top = demo.cx.debug_bounds(selector.clone().leak())?.top();
            Some((f32::from(top), selector, version.id))
        })
        .collect();
    versions.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert!(versions.len() > 2, "too few versions to alternate");
    let mut selected = 0;
    for (at, (_, selector, _)) in versions.iter().enumerate() {
        let colour = painted(&mut demo, selector);
        if colour == Some(Hsla::from(pal.bg_selected)) {
            selected += 1;
            continue;
        }
        let expected = [pal.bg_list, pal.bg_list_alt_strong][at % 2];
        assert_eq!(colour, Some(Hsla::from(expected)), "{selector}, row {at}");
    }
    assert_eq!(selected, 1, "one version is selected");

    // The issues of a version with some done and some not, done ones shown.
    let mut checked = false;
    for (_, _, version) in versions {
        demo.update_in(|view, _, cx| {
            view.releases_state.selected_version_id = Some(version.clone());
            view.releases_state.show_done_issues = true;
            cx.notify();
        });
        demo.cx.run_until_parked();
        let mut drawn: Vec<(f32, String)> = demo
            .read(|view| view.releases_state.project_issues.clone())
            .iter()
            .flat_map(|issue| ["open", "done"].map(|kind| format!("rel-{kind}-{}", issue.key)))
            .filter_map(|selector| {
                let top = demo.cx.debug_bounds(selector.clone().leak())?.top();
                Some((f32::from(top), selector))
            })
            .collect();
        drawn.sort_by(|a, b| a.0.total_cmp(&b.0));
        let rows: Vec<String> = drawn.into_iter().map(|(_, selector)| selector).collect();
        let kinds = ["rel-open-", "rel-done-"]
            .map(|kind| rows.iter().any(|selector| selector.starts_with(kind)));
        if kinds == [true, true] {
            assert_striped(
                &mut demo,
                &rows,
                0,
                pal.bg_list_alt_strong,
                "a release's issues",
            );
            // Each stays a card on the pane, which a stripe can be nearly the colour of.
            for row in &rows {
                assert!(outlined(&mut demo, row, pal.border_row), "{row}");
            }
            demo.update_in(|view, _, cx| {
                view.zebra_stripes = ZebraStripes::Off;
                cx.notify();
            });
            demo.cx.run_until_parked();
            for row in &rows {
                assert_eq!(painted(&mut demo, row), Some(Hsla::from(pal.bg_raised)));
                assert!(!outlined(&mut demo, row, pal.border_row), "{row}, off");
            }
            demo.update(|view| view.zebra_stripes = ZebraStripes::Strong);
            checked = true;
        }
    }
    assert!(checked, "no version has issues both done and not done");
}

#[gpui::test]
fn hierarchy_rows_alternate(cx: &mut TestAppContext) {
    let mut demo = open_striped(cx, ZebraStripes::Subtle);
    demo.update_in(|view, window, cx| {
        view.open_hierarchy(ProjectKey::new("ARCH"), None, window, cx)
    });
    wait_for_hierarchy(&mut demo, "ARCH");
    // The selection is checked elsewhere; without one, every row shows its stripe.
    demo.update_in(|view, _, cx| {
        view.hierarchy_state.selected_node_key = None;
        cx.notify();
    });
    demo.cx.run_until_parked();

    let (first_epic, children) = demo.read(|view| {
        let state = &view.hierarchy_state;
        let epic = state
            .shown_row_keys("")
            .into_iter()
            .find(|key| state.expanded_epics.contains(key))
            .expect("an open epic");
        (
            state.tree_row_index("", &epic).expect("shown"),
            state.shown_row_keys(""),
        )
    });
    let rows: Vec<String> = children
        .iter()
        .filter_map(|key| {
            ["epic", "kid", "sub"]
                .map(|kind| format!("tr-{kind}-{key}"))
                .into_iter()
                .find(|selector| demo.cx.debug_bounds(selector.clone().leak()).is_some())
        })
        .skip(first_epic)
        .take(5)
        .collect();
    assert!(
        rows.iter().filter(|row| row.starts_with("tr-kid-")).count() > 1,
        "too few children: {rows:?}"
    );
    let stripe = Palette::dark().bg_list_alt_subtle;
    assert_striped(&mut demo, &rows, first_epic, stripe, "the tree");
}

#[gpui::test]
fn content_search_results_alternate(cx: &mut TestAppContext) {
    let pal = Palette::dark();
    for mode in [ContentSearchMode::LocalFts5, ContentSearchMode::LiveJql] {
        let mut demo = open_striped(cx, ZebraStripes::Strong);
        open_content_search_in(&mut demo, mode);
        type_quickly(&mut demo, "event");
        demo.run_until("the search", |view| {
            !view.search_pending
                && match mode {
                    ContentSearchMode::LocalFts5 => view
                        .content_search_response
                        .as_ref()
                        .is_some_and(|response| response.query == "event"),
                    ContentSearchMode::LiveJql => view.live_search_jql.contains("\"event\""),
                }
        });
        demo.update(|view| view.selected_excerpt_id = None);
        let rows: Vec<String> = demo.read(|view| match mode {
            ContentSearchMode::LocalFts5 => view
                .content_search_response
                .iter()
                .flat_map(|response| &response.hits)
                .map(|hit| format!("cs-hit-{}", hit.issue_key))
                .take(3)
                .collect(),
            ContentSearchMode::LiveJql => view
                .live_search_issues
                .iter()
                .map(|issue| format!("cs-live-{}", issue.key))
                .take(3)
                .collect(),
        });
        let stripe = pal.bg_list_alt_strong;
        assert_striped(&mut demo, &rows, 0, stripe, &format!("{mode:?}"));
        if mode == ContentSearchMode::LocalFts5 {
            // An issue's excerpts belong to its row, and a selected one looks selected.
            let excerpt = rows[1].replace("cs-hit-", "cs-ex-") + "-0";
            assert_eq!(painted(&mut demo, &excerpt), Some(Hsla::from(stripe)));
            click(&mut demo, excerpt.clone());
            assert_eq!(
                painted(&mut demo, &excerpt),
                Some(Hsla::from(pal.bg_selected))
            );
        }
    }
}

/// Each choice applies at once and is kept for the next start.
#[gpui::test]
fn the_stripes_are_chosen_in_settings_and_kept(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let pal = Palette::dark();
    demo.press("secondary-,");
    assert!(rendered(&mut demo, "set-stripes-subtle-on"), "the default");
    for (choice, stripes, alternate) in [
        ("off", ZebraStripes::Off, pal.bg_list),
        ("subtle", ZebraStripes::Subtle, pal.bg_list_alt_subtle),
        ("strong", ZebraStripes::Strong, pal.bg_list_alt_strong),
    ] {
        click(&mut demo, format!("set-stripes-{choice}"));
        for other in ["off", "subtle", "strong"] {
            let state = if other == choice { "on" } else { "off" };
            let selector: &'static str = format!("set-stripes-{other}-{state}").leak();
            assert!(rendered(&mut demo, selector), "{selector} after {choice}");
        }
        let expected = |at: usize| [pal.bg_list, alternate][at % 2];
        assert_issue_rows(&mut demo, pal.bg_selected, expected, choice);
        stored_preferences_when(&mut demo, "the choice to be stored", |prefs| {
            prefs.zebra_stripes == stripes
        });
    }

    // A restart boots a new service on the same cache.
    let storage = demo.storage.clone();
    drop(demo);
    let runtime = DemoWorkspace::runtime(cx);
    let credentials = Arc::new(InMemoryCredentialStore::new());
    let mut restarted = DemoWorkspace::open_on(cx, runtime, storage, credentials, |_| {});
    wait_for_workspace_loaded(&mut restarted);
    assert_eq!(
        restarted.read(|view| view.zebra_stripes),
        ZebraStripes::Strong
    );
}
