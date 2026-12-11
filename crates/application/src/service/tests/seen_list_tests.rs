//! Which issues are new to a list (#33): kept between sessions, for one site and account, and
//! in memory only where the cache is `Disabled`.

use super::*;

const ARCH_LIST: &str = "project:ARCH";
const MY_WORK: &str = "my_work";

/// Two issues of the demo workspace, the second created after any list was viewed.
async fn an_old_and_a_new_issue(svc: &WorkspaceService) -> [Issue; 2] {
    let mut issues = Vec::new();
    for key in ["ARCH-124", "ARCH-131"] {
        let detail = svc.load_issue_detail(&IssueKey::new(key)).await;
        issues.push(detail.expect("demo issue").issue);
    }
    issues[0].created_at = Utc::now() - chrono::Duration::days(1);
    issues[1].created_at = Utc::now() + chrono::Duration::minutes(5);
    issues.try_into().expect("two issues")
}

/// The keys of those of `issues` that are new in `list` when it is viewed.
async fn new_in(svc: &WorkspaceService, list: &str, issues: &[Issue]) -> Vec<String> {
    let seen = svc
        .view_list(session(svc).await, list, issues)
        .await
        .expect("view the list");
    let settings = rusty_jira_domain::HighlightSettings::default();
    issues
        .iter()
        .filter(|issue| {
            seen.highlight(issue, &settings, Utc::now()) == Some(rusty_jira_domain::Highlight::New)
        })
        .map(|issue| issue.key.as_str().to_owned())
        .collect()
}

#[tokio::test]
async fn a_new_issue_stays_new_after_a_reload_and_a_restart_until_it_is_opened() {
    let (svc, storage, creds) = demo_service().await;
    let [old, new] = an_old_and_a_new_issue(&svc).await;
    for list in [ARCH_LIST, MY_WORK] {
        let first = new_in(&svc, list, std::slice::from_ref(&old)).await;
        assert!(first.is_empty(), "{list}: {first:?}");
    }

    let issues = [old, new.clone()];
    for _ in 0..2 {
        assert_eq!(new_in(&svc, ARCH_LIST, &issues).await, ["ARCH-131"]);
    }
    let svc = WorkspaceService::bootstrap(storage, creds)
        .await
        .expect("restart");
    assert_eq!(new_in(&svc, ARCH_LIST, &issues).await, ["ARCH-131"]);

    svc.mark_issue_seen(session(&svc).await, new.id, new.updated_at)
        .await
        .expect("open");
    for list in [ARCH_LIST, MY_WORK] {
        assert!(new_in(&svc, list, &issues).await.is_empty(), "{list}");
    }
}

/// Whatever the list holds when it is first viewed is not new, even if Jira's clock is ahead
/// of this device's.
#[tokio::test]
async fn nothing_is_new_the_first_time_a_list_is_viewed() {
    let (svc, _, _) = demo_service().await;
    let issues = an_old_and_a_new_issue(&svc).await;
    for _ in 0..2 {
        assert!(new_in(&svc, ARCH_LIST, &issues).await.is_empty());
    }
}

#[tokio::test]
async fn marking_a_list_as_seen_leaves_other_lists_as_they_were() {
    let (svc, _, _) = demo_service().await;
    let [old, new] = an_old_and_a_new_issue(&svc).await;
    for list in [ARCH_LIST, MY_WORK] {
        new_in(&svc, list, std::slice::from_ref(&old)).await;
    }
    let issues = [old, new.clone()];
    svc.mark_list_seen(session(&svc).await, ARCH_LIST, new.created_at)
        .await
        .expect("mark as seen");
    assert!(new_in(&svc, ARCH_LIST, &issues).await.is_empty());
    assert_eq!(new_in(&svc, MY_WORK, &issues).await, ["ARCH-131"]);
}

#[tokio::test]
async fn with_the_cache_disabled_lists_are_remembered_for_the_session_only() {
    let server = MockServer::start().await;
    mount_live_handshake(&server).await;
    let (svc, storage, _, tenant) = connect_live_with(&server, CachePolicy::Disabled).await;
    let demo = demo_service().await.0;
    let [old, new] = an_old_and_a_new_issue(&demo).await;
    new_in(&svc, ARCH_LIST, std::slice::from_ref(&old)).await;
    new_in(&svc, MY_WORK, std::slice::from_ref(&old)).await;
    let issues = [old, new.clone()];
    assert_eq!(new_in(&svc, ARCH_LIST, &issues).await, ["ARCH-131"]);

    svc.mark_list_seen(session(&svc).await, ARCH_LIST, new.created_at)
        .await
        .expect("mark as seen");
    assert!(new_in(&svc, ARCH_LIST, &issues).await.is_empty());
    assert_eq!(new_in(&svc, MY_WORK, &issues).await, ["ARCH-131"]);
    svc.mark_issue_seen(session(&svc).await, new.id.clone(), new.updated_at)
        .await
        .expect("open");
    assert!(new_in(&svc, MY_WORK, &issues).await.is_empty());

    for list in [ARCH_LIST, MY_WORK] {
        let stored = storage
            .list_seen(tenant.clone(), list.into(), vec![new.id.clone()])
            .await
            .expect("stored");
        assert_eq!(stored, rusty_jira_domain::ListSeen::default(), "{list}");
    }

    // Another session starts afresh.
    svc.connect_personal_token(
        &server.uri(),
        "dev@example.com",
        SecretToken::new("test-token"),
        Some(CachePolicy::Disabled),
    )
    .await
    .expect("connect again");
    let seen = svc
        .view_list(session(&svc).await, MY_WORK, &issues)
        .await
        .expect("view");
    assert!(seen.opened.is_empty(), "{seen:?}");
}

/// A list read, or an issue opened, before the site changed says nothing about the new site.
#[tokio::test]
async fn what_was_seen_before_the_site_changed_is_not_kept_for_the_new_one() {
    let server = MockServer::start().await;
    mount_live_handshake(&server).await;
    let (svc, storage, _) = demo_service().await;
    let issues = an_old_and_a_new_issue(&svc).await;
    let before = session(&svc).await;
    let snap = svc
        .connect_personal_token(
            &server.uri(),
            "dev@example.com",
            SecretToken::new("test-token"),
            None,
        )
        .await
        .expect("connect");
    let tenant = snap.site.tenant_key();
    storage
        .upsert_issues(
            tenant.clone(),
            CachePolicy::MetadataOnly,
            vec![issues[1].clone()],
        )
        .await
        .expect("the same issue id on the new site");

    let seen = svc
        .view_list(before, ARCH_LIST, &issues)
        .await
        .expect("view");
    assert_eq!(seen, rusty_jira_domain::ListSeen::default());
    svc.mark_list_seen(before, MY_WORK, Utc::now())
        .await
        .expect("mark as seen");
    svc.mark_issue_seen(before, issues[1].id.clone(), issues[1].updated_at)
        .await
        .expect("open");
    for list in [ARCH_LIST, MY_WORK] {
        let stored = storage
            .list_seen(tenant.clone(), list.into(), vec![issues[1].id.clone()])
            .await
            .expect("stored");
        assert_eq!(stored, rusty_jira_domain::ListSeen::default(), "{list}");
    }
}

/// The demo's issues are made again at every start, so they must not look newer each time than
/// a list last seen in an earlier session.
#[tokio::test]
async fn the_demos_issues_do_not_become_new_as_time_passes() {
    let (svc, _, _) = demo_service().await;
    let page = svc
        .load_my_work((SortField::Updated, SortDirection::Desc), None)
        .await
        .expect("my work");
    assert!(!page.issues.is_empty());
    let earlier = Utc::now() - chrono::Duration::days(11);
    svc.mark_list_seen(session(&svc).await, MY_WORK, earlier)
        .await
        .expect("seen in an earlier session");
    assert_eq!(
        new_in(&svc, MY_WORK, &page.issues).await,
        Vec::<String>::new()
    );
}

/// Every kind of list asks Jira for when its issues were created, and an issue created after
/// the list was viewed is new in it.
#[tokio::test]
async fn an_issue_created_in_jira_after_a_list_was_viewed_is_new() {
    let server = MockServer::start().await;
    mount_live_handshake(&server).await;
    let (svc, _, _, _) = connect_live(&server).await;
    let sort = (SortField::Updated, SortDirection::Desc);
    let project = ProjectKey::new("ARCH");
    for when in ["first view", "later"] {
        let lists = [
            (
                ARCH_LIST,
                svc.load_project_issues_with_type(
                    &project,
                    None,
                    None,
                    AssigneeFilter::Anyone,
                    false,
                    sort,
                    None,
                )
                .await
                .expect("project"),
            ),
            (
                MY_WORK,
                svc.load_my_work(sort, None).await.expect("my work"),
            ),
            (
                "saved:1",
                svc.load_query_list("project = ARCH", Some(sort), None)
                    .await
                    .expect("saved view")
                    .page,
            ),
        ];
        for (list, page) in lists {
            let expected: &[&str] = if when == "later" { &["ARCH-900"] } else { &[] };
            assert_eq!(
                new_in(&svc, list, &page.issues).await,
                expected,
                "{when}: {list}"
            );
        }
        let mut created = live_issue_json();
        created["id"] = json!("90000");
        created["key"] = json!("ARCH-900");
        created["fields"]["created"] = json!(jira_time(Utc::now() + chrono::Duration::minutes(1)));
        Mock::given(method("POST"))
            .and(path("/rest/api/3/search/jql"))
            // Jira sends only the fields that are asked for.
            .and(wiremock::matchers::body_string_contains("\"created\""))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issues": [live_issue_json(), created],
                "isLast": true
            })))
            .with_priority(1)
            .mount(&server)
            .await;
    }
}
