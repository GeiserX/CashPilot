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

fn integer(text: &str) -> Result<i64, (&'static str, &'static str)> {
    let value = text.trim();
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    if !whole
        .split('_')
        .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        || fraction.is_empty()
        || !fraction.bytes().all(|c| c == b'0')
    {
        return Err((
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        ));
    }
    let digits = whole.replace('_', "");
    if digits.len() > 4300 {
        return Err((
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        ));
    }
    let n = digits.parse::<i128>().unwrap_or(i128::MAX);
    let signed = if value.starts_with('-') { -n } else { n };
    Ok(signed.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

fn int_field(source: &str, key: &str, value: &Value, errors: &mut Vec<Value>) -> i64 {
    let (kind, msg) = match value {
        Value::String(text) => match integer(text) {
            Ok(n) => return n,
            Err(error) => error,
        },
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

// Given a prefix inside a JSON string, find the opening quote, skipping escaped quotes.
fn before_string(text: &str) -> &str {
    for (i, _) in text.rmatch_indices('"') {
        let prefix = &text[..i];
        let escapes = prefix.len() - prefix.trim_end_matches('\\').len();
        if escapes.is_multiple_of(2) {
            return prefix;
        }
    }
    text
}

// FastAPI reports the JSON decoder's reason and zero-based character position.
// serde_json exposes line and byte column, with the syntax reason only in Display.
fn json_diagnostic(bytes: &[u8], err: serde_json::Error) -> (&'static str, usize) {
    let byte = if err.is_eof() {
        bytes.len()
    } else {
        let line_start = bytes
            .split_inclusive(|b| *b == b'\n')
            .take(err.line().saturating_sub(1))
            .map(<[u8]>::len)
            .sum::<usize>();
        line_start + err.column().saturating_sub(1)
    };
    let before = String::from_utf8_lossy(&bytes[..byte]);
    let prefix = before.trim_end();
    let mut position: &str = &before;
    let diagnostic = err.to_string();
    let reason = diagnostic.split(" at line ").next().unwrap_or_default();
    let message = match reason {
        "key must be a string" => "Expecting property name enclosed in double quotes",
        "EOF while parsing an object" if prefix.ends_with(['{', ',']) => {
            "Expecting property name enclosed in double quotes"
        }
        "EOF while parsing an object"
            if prefix
                .strip_suffix('"')
                .is_some_and(|text| before_string(text).trim_end().ends_with(['{', ','])) =>
        {
            "Expecting ':' delimiter"
        }
        "expected `:`" => "Expecting ':' delimiter",
        "EOF while parsing a list" if prefix.ends_with(['[', ',']) => "Expecting value",
        "EOF while parsing an object"
        | "EOF while parsing a list"
        | "expected `,` or `}`"
        | "expected `,` or `]`" => "Expecting ',' delimiter",
        "trailing characters" => "Extra data",
        "trailing comma" => {
            position = prefix.strip_suffix(',').unwrap_or(prefix);
            if bytes.get(byte) == Some(&b']') {
                "Illegal trailing comma before end of array"
            } else {
                "Illegal trailing comma before end of object"
            }
        }
        "EOF while parsing a string" => {
            position = before_string(&before);
            "Unterminated string starting at"
        }
        "invalid escape" => {
            position = before.strip_suffix('\\').unwrap_or(&before);
            "Invalid \\escape"
        }
        "invalid number" | "EOF while parsing a value" if before.ends_with('-') => {
            position = before.trim_end_matches('-');
            "Expecting value"
        }
        "expected ident" | "EOF while parsing a value" => {
            // serde reports the first mismatched byte of a literal. Python
            // points at its start, even when the literal ends at EOF.
            position = before.trim_end_matches(|c: char| c.is_ascii_alphabetic());
            "Expecting value"
        }
        _ => "Expecting value",
    };
    (message, position.chars().count())
}

fn json_error(bytes: &[u8], err: serde_json::Error) -> Failure {
    let (message, offset) = json_diagnostic(bytes, err);
    invalid(vec![json!({
        "type":"json_invalid", "loc":["body",offset], "msg":"JSON decode error",
        "input":{}, "ctx":{"error":message}
    })])
}

/// Format a request.json() failure like Python's JSONDecodeError. Offsets
/// and columns count Unicode characters, not UTF-8 bytes.
pub fn json_decode_error(bytes: &[u8], err: serde_json::Error) -> String {
    let (message, offset) = json_diagnostic(bytes, err);
    let text = String::from_utf8_lossy(bytes);
    let mut line = 1;
    let mut column = 1;
    for c in text.chars().take(offset) {
        if c == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    format!("{message}: line {line} column {column} (char {offset})")
}

pub async fn body(request: Request) -> Result<Value, Failure> {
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
    let bytes = to_bytes(request.into_body(), 2 * 1024 * 1024)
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
        serde_json::from_slice(&bytes).map_err(|err| json_error(&bytes, err))?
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

pub async fn parse(op: Op, request: Request) -> Result<Value, Failure> {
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
