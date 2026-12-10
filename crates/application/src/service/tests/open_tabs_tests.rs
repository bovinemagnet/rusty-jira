//! The issue tabs kept between sessions (#55).

use super::*;

fn keys(names: &[&str]) -> Vec<IssueKey> {
    names.iter().map(|name| IssueKey::new(*name)).collect()
}

fn found_keys(tabs: &SavedTabs) -> Vec<&str> {
    tabs.found.iter().map(|issue| issue.key.as_str()).collect()
}

#[tokio::test]
async fn open_tabs_are_stored_only_for_their_own_session() {
    let (svc, _, _) = demo_service().await;
    let now = svc.connection_snapshot().await.session;
    svc.save_open_tabs(
        now,
        keys(&["ARCH-1", "ARCH-2"]),
        Some(IssueKey::new("ARCH-2")),
        keys(&["ARCH-1"]),
    )
    .await
    .expect("store the tabs");
    let stored = svc.load_preferences().await.expect("preferences");
    assert_eq!(stored.open_tab_keys, keys(&["ARCH-1", "ARCH-2"]));
    assert_eq!(stored.active_tab_key, Some(IssueKey::new("ARCH-2")));
    assert_eq!(stored.pinned_tab_keys, keys(&["ARCH-1"]));

    let mut earlier = now;
    earlier.0 = earlier.0.wrapping_sub(1);
    svc.save_open_tabs(earlier, keys(&["OPS-1"]), None, Vec::new())
        .await
        .expect("stale tabs are ignored, not an error");
    let stored = svc.load_preferences().await.expect("preferences");
    assert_eq!(stored.open_tab_keys, keys(&["ARCH-1", "ARCH-2"]));
    assert_eq!(stored.active_tab_key, Some(IssueKey::new("ARCH-2")));
    assert_eq!(stored.pinned_tab_keys, keys(&["ARCH-1"]));
}

#[tokio::test]
async fn tabs_and_a_theme_changed_together_are_both_kept() {
    let (svc, _, _) = demo_service().await;
    let now = svc.connection_snapshot().await.session;
    let theme = svc.update_preferences(|prefs| prefs.theme = ThemePreference::Light);
    let tabs = svc.save_open_tabs(
        now,
        keys(&["ARCH-1"]),
        Some(IssueKey::new("ARCH-1")),
        Vec::new(),
    );
    let (theme, tabs) = tokio::join!(theme, tabs);
    theme.expect("theme");
    tabs.expect("tabs");
    let stored = svc.load_preferences().await.expect("preferences");
    assert_eq!(stored.theme, ThemePreference::Light);
    assert_eq!(stored.open_tab_keys, keys(&["ARCH-1"]));
}

#[tokio::test]
async fn a_tab_jira_no_longer_returns_is_dropped() {
    let (_server, svc) = keyed_list_with_fetch_answer(
        ResponseTemplate::new(200).set_body_json(json!({ "issues": [], "issueErrors": [] })),
    )
    .await;

    let tabs = svc
        .read_saved_tabs(&keys(&["ARCH-9", "ARCH-1"]))
        .await
        .expect("read");

    assert_eq!(found_keys(&tabs), vec!["ARCH-1"]);
    assert_eq!(tabs.dropped, keys(&["ARCH-9"]));
}

/// A failed read cannot say which tabs are gone, nor can one where Jira could not return
/// some issues, so every tab not cached and not returned is kept, to be checked when it is
/// opened.
#[tokio::test]
async fn tabs_are_kept_when_the_read_fails() {
    for answer in [
        ResponseTemplate::new(200).set_body_json(json!({
            "issues": [],
            "issueErrors": [{ "id": "60009", "errorMessage": "Try again" }]
        })),
        ResponseTemplate::new(503),
        // An answer that does not list the issues says nothing about which are gone.
        ResponseTemplate::new(200).set_body_json(json!({})),
    ] {
        let (_server, svc) = keyed_list_with_fetch_answer(answer).await;

        let tabs = svc
            .read_saved_tabs(&keys(&["ARCH-1", "ARCH-9"]))
            .await
            .expect("read");

        assert_eq!(found_keys(&tabs), vec!["ARCH-1"]);
        assert!(tabs.dropped.is_empty(), "{:?}", tabs.dropped);
    }
}

#[tokio::test]
async fn offline_a_tab_not_cached_is_dropped() {
    let (_server, svc) = keyed_list_with_fetch_answer(ResponseTemplate::new(503)).await;
    let mut config = svc.connection_snapshot().await.site.cache_config;
    config.allow_offline_reads = true;
    svc.update_cache_config(config)
        .await
        .expect("allow offline reads");
    svc.set_offline(true).await;

    let tabs = svc
        .read_saved_tabs(&keys(&["ARCH-1", "ARCH-9"]))
        .await
        .expect("read");

    assert_eq!(found_keys(&tabs), vec!["ARCH-1"]);
    assert_eq!(tabs.dropped, keys(&["ARCH-9"]));
}
