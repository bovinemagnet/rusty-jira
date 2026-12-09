//! Saved views and typed JQL queries sorted by the issue list's headings (#4): the query's
//! ORDER BY replaced when it can be safely, checked with Jira first, and the query's own order
//! kept, with the reason, when not.

use super::*;

fn summaries(page: &IssuePage) -> Vec<String> {
    page.issues
        .iter()
        .map(|i| i.summary.to_lowercase())
        .collect()
}

#[tokio::test]
async fn a_query_with_no_sort_is_read_as_written() {
    let (svc, _, _) = demo_service().await;
    let listed = svc
        .load_query_list("project = ARCH ORDER BY key DESC", None, None)
        .await
        .expect("listed");
    assert_eq!(listed.order, QueryOrder::Own);
    let first = listed.page.issues.first().map(|i| i.key.clone());
    let by_key = svc
        .load_issues_by_jql("project = ARCH ORDER BY key DESC", None)
        .await
        .expect("by key");
    assert_eq!(first, by_key.issues.first().map(|i| i.key.clone()));
}

#[tokio::test]
async fn a_sorted_query_has_its_order_by_replaced() {
    let (svc, _, _) = demo_service().await;
    let listed = svc
        .load_query_list(
            "project = ARCH ORDER BY key DESC",
            Some((SortField::Summary, SortDirection::Asc)),
            None,
        )
        .await
        .expect("listed");
    assert_eq!(listed.order, QueryOrder::Sorted);
    let mut expected = summaries(&listed.page);
    assert!(expected.len() > 2);
    expected.sort();
    assert_eq!(summaries(&listed.page), expected);
}

#[tokio::test]
async fn a_query_that_cannot_be_read_safely_keeps_its_own_order_and_says_why() {
    let (svc, _, _) = demo_service().await;
    let listed = svc
        .load_query_list(
            "project = ARCH AND (labels = backend",
            Some((SortField::Summary, SortDirection::Asc)),
            None,
        )
        .await;
    match listed {
        Ok(listed) => match listed.order {
            QueryOrder::KeptOwn(why) => assert!(why.contains("ORDER BY"), "{why}"),
            other => panic!("expected the own order kept, got {other:?}"),
        },
        Err(e) => panic!("the query is read as written: {e:?}"),
    }
}

/// When Jira does not accept the re-sorted query, the query is read as written instead, and
/// the reason given is Jira's.
#[tokio::test]
async fn a_re_sorted_query_jira_rejects_is_read_as_written() {
    let server = MockServer::start().await;
    mount_live_handshake(&server).await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/jql/parse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "queries": [{ "errors": ["Field 'summary' does not support sorting."] }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rest/api/3/search/jql"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "issues": [], "isLast": true })),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    let (svc, _, _, _) = connect_live_with(&server, CachePolicy::default()).await;

    let listed = svc
        .load_query_list(
            "project = ARCH ORDER BY created DESC",
            Some((SortField::Summary, SortDirection::Asc)),
            None,
        )
        .await
        .expect("listed");

    match listed.order {
        QueryOrder::KeptOwn(why) => assert!(why.contains("does not support sorting"), "{why}"),
        other => panic!("expected the own order kept, got {other:?}"),
    }
    let searched: Vec<String> = server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path().ends_with("/search/jql"))
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .filter_map(|b| b["jql"].as_str().map(str::to_owned))
        .filter(|jql| jql.starts_with("project = ARCH"))
        .collect();
    assert_eq!(searched, ["project = ARCH ORDER BY created DESC"]);
}

/// A later page is read with the same re-sorted query, without checking it again.
#[tokio::test]
async fn a_later_page_of_a_sorted_query_continues_in_its_order() {
    let (svc, _, _) = demo_service().await;
    let sort = Some((SortField::Summary, SortDirection::Desc));
    let first = svc
        .load_query_list("project = ARCH", sort, None)
        .await
        .expect("first");
    assert_eq!(first.order, QueryOrder::Sorted);
    let mut all = summaries(&first.page);
    if let Some(token) = first.page.next_page_token.clone() {
        let next = svc
            .load_query_list("project = ARCH", sort, Some(token))
            .await
            .expect("next");
        assert_eq!(next.order, QueryOrder::Sorted);
        all.extend(summaries(&next.page));
    }
    let mut expected = all.clone();
    expected.sort_by(|a, b| b.cmp(a));
    assert_eq!(all, expected);
}
