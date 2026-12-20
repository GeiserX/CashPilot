//! Constant-time Bearer token matching and key overlap validation.
use cashpilot_config::secrets::Secret;
use ring::digest::{SHA256, digest};
use subtle::ConstantTimeEq;

use crate::{AuthMethod, Principal, Role};

/// Configured static Bearer keys for the server.
#[derive(Clone, Default)]
pub struct BearerKeys {
    pub readonly: Option<Secret>,
    pub admin: Option<Secret>,
    pub fleet: Option<Secret>,
    pub metrics: Option<Secret>,
}

/// Error returned when two distinct dashboard/fleet roles share the same key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousKeysError {
    pub first: &'static str,
    pub second: &'static str,
}

impl std::fmt::Display for AmbiguousKeysError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ambiguous key configuration: {} and {} must not share the same value",
            self.first, self.second
        )
    }
}

impl std::error::Error for AmbiguousKeysError {}

/// Result of inspecting the `Authorization` header(s).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BearerOutcome {
    /// No `Authorization` header was supplied; caller may fall back to a session cookie.
    Absent,
    /// A single `Authorization: Bearer ...` header matched one configured role.
    Matched(Principal),
    /// An explicit `Authorization` header was present but invalid, malformed, duplicated,
    /// blank, or matched an ambiguous key configuration. Must fail with 401 even alongside
    /// a valid session cookie.
    Invalid,
}

/// Compare two non-empty secret strings in constant time over their SHA-256 digests.
/// Returns `false` if either string is empty or whitespace-only.
pub fn ct_eq_secret(candidate: &str, expected: &str) -> bool {
    if candidate.trim().is_empty() || expected.trim().is_empty() {
        return false;
    }
    let a = digest(&SHA256, candidate.as_bytes());
    let b = digest(&SHA256, expected.as_bytes());
    bool::from(a.as_ref().ct_eq(b.as_ref()))
}

/// Extract a Bearer token from an `Authorization` header value.
/// Matches `Bearer <token>` (case-insensitive scheme, single space, non-empty token with
/// no surrounding whitespace or control characters).
pub fn parse_bearer(header_value: &str) -> Option<&str> {
    let (scheme, rest) = header_value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    if rest.is_empty()
        || rest
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return None;
    }
    Some(rest)
}

impl BearerKeys {
    /// Reject overlapping key values across readonly, admin, and fleet roles.
    pub fn validate(&self) -> Result<(), AmbiguousKeysError> {
        let pairs: [(&'static str, Option<&Secret>); 3] = [
            ("CASHPILOT_READONLY_API_KEY", self.readonly.as_ref()),
            ("CASHPILOT_ADMIN_API_KEY", self.admin.as_ref()),
            ("CASHPILOT_API_KEY", self.fleet.as_ref()),
        ];
        for i in 0..pairs.len() {
            for j in (i + 1)..pairs.len() {
                if let (Some(a), Some(b)) = (pairs[i].1, pairs[j].1)
                    && ct_eq_secret(a.expose(), b.expose())
                {
                    return Err(AmbiguousKeysError {
                        first: pairs[i].0,
                        second: pairs[j].0,
                    });
                }
            }
        }
        Ok(())
    }

    /// Authenticate request `Authorization` header(s).
    ///
    /// - Absent header -> `BearerOutcome::Absent`
    /// - Multiple `Authorization` headers -> `BearerOutcome::Invalid`
    /// - Non-Bearer or blank token -> `BearerOutcome::Invalid`
    /// - Overlap between keys -> `BearerOutcome::Invalid` (fail closed)
    /// - Valid match -> `BearerOutcome::Matched(Principal)` with uid 0
    pub fn authenticate_headers(&self, headers: &axum::http::HeaderMap) -> BearerOutcome {
        let mut iter = headers.get_all(axum::http::header::AUTHORIZATION).iter();
        let Some(first) = iter.next() else {
            return BearerOutcome::Absent;
        };
        if iter.next().is_some() {
            return BearerOutcome::Invalid;
        }
        let Ok(raw) = first.to_str() else {
            return BearerOutcome::Invalid;
        };
        let Some(token) = parse_bearer(raw) else {
            return BearerOutcome::Invalid;
        };

        let matched_readonly = self
            .readonly
            .as_ref()
            .is_some_and(|k| ct_eq_secret(token, k.expose()));
        let matched_admin = self
            .admin
            .as_ref()
            .is_some_and(|k| ct_eq_secret(token, k.expose()));
        let matched_fleet = self
            .fleet
            .as_ref()
            .is_some_and(|k| ct_eq_secret(token, k.expose()));

        let match_count =
            usize::from(matched_readonly) + usize::from(matched_admin) + usize::from(matched_fleet);
        if match_count != 1 {
            return BearerOutcome::Invalid;
        }
        if matched_readonly {
            return BearerOutcome::Matched(Principal {
                uid: 0,
                username: "readonly".to_owned(),
                role: Role::Reader,
                method: AuthMethod::Bearer,
            });
        }
        if matched_admin {
            return BearerOutcome::Matched(Principal {
                uid: 0,
                username: "api".to_owned(),
                role: Role::Owner,
                method: AuthMethod::Bearer,
            });
        }
        BearerOutcome::Matched(Principal {
            uid: 0,
            username: "fleet".to_owned(),
            role: Role::Fleet,
            method: AuthMethod::Bearer,
        })
    }

    /// Check optional `CASHPILOT_METRICS_TOKEN` Bearer auth for `/metrics`
    /// (3.x app/metrics.py:345). An empty token leaves `/metrics` open; any other
    /// value, whitespace included, must match through [`matches`]. Like Starlette's
    /// `headers.get`, only the first `Authorization` header counts.
    pub fn authorize_metrics(&self, headers: &axum::http::HeaderMap) -> bool {
        let Some(expected) = self.metrics.as_ref() else {
            return true;
        };
        let expected = expected.expose();
        if expected.is_empty() {
            return true;
        }
        let header = headers
            .get(axum::http::header::AUTHORIZATION)
            .map(|value| latin1(value.as_bytes()));
        matches(header.as_deref(), expected)
    }
}

/// Starlette decodes header bytes as latin-1.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// Python `str.isspace`, which also counts the separators U+001C..U+001F.
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// 3.x app/bearer.py `_raw_token`: the text after a case-insensitive `Bearer `
/// scheme, once leading whitespace is gone. Extra separator spaces stay in it.
pub fn raw_bearer_token(header: &str) -> Option<&str> {
    let (scheme, value) = header.trim_start_matches(py_space).split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(value)
}

/// 3.x app/bearer.py `matches`: compare in constant time. The candidate is the
/// stripped token, or the raw text after `Bearer ` when the expected token
/// itself carries surrounding whitespace. An empty expected token matches nothing.
pub fn matches(header: Option<&str>, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(raw) = header.and_then(raw_bearer_token) else {
        return false;
    };
    let candidate = if expected != expected.trim_matches(py_space) {
        raw
    } else {
        raw.trim_matches(py_space)
    };
    let a = digest(&SHA256, candidate.as_bytes());
    let b = digest(&SHA256, expected.as_bytes());
    bool::from(a.as_ref().ct_eq(b.as_ref())) && candidate.len() == expected.len()
}

#[cfg(test)]
mod metrics_token_tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};

    fn keys(token: &str) -> BearerKeys {
        BearerKeys {
            metrics: Some(Secret::new(token.to_owned())),
            ..BearerKeys::default()
        }
    }

    fn with_auth(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn leading_and_repeated_whitespace_is_accepted_like_3x() {
        let token = format!("{}-{}", "scrape", "abc");
        let keys = keys(&token);
        for header in [
            format!("Bearer {token}"),
            format!("bearer   {token}"),
            format!("\tBEARER {token}"),
        ] {
            assert!(matches(Some(&header), &token), "{header:?}");
            assert!(keys.authorize_metrics(&with_auth(&header)), "{header:?}");
        }
        assert!(!keys.authorize_metrics(&with_auth(&format!("Bearer {}", token.to_uppercase()))));
        assert!(!keys.authorize_metrics(&with_auth(&format!("Basic {token}"))));
        assert!(!keys.authorize_metrics(&HeaderMap::new()));
        assert!(!matches(Some("Bearer"), &token));
    }

    #[test]
    fn a_token_padded_with_whitespace_compares_raw() {
        let token = format!(" {}{}", "padded", "-key");
        // The raw text after `Bearer ` keeps the extra space and matches.
        assert!(keys(&token).authorize_metrics(&with_auth(&format!("Bearer {token}"))));
        assert!(matches(
            Some(&format!("Bearer {token}  ")),
            &format!("{token}  ")
        ));
        // Without the padding the raw text differs and is refused.
        assert!(!keys(&token).authorize_metrics(&with_auth(&format!("Bearer {}", token.trim()))));
        // A whitespace-only token is set, so /metrics is closed, never open.
        assert!(!keys("   ").authorize_metrics(&HeaderMap::new()));
        assert!(!keys("   ").authorize_metrics(&with_auth("Bearer x")));
        assert!(keys("").authorize_metrics(&HeaderMap::new()));
    }
}
