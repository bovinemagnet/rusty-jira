//! Which site's requests the status bar is told about (#46).

use super::*;

async fn requests(status: &watch::Receiver<JiraStatus>) -> u32 {
    let status = status.borrow().clone();
    assert!(!status.busy());
    status.hour.at(Utc::now()).requests
}

#[tokio::test]
async fn the_status_is_that_of_the_site_in_use() {
    let (first, second) = (MockServer::start().await, MockServer::start().await);
    mount_live_handshake(&first).await;
    let (svc, ..) = connect_live(&first).await;
    let left = svc.jira_status().await.expect("a live site");
    let before = requests(&left).await;
    assert!(before > 0, "connecting sent some");

    // Connecting to a site that rejects the sign-in changes nothing.
    let rejected = svc
        .connect_personal_token(
            &second.uri(),
            "dev@example.com",
            SecretToken::new("wrong"),
            None,
        )
        .await;
    assert!(rejected.is_err());
    let still = svc.jira_status().await.expect("still the first site");
    assert!(still.same_channel(&left));

    mount_live_handshake(&second).await;
    svc.connect_personal_token(
        &second.uri(),
        "dev@example.com",
        SecretToken::new("token"),
        None,
    )
    .await
    .expect("connected");
    let now = svc.jira_status().await.expect("the second site");
    assert!(!now.same_channel(&left));
    let connected = requests(&now).await;
    svc.list_projects_with_source().await.expect("projects");
    assert!(requests(&now).await > connected);
    assert_eq!(requests(&left).await, before);

    svc.switch_to_demo().await.expect("the demo");
    assert!(svc.jira_status().await.is_none());
}
