//! FastAPI validates the body and path before entering the handler's role guard.

use axum::http::{HeaderMap, StatusCode, header};
use cashpilot_payouts::manual::Manual;
use chrono::NaiveDate;
use serde_json::{Value, json};

use super::Failure;

fn invalid(errors: Vec<Value>) -> Failure {
    Failure(StatusCode::UNPROCESSABLE_ENTITY, Value::Array(errors))
}

pub fn id(raw: &str) -> Result<i64, Failure> {
    let value = raw.trim();
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    if whole
        .split('_')
        .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
        && !fraction.is_empty()
        && fraction.bytes().all(|c| c == b'0')
        && let Ok(n) = whole.replace('_', "").parse::<u64>()
        && let Ok(id) = i64::try_from(if value.starts_with('-') {
            -i128::from(n)
        } else {
            i128::from(n)
        })
    {
        return Ok(id);
    }
    Err(invalid(vec![json!({
        "type":"int_parsing","loc":["path","payout_id"],"input":raw,
        "msg":"Input should be a valid integer, unable to parse string as an integer"
    })]))
}

pub fn body(headers: &HeaderMap, bytes: &[u8]) -> Result<Value, Failure> {
    let is_json = headers.get(header::CONTENT_TYPE).is_none_or(|value| {
        let mime = value
            .to_str()
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default();
        let mime = mime.trim().to_ascii_lowercase();
        mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"))
    });
    let input: Value = if bytes.is_empty() {
        Value::Null
    } else if !is_json {
        Value::String(String::from_utf8_lossy(bytes).into_owned())
    } else {
        serde_json::from_slice(bytes).map_err(|e| {
            let offset = bytes
                .split(|b| *b == b'\n')
                .take(e.line().saturating_sub(1))
                .map(|line| line.len() + 1)
                .sum::<usize>()
                + e.column().saturating_sub(1);
            invalid(vec![json!({
                "type":"json_invalid","loc":["body",offset],"msg":"JSON decode error",
                "input":{},"ctx":{"error":e.to_string()}
            })])
        })?
    };
    if input.is_null() {
        return Err(invalid(vec![
            json!({"type":"missing","loc":["body"],"msg":"Field required","input":null}),
        ]));
    }
    if !input.is_object() {
        return Err(invalid(vec![json!({
            "type":"model_attributes_type","loc":["body"],"input":input,
            "msg":"Input should be a valid dictionary or object to extract fields from"
        })]));
    }
    Ok(input)
}

fn issue(name: &str, input: &Value, kind: &str, message: &str) -> Value {
    json!({"type":kind,"loc":["body",name],"msg":message,"input":input})
}

fn string<'a>(
    input: &'a Value,
    name: &str,
    limit: Option<usize>,
    errors: &mut Vec<Value>,
) -> &'a str {
    let Some(value) = input.get(name) else {
        if name == "platform" {
            errors.push(issue(name, input, "missing", "Field required"));
        }
        return "";
    };
    if value.is_null() && matches!(name, "date" | "currency") {
        return "";
    }
    let Some(s) = value.as_str() else {
        errors.push(issue(
            name,
            value,
            "string_type",
            "Input should be a valid string",
        ));
        return "";
    };
    if name == "platform" && s.is_empty() {
        let mut e = issue(
            name,
            value,
            "string_too_short",
            "String should have at least 1 character",
        );
        e["ctx"] = json!({"min_length":1});
        errors.push(e);
    }
    if let Some(n) = limit
        && s.chars().count() > n
    {
        let mut e = issue(
            name,
            value,
            "string_too_long",
            &format!("String should have at most {n} characters"),
        );
        e["ctx"] = json!({"max_length":n});
        errors.push(e);
    }
    s
}

fn amount(input: &Value, errors: &mut Vec<Value>) -> f64 {
    let Some(value) = input.get("amount") else {
        errors.push(issue("amount", input, "missing", "Field required"));
        return 0.0;
    };
    let parsed = match value {
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(v) => Some(f64::from(u8::from(*v))),
        _ => value.as_f64(),
    };
    let error = match parsed {
        Some(n) if !n.is_finite() => issue(
            "amount",
            value,
            "finite_number",
            "Input should be a finite number",
        ),
        Some(n) if n > 0.0 => return n,
        Some(_) => {
            let mut e = issue(
                "amount",
                value,
                "greater_than",
                "Input should be greater than 0",
            );
            e["ctx"] = json!({"gt":0.0});
            e
        }
        None if value.is_string() => issue(
            "amount",
            value,
            "float_parsing",
            "Input should be a valid number, unable to parse string as a number",
        ),
        None => issue(
            "amount",
            value,
            "float_type",
            "Input should be a valid number",
        ),
    };
    errors.push(error);
    0.0
}

fn date_error(raw: &str, today: NaiveDate) -> Option<&'static str> {
    if raw.is_empty() {
        return None;
    }
    let day = raw.trim();
    if day.len() != 10
        || !day.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            _ => c.is_ascii_digit(),
        })
    {
        return Some("date must be YYYY-MM-DD");
    }
    match NaiveDate::parse_from_str(day, "%Y-%m-%d") {
        Ok(parsed) if !day.starts_with("0000") => {
            (parsed > today).then_some("date cannot be in the future")
        }
        _ => Some("date must be a real calendar date"),
    }
}

pub fn fields(input: &Value, today: NaiveDate) -> Result<(&str, Manual<'_>), Failure> {
    let mut errors = Vec::new();
    let platform = string(input, "platform", Some(64), &mut errors);
    let amount = amount(input, &mut errors);
    let currency = string(input, "currency", Some(12), &mut errors);
    let method = string(input, "method", Some(40), &mut errors);
    let date = string(input, "date", None, &mut errors);
    if let Some(reason) = date_error(date, today) {
        let mut error = issue(
            "date",
            &input["date"],
            "value_error",
            &format!("Value error, {reason}"),
        );
        error["ctx"] = json!({"error":{}});
        errors.push(error);
    }
    if !errors.is_empty() {
        return Err(invalid(errors));
    }
    Ok((
        platform,
        Manual {
            amount,
            currency,
            method,
            date,
        },
    ))
}
