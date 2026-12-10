//! The DataForSEO source is opt-in.
//! The default Google Ads path never contacts it.
//! Asking for it while disabled errors, sending nothing.

mod common;

use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const DFS_ENDPOINT: &str = "/v3/keywords_data/google_ads/keywords_for_keywords/live";

#[tokio::test]
async fn default_google_ads_path_never_calls_dataforseo() {
    // A DataForSEO mock that must not be touched.
    // It stands beside the real Google Ads path.
    let dfs = wiremock::MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(DFS_ENDPOINT))
        .respond_with(ResponseTemplate::new(500).set_body_string("MUST NOT BE CALLED"))
        .expect(0)
        .mount(&dfs)
        .await;

    let (google, client) = common::spawn_mock_google_ads().await;
    Mock::given(method("POST"))
        .and(path("/v25/customers/1234567890:generateKeywordIdeas"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": [] })))
        .expect(1)
        .mount(&google)
        .await;

    mcp_google_ads::tools::keyword_planner::discover_keywords(
        &client,
        "1234567890",
        vec!["phone".to_string()],
    )
    .await
    .expect("the Google Ads path should succeed");

    assert_eq!(
        dfs.received_requests().await.unwrap().len(),
        0,
        "the Keyword Planner path must never reach DataForSEO"
    );
}

#[tokio::test]
async fn disabled_dataforseo_errors_and_sends_nothing() {
    let mock = wiremock::MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(DFS_ENDPOINT))
        .respond_with(ResponseTemplate::new(500).set_body_string("MUST NOT BE CALLED"))
        .expect(0)
        .mount(&mock)
        .await;

    // Disabled, yet pointed at the mock.
    // A leaked request would be caught here.
    let mut config = common::test_config();
    config.dataforseo = mcp_google_ads::config::DataForSeoConfig {
        enabled: false,
        login: "test-login".to_string(),
        password: mcp_google_ads::config::Secret::new("test-password"),
        base_url: mock.uri(),
        timeout: Duration::from_secs(30),
    };

    let err = mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config,
        vec!["phone".to_string()],
        None,
        None,
    )
    .await
    .expect_err("a disabled source must error rather than call out");

    assert!(
        err.to_string().contains("GOOGLE_ADS_DATAFORSEO_ENABLED"),
        "the error must name the enable flag, got: {err}"
    );
    assert_eq!(
        mock.received_requests().await.unwrap().len(),
        0,
        "a disabled source must send nothing"
    );
}
