//! Desktop hub `/metrics` endpoint protected behind the fleet API key (D11, §4 row 13).
//!
//! In Desktop 2.x, `/metrics` was unauthenticated when `metricsEnabled` was true.
//! In Desktop 3.0 (D11):
//! - When `metrics_enabled == false`, `/metrics` returns 404 Not Found.
//! - When `metrics_enabled == true`, `/metrics` requires `Authorization: Bearer <fleet-api-key>`
//!   (or `X-API-Key: <fleet-api-key>`), compared in constant time, returning 401 Unauthorized
//!   when missing or invalid and 200 OK when valid.

use crate::keychain::Secret;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricsAuthResult {
    /// `metricsEnabled` is false -> route not exposed (HTTP 404).
    Disabled,
    /// Missing or invalid bearer token -> HTTP 401.
    Unauthorized,
    /// Valid fleet key -> HTTP 200.
    Authorized,
}

/// Authorize a `/metrics` request on the Desktop hub server.
pub fn authorize_metrics(
    metrics_enabled: bool,
    expected_fleet_key: Option<&Secret>,
    authorization_header: Option<&str>,
    x_api_key_header: Option<&str>,
) -> MetricsAuthResult {
    if !metrics_enabled {
        return MetricsAuthResult::Disabled;
    }
    let Some(expected) = expected_fleet_key else {
        return MetricsAuthResult::Unauthorized;
    };
    let expected_bytes = expected.expose().as_bytes();
    if expected_bytes.is_empty() {
        return MetricsAuthResult::Unauthorized;
    }

    let presented = authorization_header
        .and_then(|h| {
            let trimmed = h.trim();
            let (scheme, rest) = trimmed.split_once(char::is_whitespace)?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then(|| rest.trim())
                .filter(|t| !t.is_empty())
        })
        .or_else(|| x_api_key_header.map(str::trim));

    let Some(token) = presented else {
        return MetricsAuthResult::Unauthorized;
    };

    if constant_time_eq(expected_bytes, token.as_bytes()) {
        MetricsAuthResult::Authorized
    } else {
        MetricsAuthResult::Unauthorized
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
