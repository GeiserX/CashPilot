//! Heartbeat version and protocol rules shared by CashPilot clients and servers.

use serde::{Deserialize, Serialize};

/// Current fleet wire protocol version (proposal §4 row 7).
pub const PROTOCOL_VERSION: u32 = 1;

/// Response payload for `GET /api/version`.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct VersionInfo {
    pub product: String,
    pub version: String,
    pub protocol: u32,
    pub features: Vec<String>,
}

impl VersionInfo {
    pub fn server(version: impl Into<String>, features: Vec<String>) -> Self {
        Self {
            product: "cashpilot-server".into(),
            version: version.into(),
            protocol: PROTOCOL_VERSION,
            features,
        }
    }

    pub fn worker(version: impl Into<String>, features: Vec<String>) -> Self {
        Self {
            product: "cashpilot-worker".into(),
            version: version.into(),
            protocol: PROTOCOL_VERSION,
            features,
        }
    }
}

/// Desktop reports the injected build tag without its leading v.
/// An unstamped build leaves system_info.version empty.
pub fn desktop_version(build_tag: &str) -> &str {
    let tag = build_tag.trim();
    tag.strip_prefix('v').unwrap_or(tag)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VersionComparison {
    SameSeries,
    Skewed,
    Unknown,
}

/// Compare the local protocol integer with a peer's reported protocol integer.
///
/// Missing `reported` (e.g. a 3.7 worker or Desktop 2.3 that does not send
/// `protocol`) maps to `Unknown` so mixed fleets do not trigger false warnings.
/// Only a concrete mismatch returns `Skewed`, which warns and never refuses.
pub fn compare_protocol(reference: u32, reported: Option<u32>) -> VersionComparison {
    match reported {
        Some(peer) if peer == reference => VersionComparison::SameSeries,
        Some(_) => VersionComparison::Skewed,
        None => VersionComparison::Unknown,
    }
}

/// Compare a heartbeat with a reference from the same release track.
/// Kept only for the pinned 3.x `compat/fleet` replay; 4.0 uses `compare_protocol`.
pub fn compare_versions(reference: Option<&str>, reported: Option<&str>) -> VersionComparison {
    match (reference.and_then(series), reported.and_then(series)) {
        (Some(a), Some(b)) if a == b => VersionComparison::SameSeries,
        (Some(_), Some(_)) => VersionComparison::Skewed,
        _ => VersionComparison::Unknown,
    }
}

fn series(value: &str) -> Option<(&str, &str)> {
    // Python str.strip also removes the four ASCII information separators.
    let text =
        value.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    // Python validates every component but compares major and minor as text.
    if !parts
        .clone()
        .all(|part| (1..=9).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    Some((parts.next()?, parts.next()?))
}

#[cfg(test)]
mod tests {
    use super::VersionComparison::*;
    use super::*;

    #[test]
    fn desktop_heartbeat_uses_the_build_stamp() {
        for (stamp, expected) in [
            ("v4.5.6", "4.5.6"),
            ("1.2.3", "1.2.3"),
            ("  v1.2.3\n", "1.2.3"),
            ("vv1.2.3", "v1.2.3"),
            ("", ""),
        ] {
            assert_eq!(desktop_version(stamp), expected);
        }
    }

    #[test]
    fn only_series_differences_trigger_skew() {
        for (reference, reported, expected) in [
            ("1.11.15", "1.4.4", Skewed),
            ("1.11.15", "1.11.2", SameSeries),
            ("v0.3.9", "0.3.0", SameSeries),
            ("v0.5.0", "0.3.0", Skewed),
            ("  v1.2 ", "1.2.3.4", SameSeries),
            ("1.2", "2.2", Skewed),
            ("\u{1c}v1.2\u{1f}", "1.3", Skewed),
            ("1.02", "1.2", Skewed),
            ("1.2.999999999", "1.2", SameSeries),
        ] {
            assert_eq!(
                compare_versions(Some(reference), Some(reported)),
                expected,
                "{reference} vs {reported}"
            );
        }
    }

    #[test]
    fn missing_or_malformed_releases_are_unknown_on_either_side() {
        let known = Some("3.4.5");
        assert_eq!(compare_versions(None, None), Unknown);
        assert_eq!(compare_versions(None, known), Unknown);
        assert_eq!(compare_versions(known, None), Unknown);
        for bad in [
            "",
            "dev",
            "latest",
            "1",
            "vv1.2.3",
            "1.2.3-rc1",
            "3.5.²",
            "3.٤.1",
            "1..2",
            "1.2.",
            "1.2.1234567890",
        ] {
            assert_eq!(compare_versions(known, Some(bad)), Unknown, "{bad}");
            assert_eq!(compare_versions(Some(bad), known), Unknown, "{bad}");
        }
    }
}
