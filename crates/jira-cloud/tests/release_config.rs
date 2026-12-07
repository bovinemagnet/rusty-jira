//! The configuration a shipped build gets: the library compiled without `cfg(test)` and
//! without the `test-loopback-http` feature, as `cargo build -p rusty-jira-desktop` builds it.
//!
//! The feature only takes effect in debug builds, so these tests also run in a release build
//! that has it on (`cargo test -p rusty-jira-jira-cloud --release --features
//! test-loopback-http`). When another crate's tests enable the feature in the same debug build,
//! Cargo turns it on for this package too, and these tests are left out: they run when this
//! package is tested on its own (`cargo test -p rusty-jira-jira-cloud`).
#![cfg(any(not(feature = "test-loopback-http"), not(debug_assertions)))]

use rusty_jira_domain::{JiraError, SiteId};
use rusty_jira_jira_cloud::JiraCloudConfig;

#[test]
fn a_release_config_refuses_plain_http_even_for_loopback() {
    for raw in [
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://[::1]:8080",
    ] {
        assert!(
            matches!(
                JiraCloudConfig::for_site(SiteId::new("s"), raw),
                Err(JiraError::InvalidConfiguration(_))
            ),
            "{raw:?} must be refused"
        );
    }
    assert!(
        matches!(
            JiraCloudConfig::for_oauth_cloud_id_at(
                SiteId::new("s"),
                "http://127.0.0.1:9999",
                "abc-123"
            ),
            Err(JiraError::InvalidConfiguration(_))
        ),
        "a plain-http loopback gateway must be refused"
    );
    assert!(JiraCloudConfig::for_site(SiteId::new("s"), "https://acme.atlassian.net").is_ok());
}
