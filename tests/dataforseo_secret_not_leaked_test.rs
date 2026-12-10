//! The DataForSEO password must never surface.
//! Not in Debug, not in an error, not in output.

mod common;

use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const ENDPOINT: &str = "/v3/keywords_data/google_ads/keywords_for_keywords/live";
// comply-ignore: no-hardcoded-secret — fake credential proving the password never leaks
const SECRET: &str = "sup3r-s3cr3t-dataforseo-password";

/// A config with the DataForSEO source enabled.
/// It carries the distinctive secret.
fn config_with_secret(base_url: String) -> mcp_google_ads::config::Config {
    let mut config = common::test_config();
    config.dataforseo = mcp_google_ads::config::DataForSeoConfig {
        enabled: true,
        login: "test-login".to_string(),
        password: mcp_google_ads::config::Secret::new(SECRET),
        base_url,
        timeout: Duration::from_secs(30),
    };
    config
}

#[test]
fn password_absent_from_config_debug() {
    let config = config_with_secret("https://api.dataforseo.com".to_string());
    let rendered = format!("{config:?}");
    assert!(
        !rendered.contains(SECRET),
        "the password must not appear in Debug output"
    );
    assert!(
        rendered.contains("Secret(***)"),
        "the placeholder should stand in for the secret, got: {rendered}"
    );
}

#[tokio::test]
async fn password_absent_from_error_message() {
    let mock = wiremock::MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(500).set_body_string("upstream error"))
        .mount(&mock)
        .await;

    let config = config_with_secret(mock.uri());
    let err = mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config,
        vec!["phone".to_string()],
        None,
        None,
    )
    .await
    .expect_err("HTTP 500 is an error");

    assert!(
        !err.to_string().contains(SECRET),
        "the password must not leak into an error message"
    );
}

#[tokio::test]
async fn password_absent_from_tool_output() {
    let mock = wiremock::MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.01,
            "tasks": [{
                "status_code": 20000,
                "result": [{"keyword": "phone", "search_volume": 10}]
            }]
        })))
        .mount(&mock)
        .await;

    let config = config_with_secret(mock.uri());
    let out = mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config,
        vec!["phone".to_string()],
        None,
        None,
    )
    .await
    .expect("the call succeeds");

    assert!(
        !out.contains(SECRET),
        "the password must not leak into the tool output"
    );
}
