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

/// Field metadata in a 3.x Pydantic model shape.
#[derive(Clone, Copy)]
pub struct FieldSpec {
    pub name: &'static str,
    pub shape: JsonShape,
    pub required: bool,
    pub nullable: bool,
}

const fn req(name: &'static str, shape: JsonShape) -> FieldSpec {
    FieldSpec {
        name,
        shape,
        required: true,
        nullable: false,
    }
}

const fn opt(name: &'static str, shape: JsonShape) -> FieldSpec {
    FieldSpec {
        name,
        shape,
        required: false,
        nullable: false,
    }
}

const fn opt_null(name: &'static str, shape: JsonShape) -> FieldSpec {
    FieldSpec {
        name,
        shape,
        required: false,
        nullable: true,
    }
}

/// Field shape of a 3.x Pydantic model, so extra fields are ignored (even when they hold
/// `NonFinite` numbers) while consumed fields report 3.x's exact validation error types.
#[derive(Clone, Copy)]
pub enum JsonShape {
    Int,
    IntRange(i64, i64),
    String,
    ExpectImage,
    Bool,
    StrictBool,
    Literal(&'static [&'static str]),
    Array(&'static JsonShape),
    Map(&'static JsonShape),
    Object(&'static [FieldSpec]),
    PortBinding,
}

const STRING_SHAPE: JsonShape = JsonShape::String;
const STRING_MAP_SHAPE: JsonShape = JsonShape::Map(&STRING_SHAPE);
const PORT_BINDING_SHAPE: JsonShape = JsonShape::PortBinding;

pub const BACKUP_SHAPE: JsonShape = JsonShape::Object(&[
    opt_null("passphrase", JsonShape::String),
    opt_null("recipient_public_key", JsonShape::String),
]);

pub const VERIFY_SHAPE: JsonShape = JsonShape::Object(&[
    opt_null("passphrase", JsonShape::String),
    opt_null("recipient_public_key", JsonShape::String),
    opt("bundle_b64", JsonShape::String),
    opt_null("recipient_private_key", JsonShape::String),
]);

const RESOURCE_SPEC_FIELDS: &[FieldSpec] = &[
    opt_null("mem_limit", JsonShape::String),
    opt_null("mem_reservation", JsonShape::String),
    opt_null("oom_score_adj", JsonShape::Int),
    opt_null("cpu_shares", JsonShape::Int),
];

const WALLET_SEED_FIELDS: &[FieldSpec] = &[
    req(
        "mode",
        JsonShape::Literal(&["generate", "import", "migrate", "keep"]),
    ),
    opt_null("phrase", JsonShape::String),
];

const DEPLOY_SPEC_FIELDS: &[FieldSpec] = &[
    req("image", JsonShape::String),
    opt("env", JsonShape::Map(&STRING_SHAPE)),
    opt("ports", JsonShape::Map(&PORT_BINDING_SHAPE)),
    opt("volumes", JsonShape::Map(&STRING_MAP_SHAPE)),
    opt("moved_mounts", JsonShape::Array(&STRING_SHAPE)),
    opt_null("network_mode", JsonShape::String),
    opt_null("cap_add", JsonShape::Array(&STRING_SHAPE)),
    opt_null("devices", JsonShape::Array(&STRING_SHAPE)),
    opt("privileged", JsonShape::Bool),
    opt_null("command", JsonShape::String),
    opt_null("hostname", JsonShape::String),
    opt("labels", JsonShape::Map(&STRING_SHAPE)),
    opt_null("resources", JsonShape::Object(RESOURCE_SPEC_FIELDS)),
    opt_null("runtime", JsonShape::String),
    opt_null("runtime_choice", JsonShape::String),
    opt("instance", JsonShape::Int),
    opt_null("approval", JsonShape::String),
    opt_null("route_approval", JsonShape::String),
    opt_null("wallet_seed", JsonShape::Object(WALLET_SEED_FIELDS)),
    opt("settle_seconds", JsonShape::IntRange(0, 600)),
    opt("expect_image", JsonShape::ExpectImage),
];

pub const DEPLOY_SHAPE: JsonShape = JsonShape::Object(DEPLOY_SPEC_FIELDS);

pub const CHECKED_DEPLOY_SHAPE: JsonShape = JsonShape::Object(&[
    req("image", JsonShape::String),
    opt("env", JsonShape::Map(&STRING_SHAPE)),
    opt("ports", JsonShape::Map(&PORT_BINDING_SHAPE)),
    opt("volumes", JsonShape::Map(&STRING_MAP_SHAPE)),
    opt("moved_mounts", JsonShape::Array(&STRING_SHAPE)),
    opt_null("network_mode", JsonShape::String),
    opt_null("cap_add", JsonShape::Array(&STRING_SHAPE)),
    opt_null("devices", JsonShape::Array(&STRING_SHAPE)),
    opt("privileged", JsonShape::Bool),
    opt_null("command", JsonShape::String),
    opt_null("hostname", JsonShape::String),
    opt("labels", JsonShape::Map(&STRING_SHAPE)),
    opt_null("resources", JsonShape::Object(RESOURCE_SPEC_FIELDS)),
    opt_null("runtime", JsonShape::String),
    opt_null("runtime_choice", JsonShape::String),
    opt("instance", JsonShape::Int),
    opt_null("approval", JsonShape::String),
    opt_null("route_approval", JsonShape::String),
    opt_null("wallet_seed", JsonShape::Object(WALLET_SEED_FIELDS)),
    opt("settle_seconds", JsonShape::IntRange(0, 600)),
    opt("expect_image", JsonShape::ExpectImage),
    opt("expected_container", JsonShape::String),
    opt("replace_existing", JsonShape::StrictBool),
]);

const PROXY_SPEC_FIELDS: &[FieldSpec] = &[
    req("kind", JsonShape::String),
    opt("host", JsonShape::String),
    opt("port", JsonShape::Int),
    opt_null("username", JsonShape::String),
    opt_null("password", JsonShape::String),
    opt_null("auth_key", JsonShape::String),
    opt("exit_node", JsonShape::String),
    opt("login_server", JsonShape::String),
    opt_null("wg_config", JsonShape::String),
];

pub const PROXY_TEST_SHAPE: JsonShape =
    JsonShape::Object(&[req("proxy", JsonShape::Object(PROXY_SPEC_FIELDS))]);

pub const PROXIED_DEPLOY_SHAPE: JsonShape = JsonShape::Object(&[
    opt("expected_container", JsonShape::String),
    req("earner", JsonShape::Object(DEPLOY_SPEC_FIELDS)),
    req("proxy", JsonShape::Object(PROXY_SPEC_FIELDS)),
    opt("routed", JsonShape::Bool),
    opt("only_if_running", JsonShape::Bool),
    opt("acknowledged", JsonShape::Array(&STRING_SHAPE)),
]);

pub const PROXIED_START_SHAPE: JsonShape = JsonShape::Object(&[
    req("proxy", JsonShape::Object(PROXY_SPEC_FIELDS)),
    opt_null("expected_container", JsonShape::String),
    opt_null("expected_containers", JsonShape::Map(&STRING_SHAPE)),
    opt_null("group_approval", JsonShape::String),
    opt("unless_tripped", JsonShape::Bool),
]);

pub const PROXIED_RESTART_SHAPE: JsonShape =
    JsonShape::Object(&[opt("report_stopped", JsonShape::Bool)]);

/// Convert a `PyJson` tree into `serde_json::Value` according to a 3.x model shape:
/// extra object fields are ignored (even if they hold `NonFinite` numbers), and
/// consumed fields report 3.x's validation error for wrong types, missing required fields,
/// or non-finite numbers.
pub fn pyjson_to_value_for_shape(node: &PyJson, shape: &JsonShape) -> Result<Value, ApiError> {
    let mut path = vec![Value::String("body".to_owned())];
    let mut issues = Vec::new();
    let val = convert_shaped(node, shape, &mut path, &mut issues);
    if issues.is_empty() {
        Ok(val)
    } else {
        Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": issues })),
        ))
    }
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

fn issue(loc: &[Value], kind: &str, msg: &str) -> Value {
    json!({
        "loc": loc,
        "type": kind,
        "msg": msg,
    })
}

fn type_issue(shape: &JsonShape, path: &[Value], nonfinite: bool) -> Value {
    match shape {
        JsonShape::Int | JsonShape::IntRange(_, _) | JsonShape::PortBinding => {
            if nonfinite {
                issue(path, "finite_number", "Input should be a finite number")
            } else {
                issue(path, "int_type", "Input should be a valid integer")
            }
        }
        JsonShape::String | JsonShape::ExpectImage => {
            issue(path, "string_type", "Input should be a valid string")
        }
        JsonShape::Bool | JsonShape::StrictBool => {
            issue(path, "bool_type", "Input should be a valid boolean")
        }
        JsonShape::Literal(allowed) => {
            let msg = if allowed.len() >= 2 {
                let head = allowed[..allowed.len() - 1]
                    .iter()
                    .map(|v| format!("'{v}'"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Input should be {head} or '{}'", allowed[allowed.len() - 1])
            } else {
                "Input should be a valid literal".to_owned()
            };
            issue(path, "literal_error", &msg)
        }
        JsonShape::Array(_) => issue(path, "list_type", "Input should be a valid list"),
        JsonShape::Map(_) => issue(path, "dict_type", "Input should be a valid dictionary"),
        JsonShape::Object(_) => issue(
            path,
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ),
    }
}

pub(crate) fn dedup_object_entries(entries: &[(PyString, PyJson)]) -> Vec<(String, &PyJson)> {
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

fn is_valid_expect_image(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let Some(hex) = s.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

enum ParsedInt {
    Fits(i64),
    OverflowPos,
    OverflowNeg,
}

fn parse_signed_digits(digits: &str, neg: bool) -> ParsedInt {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return ParsedInt::OverflowPos;
    }
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return ParsedInt::Fits(0);
    }
    let signed = if neg {
        format!("-{trimmed}")
    } else {
        trimmed.to_owned()
    };
    match signed.parse::<i64>() {
        Ok(v) => ParsedInt::Fits(v),
        Err(_) => {
            if neg {
                ParsedInt::OverflowNeg
            } else {
                ParsedInt::OverflowPos
            }
        }
    }
}

/// Parse a Python/Pydantic integer string, accepting optional sign, valid `_` digit grouping
/// (e.g. `"1_000"`), and zero fractional parts (e.g. `"1.0"`, `"1.00"`).
fn parse_py_int_str(raw: &str) -> Option<ParsedInt> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if rest.is_empty() {
        return None;
    }
    let clean_part = |part: &str| -> Option<String> {
        if part.is_empty() || part.starts_with('_') || part.ends_with('_') || part.contains("__") {
            return None;
        }
        let mut out = String::with_capacity(part.len());
        for b in part.bytes() {
            if b == b'_' {
                continue;
            }
            if !b.is_ascii_digit() {
                return None;
            }
            out.push(b as char);
        }
        if out.is_empty() { None } else { Some(out) }
    };
    let int_digits = if let Some((whole, frac)) = rest.split_once('.') {
        let w = clean_part(whole)?;
        if frac.is_empty() || !frac.bytes().all(|b| b == b'0') {
            return None;
        }
        w
    } else {
        clean_part(rest)?
    };
    Some(parse_signed_digits(&int_digits, neg))
}

fn parse_int_for_shape(
    node: &PyJson,
    range: Option<(i64, i64)>,
    path: &[Value],
    issues: &mut Vec<Value>,
) -> Value {
    let parsed = match node {
        PyJson::Int(digits) => {
            let (neg, body) = digits
                .strip_prefix('-')
                .map_or((false, digits.as_str()), |r| (true, r));
            parse_signed_digits(body, neg)
        }
        PyJson::Float(f) => {
            if !f.is_finite() {
                issues.push(issue(
                    path,
                    "finite_number",
                    "Input should be a finite number",
                ));
                return Value::Null;
            }
            if f.fract() != 0.0 {
                issues.push(issue(
                    path,
                    "int_from_float",
                    "Input should be a valid integer, got a number with a fractional part",
                ));
                return Value::Null;
            }
            if *f <= i64::MIN as f64 || *f >= (i64::MAX as f64) {
                issues.push(issue(
                    path,
                    "int_parsing_size",
                    "Unable to parse input string as an integer, exceeded maximum size",
                ));
                return Value::Null;
            }
            ParsedInt::Fits(*f as i64)
        }
        PyJson::Bool(b) => ParsedInt::Fits(i64::from(*b)),
        PyJson::String(s) => match parse_py_int_str(&pystring_to_string(s)) {
            Some(v) => v,
            None => {
                issues.push(issue(
                    path,
                    "int_parsing",
                    "Input should be a valid integer, unable to parse string as an integer",
                ));
                return Value::Null;
            }
        },
        PyJson::NonFinite(_) => {
            issues.push(issue(
                path,
                "finite_number",
                "Input should be a finite number",
            ));
            return Value::Null;
        }
        _ => {
            issues.push(issue(path, "int_type", "Input should be a valid integer"));
            return Value::Null;
        }
    };
    match parsed {
        ParsedInt::Fits(val) => {
            if let Some((min, max)) = range {
                if val < min {
                    issues.push(issue(
                        path,
                        "greater_than_equal",
                        &format!("Input should be greater than or equal to {min}"),
                    ));
                    return Value::Null;
                }
                if val > max {
                    issues.push(issue(
                        path,
                        "less_than_equal",
                        &format!("Input should be less than or equal to {max}"),
                    ));
                    return Value::Null;
                }
            }
            Value::Number(Number::from(val))
        }
        ParsedInt::OverflowNeg => {
            if let Some((min, _)) = range {
                issues.push(issue(
                    path,
                    "greater_than_equal",
                    &format!("Input should be greater than or equal to {min}"),
                ));
                return Value::Null;
            }
            Value::Number(Number::from(i64::MIN))
        }
        ParsedInt::OverflowPos => {
            if let Some((_, max)) = range {
                issues.push(issue(
                    path,
                    "less_than_equal",
                    &format!("Input should be less than or equal to {max}"),
                ));
                return Value::Null;
            }
            Value::Number(Number::from(i64::MAX))
        }
    }
}

fn parse_bool_for_shape(
    node: &PyJson,
    strict: bool,
    path: &[Value],
    issues: &mut Vec<Value>,
) -> Value {
    match node {
        PyJson::Bool(b) => Value::Bool(*b),
        _ if strict => {
            issues.push(issue(path, "bool_type", "Input should be a valid boolean"));
            Value::Null
        }
        PyJson::Int(d) if d == "0" => Value::Bool(false),
        PyJson::Int(d) if d == "1" => Value::Bool(true),
        PyJson::Int(_) => {
            issues.push(issue(
                path,
                "bool_parsing",
                "Input should be a valid boolean, unable to interpret input",
            ));
            Value::Null
        }
        PyJson::Float(f) if *f == 0.0 => Value::Bool(false),
        PyJson::Float(f) if *f == 1.0 => Value::Bool(true),
        PyJson::Float(_) => {
            issues.push(issue(
                path,
                "bool_parsing",
                "Input should be a valid boolean, unable to interpret input",
            ));
            Value::Null
        }
        PyJson::String(s) => {
            let lowered = pystring_to_string(s).to_ascii_lowercase();
            match lowered.as_str() {
                "1" | "true" | "t" | "yes" | "y" | "on" => Value::Bool(true),
                "0" | "false" | "f" | "no" | "n" | "off" => Value::Bool(false),
                _ => {
                    issues.push(issue(
                        path,
                        "bool_parsing",
                        "Input should be a valid boolean, unable to interpret input",
                    ));
                    Value::Null
                }
            }
        }
        _ => {
            issues.push(issue(path, "bool_type", "Input should be a valid boolean"));
            Value::Null
        }
    }
}

fn convert_shaped(
    node: &PyJson,
    shape: &JsonShape,
    path: &mut Vec<Value>,
    issues: &mut Vec<Value>,
) -> Value {
    if matches!(node, PyJson::NonFinite(_)) {
        issues.push(type_issue(shape, path, true));
        return Value::Null;
    }
    match shape {
        JsonShape::Int => parse_int_for_shape(node, None, path, issues),
        JsonShape::IntRange(min, max) => {
            parse_int_for_shape(node, Some((*min, *max)), path, issues)
        }
        JsonShape::String => match node {
            PyJson::String(PyString::Utf8(u)) => Value::String(u.clone()),
            PyJson::String(PyString::Wtf16(units)) => match String::from_utf16(units) {
                Ok(valid) => Value::String(valid),
                Err(_) => {
                    issues.push(issue(path, "value_error", "Input must be valid UTF-8"));
                    Value::Null
                }
            },
            _ => {
                issues.push(type_issue(shape, path, false));
                Value::Null
            }
        },
        JsonShape::ExpectImage => match node {
            PyJson::String(s) => {
                let text = pystring_to_string(s);
                if is_valid_expect_image(&text) {
                    Value::String(text)
                } else {
                    issues.push(issue(
                        path,
                        "string_pattern_mismatch",
                        "String should match pattern '^(sha256:[0-9a-f]{64})?$'",
                    ));
                    Value::Null
                }
            }
            _ => {
                issues.push(type_issue(shape, path, false));
                Value::Null
            }
        },
        JsonShape::Bool => parse_bool_for_shape(node, false, path, issues),
        JsonShape::StrictBool => parse_bool_for_shape(node, true, path, issues),
        JsonShape::Literal(allowed) => match node {
            PyJson::String(s) => {
                let text = pystring_to_string(s);
                if allowed.contains(&text.as_str()) {
                    Value::String(text)
                } else {
                    issues.push(type_issue(shape, path, false));
                    Value::Null
                }
            }
            _ => {
                issues.push(type_issue(shape, path, false));
                Value::Null
            }
        },
        JsonShape::Array(elem) => match node {
            PyJson::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    path.push(Value::Number(Number::from(idx)));
                    let val = convert_shaped(item, elem, path, issues);
                    path.pop();
                    out.push(val);
                }
                Value::Array(out)
            }
            _ => {
                issues.push(type_issue(shape, path, false));
                Value::Null
            }
        },
        JsonShape::Map(val_shape) => match node {
            PyJson::Object(entries) => {
                let dedup = dedup_object_entries(entries);
                let mut map = Map::with_capacity(dedup.len());
                for (key, v) in dedup {
                    path.push(Value::String(key.clone()));
                    let val = convert_shaped(v, val_shape, path, issues);
                    path.pop();
                    map.insert(key, val);
                }
                Value::Object(map)
            }
            _ => {
                issues.push(type_issue(shape, path, false));
                Value::Null
            }
        },
        JsonShape::Object(fields) => match node {
            PyJson::Object(entries) => {
                let dedup = dedup_object_entries(entries);
                let by_key: std::collections::HashMap<&str, &PyJson> =
                    dedup.iter().map(|(k, v)| (k.as_str(), *v)).collect();
                let mut map = Map::with_capacity(fields.len());
                for field in *fields {
                    if let Some(&v) = by_key.get(field.name) {
                        if matches!(v, PyJson::Null) && field.nullable {
                            map.insert(field.name.to_owned(), Value::Null);
                        } else {
                            path.push(Value::String(field.name.to_owned()));
                            let val = convert_shaped(v, &field.shape, path, issues);
                            path.pop();
                            map.insert(field.name.to_owned(), val);
                        }
                    } else if field.required {
                        path.push(Value::String(field.name.to_owned()));
                        issues.push(issue(path, "missing", "Field required"));
                        path.pop();
                    }
                }
                Value::Object(map)
            }
            _ => {
                issues.push(type_issue(shape, path, false));
                Value::Null
            }
        },
        JsonShape::PortBinding => match node {
            PyJson::Array(items) => {
                if items.is_empty() {
                    return Value::Array(Vec::new());
                }
                // Either a single `(host, port)` pair or a list of `(host, port)` pairs.
                if items.len() == 2 && !matches!(items[0], PyJson::Array(_)) {
                    convert_port_pair(items, path, issues)
                } else if items.iter().all(|it| matches!(it, PyJson::Array(_))) {
                    let mut out = Vec::with_capacity(items.len());
                    for (idx, item) in items.iter().enumerate() {
                        path.push(Value::Number(Number::from(idx)));
                        if let PyJson::Array(pair) = item {
                            out.push(convert_port_pair(pair, path, issues));
                        }
                        path.pop();
                    }
                    Value::Array(out)
                } else if items.len() > 2 && !items.iter().any(|it| matches!(it, PyJson::Array(_)))
                {
                    convert_port_pair(items, path, issues)
                } else {
                    issues.push(issue(
                        path,
                        "tuple_type",
                        "Input should be a valid port number or (host, port) binding",
                    ));
                    Value::Null
                }
            }
            _ => parse_int_for_shape(node, None, path, issues),
        },
    }
}

fn convert_port_pair(pair: &[PyJson], path: &mut Vec<Value>, issues: &mut Vec<Value>) -> Value {
    if pair.len() < 2 {
        issues.push(issue(
            path,
            "too_short",
            "Tuple should have 2 items: (host, port)",
        ));
        return Value::Null;
    }
    if pair.len() > 2 {
        issues.push(json!({
            "loc": path,
            "type": "too_long",
            "msg": format!(
                "Tuple should have at most 2 items after validation, not {}",
                pair.len()
            ),
            "ctx": {
                "field_type": "Tuple",
                "max_length": 2,
                "actual_length": pair.len(),
            },
        }));
        return Value::Null;
    }
    path.push(Value::Number(Number::from(0)));
    let host = convert_shaped(&pair[0], &JsonShape::String, path, issues);
    path.pop();
    path.push(Value::Number(Number::from(1)));
    let port = convert_shaped(&pair[1], &JsonShape::Int, path, issues);
    path.pop();
    Value::Array(vec![host, port])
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
        assert_eq!(
            body["detail"][0]["loc"],
            json!(["body", "passphrase"]),
            "{body}"
        );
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

        // Best of 3, so one pause of a busy machine does not count as slow code.
        let mut elapsed = std::time::Duration::MAX;
        for _ in 0..3 {
            let t0 = std::time::Instant::now();
            let shaped = pyjson_to_value_for_shape(&parsed, &BACKUP_SHAPE).expect("shaped ok");
            let lossy = pyjson_to_value_lossy(&parsed);
            elapsed = elapsed.min(t0.elapsed());

            assert_eq!(shaped["passphrase"], "second");
            assert_eq!(lossy["k0"], 999);
            assert_eq!(lossy["passphrase"], "second");
        }
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "duplicate-key dedup took {elapsed:?} for 25,000 keys (expected linear < 500ms)"
        );
    }

    #[tokio::test]
    async fn lone_surrogate_in_passphrase_is_rejected_not_replaced() {
        let raw = br#"{"passphrase":"abc\uD800def"}"#;
        let parsed = parse_body(raw).expect("lenient JSON accepts lone surrogate");
        let err = pyjson_to_value_for_shape(&parsed, &BACKUP_SHAPE)
            .expect_err("lone surrogate in passphrase must not be silently replaced with U+FFFD");
        let resp = err.into_response();
        assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn lenient_int_bool_bigint_and_port_binding_match_3x() {
        // 1. "1.0", "1.00", "1_000", and >64-bit ints accepted for unconstrained int fields.
        for val in [
            r#""1.0""#,
            r#""1.00""#,
            r#""1_000""#,
            "9223372036854775808",
            "-9223372036854775809",
            "99999999999999999999999",
            r#""99999999999999999999999""#,
        ] {
            let raw = format!(r#"{{"image":"a:latest","instance":{val}}}"#);
            let parsed = parse_body(raw.as_bytes()).unwrap();
            assert!(
                pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE).is_ok(),
                "expected 3.x to accept instance={val}"
            );
        }

        // 2. 1.0, 0.0, -0.0 accepted for non-strict booleans; whitespace-padded bool strings refused.
        for val in ["1.0", "0.0", "-0.0"] {
            let raw = format!(r#"{{"image":"a:latest","privileged":{val}}}"#);
            let parsed = parse_body(raw.as_bytes()).unwrap();
            assert!(
                pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE).is_ok(),
                "expected 3.x to accept privileged={val}"
            );
        }
        for bad in [r#"" true ""#, r#"" 1 ""#, r#""\n1""#] {
            let raw = format!(r#"{{"image":"a:latest","privileged":{bad}}}"#);
            let parsed = parse_body(raw.as_bytes()).unwrap();
            assert!(
                pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE).is_err(),
                "expected 3.x to refuse padded bool privileged={bad}"
            );
        }

        // 3. Invalid port binding shapes refused (NIT 1).
        for bad in [
            r#"["127.0.0.1"]"#,
            r#"[[]]"#,
            r#"[["127.0.0.1",8080],8080]"#,
            r#"[[["a",1]]]"#,
        ] {
            let raw = format!(r#"{{"image":"a:latest","ports":{{"80/tcp":{bad}}}}}"#);
            let parsed = parse_body(raw.as_bytes()).unwrap();
            assert!(
                pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE).is_err(),
                "expected 3.x to refuse port binding {bad}"
            );
        }
        // Valid port bindings still accepted.
        for good in [
            "8080",
            r#"["127.0.0.1",8080]"#,
            r#"[["127.0.0.1",8080],["::1",8080]]"#,
        ] {
            let raw = format!(r#"{{"image":"a:latest","ports":{{"80/tcp":{good}}}}}"#);
            let parsed = parse_body(raw.as_bytes()).unwrap();
            assert!(
                pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE).is_ok(),
                "expected 3.x to accept port binding {good}"
            );
        }
    }

    #[tokio::test]
    async fn integer_strings_reject_underscores_in_fraction_and_keep_valid_grouping() {
        for bad in [r#""1_0.0_0""#, r#""1.0_0""#] {
            let raw = format!(r#"{{"image":"a:latest","instance":{bad}}}"#);
            let parsed = parse_body(raw.as_bytes()).expect("valid JSON");
            let err = pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE)
                .expect_err("underscore inside fractional part must be rejected");
            let resp = err.into_response();
            assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
            let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["detail"][0]["type"], "int_parsing", "{body}");
            assert_eq!(
                body["detail"][0]["loc"],
                json!(["body", "instance"]),
                "{body}"
            );
        }

        for (good, expected) in [
            (r#""1_000""#, 1000),
            (r#""1.00""#, 1),
            (r#""1_000.00""#, 1000),
        ] {
            let raw = format!(r#"{{"image":"a:latest","instance":{good}}}"#);
            let parsed = parse_body(raw.as_bytes()).expect("valid JSON");
            let val = pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE)
                .unwrap_or_else(|_| panic!("expected {good} to remain accepted"));
            assert_eq!(val["instance"], expected);
        }
    }

    #[tokio::test]
    async fn oversized_integral_float_returns_int_parsing_size_while_fractions_keep_int_from_float()
    {
        for raw_num in ["1e20", "-1e20", "9223372036854775808.0"] {
            let raw = format!(r#"{{"image":"a:latest","instance":{raw_num}}}"#);
            let parsed = parse_body(raw.as_bytes()).expect("valid JSON");
            let err = pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE)
                .expect_err("oversized integral float must be rejected");
            let resp = err.into_response();
            assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
            let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["detail"][0]["type"], "int_parsing_size", "{body}");
            assert_eq!(
                body["detail"][0]["msg"],
                "Unable to parse input string as an integer, exceeded maximum size",
                "{body}"
            );
            assert_eq!(
                body["detail"][0]["loc"],
                json!(["body", "instance"]),
                "{body}"
            );
        }

        let frac_raw = r#"{"image":"a:latest","instance":1.5}"#;
        let frac_parsed = parse_body(frac_raw.as_bytes()).expect("valid JSON");
        let frac_err = pyjson_to_value_for_shape(&frac_parsed, &DEPLOY_SHAPE)
            .expect_err("fractional float must be rejected");
        let frac_resp = frac_err.into_response();
        assert_eq!(
            frac_resp.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        let frac_bytes = axum::body::to_bytes(frac_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let frac_body: Value = serde_json::from_slice(&frac_bytes).unwrap();
        assert_eq!(
            frac_body["detail"][0]["type"], "int_from_float",
            "{frac_body}"
        );

        let ok_raw = r#"{"image":"a:latest","instance":1e18}"#;
        let ok_parsed = parse_body(ok_raw.as_bytes()).expect("valid JSON");
        let ok_val = pyjson_to_value_for_shape(&ok_parsed, &DEPLOY_SHAPE)
            .expect("in-range integral float stays accepted");
        assert_eq!(ok_val["instance"], 1_000_000_000_000_000_000_i64);
    }

    #[tokio::test]
    async fn three_item_port_binding_returns_too_long_with_pydantic_fields() {
        for (raw_binding, expected_loc) in [
            (
                r#"["127.0.0.1",8080,9999]"#,
                json!(["body", "ports", "80/tcp"]),
            ),
            (
                r#"[["127.0.0.1",8080,9999]]"#,
                json!(["body", "ports", "80/tcp", 0]),
            ),
        ] {
            let raw = format!(r#"{{"image":"a:latest","ports":{{"80/tcp":{raw_binding}}}}}"#);
            let parsed = parse_body(raw.as_bytes()).expect("valid JSON");
            let err = pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE)
                .expect_err("three-item port binding must be rejected");
            let resp = err.into_response();
            assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
            let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let detail = &body["detail"][0];
            assert_eq!(detail["type"], "too_long", "{body}");
            assert_eq!(detail["loc"], expected_loc, "{body}");
            assert_eq!(
                detail["msg"], "Tuple should have at most 2 items after validation, not 3",
                "{body}"
            );
            assert_eq!(
                detail["ctx"],
                json!({
                    "field_type": "Tuple",
                    "max_length": 2,
                    "actual_length": 3
                }),
                "{body}"
            );
        }

        for good in [r#"["127.0.0.1",8080]"#, r#"[["127.0.0.1",8080]]"#] {
            let raw = format!(r#"{{"image":"a:latest","ports":{{"80/tcp":{good}}}}}"#);
            let parsed = parse_body(raw.as_bytes()).expect("valid JSON");
            assert!(
                pyjson_to_value_for_shape(&parsed, &DEPLOY_SHAPE).is_ok(),
                "two-item port binding {good} must stay accepted"
            );
        }
    }
}
