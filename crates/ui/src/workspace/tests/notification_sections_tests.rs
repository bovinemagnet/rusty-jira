//! The notifications panel's sections, one per source (#149).

use super::*;
use crate::notification_sections::sections;
use std::collections::BTreeSet;

/// A notification for `key`, changed `minutes_ago`, from `sources`; unread unless `read`.
fn notification(
    key: &str,
    minutes_ago: i64,
    read: bool,
    sources: &[NotificationSource],
) -> IssueNotification {
    let now = Utc::now();
    IssueNotification {
        issue_key: IssueKey::new(key),
        summary: format!("Summary of {key}"),
        kinds: BTreeSet::from([NotificationKind::Commented]),
        actor_account_id: None,
        actor_name: None,
        detail: None,
        changed_at: now - chrono::Duration::minutes(minutes_ago),
        read_at: read.then_some(now),
        updated_since_read: false,
        sources: sources.iter().cloned().collect(),
    }
}

fn project_source(key: &str) -> NotificationSource {
    NotificationSource::Project(ProjectKey::new(key))
}

/// Replaces the demo's notifications with `notifications`, once the demo's own have loaded
/// so a start-up check does not overwrite them.
fn seed(demo: &mut DemoWorkspace, notifications: Vec<IssueNotification>) {
    wait_for_notifications(demo);
    demo.update_in(move |view, _, cx| {
        view.notifications = notifications;
        cx.notify();
    });
}

fn top(demo: &mut DemoWorkspace, selector: &str) -> f32 {
    let selector: &'static str = selector.to_owned().leak();
    f32::from(
        demo.cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} drawn"))
            .top(),
    )
}

fn drawn(demo: &mut DemoWorkspace, selector: &str) -> bool {
    let selector: &'static str = selector.to_owned().leak();
    demo.cx.debug_bounds(selector).is_some()
}

/// The headers' titles, as the panel shows them.
fn titles(demo: &mut DemoWorkspace) -> Vec<String> {
    demo.read(|view| {
        let shown = view.visible_notifications();
        sections(&shown)
            .iter()
            .map(|section| view.notification_section_title(section))
            .collect()
    })
}

#[gpui::test]
fn the_panel_groups_notifications_by_source(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    // Loaded first, so the load's list of saved views cannot replace the one stored here.
    wait_for_workspace_loaded(&mut demo);
    let saved = store_saved_view(&mut demo);
    let saved_source = NotificationSource::SavedView(saved.id.clone());
    let deleted = NotificationSource::SavedView(SavedViewId::new("zz-deleted"));
    seed(
        &mut demo,
        vec![
            notification("PLAT-31", 1, false, std::slice::from_ref(&saved_source)),
            notification("PLAT-30", 2, false, &[project_source("PLAT")]),
            notification("ARCH-201", 3, false, &[NotificationSource::ForYou]),
            notification(
                "PLAT-32",
                4,
                false,
                &[saved_source.clone(), project_source("PLAT")],
            ),
            notification("PLAT-33", 5, true, std::slice::from_ref(&deleted)),
            notification("ARCH-202", 6, true, &[NotificationSource::ForYou]),
        ],
    );

    demo.press("secondary-shift-n");

    let order = [
        "notifications-section-for-you".to_owned(),
        "notification-ARCH-201".to_owned(),
        "notification-ARCH-202".to_owned(),
        "notifications-section-project-PLAT".to_owned(),
        "notification-PLAT-30".to_owned(),
        "notification-PLAT-32".to_owned(),
    ];
    let tops: Vec<f32> = order.iter().map(|s| top(&mut demo, s)).collect();
    assert!(
        tops.windows(2).all(|w| w[0] < w[1]),
        "in panel order: {order:?} at {tops:?}"
    );
    let view_header = format!("notifications-section-view-{}", saved.id);
    assert!(top(&mut demo, &view_header) < top(&mut demo, "notification-PLAT-31"));
    assert!(top(&mut demo, "notification-PLAT-32") < top(&mut demo, &view_header));
    assert!(
        top(&mut demo, "notifications-section-view-zz-deleted")
            < top(&mut demo, "notification-PLAT-33")
    );

    assert_eq!(
        titles(&mut demo),
        vec![
            "For you · 1 new".to_owned(),
            "Platform · 2 new".to_owned(),
            "Platform work · 1 new".to_owned(),
            "Deleted saved search".to_owned(),
        ]
    );
}

/// Opening the panel selects its first notification, not the header above it, so Enter opens
/// the newest unread one at once.
#[gpui::test]
fn opening_the_panel_selects_the_first_notification(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    seed(
        &mut demo,
        vec![
            notification("PLAT-30", 1, false, &[project_source("PLAT")]),
            notification("ARCH-119", 2, true, &[NotificationSource::ForYou]),
            notification("ARCH-124", 3, false, &[NotificationSource::ForYou]),
        ],
    );
    demo.press("secondary-shift-n");
    assert!(drawn(&mut demo, "notifications-section-for-you"));
    assert_eq!(
        demo.read(|view| view.selected_notification().map(|(key, _)| key)),
        Some(IssueKey::new("ARCH-124"))
    );

    demo.press("enter");
    assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::None);
    assert_eq!(
        demo.read(|view| view.active_tab_key.clone()),
        Some(IssueKey::new("ARCH-124"))
    );
}

#[gpui::test]
fn enter_on_a_section_header_collapses_it(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    seed(
        &mut demo,
        vec![
            notification("ARCH-201", 1, false, &[NotificationSource::ForYou]),
            notification("PLAT-30", 2, false, &[project_source("PLAT")]),
            notification("PLAT-31", 3, false, &[project_source("PLAT")]),
        ],
    );
    demo.press("secondary-shift-n");
    assert!(drawn(&mut demo, "notification-PLAT-30"));

    // Opening selects For you's row; the project's header is next.
    demo.press("down");
    demo.press("enter");
    assert_eq!(demo.read(|view| view.overlay), ActiveOverlay::Notifications);
    assert!(drawn(&mut demo, "notifications-section-project-PLAT"));
    assert!(!drawn(&mut demo, "notification-PLAT-30"));
    assert!(!drawn(&mut demo, "notification-PLAT-31"));
    assert_eq!(
        titles(&mut demo)[1],
        "Platform · 2 new",
        "a collapsed section still counts its unread"
    );

    demo.press("enter");
    assert!(drawn(&mut demo, "notification-PLAT-30"));

    // A click toggles it as well.
    click(&mut demo, "notifications-section-for-you".to_owned());
    assert!(!drawn(&mut demo, "notification-ARCH-201"));
    click(&mut demo, "notifications-section-for-you".to_owned());
    assert!(drawn(&mut demo, "notification-ARCH-201"));
}

#[gpui::test]
fn with_only_for_you_the_panel_has_no_headers(cx: &mut TestAppContext) {
    let mut demo = DemoWorkspace::open(cx);
    seed(
        &mut demo,
        vec![
            notification("ARCH-201", 1, false, &[NotificationSource::ForYou]),
            notification("ARCH-202", 2, false, &[]),
        ],
    );
    demo.press("secondary-shift-n");

    assert!(!drawn(&mut demo, "notifications-section-for-you"));
    assert!(top(&mut demo, "notification-ARCH-201") < top(&mut demo, "notification-ARCH-202"));
    demo.press("down");
    assert_eq!(
        demo.read(|view| view.selected_notification().map(|(key, _)| key)),
        Some(IssueKey::new("ARCH-202")),
        "the second row is the second entry"
    );
}
