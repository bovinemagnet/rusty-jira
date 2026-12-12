//! The status bar's activity and connection lights (#46): what they show, when they blink, and
//! whose requests they follow.

use super::*;
use crate::workspace::status_bar::BLINK;
use gpui::Hsla;
use rusty_jira_domain::{ConnectionProblem, JiraStatus, LimitReached};

fn busy() -> JiraStatus {
    JiraStatus {
        in_flight: 1,
        max_in_flight: 6,
        ..JiraStatus::default()
    }
}

fn limited(passed: bool) -> JiraStatus {
    JiraStatus {
        limit_reached: Some(LimitReached {
            at: Utc::now(),
            reason: None,
            retry_at: None,
            passed,
        }),
        ..JiraStatus::default()
    }
}

fn take(demo: &mut DemoWorkspace, status: JiraStatus) {
    demo.update_in(|view, _, cx| view.take_jira_status(status, cx));
}

/// Lets `time` pass on the screen's clock.
fn pass(demo: &mut DemoWorkspace, time: Duration) {
    demo.cx.executor().advance_clock(time);
    demo.cx.run_until_parked();
}

/// The colour `light` is drawn in, checking that its text `label` is beside it.
fn colour(demo: &mut DemoWorkspace, light: &str, label: &str) -> Option<Hsla> {
    let labelled = format!("{light}-label-{label}");
    assert!(
        demo.cx.debug_bounds(labelled.clone().leak()).is_some(),
        "{labelled} is not drawn"
    );
    let bounds = demo
        .cx
        .debug_bounds(light.to_owned().leak())
        .expect("drawn");
    demo.cx.update(|window, _| {
        let bounds = bounds.scale(window.scale_factor());
        let quads = window.painted_quads().into_iter();
        let mut drawn = quads.filter(|quad| quad.bounds == bounds);
        drawn.find_map(|quad| quad.background.as_solid())
    })
}

fn activity(demo: &mut DemoWorkspace, label: &str) -> Option<Hsla> {
    colour(demo, "activity-light", label)
}

fn connection(demo: &mut DemoWorkspace, label: &str) -> Option<Hsla> {
    colour(demo, "connection-light", label)
}

fn open(cx: &mut TestAppContext) -> DemoWorkspace {
    let mut demo = DemoWorkspace::open(cx);
    wait_for_workspace_loaded(&mut demo);
    demo
}

#[gpui::test]
fn the_activity_light_blinks_steadily_while_requests_are_sent(cx: &mut TestAppContext) {
    let pal = Palette::dark();
    let (lit, dim) = (
        Some(Hsla::from(pal.success)),
        Some(Hsla::from(pal.border_control)),
    );
    let mut demo = open(cx);
    assert_eq!(activity(&mut demo, "Idle"), dim);
    assert!(!demo.read(|view| view.lights.blinking()));

    take(&mut demo, busy());
    assert_eq!(activity(&mut demo, "Fetching"), lit);
    // More requests, sent half way through a blink, do not start it again.
    pass(&mut demo, BLINK / 2);
    let more = JiraStatus {
        in_flight: 3,
        ..busy()
    };
    take(&mut demo, more);
    pass(&mut demo, BLINK / 2);
    assert_eq!(activity(&mut demo, "Fetching"), dim);
    pass(&mut demo, BLINK);
    assert_eq!(activity(&mut demo, "Fetching"), lit);

    // The light stays on until the blink under way ends, and then no timer is left.
    take(&mut demo, JiraStatus::default());
    assert_eq!(activity(&mut demo, "Fetching"), lit);
    pass(&mut demo, BLINK);
    assert_eq!(activity(&mut demo, "Idle"), dim);
    assert!(!demo.read(|view| view.lights.blinking()));
}

/// Changes are read as they are at the time, so a quick request may never be seen in flight.
#[gpui::test]
fn a_request_over_before_it_is_seen_still_lights_the_light(cx: &mut TestAppContext) {
    let mut demo = open(cx);
    let done = JiraStatus {
        last_request: Some(rusty_jira_domain::LastRequest {
            at: Utc::now(),
            outcome: rusty_jira_domain::RequestOutcome::Succeeded,
        }),
        ..JiraStatus::default()
    };
    take(&mut demo, done.clone());
    activity(&mut demo, "Fetching");
    pass(&mut demo, BLINK);
    activity(&mut demo, "Idle");
    take(&mut demo, done);
    activity(&mut demo, "Idle");
}

#[gpui::test]
fn limits_show_in_amber_and_red(cx: &mut TestAppContext) {
    let pal = Palette::dark();
    let dim = Some(Hsla::from(pal.border_control));
    let mut demo = open(cx);
    take(&mut demo, limited(true));
    let amber = Some(Hsla::from(pal.warning));
    assert_eq!(activity(&mut demo, "Near limit"), amber);
    assert!(
        !demo.read(|view| view.lights.blinking()),
        "steady when idle"
    );
    take(
        &mut demo,
        JiraStatus {
            in_flight: 1,
            ..limited(true)
        },
    );
    pass(&mut demo, BLINK);
    assert_eq!(activity(&mut demo, "Near limit"), dim, "blinking");

    let red = Some(Hsla::from(pal.danger));
    take(
        &mut demo,
        JiraStatus {
            in_flight: 1,
            ..limited(false)
        },
    );
    for _ in 0..2 {
        assert_eq!(activity(&mut demo, "Rate limited"), red, "never blinking");
        pass(&mut demo, BLINK);
    }
}

#[gpui::test]
fn the_connection_light_names_the_problem(cx: &mut TestAppContext) {
    let pal = Palette::dark();
    let mut demo = open(cx);
    let green = Some(Hsla::from(pal.success));
    assert_eq!(connection(&mut demo, "Connected (Demo)"), green);
    for (problem, label) in [
        (ConnectionProblem::SignInRejected, "Sign in again"),
        (ConnectionProblem::Unreachable, "Can't reach Jira"),
    ] {
        let failed = JiraStatus {
            problem: Some(problem),
            ..JiraStatus::default()
        };
        take(&mut demo, failed);
        let red = Some(Hsla::from(pal.danger));
        assert_eq!(connection(&mut demo, label), red);
    }
    // Offline was chosen, so nothing is wrong.
    demo.update_in(|view, _, cx| {
        view.connection.as_mut().expect("loaded").offline = true;
        cx.notify();
    });
    assert_eq!(
        connection(&mut demo, "Offline"),
        Some(Hsla::from(pal.warning))
    );
    // The demo is shown while the saved site is being opened.
    let off = Some(Hsla::from(pal.border_control));
    demo.update_in(|view, _, cx| {
        view.connecting_to = Some("acme".into());
        cx.notify();
    });
    assert_eq!(connection(&mut demo, "Connecting to acme…"), off);
    demo.update_in(|view, _, cx| {
        view.connecting_to = None;
        view.connection = None;
        cx.notify();
    });
    assert_eq!(connection(&mut demo, "Loading…"), off);
}

#[gpui::test]
fn hovering_over_the_activity_light_shows_its_details(cx: &mut TestAppContext) {
    let mut demo = open(cx);
    assert!(demo.cx.debug_bounds("activity-details").is_none());
    let light = demo.cx.debug_bounds("activity-light").expect("drawn");
    demo.cx
        .simulate_mouse_move(light.center(), None, gpui::Modifiers::default());
    pass(&mut demo, Duration::from_secs(2));
    assert!(demo.cx.debug_bounds("activity-details").is_some());
    assert_eq!(
        demo.read(|view| view.activity_details(Utc::now())),
        ["The demo sends no requests to Jira"]
    );
}

#[gpui::test]
fn with_animation_off_the_light_stays_lit(cx: &mut TestAppContext) {
    let lit = Some(Hsla::from(Palette::dark().success));
    let mut demo = open(cx);
    demo.press("secondary-,");
    click(&mut demo, "set-activity-animation".to_owned());
    stored_preferences_when(&mut demo, "the activity light setting", |prefs| {
        !prefs.animate_activity_light
    });
    demo.press("escape");
    take(&mut demo, busy());
    for _ in 0..3 {
        assert_eq!(activity(&mut demo, "Fetching"), lit);
        pass(&mut demo, BLINK);
    }
    take(&mut demo, JiraStatus::default());
    pass(&mut demo, BLINK);
    activity(&mut demo, "Idle");

    // It is read back with the other preferences.
    demo.update(|view| view.lights.animate = true);
    demo.update_in(|view, window, cx| view.bootstrap_load(None, window, cx));
    demo.run_until("the stored setting", |view| !view.lights.animate);
}

/// The lights follow the site in use, and forget the one left.
#[gpui::test]
fn the_lights_follow_the_site_in_use(cx: &mut TestAppContext) {
    let mut demo = open(cx);
    let rejecting = mock_live_site(
        &demo,
        LiveSite {
            listed: vec![LIVE_ISSUE],
            ..Default::default()
        },
    );
    connect_from_settings(&mut demo, &rejecting);
    demo.run_until("its requests to be counted", |view| {
        !view.lights.jira.busy() && view.lights.jira.last_request.is_some()
    });
    connection(&mut demo, "Connected");

    // The token is revoked.
    demo.runtime.block_on(async {
        rejecting.reset().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(401))
            .mount(&rejecting)
            .await;
    });
    let svc = demo.read(|view| view.service.clone());
    let left = demo.runtime.block_on(svc.jira_status()).expect("live");
    demo.runtime.spawn(async move {
        let _ = svc.list_projects_with_source().await;
    });
    demo.run_until("the rejected sign-in", |view| {
        view.lights.jira.problem == Some(ConnectionProblem::SignInRejected)
    });
    connection(&mut demo, "Sign in again");
    assert!(alert(&mut demo).is_some());

    demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
    wait_for_demo_loaded(&mut demo);
    assert!(
        left.borrow().problem.is_some(),
        "the site left still says so"
    );
    assert_eq!(
        demo.read(|view| view.lights.jira.clone()),
        JiraStatus::default()
    );
    connection(&mut demo, "Connected (Demo)");
    assert_eq!(alert(&mut demo), None, "the site left's alert goes with it");
}

fn problem(problem: ConnectionProblem) -> JiraStatus {
    JiraStatus {
        problem: Some(problem),
        ..JiraStatus::default()
    }
}

/// The alert bar's text, if it is drawn.
fn alert(demo: &mut DemoWorkspace) -> Option<String> {
    demo.cx.run_until_parked();
    let shown = demo.read(|view| view.lights.alert.as_ref().map(|a| a.message.clone()));
    assert_eq!(
        demo.cx.debug_bounds("status-alert").is_some(),
        shown.is_some(),
        "drawn as held"
    );
    shown
}

/// Each light that turns amber or red says why once, in a bar that can be closed and goes once
/// the light is back to normal.
#[gpui::test]
fn a_light_turning_amber_or_red_says_why_once(cx: &mut TestAppContext) {
    let mut demo = open(cx);
    take(&mut demo, busy());
    assert_eq!(alert(&mut demo), None);
    take(&mut demo, limited(false));
    let said = alert(&mut demo).expect("an alert");
    assert!(said.starts_with("Jira is refusing requests"), "{said}");
    click(&mut demo, "status-alert-close".to_owned());
    assert_eq!(alert(&mut demo), None);
    take(&mut demo, limited(false));
    assert_eq!(alert(&mut demo), None, "said once");
    // Easing to amber is not news, so the closed bar stays closed; red again is.
    take(&mut demo, limited(true));
    assert_eq!(alert(&mut demo), None);
    take(&mut demo, limited(false));
    assert!(alert(&mut demo).is_some());
    // A request succeeds after the 429: the bar now says amber's text.
    take(&mut demo, limited(true));
    let said = alert(&mut demo).expect("still shown");
    assert!(said.starts_with("Close to a Jira rate limit"), "{said}");

    // Back to normal, the light alerts again when it next turns.
    take(&mut demo, limited(false));
    take(&mut demo, JiraStatus::default());
    take(&mut demo, limited(false));
    assert!(alert(&mut demo).is_some());
    take(&mut demo, JiraStatus::default());
    assert_eq!(alert(&mut demo), None, "it goes once the light is normal");

    // An amber light lapses when the screen is drawn, and the bar is not drawn with it.
    take(&mut demo, limited(false));
    demo.update_in(|view, _, cx| {
        view.lights.jira = JiraStatus::default();
        cx.notify();
    });
    demo.cx.run_until_parked();
    assert!(demo.read(|view| view.lights.alert.is_some()));
    assert!(demo.cx.debug_bounds("status-alert").is_none());
    take(&mut demo, JiraStatus::default());
    assert_eq!(
        alert(&mut demo),
        None,
        "gone though the light did not change"
    );
    assert!(
        demo.cx.shown_system_notifications().is_empty(),
        "desktop alerts are off by default"
    );
}

/// A rejected sign-in offers to sign in again, which opens the connection form.
#[gpui::test]
fn a_rejected_sign_in_offers_to_sign_in_again(cx: &mut TestAppContext) {
    let mut demo = open(cx);
    take(&mut demo, problem(ConnectionProblem::Unreachable));
    assert_eq!(
        alert(&mut demo).as_deref(),
        Some("Can't reach Jira. Check your network connection.")
    );
    assert!(demo.cx.debug_bounds("status-alert-sign-in").is_none());
    // Offline, the bar is not drawn: the light is amber, not red.
    demo.update_in(|view, _, cx| {
        view.connection.as_mut().expect("loaded").offline = true;
        cx.notify();
    });
    demo.cx.run_until_parked();
    assert!(demo.cx.debug_bounds("status-alert").is_none());
    demo.update_in(|view, _, cx| {
        view.connection.as_mut().expect("loaded").offline = false;
        cx.notify();
    });
    // Jira answers at last, to reject the sign-in.
    take(&mut demo, problem(ConnectionProblem::SignInRejected));
    assert!(alert(&mut demo).is_some());
    // The rate limit easing is said quietly, so it does not replace this bar.
    let both = |passed| JiraStatus {
        problem: Some(ConnectionProblem::SignInRejected),
        ..limited(passed)
    };
    take(&mut demo, JiraStatus::default());
    take(&mut demo, limited(false));
    take(&mut demo, both(false));
    take(&mut demo, both(true));
    let said = alert(&mut demo).expect("still shown");
    assert!(said.starts_with("Jira rejected the sign-in"), "{said}");
    click(&mut demo, "status-alert-sign-in".to_owned());
    assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Settings);
    assert_eq!(alert(&mut demo), None, "answered");
}

/// With the setting on, an alert also shows on the desktop, unless notifications are paused,
/// and is withdrawn when the site is left.
#[gpui::test]
fn alerts_show_on_the_desktop_when_turned_on(cx: &mut TestAppContext) {
    let mut demo = open(cx);
    demo.press("secondary-,");
    click(&mut demo, "set-status-desktop-alerts".to_owned());
    stored_preferences_when(&mut demo, "the desktop alert setting", |prefs| {
        prefs.status_desktop_alerts
    });
    demo.press("escape");
    take(&mut demo, problem(ConnectionProblem::SignInRejected));
    let shown = demo.cx.shown_system_notifications();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].title.as_ref(), "Rusty Jira");
    assert_eq!(
        shown[0].body.as_ref(),
        "Jira rejected the sign-in. Sign in again with a new API token."
    );
    take(&mut demo, problem(ConnectionProblem::Unreachable));
    assert_eq!(demo.cx.shown_system_notifications().len(), 1, "not news");
    // Already on the demo, so it is left and opened again.
    demo.update_in(|view, window, cx| view.switch_to_demo(window, cx));
    demo.run_until("the site to be left", |view| view.lights.alert.is_none());
    wait_for_demo_loaded(&mut demo);
    assert!(
        demo.cx.delivered_system_notifications().is_empty(),
        "withdrawn"
    );

    // The setting is kept for the next site.
    take(&mut demo, limited(false));
    assert_eq!(demo.cx.shown_system_notifications().len(), 2);
    take(&mut demo, JiraStatus::default());

    demo.update(|view| {
        view.notification_settings.pause = NotificationPause::UntilResumed;
    });
    take(&mut demo, limited(false));
    assert!(alert(&mut demo).is_some());
    assert_eq!(demo.cx.shown_system_notifications().len(), 2, "paused");
    demo.update(|view| view.desktop_alerts_available = false);
    demo.update(|view| view.notification_settings.pause = NotificationPause::default());
    take(&mut demo, JiraStatus::default());
    take(&mut demo, limited(false));
    assert_eq!(demo.cx.shown_system_notifications().len(), 2, "unavailable");

    // It is read back with the other preferences.
    demo.update(|view| view.lights.desktop = false);
    demo.update_in(|view, window, cx| view.bootstrap_load(None, window, cx));
    demo.run_until("the stored setting", |view| view.lights.desktop);
}
