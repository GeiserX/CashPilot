//! A daily close and its original observations serve different purposes.
use std::collections::BTreeMap;

use cashpilot_earnings::Stream;
use cashpilot_fleet::Rejection;
use cashpilot_fleet::history::{Catalog, History, IMPORT_LIMIT, Import, Receipt};
use chrono::NaiveDate;
use serde_json::{Value, json};

use super::{Error, array, text};

pub struct Original {
    pub source: String,
    pub row: Value,
    /// None means unmapped. This classification stays fixed if the catalog changes.
    pub stream: Option<Stream>,
}

#[derive(Default)]
pub struct Imports {
    series: BTreeMap<Stream, History>,
    originals: Vec<Original>,
}

impl Imports {
    pub fn series(&self) -> &BTreeMap<Stream, History> {
        &self.series
    }

    pub fn originals(&self) -> &[Original] {
        &self.originals
    }
}

/// Fleet validates the complete payload before the host looks up the caller's worker.
pub struct Batch<'a> {
    catalog: &'a Catalog,
    body: Import,
    receipt: Receipt,
}

impl<'a> Batch<'a> {
    pub fn validate(catalog: &'a Catalog, body: Import) -> Result<Self, Error> {
        let receipt = History::default()
            .import(catalog, &body)
            .map_err(|reason| match reason {
                Rejection::EmptyIdentity => Error::bad("client_id required"),
                Rejection::InvalidBody => invalid_batch(&body, &catalog.today),
            })?;
        Ok(Self {
            catalog,
            body,
            receipt,
        })
    }

    pub fn client_id(&self) -> &str {
        &self.receipt.source
    }

    /// Supply the worker's independently observed identity. Only this source can
    /// own a stream, regardless of additional fields on the request or its rows.
    pub fn commit(self, imports: &mut Imports, source: &str) -> Result<Receipt, Error> {
        let Self {
            catalog,
            body,
            receipt,
        } = self;
        if source.is_empty() || source == "server" || source != receipt.source {
            return Err(Error::forbidden(super::IMPORT_DENIED));
        }
        let mut groups = BTreeMap::<Stream, Vec<Value>>::new();
        let mut pending = Vec::with_capacity(body.readings.len());
        for (index, row) in body.readings.into_iter().enumerate() {
            let slug = text(&row["slug"]).trim();
            let stream = if !slug.is_empty() && catalog.catalog.contains(slug) {
                let invalid_id = || {
                    Error::invalid(
                        json!(["body", "readings", index, "account_id"]),
                        "Invalid account ID",
                    )
                };
                let id = match &row["account_id"] {
                    Value::Null => None,
                    Value::String(id) => Some(id.as_str()),
                    _ => return Err(invalid_id()),
                };
                let stream = Stream::new(slug, source, id).map_err(|_| invalid_id())?;
                groups.entry(stream.clone()).or_default().push(row.clone());
                Some(stream)
            } else {
                None
            };
            pending.push(Original {
                source: source.to_owned(),
                row,
                stream,
            });
        }
        for (stream, readings) in groups {
            // Each group is an unchanged ordered subset of the validated batch.
            // Fleet's validation is independent of the previous daily closes.
            imports
                .series
                .entry(stream)
                .or_default()
                .import(
                    catalog,
                    &Import {
                        client_id: source.to_owned(),
                        readings,
                    },
                )
                .expect("validated subset");
        }
        imports.originals.extend(pending);
        Ok(receipt)
    }
}

pub(crate) fn catalog(f: &Value) -> Catalog {
    Catalog {
        today: f["today"].as_str().unwrap_or("1970-01-01").to_owned(),
        catalog: array(&f["catalog"])
            .iter()
            .filter_map(Value::as_str)
            .chain(
                array(&f["services"])
                    .iter()
                    .filter_map(|s| s["slug"].as_str()),
            )
            .map(str::to_owned)
            .collect(),
    }
}

fn invalid_batch(body: &Import, today: &str) -> Error {
    if body.readings.len() > IMPORT_LIMIT {
        return Error::invalid(
            json!(["body", "readings"]),
            "List should have at most 2000 items",
        );
    }
    // Locate schema errors without echoing any input values.
    for (index, row) in body.readings.iter().enumerate() {
        for (field, valid) in [
            ("slug", row["slug"].is_string()),
            ("balance", row["balance"].is_number()),
            ("date", row["date"].is_string()),
            ("currency", row.get("currency").is_none_or(Value::is_string)),
            (
                "fx_rate_usd",
                row["fx_rate_usd"].is_null() || row["fx_rate_usd"].is_number(),
            ),
        ] {
            if !valid {
                return Error::invalid(
                    json!(["body", "readings", index, field]),
                    "Invalid reading",
                );
            }
        }
        let date = text(&row["date"]).trim();
        let message = if date.len() != 10
            || !date.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 4 | 7) {
                    c == b'-'
                } else {
                    c.is_ascii_digit()
                }
            }) {
            "date must be YYYY-MM-DD"
        } else if date.starts_with("0000") || date.parse::<NaiveDate>().is_err() {
            "date must be a real calendar date"
        } else if date > today {
            "date cannot be in the future"
        } else {
            continue;
        };
        return Error::invalid(json!(["body", "readings", index, "date"]), message);
    }
    Error::invalid(
        json!(["body", "readings"]),
        "Invalid readings or fixture date",
    )
}
