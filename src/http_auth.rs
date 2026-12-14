//! Request guards for the `Http` transport: the `X-API-Key` authentication
//! of the MCP server itself, and the Google Ads identity a caller may supply
//! for its own requests (`X-Google-Ads-Access-Token`,
//! `X-Google-Ads-Login-Customer-Id`).

use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config::{AccessToken, GoogleAdsAuthOverride};

/// Rejects any request that doesn't present the configured `X-API-Key`
/// header. When `expected` is `None` (no `GOOGLE_ADS_MCP_API_KEY` set), every
/// request passes through unauthenticated.
pub async fn check_api_key(expected: Option<String>, req: Request, next: Next) -> Response {
    let Some(expected) = expected else {
        return next.run(req).await;
    };

    let provided = req.headers().get("x-api-key").and_then(|v| v.to_str().ok());

    match provided {
        Some(provided) if constant_time_eq(provided, &expected) => next.run(req).await,
        _ => (
            StatusCode::UNAUTHORIZED,
            "missing or invalid X-API-Key header",
        )
            .into_response(),
    }
}

/// Compares two strings in time independent of where they first differ, so a
/// timing side-channel can't be used to guess the configured API key one byte
/// at a time.
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Header carrying the caller's Google Ads OAuth2 access token. When present,
/// it replaces the server's credentials for this request.
pub const ACCESS_TOKEN_HEADER: &str = "x-google-ads-access-token";

/// Header carrying the manager (MCC) account the caller's token goes through.
/// Only valid together with [`ACCESS_TOKEN_HEADER`].
pub const LOGIN_CUSTOMER_ID_HEADER: &str = "x-google-ads-login-customer-id";

/// Read the Google Ads identity a request supplies in its headers.
///
/// - No `X-Google-Ads-Access-Token`: `Ok(None)`, the configured identity
///   applies.
/// - `X-Google-Ads-Access-Token`: the identity of the request is that token,
///   with the `X-Google-Ads-Login-Customer-Id` given, or none at all (the
///   configured one is not reused).
/// - `X-Google-Ads-Login-Customer-Id` alone: an error.
///
/// A header that is present but empty, repeated or malformed is an error,
/// never ignored: falling back to the server's own credentials because a
/// caller sent a blank token would run its request as someone else.
pub fn parse_google_ads_auth(
    headers: &HeaderMap,
) -> std::result::Result<Option<GoogleAdsAuthOverride>, String> {
    let access_token = single_header(headers, ACCESS_TOKEN_HEADER)?;
    let login_customer_id = single_header(headers, LOGIN_CUSTOMER_ID_HEADER)?;

    let Some(access_token) = access_token else {
        return match login_customer_id {
            Some(_) => Err(
                "X-Google-Ads-Login-Customer-Id requires X-Google-Ads-Access-Token: \
                 a login customer ID only applies to the caller's own token"
                    .to_string(),
            ),
            None => Ok(None),
        };
    };

    let login_customer_id = login_customer_id
        .map(|id| normalize_login_customer_id(&id))
        .transpose()?;

    Ok(Some(GoogleAdsAuthOverride {
        access_token: AccessToken::new(access_token),
        login_customer_id,
    }))
}

/// The value of a header that may appear at most once, trimmed. Present but
/// empty, repeated or not visible ASCII is an error.
fn single_header(headers: &HeaderMap, name: &str) -> std::result::Result<Option<String>, String> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(format!("{name} must be sent only once"));
    }
    let value = value
        .to_str()
        .map_err(|_| format!("{name} must be visible ASCII"))?
        .trim();
    if value.is_empty() {
        return Err(format!("{name} is empty"));
    }
    Ok(Some(value.to_string()))
}

/// A customer ID as Google Ads expects it in `login-customer-id`: 10 digits,
/// dashes accepted on input (`123-456-7890`) and removed.
fn normalize_login_customer_id(id: &str) -> std::result::Result<String, String> {
    let digits = id.replace('-', "");
    if digits.len() == 10 && digits.bytes().all(|b| b.is_ascii_digit()) {
        Ok(digits)
    } else {
        Err(format!(
            "X-Google-Ads-Login-Customer-Id must be a 10-digit customer ID \
             (e.g. 123-456-7890), got '{id}'"
        ))
    }
}

/// Reads the Google Ads identity of the request (see
/// [`parse_google_ads_auth`]) and hands it to the MCP service as a request
/// extension, where `GoogleAdsMcp::call_tool` picks it up. An invalid
/// combination of headers is answered with a 400 before reaching the service.
pub async fn extract_google_ads_auth(mut req: Request, next: Next) -> Response {
    match parse_google_ads_auth(req.headers()) {
        Ok(Some(auth)) => {
            req.extensions_mut().insert(auth);
            next.run(req).await
        }
        Ok(None) => next.run(req).await,
        Err(message) => (StatusCode::BAD_REQUEST, message).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_strings_match() {
        assert!(constant_time_eq("secret", "secret"));
    }

    #[test]
    fn different_strings_do_not_match() {
        assert!(!constant_time_eq("secret", "wrong"));
    }

    #[test]
    fn different_lengths_do_not_match() {
        assert!(!constant_time_eq("secret", "secre"));
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn no_header_keeps_the_configured_identity() {
        assert_eq!(parse_google_ads_auth(&headers(&[])), Ok(None));
    }

    #[test]
    fn access_token_alone_overrides_with_no_login_customer_id() {
        let auth = parse_google_ads_auth(&headers(&[(ACCESS_TOKEN_HEADER, "ya29.token")]))
            .unwrap()
            .unwrap();
        assert_eq!(auth.access_token, AccessToken::new("ya29.token"));
        assert_eq!(auth.login_customer_id, None);
    }

    #[test]
    fn access_token_with_login_customer_id_normalizes_the_id() {
        let auth = parse_google_ads_auth(&headers(&[
            (ACCESS_TOKEN_HEADER, "ya29.token"),
            (LOGIN_CUSTOMER_ID_HEADER, "123-456-7890"),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(auth.login_customer_id, Some("1234567890".to_string()));
    }

    #[test]
    fn login_customer_id_alone_is_an_error() {
        assert!(
            parse_google_ads_auth(&headers(&[(LOGIN_CUSTOMER_ID_HEADER, "1234567890")])).is_err()
        );
    }

    #[test]
    fn empty_access_token_is_an_error_not_a_fallback() {
        assert!(parse_google_ads_auth(&headers(&[(ACCESS_TOKEN_HEADER, "  ")])).is_err());
    }

    #[test]
    fn repeated_access_token_is_an_error() {
        assert!(parse_google_ads_auth(&headers(&[
            (ACCESS_TOKEN_HEADER, "a"),
            (ACCESS_TOKEN_HEADER, "b"),
        ]))
        .is_err());
    }

    #[test]
    fn malformed_login_customer_id_is_an_error() {
        for id in ["12345", "123-456-789a", "12345678901", ""] {
            assert!(
                parse_google_ads_auth(&headers(&[
                    (ACCESS_TOKEN_HEADER, "ya29.token"),
                    (LOGIN_CUSTOMER_ID_HEADER, id),
                ]))
                .is_err(),
                "{id:?} should be rejected"
            );
        }
    }
}
