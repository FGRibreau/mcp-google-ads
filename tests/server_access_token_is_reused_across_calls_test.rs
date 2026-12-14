//! The server's own credentials must not cost a token exchange with Google on
//! every Google Ads call: the authenticator built from the credentials file is
//! kept and reuses its access token until it nears expiry.
//!
//! A service account key whose `token_uri` points at a mock token endpoint
//! makes the exchange observable: two calls for a token reach that endpoint
//! once. The private key under `tests/fixtures/` is a throwaway test key that
//! grants nothing.

mod common;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn server_access_token_is_obtained_once_and_reused() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "server-token",
            "expires_in": 3600,
            "token_type": "Bearer"
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let dir = std::env::temp_dir().join(format!("mcp-google-ads-auth-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let credentials_path = dir.join("service_account.json");
    std::fs::write(
        &credentials_path,
        json!({
            "type": "service_account",
            "project_id": "test",
            "private_key_id": "test",
            "private_key": include_str!("fixtures/test_service_account_key.pem"),
            "client_email": "test@test.iam.gserviceaccount.com",
            "client_id": "1",
            "auth_uri": format!("{}/auth", mock.uri()),
            "token_uri": format!("{}/token", mock.uri()),
        })
        .to_string(),
    )
    .unwrap();

    let mut config = common::test_config();
    config.google.credentials_path = credentials_path;

    for _ in 0..2 {
        let token = mcp_google_ads::auth::get_access_token(&config)
            .await
            .expect("the mock token endpoint issues a token");
        assert_eq!(token, "server-token");
    }

    // `expect(1)` is verified when the mock server drops.
    drop(mock);
    let _ = std::fs::remove_dir_all(dir);
}
