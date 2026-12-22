//! Secure VM instance identity (the multi-instance seam for B20b).
//!
//! Go 2.3 has exactly one Secure VM per computer. Its names are the
//! [`InstanceId::DEFAULT`] instance here and every platform crate maps it,
//! byte for byte, to the Go names (`CashPilot-VM`, `org.cashpilot.securevm`,
//! `\CashPilot\VMGuard`, ...). Any other instance carries a slug, and every
//! host object, path, service label, task, keychain account, state record
//! and sweep scope of it is derived from that slug, so two instances never
//! share one.
//!
//! Slug rules (tested in this module):
//! - 1 to [`MAX_SLUG_LEN`] bytes of `a-z`, `0-9` and `-`;
//! - starts and ends with `a-z` or `0-9`, and has no `--`;
//! - `default` is not a slug: it names the legacy instance.
//!
//! [`MAX_SLUG_LEN`] is 19 because Windows host object names must match Go's
//! `^[A-Za-z0-9-]{1,32}$` (`internal/winvm/names.go:34`), and the longest
//! prefix is `CashPilot-VM-` (13 bytes). A slug is lower case so a name never
//! differs from another only by case (Windows compares names without case).

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// The longest slug: 32 (Go's object name cap) minus `CashPilot-VM-`.
pub const MAX_SLUG_LEN: usize = 19;

/// The id of the legacy instance, as stored in `instance_id` columns.
pub const DEFAULT_ID: &str = "default";

/// One Secure VM instance. `None` is the legacy default instance.
#[derive(Clone, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct InstanceId(Option<String>);

impl InstanceId {
    /// The legacy instance: Go 2.3's names exactly.
    pub const DEFAULT: InstanceId = InstanceId(None);

    /// Parses an id: `default` is the legacy instance, anything else must be
    /// a valid slug.
    pub fn parse(s: &str) -> Result<Self, InstanceIdError> {
        if s == DEFAULT_ID {
            return Ok(Self::DEFAULT);
        }
        if valid_slug(s) {
            Ok(Self(Some(s.to_owned())))
        } else {
            Err(InstanceIdError(s.to_owned()))
        }
    }

    pub fn is_default(&self) -> bool {
        self.0.is_none()
    }

    /// The slug, or `None` for the default instance.
    pub fn slug(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// The id as stored: `default` or the slug.
    pub fn as_str(&self) -> &str {
        self.0.as_deref().unwrap_or(DEFAULT_ID)
    }

    /// `base` for the default instance, `base` + `sep` + slug otherwise.
    pub fn suffixed(&self, base: &str, sep: &str) -> String {
        match &self.0 {
            None => base.to_owned(),
            Some(s) => format!("{base}{sep}{s}"),
        }
    }
}

/// Whether `s` is a valid non-default instance slug.
pub fn valid_slug(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_SLUG_LEN
        && s != DEFAULT_ID
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
        && !s.contains("--")
}

impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for InstanceId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for InstanceId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        InstanceId::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceIdError(pub String);

impl fmt::Display for InstanceIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a Secure VM instance id: use \"default\" or 1-{MAX_SLUG_LEN} of a-z, 0-9 and single inner hyphens",
            self.0
        )
    }
}

impl std::error::Error for InstanceIdError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_round_trips_as_default() {
        let d = InstanceId::parse("default").unwrap();
        assert!(d.is_default());
        assert_eq!(d, InstanceId::DEFAULT);
        assert_eq!(d.as_str(), "default");
        assert_eq!(d.slug(), None);
        assert_eq!(d.suffixed("CashPilot-VM", "-"), "CashPilot-VM");
        assert_eq!(serde_json::to_string(&d).unwrap(), "\"default\"");
        let back: InstanceId = serde_json::from_str("\"default\"").unwrap();
        assert!(back.is_default());
    }

    #[test]
    fn slug_rules() {
        for ok in ["a", "0", "second", "lab-2", "a1b2", "abcdefghij012345678"] {
            assert!(valid_slug(ok), "{ok}");
            let id = InstanceId::parse(ok).unwrap();
            assert_eq!(id.slug(), Some(ok));
            assert_eq!(
                id.suffixed("CashPilot-VM", "-"),
                format!("CashPilot-VM-{ok}")
            );
        }
        for bad in [
            "",
            "default",
            "Second",
            "-a",
            "a-",
            "a--b",
            "a_b",
            "a.b",
            "a b",
            "abcdefghij0123456789",
            "é",
            "../x",
        ] {
            assert!(!valid_slug(bad), "{bad}");
        }
        assert!(InstanceId::parse("Second").is_err());
        assert!(serde_json::from_str::<InstanceId>("\"a--b\"").is_err());
    }

    #[test]
    fn longest_slug_fits_go_object_names() {
        let id = InstanceId::parse("abcdefghij012345678").unwrap();
        let name = id.suffixed("CashPilot-VM", "-");
        assert_eq!(name.len(), 32);
    }
}
