//! Validated desktop instance identifier.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// Canonical identifier for the default single instance per worker.
pub const DEFAULT_INSTANCE_ID: &str = "default";

/// Error returned when an [`InstanceId`] fails validation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstanceIdError {
    /// The supplied string did not match `"default"` or `^[a-z0-9][a-z0-9-]{1,30}$`.
    #[error(
        "invalid instance id '{0}': must be 'default' or 2-31 chars matching ^[a-z0-9][a-z0-9-]{{1,30}}$"
    )]
    InvalidFormat(String),
}

/// Validated newtype for a browser or VM desktop instance identifier.
///
/// Accepts `"default"` or any identifier matching `^[a-z0-9][a-z0-9-]{1,30}$`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstanceId(String);

impl InstanceId {
    /// Returns the canonical default instance identifier (`"default"`).
    #[must_use]
    pub fn default_id() -> Self {
        Self(DEFAULT_INSTANCE_ID.to_owned())
    }

    /// Validates and constructs an [`InstanceId`].
    pub fn new(raw: impl Into<String>) -> Result<Self, InstanceIdError> {
        let value = raw.into();
        if is_valid_instance_id(&value) {
            Ok(Self(value))
        } else {
            Err(InstanceIdError::InvalidFormat(value))
        }
    }

    /// Returns `true` if this identifier is the canonical `"default"` instance.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_INSTANCE_ID
    }

    /// Returns the underlying identifier string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validates whether `raw` is `"default"` or matches `^[a-z0-9][a-z0-9-]{1,30}$`.
#[must_use]
pub fn is_valid_instance_id(raw: &str) -> bool {
    if raw == DEFAULT_INSTANCE_ID {
        return true;
    }
    let bytes = raw.as_bytes();
    if !(2..=31).contains(&bytes.len()) {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

impl Default for InstanceId {
    fn default() -> Self {
        Self::default_id()
    }
}

impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for InstanceId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for InstanceId {
    type Err = InstanceIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for InstanceId {
    type Error = InstanceIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<&str> for InstanceId {
    type Error = InstanceIdError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Serialize for InstanceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for InstanceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_id_is_valid_and_flagged() {
        let id = InstanceId::default_id();
        assert_eq!(id.as_str(), "default");
        assert!(id.is_default());
        assert_eq!(InstanceId::default(), id);
    }

    #[test]
    fn accepts_valid_ids_and_rejects_invalid_ones() {
        assert!(InstanceId::new("a1").is_ok());
        assert!(InstanceId::new("ebesucher-01").is_ok());
        assert!(InstanceId::new("a".repeat(31)).is_ok());

        for bad in [
            "",
            "a",
            "-abc",
            "Upper",
            "has_underscore",
            "has space",
            "a/b",
            &"a".repeat(32),
        ] {
            assert!(
                InstanceId::new(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn serde_roundtrip_and_rejection() {
        let id = InstanceId::new("browser-2").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"browser-2\"");
        let parsed: InstanceId = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, id);
        assert!(!parsed.is_default());

        let invalid: Result<InstanceId, _> = serde_json::from_str("\"INVALID_ID\"");
        assert!(invalid.is_err());
    }
}
