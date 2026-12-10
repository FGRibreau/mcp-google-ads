//! Input bounds are enforced before any billable request.
//! Zero, too many, overlong or a zero location code.
//! All are refused client-side.

mod common;

use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const ENDPOINT: &str = "/v3/keywords_data/google_ads/keywords_for_keywords/live";

async fn expect_refused_before_http(
    seeds: Vec<String>,
    language_code: Option<String>,
    location_code: Option<u32>,
) {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_string("MUST NOT BE CALLED"))
        .expect(0)
        .mount(&mock)
        .await;

    mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config,
        seeds,
        language_code,
        location_code,
    )
    .await
    .expect_err("out-of-bounds input must be refused");

    assert_eq!(
        mock.received_requests().await.unwrap().len(),
        0,
        "nothing may be sent for out-of-bounds input"
    );
}

#[tokio::test]
async fn zero_keywords_refused() {
    expect_refused_before_http(vec![], None, None).await;
}

#[tokio::test]
async fn too_many_keywords_refused() {
    let seeds: Vec<String> = (0..21).map(|i| format!("kw{i}")).collect();
    expect_refused_before_http(seeds, None, None).await;
}

#[tokio::test]
async fn overlong_keyword_refused() {
    expect_refused_before_http(vec!["a".repeat(81)], None, None).await;
}

#[tokio::test]
async fn zero_location_code_refused() {
    expect_refused_before_http(vec!["phone".to_string()], None, Some(0)).await;
}

#[tokio::test]
async fn malformed_language_code_refused() {
    expect_refused_before_http(
        vec!["phone".to_string()],
        Some("english!".to_string()),
        None,
    )
    .await;
}

#[tokio::test]
async fn the_exact_limits_reach_the_server() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.0,
            "tasks": [{"status_code": 20000, "result": []}]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    // Exactly 20 keywords, one of them exactly 80 characters long.
    let mut seeds: Vec<String> = (0..19).map(|i| format!("kw{i}")).collect();
    seeds.push("a".repeat(80));

    mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config, seeds, None, None,
    )
    .await
    .expect("the boundary values are valid and must be accepted");

    assert_eq!(mock.received_requests().await.unwrap().len(), 1);
}
