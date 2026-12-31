use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// A Chrome Web Store id: 32 letters from `a` to `p`. It goes into a policy file and into
/// profile paths, so nothing else may pass.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtensionId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a Chrome Web Store extension id: {0:?}")]
pub struct InvalidExtensionId(pub String);

impl ExtensionId {
    pub fn new(raw: impl Into<String>) -> Result<Self, InvalidExtensionId> {
        let raw = raw.into();
        if raw.len() == 32 && raw.bytes().all(|b| (b'a'..=b'p').contains(&b)) {
            Ok(Self(raw))
        } else {
            Err(InvalidExtensionId(raw))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExtensionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ExtensionId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ExtensionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    LoggedIn,
    /// There is a sign-in, and its own expiry date has passed.
    Expired,
    LoggedOut,
    /// The profile does not say, or could not be read. Never shown as signed in or signed out.
    #[default]
    Unknown,
}

/// What the profile says about one extension. It carries no token, no cookie and no key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionState {
    /// The catalog service it belongs to.
    pub slug: String,
    pub extension_id: ExtensionId,
    /// `None` when the profile could not be read.
    #[serde(default)]
    pub installed: Option<bool>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub auth: AuthState,
    /// When the sign-in ends, in Unix seconds, when the token says so.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// A public `0x` address, for the one provider that signs in with a wallet.
    #[serde(default)]
    pub wallet_address: Option<String>,
    /// When the profile was read, in Unix seconds.
    #[serde(default)]
    pub checked_at: Option<i64>,
}

impl ExtensionState {
    /// Before the first probe: nothing is known.
    pub fn unknown(slug: impl Into<String>, extension_id: ExtensionId) -> Self {
        Self {
            slug: slug.into(),
            extension_id,
            installed: None,
            version: None,
            auth: AuthState::Unknown,
            expires_at: None,
            wallet_address: None,
            checked_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_id_cannot_carry_anything_into_a_policy_or_a_path() {
        assert!(ExtensionId::new("flemjfpeajijmofcpgfgckfbmomdflck").is_ok());
        for bad in [
            "",
            "flemjfpeajijmofcpgfgckfbmomdflc",
            "flemjfpeajijmofcpgfgckfbmomdflckk",
            "FLEMJFPEAJIJMOFCPGFGCKFBMOMDFLCK",
            "flemjfpeajijmofcpgfgckfbmomdflcz",
            "../../../../../../../../../../aa",
            "flemjfpeajijmofcpgfgckfbmomdfl;h",
        ] {
            assert!(ExtensionId::new(bad).is_err(), "{bad:?}");
            let json = serde_json::to_string(bad).unwrap();
            assert!(
                serde_json::from_str::<ExtensionId>(&json).is_err(),
                "{bad:?}"
            );
        }
    }
}
