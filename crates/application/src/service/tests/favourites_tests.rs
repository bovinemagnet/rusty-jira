//! Favourite issues (#3): the Favourites list, with the favourites it cannot show and why,
//! and favourites refused for a site that is no longer active.

use super::*;

/// A live workspace with ARCH-1 cached whose bulk fetches Jira answers with `answer`, and
/// ARCH-1 and ARCH-9 marked favourite, ARCH-9 marked last.
async fn favourites_with_fetch_answer(answer: ResponseTemplate) -> (MockServer, WorkspaceService) {
    let (server, svc) = keyed_list_with_fetch_answer(answer).await;
    let now = session(&svc).await;
    for key in ["ARCH-1", "ARCH-9"] {
        svc.set_issue_favourite(now, &IssueKey::new(key), true)
            .await
            .expect("favourite");
    }
    (server, svc)
}

fn unavailable(listed: &FavouriteIssues) -> Vec<(&str, FavouriteUnavailable)> {
    listed
        .unavailable
        .iter()
        .map(|(key, why)| (key.as_str(), *why))
        .collect()
}

#[tokio::test]
async fn a_favourite_jira_no_longer_returns_is_named_as_not_returned() {
    let (_server, svc) = favourites_with_fetch_answer(
        ResponseTemplate::new(200).set_body_json(json!({ "issues": [], "issueErrors": [] })),
    )
    .await;

    let listed = svc.load_favourite_issues().await.expect("listed");

    assert_eq!(page_keys(&listed.page), vec!["ARCH-1"]);
    assert_eq!(
        unavailable(&listed),
        vec![("ARCH-9", FavouriteUnavailable::NotReturned)]
    );
}

#[tokio::test]
async fn a_favourite_not_cached_when_jira_fails_is_named_as_not_read() {
    let (_server, svc) = favourites_with_fetch_answer(ResponseTemplate::new(503)).await;

    let listed = svc.load_favourite_issues().await.expect("listed");

    assert_eq!(page_keys(&listed.page), vec!["ARCH-1"]);
    assert_eq!(listed.page.source, DataSource::LocalCache);
    assert_eq!(
        unavailable(&listed),
        vec![("ARCH-9", FavouriteUnavailable::NotRead)]
    );
}

#[tokio::test]
async fn with_nothing_cached_a_failed_search_lists_every_favourite_as_not_read() {
    let (_server, svc) = favourites_with_fetch_answer(ResponseTemplate::new(503)).await;
    let now = session(&svc).await;
    // Only ARCH-9 is left, and it is not cached.
    svc.set_issue_favourite(now, &IssueKey::new("ARCH-1"), false)
        .await
        .expect("unfavourite");

    let listed = svc
        .load_favourite_issues()
        .await
        .expect("listed, not an error");

    assert!(listed.page.issues.is_empty());
    assert_eq!(
        unavailable(&listed),
        vec![("ARCH-9", FavouriteUnavailable::NotRead)]
    );
    // Recent keeps its error, as before.
    assert!(
        svc.load_issues_by_keys(&[IssueKey::new("ARCH-9")])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn offline_a_favourite_not_cached_is_named_as_not_read() {
    let (_server, svc) = favourites_with_fetch_answer(ResponseTemplate::new(200)).await;
    svc.set_offline(true).await;

    let listed = svc.load_favourite_issues().await.expect("listed");

    assert_eq!(page_keys(&listed.page), vec!["ARCH-1"]);
    assert_eq!(
        unavailable(&listed),
        vec![("ARCH-9", FavouriteUnavailable::NotRead)]
    );
}

#[tokio::test]
async fn a_rejected_sign_in_is_not_hidden_by_the_favourites() {
    for status in [401, 403] {
        let (_server, svc) = favourites_with_fetch_answer(ResponseTemplate::new(status)).await;

        let rejected = svc.load_favourite_issues().await;

        assert!(
            matches!(
                rejected,
                Err(JiraError::Unauthorized(_) | JiraError::Forbidden(_))
            ),
            "HTTP {status}: {rejected:?}"
        );
    }
}

#[tokio::test]
async fn favourites_set_for_a_site_no_longer_active_are_refused() {
    let (_server, svc) = favourites_with_fetch_answer(ResponseTemplate::new(200)).await;
    let before = Generation(session(&svc).await.0.wrapping_sub(1));

    let issue = svc
        .set_issue_favourite(before, &IssueKey::new("ARCH-5"), true)
        .await;
    let project = svc
        .toggle_project_favourite(before, &ProjectKey::new("ARCH"), true)
        .await;

    assert!(is_wrong_site(&issue), "{issue:?}");
    assert!(is_wrong_site(&project), "{project:?}");
    assert_eq!(
        svc.list_favourite_issues().await.expect("favourites"),
        vec![IssueKey::new("ARCH-9"), IssueKey::new("ARCH-1")],
        "nothing changed"
    );
}

fn sorted(mut keys: Vec<IssueKey>) -> Vec<String> {
    keys.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    keys.into_iter().map(|k| k.as_str().to_owned()).collect()
}

#[tokio::test]
async fn the_demo_starts_with_favourite_issues_and_keeps_a_removal() {
    let (svc, _, _) = demo_service().await;
    let favourites = svc.list_favourite_issues().await.expect("favourites");
    assert_eq!(sorted(favourites), ["ARCH-119", "PLAT-77"]);

    let listed = svc.load_favourite_issues().await.expect("listed");
    assert_eq!(listed.page.issues.len(), 2, "both are demo issues");
    assert!(listed.unavailable.is_empty());

    let now = session(&svc).await;
    svc.set_issue_favourite(now, &IssueKey::new("PLAT-77"), false)
        .await
        .expect("unfavourite");
    svc.seed_demo_cache().await.expect("seed again");
    assert_eq!(
        sorted(svc.list_favourite_issues().await.expect("favourites")),
        ["ARCH-119"],
        "seeding again does not undo a removal"
    );
}
