//! Public About projection for synthetic, host-observed status only.
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub verified: bool,
    pub name: Option<String>,
    pub issued: Option<String>,
}

/// Default is the empty view returned after removal.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct View {
    pub supporter: bool,
    pub name: Option<String>,
    pub issued: Option<String>,
    pub stored: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidObservation;

impl Observation {
    /// A stale stored preference can still be removed. Never expose stale metadata.
    pub fn stored_view(self) -> Result<View, InvalidObservation> {
        if !self.verified {
            return Ok(View {
                stored: true,
                ..View::default()
            });
        }
        self.save_view()
    }

    /// Compute the replacement view before committing any change.
    pub fn save_view(self) -> Result<View, InvalidObservation> {
        if !self.verified {
            return Err(InvalidObservation);
        }
        let issued = self.issued.ok_or(InvalidObservation)?;
        let date = issued
            .parse::<NaiveDate>()
            .map_err(|_| InvalidObservation)?;
        if issued.len() != 10 || issued.starts_with("0000") || date.to_string() != issued {
            return Err(InvalidObservation);
        }
        Ok(View {
            supporter: true,
            name: self.name.as_deref().and_then(tidy_name),
            issued: Some(issued),
            stored: true,
        })
    }
}

pub(crate) fn tidy_name(name: &str) -> Option<String> {
    static FORMAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Cf}").unwrap());
    let mut result = String::new();
    let mut space = false;
    for ch in FORMAT.replace_all(name, "").chars() {
        // Python str.isspace() also recognizes ASCII information separators.
        if ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}') {
            space = !result.is_empty();
        } else if !ch.is_control() {
            if space {
                result.push(' ');
                space = false;
            }
            result.push(ch);
        }
    }
    (!result.is_empty()).then(|| result.chars().take(64).collect())
}
