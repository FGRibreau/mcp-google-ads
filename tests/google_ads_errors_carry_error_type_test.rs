//! A caller must be able to tell, without parsing messages, an expired or
//! revoked token of its own (have the user reconnect) from an account its
//! credentials cannot reach (no retry with other credentials), and both from a
//! fault of the server's own setup (nothing the user can fix). Tool error
//! responses carry it as `error_type`: `AUTHENTICATION`, `ACCESS` or `SERVER`.
//!
//! This calls a tool over the real HTTP stack, with Google (mocked) answering
//! according to the bearer token it receives.

mod common;

use mcp_google_ads::config::Config;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::json;
use wiremock::matchers::{header, method, path};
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

/// Call `run_gaql` over HTTP, optionally with a caller token, and return the
/// tool's JSON response.
async fn run_gaql(addr: std::net::SocketAddr, access_token: Option<&str>) -> serde_json::Value {
    let mut request = reqwest::Client::new()
        .post(format!("http://{addr}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header(
            "mcp-protocol-version",
            rmcp::model::ProtocolVersion::LATEST.to_string(),
        );
    if let Some(token) = access_token {
        request = request.header("X-Google-Ads-Access-Token", token);
    }
    let body = request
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
        .expect("the server responds")
        .text()
        .await
        .unwrap();

    let data = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .find(|data| !data.is_empty())
        .unwrap_or(&body);
    let rpc: serde_json::Value = serde_json::from_str(data).expect("a JSON-RPC response");
    let text = rpc["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("a tool result, got {rpc}"));
    // A failure is an error at the MCP level too, not a successful result
    // the caller has to parse to notice.
    assert_eq!(rpc["result"]["isError"], true, "{rpc}");
    serde_json::from_str(text).expect("the tool answers in JSON")
}

fn google_error(status: u16, rpc_status: &str, code: (&str, &str)) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": {
            "code": status,
            "message": "rejected",
            "status": rpc_status,
            "details": [{
                "@type": "type.googleapis.com/google.ads.googleads.v25.errors.GoogleAdsFailure",
                "errors": [{"errorCode": {code.0: code.1}, "message": "rejected"}],
                "requestId": "req-1"
            }]
        }
    }))
}

// One test function on purpose: the client reads its base URL from a
// process-wide env var, which parallel tests in this binary would race on.
#[tokio::test]
async fn google_ads_errors_carry_error_type() {
    let mock = MockServer::start().await;
    let search =
        || Mock::given(method("POST")).and(path("/v25/customers/1234567890/googleAds:search"));
    search()
        .and(header("authorization", "Bearer expired"))
        .respond_with(google_error(
            401,
            "UNAUTHENTICATED",
            ("authenticationError", "OAUTH_TOKEN_EXPIRED"),
        ))
        .mount(&mock)
        .await;
    search()
        .and(header("authorization", "Bearer no-access"))
        .respond_with(google_error(
            403,
            "PERMISSION_DENIED",
            ("authorizationError", "USER_PERMISSION_DENIED"),
        ))
        .mount(&mock)
        .await;
    search()
        .and(header("authorization", "Bearer bad-dev-token"))
        .respond_with(google_error(
            403,
            "PERMISSION_DENIED",
            ("authorizationError", "DEVELOPER_TOKEN_NOT_APPROVED"),
        ))
        .mount(&mock)
        .await;
    // The server's own token (the test bypass, no caller token) rejected.
    search()
        .and(header("authorization", "Bearer test-access-token"))
        .respond_with(google_error(
            401,
            "UNAUTHENTICATED",
            ("authenticationError", "OAUTH_TOKEN_INVALID"),
        ))
        .mount(&mock)
        .await;
    std::env::set_var("GOOGLE_ADS_API_BASE_URL", format!("{}/v25", mock.uri()));

    let addr = spawn_test_server(common::test_config()).await;

    let expired = run_gaql(addr, Some("expired")).await;
    assert_eq!(expired["error_type"], "AUTHENTICATION", "{expired}");
    assert_eq!(expired["error_code"], "UNAUTHENTICATED", "{expired}");

    let no_access = run_gaql(addr, Some("no-access")).await;
    assert_eq!(no_access["error_type"], "ACCESS", "{no_access}");

    let bad_dev_token = run_gaql(addr, Some("bad-dev-token")).await;
    assert_eq!(bad_dev_token["error_type"], "SERVER", "{bad_dev_token}");

    // Google rejecting the server's own token is the server's problem: the
    // caller is not told to have the user reconnect.
    let server_token = run_gaql(addr, None).await;
    assert_eq!(server_token["error_type"], "SERVER", "{server_token}");
}
