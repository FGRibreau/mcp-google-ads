//! Request guards for the `Http` transport: the `X-API-Key` authentication
//! of the MCP server itself, and the Google Ads identity a caller may supply
//! for its own requests (`X-Google-Ads-Access-Token`,
//! `X-Google-Ads-Login-Customer-Id`) and the ADK user and session behind it
//! (`X-Adk-User-Id`, `X-Adk-Session-Id`).

use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config::{AccessToken, AdkContext, GoogleAdsAuthOverride};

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

/// Header carrying the ID of the ADK user behind the request (`adk_user_id`).
pub const ADK_USER_ID_HEADER: &str = "x-adk-user-id";

/// Header carrying the ID of the ADK session behind the request
/// (`adk_session_id`).
pub const ADK_SESSION_ID_HEADER: &str = "x-adk-session-id";

/// Longest ADK ID accepted: they go to the audit log as is.
const MAX_ADK_ID_LEN: usize = 256;

/// Read the ADK user and session IDs a request supplies in its headers. Both
/// are optional here: write tools are the ones that require them. A header
/// that is present but empty, repeated, not visible ASCII or too long is an
/// error.
pub fn parse_adk_context(headers: &HeaderMap) -> std::result::Result<AdkContext, String> {
    let id = |name: &str| -> std::result::Result<Option<String>, String> {
        let value = single_header(headers, name)?;
        match value {
            Some(v) if v.len() > MAX_ADK_ID_LEN => Err(format!(
                "{name} must be at most {MAX_ADK_ID_LEN} characters"
            )),
            other => Ok(other),
        }
    };
    Ok(AdkContext {
        user_id: id(ADK_USER_ID_HEADER)?,
        session_id: id(ADK_SESSION_ID_HEADER)?,
    })
}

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
/// [`parse_google_ads_auth`]) and its ADK user and session (see
/// [`parse_adk_context`]), and hands them to the MCP service as request
/// extensions, where `GoogleAdsMcp::call_tool` picks them up. An invalid
/// header is answered with a 400 before reaching the service.
pub async fn extract_google_ads_auth(mut req: Request, next: Next) -> Response {
    let parsed = parse_google_ads_auth(req.headers())
        .and_then(|auth| parse_adk_context(req.headers()).map(|adk| (auth, adk)));
    match parsed {
        Ok((auth, adk)) => {
            if let Some(auth) = auth {
                req.extensions_mut().insert(auth);
            }
            req.extensions_mut().insert(adk);
            next.run(req).await
        }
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
    fn adk_ids_are_optional_and_read_when_present() {
        assert_eq!(parse_adk_context(&headers(&[])), Ok(AdkContext::default()));
        assert_eq!(
            parse_adk_context(&headers(&[
                (ADK_USER_ID_HEADER, "user-1"),
                (ADK_SESSION_ID_HEADER, " session-1 "),
            ])),
            Ok(AdkContext {
                user_id: Some("user-1".to_string()),
                session_id: Some("session-1".to_string()),
            })
        );
    }

    #[test]
    fn invalid_adk_ids_are_errors() {
        let too_long = "a".repeat(MAX_ADK_ID_LEN + 1);
        for pairs in [
            vec![(ADK_USER_ID_HEADER, "")],
            vec![(ADK_SESSION_ID_HEADER, too_long.as_str())],
            vec![(ADK_USER_ID_HEADER, "a"), (ADK_USER_ID_HEADER, "b")],
        ] {
            assert!(parse_adk_context(&headers(&pairs)).is_err(), "{pairs:?}");
        }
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
