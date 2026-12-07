//! The configuration a shipped build gets: the library compiled without `cfg(test)` and
//! without the `test-endpoints` feature, as `cargo build -p rusty-jira-desktop` builds it.
//!
//! The feature only takes effect in debug builds, so these tests also run in a release build
//! that has it on (`cargo test -p rusty-jira-mcp-client --release --features test-endpoints`).
//! When another crate's tests enable the feature in the same debug build, Cargo turns it on for
//! this package too, and these tests are left out: they run when this package is tested on its
//! own (`cargo test -p rusty-jira-mcp-client`).
#![cfg(any(not(feature = "test-endpoints"), not(debug_assertions)))]

use rusty_jira_domain::{JiraError, SemanticSearchPort};
use rusty_jira_mcp_client::{DEFAULT_ROVO_MCP_ENDPOINT, McpConfig, RovoMcpAdapter};

#[test]
fn a_release_config_refuses_every_endpoint_but_the_documented_one() {
    for endpoint in [
        "https://mcp.example.com/v2/mcp",
        "https://mcp.atlassian.com@evil.example/v2/mcp",
        "https://mcp.atlassian.com.evil.example/v2/mcp",
        "https://mcp.atlassian.com/v2/mcp?next=https://evil.example",
        "https://mcp.atlassian.com/v2/mcp#fragment",
        "https://mcp.atlassian.com/v1/mcp",
        "https://mcp.atlassian.com:8443/v2/mcp",
        "https://127.0.0.1:8443/v2/mcp",
    ] {
        let config = McpConfig {
            enabled: true,
            endpoint: endpoint.to_owned(),
            ..McpConfig::default()
        };
        assert!(
            matches!(config.validate(), Err(JiraError::InvalidConfiguration(_))),
            "{endpoint:?} must be refused"
        );
    }
    let documented = McpConfig {
        enabled: true,
        endpoint: DEFAULT_ROVO_MCP_ENDPOINT.to_owned(),
        ..McpConfig::default()
    };
    documented.validate().expect("the documented endpoint");
}

#[tokio::test]
async fn a_release_adapter_will_not_use_another_endpoint() {
    let adapter = RovoMcpAdapter::new(McpConfig {
        enabled: true,
        endpoint: "https://mcp.example.com/v2/mcp".to_owned(),
        ..McpConfig::default()
    });
    assert!(matches!(
        adapter.discover_tools().await,
        Err(JiraError::InvalidConfiguration(_))
    ));
    assert!(matches!(
        adapter.semantic_search("q", None).await,
        Err(JiraError::InvalidConfiguration(_))
    ));
}
