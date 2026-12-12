use super::{Failure, Op};
use axum::{
    body::to_bytes,
    extract::Request,
    http::{StatusCode, header},
};
use serde_json::{Value, json};

fn invalid(errors: Vec<Value>) -> Failure {
    Failure(StatusCode::UNPROCESSABLE_ENTITY, Value::Array(errors))
}

fn integer(text: &str) -> Option<i64> {
    let value = text.trim();
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    if !whole
        .split('_')
        .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        || fraction.is_empty()
        || !fraction.bytes().all(|c| c == b'0')
    {
        return None;
    }
    let digits = whole.replace('_', "");
    let n = digits.parse::<i128>().unwrap_or(i128::MAX);
    let signed = if value.starts_with('-') { -n } else { n };
    Some(signed.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

fn int_field(source: &str, key: &str, value: &Value, errors: &mut Vec<Value>) -> i64 {
    let (kind, msg) = match value {
        Value::String(text) => {
            if let Some(n) = integer(text) {
                return n;
            }
            (
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            )
        }
        Value::Bool(b) => return i64::from(*b),
        Value::Number(n) => {
            if let Some(n) = n.as_i64() {
                return n;
            }
            if let Some(f) = n.as_f64().filter(|f| f.fract() == 0.0) {
                return f as i64;
            }
            (
                "int_from_float",
                "Input should be a valid integer, got a number with a fractional part",
            )
        }
        _ => ("int_type", "Input should be a valid integer"),
    };
    errors.push(json!({"type":kind, "loc":[source,key], "msg":msg, "input":value}));
    0
}

async fn body(request: Request) -> Result<Value, Failure> {
    let is_json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .is_none_or(|header| {
            let mime = header
                .to_str()
                .unwrap_or_default()
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            mime == "application/json"
                || (mime.starts_with("application/") && mime.ends_with("+json"))
        });
    let bytes = to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| {
            Failure(
                StatusCode::BAD_REQUEST,
                json!("There was an error parsing the body"),
            )
        })?;
    let input: Value = if bytes.is_empty() {
        Value::Null
    } else if !is_json {
        json!(String::from_utf8_lossy(&bytes))
    } else {
        serde_json::from_slice(&bytes).map_err(|err| {
            let offset = if err.is_eof() {
                bytes.len()
            } else {
                bytes
                    .split(|b| *b == b'\n')
                    .take(err.line().saturating_sub(1))
                    .map(|line| line.len() + 1)
                    .sum::<usize>()
                    + err.column().saturating_sub(1)
            };
            invalid(vec![
                json!({"type":"json_invalid", "loc":["body",offset], "msg":"JSON decode error",
                "input":{}, "ctx":{"error":err.to_string()}}),
            ])
        })?
    };
    if input.is_object() {
        return Ok(input);
    }
    let (kind, msg) = if input.is_null() {
        ("missing", "Field required")
    } else {
        (
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        )
    };
    Err(invalid(vec![
        json!({"type":kind, "loc":["body"], "msg":msg, "input":input}),
    ]))
}

pub(super) async fn parse(op: Op, request: Request) -> Result<Value, Failure> {
    let mut errors = vec![];
    let field = match op {
        Op::Auto => "enabled",
        Op::Act => "action",
        Op::Mark => "result",
        Op::Log => {
            let axum::extract::Query(params) =
                axum::extract::Query::<Vec<(String, String)>>::try_from_uri(request.uri())
                    .map_err(|_| invalid(vec![]))?;
            let limit = params
                .into_iter()
                .rev()
                .find(|(k, _)| k == "limit")
                .map_or(50, |(_, v)| {
                    int_field("query", "limit", &json!(v), &mut errors)
                });
            return if errors.is_empty() {
                Ok(json!({"limit":limit}))
            } else {
                Err(invalid(errors))
            };
        }
        _ => return Ok(Value::Null),
    };
    let mut input = body(request).await?;
    let error = match input.get(field) {
        None => Some(("missing", "Field required", &input)),
        Some(v) if field == "enabled" && !v.is_boolean() => {
            Some(("bool_type", "Input should be a valid boolean", v))
        }
        Some(v) if field != "enabled" && !v.is_string() => {
            Some(("string_type", "Input should be a valid string", v))
        }
        _ => None,
    };
    if let Some((kind, msg, v)) = error {
        errors.push(json!({"type":kind,"loc":["body",field],"msg":msg,"input":v}));
    }
    if matches!(op, Op::Act) {
        if !input["days"].is_null() {
            input["days"] = json!(int_field("body", "days", &input["days"], &mut errors));
        }
        if !input["occurrence"].is_null() && !input["occurrence"].is_string() {
            errors.push(json!({"type":"string_type","loc":["body","occurrence"],"msg":"Input should be a valid string","input":input["occurrence"]}));
        }
    }
    if errors.is_empty() {
        Ok(input)
    } else {
        Err(invalid(errors))
    }
}
