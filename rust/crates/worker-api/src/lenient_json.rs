//! Python 3.x `json.loads`-compatible iterative JSON parser for the Rust worker (§7 #52):
//! - Accepts `NaN`, `Infinity`, `-Infinity` and numbers past `f64` (e.g. `1e400`) as non-finite
//!   numbers rather than syntax errors, so validation can classify them as `finite_number`.
//! - Accepts lone UTF-16 surrogates (e.g. `\uD800`) as valid string data.
//! - Uses an explicit heap stack so nesting deeper than 128 never fails with recursion limit.
//! - Preserves arbitrary-precision integers past `u64` as exact decimal strings so probe
//!   fingerprint hashing matches Python's exact integer serialization byte-for-byte.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonFinite {
    NaN,
    PosInfinity,
    NegInfinity,
}

/// String representation that can carry lone UTF-16 surrogates (as Python `str` does).
/// Equality and ordering follow Python `str` semantics (lexicographical over Unicode
/// code points, with lone surrogates kept at their U+D800..=U+DFFF code point values).
#[derive(Debug, Clone)]
pub enum PyString {
    Utf8(String),
    /// Raw UTF-16 code units when a lone surrogate was present.
    Wtf16(Vec<u16>),
}

impl PyString {
    pub fn as_utf8(&self) -> Option<&str> {
        match self {
            Self::Utf8(s) => Some(s.as_str()),
            Self::Wtf16(_) => None,
        }
    }

    pub fn has_lone_surrogate(&self) -> bool {
        matches!(self, Self::Wtf16(_))
    }

    fn code_points(&self) -> Vec<u32> {
        match self {
            Self::Utf8(s) => s.chars().map(|c| c as u32).collect(),
            Self::Wtf16(units) => {
                let mut out = Vec::with_capacity(units.len());
                let mut i = 0;
                while i < units.len() {
                    let u1 = units[i];
                    if (0xD800..=0xDBFF).contains(&u1)
                        && i + 1 < units.len()
                        && (0xDC00..=0xDFFF).contains(&units[i + 1])
                    {
                        let u2 = units[i + 1];
                        let cp = 0x10000 + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                        out.push(cp);
                        i += 2;
                    } else {
                        out.push(u1 as u32);
                        i += 1;
                    }
                }
                out
            }
        }
    }
}

impl PartialEq for PyString {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for PyString {}

impl PartialOrd for PyString {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PyString {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Utf8(a), Self::Utf8(b)) => a.cmp(b),
            _ => self.code_points().cmp(&other.code_points()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PyJson {
    Null,
    Bool(bool),
    /// Exact arbitrary-precision integer in base 10 (e.g. `"18446744073709551616"`).
    Int(String),
    /// Finite IEEE-754 floating-point number.
    Float(f64),
    /// `NaN`, `Infinity`, `-Infinity`, or float overflow (`1e400`, `-1e400`).
    NonFinite(NonFinite),
    String(PyString),
    Array(Vec<PyJson>),
    Object(Vec<(PyString, PyJson)>),
}

/// Drop nested JSON iteratively. A response can be much deeper than the
/// parser's ordinary test fixtures, and recursively dropping each `Vec` would
/// overflow the native stack even though parsing itself is iterative.
impl Drop for PyJson {
    fn drop(&mut self) {
        // Take only the children. Moving `self` itself into the work list
        // would drop an emptied container here, which re-enters this impl
        // without end. Each emptied node below drops with no children, so
        // its own drop returns at once.
        let mut pending: Vec<Self> = match self {
            Self::Array(items) => std::mem::take(items),
            Self::Object(entries) => std::mem::take(entries)
                .into_iter()
                .map(|(_, value)| value)
                .collect(),
            _ => return,
        };
        while let Some(mut value) = pending.pop() {
            match &mut value {
                Self::Array(items) => pending.extend(std::mem::take(items)),
                Self::Object(entries) => {
                    pending.extend(std::mem::take(entries).into_iter().map(|(_, value)| value));
                }
                Self::Null
                | Self::Bool(_)
                | Self::Int(_)
                | Self::Float(_)
                | Self::NonFinite(_)
                | Self::String(_) => {}
            }
        }
    }
}

impl PyJson {
    pub fn is_non_finite(&self) -> bool {
        matches!(self, Self::NonFinite(_))
    }

    pub fn get(&self, key: &str) -> Option<&PyJson> {
        let Self::Object(entries) = self else {
            return None;
        };
        entries
            .iter()
            .rev()
            .find(|(k, _)| k.as_utf8() == Some(key))
            .map(|(_, v)| v)
    }

    /// Canonical compact JSON matching Python `json.dumps(val, sort_keys=True, separators=(",", ":"))`
    /// (with `ensure_ascii=True`, Python `float.__repr__`, and exact arbitrary-precision integers).
    pub fn to_canonical_json(&self) -> String {
        let mut out = String::new();
        self.write_canonical(&mut out);
        out
    }

    /// 16-character SHA-256 hex digest of the canonical Python JSON representation,
    /// matching `app/health_probe.py:185` (`hexdigest()[:16]`).
    pub fn probe_fingerprint(&self) -> String {
        let canonical = self.to_canonical_json();
        let digest = Sha256::digest(canonical.as_bytes());
        let mut hex = String::with_capacity(16);
        for b in &digest[..8] {
            let _ = write!(hex, "{b:02x}");
        }
        hex
    }

    fn write_canonical(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Int(digits) => out.push_str(digits),
            Self::Float(f) => write_py_float(*f, out),
            Self::NonFinite(NonFinite::NaN) => out.push_str("NaN"),
            Self::NonFinite(NonFinite::PosInfinity) => out.push_str("Infinity"),
            Self::NonFinite(NonFinite::NegInfinity) => out.push_str("-Infinity"),
            Self::String(s) => write_py_string(s, out),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_canonical(out);
                }
                out.push(']');
            }
            Self::Object(entries) => {
                // Python dict deduplicates with last-key-wins and sort_keys=True sorts by key.
                let mut sorted: BTreeMap<&PyString, &PyJson> = BTreeMap::new();
                for (k, v) in entries {
                    sorted.insert(k, v);
                }
                out.push('{');
                for (i, (k, v)) in sorted.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_py_string(k, out);
                    out.push(':');
                    v.write_canonical(out);
                }
                out.push('}');
            }
        }
    }
}

/// CPython `float.__repr__` (`PyOS_double_to_string(..., 'r', 0, Py_DTSF_ADD_DOT_0, ...)`):
/// shortest round-trip decimal digits, fixed notation for `-4 < point <= 16`, otherwise
/// scientific notation with explicit sign and at least 2 exponent digits (`1e+16`, `1e-07`,
/// `1.5e+300`, `-0.0`).
fn write_py_float(value: f64, out: &mut String) {
    if value == 0.0 {
        if value.is_sign_negative() {
            out.push_str("-0.0");
        } else {
            out.push_str("0.0");
        }
        return;
    }
    // CPython repr takes the fewest significant digits that read back to the
    // same float, rounded half to even. Rust's Display shortest form can round
    // an exact tie the other way (1658206780088562.25 gives ...562.3, CPython
    // ...562.2). Rust's fixed-precision mode rounds half to even, so take the
    // first precision that round-trips. Reformat to Python's notation below.
    let shortest = (0..=16)
        .map(|precision| format!("{value:.precision$e}"))
        .find(|text| text.parse::<f64>().ok() == Some(value))
        .unwrap_or_else(|| format!("{value:e}"));
    let (sign, shortest) = shortest
        .strip_prefix('-')
        .map_or(("", shortest.as_str()), |rest| ("-", rest));
    let (mantissa, exponent) =
        shortest
            .split_once(['e', 'E'])
            .map_or((shortest, 0), |(mantissa, exponent)| {
                (
                    mantissa,
                    exponent.parse::<i32>().expect("valid float exponent"),
                )
            });
    let decimal_point = mantissa.find('.').unwrap_or(mantissa.len());
    let mut digits = mantissa.replace('.', "");
    let mut point = decimal_point as i32 + exponent;
    let leading_zeroes = digits.bytes().take_while(|&byte| byte == b'0').count();
    if leading_zeroes == digits.len() {
        out.push_str(sign);
        out.push_str("0.0");
        return;
    }
    digits.drain(..leading_zeroes);
    point -= leading_zeroes as i32;
    let scientific_exponent = point - 1;
    if !(-4..16).contains(&scientific_exponent) {
        // A fixed-form shortest string such as Rust's `123000000000000000000`
        // has insignificant zeroes that CPython omits in `1.23e+20`.
        let digits = digits.trim_end_matches('0');
        let (first, rest) = digits.split_at(1);
        let mark = if scientific_exponent < 0 { '-' } else { '+' };
        out.push_str(sign);
        out.push_str(first);
        if !rest.is_empty() {
            out.push('.');
            out.push_str(rest);
        }
        let _ = write!(out, "e{mark}{:02}", scientific_exponent.abs());
    } else if point <= 0 {
        out.push_str(sign);
        out.push_str("0.");
        for _ in 0..point.unsigned_abs() {
            out.push('0');
        }
        out.push_str(&digits);
    } else if (point as usize) < digits.len() {
        let (whole, fraction) = digits.split_at(point as usize);
        out.push_str(sign);
        out.push_str(whole);
        out.push('.');
        out.push_str(fraction);
    } else {
        out.push_str(sign);
        out.push_str(&digits);
        for _ in 0..(point as usize - digits.len()) {
            out.push('0');
        }
        out.push_str(".0");
    }
}

fn write_py_string(s: &PyString, out: &mut String) {
    out.push('"');
    match s {
        PyString::Utf8(text) => {
            for ch in text.chars() {
                escape_char_ascii(ch, out);
            }
        }
        PyString::Wtf16(units) => {
            for &u in units {
                escape_utf16_unit_ascii(u, out);
            }
        }
    }
    out.push('"');
}

fn escape_char_ascii(ch: char, out: &mut String) {
    let cp = ch as u32;
    if cp <= 0xFFFF {
        escape_utf16_unit_ascii(cp as u16, out);
    } else {
        let mut pair = [0u16; 2];
        for &mut u in ch.encode_utf16(&mut pair) {
            let _ = write!(out, "\\u{u:04x}");
        }
    }
}

fn escape_utf16_unit_ascii(u: u16, out: &mut String) {
    match u {
        0x22 => out.push_str("\\\""),
        0x5C => out.push_str("\\\\"),
        0x08 => out.push_str("\\b"),
        0x0C => out.push_str("\\f"),
        0x0A => out.push_str("\\n"),
        0x0D => out.push_str("\\r"),
        0x09 => out.push_str("\\t"),
        0x20..=0x7E => out.push(u as u8 as char),
        _ => {
            let _ = write!(out, "\\u{u:04x}");
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonSyntaxError {
    pub offset: usize,
    pub message: String,
}

impl fmt::Display for JsonSyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "JSON syntax error at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for JsonSyntaxError {}

enum Frame {
    Array(Vec<PyJson>),
    Object {
        entries: Vec<(PyString, PyJson)>,
        pending_key: Option<PyString>,
    },
}

/// CPython's `sys.get_int_max_str_digits()` default limit (CVE-2020-10735).
pub const MAX_INT_STR_DIGITS: usize = 4300;

/// Parse JSON with Python 3.x `json.loads` semantics (iterative, unlimited depth).
pub fn parse_python_json(input: &str) -> Result<PyJson, JsonSyntaxError> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<Frame> = Vec::new();
    let mut expecting_value = true;
    let mut root: Option<PyJson> = None;

    let skip_ws = |p: &mut usize| {
        while *p < bytes.len() && matches!(bytes[*p], b' ' | b'\t' | b'\n' | b'\r') {
            *p += 1;
        }
    };

    loop {
        skip_ws(&mut pos);
        if expecting_value {
            if pos >= bytes.len() {
                return Err(JsonSyntaxError {
                    offset: pos,
                    message: "unexpected end of input".into(),
                });
            }
            let val = match bytes[pos] {
                b'[' => {
                    pos += 1;
                    skip_ws(&mut pos);
                    if pos < bytes.len() && bytes[pos] == b']' {
                        pos += 1;
                        Some(PyJson::Array(Vec::new()))
                    } else {
                        stack.push(Frame::Array(Vec::new()));
                        None
                    }
                }
                b'{' => {
                    pos += 1;
                    skip_ws(&mut pos);
                    if pos < bytes.len() && bytes[pos] == b'}' {
                        pos += 1;
                        Some(PyJson::Object(Vec::new()))
                    } else {
                        let key = parse_string(input, &mut pos)?;
                        skip_ws(&mut pos);
                        if pos >= bytes.len() || bytes[pos] != b':' {
                            return Err(JsonSyntaxError {
                                offset: pos,
                                message: "expected ':'".into(),
                            });
                        }
                        pos += 1;
                        stack.push(Frame::Object {
                            entries: Vec::new(),
                            pending_key: Some(key),
                        });
                        None
                    }
                }
                b'"' => Some(PyJson::String(parse_string(input, &mut pos)?)),
                b't' => {
                    expect_literal(bytes, &mut pos, b"true")?;
                    Some(PyJson::Bool(true))
                }
                b'f' => {
                    expect_literal(bytes, &mut pos, b"false")?;
                    Some(PyJson::Bool(false))
                }
                b'n' => {
                    expect_literal(bytes, &mut pos, b"null")?;
                    Some(PyJson::Null)
                }
                b'N' => {
                    expect_literal(bytes, &mut pos, b"NaN")?;
                    Some(PyJson::NonFinite(NonFinite::NaN))
                }
                b'I' => {
                    expect_literal(bytes, &mut pos, b"Infinity")?;
                    Some(PyJson::NonFinite(NonFinite::PosInfinity))
                }
                b'-' if bytes[pos..].starts_with(b"-Infinity") => {
                    pos += 9;
                    Some(PyJson::NonFinite(NonFinite::NegInfinity))
                }
                b'-' | b'0'..=b'9' => Some(parse_number(bytes, &mut pos)?),
                _ => {
                    return Err(JsonSyntaxError {
                        offset: pos,
                        message: "unexpected character".into(),
                    });
                }
            };

            if let Some(mut completed) = val {
                loop {
                    match stack.last_mut() {
                        None => {
                            root = Some(completed);
                            expecting_value = false;
                            break;
                        }
                        Some(Frame::Array(items)) => {
                            items.push(completed);
                            skip_ws(&mut pos);
                            if pos < bytes.len() && bytes[pos] == b',' {
                                let comma = pos;
                                pos += 1;
                                skip_ws(&mut pos);
                                // Python 3.13+: "Illegal trailing comma before end of array",
                                // reported at the comma.
                                if pos < bytes.len() && bytes[pos] == b']' {
                                    return Err(JsonSyntaxError {
                                        offset: comma,
                                        message: "trailing comma".into(),
                                    });
                                }
                                expecting_value = true;
                                break;
                            } else if pos < bytes.len() && bytes[pos] == b']' {
                                pos += 1;
                                let Some(Frame::Array(done)) = stack.pop() else {
                                    unreachable!()
                                };
                                completed = PyJson::Array(done);
                                continue;
                            } else {
                                return Err(JsonSyntaxError {
                                    offset: pos,
                                    message: "expected ',' or ']'".into(),
                                });
                            }
                        }
                        Some(Frame::Object {
                            entries,
                            pending_key,
                        }) => {
                            let key = pending_key.take().expect("pending key");
                            entries.push((key, completed));
                            skip_ws(&mut pos);
                            if pos < bytes.len() && bytes[pos] == b',' {
                                let comma = pos;
                                pos += 1;
                                skip_ws(&mut pos);
                                // Python 3.13+: "Illegal trailing comma before end of object",
                                // reported at the comma.
                                if pos < bytes.len() && bytes[pos] == b'}' {
                                    return Err(JsonSyntaxError {
                                        offset: comma,
                                        message: "trailing comma".into(),
                                    });
                                }
                                let next_key = parse_string(input, &mut pos)?;
                                skip_ws(&mut pos);
                                if pos >= bytes.len() || bytes[pos] != b':' {
                                    return Err(JsonSyntaxError {
                                        offset: pos,
                                        message: "expected ':'".into(),
                                    });
                                }
                                pos += 1;
                                *pending_key = Some(next_key);
                                expecting_value = true;
                                break;
                            } else if pos < bytes.len() && bytes[pos] == b'}' {
                                pos += 1;
                                let Some(Frame::Object { entries: done, .. }) = stack.pop() else {
                                    unreachable!()
                                };
                                completed = PyJson::Object(done);
                                continue;
                            } else {
                                return Err(JsonSyntaxError {
                                    offset: pos,
                                    message: "expected ',' or '}'".into(),
                                });
                            }
                        }
                    }
                }
                if root.is_some() {
                    break;
                }
            }
        } else {
            break;
        }
    }

    skip_ws(&mut pos);
    if pos != bytes.len() {
        return Err(JsonSyntaxError {
            offset: pos,
            message: "trailing data".into(),
        });
    }
    root.ok_or(JsonSyntaxError {
        offset: pos,
        message: "empty input".into(),
    })
}

fn expect_literal(bytes: &[u8], pos: &mut usize, lit: &[u8]) -> Result<(), JsonSyntaxError> {
    if bytes[*pos..].starts_with(lit) {
        *pos += lit.len();
        Ok(())
    } else {
        Err(JsonSyntaxError {
            offset: *pos,
            message: "invalid literal".into(),
        })
    }
}

fn parse_number(bytes: &[u8], pos: &mut usize) -> Result<PyJson, JsonSyntaxError> {
    let start = *pos;
    if bytes[*pos] == b'-' {
        *pos += 1;
    }
    if *pos >= bytes.len() {
        return Err(JsonSyntaxError {
            offset: *pos,
            message: "incomplete number".into(),
        });
    }
    if bytes[*pos] == b'0' {
        *pos += 1;
    } else if bytes[*pos].is_ascii_digit() {
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
    } else {
        return Err(JsonSyntaxError {
            offset: *pos,
            message: "invalid number".into(),
        });
    }
    let mut is_float = false;
    if *pos < bytes.len() && bytes[*pos] == b'.' {
        is_float = true;
        *pos += 1;
        let frac_start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == frac_start {
            return Err(JsonSyntaxError {
                offset: *pos,
                message: "expected digit after decimal point".into(),
            });
        }
    }
    if *pos < bytes.len() && matches!(bytes[*pos], b'e' | b'E') {
        is_float = true;
        *pos += 1;
        if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
            *pos += 1;
        }
        let exp_start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == exp_start {
            return Err(JsonSyntaxError {
                offset: *pos,
                message: "expected digit in exponent".into(),
            });
        }
    }
    let text = std::str::from_utf8(&bytes[start..*pos]).expect("ascii number");
    if !is_float {
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.len() > MAX_INT_STR_DIGITS {
            return Err(JsonSyntaxError {
                offset: start,
                message: format!(
                    "Exceeds the limit ({MAX_INT_STR_DIGITS} digits) for integer string conversion"
                ),
            });
        }
        if text == "-0" {
            return Ok(PyJson::Int("0".to_owned()));
        }
        return Ok(PyJson::Int(text.to_owned()));
    }
    match text.parse::<f64>() {
        Ok(f) if f.is_finite() => Ok(PyJson::Float(f)),
        Ok(f) if f.is_sign_negative() => Ok(PyJson::NonFinite(NonFinite::NegInfinity)),
        Ok(_) => Ok(PyJson::NonFinite(NonFinite::PosInfinity)),
        Err(_) => Err(JsonSyntaxError {
            offset: start,
            message: "unparseable float".into(),
        }),
    }
}

fn parse_hex4(bytes: &[u8], pos: &mut usize) -> Result<u16, JsonSyntaxError> {
    if *pos + 4 > bytes.len() {
        return Err(JsonSyntaxError {
            offset: *pos,
            message: "incomplete unicode escape".into(),
        });
    }
    if !bytes[*pos..*pos + 4].iter().all(u8::is_ascii_hexdigit) {
        return Err(JsonSyntaxError {
            offset: *pos,
            message: "invalid hex digit".into(),
        });
    }
    let hex = std::str::from_utf8(&bytes[*pos..*pos + 4]).expect("ascii hex");
    let val = u16::from_str_radix(hex, 16).expect("4 ascii hex digits");
    *pos += 4;
    Ok(val)
}

fn parse_string(input: &str, pos: &mut usize) -> Result<PyString, JsonSyntaxError> {
    let bytes = input.as_bytes();
    if *pos >= bytes.len() || bytes[*pos] != b'"' {
        return Err(JsonSyntaxError {
            offset: *pos,
            message: "expected '\"'".into(),
        });
    }
    *pos += 1;
    let mut utf8 = String::new();
    let mut wtf16: Option<Vec<u16>> = None;

    let push_char = |ch: char, u8_buf: &mut String, u16_buf: &mut Option<Vec<u16>>| {
        if let Some(buf) = u16_buf.as_mut() {
            let mut tmp = [0u16; 2];
            buf.extend_from_slice(ch.encode_utf16(&mut tmp));
        } else {
            u8_buf.push(ch);
        }
    };

    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b == b'"' {
            *pos += 1;
            return Ok(match wtf16 {
                Some(units) => PyString::Wtf16(units),
                None => PyString::Utf8(utf8),
            });
        }
        if b < 0x20 {
            return Err(JsonSyntaxError {
                offset: *pos,
                message: "unescaped control character".into(),
            });
        }
        if b == b'\\' {
            *pos += 1;
            if *pos >= bytes.len() {
                return Err(JsonSyntaxError {
                    offset: *pos,
                    message: "unterminated escape".into(),
                });
            }
            let esc = bytes[*pos];
            *pos += 1;
            match esc {
                b'"' => push_char('"', &mut utf8, &mut wtf16),
                b'\\' => push_char('\\', &mut utf8, &mut wtf16),
                b'/' => push_char('/', &mut utf8, &mut wtf16),
                b'b' => push_char('\x08', &mut utf8, &mut wtf16),
                b'f' => push_char('\x0c', &mut utf8, &mut wtf16),
                b'n' => push_char('\n', &mut utf8, &mut wtf16),
                b'r' => push_char('\r', &mut utf8, &mut wtf16),
                b't' => push_char('\t', &mut utf8, &mut wtf16),
                b'u' => {
                    let u1 = parse_hex4(bytes, pos)?;
                    if (0xD800..=0xDBFF).contains(&u1)
                        && *pos + 6 <= bytes.len()
                        && bytes[*pos] == b'\\'
                        && bytes[*pos + 1] == b'u'
                    {
                        let saved = *pos;
                        *pos += 2;
                        let u2 = parse_hex4(bytes, pos)?;
                        if (0xDC00..=0xDFFF).contains(&u2) {
                            let cp =
                                0x10000 + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                            if let Some(ch) = char::from_u32(cp) {
                                push_char(ch, &mut utf8, &mut wtf16);
                                continue;
                            }
                        }
                        *pos = saved;
                    }
                    if (0xD800..=0xDFFF).contains(&u1) {
                        // Lone surrogate: promote to Wtf16 to match Python's str semantics.
                        let buf = wtf16.get_or_insert_with(|| utf8.encode_utf16().collect());
                        buf.push(u1);
                    } else if let Some(ch) = char::from_u32(u1 as u32) {
                        push_char(ch, &mut utf8, &mut wtf16);
                    }
                }
                _ => {
                    return Err(JsonSyntaxError {
                        offset: *pos - 1,
                        message: "invalid escape character".into(),
                    });
                }
            }
            continue;
        }
        // Regular UTF-8 character(s) from the already-validated `&str` input.
        // Never re-validate the remaining tail, so parsing stays O(N).
        if wtf16.is_none() {
            let chunk_start = *pos;
            while *pos < bytes.len() {
                let c = bytes[*pos];
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                *pos += 1;
            }
            utf8.push_str(&input[chunk_start..*pos]);
        } else {
            let ch = input[*pos..].chars().next().expect("non-empty tail");
            push_char(ch, &mut utf8, &mut wtf16);
            *pos += ch.len_utf8();
        }
    }
    Err(JsonSyntaxError {
        offset: *pos,
        message: "unterminated string".into(),
    })
}
