use super::{AUDIT, Action, CONTAINER, Failure, REFRESH, SETTINGS, SUMMARY};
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

fn boolean(value: &Value, errors: &mut Vec<Value>) -> bool {
    let parsing = (
        "bool_parsing",
        "Input should be a valid boolean, unable to interpret input",
    );
    let (kind, message) = match value {
        Value::Bool(b) => return *b,
        Value::Number(n) if n.as_f64() == Some(1.0) => return true,
        Value::Number(n) if n.as_f64() == Some(0.0) => return false,
        Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0) => parsing,
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" | "y" | "t" => return true,
            "false" | "0" | "no" | "off" | "n" | "f" => return false,
            _ => parsing,
        },
        _ => ("bool_type", "Input should be a valid boolean"),
    };
    errors.push(json!({"type":kind, "loc":["body","enabled"], "msg":message, "input":value}));
    false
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

pub(super) async fn parse(request: Request) -> Result<Action, Failure> {
    let mut errors = Vec::new();
    let path = request.uri().path();
    let action = match path {
        REFRESH => Action::Refresh,
        AUDIT | SUMMARY | CONTAINER => {
            let mut params = serde_json::Map::new();
            for (name, value) in
                form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
            {
                params.insert(name.into_owned(), Value::String(value.into_owned()));
            }
            let mut get = |key: &str, default| {
                params
                    .get(key)
                    .map_or(default, |value| int_field("query", key, value, &mut errors))
            };
            match path {
                AUDIT => Action::Audit(get("limit", 100)),
                SUMMARY => Action::Summary(get("days", 1)),
                _ => Action::Container(
                    get("worker_id", 0),
                    params
                        .get("container")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    get("days", 1),
                ),
            }
        }
        _ => {
            let settings = path == SETTINGS;
            let input = body(request).await?;
            let missing = |key: &str| json!({"type":"missing", "loc":["body",key], "msg":"Field required", "input":input});
            let id = if let Some(value) = input.get("worker_id") {
                int_field("body", "worker_id", value, &mut errors)
            } else {
                errors.push(missing("worker_id"));
                0
            };
            if settings {
                let enabled = if let Some(value) = input.get("enabled") {
                    boolean(value, &mut errors)
                } else {
                    errors.push(missing("enabled"));
                    false
                };
                Action::Settings(id, enabled)
            } else {
                Action::Delete(id)
            }
        }
    };
    if errors.is_empty() {
        Ok(action)
    } else {
        Err(invalid(errors))
    }
}
