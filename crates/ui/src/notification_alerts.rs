//! Desktop alerts for notifications (#32): which new activity raises one, and what it says,
//! under the Settings › Notifications options. Kept free of GPUI so it can be tested on its
//! own; the workspace posts the alerts.

use chrono::{DateTime, Duration, TimeZone, Utc};
use rusty_jira_application::NewActivity;
use rusty_jira_domain::{
    AlertContent, NotificationKind, NotificationSettings, NotificationSource, NotificationSources,
};
use std::path::Path;

/// A desktop alert to post: `tag` is the issue key, so a later alert for the same issue
/// replaces this one and a click names the issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopAlert {
    pub tag: String,
    pub title: String,
    pub body: String,
}

/// The alerts `found` raises at `now`: none unless desktop alerts are on and not paused, and
/// one per issue whose new kinds include one ticked in Settings, naming only those kinds and
/// showing as much of the issue as `settings.alert_content` allows. An issue found only by
/// sources raises one only if one of them has alerts on (#149); "For you" always can.
pub fn desktop_alerts(
    found: &[NewActivity],
    settings: &NotificationSettings,
    sources: &NotificationSources,
    now: DateTime<Utc>,
) -> Vec<DesktopAlert> {
    if !settings.desktop_alerts_on() || settings.pause.is_paused(now) {
        return Vec::new();
    }
    found
        .iter()
        .filter(|activity| asks_for_alert(activity, sources))
        .filter_map(|activity| alert(activity, settings))
        .collect()
}

fn asks_for_alert(activity: &NewActivity, sources: &NotificationSources) -> bool {
    activity
        .sources
        .iter()
        .any(|source| *source == NotificationSource::ForYou || sources.alerts_on(source))
}

fn alert(activity: &NewActivity, settings: &NotificationSettings) -> Option<DesktopAlert> {
    let kinds: Vec<&str> = activity
        .kinds
        .iter()
        .filter(|kind| settings.alert_kinds.allows(**kind))
        .map(|kind: &NotificationKind| kind.label())
        .collect();
    if kinds.is_empty() {
        return None;
    }
    // The detail and actor describe the newest change, which may be of a kind left out.
    let whole = kinds.len() == activity.kinds.len();
    let n = &activity.notification;
    let key = n.issue_key.as_str();
    let mut body = vec![kinds.join(", ")];
    let title = match settings.alert_content {
        AlertContent::KeyOnly => key.to_owned(),
        AlertContent::KeyAndSummary | AlertContent::KeySummaryAndActor => {
            body.extend(n.detail.clone().filter(|_| whole));
            format!("{key}: {}", n.summary)
        }
    };
    if settings.alert_content == AlertContent::KeySummaryAndActor
        && whole
        && let Some(actor) = &n.actor_name
    {
        body.push(format!("by {actor}"));
    }
    Some(DesktopAlert {
        tag: key.to_owned(),
        title,
        body: body.join(" · "),
    })
}

/// When a pause "until 08:00" ends: the next 08:00 after `now`, in `now`'s time zone. Should
/// that time not exist (a clock change), it ends a day after `now`.
pub fn next_morning<Tz: TimeZone>(now: DateTime<Tz>) -> DateTime<Utc> {
    let at_eight = |day: chrono::NaiveDate| {
        day.and_hms_opt(8, 0, 0)
            .and_then(|morning| now.timezone().from_local_datetime(&morning).earliest())
    };
    let today = now.date_naive();
    let next = match at_eight(today) {
        Some(morning) if morning > now => Some(morning),
        _ => today.succ_opt().and_then(at_eight),
    };
    next.map_or_else(
        || now.with_timezone(&Utc) + Duration::days(1),
        |morning| morning.with_timezone(&Utc),
    )
}

/// Whether desktop alerts can be shown. macOS shows them only for an app run from its
/// `.app` bundle, so a bare binary (`exe`) offers none there.
pub fn desktop_alerts_available(macos: bool, exe: Option<&Path>) -> bool {
    if !macos {
        return true;
    }
    exe.is_some_and(|exe| {
        let parts: Vec<_> = exe.components().map(|c| c.as_os_str()).collect();
        parts.windows(2).any(|pair| {
            Path::new(pair[0])
                .extension()
                .is_some_and(|ext| ext == "app")
                && pair[1] == "Contents"
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use rusty_jira_domain::*;

    fn activity(kinds: &[NotificationKind]) -> NewActivity {
        NewActivity {
            notification: IssueNotification {
                issue_key: IssueKey::new("ARCH-7"),
                summary: "Outbox relay deadlock".into(),
                kinds: kinds.iter().copied().collect(),
                actor_account_id: Some(UserAccountId::new("bo")),
                actor_name: Some("Bo Ito".into()),
                detail: Some("Status: To Do → In Progress".into()),
                changed_at: Utc::now(),
                read_at: None,
                updated_since_read: false,
                sources: for_you_only(),
            },
            kinds: kinds.iter().copied().collect(),
            sources: for_you_only(),
        }
    }

    fn on(content: AlertContent) -> NotificationSettings {
        NotificationSettings {
            desktop_alerts: Some(true),
            alert_content: content,
            ..NotificationSettings::default()
        }
    }

    /// Each issue with new activity raises one alert, tagged with its key so later alerts for
    /// it replace the earlier one.
    #[test]
    fn each_issue_raises_one_alert_tagged_with_its_key() {
        let found = [activity(&[
            NotificationKind::StatusChanged,
            NotificationKind::Commented,
        ])];
        let alerts = desktop_alerts(
            &found,
            &on(AlertContent::KeyAndSummary),
            &NotificationSources::default(),
            Utc::now(),
        );
        assert_eq!(
            alerts,
            vec![DesktopAlert {
                tag: "ARCH-7".into(),
                title: "ARCH-7: Outbox relay deadlock".into(),
                body: "Commented, Status changed · Status: To Do → In Progress".into(),
            }]
        );
    }

    /// Key only shows nothing of the issue but its key and the kinds: no summary, detail or
    /// actor, as alerts can appear on a locked screen.
    #[test]
    fn key_only_shows_the_key_and_the_kinds_alone() {
        let found = [activity(&[NotificationKind::StatusChanged])];
        let alerts = desktop_alerts(
            &found,
            &on(AlertContent::KeyOnly),
            &NotificationSources::default(),
            Utc::now(),
        );
        assert_eq!(alerts[0].title, "ARCH-7");
        assert_eq!(alerts[0].body, "Status changed");
    }

    /// The fullest content adds who made the change.
    #[test]
    fn the_fullest_content_names_the_actor() {
        let found = [activity(&[NotificationKind::Assigned])];
        let alerts = desktop_alerts(
            &found,
            &on(AlertContent::KeySummaryAndActor),
            &NotificationSources::default(),
            Utc::now(),
        );
        assert_eq!(alerts[0].title, "ARCH-7: Outbox relay deadlock");
        assert_eq!(
            alerts[0].body,
            "Assigned to you · Status: To Do → In Progress · by Bo Ito"
        );
    }

    /// An alert whose activity includes an unticked kind shows no detail or actor, since they
    /// may describe that kind: unticking status changes hides the statuses too.
    #[test]
    fn an_unticked_kind_hides_the_detail() {
        let mut settings = on(AlertContent::KeySummaryAndActor);
        settings.alert_kinds.status_changed = false;
        let found = [activity(&[
            NotificationKind::StatusChanged,
            NotificationKind::Commented,
        ])];
        let alerts = desktop_alerts(
            &found,
            &settings,
            &NotificationSources::default(),
            Utc::now(),
        );
        assert_eq!(alerts[0].body, "Commented");
    }

    /// Only the kinds ticked raise an alert, and the alert names only those.
    #[test]
    fn only_the_kinds_ticked_raise_an_alert() {
        let mut settings = on(AlertContent::KeyOnly);
        settings.alert_kinds.commented = false;
        let found = [
            activity(&[NotificationKind::Commented]),
            activity(&[NotificationKind::Commented, NotificationKind::Mentioned]),
        ];
        let alerts = desktop_alerts(
            &found,
            &settings,
            &NotificationSources::default(),
            Utc::now(),
        );
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].body, "Mentioned you");
    }

    /// No alerts until they are turned on, which the user has not been asked about at first,
    /// and none while paused.
    #[test]
    fn no_alerts_until_turned_on_or_while_paused() {
        let found = [activity(&[NotificationKind::Assigned])];
        let now = Utc::now();
        assert!(
            desktop_alerts(
                &found,
                &NotificationSettings::default(),
                &NotificationSources::default(),
                now
            )
            .is_empty()
        );
        let off = NotificationSettings {
            desktop_alerts: Some(false),
            ..NotificationSettings::default()
        };
        assert!(desktop_alerts(&found, &off, &NotificationSources::default(), now).is_empty());
        let paused = NotificationSettings {
            pause: NotificationPause::UntilResumed,
            ..on(AlertContent::KeyOnly)
        };
        assert!(desktop_alerts(&found, &paused, &NotificationSources::default(), now).is_empty());
        let resumed = NotificationSettings {
            pause: NotificationPause::Until(now),
            ..paused
        };
        assert_eq!(
            desktop_alerts(&found, &resumed, &NotificationSources::default(), now).len(),
            1
        );
    }

    fn from_sources(sources: &[NotificationSource]) -> NewActivity {
        let mut found = activity(&[NotificationKind::Commented]);
        found.sources = sources.iter().cloned().collect();
        found.notification.sources = found.sources.clone();
        found
    }

    fn arch() -> NotificationSource {
        NotificationSource::Project(ProjectKey::new("ARCH"))
    }

    fn with_arch(alerts: bool) -> NotificationSources {
        let mut sources = NotificationSources::default();
        sources.enable(arch()).expect("room for a source");
        sources.set_alerts(&arch(), alerts);
        sources
    }

    /// A source is enabled with its alerts off until the user turns them on.
    #[test]
    fn a_source_with_alerts_off_raises_no_alert() {
        let found = [from_sources(&[arch()])];
        let alerts = desktop_alerts(
            &found,
            &on(AlertContent::KeyOnly),
            &with_arch(false),
            Utc::now(),
        );
        assert!(alerts.is_empty());
    }

    #[test]
    fn a_source_with_alerts_on_raises_one() {
        let found = [from_sources(&[arch()])];
        let alerts = desktop_alerts(
            &found,
            &on(AlertContent::KeyOnly),
            &with_arch(true),
            Utc::now(),
        );
        assert_eq!(alerts.len(), 1);
    }

    /// An issue that is for the user alerts as before, whatever its other sources say.
    #[test]
    fn an_issue_for_you_alerts_whatever_its_other_sources_say() {
        let found = [from_sources(&[NotificationSource::ForYou, arch()])];
        let alerts = desktop_alerts(
            &found,
            &on(AlertContent::KeyOnly),
            &with_arch(false),
            Utc::now(),
        );
        assert_eq!(alerts.len(), 1);
    }

    #[test]
    fn a_source_alert_obeys_the_global_switch() {
        let found = [from_sources(&[arch()])];
        let off = NotificationSettings {
            desktop_alerts: Some(false),
            ..NotificationSettings::default()
        };
        assert!(desktop_alerts(&found, &off, &with_arch(true), Utc::now()).is_empty());
    }

    /// "Until 08:00" pauses until the next 08:00, local time: the next day's in the evening,
    /// the same day's after midnight.
    #[test]
    fn until_eight_means_the_next_eight_oclock() {
        let sydney = FixedOffset::east_opt(10 * 3600).expect("offset");
        let evening = sydney
            .with_ymd_and_hms(2026, 12, 8, 21, 30, 0)
            .single()
            .expect("time");
        let morning = sydney
            .with_ymd_and_hms(2026, 12, 9, 8, 0, 0)
            .single()
            .expect("time");
        assert_eq!(next_morning(evening), morning.with_timezone(&Utc));
        let after_midnight = sydney
            .with_ymd_and_hms(2026, 12, 9, 0, 30, 0)
            .single()
            .expect("time");
        assert_eq!(next_morning(after_midnight), morning.with_timezone(&Utc));
        let at_eight = morning;
        let following = sydney
            .with_ymd_and_hms(2026, 12, 10, 8, 0, 0)
            .single()
            .expect("time");
        assert_eq!(next_morning(at_eight), following.with_timezone(&Utc));
    }

    /// macOS shows notifications only for an app run from its bundle; elsewhere they are
    /// always offered.
    #[test]
    fn macos_offers_alerts_only_from_an_app_bundle() {
        let bundled = Path::new("/Applications/Rusty Jira.app/Contents/MacOS/rusty-jira");
        let bare = Path::new("/Users/dev/rusty-jira/target/debug/rusty-jira");
        assert!(desktop_alerts_available(true, Some(bundled)));
        assert!(!desktop_alerts_available(true, Some(bare)));
        assert!(!desktop_alerts_available(true, None));
        assert!(desktop_alerts_available(false, Some(bare)));
    }
}
