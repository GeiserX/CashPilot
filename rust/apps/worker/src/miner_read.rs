//! Read operator-configured LAN miners and keep only the heartbeat's public schema
//! (`app/miner_read.py`).
//!
//! Security and resilience invariants matching 3.x:
//! - At most 64 targets, each <= 200 ASCII printable chars, `axeos://` (80) or `cgminer://` (4028).
//! - Only private LAN addresses (`10/8`, `172.16/12`, `192.168/16`, `fc00::/7` minus
//!   `fd00:ec2::254`), with IPv4-mapped IPv6 unmapped before checking.
//! - DNS names are resolved once per read with a 3 s timeout; EVERY returned address must be
//!   allowed, and connections pin directly to the checked IP.
//! - AxeOS HTTP uses `no_proxy`, no redirects, `Accept-Encoding: identity`, 3 s timeout, 256 KiB cap.
//! - CGMiner TCP uses 3 s timeout, 256 KiB cap, NUL-terminated JSON object.
//! - Per-device budget is 10 s across all resolved addresses; all targets are read concurrently.
//! - No value returned by a device is ever written to logs.

use std::{
    collections::{BTreeMap, HashSet},
    future::Future,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, LazyLock},
    time::Duration,
};

use chrono::{DateTime, NaiveDate, TimeZone, Timelike, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

pub const MAX_DEVICES: usize = 64;
const MAX_ENTRY_LEN: usize = 200;
pub const READ_TIMEOUT: Duration = Duration::from_secs(3);
/// One device read, every address its name resolves to included.
pub const READ_BUDGET: Duration = Duration::from_secs(10);
pub const MAX_BYTES: usize = 262_144;
pub const READ_INTERVAL: Duration = Duration::from_secs(60);
pub const STALE_AFTER: Duration = Duration::from_secs(180);

const IPV6_METADATA: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

static AUTHORITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\[[0-9a-fA-F:.]+\]|[a-zA-Z0-9.-]+)(?::[0-9]{1,5})?$").expect("authority")
});
static DNS_LABEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$").expect("dns label"));
static SCHEME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*$").expect("scheme"));
static HTTP_ERROR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^HTTP [1-5][0-9]{2}$").expect("http error"));
static DIFFICULTY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]+(?:\.[0-9]+)?)([kMGTPE]?)$").expect("difficulty"));
static PRINTABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}\p{P}\p{S} ]*$").expect("printable"));
static TIMESTAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[T ]([0-9]{2}):([0-9]{2}):([0-9]{2})(?:[.,]([0-9]+))?(?:(Z)|([+-])([0-9]{2}):([0-9]{2})|([+-])([0-9]{2})([0-9]{2}))$",
    )
    .expect("timestamp")
});

const KNOWN_ERRORS: &[&str] = &[
    "unreachable",
    "timed out",
    "refused (401)",
    "not JSON",
    "too large",
    "address not allowed",
    "no figures",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinerTarget {
    pub url: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Copy)]
struct Bounds(f64, f64);

const RATE_BOUNDS: Bounds = Bounds(0.0, 1e6);
const DIFF_BOUNDS: Bounds = Bounds(0.0, 1e21);
const TEMP_BOUNDS: Bounds = Bounds(-40.0, 150.0);
const WATT_BOUNDS: Bounds = Bounds(0.0, 20_000.0);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type MinerResolver =
    Arc<dyn Fn(&str, u16) -> BoxFuture<'static, Result<Vec<IpAddr>, String>> + Send + Sync>;
pub type ConnectOverride = Arc<dyn Fn(IpAddr, u16) -> SocketAddr + Send + Sync>;

fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

/// Allowed LAN addresses (`app/miner_read.py:_allowed`): RFC1918 or ULA (`fc00::/7`),
/// never the IPv6 cloud metadata address `fd00:ec2::254`, with IPv4-mapped IPv6 unmapped.
pub fn addr_allowed(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
        }
        IpAddr::V6(v6) => v6 != IPV6_METADATA && (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn printable(s: &str) -> bool {
    PRINTABLE_RE.is_match(s)
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[derive(Debug, Default)]
struct Endpoint {
    scheme: String,
    host: String,
    port: u16,
    has_port: bool,
    path: String,
    addr: Option<IpAddr>,
}

fn parse_endpoint(raw: &str) -> Option<Endpoint> {
    if !raw.is_ascii() || !printable(raw) || raw.contains(' ') {
        return None;
    }
    let colon = raw.find(':')?;
    if colon == 0 || !SCHEME_RE.is_match(&raw[..colon]) || !raw[colon + 1..].starts_with("//") {
        return None;
    }
    let mut ep = Endpoint {
        scheme: raw[..colon].to_ascii_lowercase(),
        ..Endpoint::default()
    };
    let rest = &raw[colon + 3..];
    let netloc = match rest.find(['/', '?', '#']) {
        Some(end) => {
            let after = &rest[end..];
            if after.starts_with('/') {
                ep.path = after[..after.find(['?', '#']).unwrap_or(after.len())].to_owned();
            }
            &rest[..end]
        }
        None => rest,
    };
    if !AUTHORITY_RE.is_match(netloc) {
        return None;
    }
    let (host_part, port_part);
    if let Some(inner) = netloc.strip_prefix('[') {
        let closing = inner.find(']')?;
        host_part = &inner[..closing];
        let tail = &inner[closing + 1..];
        port_part = if tail.is_empty() { "" } else { &tail[1..] };
        ep.has_port = !tail.is_empty();
        host_part.parse::<Ipv6Addr>().ok()?;
    } else if let Some(i) = netloc.find(':') {
        host_part = &netloc[..i];
        port_part = &netloc[i + 1..];
        ep.has_port = true;
    } else {
        host_part = netloc;
        port_part = "";
    }
    if ep.has_port {
        let port: u32 = port_part.parse().ok()?;
        if port == 0 || port > 65535 {
            return None;
        }
        ep.port = port as u16;
    }
    ep.host = host_part.to_ascii_lowercase();
    if ep.host.is_empty() {
        return None;
    }
    if let Ok(addr) = ep.host.parse::<IpAddr>() {
        ep.addr = Some(addr);
        return Some(ep);
    }
    let name = ep.host.strip_suffix('.').unwrap_or(&ep.host);
    if name.len() > 253 || !name.split('.').all(|l| DNS_LABEL_RE.is_match(l)) {
        return None;
    }
    Some(ep)
}

fn netloc(host: &str, port: u16) -> String {
    let authority = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if port == 0 {
        authority
    } else {
        format!("{authority}:{port}")
    }
}

enum TargetErr {
    NotAllowed,
    Malformed,
}

fn parse_target(raw: &str) -> Result<MinerTarget, TargetErr> {
    if raw.len() > MAX_ENTRY_LEN {
        return Err(TargetErr::Malformed);
    }
    let ep = parse_endpoint(raw).ok_or(TargetErr::Malformed)?;
    let default_port = match ep.scheme.as_str() {
        "axeos" => 80,
        "cgminer" => 4028,
        _ => return Err(TargetErr::Malformed),
    };
    if !ep.path.is_empty() || raw.contains(['?', '#']) {
        return Err(TargetErr::Malformed);
    }
    let host = match ep.addr {
        Some(addr) => {
            if !addr_allowed(addr) {
                return Err(TargetErr::NotAllowed);
            }
            unmap(addr).to_string()
        }
        None => ep.host.clone(),
    };
    Ok(MinerTarget {
        url: format!("{}://{}", ep.scheme, netloc(&host, ep.port)),
        protocol: ep.scheme,
        host,
        port: if ep.port == 0 { default_port } else { ep.port },
    })
}

/// Parse `CASHPILOT_MINERS` (`app/miner_read.py:parse_targets`).
pub fn parse_targets(raw: &str) -> (Vec<MinerTarget>, Vec<String>) {
    if py_strip(raw).is_empty() {
        return (Vec::new(), Vec::new());
    }
    let entries: Vec<&str> = raw.splitn(MAX_DEVICES + 1, ',').collect();
    if entries.len() > MAX_DEVICES {
        return (
            Vec::new(),
            vec![format!(
                "CASHPILOT_MINERS accepts up to {MAX_DEVICES} entries"
            )],
        );
    }
    let mut targets = Vec::new();
    let mut errors = Vec::new();
    let mut seen = HashSet::new();
    for (idx, entry) in entries.iter().enumerate() {
        let trimmed = py_strip(entry);
        match parse_target(trimmed) {
            Err(TargetErr::NotAllowed) => {
                errors.push(truncate(
                    &format!("{trimmed}: address not allowed"),
                    MAX_ENTRY_LEN,
                ));
            }
            Err(TargetErr::Malformed) => {
                // Never echo the entry: a malformed URL may contain a password.
                errors.push(format!(
                    "Miner entry {}: expected axeos://host[:port] or cgminer://host[:port]",
                    idx + 1
                ));
            }
            Ok(target) => {
                if seen.insert((target.protocol.clone(), target.host.clone(), target.port)) {
                    targets.push(target);
                }
            }
        }
    }
    (targets, errors)
}

fn py_json_to_value(
    node: &cashpilot_worker_api::lenient_json::PyJson,
    depth: usize,
) -> Option<Value> {
    use cashpilot_worker_api::lenient_json::PyJson;
    if depth > 128 {
        return None;
    }
    Some(match node {
        PyJson::Null | PyJson::NonFinite(_) => Value::Null,
        PyJson::Bool(b) => Value::Bool(*b),
        PyJson::Int(s) => {
            if let Ok(n) = s.parse::<i64>() {
                Value::from(n)
            } else if let Ok(n) = s.parse::<u64>() {
                Value::from(n)
            } else if let Ok(f) = s.parse::<f64>()
                && f.is_finite()
                && let Some(num) = serde_json::Number::from_f64(f)
            {
                Value::Number(num)
            } else {
                Value::Null
            }
        }
        PyJson::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        PyJson::String(ps) => ps
            .as_utf8()
            .map_or(Value::Null, |s| Value::String(s.to_owned())),
        PyJson::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(py_json_to_value(item, depth + 1)?);
            }
            Value::Array(out)
        }
        PyJson::Object(entries) => {
            let mut out = Map::new();
            for (k, v) in entries {
                let val = py_json_to_value(v, depth + 1)?;
                if let Some(key) = k.as_utf8() {
                    out.insert(key.to_owned(), val);
                }
            }
            Value::Object(out)
        }
    })
}

pub fn decode_object(body: &[u8]) -> Option<Map<String, Value>> {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) {
        return Some(obj);
    }
    // Python's `json.loads` accepts `NaN`, `Infinity`, `-Infinity`, `1e999`, and lone
    // UTF-16 surrogates, letting `sanitize_row` drop only the bad field instead of
    // marking the entire device as `not JSON`.
    let text = std::str::from_utf8(body).ok()?;
    let parsed = cashpilot_worker_api::lenient_json::parse_python_json(text).ok()?;
    match py_json_to_value(&parsed, 0)? {
        Value::Object(obj) => Some(obj),
        _ => None,
    }
}

fn as_float(v: &Value) -> Option<f64> {
    v.as_number().and_then(serde_json::Number::as_f64)
}

fn number(v: &Value, b: Bounds) -> Option<f64> {
    let f = as_float(v)?;
    if !f.is_finite() || f < b.0 || f > b.1 {
        return None;
    }
    if let Some(n) = v.as_i64() {
        if (n as i128) < b.0 as i128 || (n as i128) > b.1 as i128 {
            return None;
        }
    } else if let Some(n) = v.as_u64()
        && (n as u128) > b.1 as u128
    {
        return None;
    }
    Some(f)
}

fn integer(v: &Value) -> Option<i64> {
    v.as_i64()
}

fn text(v: &Value, limit: usize) -> Option<String> {
    let s = v.as_str()?;
    let s = py_strip(&truncate(s, limit)).to_owned();
    printable(&s).then_some(s)
}

fn difficulty(v: &Value) -> Option<f64> {
    if let Some(s) = v.as_str()
        && s.chars().count() <= 40
        && let Some(m) = DIFFICULTY_RE.captures(py_strip(s))
    {
        let f: f64 = m[1].parse().unwrap_or(0.0);
        let scale = match &m[2] {
            "k" => 1e3,
            "M" => 1e6,
            "G" => 1e9,
            "T" => 1e12,
            "P" => 1e15,
            "E" => 1e18,
            _ => 1.0,
        };
        return number(&Value::from(f * scale), DIFF_BOUNDS);
    }
    number(v, DIFF_BOUNDS)
}

fn pool_url(v: &Value, port: &Value) -> Option<String> {
    let s = v.as_str()?;
    if s.is_empty() || s.chars().count() > 200 {
        return None;
    }
    let s = if s.contains("://") {
        s.to_owned()
    } else {
        format!("stratum+tcp://{s}")
    };
    let ep = parse_endpoint(&s)?;
    let p = if ep.has_port {
        ep.port
    } else {
        let n = integer(port)?;
        if !(1..=65535).contains(&n) {
            return None;
        }
        n as u16
    };
    let result = format!("{}://{}", ep.scheme, netloc(&ep.host, p));
    (result.chars().count() <= 200).then_some(result)
}

fn is_one(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        _ => as_float(v) == Some(1.0),
    }
}

fn field<'a>(m: &'a Map<String, Value>, key: &str) -> &'a Value {
    m.get(key).unwrap_or(&Value::Null)
}

fn opt_f64_json(v: Option<f64>) -> Value {
    match v {
        None => Value::Null,
        Some(f) => Value::from(f),
    }
}

/// Parse an AxeOS `/api/system/info` object (`app/miner_read.py:parse_axeos`).
pub fn parse_axeos(info: &Map<String, Value>) -> Map<String, Value> {
    let prefix = if is_one(field(info, "isUsingFallbackStratum")) {
        "fallbackStratum"
    } else {
        "stratum"
    };
    let rate = info
        .get("hashRate_1m")
        .unwrap_or_else(|| field(info, "hashRate"))
        .clone();
    let mut out = Map::new();
    out.insert("hashrate_ghs".into(), rate);
    out.insert(
        "hashrate_avg_ghs".into(),
        field(info, "hashRate_1h").clone(),
    );
    out.insert("watts".into(), field(info, "power").clone());
    out.insert("temp_c".into(), field(info, "temp").clone());
    out.insert("vr_temp_c".into(), field(info, "vrTemp").clone());
    out.insert(
        "best_diff".into(),
        opt_f64_json(difficulty(field(info, "bestDiff"))),
    );
    out.insert(
        "best_session_diff".into(),
        opt_f64_json(difficulty(field(info, "bestSessionDiff"))),
    );
    out.insert("uptime_s".into(), field(info, "uptimeSeconds").clone());
    out.insert("model".into(), field(info, "ASICModel").clone());
    out.insert("firmware".into(), field(info, "version").clone());
    out.insert(
        "pool_url".into(),
        pool_url(
            field(info, &format!("{prefix}URL")),
            field(info, &format!("{prefix}Port")),
        )
        .map_or(Value::Null, Value::from),
    );
    out.insert(
        "pool_user".into(),
        field(info, &format!("{prefix}User")).clone(),
    );
    out
}

fn first_record(v: &Value) -> Map<String, Value> {
    v.as_array()
        .and_then(|l| l.first())
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn hashrate(record: &Map<String, Value>, keys: &[&str]) -> Value {
    for key in keys {
        let scale = if key.starts_with("MHS") { 1000.0 } else { 1.0 };
        if let Some(n) = number(field(record, key), Bounds(0.0, 1e6 * scale)) {
            return Value::from(n / scale);
        }
    }
    Value::Null
}

/// Parse cgminer `summary` and optional `pools` objects (`app/miner_read.py:parse_cgminer`).
pub fn parse_cgminer(
    summary: &Map<String, Value>,
    pools: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let stats = first_record(field(summary, "SUMMARY"));
    let status = first_record(field(summary, "STATUS"));
    let connected: Vec<&Map<String, Value>> = pools
        .and_then(|p| p.get("POOLS"))
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_object)
                .filter(|p| p.get("Stratum Active") == Some(&Value::Bool(true)))
                .collect()
        })
        .unwrap_or_default();
    let empty = Map::new();
    let active = if connected.len() == 1 {
        connected[0]
    } else {
        &empty
    };
    let mut out = Map::new();
    out.insert(
        "hashrate_ghs".into(),
        hashrate(&stats, &["MHS 1m", "MHS 5s", "GHS 5s"]),
    );
    out.insert(
        "hashrate_avg_ghs".into(),
        hashrate(&stats, &["MHS av", "GHS av"]),
    );
    out.insert("watts".into(), field(&stats, "Power").clone());
    out.insert("temp_c".into(), field(&stats, "Temperature").clone());
    out.insert("best_diff".into(), field(&stats, "Best Share").clone());
    out.insert("uptime_s".into(), field(&stats, "Elapsed").clone());
    out.insert("firmware".into(), field(&status, "Description").clone());
    out.insert(
        "pool_url".into(),
        pool_url(field(active, "URL"), &Value::Null).map_or(Value::Null, Value::from),
    );
    out.insert("pool_user".into(), field(active, "User").clone());
    out
}

pub fn py_iso(t: DateTime<Utc>) -> String {
    let micros = t.nanosecond() / 1000;
    if micros != 0 {
        format!("{}.{micros:06}+00:00", t.format("%Y-%m-%dT%H:%M:%S"))
    } else {
        format!("{}+00:00", t.format("%Y-%m-%dT%H:%M:%S"))
    }
}

fn timestamp(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    if s.chars().count() > 40 {
        return None;
    }
    let m = TIMESTAMP_RE.captures(s)?;
    let num = |i: usize| -> u32 { m[i].parse().unwrap_or(0) };
    let year: i32 = m[1].parse().ok()?;
    if year < 1 {
        return None;
    }
    let (hour, minute, second) = (num(4), num(5), num(6));
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let nanos = m.get(7).map_or(0, |f| {
        let digits: String = f.as_str().chars().take(9).collect();
        format!("{digits:0<9}").parse::<u32>().unwrap_or(0)
    });
    let naive = NaiveDate::from_ymd_opt(year, num(2), num(3))?
        .and_hms_nano_opt(hour, minute, second, nanos)?;
    let offset_secs = if m.get(8).is_some() {
        0
    } else {
        let (sign, h, mm) = if m.get(9).is_some() {
            (&m[9], num(10), num(11))
        } else {
            (&m[12], num(13), num(14))
        };
        if h > 24 || mm > 60 {
            return None;
        }
        let secs = (h * 3600 + mm * 60) as i32;
        if sign == "-" { -secs } else { secs }
    };
    let utc = naive.checked_sub_signed(chrono::TimeDelta::seconds(i64::from(offset_secs)))?;
    Some(py_iso(Utc.from_utc_datetime(&utc)))
}

/// Sanitize a single miner reading into the public heartbeat schema (`app/miner_read.py:sanitize_row`).
pub fn sanitize_row(row: &Map<String, Value>) -> Option<Value> {
    let target_raw = row.get("target")?.as_str()?;
    let raw_ok = row.get("ok")?.as_bool()?;
    let target = parse_target(target_raw).ok()?;
    let read_at = timestamp(field(row, "read_at"))?;
    if field(row, "protocol").as_str().unwrap_or("") != target.protocol {
        return None;
    }
    let hashrate_ghs = number(field(row, "hashrate_ghs"), RATE_BOUNDS);
    let hashrate_avg_ghs = number(field(row, "hashrate_avg_ghs"), RATE_BOUNDS);
    let watts = number(field(row, "watts"), WATT_BOUNDS);
    let temp_c = number(field(row, "temp_c"), TEMP_BOUNDS);
    let vr_temp_c = number(field(row, "vr_temp_c"), TEMP_BOUNDS);
    let best_diff = number(field(row, "best_diff"), DIFF_BOUNDS);
    let best_session_diff = number(field(row, "best_session_diff"), DIFF_BOUNDS);

    let has_figure = [
        hashrate_ghs,
        hashrate_avg_ghs,
        watts,
        temp_c,
        vr_temp_c,
        best_diff,
        best_session_diff,
    ]
    .iter()
    .any(Option::is_some);
    let ok = raw_ok && has_figure;

    let error = if ok {
        Value::Null
    } else {
        let mut msg = field(row, "error").as_str().unwrap_or("").to_owned();
        if raw_ok {
            msg = "no figures".to_owned();
        }
        if !KNOWN_ERRORS.contains(&msg.as_str()) && !HTTP_ERROR_RE.is_match(&msg) {
            msg = "unreachable".to_owned();
        }
        Value::String(msg)
    };

    let uptime_s = if ok {
        integer(field(row, "uptime_s"))
            .filter(|n| (0..=1_000_000_000).contains(n))
            .map_or(Value::Null, Value::from)
    } else {
        Value::Null
    };

    Some(json!({
        "target": target.url,
        "protocol": target.protocol,
        "ok": ok,
        "error": error,
        "read_at": read_at,
        "hashrate_ghs": if ok { opt_f64_json(hashrate_ghs) } else { Value::Null },
        "hashrate_avg_ghs": if ok { opt_f64_json(hashrate_avg_ghs) } else { Value::Null },
        "watts": if ok { opt_f64_json(watts) } else { Value::Null },
        "temp_c": if ok { opt_f64_json(temp_c) } else { Value::Null },
        "vr_temp_c": if ok { opt_f64_json(vr_temp_c) } else { Value::Null },
        "best_diff": if ok { opt_f64_json(best_diff) } else { Value::Null },
        "best_session_diff": if ok { opt_f64_json(best_session_diff) } else { Value::Null },
        "uptime_s": uptime_s,
        "model": if ok { text(field(row, "model"), 64).map_or(Value::Null, Value::from) } else { Value::Null },
        "firmware": if ok { text(field(row, "firmware"), 64).map_or(Value::Null, Value::from) } else { Value::Null },
        "pool_url": if ok { pool_url(field(row, "pool_url"), &Value::Null).map_or(Value::Null, Value::from) } else { Value::Null },
        "pool_user": if ok { text(field(row, "pool_user"), 128).map_or(Value::Null, Value::from) } else { Value::Null },
    }))
}

/// Sanitize a snapshot (`app/miner_read.py:sanitize_snapshot`).
pub fn sanitize_snapshot(obj: &Value) -> Option<Value> {
    let map = obj.as_object()?;
    let mut seen = HashSet::new();
    let mut devices = Vec::new();
    if let Some(items) = map.get("devices").and_then(Value::as_array) {
        for item in items.iter().take(MAX_DEVICES) {
            if let Some(row_map) = item.as_object()
                && let Some(row) = sanitize_row(row_map)
                && let Some(t) = row.get("target").and_then(Value::as_str)
                && seen.insert(t.to_owned())
            {
                devices.push(row);
            }
        }
    }
    let mut errors = Vec::new();
    if let Some(items) = map.get("errors").and_then(Value::as_array) {
        for item in items.iter().take(MAX_DEVICES) {
            if let Some(s) = text(item, MAX_ENTRY_LEN)
                && !s.is_empty()
            {
                errors.push(Value::String(s));
            }
        }
    }
    Some(json!({
        "read_at": timestamp(field(map, "read_at")).map_or(Value::Null, Value::String),
        "errors": errors,
        "devices": devices,
    }))
}

#[derive(Debug)]
enum ReadErr {
    Known(String),
    Timeout,
    Other,
}

fn known(msg: impl Into<String>) -> ReadErr {
    ReadErr::Known(msg.into())
}

/// Production LAN miner reader (`app/miner_read.py`).
#[derive(Clone)]
pub struct MinerReader {
    http: reqwest::Client,
    resolver: Option<MinerResolver>,
    connect_override: Option<ConnectOverride>,
    read_timeout: Duration,
    read_budget: Duration,
}

impl Default for MinerReader {
    fn default() -> Self {
        Self::new().expect("default miner HTTP client must build cleanly")
    }
}

impl MinerReader {
    #[allow(deprecated)]
    pub fn new() -> Result<Self, String> {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("failed to configure miner TLS: {e}"))?
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| format!("failed to build miner HTTP client: {e}"))?;
        Ok(Self {
            http,
            resolver: None,
            connect_override: None,
            read_timeout: READ_TIMEOUT,
            read_budget: READ_BUDGET,
        })
    }

    pub fn with_resolver(mut self, resolver: MinerResolver) -> Self {
        self.resolver = Some(resolver);
        self
    }

    pub fn with_connect_override(mut self, connect_override: ConnectOverride) -> Self {
        self.connect_override = Some(connect_override);
        self
    }

    pub fn with_timeouts(mut self, read_timeout: Duration, read_budget: Duration) -> Self {
        self.read_timeout = read_timeout;
        self.read_budget = read_budget;
        self
    }

    fn effective_addr(&self, ip: IpAddr, port: u16) -> SocketAddr {
        if let Some(override_fn) = &self.connect_override {
            override_fn(ip, port)
        } else {
            SocketAddr::new(ip, port)
        }
    }

    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, ReadErr> {
        let raw_ips: Vec<IpAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![ip]
        } else if let Some(custom) = &self.resolver {
            tokio::time::timeout(self.read_timeout, custom(host, port))
                .await
                .map_err(|_| ReadErr::Timeout)?
                .map_err(|_| ReadErr::Other)?
        } else {
            tokio::time::timeout(self.read_timeout, tokio::net::lookup_host((host, port)))
                .await
                .map_err(|_| ReadErr::Timeout)?
                .map_err(|_| ReadErr::Other)?
                .map(|s| s.ip())
                .collect()
        };
        if raw_ips.is_empty() {
            return Err(known("unreachable"));
        }
        if !raw_ips.iter().all(|ip| addr_allowed(*ip)) {
            return Err(known("address not allowed"));
        }
        let mut out = Vec::new();
        for ip in raw_ips {
            let ip = unmap(ip);
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
        Ok(out)
    }

    async fn axeos_get(&self, ip: IpAddr, port: u16) -> Result<Map<String, Value>, ReadErr> {
        let addr = self.effective_addr(ip, port);
        let url = format!(
            "http://{}/api/system/info",
            netloc(&addr.ip().to_string(), addr.port())
        );
        let exchange = async {
            let mut resp = self
                .http
                .get(&url)
                .header("Accept-Encoding", "identity")
                .send()
                .await
                .map_err(|e| {
                    if e.is_timeout() {
                        ReadErr::Timeout
                    } else {
                        ReadErr::Other
                    }
                })?;
            match resp.status().as_u16() {
                401 => return Err(known("refused (401)")),
                200 => {}
                code => return Err(known(format!("HTTP {code}"))),
            }
            let mut body = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|_| ReadErr::Other)? {
                let room = (MAX_BYTES + 1).saturating_sub(body.len());
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if body.len() > MAX_BYTES {
                    return Err(known("too large"));
                }
            }
            decode_object(&body).ok_or_else(|| known("not JSON"))
        };
        tokio::time::timeout(self.read_timeout, exchange)
            .await
            .map_err(|_| ReadErr::Timeout)?
    }

    async fn cgminer_exchange(
        &self,
        ip: IpAddr,
        port: u16,
        command: &str,
    ) -> Result<Map<String, Value>, ReadErr> {
        let request: &[u8] = match command {
            "summary" => br#"{"command":"summary"}"#,
            "pools" => br#"{"command":"pools"}"#,
            _ => return Err(ReadErr::Other),
        };
        let addr = self.effective_addr(ip, port);
        let exchange = async {
            let mut stream = TcpStream::connect(addr).await.map_err(|_| ReadErr::Other)?;
            stream
                .write_all(request)
                .await
                .map_err(|_| ReadErr::Other)?;
            let mut body = Vec::with_capacity(8192);
            let mut chunk = [0u8; 8192];
            loop {
                let want = chunk.len().min(MAX_BYTES + 1 - body.len());
                let n = stream
                    .read(&mut chunk[..want])
                    .await
                    .map_err(|_| ReadErr::Other)?;
                if let Some(pos) = chunk[..n].iter().position(|&b| b == 0) {
                    body.extend_from_slice(&chunk[..pos]);
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
                if body.len() > MAX_BYTES {
                    return Err(known("too large"));
                }
                if n == 0 {
                    break;
                }
            }
            decode_object(&body).ok_or_else(|| known("not JSON"))
        };
        tokio::time::timeout(self.read_timeout, exchange)
            .await
            .map_err(|_| ReadErr::Timeout)?
    }

    async fn read_address(
        &self,
        target: &MinerTarget,
        ip: IpAddr,
    ) -> Result<Map<String, Value>, ReadErr> {
        if target.protocol == "axeos" {
            return Ok(parse_axeos(&self.axeos_get(ip, target.port).await?));
        }
        let summary = self.cgminer_exchange(ip, target.port, "summary").await?;
        let pools = self.cgminer_exchange(ip, target.port, "pools").await.ok();
        Ok(parse_cgminer(&summary, pools.as_ref()))
    }

    async fn read_addresses(
        &self,
        target: &MinerTarget,
    ) -> Result<(IpAddr, Map<String, Value>), ReadErr> {
        let addresses = self.resolve(&target.host, target.port).await?;
        let last = addresses.len() - 1;
        for (i, ip) in addresses.into_iter().enumerate() {
            match self.read_address(target, ip).await {
                Ok(figures) => return Ok((ip, figures)),
                Err(e @ ReadErr::Known(_)) => return Err(e),
                Err(e) if i == last => return Err(e),
                Err(_) => {}
            }
        }
        Err(known("unreachable"))
    }

    async fn read_target(
        &self,
        target: &MinerTarget,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> (Option<IpAddr>, Map<String, Value>) {
        let mut row = Map::new();
        row.insert("target".into(), Value::from(target.url.clone()));
        row.insert("protocol".into(), Value::from(target.protocol.clone()));
        let result = tokio::select! {
            biased;
            _ = shutdown_rx.wait_for(|stop| *stop) => Err(ReadErr::Timeout),
            res = tokio::time::timeout(self.read_budget, self.read_addresses(target)) => {
                res.unwrap_or(Err(ReadErr::Timeout))
            }
        };
        let mut ip = None;
        match result {
            Ok((addr, figures)) => {
                ip = Some(addr);
                row.extend(figures);
                row.insert("ok".into(), Value::Bool(true));
            }
            Err(e) => {
                let msg = match e {
                    ReadErr::Known(m) => m,
                    ReadErr::Timeout => "timed out".to_owned(),
                    ReadErr::Other => "unreachable".to_owned(),
                };
                row.insert("ok".into(), Value::Bool(false));
                row.insert("error".into(), Value::from(msg));
            }
        }
        row.insert("read_at".into(), Value::from(py_iso(Utc::now())));
        (ip, row)
    }

    /// Read every configured miner concurrently (`app/miner_read.py:read_all`).
    pub async fn read_all(
        &self,
        targets: &[MinerTarget],
        shutdown_rx: watch::Receiver<bool>,
    ) -> Value {
        let mut set = tokio::task::JoinSet::new();
        for (i, target) in targets.iter().enumerate() {
            let reader = self.clone();
            let target = target.clone();
            let rx = shutdown_rx.clone();
            set.spawn(async move { (i, reader.read_target(&target, rx).await) });
        }
        let mut by_idx: BTreeMap<usize, (Option<IpAddr>, Map<String, Value>)> = BTreeMap::new();
        while let Some(res) = set.join_next().await {
            if let Ok((i, row)) = res {
                by_idx.insert(i, row);
            }
        }
        let mut seen = HashSet::new();
        let mut devices = Vec::new();
        for (i, target) in targets.iter().enumerate() {
            let Some((ip, raw)) = by_idx.remove(&i) else {
                continue;
            };
            let Some(row) = sanitize_row(&raw) else {
                continue;
            };
            if row.get("ok").and_then(Value::as_bool) == Some(true)
                && !seen.insert((target.protocol.clone(), ip, target.port))
            {
                continue;
            }
            devices.push(row);
        }
        json!({
            "read_at": py_iso(Utc::now()),
            "errors": [],
            "devices": devices,
        })
    }
}
