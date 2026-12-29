//! Desktop hub `/metrics` endpoint protected behind the fleet API key (D11, §4 row 13).
//!
//! In Desktop 2.x, `/metrics` was unauthenticated when `metricsEnabled` was true.
//! In Desktop 3.0 (D11):
//! - When `metrics_enabled == false`, `/metrics` returns 404 Not Found.
//! - When `metrics_enabled == true`, `/metrics` requires `Authorization: Bearer <fleet-api-key>`
//!   (or `X-API-Key: <fleet-api-key>`), compared in constant time, returning 401 Unauthorized
//!   when missing or invalid and 200 OK when valid.

use crate::keychain::Secret;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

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
    if expected.expose().is_empty() {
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

    if same_key(expected.expose(), token) {
        MetricsAuthResult::Authorized
    } else {
        MetricsAuthResult::Unauthorized
    }
}

/// Compares digests, which always have the same length, so the time that a refusal takes tells
/// nothing about the key or its length.
fn same_key(a: &str, b: &str) -> bool {
    let digest = |key: &str| Sha256::digest(key.as_bytes());
    bool::from(digest(a).as_slice().ct_eq(digest(b).as_slice()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_whole_key_opens_the_metrics() {
        let key = format!("fixture-{}", "metrics");
        let ask = |stored: &str, sent: &str| {
            let bearer = authorize_metrics(
                true,
                Some(&Secret::new(stored.to_owned())),
                Some(&format!("Bearer {sent}")),
                None,
            );
            let api_key = authorize_metrics(
                true,
                Some(&Secret::new(stored.to_owned())),
                None,
                Some(sent),
            );
            assert_eq!(bearer, api_key, "{sent:?}");
            bearer
        };
        assert_eq!(ask(&key, &key), MetricsAuthResult::Authorized);
        for wrong in [
            &key[..key.len() - 1],
            &key[1..],
            &format!("{key}x"),
            &key.to_uppercase(),
            &key.replace("metrics", "metricz"),
            "x",
            "",
        ] {
            assert_eq!(
                ask(&key, wrong),
                MetricsAuthResult::Unauthorized,
                "{wrong:?}"
            );
        }
        assert_eq!(ask("", ""), MetricsAuthResult::Unauthorized);
    }
}
