//! Lenient Python-compatible JSON request body decoding for the live worker HTTP API (§7 #52).
//!
//! Wires `cashpilot_worker_api::lenient_json::parse_python_json` directly into live worker route
//! handlers so `NaN`, `Infinity`, `-Infinity`, float overflow (`1e400`) and lone UTF-16 surrogates
//! match 3.x Python's `json.loads` + Pydantic validation errors rather than failing with
//! `serde_json` syntax errors. Nesting deeper than [`MAX_BODY_DEPTH`] gets 3.x's answer for a
//! body too deep to parse.

use axum::{Json, http::StatusCode};
use cashpilot_worker_api::lenient_json::{PyJson, PyString, parse_python_json};
use serde_json::{Map, Number, Value, json};

pub type ApiError = (StatusCode, Json<Value>);

/// Deepest nesting of arrays and objects a body may have: `serde_json`'s own recursion limit.
/// 3.x's `json.loads` raises `RecursionError` only once its C stack runs out, which on CPython
/// 3.14 and 3.15 is somewhere between about 57,000 and 130,000 levels depending on the
/// platform. Converting, reading and dropping a `serde_json::Value` recurse once per level, so
/// this worker refuses far sooner, with the answer 3.x gives for a body too deep to parse
/// (rust/PLAN.md section 7). No request the dashboard sends nests more than a few levels.
pub const MAX_BODY_DEPTH: usize = 128;

/// Why a body could not be read.
#[derive(Debug)]
pub enum BodyError {
    /// Not JSON: FastAPI's 422 `json_invalid` envelope.
    Invalid(ApiError),
    /// Nested deeper than [`MAX_BODY_DEPTH`]: 3.x's parser would have run out of stack.
    TooDeep,
}

/// Parse a raw HTTP request body using Python 3.x's `json.loads` grammar.
/// Returns FastAPI's exact 422 `json_invalid` envelope on syntax error, and FastAPI's 400
/// "There was an error parsing the body" for a body nested deeper than [`MAX_BODY_DEPTH`].
pub fn parse_body(bytes: &[u8]) -> Result<PyJson, ApiError> {
    parse_body_checked(bytes).map_err(|err| match err {
        BodyError::Invalid(err) => err,
        BodyError::TooDeep => body_parse_error(),
    })
}

/// [`parse_body`] for a route that reads the body by hand (`await request.json()` or
/// `json.loads`), where 3.x's `RecursionError` is no `ValueError` and so is its 500.
pub fn parse_body_checked(bytes: &[u8]) -> Result<PyJson, BodyError> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        BodyError::Invalid(json_invalid(char_position(bytes, err.valid_up_to())))
    })?;
    let parsed = parse_python_json(text)
        .map_err(|err| BodyError::Invalid(json_invalid(char_position(bytes, err.offset))))?;
    if depth(&parsed) > MAX_BODY_DEPTH {
        return Err(BodyError::TooDeep);
    }
    Ok(parsed)
}

/// Python reports a decode error at a character index, never a byte offset.
fn char_position(bytes: &[u8], byte_offset: usize) -> usize {
    bytes[..byte_offset.min(bytes.len())]
        .iter()
        .filter(|&&b| (b & 0xC0) != 0x80)
        .count()
}

/// How deeply arrays and objects nest in `node`, counted without recursion.
fn depth(node: &PyJson) -> usize {
    let mut deepest = 0;
    let mut pending = vec![(node, 0usize)];
    while let Some((node, level)) = pending.pop() {
        let children: Box<dyn Iterator<Item = &PyJson>> = match node {
            PyJson::Array(items) => Box::new(items.iter()),
            PyJson::Object(entries) => Box::new(entries.iter().map(|(_, v)| v)),
            _ => continue,
        };
        deepest = deepest.max(level + 1);
        if deepest > MAX_BODY_DEPTH {
            break;
        }
        pending.extend(children.map(|child| (child, level + 1)));
    }
    deepest
}

/// FastAPI's answer when the body of a model route cannot be parsed at all.
pub fn body_parse_error() -> ApiError {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"detail": "There was an error parsing the body"})),
    )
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
            // Python's dict keeps a repeated key where it first appeared, with its last value,
            // and only that value is validated: an overwritten `NaN` never fails the body.
            let keys: Vec<String> = entries.iter().map(|(k, _)| pystring_to_string(k)).collect();
            let mut last = std::collections::HashMap::new();
            for (idx, key) in keys.iter().enumerate() {
                last.insert(key.as_str(), idx);
            }
            let mut map = Map::new();
            for key in &keys {
                if map.contains_key(key) {
                    continue;
                }
                path.push(Value::String(key.clone()));
                let val = convert_node(&entries[last[key.as_str()]].1, path, strict_finite)?;
                path.pop();
                map.insert(key.clone(), val);
            }
            Ok(Value::Object(map))
        }
    }
}
