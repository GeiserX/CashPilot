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
    let text = std::str::from_utf8(bytes)
        .map_err(|err| BodyError::Invalid(json_invalid(char_position(bytes, err.valid_up_to()))))?;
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

/// Field shape of a 3.x Pydantic model, so `NonFinite` numbers in ignored fields are
/// discarded (matching Pydantic `extra="ignore"`) while consumed fields report 3.x's
/// exact validation error type (`finite_number`, `string_type`, `bool_type`, etc.).
#[derive(Clone, Copy)]
pub enum JsonShape {
    Int,
    String,
    Bool,
    Literal(&'static [&'static str]),
    Array(&'static JsonShape),
    Map(&'static JsonShape),
    Object(&'static [(&'static str, JsonShape)]),
    PortBinding,
}

const STRING_SHAPE: JsonShape = JsonShape::String;
const STRING_MAP_SHAPE: JsonShape = JsonShape::Map(&STRING_SHAPE);
const PORT_BINDING_SHAPE: JsonShape = JsonShape::PortBinding;

pub const BACKUP_SHAPE: JsonShape = JsonShape::Object(&[
    ("passphrase", JsonShape::String),
    ("recipient_public_key", JsonShape::String),
]);

pub const VERIFY_SHAPE: JsonShape = JsonShape::Object(&[
    ("passphrase", JsonShape::String),
    ("recipient_public_key", JsonShape::String),
    ("bundle_b64", JsonShape::String),
    ("recipient_private_key", JsonShape::String),
]);

const RESOURCE_SPEC_FIELDS: &[(&str, JsonShape)] = &[
    ("mem_limit", JsonShape::String),
    ("mem_reservation", JsonShape::String),
    ("oom_score_adj", JsonShape::Int),
    ("cpu_shares", JsonShape::Int),
];

const WALLET_SEED_FIELDS: &[(&str, JsonShape)] = &[
    (
        "mode",
        JsonShape::Literal(&["generate", "import", "migrate", "keep"]),
    ),
    ("phrase", JsonShape::String),
];

const DEPLOY_SPEC_FIELDS: &[(&str, JsonShape)] = &[
    ("image", JsonShape::String),
    ("env", JsonShape::Map(&STRING_SHAPE)),
    ("ports", JsonShape::Map(&PORT_BINDING_SHAPE)),
    ("volumes", JsonShape::Map(&STRING_MAP_SHAPE)),
    ("moved_mounts", JsonShape::Array(&STRING_SHAPE)),
    ("network_mode", JsonShape::String),
    ("cap_add", JsonShape::Array(&STRING_SHAPE)),
    ("devices", JsonShape::Array(&STRING_SHAPE)),
    ("privileged", JsonShape::Bool),
    ("command", JsonShape::String),
    ("hostname", JsonShape::String),
    ("labels", JsonShape::Map(&STRING_SHAPE)),
    ("resources", JsonShape::Object(RESOURCE_SPEC_FIELDS)),
    ("runtime", JsonShape::String),
    ("runtime_choice", JsonShape::String),
    ("instance", JsonShape::Int),
    ("approval", JsonShape::String),
    ("route_approval", JsonShape::String),
    ("wallet_seed", JsonShape::Object(WALLET_SEED_FIELDS)),
    ("settle_seconds", JsonShape::Int),
    ("expect_image", JsonShape::String),
];

pub const DEPLOY_SHAPE: JsonShape = JsonShape::Object(DEPLOY_SPEC_FIELDS);

pub const CHECKED_DEPLOY_SHAPE: JsonShape = JsonShape::Object(&[
    ("image", JsonShape::String),
    ("env", JsonShape::Map(&STRING_SHAPE)),
    ("ports", JsonShape::Map(&PORT_BINDING_SHAPE)),
    ("volumes", JsonShape::Map(&STRING_MAP_SHAPE)),
    ("moved_mounts", JsonShape::Array(&STRING_SHAPE)),
    ("network_mode", JsonShape::String),
    ("cap_add", JsonShape::Array(&STRING_SHAPE)),
    ("devices", JsonShape::Array(&STRING_SHAPE)),
    ("privileged", JsonShape::Bool),
    ("command", JsonShape::String),
    ("hostname", JsonShape::String),
    ("labels", JsonShape::Map(&STRING_SHAPE)),
    ("resources", JsonShape::Object(RESOURCE_SPEC_FIELDS)),
    ("runtime", JsonShape::String),
    ("runtime_choice", JsonShape::String),
    ("instance", JsonShape::Int),
    ("approval", JsonShape::String),
    ("route_approval", JsonShape::String),
    ("wallet_seed", JsonShape::Object(WALLET_SEED_FIELDS)),
    ("settle_seconds", JsonShape::Int),
    ("expect_image", JsonShape::String),
    ("expected_container", JsonShape::String),
    ("replace_existing", JsonShape::Bool),
]);

pub const RESTORE_SHAPE: JsonShape = JsonShape::Object(&[
    ("bundle_b64", JsonShape::String),
    ("passphrase", JsonShape::String),
    ("approval", JsonShape::String),
    ("image", JsonShape::String),
    ("env", JsonShape::Map(&STRING_SHAPE)),
    ("ports", JsonShape::Map(&PORT_BINDING_SHAPE)),
    ("volumes", JsonShape::Map(&STRING_MAP_SHAPE)),
    ("moved_mounts", JsonShape::Array(&STRING_SHAPE)),
    ("network_mode", JsonShape::String),
    ("cap_add", JsonShape::Array(&STRING_SHAPE)),
    ("devices", JsonShape::Array(&STRING_SHAPE)),
    ("privileged", JsonShape::Bool),
    ("command", JsonShape::String),
    ("hostname", JsonShape::String),
    ("labels", JsonShape::Map(&STRING_SHAPE)),
    ("resources", JsonShape::Object(RESOURCE_SPEC_FIELDS)),
    ("runtime", JsonShape::String),
    ("runtime_choice", JsonShape::String),
    ("instance", JsonShape::Int),
    ("route_approval", JsonShape::String),
    ("wallet_seed", JsonShape::Object(WALLET_SEED_FIELDS)),
    ("settle_seconds", JsonShape::Int),
    ("expect_image", JsonShape::String),
]);

const PROXY_SPEC_FIELDS: &[(&str, JsonShape)] = &[
    ("kind", JsonShape::String),
    ("host", JsonShape::String),
    ("port", JsonShape::Int),
    ("username", JsonShape::String),
    ("password", JsonShape::String),
    ("auth_key", JsonShape::String),
    ("exit_node", JsonShape::String),
    ("login_server", JsonShape::String),
    ("wg_config", JsonShape::String),
];

pub const PROXY_TEST_SHAPE: JsonShape =
    JsonShape::Object(&[("proxy", JsonShape::Object(PROXY_SPEC_FIELDS))]);

pub const PROXIED_DEPLOY_SHAPE: JsonShape = JsonShape::Object(&[
    ("expected_container", JsonShape::String),
    ("earner", JsonShape::Object(DEPLOY_SPEC_FIELDS)),
    ("proxy", JsonShape::Object(PROXY_SPEC_FIELDS)),
    ("routed", JsonShape::Bool),
    ("only_if_running", JsonShape::Bool),
    ("acknowledged", JsonShape::Array(&STRING_SHAPE)),
]);

pub const PROXIED_START_SHAPE: JsonShape = JsonShape::Object(&[
    ("proxy", JsonShape::Object(PROXY_SPEC_FIELDS)),
    ("expected_container", JsonShape::String),
    ("expected_containers", JsonShape::Map(&STRING_SHAPE)),
    ("group_approval", JsonShape::String),
    ("unless_tripped", JsonShape::Bool),
]);

pub const PROXIED_RESTART_SHAPE: JsonShape =
    JsonShape::Object(&[("report_stopped", JsonShape::Bool)]);

/// Convert a `PyJson` tree into `serde_json::Value` according to a 3.x model shape:
/// extra object fields are ignored (even if they hold `NonFinite` numbers), and
/// `NonFinite` numbers in consumed fields report 3.x's validation error for that field.
pub fn pyjson_to_value_for_shape(node: &PyJson, shape: &JsonShape) -> Result<Value, ApiError> {
    let mut path = vec![Value::String("body".to_owned())];
    convert_shaped(node, shape, &mut path)
}

/// Convert a `PyJson` tree into `serde_json::Value` lossily (converting `NonFinite` to `Null`
/// and lone surrogates via replacement char), for routes like `POST /api/isolation` that accept
/// any valid Python JSON document and inspect only specific fields.
pub fn pyjson_to_value_lossy(node: &PyJson) -> Value {
    convert_lossy(node)
}

fn pystring_to_string(s: &PyString) -> String {
    match s {
        PyString::Utf8(u) => u.clone(),
        PyString::Wtf16(units) => String::from_utf16_lossy(units),
    }
}

fn nonfinite_error(shape: &JsonShape, path: &[Value]) -> ApiError {
    let loc = Value::Array(path.to_vec());
    match shape {
        JsonShape::Int | JsonShape::PortBinding => {
            validation_error(loc, "finite_number", "Input should be a finite number")
        }
        JsonShape::String => validation_error(loc, "string_type", "Input should be a valid string"),
        JsonShape::Bool => validation_error(loc, "bool_type", "Input should be a valid boolean"),
        JsonShape::Literal(allowed) => {
            let msg = if allowed.len() >= 2 {
                let head = allowed[..allowed.len() - 1]
                    .iter()
                    .map(|v| format!("\x27{v}\x27"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "Input should be {head} or \x27{}\x27",
                    allowed[allowed.len() - 1]
                )
            } else {
                "Input should be a valid literal".to_owned()
            };
            validation_error(loc, "literal_error", &msg)
        }
        JsonShape::Array(_) => validation_error(loc, "list_type", "Input should be a valid list"),
        JsonShape::Map(_) => {
            validation_error(loc, "dict_type", "Input should be a valid dictionary")
        }
        JsonShape::Object(_) => validation_error(
            loc,
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ),
    }
}

fn dedup_object_entries(entries: &[(PyString, PyJson)]) -> Vec<(String, &PyJson)> {
    let mut dedup: Vec<(String, &PyJson)> = Vec::with_capacity(entries.len());
    let mut index: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(entries.len());
    for (k, v) in entries {
        let key = pystring_to_string(k);
        if let Some(&pos) = index.get(&key) {
            dedup[pos].1 = v;
        } else {
            let pos = dedup.len();
            index.insert(key.clone(), pos);
            dedup.push((key, v));
        }
    }
    dedup
}

fn convert_lossy(node: &PyJson) -> Value {
    match node {
        PyJson::Null => Value::Null,
        PyJson::Bool(b) => Value::Bool(*b),
        PyJson::Int(digits) => {
            if let Ok(i) = digits.parse::<i64>() {
                Value::Number(Number::from(i))
            } else if let Ok(u) = digits.parse::<u64>() {
                Value::Number(Number::from(u))
            } else if let Ok(f) = digits.parse::<f64>()
                && f.is_finite()
                && let Some(n) = Number::from_f64(f)
            {
                Value::Number(n)
            } else {
                Value::String(digits.clone())
            }
        }
        PyJson::Float(f) => Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        PyJson::NonFinite(_) => Value::Null,
        PyJson::String(s) => Value::String(pystring_to_string(s)),
        PyJson::Array(items) => Value::Array(items.iter().map(convert_lossy).collect()),
        PyJson::Object(entries) => {
            let dedup = dedup_object_entries(entries);
            let mut map = Map::with_capacity(dedup.len());
            for (key, v) in dedup {
                map.insert(key, convert_lossy(v));
            }
            Value::Object(map)
        }
    }
}

fn convert_shaped(
    node: &PyJson,
    shape: &JsonShape,
    path: &mut Vec<Value>,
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
            } else {
                Err(nonfinite_error(shape, path))
            }
        }
        PyJson::Float(f) => {
            if let Some(n) = Number::from_f64(*f) {
                Ok(Value::Number(n))
            } else {
                Err(nonfinite_error(shape, path))
            }
        }
        PyJson::NonFinite(_) => Err(nonfinite_error(shape, path)),
        PyJson::String(s) => Ok(Value::String(pystring_to_string(s))),
        PyJson::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                path.push(Value::Number(Number::from(idx)));
                let val = match shape {
                    JsonShape::Array(elem) => convert_shaped(item, elem, path)?,
                    JsonShape::PortBinding => convert_port_binding_elem(item, idx, path)?,
                    _ => convert_lossy(item),
                };
                path.pop();
                out.push(val);
            }
            Ok(Value::Array(out))
        }
        PyJson::Object(entries) => {
            // Python `json.loads` builds a dict where the last duplicate key wins,
            // and only that value is validated: an overwritten `NaN` never fails the body.
            let dedup = dedup_object_entries(entries);
            let mut map = Map::with_capacity(dedup.len());
            match shape {
                JsonShape::Object(fields) => {
                    for (key, v) in dedup {
                        if let Some((_, field_shape)) = fields.iter().find(|(name, _)| *name == key)
                        {
                            path.push(Value::String(key.clone()));
                            let val = convert_shaped(v, field_shape, path)?;
                            path.pop();
                            map.insert(key, val);
                        }
                    }
                }
                JsonShape::Map(val_shape) => {
                    for (key, v) in dedup {
                        path.push(Value::String(key.clone()));
                        let val = convert_shaped(v, val_shape, path)?;
                        path.pop();
                        map.insert(key, val);
                    }
                }
                _ => {
                    for (key, v) in dedup {
                        map.insert(key, convert_lossy(v));
                    }
                }
            }
            Ok(Value::Object(map))
        }
    }
}

fn convert_port_binding_elem(
    item: &PyJson,
    idx: usize,
    path: &mut Vec<Value>,
) -> Result<Value, ApiError> {
    match item {
        // Tuple `(host, port)`: index 0 is str, index 1 is int.
        PyJson::Array(_) => convert_shaped(item, &JsonShape::PortBinding, path),
        _ if idx == 1 => convert_shaped(item, &JsonShape::Int, path),
        _ => convert_shaped(item, &JsonShape::String, path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    #[tokio::test]
    async fn huge_integer_in_string_field_returns_422_string_type() {
        let huge = "9".repeat(400);
        let raw = format!("{{\"passphrase\": {huge}}}");
        let parsed = parse_body(raw.as_bytes()).expect("valid JSON");
        let err = pyjson_to_value_for_shape(&parsed, &BACKUP_SHAPE)
            .expect_err("400-digit integer must not be accepted as a string passphrase");
        let resp = err.into_response();
        assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["detail"][0]["type"], "string_type", "{body}");
        assert_eq!(body["detail"][0]["loc"], json!(["body", "passphrase"]), "{body}");
        assert!(
            !String::from_utf8_lossy(&bytes).contains(&huge),
            "422 body must not echo passphrase value"
        );
    }

    #[test]
    fn duplicate_key_dedup_is_linear_and_last_wins() {
        let mut raw = String::from("{");
        for i in 0..25_000 {
            raw.push_str(&format!("\"k{i}\":{i},"));
        }
        raw.push_str("\"k0\":999,\"passphrase\":\"first\",\"passphrase\":\"second\"}");
        let parsed = parse_body(raw.as_bytes()).expect("valid JSON");

        let t0 = std::time::Instant::now();
        let shaped = pyjson_to_value_for_shape(&parsed, &BACKUP_SHAPE).expect("shaped ok");
        let lossy = pyjson_to_value_lossy(&parsed);
        let elapsed = t0.elapsed();

        assert_eq!(shaped["passphrase"], "second");
        assert_eq!(lossy["k0"], 999);
        assert_eq!(lossy["passphrase"], "second");
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "duplicate-key dedup took {elapsed:?} for 25,000 keys (expected linear < 500ms)"
        );
    }
}
