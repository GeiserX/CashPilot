//! Independent daily series by (platform, source, UTC date).
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Rejection;

pub const IMPORT_LIMIT: usize = 2000;
pub const IMPORT_CHUNK: usize = 1000;

#[derive(Deserialize)]
pub struct Import {
    pub client_id: String,
    // Retain the input rows even when some fields aren't part of the server schema.
    #[serde(default)]
    pub readings: Vec<Value>,
}

#[derive(Deserialize)]
struct Reading {
    slug: String,
    balance: f64,
    date: String,
    #[serde(default)]
    currency: String,
    fx_rate_usd: Option<f64>,
}

fn calendar_day(date: &str) -> bool {
    let bytes = date.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 4 | 7) || b.is_ascii_digit())
    {
        return false;
    }
    let year = date[..4].parse::<u32>().unwrap_or_default();
    let month = date[5..7].parse::<u32>().unwrap_or_default();
    let day = date[8..].parse::<u32>().unwrap_or_default();
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    year > 0 && (1..=last).contains(&day)
}

#[derive(Deserialize)]
pub struct Catalog {
    pub today: String,
    pub catalog: BTreeSet<String>,
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub status: &'static str,
    pub imported: usize,
    pub skipped: BTreeSet<String>,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Balance {
    pub amount: f64,
    pub currency: String,
    pub fx_rate_usd: Option<f64>,
}

#[derive(Debug)]
pub struct Unmapped {
    pub source: String,
    pub original: Value,
}

pub type SeriesDay = (String, String, String);

#[derive(Default)]
pub struct History {
    days: BTreeMap<SeriesDay, Balance>,
    unmapped: Vec<Unmapped>,
}

impl History {
    pub fn days(&self) -> &BTreeMap<SeriesDay, Balance> {
        &self.days
    }

    pub fn unmapped(&self) -> &[Unmapped] {
        &self.unmapped
    }

    pub fn import(&mut self, catalog: &Catalog, request: &Import) -> Result<Receipt, Rejection> {
        if request.readings.len() > IMPORT_LIMIT || !calendar_day(&catalog.today) {
            return Err(Rejection::InvalidBody);
        }
        // Validate the entire batch, including unrecognised platforms, before any mutation.
        let mut validated = Vec::with_capacity(request.readings.len());
        for original in &request.readings {
            if !original.is_object() {
                return Err(Rejection::InvalidBody);
            }
            let row = Reading::deserialize(original).map_err(|_| Rejection::InvalidBody)?;
            let day = row.date.trim();
            if !calendar_day(day)
                || day > catalog.today.as_str()
                || !row.balance.is_finite()
                || row.fx_rate_usd.is_some_and(|rate| !rate.is_finite())
            {
                return Err(Rejection::InvalidBody);
            }
            validated.push((row, original));
        }
        let source = request.client_id.trim().to_owned();
        if source.is_empty() {
            return Err(Rejection::EmptyIdentity);
        }

        let mut skipped = BTreeSet::new();
        let mut imported = 0;
        for (row, original) in validated {
            let slug = row.slug.trim();
            if slug.is_empty() || !catalog.catalog.contains(slug) {
                skipped.insert(if slug.is_empty() { "(blank)" } else { slug }.to_owned());
                self.unmapped.push(Unmapped {
                    source: source.clone(),
                    original: original.clone(),
                });
                continue;
            }
            let key = (slug.to_owned(), source.clone(), row.date.trim().to_owned());
            let currency = if row.currency.is_empty() {
                "USD".to_owned()
            } else {
                row.currency.to_uppercase()
            };
            let mut balance = Balance {
                amount: row.balance,
                currency,
                fx_rate_usd: row.fx_rate_usd,
            };
            if let Some(previous) = self
                .days
                .get(&key)
                .filter(|b| b.currency == balance.currency)
            {
                // The SQL conflict update leaves an already priced, unchanged balance alone.
                if balance.fx_rate_usd.is_none()
                    || (previous.amount == balance.amount && previous.fx_rate_usd.is_some())
                {
                    balance.fx_rate_usd = previous.fx_rate_usd;
                }
            }
            self.days.insert(key, balance);
            imported += 1;
        }
        Ok(Receipt {
            status: "ok",
            imported,
            skipped,
            source,
        })
    }
}

/// The completion marker belongs to one target. A restart only forgets a 404.
#[derive(Default)]
pub struct Handover {
    marked: bool,
    unsupported: bool,
}

impl Handover {
    pub fn marked(&self) -> bool {
        self.marked
    }

    pub fn restart(&mut self) {
        self.unsupported = false;
    }

    /// The caller supplies a response per attempted batch. Never consume local history.
    pub fn attempt<E>(
        &mut self,
        rows: usize,
        mut send: impl FnMut(std::ops::Range<usize>) -> Result<u16, E>,
    ) -> Result<(), E> {
        if self.marked || self.unsupported {
            return Ok(());
        }
        for start in (0..rows).step_by(IMPORT_CHUNK) {
            let code = send(start..start.saturating_add(IMPORT_CHUNK).min(rows))?;
            if code != 200 {
                self.unsupported = code == 404;
                return Ok(());
            }
        }
        self.marked = true;
        Ok(())
    }
}
