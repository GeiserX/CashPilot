//! FastAPI request validation as 3.x performs it.
//!
//! 3.x declares typed path, query and body parameters, and FastAPI 0.165 with
//! pydantic 2.13 validates them before the handler runs. A failure is a 422
//! `{"detail":[{type, loc, msg, input[, ctx]}]}` rendered by the custom handler
//! at 3.x app/main.py:4364-4401. This module reproduces the pieces those routes
//! use: Python's `json.loads` (CPython `_json.c` scanner, error texts and
//! character positions included), FastAPI's content-type rule and body errors,
//! pydantic's lax int/bool/str/Literal coercion, and the 422 rendering.
//! Errors are ordered path, query, body, like FastAPI.

use std::collections::HashMap;

use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

use cashpilot_server_auth::BodyParseReject;

/// A Python integer. `small` is `None` outside the i64 range, where 3.x
/// raises `OverflowError` as soon as SQLite sees the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PyInt {
    pub small: Option<i64>,
    /// Canonical decimal text (`-` sign, no leading zeros).
    pub text: String,
}

impl PyInt {
    pub fn from_i64(v: i64) -> Self {
        Self {
            small: Some(v),
            text: v.to_string(),
        }
    }

    /// Canonical form of an optional sign and ASCII digits.
    fn from_digits(negative: bool, digits: &str) -> Self {
        let trimmed = digits.trim_start_matches('0');
        let body = if trimmed.is_empty() { "0" } else { trimmed };
        let text = if negative && body != "0" {
            format!("-{body}")
        } else {
            body.to_owned()
        };
        Self {
            small: text.parse::<i64>().ok(),
            text,
        }
    }

    pub fn is_negative(&self) -> bool {
        self.text.starts_with('-')
    }

    /// Python `max(lo, min(v, hi))`, defined for any size.
    pub fn clamp(&self, lo: i64, hi: i64) -> i64 {
        match self.small {
            Some(v) => v.clamp(lo, hi),
            None if self.is_negative() => lo,
            None => hi,
        }
    }
}

/// A value as Python's `json.loads` returns it.
#[derive(Clone, Debug, PartialEq)]
pub enum PyVal {
    /// Decoded, but too deep for the 3.x validation error encoder.
    TooDeep,
    Null,
    Bool(bool),
    Int(PyInt),
    Float(f64),
    Str(String),
    List(Vec<PyVal>),
    /// Insertion order kept; a repeated key updates the first slot (dict semantics).
    Dict(Vec<(String, PyVal)>),
}

pub type Dict = Vec<(String, PyVal)>;

pub fn dict_get<'a>(dict: &'a Dict, key: &str) -> Option<&'a PyVal> {
    dict.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

// ---------------------------------------------------------------------------
// Python json.loads
// ---------------------------------------------------------------------------

const MAX_INT_DIGITS: usize = 4300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonError {
    Syntax { msg: &'static str, pos: usize },
    // CPython raises ValueError, distinct from JSONDecodeError.
    IntegerTooLong,
    RecursionLimit,
}

/// `json.detect_encoding` plus `bytes.decode(enc, "surrogatepass")`. `None`
/// when the bytes do not decode (a `UnicodeDecodeError`, not a JSON error).
pub fn py_decode_json_bytes(b: &[u8]) -> Option<String> {
    const BOM8: &[u8] = b"\xef\xbb\xbf";
    if b.starts_with(b"\x00\x00\xfe\xff") || b.starts_with(b"\xff\xfe\x00\x00") {
        let le = b.starts_with(b"\xff\xfe\x00\x00");
        return decode_utf32(&b[4..], le);
    }
    if b.starts_with(b"\xfe\xff") || b.starts_with(b"\xff\xfe") {
        let le = b.starts_with(b"\xff\xfe");
        return decode_utf16(&b[2..], le);
    }
    if let Some(rest) = b.strip_prefix(BOM8) {
        return std::str::from_utf8(rest).ok().map(str::to_owned);
    }
    if b.len() >= 4 {
        if b[0] == 0 {
            return if b[1] != 0 {
                decode_utf16(b, false)
            } else {
                decode_utf32(b, false)
            };
        }
        if b[1] == 0 {
            return if b[2] != 0 || b[3] != 0 {
                decode_utf16(b, true)
            } else {
                decode_utf32(b, true)
            };
        }
    } else if b.len() == 2 {
        if b[0] == 0 {
            return decode_utf16(b, false);
        }
        if b[1] == 0 {
            return decode_utf16(b, true);
        }
    }
    std::str::from_utf8(b).ok().map(str::to_owned)
}

fn decode_utf16(b: &[u8], le: bool) -> Option<String> {
    let (pairs, rest) = b.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let units = pairs.iter().map(|&c| {
        if le {
            u16::from_le_bytes(c)
        } else {
            u16::from_be_bytes(c)
        }
    });
    // surrogatepass keeps lone surrogates; a Rust string cannot, so they become U+FFFD.
    Some(
        char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{fffd}'))
            .collect(),
    )
}

fn decode_utf32(b: &[u8], le: bool) -> Option<String> {
    let (quads, rest) = b.as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    quads
        .iter()
        .map(|&c| {
            let v = if le {
                u32::from_le_bytes(c)
            } else {
                u32::from_be_bytes(c)
            };
            if (0xd800..0xe000).contains(&v) {
                Some('\u{fffd}')
            } else {
                char::from_u32(v)
            }
        })
        .collect()
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// Python `json.loads(s)` for an already decoded string.
pub fn py_json_loads(text: &str) -> Result<PyVal, JsonError> {
    let s: Vec<char> = text.chars().collect();
    let mut idx = 0;
    while idx < s.len() && is_ws(s[idx]) {
        idx += 1;
    }
    let (value, end) = match scan_once(&s, idx) {
        Ok(v) => v,
        Err(Scan::Stop(pos)) => {
            return Err(JsonError::Syntax {
                msg: "Expecting value",
                pos,
            });
        }
        Err(Scan::Error(e)) => return Err(e),
    };
    let mut end = end;
    while end < s.len() && is_ws(s[end]) {
        end += 1;
    }
    if end != s.len() {
        return Err(JsonError::Syntax {
            msg: "Extra data",
            pos: end,
        });
    }
    Ok(value)
}

enum Scan {
    /// `StopIteration(idx)`: no value starts here; reported as "Expecting value".
    Stop(usize),
    Error(JsonError),
}

fn err(msg: &'static str, pos: usize) -> Scan {
    Scan::Error(JsonError::Syntax { msg, pos })
}

fn starts(s: &[char], idx: usize, lit: &str) -> bool {
    let n = lit.chars().count();
    idx + n <= s.len() && s[idx..idx + n].iter().copied().eq(lit.chars())
}

fn scan_scalar(s: &[char], idx: usize) -> Result<(PyVal, usize), Scan> {
    if idx >= s.len() {
        return Err(Scan::Stop(idx));
    }
    match s[idx] {
        '"' => {
            let (text, end) = scan_string(s, idx + 1)?;
            return Ok((PyVal::Str(text), end));
        }
        'n' if starts(s, idx, "null") => return Ok((PyVal::Null, idx + 4)),
        't' if starts(s, idx, "true") => return Ok((PyVal::Bool(true), idx + 4)),
        'f' if starts(s, idx, "false") => return Ok((PyVal::Bool(false), idx + 5)),
        'N' if starts(s, idx, "NaN") => return Ok((PyVal::Float(f64::NAN), idx + 3)),
        'I' if starts(s, idx, "Infinity") => return Ok((PyVal::Float(f64::INFINITY), idx + 8)),
        '-' if starts(s, idx, "-Infinity") => {
            return Ok((PyVal::Float(f64::NEG_INFINITY), idx + 9));
        }
        _ => {}
    }
    match_number(s, idx)
}

fn match_number(s: &[char], start: usize) -> Result<(PyVal, usize), Scan> {
    let digit = |i: usize| i < s.len() && s[i].is_ascii_digit();
    let mut idx = start;
    if s[idx] == '-' {
        idx += 1;
        if idx >= s.len() {
            return Err(Scan::Stop(start));
        }
    }
    if ('1'..='9').contains(&s[idx]) {
        idx += 1;
        while digit(idx) {
            idx += 1;
        }
    } else if s[idx] == '0' {
        idx += 1;
    } else {
        return Err(Scan::Stop(start));
    }
    let int_end = idx;
    let mut is_float = false;
    if idx + 1 < s.len() && s[idx] == '.' && s[idx + 1].is_ascii_digit() {
        is_float = true;
        idx += 2;
        while digit(idx) {
            idx += 1;
        }
    }
    if idx + 1 < s.len() && (s[idx] == 'e' || s[idx] == 'E') {
        let e_start = idx;
        idx += 1;
        if idx + 1 < s.len() && (s[idx] == '-' || s[idx] == '+') {
            idx += 1;
        }
        while digit(idx) {
            idx += 1;
        }
        if s[idx - 1].is_ascii_digit() {
            is_float = true;
        } else {
            idx = e_start;
        }
    }
    if is_float {
        let text: String = s[start..idx].iter().collect();
        // Python float() rounds correctly; overflow gives inf, like Rust's parse.
        let v: f64 = text.parse().unwrap_or(f64::NAN);
        Ok((PyVal::Float(v), idx))
    } else {
        let negative = s[start] == '-';
        let first = start + usize::from(negative);
        if int_end - first > MAX_INT_DIGITS {
            return Err(Scan::Error(JsonError::IntegerTooLong));
        }
        let digits: String = s[first..int_end].iter().collect();
        Ok((PyVal::Int(PyInt::from_digits(negative, &digits)), idx))
    }
}

fn scan_string(s: &[char], start: usize) -> Result<(String, usize), Scan> {
    let len = s.len();
    let begin = start - 1;
    let mut end = start;
    let mut out = String::new();
    loop {
        let mut next = end;
        let mut c = '\0';
        while next < len {
            c = s[next];
            if c == '"' || c == '\\' {
                break;
            }
            if (c as u32) <= 0x1f {
                return Err(err("Invalid control character at", next));
            }
            next += 1;
        }
        if next >= len || (c != '"' && c != '\\') {
            return Err(err("Unterminated string starting at", begin));
        }
        out.extend(&s[end..next]);
        next += 1;
        if c == '"' {
            return Ok((out, next));
        }
        if next == len {
            return Err(err("Unterminated string starting at", begin));
        }
        let esc = s[next];
        if esc != 'u' {
            end = next + 1;
            let ch = match esc {
                '"' => '"',
                '\\' => '\\',
                '/' => '/',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                _ => return Err(err("Invalid \\escape", end - 2)),
            };
            out.push(ch);
            continue;
        }
        next += 1;
        end = next + 4;
        if end >= len {
            return Err(err("Invalid \\uXXXX escape", next - 1));
        }
        let Some(mut code) = hex4(&s[next..end]) else {
            return Err(err("Invalid \\uXXXX escape", end - 5));
        };
        next = end;
        if (0xd800..0xdc00).contains(&code)
            && end + 6 < len
            && s[next] == '\\'
            && s[next + 1] == 'u'
        {
            let Some(low) = hex4(&s[next + 2..next + 6]) else {
                return Err(err("Invalid \\uXXXX escape", end + 1));
            };
            if (0xdc00..0xe000).contains(&low) {
                code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                end += 6;
            }
        }
        // A lone surrogate is legal in Python; a Rust string holds U+FFFD instead.
        out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
    }
}

fn hex4(chars: &[char]) -> Option<u32> {
    chars
        .iter()
        .try_fold(0u32, |acc, c| c.to_digit(16).map(|d| (acc << 4) | d))
}

fn skip_ws(s: &[char], mut idx: usize) -> usize {
    while idx < s.len() && is_ws(s[idx]) {
        idx += 1;
    }
    idx
}

// CPython 3.14 guards the native stack in _json. On the pinned 3.x
// ASGI oracle (8 MiB stack) the first failing request had 57,854 open
// containers. FastAPI can ignore a deeply nested extra field, but cannot
// echo one beyond Python's recursion budget in a validation error.
const MAX_JSON_DEPTH: usize = 57_853;
const MAX_ERROR_DEPTH: usize = 985;

enum Frame {
    Array(Vec<PyVal>),
    Object {
        pairs: Dict,
        slots: HashMap<String, usize>,
        key: String,
    },
}

fn object_key(s: &[char], idx: usize) -> Result<(String, usize), Scan> {
    if s.get(idx) != Some(&'"') {
        return Err(err(
            "Expecting property name enclosed in double quotes",
            idx,
        ));
    }
    let (key, next) = scan_string(s, idx + 1)?;
    let colon = skip_ws(s, next);
    if s.get(colon) != Some(&':') {
        return Err(err("Expecting ':' delimiter", colon));
    }
    Ok((key, skip_ws(s, colon + 1)))
}

/// A heap stack keeps both valid and malformed requests off the native stack.
/// Continue checking syntax beyond the error encoder's limit without building
/// a recursive value that would itself overflow on clone or drop.
fn scan_once(s: &[char], mut idx: usize) -> Result<(PyVal, usize), Scan> {
    let mut stack = Vec::new();
    'value: loop {
        let mut value = match s.get(idx) {
            Some('[' | '{') => {
                if stack.len() >= MAX_JSON_DEPTH {
                    return Err(Scan::Error(JsonError::RecursionLimit));
                }
                let object = s[idx] == '{';
                idx = skip_ws(s, idx + 1);
                let close = if object { '}' } else { ']' };
                if s.get(idx) == Some(&close) {
                    idx += 1;
                    if stack.len() >= MAX_ERROR_DEPTH {
                        PyVal::TooDeep
                    } else if object {
                        PyVal::Dict(Vec::new())
                    } else {
                        PyVal::List(Vec::new())
                    }
                } else {
                    stack.push(if object {
                        let (key, next) = object_key(s, idx)?;
                        idx = next;
                        Frame::Object {
                            pairs: Vec::new(),
                            slots: HashMap::new(),
                            key,
                        }
                    } else {
                        Frame::Array(Vec::new())
                    });
                    continue;
                }
            }
            _ => {
                let (value, end) = scan_scalar(s, idx)?;
                idx = end;
                value
            }
        };
        loop {
            let depth = stack.len();
            let Some(frame) = stack.last_mut() else {
                return Ok((value, idx));
            };
            let (close, trailing) = match frame {
                Frame::Array(items) => {
                    if depth <= MAX_ERROR_DEPTH {
                        items.push(value);
                    }
                    (']', "Illegal trailing comma before end of array")
                }
                Frame::Object { pairs, slots, key } => {
                    if depth <= MAX_ERROR_DEPTH {
                        if let Some(&slot) = slots.get(key) {
                            pairs[slot].1 = value;
                        } else {
                            slots.insert(key.clone(), pairs.len());
                            pairs.push((std::mem::take(key), value));
                        }
                    }
                    ('}', "Illegal trailing comma before end of object")
                }
            };
            idx = skip_ws(s, idx);
            if s.get(idx) == Some(&close) {
                idx += 1;
                let completed = stack.pop().unwrap();
                value = if depth > MAX_ERROR_DEPTH {
                    PyVal::TooDeep
                } else {
                    match completed {
                        Frame::Array(items) => PyVal::List(items),
                        Frame::Object { pairs, .. } => PyVal::Dict(pairs),
                    }
                };
                continue;
            }
            if s.get(idx) != Some(&',') {
                return Err(err("Expecting ',' delimiter", idx));
            }
            let comma = idx;
            idx = skip_ws(s, idx + 1);
            if s.get(idx) == Some(&close) {
                return Err(err(trailing, comma));
            }
            if let Frame::Object { key, .. } = frame {
                (*key, idx) = object_key(s, idx)?;
            }
            continue 'value;
        }
    }
}

fn exceeds_error_depth(v: &PyVal) -> bool {
    match v {
        PyVal::TooDeep => true,
        PyVal::List(items) => items.iter().any(exceeds_error_depth),
        PyVal::Dict(pairs) => pairs.iter().any(|(_, v)| exceeds_error_depth(v)),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Python json.dumps
// ---------------------------------------------------------------------------

/// Python `repr(float)` for a finite value.
pub fn py_float_repr(x: f64) -> String {
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.to_owned();
    }
    let sci = format!("{:e}", x.abs());
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let sign = if x < 0.0 { "-" } else { "" };
    let body = if (-4..16).contains(&exp) {
        if exp >= 0 {
            let int_len = usize::try_from(exp).unwrap_or(0) + 1;
            if digits.len() <= int_len {
                format!("{digits}{}.0", "0".repeat(int_len - digits.len()))
            } else {
                format!("{}.{}", &digits[..int_len], &digits[int_len..])
            }
        } else {
            let zeros = usize::try_from(-exp - 1).unwrap_or(0);
            format!("0.{}{digits}", "0".repeat(zeros))
        }
    } else {
        let mantissa = if digits.len() > 1 {
            format!("{}.{}", &digits[..1], &digits[1..])
        } else {
            digits.clone()
        };
        let esign = if exp < 0 { '-' } else { '+' };
        format!("{mantissa}e{esign}{:02}", exp.abs())
    };
    format!("{sign}{body}")
}

/// How to render: Starlette's `JSONResponse` or `json.dumps(sort_keys=True)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dumps {
    /// `separators=(",", ":")`, `ensure_ascii=False`; non-finite floats as their
    /// names (3.x `_json_safe`, app/main.py:4404).
    Response,
    /// `json.dumps(v, sort_keys=True)`: `", "`/`": "`, `ensure_ascii=True`.
    SortedStorage,
}

pub fn py_dumps(v: &PyVal, mode: Dumps) -> String {
    let mut out = String::new();
    write_val(&mut out, v, mode);
    out
}

pub fn write_py_str(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && !(' '..='~').contains(&c)) => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_val(out: &mut String, v: &PyVal, mode: Dumps) {
    let (item_sep, key_sep, ascii) = match mode {
        Dumps::Response => (",", ":", false),
        Dumps::SortedStorage => (", ", ": ", true),
    };
    match v {
        PyVal::Null | PyVal::TooDeep => out.push_str("null"),
        PyVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        PyVal::Int(i) => out.push_str(&i.text),
        PyVal::Float(f) if f.is_finite() => out.push_str(&py_float_repr(*f)),
        PyVal::Float(f) => {
            let name = if f.is_nan() {
                "nan"
            } else if *f > 0.0 {
                "inf"
            } else {
                "-inf"
            };
            match mode {
                Dumps::Response => write_py_str(out, name, false),
                Dumps::SortedStorage => out.push_str(match name {
                    "nan" => "NaN",
                    "inf" => "Infinity",
                    _ => "-Infinity",
                }),
            }
        }
        PyVal::Str(s) => write_py_str(out, s, ascii),
        PyVal::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(item_sep);
                }
                write_val(out, item, mode);
            }
            out.push(']');
        }
        PyVal::Dict(pairs) => {
            let mut refs: Vec<&(String, PyVal)> = pairs.iter().collect();
            if mode == Dumps::SortedStorage {
                refs.sort_by(|a, b| a.0.cmp(&b.0));
            }
            out.push('{');
            for (i, (k, val)) in refs.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(item_sep);
                }
                write_py_str(out, k, ascii);
                out.push_str(key_sep);
                write_val(out, val, mode);
            }
            out.push('}');
        }
    }
}

// ---------------------------------------------------------------------------
// FastAPI validation errors
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Loc {
    Key(String),
    Index(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ErrItem {
    pub kind: &'static str,
    pub loc: Vec<Loc>,
    pub msg: String,
    pub input: PyVal,
    pub ctx: Option<Dict>,
}

/// The ordered errors of one request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Errors(pub Vec<ErrItem>);

impl Errors {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, kind: &'static str, loc: Vec<Loc>, msg: &str, input: PyVal) {
        self.0.push(ErrItem {
            kind,
            loc,
            msg: msg.to_owned(),
            input,
            ctx: None,
        });
    }

    /// The 422 response, byte-for-byte as 3.x renders it.
    pub fn into_response(self) -> Response {
        let mut out = String::from("{\"detail\":[");
        for (i, e) in self.0.iter().enumerate() {
            if exceeds_error_depth(&e.input) {
                return internal_server_error();
            }
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"type\":");
            write_py_str(&mut out, e.kind, false);
            out.push_str(",\"loc\":[");
            for (j, part) in e.loc.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                match part {
                    Loc::Key(k) => write_py_str(&mut out, k, false),
                    Loc::Index(n) => out.push_str(&n.to_string()),
                }
            }
            out.push_str("],\"msg\":");
            write_py_str(&mut out, &e.msg, false);
            out.push_str(",\"input\":");
            write_val(&mut out, &e.input, Dumps::Response);
            if let Some(ctx) = &e.ctx {
                out.push_str(",\"ctx\":");
                write_val(&mut out, &PyVal::Dict(ctx.clone()), Dumps::Response);
            }
            out.push('}');
        }
        out.push_str("]}");
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            [(header::CONTENT_TYPE, "application/json")],
            out,
        )
            .into_response()
    }
}

fn loc(parts: &[&str]) -> Vec<Loc> {
    parts.iter().map(|p| Loc::Key((*p).to_owned())).collect()
}

const INT_PARSING: &str = "Input should be a valid integer, unable to parse string as an integer";
const INT_SIZE: &str = "Unable to parse input string as an integer, exceeded maximum size";

/// pydantic lax `int` from a string (pydantic-core `str_as_int`).
pub fn lax_int_str(raw: &str) -> Result<PyInt, (&'static str, &'static str)> {
    let s = raw.trim();
    if s.len() > MAX_INT_DIGITS {
        return Err(("int_parsing_size", INT_SIZE));
    }
    let parse = |t: &str| -> Option<PyInt> {
        let (negative, rest) = match t.as_bytes().first() {
            Some(b'-') => (true, &t[1..]),
            Some(b'+') => (false, &t[1..]),
            _ => (false, t),
        };
        if rest.is_empty()
            || rest.starts_with('_')
            || rest.ends_with('_')
            || rest.contains("__")
            || !rest.chars().all(|c| c.is_ascii_digit() || c == '_')
        {
            return None;
        }
        Some(PyInt::from_digits(negative, &rest.replace('_', "")))
    };
    if let Some(v) = parse(s) {
        return Ok(v);
    }
    if let Some(dot) = s.find('.') {
        let frac = &s[dot + 1..];
        if !frac.is_empty()
            && frac.chars().all(|c| c == '0')
            && let Some(v) = parse(&s[..dot])
        {
            return Ok(v);
        }
    }
    Err(("int_parsing", INT_PARSING))
}

/// The Unicode 16 decimal-digit (Nd) blocks, by their zero: Python `int()`
/// accepts a digit from any of them.
const ND_ZEROS: [u32; 76] = [
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66,
    0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90,
    0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x10d40, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0,
    0x11650, 0x116c0, 0x116d0, 0x116da, 0x11730, 0x118e0, 0x11950, 0x11bf0, 0x11c50, 0x11d50,
    0x11da0, 0x11f50, 0x16130, 0x16a60, 0x16ac0, 0x16b50, 0x16d70, 0x1ccf0, 0x1d7ce, 0x1d7d8,
    0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e5f1, 0x1e950, 0x1fbf0,
];

fn nd_digit(c: char) -> Option<u32> {
    let v = c as u32;
    ND_ZEROS
        .iter()
        .find(|&&zero| (zero..zero + 10).contains(&v))
        .map(|zero| v - zero)
}

/// Python `str.isspace` (Unicode whitespace plus U+001C..U+001F).
pub fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's builtin `int(text)`: stripped, an optional sign, decimal digits of
/// any script with single underscores between them.
pub fn py_int_builtin(text: &str) -> Option<PyInt> {
    // int() rejects ASCII separators U+001C..U+001F accepted by str.isspace().
    let s = text.trim();
    let (negative, rest) = match s.chars().next() {
        Some('-') => (true, &s[1..]),
        Some('+') => (false, &s[1..]),
        _ => (false, s),
    };
    if rest.is_empty() || rest.starts_with('_') || rest.ends_with('_') || rest.contains("__") {
        return None;
    }
    let mut digits = String::new();
    for c in rest.chars() {
        if c == '_' {
            continue;
        }
        if digits.len() == MAX_INT_DIGITS {
            return None;
        }
        digits.push(char::from_digit(nd_digit(c)?, 10)?);
    }
    Some(PyInt::from_digits(negative, &digits))
}

/// pydantic lax `int` from a parsed JSON value.
fn lax_int_val(v: &PyVal) -> Result<PyInt, (&'static str, &'static str)> {
    match v {
        PyVal::Int(i) => Ok(i.clone()),
        PyVal::Bool(b) => Ok(PyInt::from_i64(i64::from(*b))),
        PyVal::Float(f) if !f.is_finite() => {
            Err(("finite_number", "Input should be a finite number"))
        }
        PyVal::Float(f) if f.fract() != 0.0 => Err((
            "int_from_float",
            "Input should be a valid integer, got a number with a fractional part",
        )),
        PyVal::Float(f) if *f > -9.223_372_036_854_776e18 && *f < 9.223_372_036_854_776e18 =>
        {
            #[allow(clippy::cast_possible_truncation)]
            Ok(PyInt::from_i64(*f as i64))
        }
        PyVal::Float(_) => Err(("int_parsing_size", INT_SIZE)),
        PyVal::Str(s) => lax_int_str(s),
        _ => Err(("int_type", "Input should be a valid integer")),
    }
}

const BOOL_PARSING: &str = "Input should be a valid boolean, unable to interpret input";

/// pydantic lax `bool` from a string.
pub fn lax_bool_str(raw: &str) -> Option<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "t" | "y" => Some(true),
        "0" | "false" | "no" | "off" | "f" | "n" => Some(false),
        _ => None,
    }
}

fn lax_bool_val(v: &PyVal) -> Result<bool, (&'static str, &'static str)> {
    match v {
        PyVal::Bool(b) => Ok(*b),
        PyVal::Int(i) => match i.small {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            Some(_) => Err(("bool_parsing", BOOL_PARSING)),
            None => Err(("bool_type", "Input should be a valid boolean")),
        },
        PyVal::Float(f) if *f == 0.0 => Ok(false),
        PyVal::Float(f) if *f == 1.0 => Ok(true),
        PyVal::Float(f)
            if f.is_finite() && f.fract() == 0.0 && f.abs() < 9_223_372_036_854_775_808.0 =>
        {
            Err(("bool_parsing", BOOL_PARSING))
        }
        PyVal::Float(_) => Err(("bool_type", "Input should be a valid boolean")),
        PyVal::Str(s) => lax_bool_str(s).ok_or(("bool_parsing", BOOL_PARSING)),
        _ => Err(("bool_type", "Input should be a valid boolean")),
    }
}

// --- path and query -------------------------------------------------------

/// A typed `int` path parameter.
pub fn path_int(raw: &str, name: &str, errs: &mut Errors) -> Option<PyInt> {
    match lax_int_str(raw) {
        Ok(v) => Some(v),
        Err((kind, msg)) => {
            errs.push(kind, loc(&["path", name]), msg, PyVal::Str(raw.to_owned()));
            None
        }
    }
}

/// Starlette `request.query_params[name]`: `parse_qsl(keep_blank_values=True)`,
/// the last value wins.
pub fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .filter(|(k, _)| k == name)
        .last()
        .map(|(_, v)| v.into_owned())
}

/// A typed `int` query parameter; `Ok(None)` when absent.
pub fn query_int(query: Option<&str>, name: &str, errs: &mut Errors) -> Option<Option<PyInt>> {
    let Some(raw) = query_value(query, name) else {
        return Some(None);
    };
    match lax_int_str(&raw) {
        Ok(v) => Some(Some(v)),
        Err((kind, msg)) => {
            errs.push(kind, loc(&["query", name]), msg, PyVal::Str(raw));
            None
        }
    }
}

/// A typed `bool` query parameter; `Ok(None)` when absent.
pub fn query_bool(query: Option<&str>, name: &str, errs: &mut Errors) -> Option<Option<bool>> {
    let Some(raw) = query_value(query, name) else {
        return Some(None);
    };
    match lax_bool_str(&raw) {
        Some(v) => Some(Some(v)),
        None => {
            errs.push(
                "bool_parsing",
                loc(&["query", name]),
                BOOL_PARSING,
                PyVal::Str(raw),
            );
            None
        }
    }
}

// --- body -----------------------------------------------------------------

/// What FastAPI made of the request body before model validation.
pub enum Body {
    /// A JSON object: validate the fields.
    Object(Dict),
    /// The body already failed; its error is in `Errors`.
    Invalid,
    /// FastAPI answers this itself, before validation (400 or 500).
    Reject(Response),
}

/// FastAPI's body read for a single pydantic model parameter.
pub(crate) fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .map(|v| {
            v.as_bytes()
                .iter()
                .map(|&b| char::from(b))
                .collect::<String>()
        })
        .is_some_and(|ct| {
            // email.message get_content_type: first `;` part, stripped, lowered,
            // exactly one `/`, else text/plain.
            let main = ct.split(';').next().unwrap_or("").trim().to_lowercase();
            if main.matches('/').count() != 1 {
                return false;
            }
            let (maintype, subtype) = main.split_once('/').unwrap_or(("", ""));
            maintype == "application" && (subtype == "json" || subtype.ends_with("+json"))
        })
}

pub fn json_body(headers: &HeaderMap, bytes: &[u8], errs: &mut Errors) -> Body {
    if bytes.is_empty() {
        errs.push("missing", loc(&["body"]), "Field required", PyVal::Null);
        return Body::Invalid;
    }
    if !is_json_content_type(headers) {
        // The raw bytes reach pydantic; jsonable_encoder decodes them as UTF-8.
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Body::Reject(internal_server_error());
        };
        errs.push(
            "model_attributes_type",
            loc(&["body"]),
            "Input should be a valid dictionary or object to extract fields from",
            PyVal::Str(text.to_owned()),
        );
        return Body::Invalid;
    }
    let parse_failure = || {
        let mut response = (
            StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({"detail": "There was an error parsing the body"})),
        )
            .into_response();
        response.extensions_mut().insert(BodyParseReject);
        Body::Reject(response)
    };
    let Some(text) = py_decode_json_bytes(bytes) else {
        return parse_failure();
    };
    match py_json_loads(&text) {
        Err(JsonError::IntegerTooLong | JsonError::RecursionLimit) => parse_failure(),
        Ok(PyVal::Dict(d)) => Body::Object(d),
        Ok(other) => {
            errs.push(
                "model_attributes_type",
                loc(&["body"]),
                "Input should be a valid dictionary or object to extract fields from",
                other,
            );
            Body::Invalid
        }
        Err(JsonError::Syntax { msg, pos }) => {
            errs.0.clear();
            errs.0.push(ErrItem {
                kind: "json_invalid",
                loc: vec![Loc::Key("body".into()), Loc::Index(pos)],
                msg: "JSON decode error".into(),
                input: PyVal::Dict(Vec::new()),
                ctx: Some(vec![("error".into(), PyVal::Str(msg.into()))]),
            });
            Body::Invalid
        }
    }
}

/// Starlette's plain 500.
pub fn internal_server_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Internal Server Error",
    )
        .into_response()
}

/// Field validators over a decoded body object.
pub struct Model<'a> {
    pub dict: &'a Dict,
}

impl<'a> Model<'a> {
    pub fn new(dict: &'a Dict) -> Self {
        Self { dict }
    }

    fn missing(&self, name: &str, errs: &mut Errors) {
        errs.push(
            "missing",
            loc(&["body", name]),
            "Field required",
            PyVal::Dict(self.dict.clone()),
        );
    }

    fn value(&self, name: &str, errs: &mut Errors) -> Option<&'a PyVal> {
        let v = dict_get(self.dict, name);
        if v.is_none() {
            self.missing(name, errs);
        }
        v
    }

    /// `name: str` (required).
    pub fn str(&self, name: &str, errs: &mut Errors) -> Option<String> {
        let v = self.value(name, errs)?;
        str_at(v, &["body", name], errs)
    }

    /// `name: str = default`; a JSON null is still a `string_type` error.
    pub fn str_or(&self, name: &str, default: &str, errs: &mut Errors) -> Option<String> {
        match dict_get(self.dict, name) {
            None => Some(default.to_owned()),
            Some(v) => str_at(v, &["body", name], errs),
        }
    }

    /// `name: int` (required).
    pub fn int(&self, name: &str, errs: &mut Errors) -> Option<PyInt> {
        let v = self.value(name, errs)?;
        int_at(v, &["body", name], errs)
    }

    /// `name: StrictBool` (required).
    pub fn strict_bool(&self, name: &str, errs: &mut Errors) -> Option<bool> {
        let v = self.required(name, errs)?;
        match v {
            PyVal::Bool(b) => Some(*b),
            _ => {
                errs.push(
                    "bool_type",
                    loc(&["body", name]),
                    "Input should be a valid boolean",
                    v.clone(),
                );
                None
            }
        }
    }

    /// `name: bool` (required).
    pub fn bool(&self, name: &str, errs: &mut Errors) -> Option<bool> {
        let v = self.value(name, errs)?;
        match lax_bool_val(v) {
            Ok(b) => Some(b),
            Err((kind, msg)) => {
                errs.push(kind, loc(&["body", name]), msg, v.clone());
                None
            }
        }
    }

    /// The raw value of an optional field.
    pub fn raw(&self, name: &str) -> Option<&'a PyVal> {
        dict_get(self.dict, name)
    }

    /// The raw value of a required field (pushes `missing`).
    pub fn required(&self, name: &str, errs: &mut Errors) -> Option<&'a PyVal> {
        self.value(name, errs)
    }
}

pub fn str_at(v: &PyVal, at: &[&str], errs: &mut Errors) -> Option<String> {
    match v {
        PyVal::Str(s) => Some(s.clone()),
        other => {
            errs.push(
                "string_type",
                loc(at),
                "Input should be a valid string",
                other.clone(),
            );
            None
        }
    }
}

pub fn int_at(v: &PyVal, at: &[&str], errs: &mut Errors) -> Option<PyInt> {
    match lax_int_val(v) {
        Ok(i) => Some(i),
        Err((kind, msg)) => {
            errs.push(kind, loc(at), msg, v.clone());
            None
        }
    }
}

/// `Literal[...]`: strict equality against the allowed strings.
pub fn literal_at(v: &PyVal, at: &[&str], allowed: &[&str], errs: &mut Errors) -> Option<String> {
    if let PyVal::Str(s) = v
        && allowed.contains(&s.as_str())
    {
        return Some(s.clone());
    }
    let expected = match allowed {
        [] => String::new(),
        [one] => format!("'{one}'"),
        [init @ .., last] => format!(
            "{} or '{last}'",
            init.iter()
                .map(|a| format!("'{a}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    errs.0.push(ErrItem {
        kind: "literal_error",
        loc: loc(at),
        msg: format!("Input should be {expected}"),
        input: v.clone(),
        ctx: Some(vec![("expected".into(), PyVal::Str(expected))]),
    });
    None
}

/// `Field(ge=lo, le=hi)` on an already valid int.
pub fn bounds_at(v: &PyInt, at: &[&str], lo: i64, hi: i64, errs: &mut Errors) -> bool {
    let below = v.small.map_or(v.is_negative(), |n| n < lo);
    let above = v.small.map_or(!v.is_negative(), |n| n > hi);
    if below {
        errs.0.push(ErrItem {
            kind: "greater_than_equal",
            loc: loc(at),
            msg: format!("Input should be greater than or equal to {lo}"),
            input: PyVal::Int(v.clone()),
            ctx: Some(vec![("ge".into(), PyVal::Int(PyInt::from_i64(lo)))]),
        });
        return false;
    }
    if above {
        errs.0.push(ErrItem {
            kind: "less_than_equal",
            loc: loc(at),
            msg: format!("Input should be less than or equal to {hi}"),
            input: PyVal::Int(v.clone()),
            ctx: Some(vec![("le".into(), PyVal::Int(PyInt::from_i64(hi)))]),
        });
        return false;
    }
    true
}

/// `dict_type` for a non-dict value.
pub fn dict_type_at(v: &PyVal, at: &[&str], errs: &mut Errors) {
    errs.push(
        "dict_type",
        loc(at),
        "Input should be a valid dictionary",
        v.clone(),
    );
}

/// Convert parsed JSON to `serde_json` (finite floats only; others become null).
pub fn to_serde(v: &PyVal) -> serde_json::Value {
    match v {
        PyVal::Null | PyVal::TooDeep => serde_json::Value::Null,
        PyVal::Bool(b) => serde_json::Value::Bool(*b),
        PyVal::Int(i) => i
            .small
            .map_or_else(|| serde_json::Value::String(i.text.clone()), Into::into),
        PyVal::Float(f) => serde_json::Number::from_f64(*f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        PyVal::Str(s) => serde_json::Value::String(s.clone()),
        PyVal::List(items) => serde_json::Value::Array(items.iter().map(to_serde).collect()),
        PyVal::Dict(pairs) => serde_json::Value::Object(
            pairs
                .iter()
                .map(|(k, v)| (k.clone(), to_serde(v)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(s: &str) -> (&'static str, usize) {
        let JsonError::Syntax { msg, pos } = py_json_loads(s).unwrap_err() else {
            panic!("expected syntax error")
        };
        (msg, pos)
    }

    #[test]
    fn json_errors_match_cpython() {
        assert_eq!(
            pos("{"),
            ("Expecting property name enclosed in double quotes", 1)
        );
        assert_eq!(pos("{\"role\": }"), ("Expecting value", 9));
        assert_eq!(pos("{\"role\":\"viewer\"} x"), ("Extra data", 18));
        assert_eq!(
            pos("{\"role\":\"a\u{1}\"}"),
            ("Invalid control character at", 10)
        );
        assert_eq!(
            pos("{\"role\":\"viewer"),
            ("Unterminated string starting at", 8)
        );
        assert_eq!(pos("   "), ("Expecting value", 3));
        assert_eq!(pos("{\"role\" \"x\"}"), ("Expecting ':' delimiter", 8));
        assert_eq!(
            pos("{\"role\":\"x\" \"y\":1}"),
            ("Expecting ',' delimiter", 12)
        );
        assert_eq!(pos("{\"role\":\"\\q\"}"), ("Invalid \\escape", 9));
        assert_eq!(
            pos("{'role':'x'}"),
            ("Expecting property name enclosed in double quotes", 1)
        );
        assert_eq!(pos("{\"role\":\"viewer\"}{}"), ("Extra data", 17));
        assert_eq!(pos("01"), ("Extra data", 1));
        assert_eq!(pos("1."), ("Extra data", 1));
        assert_eq!(
            pos("[1,]"),
            ("Illegal trailing comma before end of array", 2)
        );
        assert_eq!(
            pos("{\"a\":1,}"),
            ("Illegal trailing comma before end of object", 6)
        );
    }

    #[test]
    fn json_values_match_cpython() {
        assert_eq!(
            py_json_loads("{\"a\":1,\"b\":2,\"a\":3}").unwrap(),
            PyVal::Dict(vec![
                ("a".into(), PyVal::Int(PyInt::from_i64(3))),
                ("b".into(), PyVal::Int(PyInt::from_i64(2))),
            ])
        );
        assert!(matches!(py_json_loads("1e999").unwrap(), PyVal::Float(f) if f == f64::INFINITY));
        let big = py_json_loads("99999999999999999999").unwrap();
        assert_eq!(
            big,
            PyVal::Int(PyInt {
                small: None,
                text: "99999999999999999999".into()
            })
        );
        assert_eq!(py_decode_json_bytes(b"\xef\xbb\xbf{}").unwrap(), "{}");
    }

    #[test]
    fn float_repr_matches_python() {
        for (v, s) in [
            (5.5, "5.5"),
            (1e20, "1e+20"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1e-5, "1e-05"),
            (1e-4, "0.0001"),
            (-0.0, "-0.0"),
            (123_456_789.123, "123456789.123"),
            (1.5e300, "1.5e+300"),
            (2.5e-7, "2.5e-07"),
            (100.0, "100.0"),
        ] {
            assert_eq!(py_float_repr(v), s);
        }
    }

    #[test]
    fn lax_int_matches_pydantic() {
        for (raw, ok) in [
            ("5", Some("5")),
            (" 5 ", Some("5")),
            ("+5", Some("5")),
            ("5_0", Some("50")),
            ("1.0", Some("1")),
            ("1.00", Some("1")),
            ("05", Some("5")),
            ("-0", Some("0")),
            ("\u{a0}5", Some("5")),
            ("1.", None),
            ("1.0_0", None),
            ("_5", None),
            ("5_", None),
            ("5__0", None),
            ("+_5", None),
            ("1e3", None),
            ("0x10", None),
            ("", None),
            ("\u{663}", None),
            ("\u{1c}5", None),
        ] {
            assert_eq!(
                lax_int_str(raw).ok().map(|i| i.text),
                ok.map(str::to_owned),
                "{raw:?}"
            );
        }
        assert_eq!(
            lax_int_str(&"9".repeat(4301)).unwrap_err().0,
            "int_parsing_size"
        );
    }

    #[test]
    fn review_repeated_keys_keep_first_position() {
        let value = py_json_loads(r#"{"b":1,"a":2,"\u0062":3,"c":4,"a":5}"#).unwrap();
        assert_eq!(py_dumps(&value, Dumps::Response), r#"{"b":3,"a":5,"c":4}"#);
    }

    #[test]
    fn review_wide_object_finishes_quickly() {
        use std::time::{Duration, Instant};
        let fields = (0..40_000)
            .map(|i| format!(r#""key{i}":0"#))
            .collect::<Vec<_>>()
            .join(",");
        let raw = format!("{{{fields}}}");
        let start = Instant::now();
        let PyVal::Dict(pairs) = py_json_loads(&raw).unwrap() else {
            panic!()
        };
        assert_eq!(pairs.len(), 40_000);
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "wide object took {:?}",
            start.elapsed()
        );
    }
}
