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

    /// Check optional `CASHPILOT_METRICS_TOKEN` Bearer auth for `/metrics`.
    /// When no metrics token is configured, returns `true`.
    pub fn authorize_metrics(&self, headers: &axum::http::HeaderMap) -> bool {
        let Some(expected) = self.metrics.as_ref() else {
            return true;
        };
        if expected.expose().trim().is_empty() {
            return true;
        }
        let mut iter = headers.get_all(axum::http::header::AUTHORIZATION).iter();
        let Some(first) = iter.next() else {
            return false;
        };
        if iter.next().is_some() {
            return false;
        }
        let Ok(raw) = first.to_str() else {
            return false;
        };
        let Some(token) = parse_bearer(raw) else {
            return false;
        };
        ct_eq_secret(token, expected.expose())
    }
}
