//! Black-box coverage for the enabled DataForSEO source.
//! The request carries the right auth and only allowed fields.
//! The output reuses the Keyword Planner envelope.

mod common;

use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const ENDPOINT: &str = "/v3/keywords_data/google_ads/keywords_for_keywords/live";

/// base64("test-login:test-password") — the fake credentials from the helper.
const EXPECTED_BASIC: &str = "Basic dGVzdC1sb2dpbjp0ZXN0LXBhc3N3b3Jk";

fn canned_response() -> serde_json::Value {
    json!({
        "version": "0.1.20231117",
        "status_code": 20000,
        "status_message": "Ok.",
        "cost": 0.075,
        "tasks_count": 1,
        "tasks_error": 0,
        "tasks": [{
            "id": "task-1",
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.075,
            "result_count": 2,
            "result": [
                {
                    "keyword": "phone case",
                    "location_code": 2840,
                    "language_code": "en",
                    "competition": "HIGH",
                    "competition_index": 88,
                    "search_volume": 1830,
                    "cpc": 0.42,
                    "monthly_searches": [
                        {"year": 2026, "month": 1, "search_volume": 1900}
                    ]
                },
                {
                    "keyword": "cheap phone",
                    "location_code": 2840,
                    "language_code": "en",
                    "competition": null,
                    "competition_index": null,
                    "search_volume": null,
                    "cpc": null,
                    "monthly_searches": null
                }
            ]
        }]
    })
}

#[tokio::test]
async fn enabled_source_sends_basic_auth_and_only_the_allowed_fields() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;

    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(canned_response()))
        .expect(1)
        .mount(&mock)
        .await;

    mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config,
        vec!["phone".to_string(), "cellphone".to_string()],
        Some("en".to_string()),
        Some(2840),
    )
    .await
    .expect("the stubbed call should succeed");

    let requests = mock.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "exactly one call is billed");

    let auth = requests[0]
        .headers
        .get("authorization")
        .expect("Basic auth header present")
        .to_str()
        .unwrap();
    assert_eq!(
        auth, EXPECTED_BASIC,
        "the Basic header must be login:password"
    );

    let body: serde_json::Value = requests[0].body_json().unwrap();
    assert_eq!(
        body.as_array().map(Vec::len),
        Some(1),
        "exactly one task per live call"
    );
    let task = body[0].as_object().expect("one task object");
    for key in task.keys() {
        assert!(
            matches!(key.as_str(), "keywords" | "language_code" | "location_code"),
            "no field beyond keywords/language/location may be sent, found: {key}"
        );
    }
    assert_eq!(task["keywords"], json!(["phone", "cellphone"]));
    assert_eq!(task["language_code"], json!("en"));
    assert_eq!(task["location_code"], json!(2840));
}

#[tokio::test]
async fn output_reuses_the_planner_envelope_plus_source_and_cost() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;

    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(canned_response()))
        .mount(&mock)
        .await;

    let out = mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config,
        vec!["phone".to_string()],
        None,
        None,
    )
    .await
    .expect("the stubbed call should succeed");

    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["volume_source"], "dataforseo");
    assert_eq!(parsed["cost"], json!(0.075));
    assert_eq!(parsed["total_count"], json!(2));

    let ideas = parsed["keyword_ideas"].as_array().expect("ideas array");
    assert_eq!(ideas.len(), 2);
    assert_eq!(ideas[0]["keyword"], "phone case");
    assert_eq!(ideas[0]["avg_monthly_searches"], json!(1830));
    assert_eq!(ideas[0]["cpc"], json!(0.42));
    assert_eq!(ideas[0]["competition"], "HIGH");
    assert_eq!(ideas[0]["competition_index"], json!(88));
    assert_eq!(
        ideas[0]["monthly_searches"][0]["search_volume"],
        json!(1900)
    );

    // Missing metrics are null.
    // Absent monthly history is omitted.
    assert_eq!(ideas[1]["avg_monthly_searches"], serde_json::Value::Null);
    assert!(ideas[1].get("monthly_searches").is_none());
}

#[tokio::test]
async fn ideas_are_capped_and_total_count_reports_how_many_were_available() {
    let (mock, config) = common::spawn_mock_dataforseo(Duration::from_secs(30)).await;

    let available: Vec<serde_json::Value> = (0..60)
        .map(|i| json!({"keyword": format!("idea {i}"), "search_volume": i}))
        .collect();
    Mock::given(method("POST"))
        .and(path(ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.075,
            "tasks": [{"status_code": 20000, "result": available}]
        })))
        .mount(&mock)
        .await;

    let out = mcp_google_ads::tools::keyword_planner::discover_keywords_dataforseo(
        &config,
        vec!["phone".to_string()],
        None,
        None,
    )
    .await
    .expect("the stubbed call should succeed");

    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let ideas = parsed["keyword_ideas"].as_array().expect("ideas array");
    assert_eq!(ideas.len(), 50, "the Keyword Planner cap of 50 applies");
    assert_eq!(ideas[0]["keyword"], "idea 0");
    assert_eq!(ideas[49]["keyword"], "idea 49");
    assert_eq!(parsed["total_count"], json!(60));
}
