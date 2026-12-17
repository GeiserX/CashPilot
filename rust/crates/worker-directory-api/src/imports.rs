//! A daily close and its original observations serve different purposes.
use std::{collections::BTreeMap, sync::LazyLock};

use cashpilot_earnings::Stream;
use cashpilot_fleet::Rejection;
use cashpilot_fleet::history::{Catalog, History, IMPORT_LIMIT, Import, Receipt};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};

use super::validation::{self, MISSING, MODEL, Problem, STRING, invalid, required_string};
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
            .map_err(|reason| rejection_error(reason, &body, &catalog.today))?;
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
                    Error::value_error(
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

// Keep the fleet model as the authority for valid batches. When client_id is
// invalid, collect independent list errors too, in EarningsImport field order.
pub(super) fn parse(body: Value, today: &str) -> Result<Import, Error> {
    let list_error =
        || Problem("list_type", "Input should be a valid list").at(json!(["body", "readings"]));
    if let Err(problem) = validation::client_id(&body) {
        let mut errors = vec![problem];
        match body.get("readings") {
            Some(Value::Array(rows)) => reading_errors(rows, today, &mut errors),
            Some(_) => errors.push(list_error()),
            None => (),
        }
        return Err(invalid(errors));
    }
    // Once client_id is a string, only the optional list can fail to decode.
    Import::deserialize(body).map_err(|_| invalid(vec![list_error()]))
}

fn rejection_error(reason: Rejection, body: &Import, today: &str) -> Error {
    match reason {
        Rejection::EmptyIdentity => Error::bad("client_id required"),
        Rejection::InvalidBody => invalid_batch(body, today),
        Rejection::MergeRefused => Error::conflict("client_id merge refused"),
    }
}

fn invalid_batch(body: &Import, today: &str) -> Error {
    let mut errors = Vec::new();
    reading_errors(&body.readings, today, &mut errors);
    if errors.is_empty() {
        return Error::value_error(
            json!(["body", "readings"]),
            "Invalid readings or fixture date",
        );
    }
    invalid(errors)
}

fn reading_errors(rows: &[Value], today: &str, errors: &mut Vec<Value>) {
    if rows.len() > IMPORT_LIMIT {
        errors.push(json!({
            "type": "too_long", "loc": ["body", "readings"],
            "msg": format!("List should have at most {IMPORT_LIMIT} items after validation, not {}", rows.len())
        }));
        return;
    }
    for (index, row) in rows.iter().enumerate() {
        if !row.is_object() {
            errors.push(MODEL.at(json!(["body", "readings", index])));
            continue;
        }
        // Keep the model declaration order even when several fields fail.
        let mut report = |field: &str, problem: Problem| {
            errors.push(problem.at(json!(["body", "readings", index, field])));
        };
        if let Err(problem) = required_string(row.get("slug")) {
            report("slug", problem);
        }
        if let Some(problem) = number_error(row.get("balance")) {
            report("balance", problem);
        }
        match required_string(row.get("date")) {
            Err(problem) => report("date", problem),
            Ok(date) => {
                if let Some(problem) = date_error(date.trim(), today) {
                    report("date", problem);
                }
            }
        }
        if row.get("currency").is_some_and(|v| !v.is_string()) {
            report("currency", STRING);
        }
        if !row["fx_rate_usd"].is_null()
            && let Some(problem) = number_error(row.get("fx_rate_usd"))
        {
            report("fx_rate_usd", problem);
        }
    }
}

fn number_error(value: Option<&Value>) -> Option<Problem> {
    Some(match value {
        None => MISSING,
        Some(Value::Number(_)) => return None,
        Some(Value::String(s)) => match s.trim().parse::<f64>() {
            Ok(n) if !n.is_finite() => Problem("finite_number", "Input should be a finite number"),
            Err(_) => Problem(
                "float_parsing",
                "Input should be a valid number, unable to parse string as a number",
            ),
            Ok(_) => Problem("float_type", "Input should be a valid number"),
        },
        _ => Problem("float_type", "Input should be a valid number"),
    })
}

fn date_error(date: &str, today: &str) -> Option<Problem> {
    static EN: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!("en.json")).expect("English date messages")
    });
    let key = if date.len() != 10
        || !date.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            _ => c.is_ascii_digit(),
        }) {
        "api.date_must_yyyy_mm_dd"
    } else if date.starts_with("0000") || date.parse::<NaiveDate>().is_err() {
        "api.date_must_real_calendar_date"
    } else if date > today {
        "api.date_cannot_future"
    } else {
        return None;
    };
    Some(Problem(
        "value_error",
        EN[key].as_str().expect("date message"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    fn merge_refused_maps_to_conflict_409() {
        let body = Import {
            client_id: "worker-1".into(),
            readings: Vec::new(),
        };
        let err = rejection_error(Rejection::MergeRefused, &body, "2026-12-15");
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(err.1, json!("client_id merge refused"));
    }
}
