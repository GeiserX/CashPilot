//! CashPilot's shared message rules. Callers supply decoded JSON and the
//! user's preferences. No I/O, runtime globals or embedded catalogs.
//!
//! Web messages follow CashPilot c3c833f4. Desktop messages follow
//! CashPilot-Desktop 26eaf87a, including its separate optional hash file.

mod locale;
mod message;
mod numbers;

pub use locale::*;
pub use message::{format_desktop, format_message};
pub use numbers::{decimal, plural_category};

use message::Formatter;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Web,
    Desktop,
}

/// First 12 hex digits of the UTF-8 English message's SHA-256.
pub fn source_hash(english: &str) -> String {
    format!("{:x}", Sha256::digest(english.as_bytes()))[..12].to_owned()
}

/// A borrowed index of current translations. English owns the key set.
/// Pass Value::Null for an absent translation file or desktop hash file.
pub struct Catalog<'a> {
    locale: &'static str,
    style: Style,
    english: &'a Value,
    current: BTreeMap<&'a str, &'a str>,
}

impl<'a> Catalog<'a> {
    /// Web entries must contain both "text" and a matching "source" stamp.
    pub fn web(locale: &str, english: &'a Value, translated: &'a Value) -> Self {
        Self::new(locale, english, translated, None)
    }

    /// Desktop entries are strings. Reject stale stamps but keep unstamped text.
    pub fn desktop(
        locale: &str,
        english: &'a Value,
        translated: &'a Value,
        hashes: &Value,
    ) -> Self {
        Self::new(locale, english, translated, Some(hashes))
    }

    fn new(
        locale: &str,
        english: &'a Value,
        translated: &'a Value,
        hashes: Option<&Value>,
    ) -> Self {
        let locale = supported(locale).unwrap_or(SOURCE);
        let style = if hashes.is_some() {
            Style::Desktop
        } else {
            Style::Web
        };
        let mut current = BTreeMap::new();
        if locale != SOURCE {
            for (key, entry) in translated.as_object().into_iter().flatten() {
                let Some(source) = english.get(key).and_then(Value::as_str) else {
                    continue;
                };
                let (text, stamp) = match hashes {
                    Some(hashes) => (entry.as_str(), hashes.get(key)),
                    None => (
                        entry.get("text").and_then(Value::as_str),
                        entry.get("source"),
                    ),
                };
                let Some(text) = text.filter(|s| !s.is_empty()) else {
                    continue;
                };
                let valid = match stamp {
                    Some(hash) => hash.as_str() == Some(source_hash(source).as_str()),
                    None => style == Style::Desktop,
                };
                if valid {
                    current.insert(key.as_str(), text);
                }
            }
        }
        Self {
            locale,
            style,
            english,
            current,
        }
    }

    pub fn locale(&self) -> &'static str {
        self.locale
    }

    pub fn lookup(&self, key: &str) -> Option<&str> {
        self.current
            .get(key)
            .copied()
            .or_else(|| self.english.get(key)?.as_str())
    }

    pub fn is_fallback(&self, key: &str) -> bool {
        self.locale != SOURCE
            && !self.current.contains_key(key)
            && self.english.get(key).is_some_and(Value::is_string)
    }

    /// Web fallback text uses English plurals. Desktop retains the active
    /// locale for both plurals and number grouping. Only trusted web keys
    /// ending in _html escape interpolated values. Other output is plain text.
    pub fn t(&self, key: &str, params: &Value) -> String {
        let Some(message) = self.lookup(key) else {
            return key.to_owned();
        };
        let locale = if self.style == Style::Web && self.is_fallback(key) {
            SOURCE
        } else {
            self.locale
        };
        Formatter {
            locale,
            params,
            style: self.style,
            html: self.style == Style::Web && key.ends_with("_html"),
        }
        .format(message)
    }

    pub fn join_and(&self, items: &[&str]) -> String {
        let Some((first, rest)) = items.split_first() else {
            return String::new();
        };
        let Some((last, middle)) = rest.split_last() else {
            return first.to_string();
        };
        let mut joined = first.to_string();
        for next in middle {
            joined = self.t("i18n.list_sep", &json!({"first": joined, "next": next}));
        }
        self.t("i18n.list_and", &json!({"first": joined, "last": last}))
    }
}
