//! Lenient Python-compatible JSON request body decoding for the live worker HTTP API (§7 #52).
//!
//! Wires `cashpilot_worker_api::lenient_json::parse_python_json` directly into live worker route
//! handlers so `NaN`, `Infinity`, `-Infinity`, float overflow (`1e400`), lone UTF-16 surrogates,
//! and deep nesting (> 128 levels) match 3.x Python's `json.loads` + Pydantic validation errors
//! rather than failing with `serde_json` syntax/recursion errors.

use axum::{Json, http::StatusCode};
use cashpilot_worker_api::lenient_json::{PyJson, PyString, parse_python_json};
use serde_json::{Map, Number, Value, json};

pub type ApiError = (StatusCode, Json<Value>);

/// Parse a raw HTTP request body using Python 3.x's `json.loads` grammar.
/// Returns FastAPI's exact 422 `json_invalid` envelope on syntax error.
pub fn parse_body(bytes: &[u8]) -> Result<PyJson, ApiError> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        let pos = bytes[..err.valid_up_to()]
            .iter()
            .filter(|&&b| (b & 0xC0) != 0x80)
            .count();
        json_invalid(pos)
    })?;
    parse_python_json(text).map_err(|err| json_invalid(err.offset))
}

/// Parse an optional JSON body: empty body returns `Ok(None)`, non-empty body parses with
/// `parse_python_json`.
pub fn parse_optional_body(bytes: &[u8]) -> Result<Option<PyJson>, ApiError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    parse_body(bytes).map(Some)
}

pub fn json_invalid(position: usize) -> ApiError {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "detail": [{
                "loc": ["body", position],
                "type": "json_invalid",
                "msg": "JSON decode error"
            }]
        })),
    )
}

pub fn validation_error(loc: Value, kind: &str, msg: &str) -> ApiError {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "detail": [{
                "loc": loc,
                "type": kind,
                "msg": msg
            }]
        })),
    )
}

/// Convert a `PyJson` tree into `serde_json::Value` strictly, rejecting `NonFinite` numbers
/// with FastAPI/Pydantic's `finite_number` 422 error at the exact field path.
pub fn pyjson_to_value_strict(node: &PyJson) -> Result<Value, ApiError> {
    let mut path = vec![Value::String("body".to_owned())];
    convert_node(node, &mut path, true)
}

/// Convert a `PyJson` tree into `serde_json::Value` lossily (converting `NonFinite` to `Null`
/// and lone surrogates via replacement char), for routes like `POST /api/isolation` that accept
/// any valid Python JSON document and inspect only specific fields.
pub fn pyjson_to_value_lossy(node: &PyJson) -> Value {
    let mut path = vec![Value::String("body".to_owned())];
    convert_node(node, &mut path, false).unwrap_or(Value::Null)
}

fn pystring_to_string(s: &PyString) -> String {
    match s {
        PyString::Utf8(u) => u.clone(),
        PyString::Wtf16(units) => String::from_utf16_lossy(units),
    }
}

fn convert_node(
    node: &PyJson,
    path: &mut Vec<Value>,
    strict_finite: bool,
) -> Result<Value, ApiError> {
    match node {
        PyJson::Null => Ok(Value::Null),
        PyJson::Bool(b) => Ok(Value::Bool(*b)),
        PyJson::Int(digits) => {
            if let Ok(i) = digits.parse::<i64>() {
                Ok(Value::Number(Number::from(i)))
            } else if let Ok(u) = digits.parse::<u64>() {
                Ok(Value::Number(Number::from(u)))
            } else if let Ok(f) = digits.parse::<f64>()
                && f.is_finite()
                && let Some(n) = Number::from_f64(f)
            {
                Ok(Value::Number(n))
            } else if strict_finite {
                Err(validation_error(
                    Value::Array(path.clone()),
                    "finite_number",
                    "Input should be a finite number",
                ))
            } else {
                Ok(Value::String(digits.clone()))
            }
        }
        PyJson::Float(f) => {
            if let Some(n) = Number::from_f64(*f) {
                Ok(Value::Number(n))
            } else if strict_finite {
                Err(validation_error(
                    Value::Array(path.clone()),
                    "finite_number",
                    "Input should be a finite number",
                ))
            } else {
                Ok(Value::Null)
            }
        }
        PyJson::NonFinite(_) => {
            if strict_finite {
                Err(validation_error(
                    Value::Array(path.clone()),
                    "finite_number",
                    "Input should be a finite number",
                ))
            } else {
                Ok(Value::Null)
            }
        }
        PyJson::String(s) => Ok(Value::String(pystring_to_string(s))),
        PyJson::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                path.push(Value::Number(Number::from(idx)));
                let val = convert_node(item, path, strict_finite)?;
                path.pop();
                out.push(val);
            }
            Ok(Value::Array(out))
        }
        PyJson::Object(entries) => {
            let mut map = Map::new();
            for (k, v) in entries {
                let key = pystring_to_string(k);
                path.push(Value::String(key.clone()));
                let val = convert_node(v, path, strict_finite)?;
                path.pop();
                map.insert(key, val);
            }
            Ok(Value::Object(map))
        }
    }
}
