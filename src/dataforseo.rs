//! Optional DataForSEO Keywords Data client.
//! A second source of keyword ideas and volumes.
//! Paid and billed per request, so it never retries.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::Config;
use crate::error::{McpGoogleAdsError, Result};

/// keywords_for_keywords caps a task at 20 seeds.
/// Each seed is at most 80 characters.
/// Docs: https://docs.dataforseo.com/v3/keywords_data/google_ads/keywords_for_keywords/live/
const MAX_SEED_KEYWORDS: usize = 20;
const MAX_KEYWORD_CHARS: usize = 80;

/// Bound the language code length and alphabet.
/// It keeps an untrusted value from growing unbounded.
const MAX_LANGUAGE_CODE_CHARS: usize = 16;

/// Cap the response body read.
/// A full 20,000-idea page stays well under this.
/// Refused, not truncated, when exceeded.
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Success code, at response and task level.
/// Docs: https://docs.dataforseo.com/v3/appendix/errors
const DATAFORSEO_SUCCESS_CODE: i64 = 20000;

/// Cap how much of an error body is echoed.
const MAX_ERROR_BODY_CHARS: usize = 2000;

const ENDPOINT_PATH: &str = "/v3/keywords_data/google_ads/keywords_for_keywords/live";

/// Mapped ideas plus the billed cost.
#[derive(Debug)]
pub struct KeywordIdeas {
    pub cost: f64,
    pub ideas: Vec<Value>,
}

/// A client bound to one DataForSEO account.
/// The request timeout is fixed.
#[derive(Debug)]
pub struct DataForSeoClient {
    http: reqwest::Client,
    // comply-ignore: rust-url-as-string — kept as String like GoogleAdsClient; reqwest takes &str, avoids a url dependency
    base_url: String,
    login: String,
    password: crate::config::Secret,
}

impl DataForSeoClient {
    /// Build a client from configuration.
    /// Refuses when the source is disabled.
    /// Then no request is ever attempted.
    pub fn from_config(config: &Config) -> Result<Self> {
        let cfg = &config.dataforseo;
        if !cfg.enabled {
            return Err(McpGoogleAdsError::DataForSeo(
                "the DataForSEO volume source is disabled; set \
                 GOOGLE_ADS_DATAFORSEO_ENABLED=true and provide DATAFORSEO_LOGIN \
                 and DATAFORSEO_PASSWORD to use it"
                    .to_string(),
            ));
        }

        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .build()
            .map_err(|e| {
                McpGoogleAdsError::Config(format!("failed to build DataForSEO HTTP client: {e}"))
            })?;

        Ok(Self {
            http,
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            login: cfg.login.clone(),
            password: cfg.password.clone(),
        })
    }

    /// The base URL this client targets.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Fetch keyword ideas for the seeds.
    /// Bounds are enforced before any request.
    /// Only keywords, language and location are sent.
    pub async fn keyword_ideas(
        &self,
        seed_keywords: &[String],
        language_code: Option<&str>,
        location_code: Option<u32>,
    ) -> Result<KeywordIdeas> {
        validate_seed_keywords(seed_keywords)?;
        if let Some(code) = language_code {
            validate_language_code(code)?;
        }
        if let Some(0) = location_code {
            return Err(McpGoogleAdsError::Validation(
                "location_code must be a positive integer".to_string(),
            ));
        }

        let body = build_request_body(seed_keywords, language_code, location_code);
        let url = format!("{}{}", self.base_url, ENDPOINT_PATH);

        // comply-ignore: timeout-on-io — the request timeout is set on the reqwest client (cfg.timeout)
        let response = self
            .http
            .post(&url)
            .basic_auth(&self.login, Some(self.password.expose()))
            .json(&body)
            .send()
            .await
            .map_err(map_transport_error)?;

        let status = response.status();
        let bytes = read_bounded_body(response).await?;

        if !status.is_success() {
            return Err(McpGoogleAdsError::DataForSeo(format!(
                "DataForSEO returned HTTP {status}: {}",
                truncate_for_error(&bytes)
            )));
        }

        parse_keyword_ideas_response(&bytes)
    }
}

/// Build the POST body.
/// One task, carrying only keywords, language, location.
/// A test pins that nothing else is sent.
fn build_request_body(
    seed_keywords: &[String],
    language_code: Option<&str>,
    location_code: Option<u32>,
) -> Value {
    let mut task = serde_json::Map::new();
    task.insert("keywords".to_string(), json!(seed_keywords));
    if let Some(code) = location_code {
        task.insert("location_code".to_string(), json!(code));
    }
    if let Some(code) = language_code {
        task.insert("language_code".to_string(), json!(code));
    }
    Value::Array(vec![Value::Object(task)])
}

/// Parse a DataForSEO response body.
/// This is the one untrusted-input surface.
/// It never panics on arbitrary bytes.
/// A non-success shape becomes a clear error.
/// A valid empty list stays empty.
fn parse_keyword_ideas_response(bytes: &[u8]) -> Result<KeywordIdeas> {
    let parsed: ApiResponse = serde_json::from_slice(bytes).map_err(|e| {
        McpGoogleAdsError::DataForSeo(format!("could not parse DataForSEO response as JSON: {e}"))
    })?;

    if parsed.status_code != DATAFORSEO_SUCCESS_CODE {
        return Err(McpGoogleAdsError::DataForSeo(format!(
            "DataForSEO returned status_code {} ({})",
            parsed.status_code,
            parsed.status_message.trim()
        )));
    }

    let task = parsed.tasks.into_iter().next().ok_or_else(|| {
        McpGoogleAdsError::DataForSeo("DataForSEO response carried no task".to_string())
    })?;

    if task.status_code != DATAFORSEO_SUCCESS_CODE {
        return Err(McpGoogleAdsError::DataForSeo(format!(
            "DataForSEO task returned status_code {} ({})",
            task.status_code,
            task.status_message.trim()
        )));
    }

    let ideas = task
        .result
        .unwrap_or_default()
        .iter()
        .map(map_idea)
        .collect();

    Ok(KeywordIdeas {
        cost: parsed.cost,
        ideas,
    })
}

/// Shape one result into the output object.
/// Monthly history appears only when present.
fn map_idea(idea: &ApiResult) -> Value {
    let mut fields = serde_json::Map::new();
    fields.insert("keyword".to_string(), json!(idea.keyword));
    fields.insert(
        "avg_monthly_searches".to_string(),
        json!(idea.search_volume),
    );
    fields.insert("cpc".to_string(), json!(idea.cpc));
    fields.insert("competition".to_string(), json!(idea.competition));
    fields.insert(
        "competition_index".to_string(),
        json!(idea.competition_index),
    );
    if let Some(months) = &idea.monthly_searches {
        let rendered: Vec<Value> = months
            .iter()
            .map(|m| {
                json!({
                    "year": m.year,
                    "month": m.month,
                    "search_volume": m.search_volume,
                })
            })
            .collect();
        fields.insert("monthly_searches".to_string(), Value::Array(rendered));
    }
    Value::Object(fields)
}

fn validate_seed_keywords(seed_keywords: &[String]) -> Result<()> {
    if seed_keywords.is_empty() {
        return Err(McpGoogleAdsError::Validation(
            "at least one seed keyword is required".to_string(),
        ));
    }
    if seed_keywords.len() > MAX_SEED_KEYWORDS {
        return Err(McpGoogleAdsError::Validation(format!(
            "at most {MAX_SEED_KEYWORDS} seed keywords are allowed, got {}",
            seed_keywords.len()
        )));
    }
    for keyword in seed_keywords {
        if keyword.trim().is_empty() {
            return Err(McpGoogleAdsError::Validation(
                "seed keywords must not be empty or whitespace".to_string(),
            ));
        }
        let chars = keyword.chars().count();
        if chars > MAX_KEYWORD_CHARS {
            return Err(McpGoogleAdsError::Validation(format!(
                "seed keyword {keyword:?} is {chars} characters, over the \
                 {MAX_KEYWORD_CHARS}-character limit"
            )));
        }
    }
    Ok(())
}

fn validate_language_code(code: &str) -> Result<()> {
    let chars = code.chars().count();
    let shaped = (1..=MAX_LANGUAGE_CODE_CHARS).contains(&chars)
        && code
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == '-' || c == '_');
    if !shaped {
        return Err(McpGoogleAdsError::Validation(format!(
            "language_code {code:?} must be 1 to {MAX_LANGUAGE_CODE_CHARS} letters \
             (e.g. \"en\")"
        )));
    }
    Ok(())
}

/// Read a response body with a cap.
/// Chunked, so an oversized body is refused early.
async fn read_bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(map_transport_error)? {
        if buf.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(McpGoogleAdsError::DataForSeo(format!(
                "DataForSEO response exceeds the {MAX_RESPONSE_BYTES}-byte limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Map a transport failure to a clear error.
/// A timeout is named.
/// The password is never part of it.
fn map_transport_error(error: reqwest::Error) -> McpGoogleAdsError {
    if error.is_timeout() {
        McpGoogleAdsError::DataForSeo(
            "DataForSEO request timed out before a response was received".to_string(),
        )
    } else {
        McpGoogleAdsError::DataForSeo(format!("DataForSEO request failed: {error}"))
    }
}

fn truncate_for_error(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .take(MAX_ERROR_BODY_CHARS)
        .collect()
}

// Response envelope from DataForSEO; extra fields ignored.
// unknown-fields-allowed: DataForSEO Keywords Data API response
#[derive(Debug, Deserialize)]
// comply-ignore: rust-serde-deny-unknown-fields — extra fields are expected
struct ApiResponse {
    #[serde(default)]
    status_code: i64,
    #[serde(default)]
    status_message: String,
    #[serde(default)]
    cost: f64,
    #[serde(default)]
    tasks: Vec<ApiTask>,
}

// Task object from DataForSEO; extra fields ignored.
// unknown-fields-allowed: DataForSEO Keywords Data API response
#[derive(Debug, Deserialize)]
// comply-ignore: rust-serde-deny-unknown-fields — extra fields are expected
struct ApiTask {
    #[serde(default)]
    status_code: i64,
    #[serde(default)]
    status_message: String,
    #[serde(default)]
    result: Option<Vec<ApiResult>>,
}

// Result row from DataForSEO; extra fields ignored.
// unknown-fields-allowed: DataForSEO Keywords Data API response
#[derive(Debug, Deserialize)]
// comply-ignore: rust-serde-deny-unknown-fields — extra fields are expected
struct ApiResult {
    #[serde(default)]
    keyword: String,
    #[serde(default)]
    search_volume: Option<i64>,
    #[serde(default)]
    cpc: Option<f64>,
    #[serde(default)]
    competition: Option<String>,
    #[serde(default)]
    competition_index: Option<i64>,
    #[serde(default)]
    monthly_searches: Option<Vec<MonthlySearch>>,
}

// Monthly search point from DataForSEO; extra fields ignored.
// unknown-fields-allowed: DataForSEO Keywords Data API response
#[derive(Debug, Deserialize)]
// comply-ignore: rust-serde-deny-unknown-fields — extra fields are expected
struct MonthlySearch {
    #[serde(default)]
    year: Option<i64>,
    #[serde(default)]
    month: Option<i64>,
    #[serde(default)]
    search_volume: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn disabled_source_refuses_to_build_a_client() {
        let config = Config::default();
        match DataForSeoClient::from_config(&config) {
            Ok(_) => panic!("a disabled source must not build a client"),
            Err(e) => assert!(
                e.to_string().contains("GOOGLE_ADS_DATAFORSEO_ENABLED"),
                "the error must name the enable flag, got: {e}"
            ),
        }
    }

    #[test]
    fn request_body_carries_only_keywords_language_and_location() {
        let body = build_request_body(
            &["phone".to_string(), "cellphone".to_string()],
            Some("en"),
            Some(2840),
        );
        let tasks = body.as_array().expect("body is an array");
        assert_eq!(tasks.len(), 1, "exactly one task per live call");
        let task = tasks[0].as_object().expect("task is an object");

        let keys: Vec<&str> = task.keys().map(String::as_str).collect();
        for key in &keys {
            assert!(
                matches!(*key, "keywords" | "language_code" | "location_code"),
                "unexpected field sent to DataForSEO: {key}"
            );
        }
        assert_eq!(task["keywords"], json!(["phone", "cellphone"]));
        assert_eq!(task["language_code"], json!("en"));
        assert_eq!(task["location_code"], json!(2840));
    }

    #[test]
    fn request_body_omits_absent_location_and_language() {
        let body = build_request_body(&["phone".to_string()], None, None);
        let task = body[0].as_object().expect("task is an object");
        assert!(task.contains_key("keywords"));
        assert!(!task.contains_key("language_code"));
        assert!(!task.contains_key("location_code"));
    }

    #[test]
    fn empty_result_list_stays_empty() {
        let body = br#"{"status_code":20000,"status_message":"Ok.","cost":0.01,
            "tasks":[{"status_code":20000,"status_message":"Ok.","result":[]}]}"#;
        let parsed = parse_keyword_ideas_response(body).expect("valid empty result");
        assert!(parsed.ideas.is_empty());
        assert_eq!(parsed.cost, 0.01);
    }

    #[test]
    fn null_result_is_treated_as_empty() {
        let body = br#"{"status_code":20000,"cost":0.0,
            "tasks":[{"status_code":20000,"result":null}]}"#;
        let parsed = parse_keyword_ideas_response(body).expect("null result is empty");
        assert!(parsed.ideas.is_empty());
    }

    #[test]
    fn top_level_error_code_is_surfaced() {
        let body = br#"{"status_code":40000,"status_message":"Bad Request.","tasks":[]}"#;
        let err = parse_keyword_ideas_response(body).expect_err("non-20000 is an error");
        let msg = err.to_string();
        assert!(msg.contains("40000"), "got: {msg}");
        assert!(msg.contains("Bad Request"), "got: {msg}");
    }

    #[test]
    fn task_error_code_is_surfaced() {
        let body = br#"{"status_code":20000,"status_message":"Ok.","cost":0.0,
            "tasks":[{"status_code":40501,"status_message":"Invalid Field."}]}"#;
        let err = parse_keyword_ideas_response(body).expect_err("task error is an error");
        let msg = err.to_string();
        assert!(msg.contains("40501"), "got: {msg}");
        assert!(msg.contains("Invalid Field"), "got: {msg}");
    }

    #[test]
    fn unreadable_body_is_an_error_not_an_empty_list() {
        let err = parse_keyword_ideas_response(b"<html>not json</html>")
            .expect_err("garbage must not read as an empty result");
        assert!(err.to_string().contains("parse"), "got: {err}");
    }

    #[test]
    fn mapped_result_exposes_the_documented_fields() {
        let body = br#"{"status_code":20000,"cost":0.075,
            "tasks":[{"status_code":20000,"result":[
              {"keyword":"phone","search_volume":1000,"cpc":1.5,
               "competition":"LOW","competition_index":10,
               "monthly_searches":[{"year":2026,"month":1,"search_volume":900}]}
            ]}]}"#;
        let parsed = parse_keyword_ideas_response(body).expect("valid response");
        assert_eq!(parsed.ideas.len(), 1);
        let idea = &parsed.ideas[0];
        assert_eq!(idea["keyword"], json!("phone"));
        assert_eq!(idea["avg_monthly_searches"], json!(1000));
        assert_eq!(idea["cpc"], json!(1.5));
        assert_eq!(idea["competition"], json!("LOW"));
        assert_eq!(idea["competition_index"], json!(10));
        assert_eq!(idea["monthly_searches"][0]["year"], json!(2026));
    }

    #[test]
    fn missing_metrics_render_as_null() {
        let body = br#"{"status_code":20000,"cost":0.0,
            "tasks":[{"status_code":20000,"result":[{"keyword":"rare term"}]}]}"#;
        let parsed = parse_keyword_ideas_response(body).expect("valid response");
        let idea = &parsed.ideas[0];
        assert_eq!(idea["avg_monthly_searches"], Value::Null);
        assert_eq!(idea["cpc"], Value::Null);
        assert!(
            idea.get("monthly_searches").is_none(),
            "absent monthly history must not appear"
        );
    }

    #[test]
    fn zero_seed_keywords_rejected() {
        assert!(validate_seed_keywords(&[]).is_err());
    }

    #[test]
    fn too_many_seed_keywords_rejected() {
        let many: Vec<String> = (0..=MAX_SEED_KEYWORDS).map(|i| format!("kw{i}")).collect();
        let err = validate_seed_keywords(&many).expect_err("over the cap must be refused");
        assert!(err.to_string().contains("20"), "got: {err}");
    }

    #[test]
    fn overlong_keyword_rejected() {
        let long = "a".repeat(MAX_KEYWORD_CHARS + 1);
        let err = validate_seed_keywords(&[long]).expect_err("over 80 chars must be refused");
        assert!(err.to_string().contains("80"), "got: {err}");
    }

    #[test]
    fn exactly_the_maximum_is_accepted() {
        let max: Vec<String> = (0..MAX_SEED_KEYWORDS).map(|i| format!("kw{i}")).collect();
        assert!(validate_seed_keywords(&max).is_ok());
        let edge = "b".repeat(MAX_KEYWORD_CHARS);
        assert!(validate_seed_keywords(&[edge]).is_ok());
    }

    #[test]
    fn malformed_language_code_rejected() {
        for bad in ["en2", "e n", "", "123", "日本語"] {
            assert!(
                validate_language_code(bad).is_err(),
                "language_code {bad:?} must be rejected"
            );
        }
        for good in ["en", "pt-BR", "zh_TW"] {
            assert!(
                validate_language_code(good).is_ok(),
                "language_code {good:?} must be accepted"
            );
        }
    }

    proptest! {
        /// The parser never panics on arbitrary bytes.
        #[test]
        fn parser_never_panics_on_arbitrary_bytes(
            bytes in proptest::collection::vec(any::<u8>(), 0..4096)
        ) {
            let _ = parse_keyword_ideas_response(&bytes);
        }

        /// The parser never panics on arbitrary JSON.
        #[test]
        fn parser_never_panics_on_arbitrary_json(
            code in 0i64..60000,
            message in ".*",
            keyword in ".*",
        ) {
            let body = json!({
                "status_code": code,
                "status_message": message,
                "cost": 0.0,
                "tasks": [{"status_code": code, "result": [{"keyword": keyword}]}],
            });
            let _ = parse_keyword_ideas_response(body.to_string().as_bytes());
        }

        /// Any 1..=20 seed keywords validate.
        /// Anything outside that range does not.
        #[test]
        fn seed_keyword_bound_holds(n in 0usize..40) {
            let keywords: Vec<String> = (0..n).map(|i| format!("kw{i}")).collect();
            let result = validate_seed_keywords(&keywords);
            if (1..=MAX_SEED_KEYWORDS).contains(&n) {
                prop_assert!(result.is_ok());
            } else {
                prop_assert!(result.is_err());
            }
        }
    }
}
