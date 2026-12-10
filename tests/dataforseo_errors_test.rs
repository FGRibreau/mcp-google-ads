//! Every DataForSEO failure must surface as an error.
//! It cites the cause.
//! It never looks like an empty result.

mod common;

use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const ENDPOINT: &str = "/v3/keywords_data/google_ads/keywords_for_keywords/live";

async fn call(config: &mcp_google_ads::config::Config) -> Result<String, String> {
    mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        config,
        vec!["phone".to_string()],
        None,
        None,
    )
    .await
    .map_err(|e| e.to_string())
}

#[tokio::test]
async fn http_error_is_surfaced() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(500).set_body_string("upstream exploded"))
        .mount(&mock)
        .await;

    let err = call(&config).await.expect_err("HTTP 500 must be an error");
    assert!(err.contains("500"), "the status must be cited, got: {err}");
}

#[tokio::test]
async fn top_level_status_code_is_surfaced() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 40100,
            "status_message": "Rate limit exceeded.",
            "tasks": []
        })))
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("a non-20000 status_code must be an error");
    assert!(err.contains("40100"), "the code must be cited, got: {err}");
    assert!(
        err.contains("Rate limit"),
        "the message must be cited, got: {err}"
    );
}

#[tokio::test]
async fn task_status_code_is_surfaced() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.0,
            "tasks": [{
                "status_code": 40501,
                "status_message": "Invalid Field: 'keywords'.",
            }]
        })))
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("a failed task must be an error");
    assert!(
        err.contains("40501"),
        "the task code must be cited, got: {err}"
    );
}

#[tokio::test]
async fn unreadable_body_is_surfaced() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("an unreadable body must be an error, not an empty list");
    assert!(err.contains("parse"), "the cause must be cited, got: {err}");
    assert!(
        err.contains("billed") && err.contains("retry"),
        "an unreadable body must say the call may have been billed and not to retry blindly, got: {err}"
    );
}

#[tokio::test]
async fn request_timeout_is_surfaced() {
    // One-second deadline against a three-second response.
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(1)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(3))
                .set_body_json(json!({"status_code": 20000, "tasks": []})),
        )
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("exceeding the deadline must be an error");
    assert!(
        err.to_lowercase().contains("timed out") || err.to_lowercase().contains("timeout"),
        "the timeout must be named, got: {err}"
    );
    assert!(
        err.contains("billed") && err.contains("retry"),
        "a timeout must say the call may have been billed and not to retry blindly, got: {err}"
    );
}

#[tokio::test]
async fn oversized_body_is_refused_not_truncated() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    // One mebibyte past the 32 MiB cap on the response body.
    let oversized = "x".repeat(33 * 1024 * 1024);
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_string(oversized))
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("a body over the cap must be an error");
    assert!(
        err.contains("exceeds"),
        "the size limit must be named, got: {err}"
    );
    assert!(
        err.contains("billed") && err.contains("retry"),
        "an unread body must say the call may have been billed and not to retry blindly, got: {err}"
    );
}

#[tokio::test]
async fn failed_task_cites_the_reported_cost() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.0125,
            "tasks": [{"status_code": 40501, "status_message": "Invalid Field."}]
        })))
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("a failed task must be an error");
    assert!(
        err.contains("0.0125"),
        "the reported cost must be cited, got: {err}"
    );
}

#[tokio::test]
async fn failed_response_cites_the_reported_cost() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 40100,
            "status_message": "Rate limit exceeded.",
            "cost": 0.0125,
            "tasks": []
        })))
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("a non-20000 status_code must be an error");
    assert!(
        err.contains("0.0125"),
        "the reported cost must be cited, got: {err}"
    );
}

#[tokio::test]
async fn failure_without_a_cost_field_cites_no_cost() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "tasks": [{"status_code": 40501, "status_message": "Invalid Field."}]
        })))
        .mount(&mock)
        .await;

    let err = call(&config)
        .await
        .expect_err("a failed task must be an error");
    assert!(
        !err.contains("cost"),
        "no cost may be claimed when the response carried none, got: {err}"
    );
}
