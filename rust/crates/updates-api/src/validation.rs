//! FastAPI-style validation for the optional worker query and ImageUpdateSettingsBody.
use super::{
    Failure,
    images::{Mode, Settings},
};
use axum::http::{HeaderMap, StatusCode, header};
use serde_json::{Value, json};

fn invalid(errors: Vec<Value>) -> Failure {
    Failure(StatusCode::UNPROCESSABLE_ENTITY, Value::Array(errors))
}

fn integer(s: &str) -> Option<i64> {
    let s = s.trim();
    let whole = match s.split_once('.') {
        Some((a, b)) if !b.is_empty() && b.bytes().all(|c| c == b'0') => a,
        Some(_) => return None,
        None => s,
    };
    whole.parse().ok()
}

fn parsing(loc: Value, input: &Value) -> Value {
    json!({"type":"int_parsing","loc":loc,"input":input,
        "msg":"Input should be a valid integer, unable to parse string as an integer"})
}

pub fn worker_id(query: &str) -> Result<Option<i64>, Failure> {
    let value = form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k == "worker_id")
        .map(|(_, v)| v)
        .last();
    value
        .map(|s| {
            integer(&s)
                .ok_or_else(|| invalid(vec![parsing(json!(["query", "worker_id"]), &json!(s))]))
        })
        .transpose()
}

fn body(headers: &HeaderMap, bytes: &[u8]) -> Result<Value, Failure> {
    let is_json = headers.get(header::CONTENT_TYPE).is_none_or(|v| {
        let mime = v
            .to_str()
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"))
    });
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else if !is_json {
        json!(String::from_utf8_lossy(bytes))
    } else {
        serde_json::from_slice(bytes).map_err(|e| {
            let offset = if e.is_eof() {
                bytes.len()
            } else {
                bytes
                    .split(|b| *b == b'\n')
                    .take(e.line().saturating_sub(1))
                    .map(|line| line.len() + 1)
                    .sum::<usize>()
                    + e.column().saturating_sub(1)
            };
            invalid(vec![json!({"type":"json_invalid","loc":["body",offset],
                "msg":"JSON decode error","input":{},"ctx":{"error":e.to_string()}})])
        })?
    };
    if value.is_null() {
        return Err(invalid(vec![
            json!({"type":"missing","loc":["body"],"msg":"Field required","input":null}),
        ]));
    }
    if !value.is_object() {
        return Err(invalid(vec![
            json!({"type":"model_attributes_type","loc":["body"],"input":value,
            "msg":"Input should be a valid dictionary or object to extract fields from"}),
        ]));
    }
    Ok(value)
}

fn literal(loc: Value, input: &Value) -> Value {
    json!({"type":"literal_error","loc":loc,"input":input,
        "msg":"Input should be 'off', 'notify' or 'auto'","ctx":{"expected":"'off', 'notify' or 'auto'"}})
}

fn hour(value: &Value) -> Result<u8, Value> {
    let loc = json!(["body", "hour"]);
    let n = match value {
        Value::Bool(b) => return Ok(u8::from(*b)),
        Value::String(s) => integer(s).ok_or_else(|| parsing(loc.clone(), value))?,
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or_default();
            if x.fract() != 0.0 {
                return Err(json!({"type":"int_from_float","loc":loc,"input":value,
                    "msg":"Input should be a valid integer, got a number with a fractional part"}));
            }
            x as i64
        }
        _ => {
            return Err(
                json!({"type":"int_type","loc":loc,"input":value,"msg":"Input should be a valid integer"}),
            );
        }
    };
    if n < 0 {
        Err(
            json!({"type":"greater_than_equal","loc":loc,"input":value,"ctx":{"ge":0},
            "msg":"Input should be greater than or equal to 0"}),
        )
    } else if n > 23 {
        Err(
            json!({"type":"less_than_equal","loc":loc,"input":value,"ctx":{"le":23},
            "msg":"Input should be less than or equal to 23"}),
        )
    } else {
        Ok(n as u8)
    }
}

pub fn settings(headers: &HeaderMap, bytes: &[u8]) -> Result<Settings, Failure> {
    let data = body(headers, bytes)?;
    let mut errors = Vec::new();
    let missing = |key: &str| json!({"type":"missing","loc":["body",key],"input":data,"msg":"Field required"});
    match data.get("mode") {
        None => errors.push(missing("mode")),
        Some(v) if Mode::parse(v).is_none() => errors.push(literal(json!(["body", "mode"]), v)),
        _ => {}
    }
    let mut settings = Settings::parse(&data);
    match data.get("hour").map(hour) {
        None => errors.push(missing("hour")),
        Some(Err(e)) => errors.push(e),
        Some(Ok(h)) => settings.hour = h,
    }
    for field in ["workers", "services"] {
        let Some(entries) = data.get(field) else {
            continue;
        };
        if let Some(entries) = entries.as_object() {
            for (key, v) in entries {
                if !v.is_null() && Mode::parse(v).is_none() {
                    errors.push(literal(json!(["body", field, key]), v));
                }
            }
        } else {
            errors.push(
                json!({"type":"dict_type","loc":["body",field],"input":entries,
                "msg":"Input should be a valid dictionary"}),
            );
        }
    }
    if !errors.is_empty() {
        return Err(invalid(errors));
    }
    settings.offer = None;
    settings.last_run = None;
    Ok(settings)
}
