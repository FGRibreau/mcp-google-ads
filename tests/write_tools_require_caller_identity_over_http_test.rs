//! Over HTTP, a write tool runs only under the caller's identity: its Google
//! Ads access token (`X-Google-Ads-Access-Token`) and the ADK user and
//! session behind the call (`X-Adk-User-Id`, `X-Adk-Session-Id`). Without
//! them it is refused before anything reaches Google, never run under the
//! server's own credentials. Read tools keep working without them.
//!
//! A plan drafted by one caller and confirmed by another is applied under the
//! identity of the one who confirms, and the audit log records that caller's
//! ADK user and session and login customer ID, never the token.
//!
//! This drives the real `axum` + middleware + `StreamableHttpService` stack
//! `src/main.rs::run_http` builds and asserts what reaches the (mock) Google
//! Ads API.

mod common;

use mcp_google_ads::config::Config;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

/// What a tool call over HTTP came back with.
struct ToolCall {
    status: reqwest::StatusCode,
    body: String,
}

impl ToolCall {
    /// The JSON-RPC `result` of the call, whether the body is plain JSON or
    /// an SSE stream.
    fn result(&self) -> Value {
        self.body
            .lines()
            .map(|line| line.strip_prefix("data:").unwrap_or(line).trim())
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|message| message.get("result").cloned())
            .unwrap_or_else(|| panic!("no JSON-RPC result in: {}", self.body))
    }

    fn is_error(&self) -> bool {
        self.result()["isError"] == json!(true)
    }

    /// The tool's own answer: the JSON in its text content.
    fn answer(&self) -> Value {
        let text = self.result()["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text content in: {}", self.body))
            .to_string();
        serde_json::from_str(&text).unwrap_or_else(|_| json!(text))
    }
}

async fn call_tool(
    addr: std::net::SocketAddr,
    headers: &[(&str, &str)],
    tool: &str,
    arguments: Value,
) -> ToolCall {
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
                "params": {"name": tool, "arguments": arguments}
            })
            .to_string(),
        )
        .send()
        .await
        .expect("the server responds");
    let status = response.status();
    ToolCall {
        status,
        body: response.text().await.unwrap_or_default(),
    }
}

fn pause_campaign() -> Value {
    json!({"customer_id": "1234567890", "entity_type": "campaign", "entity_id": "555"})
}

async fn google_calls(mock: &MockServer) -> usize {
    mock.received_requests().await.unwrap().len()
}

// One test function on purpose: the client reads its base URL from a
// process-wide env var, which parallel tests in this binary would race on.
#[tokio::test]
async fn write_tools_require_the_callers_identity_over_http() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v25/customers/1234567890/googleAds:search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"results": [{"customer": {"id": "1234567890"}}]})),
        )
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v25/customers/1234567890/googleAds:mutate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "mutateOperationResponses": [
                {"campaignResult": {"resourceName": "customers/1234567890/campaigns/555"}}
            ]
        })))
        .mount(&mock)
        .await;
    std::env::set_var("GOOGLE_ADS_API_BASE_URL", format!("{}/v25", mock.uri()));

    let audit_log = std::env::temp_dir().join(format!(
        "mcp-google-ads-caller-identity-{}.log",
        uuid::Uuid::new_v4()
    ));
    let mut config = common::test_config();
    config.ads.login_customer_id = Some("9998887777".to_string());
    config.safety.log_file = audit_log.clone();
    let addr = spawn_test_server(config).await;

    // A write without any identity: refused, nothing reaches Google.
    let call = call_tool(addr, &[], "pause_entity", pause_campaign()).await;
    assert!(call.status.is_success(), "body: {}", call.body);
    assert!(call.is_error(), "body: {}", call.body);
    let answer = call.answer();
    assert_eq!(answer["error_code"], "CALLER_IDENTITY_REQUIRED");
    assert_eq!(
        answer["missing_headers"],
        json!([
            "X-Google-Ads-Access-Token",
            "X-Adk-User-Id",
            "X-Adk-Session-Id"
        ])
    );
    assert_eq!(google_calls(&mock).await, 0);

    // The ADK IDs without a token: still refused, the server's own
    // credentials are never used for a write.
    let call = call_tool(
        addr,
        &[
            ("X-Adk-User-Id", "user-a"),
            ("X-Adk-Session-Id", "session-a"),
        ],
        "confirm_and_apply",
        json!({"plan_id": "whatever"}),
    )
    .await;
    assert!(call.is_error(), "body: {}", call.body);
    assert_eq!(
        call.answer()["missing_headers"],
        json!(["X-Google-Ads-Access-Token"])
    );

    // A token without the ADK IDs: refused too.
    let call = call_tool(
        addr,
        &[("X-Google-Ads-Access-Token", "ya29.caller-a")],
        "pause_entity",
        pause_campaign(),
    )
    .await;
    assert!(call.is_error(), "body: {}", call.body);
    assert_eq!(
        call.answer()["missing_headers"],
        json!(["X-Adk-User-Id", "X-Adk-Session-Id"])
    );
    assert_eq!(google_calls(&mock).await, 0);

    // A read without any identity still runs, under the server's own.
    let call = call_tool(
        addr,
        &[],
        "run_gaql",
        json!({"customer_id": "1234567890", "query": "SELECT customer.id FROM customer"}),
    )
    .await;
    assert!(!call.is_error(), "body: {}", call.body);
    assert_eq!(google_calls(&mock).await, 1);

    // A malformed ADK header is refused before reaching the service.
    let call = call_tool(addr, &[("X-Adk-Session-Id", "")], "run_gaql", json!({})).await;
    assert_eq!(call.status, reqwest::StatusCode::BAD_REQUEST);

    // A drafts the plan through its manager account...
    let call = call_tool(
        addr,
        &[
            ("X-Google-Ads-Access-Token", "ya29.caller-a"),
            ("X-Google-Ads-Login-Customer-Id", "111-111-1111"),
            ("X-Adk-User-Id", "user-a"),
            ("X-Adk-Session-Id", "session-a"),
        ],
        "pause_entity",
        pause_campaign(),
    )
    .await;
    assert!(!call.is_error(), "body: {}", call.body);
    let plan_id = call.answer()["plan_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a plan_id in: {}", call.body))
        .to_string();

    // ...and B applies it, through another one.
    let call = call_tool(
        addr,
        &[
            ("X-Google-Ads-Access-Token", "ya29.caller-b"),
            ("X-Google-Ads-Login-Customer-Id", "2222222222"),
            ("X-Adk-User-Id", "user-b"),
            ("X-Adk-Session-Id", "session-b"),
        ],
        "confirm_and_apply",
        json!({"plan_id": plan_id, "dry_run": false}),
    )
    .await;
    assert!(!call.is_error(), "body: {}", call.body);

    // Google received B's identity, not A's nor the server's.
    let requests = mock.received_requests().await.unwrap();
    let mutate = requests
        .iter()
        .rev()
        .find(|r| r.url.path().ends_with("googleAds:mutate"))
        .expect("the plan was sent to googleAds:mutate");
    let header = |name: &str| mutate.headers.get(name).map(|v| v.to_str().unwrap());
    assert_eq!(header("authorization"), Some("Bearer ya29.caller-b"));
    assert_eq!(header("login-customer-id"), Some("2222222222"));

    // The audit log records B's ADK user and session and manager account,
    // and no token at all.
    let log = std::fs::read_to_string(&audit_log).expect("the apply was logged");
    std::fs::remove_file(&audit_log).ok();
    let entry: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(entry["result"], "SUCCESS");
    assert_eq!(entry["adk_user_id"], "user-b");
    assert_eq!(entry["adk_session_id"], "session-b");
    assert_eq!(entry["login_customer_id"], "2222222222");
    assert!(!log.contains("ya29"), "no token in the audit log: {log}");
}
