//! Reading Favourites, Recent and the saved tabs on a live site where an issue was deleted
//! (#141): Jira refuses a whole `key in (…)` search naming a key it no longer has, so the
//! issues not cached are read with the bulk fetch, which leaves such a key out instead.

use super::*;
use wiremock::{Request, Respond};

/// Answers issue reads as Jira Cloud does for a site with the issues `ARCH-{n}` for each `n`
/// in `have`: a `key in` search naming any other key is refused with 400, and the bulk fetch
/// leaves other keys out. `unanswered` adds that many `issueErrors` to a bulk fetch.
#[derive(Clone)]
struct LikeJira {
    have: Vec<usize>,
    unanswered: usize,
}

impl LikeJira {
    fn has(&self, key: &str) -> Option<usize> {
        let n = key.strip_prefix("ARCH-")?.parse().ok()?;
        self.have.contains(&n).then_some(n)
    }
}

impl Respond for LikeJira {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let asked: Vec<String> = if request.url.path().ends_with("/bulkfetch") {
            body["issueIdsOrKeys"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        } else {
            let jql = body["jql"].as_str().unwrap_or_default();
            jql.split('"')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect()
        };
        let found: Vec<Value> = asked
            .iter()
            .filter_map(|key| self.has(key))
            .map(project_issue_json)
            .collect();
        if request.url.path().ends_with("/bulkfetch") {
            let errors: Vec<Value> = (0..self.unanswered)
                .map(|n| json!({ "id": format!("{}", 90_000 + n), "errorMessage": "Try again" }))
                .collect();
            return ResponseTemplate::new(200)
                .set_body_json(json!({ "issues": found, "issueErrors": errors }));
        }
        if found.len() < asked.len() {
            return ResponseTemplate::new(400).set_body_json(json!({
                "errorMessages": ["An issue with key 'ARCH-9' does not exist for field 'key'."]
            }));
        }
        ResponseTemplate::new(200).set_body_json(json!({ "issues": found, "isLast": true }))
    }
}

/// A live site with ARCH-1 cached, ARCH-7 on Jira only, and ARCH-9 deleted.
async fn site_with_a_deleted_issue(unanswered: usize) -> (MockServer, WorkspaceService) {
    let server = MockServer::start().await;
    mount_live_handshake(&server).await;
    let (svc, storage, _, tenant) = connect_live(&server).await;
    cache_viewed_issues(&svc, &storage, &tenant, &["ARCH-1"]).await;
    let jira = LikeJira {
        have: vec![1, 7],
        unanswered,
    };
    for endpoint in ["/rest/api/3/search/jql", "/rest/api/3/issue/bulkfetch"] {
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(jira.clone())
            .with_priority(1)
            .mount(&server)
            .await;
    }
    (server, svc)
}

fn keys(names: &[&str]) -> Vec<IssueKey> {
    names.iter().map(|name| IssueKey::new(*name)).collect()
}

#[tokio::test]
async fn a_deleted_favourite_is_named_and_the_others_are_listed() {
    let (_server, svc) = site_with_a_deleted_issue(0).await;
    let now = session(&svc).await;
    for key in ["ARCH-1", "ARCH-7", "ARCH-9"] {
        svc.set_issue_favourite(now, &IssueKey::new(key), true)
            .await
            .expect("favourite");
    }

    let listed = svc.load_favourite_issues().await.expect("listed");

    let mut found = page_keys(&listed.page);
    found.sort();
    assert_eq!(found, vec!["ARCH-1", "ARCH-7"]);
    let unavailable: Vec<(&str, FavouriteUnavailable)> = listed
        .unavailable
        .iter()
        .map(|(key, why)| (key.as_str(), *why))
        .collect();
    assert_eq!(
        unavailable,
        vec![("ARCH-9", FavouriteUnavailable::NotReturned)],
        "so Remove favourites Jira no longer has removes it"
    );
}

#[tokio::test]
async fn recent_leaves_out_only_the_deleted_issue() {
    let (_server, svc) = site_with_a_deleted_issue(0).await;

    let page = svc
        .load_issues_by_keys(&keys(&["ARCH-1", "ARCH-9", "ARCH-7"]))
        .await
        .expect("listed");

    assert_eq!(page_keys(&page), vec!["ARCH-1", "ARCH-7"]);
    assert_eq!(page.source, DataSource::Mixed);
}

#[tokio::test]
async fn a_saved_tab_whose_issue_was_deleted_is_dropped_at_start() {
    let (_server, svc) = site_with_a_deleted_issue(0).await;

    let tabs = svc
        .read_saved_tabs(&keys(&["ARCH-9", "ARCH-1", "ARCH-7"]))
        .await
        .expect("read");

    let found: Vec<&str> = tabs.found.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(found, vec!["ARCH-1", "ARCH-7"]);
    assert_eq!(tabs.dropped, keys(&["ARCH-9"]));
}

/// While Jira says it could not return some issues, a key left out may still exist: the
/// issues it did return are listed, and nothing is taken for deleted.
#[tokio::test]
async fn issues_jira_could_not_return_are_not_taken_for_deleted_ones() {
    let (_server, svc) = site_with_a_deleted_issue(1).await;
    let now = session(&svc).await;
    for key in ["ARCH-1", "ARCH-7", "ARCH-9"] {
        svc.set_issue_favourite(now, &IssueKey::new(key), true)
            .await
            .expect("favourite");
    }

    let listed = svc.load_favourite_issues().await.expect("listed");
    let mut found = page_keys(&listed.page);
    found.sort();
    assert_eq!(found, vec!["ARCH-1", "ARCH-7"]);
    assert_eq!(
        listed
            .unavailable
            .iter()
            .map(|(key, why)| (key.as_str(), *why))
            .collect::<Vec<_>>(),
        vec![("ARCH-9", FavouriteUnavailable::NotRead)]
    );

    let tabs = svc
        .read_saved_tabs(&keys(&["ARCH-9", "ARCH-1", "ARCH-7"]))
        .await
        .expect("read");
    assert_eq!(tabs.found.len(), 2);
    assert!(tabs.dropped.is_empty(), "{:?}", tabs.dropped);
}
