//! Untrusted text in an error is capped.
//! That covers both `status_message` fields and an overlong keyword.
//! The start of the text is kept.

mod common;

use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const ENDPOINT: &str = "/v3/keywords_data/google_ads/keywords_for_keywords/live";

/// The echoed text is capped at 2000 characters.
/// The rest is the fixed wording around it.
const BOUND: usize = 2_500;

const ONE_MEBIBYTE: usize = 1024 * 1024;

async fn call(
    config: &mcp_google_ads::config::Config,
    seeds: Vec<String>,
) -> Result<String, String> {
    mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(config, seeds, None, None)
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn response_status_message_of_one_mebibyte_is_bounded() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 40100,
            "status_message": format!("RESPONSE-START-{}", "m".repeat(ONE_MEBIBYTE)),
            "tasks": []
        })))
        .mount(&mock)
        .await;

    let err = call(&config, vec!["phone".to_string()])
        .await
        .expect_err("a non-20000 status_code must be an error");

    assert!(
        err.chars().count() < BOUND,
        "the error must stay bounded, got {} characters",
        err.chars().count()
    );
    assert!(err.contains("40100"), "the code must be cited, got: {err}");
    assert!(
        err.contains("RESPONSE-START-"),
        "the start of the message must be kept, got: {err}"
    );
}

#[tokio::test]
async fn task_status_message_of_one_mebibyte_is_bounded() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.0,
            "tasks": [{
                "status_code": 40501,
                // Multi-byte on purpose: the cap counts characters, not bytes.
                "status_message": format!("TASK-START-{}", "é".repeat(ONE_MEBIBYTE / 2)),
            }]
        })))
        .mount(&mock)
        .await;

    let err = call(&config, vec!["phone".to_string()])
        .await
        .expect_err("a failed task must be an error");

    assert!(
        err.chars().count() < BOUND,
        "the error must stay bounded, got {} characters",
        err.chars().count()
    );
    assert!(err.contains("40501"), "the code must be cited, got: {err}");
    assert!(
        err.contains("TASK-START-"),
        "the start of the message must be kept, got: {err}"
    );
}

#[tokio::test]
async fn overlong_seed_keyword_is_not_echoed_in_full() {
    let (_mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    let keyword = format!("KEYWORD-START-{}", "k".repeat(5_000));

    let err = call(&config, vec![keyword])
        .await
        .expect_err("an overlong seed keyword must be refused");

    assert!(
        err.chars().count() < BOUND,
        "the error must stay bounded, got {} characters",
        err.chars().count()
    );
    assert!(
        err.contains("KEYWORD-START-"),
        "the start of the keyword must be kept, got: {err}"
    );
    assert!(
        err.contains("80"),
        "the limit must still be named, got: {err}"
    );
}
