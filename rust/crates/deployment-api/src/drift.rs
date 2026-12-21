//! Line-by-line port of Python 3.x `app/drift.py` (container drift detection and move advice).
//!
//! Compares a running container's reported `shape` with what a redeploy from the
//! current catalog + recorded deployment spec would build, returning each
//! difference in exact 3.x wording.
//!
//! The inputs are JSON as Python decodes it, so every `str(x)`, `str(x or "")`,
//! truthiness test and `x or []` iteration follows Python's rules (the `py_*` helpers).
//! Where 3.x raises, `_instance_drift` (`app/main.py:4666`) reports no drift for the copy:
//! [`container_drift`] then returns no finding and [`move_advice`] returns [`Raised`].
//!
//! Known gaps, none reachable from a catalog the loader accepted or a shape a worker sends:
//! Python's `\d` and `int()` also read non-ASCII decimal digits (here only `0-9`), its `\w`
//! does not match combining marks (Rust's does), and `repr()` of a non-Latin-1 character
//! Python deems unprintable is not escaped here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use cashpilot_i18n::Catalog as Messages;
use regex::Regex;
use serde_json::{Map, Value, json};

pub use crate::plan::catalog_fingerprint;

/// Repositories CashPilot builds itself (`images/<slug>/`). The catalog pins their tag.
/// Matches `app/drift.py:32`.
pub const OWN_IMAGE_PREFIX: &str = "drumsergio/cashpilot-";

/// Linux default ephemeral port range (`app/constants.py:78`).
pub const EPHEMERAL_PORTS: (u16, u16) = (32768, 60999);

/// Maximum UDP ports published by a `udp_port_range` (`app/catalog.py:95`).
pub const MAX_UDP_PORTS: usize = 300;

/// Per-network-namespace sysctl for reserving ports (`app/drift.py:136`).
pub const RESERVED_PORTS_SYSCTL: &str = "net.ipv4.ip_local_reserved_ports";

/// Sysctl drop-in path (`app/drift.py:138`).
pub const RESERVED_PORTS_FILE: &str = "/etc/sysctl.d/90-mysterium-ports.conf";

/// ROCm device path (`app/gpu.py:50`).
pub const KFD: &str = "/dev/kfd";

/// Allowed AMD/Intel render node paths (`app/gpu.py:48`).
pub const RENDER_NODE_CEILING: [&str; 8] = [
    "/dev/dri/renderD128",
    "/dev/dri/renderD129",
    "/dev/dri/renderD130",
    "/dev/dri/renderD131",
    "/dev/dri/renderD132",
    "/dev/dri/renderD133",
    "/dev/dri/renderD134",
    "/dev/dri/renderD135",
];

/// Port of `app/constants.py:100` (`drift_warnings_enabled`).
/// On unless `CASHPILOT_DRIFT_WARNINGS` is set to `0`, `off`, `false`, or `no`.
pub fn drift_warnings_enabled() -> bool {
    match std::env::var("CASHPILOT_DRIFT_WARNINGS") {
        Ok(val) => !matches!(
            val.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        ),
        Err(_) => true,
    }
}

/// Returns true iff `deployed_by` is in `constants.CASHPILOT_DEPLOYED` (`{"worker", "direct"}`).
pub fn is_cashpilot_deployed(deployed_by: Option<&str>) -> bool {
    matches!(deployed_by, Some("worker" | "direct"))
}

/// 3.x raised here; `_instance_drift` then reports nothing for the copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Raised;

type Py<T> = Result<T, Raised>;

// ---------------------------------------------------------------------------
// Python semantics over JSON-decoded values
// ---------------------------------------------------------------------------

fn truthy(v: Option<&Value>) -> bool {
    v.is_some_and(crate::present)
}

/// `str(x)`.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// `str(x or "")`; a missing key is Python's `None`.
fn py_str_or_empty(v: Option<&Value>) -> String {
    match v {
        Some(v) if crate::present(v) => py_str(v),
        _ => String::new(),
    }
}

/// `repr(x)`.
fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(f)) => py_float_repr(f),
            _ => n.to_string(),
        },
        Value::String(s) => py_str_repr(s),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", py_str_repr(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `repr(float)`: the shortest digits that round-trip, positional for exponents -4..16.
fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_owned();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if f == 0.0 {
        return format!("{sign}0.0");
    }
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if !(-4..16).contains(&exp) {
        let (first, rest) = digits.split_at(1);
        let frac = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let exp_sign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{first}{frac}e{exp_sign}{:02}", exp.unsigned_abs());
    }
    if exp < 0 {
        let zeros = "0".repeat(exp.unsigned_abs() as usize - 1);
        return format!("{sign}0.{zeros}{digits}");
    }
    let int_len = exp as usize + 1;
    if digits.len() > int_len {
        format!("{sign}{}.{}", &digits[..int_len], &digits[int_len..])
    } else {
        format!("{sign}{digits}{}.0", "0".repeat(int_len - digits.len()))
    }
}

/// `repr(str)`, exact for Latin-1.
fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..=0xa0).contains(&(c as u32)) || c == '\u{ad}' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `str.strip()`: Unicode whitespace and the ASCII separators `\x1c`-`\x1f`.
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// `for item in (x or [])`: a list's items, a string's characters, a dict's keys.
/// A truthy number or bool is not iterable.
fn py_iter(v: Option<&Value>) -> Py<Vec<Value>> {
    match v {
        Some(v) if crate::present(v) => match v {
            Value::Array(items) => Ok(items.clone()),
            Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
            Value::Object(map) => Ok(map.keys().cloned().map(Value::String).collect()),
            _ => Err(Raised),
        },
        _ => Ok(Vec::new()),
    }
}

/// `a == b` for JSON-decoded values (`1 == 1.0 == True`).
fn py_eq(a: &Value, b: &Value) -> bool {
    let num = |v: &Value| match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => matches!((num(a), num(b)), (Some(x), Some(y)) if x == y),
    }
}

/// `int(x)`: `Ok(None)` where 3.x raises ValueError, `Err` where it raises TypeError.
fn py_int(v: &Value) -> Py<Option<i64>> {
    match v {
        Value::Bool(b) => Ok(Some(i64::from(*b))),
        Value::Number(n) => Ok(n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64))),
        Value::String(s) => Ok(py_int_str(s)),
        _ => Err(Raised),
    }
}

/// `int(str)` in base 10: surrounding whitespace, one sign, single underscores between digits.
fn py_int_str(s: &str) -> Option<i64> {
    let s = py_strip(s);
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '_')
    {
        return None;
    }
    let value: i64 = digits.replace('_', "").parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `int(rng.get("max_ports") or catalog.MAX_UDP_PORTS)`.
fn max_ports(rng: &Map<String, Value>) -> Py<Option<i64>> {
    match rng.get("max_ports") {
        Some(v) if crate::present(v) => py_int(v),
        _ => Ok(Some(MAX_UDP_PORTS as i64)),
    }
}

/// Strings of a raw `set(x or [])`; `others` keeps the hashable non-strings.
struct RawSet {
    strings: BTreeSet<String>,
    others: Vec<Value>,
}

impl RawSet {
    fn of(v: Option<&Value>) -> Py<Self> {
        let mut strings = BTreeSet::new();
        let mut others = Vec::new();
        for item in py_iter(v)? {
            match item {
                Value::String(s) => {
                    strings.insert(s);
                }
                Value::Array(_) | Value::Object(_) => return Err(Raised),
                other => others.push(other),
            }
        }
        Ok(Self { strings, others })
    }

    fn contains_other(&self, v: &Value) -> bool {
        self.others.iter().any(|o| py_eq(o, v))
    }
}

/// `", ".join(sorted(values))` over a set that must hold only strings.
fn names(values: &BTreeSet<String>) -> String {
    values.iter().cloned().collect::<Vec<_>>().join(", ")
}

/// `want - have` named, where a non-string left in it makes `_names` raise.
fn missing_names(want: &RawSet, have: &RawSet) -> Py<Option<String>> {
    if want.others.iter().any(|v| !have.contains_other(v)) {
        return Err(Raised);
    }
    let missing: BTreeSet<String> = want.strings.difference(&have.strings).cloned().collect();
    Ok((!missing.is_empty()).then(|| names(&missing)))
}

// ---------------------------------------------------------------------------
// The catalog helpers drift.py calls
// ---------------------------------------------------------------------------

/// `_caps`.
fn caps(values: Option<&Value>) -> Py<BTreeSet<String>> {
    Ok(py_iter(values)?
        .iter()
        .map(|cap| {
            let upper = py_str(cap).to_uppercase();
            upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned()
        })
        .collect())
}

/// `_device_target`.
fn device_target(spec: &Value) -> String {
    let raw = py_str(spec);
    let parts: Vec<&str> = raw.split(':').collect();
    let target = match parts.get(1) {
        Some(s) if !s.is_empty() => s,
        _ => parts[0],
    };
    target.trim_end_matches('/').to_owned()
}

/// `_volume_targets`: a list target is kept even when only `/` was given (it becomes "").
fn volume_targets(volumes: Option<&Value>) -> BTreeSet<String> {
    let mut targets = BTreeSet::new();
    match volumes {
        Some(Value::Object(map)) => {
            for spec in map.values() {
                if let Some(spec) = spec.as_object() {
                    let bind = py_str_or_empty(spec.get("bind"));
                    let bind = bind.trim_end_matches('/');
                    if !bind.is_empty() {
                        targets.insert(bind.to_owned());
                    }
                }
            }
        }
        Some(Value::Array(items)) => {
            for mapping in items {
                let raw = py_str(mapping);
                let parts: Vec<&str> = raw.split(':').collect();
                if let Some(target) = parts.get(1).filter(|s| !s.is_empty()) {
                    targets.insert(target.trim_end_matches('/').to_owned());
                }
            }
        }
        _ => {}
    }
    targets
}

fn port_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:(?P<address>[^:]+):)?(?P<host>[0-9]+):(?P<container>[0-9]+)(?:/(?P<protocol>tcp|udp))?$",
        )
        .expect("valid port regex")
    })
}

/// A run of ASCII digits as `int()` reads it, `None` past `u32`.
fn small_int(digits: &str) -> Option<u32> {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.len() > 9 {
        return None;
    }
    Some(trimmed.parse().unwrap_or(0))
}

/// `catalog.parse_port(mapping)[0]`, `None` where it raises ValueError.
fn parse_port_key(mapping: &Value) -> Option<String> {
    let raw = py_str(mapping);
    let caps = port_re().captures(py_strip(&raw))?;
    let host = small_int(caps.name("host")?.as_str())?;
    let container = small_int(caps.name("container")?.as_str())?;
    if !(1..=65535).contains(&host) || !(1..=65535).contains(&container) {
        return None;
    }
    if let Some(addr) = caps.name("address")
        && addr.as_str().parse::<std::net::Ipv4Addr>().is_err()
    {
        return None;
    }
    let proto = caps.name("protocol").map_or("tcp", |m| m.as_str());
    Some(format!("{container}/{proto}"))
}

/// `_catalog_port_keys`.
fn catalog_port_keys(docker_conf: &Map<String, Value>) -> Py<BTreeSet<String>> {
    Ok(py_iter(docker_conf.get("ports"))?
        .iter()
        .filter_map(parse_port_key)
        .collect())
}

/// `_split_ref`: "latest" for no tag, "" for a reference with a digest.
fn split_ref(r: &str) -> (&str, &str) {
    let (reference, digest) = r.split_once('@').unwrap_or((r, ""));
    let slash = reference.rfind('/');
    let colon = reference.rfind(':');
    if let Some(c) = colon
        && slash.is_none_or(|s| c > s)
    {
        return (&reference[..c], &reference[c + 1..]);
    }
    (reference, if digest.is_empty() { "latest" } else { "" })
}

fn serial_device_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/dev/tty(?:USB|ACM)[0-9]$").expect("valid serial regex"))
}

/// 3.x `r"\$\{(\w+)\}"`. Python's `\w` is `str.isalnum()` or `_`: the letter and number
/// categories only. Rust's `\w` also takes combining marks, connector punctuation and join
/// controls, and so would take `${TOKEN\u{301}}` for a placeholder that 3.x leaves as text.
fn var_placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{([\p{L}\p{N}_]+)\}").expect("valid placeholder regex"))
}

/// `re.fullmatch(r"(\d{1,5}):(\d{1,5})", value)` as two ints.
fn parse_port_range(raw: &str) -> Option<(i64, i64)> {
    let (start, end) = raw.split_once(':')?;
    let field = |s: &str| {
        (!s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<i64>().ok())
            .flatten()
    };
    Some((field(start)?, field(end)?))
}

/// `catalog.expand_udp_range(value, cap)` keys, `None` where it raises ValueError.
fn expand_udp_range(value: &str, cap: i64) -> Option<BTreeSet<String>> {
    let value = py_strip(value);
    if value.is_empty() {
        return Some(BTreeSet::new());
    }
    let (start, end) = value.split_once(':')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(start) || !digits(end) {
        return None;
    }
    let (first, last) = (small_int(start)?, small_int(end)?);
    if !(1 <= first && first <= last && last <= 65535) {
        return None;
    }
    if i64::from(last) - i64::from(first) + 1 > cap {
        return None;
    }
    Some((first..=last).map(|p| format!("{p}/udp")).collect())
}

/// `catalog.fence_gated(svc)`, raising where `svc["docker"]` is truthy and not a dict.
fn fence_gated(docker_conf: &Map<String, Value>) -> bool {
    docker_conf.get("fence_gated") == Some(&Value::Bool(true))
}

/// `svc.get("docker") or {}`.
fn docker_conf_of(svc: &Map<String, Value>) -> Py<Map<String, Value>> {
    match svc.get("docker") {
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(v) if crate::present(v) => Err(Raised),
        _ => Ok(Map::new()),
    }
}

struct GpuGrant {
    nvidia: bool,
    rocm: bool,
}

/// `gpu.spec_of(svc)`.
fn gpu_spec_of(docker_conf: &Map<String, Value>) -> Option<GpuGrant> {
    let block = docker_conf.get("gpu")?.as_object()?;
    let vendor = block.get("vendor")?.as_str()?;
    if !matches!(vendor, "nvidia" | "amd" | "intel") {
        return None;
    }
    match block.get("count") {
        None => {}
        Some(Value::String(s)) if s == "all" => {}
        Some(Value::Number(n)) if n.as_i64() == Some(1) => {}
        _ => return None,
    }
    Some(GpuGrant {
        nvidia: vendor == "nvidia",
        rocm: block.get("rocm") == Some(&Value::Bool(true)),
    })
}

/// `arch.family(machine)`.
fn arch_family(machine: Option<&str>) -> Option<&'static str> {
    let raw = py_strip(machine.filter(|m| !m.is_empty())?).to_lowercase();
    match raw.as_str() {
        "x86_64" | "amd64" => Some("amd64"),
        "aarch64" | "arm64" | "arm64-v8a" | "armv8l" => Some("arm64"),
        "armv7l" | "armv6l" | "armhf" | "armeabi-v7a" | "arm" => Some("arm"),
        _ => None,
    }
}

/// `arch.image_for(docker_conf, machine)`: the raw `image`, or a stripped per-arch override.
fn image_for(docker_conf: &Map<String, Value>, worker_arch: Option<&str>) -> Option<Value> {
    let image = docker_conf.get("image").cloned();
    let (Some(by_arch), Some(fam)) = (
        docker_conf.get("image_by_arch").and_then(Value::as_object),
        arch_family(worker_arch),
    ) else {
        return image;
    };
    match by_arch.get(fam).and_then(Value::as_str).map(py_strip) {
        Some(over) if !over.is_empty() => Some(Value::String(over.to_owned())),
        _ => image,
    }
}

// ---------------------------------------------------------------------------
// shlex and the command template
// ---------------------------------------------------------------------------

/// Why Python's `shlex.split` raised ValueError.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShlexError {
    /// "No closing quotation"
    NoClosingQuotation,
    /// "No escaped character"
    NoEscapedCharacter,
}

#[derive(Clone, Copy)]
enum LexState {
    Whitespace,
    Word,
    Quote(char),
    Escape(EscapedFrom),
}

#[derive(Clone, Copy)]
enum EscapedFrom {
    Word,
    DoubleQuote,
}

/// Python `shlex.split(s)` (`posix=True`, `whitespace_split=True`, no comments): a port of
/// `shlex.read_token`. Only space, tab, CR and LF split; inside double quotes a backslash
/// escapes only `"` and `\`; outside quotes it escapes any character, a newline included.
pub fn shlex_split(input: &str) -> Result<Vec<String>, ShlexError> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut state = LexState::Whitespace;
    let mut chars = input.chars();
    loop {
        let next = chars.next();
        match state {
            LexState::Whitespace => match next {
                None => break,
                Some(' ' | '\t' | '\r' | '\n') => {}
                Some('\\') => state = LexState::Escape(EscapedFrom::Word),
                Some(q @ ('\'' | '"')) => state = LexState::Quote(q),
                Some(c) => {
                    token.push(c);
                    state = LexState::Word;
                }
            },
            LexState::Word => match next {
                None => {
                    tokens.push(std::mem::take(&mut token));
                    break;
                }
                Some(' ' | '\t' | '\r' | '\n') => {
                    tokens.push(std::mem::take(&mut token));
                    state = LexState::Whitespace;
                }
                Some(q @ ('\'' | '"')) => state = LexState::Quote(q),
                Some('\\') => state = LexState::Escape(EscapedFrom::Word),
                Some(c) => token.push(c),
            },
            LexState::Quote(q) => match next {
                None => return Err(ShlexError::NoClosingQuotation),
                Some(c) if c == q => state = LexState::Word,
                Some('\\') if q == '"' => state = LexState::Escape(EscapedFrom::DoubleQuote),
                Some(c) => token.push(c),
            },
            LexState::Escape(from) => {
                let Some(c) = next else {
                    return Err(ShlexError::NoEscapedCharacter);
                };
                if matches!(from, EscapedFrom::DoubleQuote) && c != '\\' && c != '"' {
                    token.push('\\');
                }
                token.push(c);
                state = match from {
                    EscapedFrom::Word => LexState::Word,
                    EscapedFrom::DoubleQuote => LexState::Quote('"'),
                };
            }
        }
    }
    // A word always holds a character or was quoted, so every one is emitted, "" included.
    Ok(tokens)
}

/// Python `shlex.quote`.
fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_owned();
    }
    let safe = s.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
    });
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

/// `orchestrator.filled_catalog_command(template, env)` for a string template:
/// `Ok(None)` for an empty one, `Err` where `shlex.split` raises ValueError.
fn filled_catalog_command(
    template: &str,
    env: &BTreeMap<String, String>,
) -> Result<Option<String>, ShlexError> {
    if template.is_empty() {
        return Ok(None);
    }
    if !template.contains("${") {
        return Ok(Some(template.to_owned()));
    }
    let filled: Vec<String> = shlex_split(template)?
        .into_iter()
        .map(|tok| {
            var_placeholder_re()
                .replace_all(&tok, |caps: &regex::Captures<'_>| {
                    env.get(&caps[1])
                        .cloned()
                        .unwrap_or_else(|| caps[0].to_owned())
                })
                .into_owned()
        })
        .collect();
    Ok(Some(
        filled
            .iter()
            .map(|t| shlex_quote(t))
            .collect::<Vec<_>>()
            .join(" "),
    ))
}

/// Port of `app/drift.py:122` (`same_docker_command`) for string commands.
pub fn same_docker_command(a: Option<&str>, b: Option<&str>) -> bool {
    let a = a.unwrap_or("");
    let b = b.unwrap_or("");
    match (shlex_split(a), shlex_split(b)) {
        (Ok(ta), Ok(tb)) => ta == tb,
        _ => a == b,
    }
}

/// `same_docker_command(a, b)` with `a` as JSON: a truthy non-string raises AttributeError
/// inside, which falls back to `(a or "") == (b or "")`.
fn same_docker_command_value(a: Option<&Value>, b: Option<&str>) -> bool {
    match a {
        Some(Value::String(s)) => same_docker_command(Some(s), b),
        Some(v) if crate::present(v) => py_eq(v, &Value::String(b.unwrap_or("").to_owned())),
        _ => same_docker_command(None, b),
    }
}

// ---------------------------------------------------------------------------
// move_advice and container_drift
// ---------------------------------------------------------------------------

/// Port of `app/drift.py:141` (`move_advice`). `Ok(None)` for any container but a fence-gated
/// one still on the host's network.
pub fn move_advice(
    svc: &Value,
    shape: &Value,
    recorded: Option<&Value>,
    isolation_mode: Option<&str>,
    messages: &Messages<'_>,
) -> Result<Option<Value>, Raised> {
    let Some(svc) = svc.as_object().filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if !shape.is_object() {
        return Ok(None);
    }
    let docker_conf = docker_conf_of(svc)?;
    if !fence_gated(&docker_conf) {
        return Ok(None);
    }
    if shape.get("network_mode").and_then(Value::as_str) != Some("host") {
        return Ok(None);
    }
    let name = svc
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("it");
    let reason_key = match isolation_mode {
        Some("on") => "reason.fence.move.on",
        Some("operator") => "reason.fence.move.operator",
        Some("legacy") => "reason.fence.move.legacy",
        Some("off") => "reason.fence.move.off",
        Some("unsupported") => "reason.fence.move.unsupported",
        _ => "reason.fence.move.no_mode",
    };
    let action = messages.t(reason_key, &json!({ "service": name, "it": "it" }));
    let redeploy = matches!(isolation_mode, Some("on" | "operator"));

    let rng = docker_conf.get("udp_port_range").and_then(Value::as_object);
    let key = rng.map_or_else(String::new, |r| py_str_or_empty(r.get("env")));
    let value = if key.is_empty() {
        String::new()
    } else {
        let env = recorded_env(recorded)?;
        py_strip(&py_str_or_empty(env.and_then(|e| e.get(&key)))).to_owned()
    };
    let parsed = parse_port_range(&value);
    let cap = match rng {
        Some(r) => max_ports(r)?.ok_or(Raised)?,
        None => MAX_UDP_PORTS as i64,
    };
    let low = i64::from(EPHEMERAL_PORTS.0);
    let high = i64::from(EPHEMERAL_PORTS.1);
    let mut default_val = String::new();
    for v in py_iter(docker_conf.get("env"))? {
        let v = v.as_object().ok_or(Raised)?;
        if v.get("key") == Some(&Value::String(key.clone())) {
            default_val = py_str_or_empty(v.get("default"));
            break;
        }
    }
    let example = match parse_port_range(&default_val) {
        Some((d1, d2)) if d2 + 100 < low => format!(", such as {}:{}", d1 + 100, d2 + 100),
        _ => String::new(),
    };
    let warning = match parsed {
        Some((m1, m2)) if m2 - m1 + 1 > cap => Some(format!(
            "Its recorded {key}, {value}, spans {} ports, more than the {cap} a deploy publishes, so the redeploy is refused until it is narrower. Before you redeploy, set {key} to a free range of at most {cap} ports below {low} other than the default{example} (a value equal to the default keeps the recorded one), and change the router forward to match.",
            m2 - m1 + 1
        )),
        Some((m1, m2)) if m1 <= high && m2 >= low => Some(format!(
            "Its recorded {key}, {value}, overlaps Linux's ephemeral range ({low}-{high}), which the redeploy keeps: on its own network every port in it is published, and one a host program holds fails the start. Before you redeploy, set {key} to a free range below {low} other than the default{example} (a value equal to the default keeps the recorded one), and change the router forward to match. Or keep this range and reserve it on the host, so the kernel stops handing its ports out. First read sysctl {RESERVED_PORTS_SYSCTL}: if it lists ranges, add {m1}-{m2} to them, comma-separated, and use the whole list below, or the write drops them. Then run sudo sysctl -w {RESERVED_PORTS_SYSCTL}={m1}-{m2}, and put the line {RESERVED_PORTS_SYSCTL} = {m1}-{m2} in {RESERVED_PORTS_FILE} so it survives a reboot. That stops automatic picks only: a program that binds one of these ports by number still fails the start. If you've reserved this range on the host, you can redeploy."
        )),
        _ => None,
    };

    Ok(Some(json!({
        "action": action,
        "redeploy": redeploy,
        "warning": warning,
    })))
}

/// `(recorded or {}).get("env") or {}`: `None` for no env, raising for a truthy non-dict.
fn recorded_env(recorded: Option<&Value>) -> Py<Option<&Map<String, Value>>> {
    match recorded.and_then(|r| r.get("env")) {
        Some(Value::Object(env)) => Ok(Some(env)),
        Some(v) if crate::present(v) => Err(Raised),
        _ => Ok(None),
    }
}

/// Port of `app/drift.py:204` (`container_drift`), as `_instance_drift` sees it: a check that
/// raises in 3.x finds nothing.
pub fn container_drift(
    svc: &Value,
    shape: &Value,
    recorded: Option<&Value>,
    custom_image: Option<&str>,
    worker_arch: Option<&str>,
) -> Vec<String> {
    drift(svc, shape, recorded, custom_image, worker_arch).unwrap_or_default()
}

fn drift(
    svc: &Value,
    shape: &Value,
    recorded: Option<&Value>,
    custom_image: Option<&str>,
    worker_arch: Option<&str>,
) -> Py<Vec<String>> {
    let (Some(svc), Some(shape)) = (svc.as_object().filter(|m| !m.is_empty()), shape.as_object())
    else {
        return Ok(Vec::new());
    };
    let docker_conf = docker_conf_of(svc)?;
    let mut found = Vec::new();

    // Capabilities, devices and the entrypoint always come from the catalog.
    let want_caps = caps(docker_conf.get("cap_add"))?;
    let have_caps = caps(shape.get("cap_add"))?;
    let missing_caps: BTreeSet<String> = want_caps.difference(&have_caps).cloned().collect();
    if !missing_caps.is_empty() {
        let pronoun = if missing_caps.len() == 1 {
            "it"
        } else {
            "them"
        };
        found.push(format!(
            "missing {}, which the catalog now grants; the container was made without {pronoun}",
            names(&missing_caps)
        ));
    }
    let extra_caps: BTreeSet<String> = have_caps.difference(&want_caps).cloned().collect();
    if !extra_caps.is_empty() {
        found.push(format!(
            "still has {}, which the catalog no longer grants",
            names(&extra_caps)
        ));
    }

    let mut want_devices: BTreeSet<String> = py_iter(docker_conf.get("devices"))?
        .iter()
        .map(device_target)
        .filter(|d| !d.is_empty())
        .collect();
    let have_devices = RawSet::of(shape.get("devices"))?;
    if !have_devices.others.is_empty() {
        // A non-string device is never the catalog's: it lands in the extras, whose
        // `", ".join` raises (or the serial regex does first).
        return Err(Raised);
    }
    let have_devices = have_devices.strings;
    let mut serial_devices = BTreeSet::new();
    if docker_conf.get("serial_devices") == Some(&Value::Bool(true)) {
        match recorded {
            None => {
                serial_devices = have_devices
                    .iter()
                    .filter(|d| serial_device_re().is_match(d))
                    .cloned()
                    .collect();
            }
            Some(rec) => {
                let rec_env = rec.get("env").and_then(Value::as_object);
                let raw_serial = match rec_env.and_then(|e| e.get("SERIAL_DEVICE").map(Some)) {
                    Some(v) => v.cloned(),
                    None => {
                        let mut default = None;
                        for v in py_iter(docker_conf.get("env"))? {
                            if let Some(v) = v.as_object()
                                && v.get("key") == Some(&json!("SERIAL_DEVICE"))
                            {
                                default = Some(v.get("default").cloned().unwrap_or(Value::Null));
                                break;
                            }
                        }
                        default.or(Some(json!("")))
                    }
                };
                let chosen = py_str_or_empty(raw_serial.as_ref());
                let chosen = py_strip(&chosen);
                if serial_device_re().is_match(chosen) {
                    want_devices.insert(chosen.to_owned());
                }
            }
        }
    }
    let missing_devices: BTreeSet<String> =
        want_devices.difference(&have_devices).cloned().collect();
    if !missing_devices.is_empty() {
        found.push(format!(
            "missing device {}, which the catalog now passes in",
            names(&missing_devices)
        ));
    }
    let grant = gpu_spec_of(&docker_conf);
    let nvidia_grant = grant.as_ref().is_some_and(|g| g.nvidia);
    let gpu_devices: BTreeSet<String> = match &grant {
        Some(g) if !g.nvidia => have_devices
            .iter()
            .filter(|d| RENDER_NODE_CEILING.contains(&d.as_str()) || (g.rocm && d.as_str() == KFD))
            .cloned()
            .collect(),
        _ => BTreeSet::new(),
    };
    let extra_devices: BTreeSet<String> = have_devices
        .iter()
        .filter(|d| {
            !want_devices.contains(*d) && !gpu_devices.contains(*d) && !serial_devices.contains(*d)
        })
        .cloned()
        .collect();
    if !extra_devices.is_empty() {
        found.push(format!(
            "still has device {}, which the catalog no longer passes in",
            names(&extra_devices)
        ));
    }
    if shape.contains_key("gpu") {
        let have_requests: BTreeSet<String> =
            py_iter(shape.get("gpu"))?.iter().map(py_str).collect();
        let extra: BTreeSet<String> = have_requests
            .iter()
            .filter(|r| !(nvidia_grant && r.as_str() == "nvidia"))
            .cloned()
            .collect();
        if !extra.is_empty() {
            found.push(format!(
                "still has GPU access ({} device request), which the catalog no longer grants",
                names(&extra)
            ));
        }
        if nvidia_grant && !have_requests.contains("nvidia") {
            found.push("missing GPU, which the catalog now passes in".to_owned());
        }
    }
    if let Some(g) = &grant
        && !g.nvidia
    {
        if !gpu_devices
            .iter()
            .any(|d| RENDER_NODE_CEILING.contains(&d.as_str()))
        {
            found.push("missing GPU, which the catalog now passes in".to_owned());
        } else if g.rocm && !gpu_devices.contains(KFD) {
            found.push(format!(
                "missing device {KFD}, which the catalog now passes in"
            ));
        }
    }

    if truthy(shape.get("privileged")) && !truthy(docker_conf.get("privileged")) {
        found.push("runs privileged, which CashPilotClub no longer allows".to_owned());
    }

    if let Some(Value::Array(entrypoint)) = docker_conf.get("entrypoint")
        && !entrypoint.is_empty()
    {
        let want: Vec<Value> = entrypoint
            .iter()
            .map(|p| Value::String(py_str(p)))
            .collect();
        if !shape
            .get("entrypoint")
            .is_some_and(|have| py_eq(have, &Value::Array(want)))
        {
            found.push("starts with a different entrypoint than the catalog declares".to_owned());
        }
    }

    // Network mode and ports: the record wins on a redeploy, the catalog otherwise; a
    // fence-gated service's namespace is the catalog's alone.
    let empty = Map::new();
    let rec = recorded
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .unwrap_or(&empty);
    let gated = fence_gated(&docker_conf);
    let network_mode = if !gated && rec.contains_key("network_mode") {
        rec.get("network_mode")
    } else {
        docker_conf.get("network_mode")
    };
    let want_host = network_mode == Some(&json!("host"));
    let have_host = shape.get("network_mode") == Some(&json!("host"));
    if want_host != have_host {
        if want_host {
            found.push("uses its own network, but should share the host's".to_owned());
        } else if gated {
            let reach = if have_caps.contains("NET_ADMIN") {
                "its NET_ADMIN reaches the host's firewall"
            } else {
                "the LAN fence does not cover it"
            };
            found.push(format!("shares the host's network, where {reach}"));
        } else {
            found.push("shares the host's network".to_owned());
        }
    } else if !want_host {
        let recorded_ports = if gated { None } else { rec.get("ports") };
        let mut want_ports = if truthy(recorded_ports) {
            RawSet::of(recorded_ports)?
        } else {
            RawSet {
                strings: catalog_port_keys(&docker_conf)?,
                others: Vec::new(),
            }
        };
        if gated && let Some(ui) = docker_conf.get("ui_port").and_then(Value::as_object) {
            let port = ui.get("port").map_or_else(|| "None".to_owned(), py_str);
            want_ports.strings.insert(format!("{port}/tcp"));
        }
        if gated && let Some(rng) = docker_conf.get("udp_port_range").and_then(Value::as_object) {
            let env_key = rng.get("env").unwrap_or(&Value::Null);
            if matches!(env_key, Value::Array(_) | Value::Object(_)) {
                // `dict.get` with an unhashable key.
                return Err(Raised);
            }
            let from_record = match rec.get("env") {
                Some(Value::Object(env)) => env_key.as_str().and_then(|k| env.get(k)).cloned(),
                Some(v) if crate::present(v) => return Err(Raised),
                _ => None,
            };
            let value = match from_record.filter(crate::present) {
                Some(v) => Some(v),
                None => {
                    let mut default = None;
                    for v in py_iter(docker_conf.get("env"))? {
                        let v = v.as_object().ok_or(Raised)?;
                        if py_eq(v.get("key").unwrap_or(&Value::Null), env_key) {
                            default = Some(v.get("default").cloned().unwrap_or(Value::Null));
                            break;
                        }
                    }
                    default
                }
            };
            let value = py_str_or_empty(value.as_ref());
            if let Some(cap) = max_ports(rng)?
                && let Some(expanded) = expand_udp_range(&value, cap)
            {
                want_ports.strings.extend(expanded);
            }
        }
        let have_ports = RawSet::of(shape.get("ports"))?;
        if let Some(missing) = missing_names(&want_ports, &have_ports)? {
            found.push(format!("does not publish port {missing}"));
        }
    }
    if gated {
        match shape.get("restart_policy") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s == "no" => {}
            Some(policy) => found.push(format!(
                "Docker starts it on its own (restart policy {}), before the worker has confirmed the LAN fence",
                py_str(policy)
            )),
        }
    }

    // Mounts: a redeploy keeps the recorded ones and adds the ones the catalog gained.
    let mut want_mounts = volume_targets(docker_conf.get("volumes"));
    want_mounts.extend(volume_targets(rec.get("volumes")));
    let have_mounts = RawSet::of(shape.get("mounts"))?;
    let missing_mounts: BTreeSet<String> = want_mounts
        .difference(&have_mounts.strings)
        .cloned()
        .collect();
    if !missing_mounts.is_empty() {
        found.push(format!(
            "has no mount at {}, which the catalog now declares",
            names(&missing_mounts)
        ));
    }

    // Env: the keys a redeploy always sets to something (required, or with a default),
    // leaving out the ones the command template carries.
    let have_env = RawSet::of(shape.get("env_keys"))?;
    let command_text = py_str_or_empty(docker_conf.get("command"));
    let in_command: BTreeSet<String> = var_placeholder_re()
        .captures_iter(&command_text)
        .map(|c| c[1].to_owned())
        .collect();
    let mut want_env = RawSet {
        strings: BTreeSet::new(),
        others: Vec::new(),
    };
    for var in py_iter(docker_conf.get("env"))? {
        let Some(var) = var.as_object() else {
            continue;
        };
        let Some(key) = var.get("key").filter(|k| crate::present(k)) else {
            continue;
        };
        if matches!(key, Value::Array(_) | Value::Object(_)) {
            return Err(Raised);
        }
        if key.as_str().is_some_and(|k| in_command.contains(k))
            || truthy(var.get("seed_file"))
            || !(truthy(var.get("required")) || !py_str_or_empty(var.get("default")).is_empty())
        {
            continue;
        }
        match key {
            Value::String(k) => {
                want_env.strings.insert(k.clone());
            }
            other => want_env.others.push(other.clone()),
        }
    }
    if let Some(missing) = missing_names(&want_env, &have_env)? {
        found.push(format!(
            "has no {missing} setting, which the catalog now sets"
        ));
    }

    // The command carries credentials, so the worker never reports it. The record holds
    // the one this container was made with; a redeploy fills the catalog's current template
    // from the same recorded env.
    if !rec.is_empty() && rec.contains_key("command") {
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        for var in py_iter(docker_conf.get("env"))? {
            let Some(var) = var.as_object() else {
                continue;
            };
            match var.get("key") {
                None | Some(Value::Array(_) | Value::Object(_)) => return Err(Raised),
                Some(Value::String(k)) => {
                    let value = var.get("default").map_or_else(String::new, py_str);
                    env.insert(k.clone(), value);
                }
                Some(_) => {}
            }
        }
        match rec.get("env") {
            Some(Value::Object(rec_env)) => {
                for (k, v) in rec_env {
                    env.insert(k.clone(), py_str(v));
                }
            }
            Some(v) if crate::present(v) => return Err(Raised),
            _ => {}
        }
        let recorded_command = rec.get("command");
        let same = match docker_conf.get("command") {
            Some(Value::String(template)) => match filled_catalog_command(template, &env) {
                Ok(expected) => Some(same_docker_command_value(
                    recorded_command,
                    expected.as_deref(),
                )),
                // An invalid command template cannot be compared to the recorded one.
                Err(_) => None,
            },
            // A list or dict template is returned as it is unless it holds "${", and
            // `shlex.split` of it raises AttributeError: only an equal non-string record matches.
            Some(t @ (Value::Array(_) | Value::Object(_))) if crate::present(t) => {
                let holds_placeholder = match t {
                    Value::Array(items) => items.contains(&json!("${")),
                    _ => t.get("${").is_some(),
                };
                if holds_placeholder {
                    return Err(Raised);
                }
                Some(
                    recorded_command
                        .is_some_and(|a| !a.is_string() && crate::present(a) && py_eq(a, t)),
                )
            }
            Some(t) if crate::present(t) => return Err(Raised),
            _ => Some(same_docker_command_value(recorded_command, None)),
        };
        if same == Some(false) {
            found.push("runs an older command; the catalog has changed it since".to_owned());
        }
    }

    // CashPilot's own images are pinned, so a different tag is an image a fix never reached.
    let want_image = match custom_image.filter(|s| !s.is_empty()) {
        Some(s) => Value::String(s.to_owned()),
        None => image_for(&docker_conf, worker_arch)
            .filter(crate::present)
            .unwrap_or_else(|| json!("")),
    };
    let have_image = py_str_or_empty(shape.get("image"));
    if gated
        && crate::present(&want_image)
        && !have_image.is_empty()
        && !py_eq(&Value::String(have_image.clone()), &want_image)
    {
        found.push(format!(
            "runs {have_image}; the catalog pins {}",
            py_str(&want_image)
        ));
        return Ok(found);
    }
    let Value::String(want_image) = want_image else {
        return Err(Raised);
    };
    if want_image.starts_with(OWN_IMAGE_PREFIX) && !have_image.is_empty() {
        let (w_repo, w_tag) = split_ref(&want_image);
        let (h_repo, h_tag) = split_ref(&have_image);
        if w_repo == h_repo && !w_tag.is_empty() && !h_tag.is_empty() && w_tag != h_tag {
            found.push(format!(
                "runs {h_repo}:{h_tag}; the catalog now pins {w_tag}"
            ));
        }
    }

    Ok(found)
}
