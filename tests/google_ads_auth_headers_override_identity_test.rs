//! On the HTTP transport, a caller may run its requests under its own Google
//! Ads identity:
//!
//! - `X-Google-Ads-Access-Token` replaces the server's credentials: Google
//!   receives that token as the bearer;
//! - `X-Google-Ads-Login-Customer-Id` goes with it, and when it is absent no
//!   `login-customer-id` is sent at all (the configured one is not reused);
//! - `X-Google-Ads-Login-Customer-Id` alone is refused with a 400, before any
//!   call to Google.
//!
//! This drives the real `axum` + middleware + `StreamableHttpService` stack
//! `src/main.rs::run_http` builds, calls a tool over HTTP, and asserts the
//! headers of the request that reaches the (mock) Google Ads API.

mod common;

use mcp_google_ads::config::Config;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CONFIGURED_LOGIN_CUSTOMER_ID: &str = "9998887777";

async fn spawn_test_server(config: Config) -> std::net::SocketAddr {
    let service = StreamableHttpService::new(
        move || {
            mcp_google_ads::GoogleAdsMcp::new(config.clone())
                .map_err(|e| std::io::Error::other(e.to_string()))
        },
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default().with_legacy_session_mode(false),
    );
    let router =
        axum::Router::new()
            .nest_service("/mcp", service)
            .layer(axum::middleware::from_fn(
                mcp_google_ads::http_auth::extract_google_ads_auth,
            ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds an ephemeral loopback port");
    let addr = listener.local_addr().expect("listener has a local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

/// Call `run_gaql` over HTTP with the given extra headers. Returns the HTTP
/// status and the body.
async fn call_run_gaql(
    addr: std::net::SocketAddr,
    headers: &[(&str, &str)],
) -> (reqwest::StatusCode, String) {
    let mut request = reqwest::Client::new()
        .post(format!("http://{addr}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header(
            "mcp-protocol-version",
            rmcp::model::ProtocolVersion::LATEST.to_string(),
        );
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request
        .body(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "run_gaql",
                    "arguments": {
                        "customer_id": "1234567890",
                        "query": "SELECT customer.id FROM customer"
                    }
                }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("the server responds");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// `(authorization, login-customer-id)` of the last request Google received.
async fn last_google_ads_headers(mock: &MockServer) -> (String, Option<String>) {
    let requests = mock.received_requests().await.expect("recording is on");
    let last = requests.last().expect("Google Ads was called");
    let header = |name: &str| {
        last.headers
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    };
    (
        header("authorization").expect("a bearer token is always sent"),
        header("login-customer-id"),
    )
}

// One test function on purpose: the client reads its base URL from a
// process-wide env var, which parallel tests in this binary would race on.
#[tokio::test]
async fn google_ads_auth_headers_override_the_configured_identity() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v25/customers/1234567890/googleAds:search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"results": [{"customer": {"id": "1234567890"}}]})),
        )
        .mount(&mock)
        .await;
    std::env::set_var("GOOGLE_ADS_API_BASE_URL", format!("{}/v25", mock.uri()));

    let mut config = common::test_config();
    config.ads.login_customer_id = Some(CONFIGURED_LOGIN_CUSTOMER_ID.to_string());
    let addr = spawn_test_server(config).await;

    // No header: the configured identity (test bypass token + configured MCC).
    let (status, body) = call_run_gaql(addr, &[]).await;
    assert!(status.is_success(), "got {status}: {body}");
    assert!(
        !body.contains(r#""isError":true"#),
        "a successful call is not flagged as an error: {body}"
    );
    assert_eq!(
        last_google_ads_headers(&mock).await,
        (
            "Bearer test-access-token".to_string(),
            Some(CONFIGURED_LOGIN_CUSTOMER_ID.to_string())
        )
    );

    // Access token alone: the caller's token, and no login-customer-id at all.
    let (status, body) = call_run_gaql(addr, &[("X-Google-Ads-Access-Token", "ya29.caller")]).await;
    assert!(status.is_success(), "got {status}: {body}");
    assert_eq!(
        last_google_ads_headers(&mock).await,
        ("Bearer ya29.caller".to_string(), None)
    );

    // Access token and login customer ID: both from the caller.
    let (status, body) = call_run_gaql(
        addr,
        &[
            ("X-Google-Ads-Access-Token", "ya29.caller"),
            ("X-Google-Ads-Login-Customer-Id", "111-222-3333"),
        ],
    )
    .await;
    assert!(status.is_success(), "got {status}: {body}");
    assert_eq!(
        last_google_ads_headers(&mock).await,
        (
            "Bearer ya29.caller".to_string(),
            Some("1112223333".to_string())
        )
    );

    // Login customer ID alone: refused before anything reaches Google.
    let calls_before = mock.received_requests().await.unwrap().len();
    let (status, body) =
        call_run_gaql(addr, &[("X-Google-Ads-Login-Customer-Id", "1112223333")]).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "body: {body}");
    assert!(body.contains("X-Google-Ads-Access-Token"), "body: {body}");
    assert_eq!(mock.received_requests().await.unwrap().len(), calls_before);

    // An empty token is refused too, never treated as "no override".
    let (status, _) = call_run_gaql(addr, &[("X-Google-Ads-Access-Token", "")]).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(mock.received_requests().await.unwrap().len(), calls_before);
}
