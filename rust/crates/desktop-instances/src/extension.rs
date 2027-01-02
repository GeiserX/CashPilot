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
    /// Also the answer for a later worker's word.
    #[default]
    #[serde(other)]
    Unknown,
}

/// What a provider's terms say about running its software on a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermsState {
    /// The terms allow servers in words.
    AllowsServers,
    /// The terms say nothing about it. Also the answer for a state this version does not know.
    #[default]
    #[serde(other)]
    NotAddressed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderTerms {
    pub state: TermsState,
    /// The page that was read, and the date: `2027-01-01`.
    pub source: String,
    pub checked_on: String,
}

/// What the owner must know about a provider before and while its extension runs here. From
/// the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Provider {
    #[serde(default)]
    pub name: String,
    /// `None` counts as [`TermsState::NotAddressed`].
    #[serde(default)]
    pub terms: Option<ProviderTerms>,
    /// What the catalog says: one for each household (the same public internet address). Ask
    /// [`Provider::limited_to_one`], which also holds when the terms do not allow servers.
    #[serde(default)]
    pub one_per_household: bool,
    /// The provider does not accept or does not pay for a VPN and a data centre connection.
    #[serde(default)]
    pub home_connection_only: bool,
}

impl Provider {
    /// The terms say yes, and there is a page and a date that show it.
    pub fn terms_allow_servers(&self) -> bool {
        self.terms.as_ref().is_some_and(|terms| {
            terms.state == TermsState::AllowsServers
                && is_web_page(&terms.source)
                && is_date(&terms.checked_on)
        })
    }

    /// Only one may run in each household. Terms that do not allow servers need this limit,
    /// whatever the catalog says.
    pub fn limited_to_one(&self) -> bool {
        self.one_per_household || !self.terms_allow_servers()
    }
}

/// An https address with a full host name, a port that exists, no sign-in part and no spaces.
pub fn is_web_page(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let port_exists = |port: &str| {
        port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port > 0)
    };
    name.contains('.')
        && port.is_none_or(port_exists)
        && name.split('.').all(|part| !part.is_empty())
        && !host.contains('@')
        && !text.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// `2027-01-01`
fn is_date(text: &str) -> bool {
    let number = |range: std::ops::Range<usize>| -> u32 {
        text.get(range)
            .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|part| part.parse().ok())
            .unwrap_or(0)
    };
    text.len() == 10
        && text.get(4..5) == Some("-")
        && text.get(7..8) == Some("-")
        && number(0..4) >= 2000
        && (1..=12).contains(&number(5..7))
        && (1..=31).contains(&number(8..10))
}

/// What the profile says about one extension. It carries no token, no cookie and no key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionState {
    /// The catalog service it belongs to.
    pub slug: String,
    pub extension_id: ExtensionId,
    #[serde(default)]
    pub provider: Provider,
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
    pub fn unknown(slug: impl Into<String>, extension_id: ExtensionId, provider: Provider) -> Self {
        Self {
            slug: slug.into(),
            extension_id,
            provider,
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
    fn the_answer_carries_the_terms_and_the_limits() {
        let id = ExtensionId::new("flemjfpeajijmofcpgfgckfbmomdflck").unwrap();
        let provider = Provider {
            name: "Example".into(),
            terms: Some(ProviderTerms {
                state: TermsState::NotAddressed,
                source: "https://provider.example/terms".into(),
                checked_on: "2027-01-01".into(),
            }),
            one_per_household: true,
            home_connection_only: false,
        };
        let state = ExtensionState::unknown("example", id, provider);
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(
            json["provider"],
            serde_json::json!({
                "name": "Example",
                "terms": {
                    "state": "not_addressed",
                    "source": "https://provider.example/terms",
                    "checked_on": "2027-01-01",
                },
                "one_per_household": true,
                "home_connection_only": false,
            })
        );
        assert_eq!(
            serde_json::from_value::<ExtensionState>(json).unwrap(),
            state
        );
    }

    #[test]
    fn only_a_clear_yes_says_that_the_terms_allow_servers() {
        let read = |state: &str, source: &str, checked_on: &str| -> Provider {
            serde_json::from_value(serde_json::json!({
                "terms": {"state": state, "source": source, "checked_on": checked_on}
            }))
            .unwrap()
        };
        let (page, date) = ("https://provider.example/terms", "2027-01-01");
        let provider = |state: &str| read(state, page, date);
        assert!(provider("allows_servers").terms_allow_servers());
        assert!(!provider("not_addressed").terms_allow_servers());
        assert!(!provider("a_later_state").terms_allow_servers());
        assert!(!Provider::default().terms_allow_servers());
        for source in [
            "",
            "http://provider.example",
            "https://",
            "https:///terms",
            "https://a b.example",
            "javascript:alert(1)",
            "https://.",
            "https://.example",
            "https://example.",
            "https://provider..example",
            "https://provider.example.:443/terms",
            "https://user:pass@provider.example/terms",
            "https://provider.example:invalid/terms",
            "https://provider.example:99999/terms",
            "https://provider.example:0/terms",
            "https://provider.example:+443/terms",
            "https://provider.example:/terms",
            "https://provider.example:443:443/terms",
        ] {
            let provider = read("allows_servers", source, date);
            assert!(!provider.terms_allow_servers(), "{source:?}");
            assert!(provider.limited_to_one(), "{source:?}");
        }
        for source in [
            "https://provider.example",
            "https://provider.example:8443/terms",
            "https://provider.example/@team/terms?by=a@b.example#a.",
        ] {
            let provider = read("allows_servers", source, date);
            assert!(provider.terms_allow_servers(), "{source:?}");
        }
        for date in [
            "",
            "2027",
            "2027-13-01",
            "2027-01-00",
            "01.01.2027",
            "2027-1-011",
        ] {
            let provider = read("allows_servers", page, date);
            assert!(!provider.terms_allow_servers(), "{date:?}");
        }
        // The limit: always when the terms leave it open, else as the catalog says.
        assert!(provider("not_addressed").limited_to_one());
        assert!(Provider::default().limited_to_one());
        assert!(!provider("allows_servers").limited_to_one());
        let mut asked = provider("allows_servers");
        asked.one_per_household = true;
        assert!(asked.limited_to_one());
    }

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
