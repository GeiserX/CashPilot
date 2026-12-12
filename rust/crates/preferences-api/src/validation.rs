use axum::http::{HeaderMap, StatusCode, header};
use cashpilot_i18n::{LANGUAGES, supported};
use serde_json::{Value, json};

use super::{Failure, PreferencesUpdate};

// app/themes.json at c3c833f4, in picker order.
const THEMES: [&str; 5] = ["classic", "dark", "light", "sunrise", "warm"];

fn invalid(errors: Vec<Value>) -> Failure {
    Failure(StatusCode::UNPROCESSABLE_ENTITY, Value::Array(errors))
}

pub(super) fn body(headers: &HeaderMap, bytes: &[u8]) -> Result<Value, Failure> {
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
    // FastAPI distinguishes a missing body from an explicit JSON null.
    if bytes.is_empty() {
        return Err(invalid(vec![json!({
            "type":"missing", "loc":["body"], "msg":"Field required", "input":null
        })]));
    }
    let input: Value = if !is_json {
        Value::String(String::from_utf8_lossy(bytes).into_owned())
    } else {
        serde_json::from_slice(bytes).map_err(|error| {
            let offset = if error.is_eof() {
                bytes.len()
            } else {
                bytes
                    .split(|b| *b == b'\n')
                    .take(error.line().saturating_sub(1))
                    .map(|line| line.len() + 1)
                    .sum::<usize>()
                    + error.column().saturating_sub(1)
            };
            invalid(vec![json!({
                "type":"json_invalid", "loc":["body", offset], "msg":"JSON decode error",
                "input":{}, "ctx":{"error":error.to_string()}
            })])
        })?
    };
    if !input.is_object() {
        return Err(invalid(vec![json!({
            "type":"model_attributes_type", "loc":["body"], "input":input,
            "msg":"Input should be a valid dictionary or object to extract fields from"
        })]));
    }
    Ok(input)
}

fn string<'a>(input: &'a Value, field: &str, errors: &mut Vec<Value>) -> Option<&'a str> {
    let value = &input[field];
    if !value.is_null() && !value.is_string() {
        errors.push(json!({
            "type":"string_type", "loc":["body", field], "input":value,
            "msg":"Input should be a valid string"
        }));
    }
    value.as_str()
}

// PreferencesUpdate uses Pydantic's non-strict optional bool.
fn completed(value: &Value, errors: &mut Vec<Value>) -> Option<bool> {
    let (kind, msg) = match value {
        Value::Null => return None,
        Value::Bool(flag) => return Some(*flag),
        Value::Number(n) if n.as_f64() == Some(1.0) => return Some(true),
        Value::Number(n) if n.as_f64() == Some(0.0) => return Some(false),
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "t" | "yes" | "y" => return Some(true),
            "0" | "false" | "off" | "f" | "no" | "n" => return Some(false),
            _ => (
                "bool_parsing",
                "Input should be a valid boolean, unable to interpret input",
            ),
        },
        Value::Number(n) if n.as_f64().is_some_and(|v| v.fract() == 0.0) => (
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        ),
        _ => ("bool_type", "Input should be a valid boolean"),
    };
    errors.push(json!({
        "type":kind, "loc":["body", "setup_completed"], "msg":msg, "input":value
    }));
    None
}

pub(super) fn update(input: &Value) -> Result<PreferencesUpdate<'_>, Failure> {
    // Report all field errors in model order before handler-level checks.
    let mut errors = Vec::new();
    let patch = PreferencesUpdate {
        setup_mode: string(input, "setup_mode", &mut errors),
        selected_categories: string(input, "selected_categories", &mut errors),
        timezone: string(input, "timezone", &mut errors),
        setup_completed: completed(&input["setup_completed"], &mut errors),
        theme: string(input, "theme", &mut errors),
        language: string(input, "language", &mut errors),
    };
    if !errors.is_empty() {
        return Err(invalid(errors));
    }
    if !matches!(
        patch.setup_mode,
        None | Some("fresh" | "monitoring" | "mixed")
    ) {
        return Err(Failure::bad_request(
            "setup_mode must be fresh, monitoring, or mixed",
        ));
    }
    if patch.theme.is_some_and(|theme| !THEMES.contains(&theme)) {
        return Err(Failure::bad_request(format!(
            "theme must be one of: {}",
            THEMES.join(", ")
        )));
    }
    if patch
        .language
        .is_some_and(|code| code != "auto" && supported(code).is_none())
    {
        let choices = LANGUAGES.map(|(code, _)| code).join(", ");
        return Err(Failure::bad_request(format!(
            "language must be auto or one of: {choices}"
        )));
    }
    Ok(patch)
}
