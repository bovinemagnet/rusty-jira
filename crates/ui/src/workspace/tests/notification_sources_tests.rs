//! Turning notifications on for saved searches and favourite projects, and checking them (#149).

use super::*;

const CAP_MESSAGE: &str =
    "At most 10 sources can notify you. Turn one off in Settings › Notifications.";
const ELSEWHERE_MESSAGE: &str =
    "Notifications can be turned on for a saved search or a favourite project.";

fn view_source(saved: &SavedView) -> NotificationSource {
    NotificationSource::SavedView(saved.id.clone())
}

fn project_source(key: &str) -> NotificationSource {
    NotificationSource::Project(ProjectKey::new(key))
}

fn enabled(demo: &mut DemoWorkspace, source: &NotificationSource) -> bool {
    demo.read(|view| view.notification_sources.is_enabled(source))
}

/// Waits until the stored sources say whether `source` is on.
fn stored_enabled(demo: &mut DemoWorkspace, source: &NotificationSource, on: bool) {
    stored_preferences_when(demo, &format!("{source:?} stored as {on}"), |prefs| {
        prefs.notification_sources.is_enabled(source) == on
    });
}

/// Draws the workspace again, so the sidebar shows what the view now holds.
fn redraw(demo: &mut DemoWorkspace) {
    demo.update_in(|_, _, cx| cx.notify());
}

/// Opens Settings at its Notifications section.
fn open_settings(demo: &mut DemoWorkspace) {
    demo.press("secondary-,");
}

#[gpui::test]
fn the_bell_on_a_saved_search_turns_its_notifications_on_and_off(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let saved = store_saved_view(&mut demo);
    redraw(&mut demo);
    let source = view_source(&saved);
    let before = demo.read(|view| view.active_view.clone());

    click(&mut demo, format!("bell-view-{}", saved.id));
    assert!(enabled(&mut demo, &source));
    stored_enabled(&mut demo, &source, true);
    assert_eq!(
        demo.read(|view| view.active_view.clone()),
        before,
        "the bell does not open the saved search"
    );

    click(&mut demo, format!("bell-view-{}", saved.id));
    assert!(!enabled(&mut demo, &source));
    stored_enabled(&mut demo, &source, false);
}

#[gpui::test]
fn the_bell_on_a_favourite_project_turns_it_on(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let source = project_source("PLAT");
    let before = demo.read(|view| view.active_view.clone());

    click(&mut demo, "bell-project-PLAT".to_owned());

    assert!(enabled(&mut demo, &source));
    stored_enabled(&mut demo, &source, true);
    assert_eq!(
        demo.read(|view| view.active_view.clone()),
        before,
        "the bell does not open the project"
    );
}

#[gpui::test]
fn an_eleventh_source_is_refused_with_a_message(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let saved = store_saved_view(&mut demo);
    demo.update(|view| {
        for n in 0..NotificationSources::MAX_ENABLED {
            let other = NotificationSource::SavedView(SavedViewId::new(format!("gone-{n}")));
            view.notification_sources
                .enable(other)
                .expect("under the cap");
        }
    });
    redraw(&mut demo);

    click(&mut demo, format!("bell-view-{}", saved.id));

    assert!(!enabled(&mut demo, &view_source(&saved)));
    assert_eq!(
        demo.read(|view| view.toast_banner.clone()).as_deref(),
        Some(CAP_MESSAGE)
    );
    let service = demo.read(|view| view.service.clone());
    let prefs = demo
        .runtime
        .block_on(service.load_preferences())
        .expect("load preferences");
    assert!(
        prefs.notification_sources.enabled.is_empty(),
        "nothing is stored when the cap refuses"
    );
}

#[gpui::test]
fn unfavouriting_a_project_turns_its_notifications_off(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let plat = project_source("PLAT");
    let arch = project_source("ARCH");
    // ARCH is starred in Jira; made the app's favourite too, unfavouriting it leaves it listed.
    demo.update_in(|view, window, cx| {
        view.set_project_favourite(ProjectKey::new("ARCH"), true, window, cx);
    });
    demo.run_until("ARCH to be the app's favourite", |view| {
        view.projects
            .iter()
            .any(|p| p.key.as_str() == "ARCH" && p.is_favourite)
    });
    demo.update_in(|view, window, cx| {
        view.set_notification_source(plat.clone(), true, window, cx);
        view.set_notification_source(arch.clone(), true, window, cx);
    });
    stored_enabled(&mut demo, &plat, true);

    demo.update_in(|view, window, cx| {
        view.set_project_favourite(ProjectKey::new("PLAT"), false, window, cx);
        view.set_project_favourite(ProjectKey::new("ARCH"), false, window, cx);
    });
    demo.run_until("PLAT to be a favourite no longer", |view| {
        view.projects
            .iter()
            .any(|p| p.key.as_str() == "PLAT" && !p.is_favourite)
            && view
                .projects
                .iter()
                .any(|p| p.key.as_str() == "ARCH" && !p.is_favourite)
    });

    assert!(!enabled(&mut demo, &plat));
    stored_enabled(&mut demo, &plat, false);
    assert!(
        enabled(&mut demo, &arch),
        "a project still starred in Jira keeps its source"
    );
}

#[gpui::test]
fn the_project_menu_turns_a_favourites_notifications_on(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);

    right_click_project(&mut demo, "PLAT");
    demo.press("down down down enter");

    let source = project_source("PLAT");
    assert!(enabled(&mut demo, &source));
    stored_enabled(&mut demo, &source, true);
}

#[gpui::test]
fn toggle_view_notifications_acts_on_the_open_saved_search(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let saved = store_saved_view(&mut demo);
    let open = saved.clone();
    demo.update_in(move |view, window, cx| view.open_saved_view(&open, window, cx));
    let source = view_source(&saved);

    demo.cx.dispatch_action(ToggleViewNotifications);
    demo.cx.run_until_parked();
    assert!(enabled(&mut demo, &source));
    stored_enabled(&mut demo, &source, true);

    demo.cx.dispatch_action(ToggleViewNotifications);
    demo.cx.run_until_parked();
    assert!(!enabled(&mut demo, &source));
}

#[gpui::test]
fn toggle_view_notifications_acts_on_the_open_favourite_project(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    demo.update_in(|view, window, cx| {
        view.select_project(ProjectKey::new("PLAT"), ProjectPreset::All, window, cx)
    });

    demo.cx.dispatch_action(ToggleViewNotifications);
    demo.cx.run_until_parked();

    assert!(enabled(&mut demo, &project_source("PLAT")));
}

#[gpui::test]
fn toggle_view_notifications_explains_itself_elsewhere(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    demo.update_in(|view, window, cx| view.select_my_work(window, cx));

    demo.cx.dispatch_action(ToggleViewNotifications);
    demo.cx.run_until_parked();

    assert_eq!(
        demo.read(|view| view.toast_banner.clone()).as_deref(),
        Some(ELSEWHERE_MESSAGE)
    );
    assert!(demo.read(|view| view.notification_sources.enabled.is_empty()));

    // INT is no favourite, so it cannot notify either.
    demo.update_in(|view, window, cx| {
        view.select_project(ProjectKey::new("INT"), ProjectPreset::All, window, cx)
    });
    demo.update(|view| view.toast_banner = None);
    demo.cx.dispatch_action(ToggleViewNotifications);
    demo.cx.run_until_parked();
    assert_eq!(
        demo.read(|view| view.toast_banner.clone()).as_deref(),
        Some(ELSEWHERE_MESSAGE)
    );
    assert!(demo.read(|view| view.notification_sources.enabled.is_empty()));
}

#[gpui::test]
fn settings_list_the_sources_and_their_alert_switch(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    open_settings(&mut demo);
    assert!(demo.cx.debug_bounds("notification-sources-none").is_some());

    let saved = store_saved_view(&mut demo);
    let source = view_source(&saved);
    demo.update_in(|view, window, cx| {
        view.set_notification_source(source.clone(), true, window, cx)
    });
    stored_enabled(&mut demo, &source, true);

    assert!(demo.cx.debug_bounds("notification-sources-none").is_none());
    assert_eq!(
        demo.read(|view| view.notification_sources_caption()),
        "SOURCES · 1 OF 10"
    );
    assert_eq!(
        demo.read(|view| view.notification_source_name(&source)),
        "Platform work"
    );
    assert!(
        demo.cx
            .debug_bounds(format!("source-row-view-{}", saved.id).leak())
            .is_some()
    );

    click(&mut demo, format!("source-alerts-view-{}", saved.id));
    assert!(demo.read(|view| view.notification_sources.alerts_on(&source)));
    stored_preferences_when(&mut demo, "the source's alerts on", |prefs| {
        prefs.notification_sources.alerts_on(&source)
    });

    click(&mut demo, format!("source-off-view-{}", saved.id));
    assert!(!enabled(&mut demo, &source));
    stored_enabled(&mut demo, &source, false);
}

#[gpui::test]
fn settings_name_a_source_no_longer_available(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let gone = NotificationSource::SavedView(SavedViewId::new("sv-gone"));
    let int = project_source("INT");

    assert_eq!(
        demo.read(|view| view.notification_source_name(&gone)),
        "sv-gone (no longer available)"
    );
    assert_eq!(
        demo.read(|view| view.notification_source_name(&int)),
        "INT (no longer available)",
        "a project that is no favourite is not searched"
    );
    assert_eq!(
        demo.read(|view| view.notification_source_name(&project_source("PLAT"))),
        "Platform"
    );
}

/// Lets the check loop run its next check, and returns the sources that check sent. The clock
/// is moved on again until a check is sent, as the loop waits for the previous check, on the
/// Tokio runtime, before it sets its next timer.
fn next_check_sources(demo: &mut DemoWorkspace) -> Vec<NotificationSource> {
    let sent = demo.read(|view| view.notification_sources_sent.len());
    let interval = demo.read(|view| view.notification_settings.check_interval());
    let deadline = std::time::Instant::now() + DemoWorkspace::WAIT_LIMIT;
    while demo.read(|view| view.notification_sources_sent.len()) == sent {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the next check"
        );
        demo.cx.executor().advance_clock(interval);
        demo.cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    demo.read(|view| view.notification_sources_sent.last().cloned())
        .unwrap_or_default()
}

/// A saved search whose JQL cannot be searched, as it cannot be read safely or holds only an
/// `ORDER BY`, is never searched, and Settings says so.
#[gpui::test]
fn settings_name_a_saved_search_that_cannot_be_searched(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let saved = store_saved_view(&mut demo);
    let source = view_source(&saved);
    let set_jql = |demo: &mut DemoWorkspace, jql: &'static str| {
        demo.update(|view| {
            for listed in view.saved_views.iter_mut().filter(|v| v.id == saved.id) {
                listed.jql = jql.to_owned();
            }
        });
    };

    set_jql(&mut demo, "summary ~ \"open");
    assert_eq!(
        demo.read(|view| view.notification_source_name(&source)),
        "Platform work (cannot be searched)"
    );
    set_jql(&mut demo, "ORDER BY created");
    assert_eq!(
        demo.read(|view| view.notification_source_name(&source)),
        "Platform work (cannot be searched)"
    );
    set_jql(&mut demo, "project = PLAT ORDER BY created");
    assert_eq!(
        demo.read(|view| view.notification_source_name(&source)),
        "Platform work"
    );
}

#[gpui::test]
fn the_check_loop_sends_the_enabled_sources(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_notifications(&mut demo);
    let saved = store_saved_view(&mut demo);
    let source = view_source(&saved);
    assert!(next_check_sources(&mut demo).is_empty());

    demo.update_in(|view, window, cx| {
        view.set_notification_source(source.clone(), true, window, cx)
    });

    assert_eq!(next_check_sources(&mut demo), vec![source]);
    let queries = demo.read(|view| view.notification_source_queries());
    assert_eq!(queries[0].filter, "project = PLAT");
}

#[gpui::test]
fn turning_a_source_off_stops_its_checks(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_notifications(&mut demo);
    let saved = store_saved_view(&mut demo);
    let source = view_source(&saved);
    demo.update_in(|view, window, cx| {
        view.set_notification_source(source.clone(), true, window, cx)
    });
    assert_eq!(next_check_sources(&mut demo), vec![source.clone()]);

    demo.update_in(|view, window, cx| {
        view.set_notification_source(source.clone(), false, window, cx)
    });

    assert!(next_check_sources(&mut demo).is_empty());
}

/// New activity a check found through PLAT alone, as the check loop would apply it.
fn activity_in_plat(demo: &mut DemoWorkspace) -> NewActivity {
    let mut found = demo_activity(demo, "ARCH-124");
    found.sources = [project_source("PLAT")].into();
    found.notification.sources = found.sources.clone();
    found
}

#[gpui::test]
fn a_source_with_alerts_on_raises_a_desktop_alert(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_notifications(&mut demo);
    set_notification_settings(&mut demo, |s| s.desktop_alerts = Some(true));
    demo.update(|view| {
        view.desktop_alerts_available = true;
        view.notification_sources
            .enable(project_source("PLAT"))
            .expect("under the cap");
        view.notification_sources
            .set_alerts(&project_source("PLAT"), true);
    });
    let found = activity_in_plat(&mut demo);

    apply_found(&mut demo, vec![found]);

    let shown = demo.cx.shown_system_notifications();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].tag.as_ref(), "ARCH-124");
}

#[gpui::test]
fn a_source_with_alerts_off_raises_none(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_notifications(&mut demo);
    set_notification_settings(&mut demo, |s| s.desktop_alerts = Some(true));
    demo.update(|view| {
        view.desktop_alerts_available = true;
        view.notification_sources
            .enable(project_source("PLAT"))
            .expect("under the cap");
    });
    let found = activity_in_plat(&mut demo);

    apply_found(&mut demo, vec![found]);

    assert!(demo.cx.shown_system_notifications().is_empty());
}

#[gpui::test]
fn a_skipped_source_is_named_in_the_panel_status(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let saved = store_saved_view(&mut demo);
    let report = CheckReport {
        activity: Vec::new(),
        result: Ok(NotificationCheck::Checked { complete: true }),
        skipped_sources: vec![view_source(&saved), project_source("PLAT")],
    };

    demo.update_in(|view, _, cx| {
        view.apply_notification_check(Ok((report, Ok(Vec::new()))), cx);
    });

    assert_eq!(
        demo.read(|view| view.notification_status.clone())
            .as_deref(),
        Some(
            "Jira could not search the saved search “Platform work”; check its JQL. \
             Jira could not search the project PLAT."
        )
    );
}

#[gpui::test]
fn a_failed_check_says_why_and_not_which_source_was_skipped(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    let saved = store_saved_view(&mut demo);
    let report = CheckReport {
        activity: Vec::new(),
        result: Err(JiraError::Unauthorized("synthetic".into())),
        skipped_sources: vec![view_source(&saved)],
    };

    demo.update_in(|view, _, cx| {
        view.apply_notification_check(Ok((report, Ok(Vec::new()))), cx);
    });

    let status = demo
        .read(|view| view.notification_status.clone())
        .expect("a status");
    assert!(status.starts_with("Checks are delayed."), "{status}");
    assert!(!status.contains("Platform work"), "{status}");
}

/// The check loop sends its sources with the view's `service_session`, and the service
/// searches them only while that is its session: on a restored live site the two agree, so
/// the sources are searched.
#[gpui::test]
fn a_restored_site_sends_its_sources_with_the_services_session(cx: &mut TestAppContext) {
    let (mut demo, _jira) = restart_with_saved_site(
        cx,
        Some(live_myself()),
        Arc::new(InMemoryCredentialStore::new()),
    );
    wait_for_live_site(&mut demo);
    let service = demo.read(|view| view.service.clone());
    let session = demo.runtime.block_on(service.connection_snapshot()).session;
    assert_eq!(demo.read(|view| view.service_session), session);
}
