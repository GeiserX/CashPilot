//! LAN miner targets, parsers, snapshot sanitizer and periodic reader (**F27**).
//!
//! A port of Go CashPilot-Desktop `25918aa` `internal/miners` (itself a port of the web
//! worker's `app/miner_read.py`), so a Desktop and a Docker worker send the same
//! `system_info.miners` snapshot:
//! - `targets.go`: `Allowed`, `parseEndpoint`, `parseTarget`, `ParseTargetList`,
//!   `ParseTargets`, `TargetError.String`, `pyStrip`, `truncate`, `printable`.
//! - `parse.go`: `Device`, `Snapshot`, `ParseAxeOS`, `ParseCGMiner`, `SanitizeRow`,
//!   `SanitizeSnapshot`, `pyISO`, `timestamp`, `number`, `integer`, `text`,
//!   `difficulty`, `poolURL`, `decodeObject`.
//! - `read.go`: `Reader.ReadAll` (every target at once), `readTarget`, `readAddresses`,
//!   `resolve`, `AxeOSGet`, `CGMinerExchange`, the 3 s / 10 s / 60 s timings and the
//!   256 KiB reply cap.
//! - `app_miners.go`: `startList`, `syncMinerList`, `readMiners`, `startMinerReader`.

use cashpilot_desktop_app::BoxFuture;
use chrono::{DateTime, NaiveDate, TimeZone, Timelike, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Go `MaxDevices` (`targets.go:24-27`).
pub const MAX_MINER_DEVICES: usize = 64;
const MAX_ENTRY_LEN: usize = 200;
/// Go `ReadInterval` (`read.go:17-26`).
pub const MINER_READ_INTERVAL: Duration = Duration::from_secs(60);
/// Go `ReadTimeout`: one exchange with one address.
pub const MINER_READ_TIMEOUT: Duration = Duration::from_secs(3);
/// Go `ReadBudget`: one device read, every address its name resolves to included.
pub const MINER_READ_BUDGET: Duration = Duration::from_secs(10);
/// Go `maxBytes` (`read.go:29`).
const MAX_MINER_REPLY_BYTES: usize = 262_144;

const IPV6_METADATA: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

static AUTHORITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\[[0-9a-fA-F:.]+\]|[a-zA-Z0-9.-]+)(?::[0-9]{1,5})?$").expect("authority")
});
static DNS_LABEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$").expect("label"));
static SCHEME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*$").expect("scheme"));
static HTTP_ERROR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^HTTP [1-5][0-9]{2}$").expect("http error"));
static DIFFICULTY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]+(?:\.[0-9]+)?)([kMGTPE]?)$").expect("difficulty"));
/// Go `unicode.IsPrint`: letters, marks, numbers, punctuation, symbols and the ASCII space.
static PRINTABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}\p{P}\p{S} ]*$").expect("printable"));
/// The time forms Go `timestamp` takes (`parse.go:309-327`): RFC 3339 with `T` or a
/// space, an optional fraction, and `Z`, `±hh:mm` or `±hhmm`.
static TIMESTAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[T ]([0-9]{2}):([0-9]{2}):([0-9]{2})(?:[.,]([0-9]+))?(?:(Z)|([+-])([0-9]{2}):([0-9]{2})|([+-])([0-9]{2})([0-9]{2}))$",
    )
    .expect("timestamp")
});

/// The error messages a row may carry (Go `knownErrors`). Anything else is "unreachable".
const KNOWN_ERRORS: &[&str] = &[
    "unreachable",
    "timed out",
    "refused (401)",
    "not JSON",
    "too large",
    "address not allowed",
    "no figures",
];

/// One miner the operator listed (Go `Target`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinerTarget {
    /// `protocol://host[:port]`, as the snapshot names it.
    pub url: String,
    /// `axeos` or `cgminer`.
    pub protocol: String,
    /// An IP literal, or a DNS name resolved at read time.
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MinerTargetErrorKind {
    TooMany,
    NotAllowed,
    Malformed,
}

/// One entry `parse_target_list` refused (Go `TargetError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinerTargetError {
    pub kind: MinerTargetErrorKind,
    /// 1-based entry index for `Malformed`.
    pub index: usize,
    /// Only for `NotAllowed`; a malformed entry is never kept, it can hold a password.
    pub entry: String,
}

impl std::fmt::Display for MinerTargetError {
    /// Go `TargetError.String` (`targets.go:239-247`), word for word.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            MinerTargetErrorKind::TooMany => write!(
                f,
                "CASHPILOT_MINERS accepts up to {MAX_MINER_DEVICES} entries"
            ),
            MinerTargetErrorKind::NotAllowed => f.write_str(&truncate(
                &format!("{}: address not allowed", self.entry),
                MAX_ENTRY_LEN,
            )),
            MinerTargetErrorKind::Malformed => write!(
                f,
                "Miner entry {}: expected axeos://host[:port] or cgminer://host[:port]",
                self.index
            ),
        }
    }
}

/// Go `float64` JSON encoding: a whole number below 1e21 has no fraction (`500`, not
/// `500.0`), so the heartbeat's bytes match the Go Desktop's.
fn go_float<S: Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        None => s.serialize_none(),
        // serde_json's `Value` holds an integer only up to 64 bits.
        Some(f) if f.fract() == 0.0 && *f >= 0.0 && *f < 18_446_744_073_709_551_615.0 => {
            s.serialize_u64(*f as u64)
        }
        Some(f) if f.fract() == 0.0 && *f < 0.0 && *f >= -9_223_372_036_854_775_808.0 => {
            s.serialize_i64(*f as i64)
        }
        Some(f) => s.serialize_f64(*f),
    }
}

/// One miner's latest reading in the heartbeat's public schema (Go `Device`,
/// `parse.go:17-35`). `None` is unknown and is sent as JSON `null`, never left out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MinerDevice {
    pub target: String,
    pub protocol: String,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub read_at: String,
    #[serde(default, serialize_with = "go_float")]
    pub hashrate_ghs: Option<f64>,
    #[serde(default, serialize_with = "go_float")]
    pub hashrate_avg_ghs: Option<f64>,
    #[serde(default, serialize_with = "go_float")]
    pub watts: Option<f64>,
    #[serde(default, serialize_with = "go_float")]
    pub temp_c: Option<f64>,
    #[serde(default, serialize_with = "go_float")]
    pub vr_temp_c: Option<f64>,
    #[serde(default, serialize_with = "go_float")]
    pub best_diff: Option<f64>,
    #[serde(default, serialize_with = "go_float")]
    pub best_session_diff: Option<f64>,
    #[serde(default)]
    pub uptime_s: Option<i64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub firmware: Option<String>,
    #[serde(default)]
    pub pool_url: Option<String>,
    #[serde(default)]
    pub pool_user: Option<String>,
}

/// Every miner one computer reads, as `system_info.miners` (Go `Snapshot`,
/// `parse.go:37-43`). `read_at` is `null` before the first read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MinerSnapshot {
    #[serde(default)]
    pub read_at: Option<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub devices: Vec<MinerDevice>,
}

// ---------------------------------------------------------------------------
// targets.go

/// Go `Allowed` (`targets.go:62-75`): 10/8, 172.16/12, 192.168/16 or fc00::/7, an
/// IPv4-mapped IPv6 address judged as its IPv4, and never the cloud metadata address.
pub fn miner_addr_allowed(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
        }
        IpAddr::V6(v6) => v6 != IPV6_METADATA && (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

/// Go `printable` (`targets.go:93-101`).
fn printable(s: &str) -> bool {
    PRINTABLE_RE.is_match(s)
}

/// Go `pyStrip` (`targets.go:296-299`): Python's `str.strip()`, which also takes
/// U+001C to U+001F.
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Go `truncate` (`targets.go:301-311`): at most `n` characters, as a Python slice.
fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Go `endpoint`: a URL split as Python's `urlsplit` splits the URLs this module takes.
#[derive(Debug, Default)]
struct Endpoint {
    scheme: String,
    host: String,
    port: u16,
    has_port: bool,
    path: String,
    addr: Option<IpAddr>,
}

/// Go `parseEndpoint` (`targets.go:112-185`).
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
        // urlsplit takes only an IPv6 address in brackets.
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

/// Go `netloc` (`targets.go:187-195`).
fn netloc(host: &str, port: u16) -> String {
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if port == 0 {
        host
    } else {
        format!("{host}:{port}")
    }
}

enum TargetErr {
    NotAllowed,
    Malformed,
}

/// Go `parseTarget` (`targets.go:197-224`).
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
            if !miner_addr_allowed(addr) {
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

/// Go `ParseTargetList` (`targets.go:249-283`): the targets of `CASHPILOT_MINERS`,
/// without duplicates, and each entry refused.
pub fn parse_target_list(raw: &str) -> (Vec<MinerTarget>, Vec<MinerTargetError>) {
    if py_strip(raw).is_empty() {
        return (Vec::new(), Vec::new());
    }
    let entries: Vec<&str> = raw.splitn(MAX_MINER_DEVICES + 1, ',').collect();
    if entries.len() > MAX_MINER_DEVICES {
        return (
            Vec::new(),
            vec![MinerTargetError {
                kind: MinerTargetErrorKind::TooMany,
                index: 0,
                entry: String::new(),
            }],
        );
    }
    let mut targets = Vec::new();
    let mut errors = Vec::new();
    let mut seen = HashSet::new();
    for (i, entry) in entries.iter().enumerate() {
        let entry = py_strip(entry);
        match parse_target(entry) {
            Err(TargetErr::NotAllowed) => errors.push(MinerTargetError {
                kind: MinerTargetErrorKind::NotAllowed,
                index: 0,
                entry: entry.to_owned(),
            }),
            Err(TargetErr::Malformed) => errors.push(MinerTargetError {
                kind: MinerTargetErrorKind::Malformed,
                index: i + 1,
                entry: String::new(),
            }),
            Ok(t) => {
                if seen.insert((t.protocol.clone(), t.host.clone(), t.port)) {
                    targets.push(t);
                }
            }
        }
    }
    (targets, errors)
}

/// Go `ParseTargets` (`targets.go:285-294`): each error as the heartbeat sends it.
pub fn parse_targets(raw: &str) -> (Vec<MinerTarget>, Vec<String>) {
    let (targets, errs) = parse_target_list(raw);
    (targets, errs.iter().map(ToString::to_string).collect())
}

// ---------------------------------------------------------------------------
// parse.go

#[derive(Clone, Copy)]
struct Bounds(f64, f64);
const RATE_BOUNDS: Bounds = Bounds(0.0, 1e6);
const DIFF_BOUNDS: Bounds = Bounds(0.0, 1e21);
const TEMP_BOUNDS: Bounds = Bounds(-40.0, 150.0);
const WATT_BOUNDS: Bounds = Bounds(0.0, 20_000.0);

/// Go `decodeObject` (`parse.go:66-84`): one JSON object, a UTF-8 BOM allowed.
pub fn decode_object(body: &[u8]) -> Option<Map<String, Value>> {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    match serde_json::from_slice::<Value>(body).ok()? {
        Value::Object(obj) => Some(obj),
        _ => None,
    }
}

/// Go `float` (`parse.go:86-101`): a JSON number; a bool or string is not one.
fn as_float(v: &Value) -> Option<f64> {
    v.as_number().and_then(serde_json::Number::as_f64)
}

/// Go `number` (`parse.go:103-121`). A JSON integer is compared exactly, as Python
/// compares an int.
fn number(v: &Value, b: Bounds) -> Option<f64> {
    let f = as_float(v)?;
    if f.is_nan() || f < b.0 || f > b.1 {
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

/// Go `integer` (`parse.go:123-137`): a JSON integer that fits an int64.
fn integer(v: &Value) -> Option<i64> {
    v.as_i64()
}

/// Go `text` (`parse.go:139-149`).
fn text(v: &Value, limit: usize) -> Option<String> {
    let s = v.as_str()?;
    let s = py_strip(&truncate(s, limit)).to_owned();
    printable(&s).then_some(s)
}

/// Go `difficulty` (`parse.go:151-159`): `"4.29G"` is 4.29e9.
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

/// Go `poolURL` (`parse.go:161-189`): scheme, host and port only; a URL with a user
/// in it is refused whole. `port` is used when the URL names none.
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

/// Go `isOne`: Python's `value == 1`.
fn is_one(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        _ => as_float(v) == Some(1.0),
    }
}

fn field<'a>(m: &'a Map<String, Value>, key: &str) -> &'a Value {
    m.get(key).unwrap_or(&Value::Null)
}

fn opt(v: Option<f64>) -> Value {
    v.map_or(Value::Null, Value::from)
}

/// Go `ParseAxeOS` (`parse.go:206-232`): the reading in an AxeOS `/api/system/info`.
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
    out.insert("best_diff".into(), opt(difficulty(field(info, "bestDiff"))));
    out.insert(
        "best_session_diff".into(),
        opt(difficulty(field(info, "bestSessionDiff"))),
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

/// Go `firstRecord` (`parse.go:241-251`).
fn first_record(v: &Value) -> Map<String, Value> {
    v.as_array()
        .and_then(|l| l.first())
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// Go `hashrate` (`parse.go:253-266`): the first key with a usable figure, in GH/s; a
/// key starting with `MHS` is in MH/s.
fn hashrate(record: &Map<String, Value>, keys: &[&str]) -> Value {
    for key in keys {
        let scale = if key.starts_with("MHS") { 1000.0 } else { 1.0 };
        if let Some(n) = number(field(record, key), Bounds(0.0, 1e6 * scale)) {
            return Value::from(n / scale);
        }
    }
    Value::Null
}

/// Go `ParseCGMiner` (`parse.go:268-301`): the reading in a cgminer `summary` answer,
/// and the pool in its `pools` answer when there is one.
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
    // Load-balance mode keeps several pools connected: show a pool only when alone.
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

/// Go `pyISO` / `FormatTime` (`parse.go:303-312`): Python's `isoformat` of a UTC time,
/// microseconds only when there are any.
pub fn py_iso(t: DateTime<Utc>) -> String {
    let micros = t.nanosecond() / 1000;
    if micros != 0 {
        format!("{}.{micros:06}+00:00", t.format("%Y-%m-%dT%H:%M:%S"))
    } else {
        format!("{}+00:00", t.format("%Y-%m-%dT%H:%M:%S"))
    }
}

/// Go `timestamp` (`parse.go:314-330`): an ISO 8601 time that names its offset, in UTC.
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
        // Go `time.Parse` takes an offset up to 24:60 (`time/format.go:1270-1275`).
        if h > 24 || mm > 60 {
            return None;
        }
        let secs = (h * 3600 + mm * 60) as i32;
        if sign == "-" { -secs } else { secs }
    };
    let utc = naive.checked_sub_signed(chrono::TimeDelta::seconds(i64::from(offset_secs)))?;
    Some(py_iso(Utc.from_utc_datetime(&utc)))
}

/// Go `SanitizeRow` (`parse.go:332-394`): one reading's public fields, or `None` for a
/// row naming no allowed target or no time. A failed read keeps no figure.
pub fn sanitize_row(row: &Map<String, Value>) -> Option<MinerDevice> {
    let target_raw = row.get("target")?.as_str()?;
    let ok = row.get("ok")?.as_bool()?;
    let target = parse_target(target_raw).ok()?;
    let read_at = timestamp(field(row, "read_at"));
    if field(row, "protocol").as_str().unwrap_or("") != target.protocol {
        return None;
    }
    let mut d = MinerDevice {
        target: target.url,
        protocol: target.protocol,
        read_at: read_at?,
        ..MinerDevice::default()
    };
    d.hashrate_ghs = number(field(row, "hashrate_ghs"), RATE_BOUNDS);
    d.hashrate_avg_ghs = number(field(row, "hashrate_avg_ghs"), RATE_BOUNDS);
    d.watts = number(field(row, "watts"), WATT_BOUNDS);
    d.temp_c = number(field(row, "temp_c"), TEMP_BOUNDS);
    d.vr_temp_c = number(field(row, "vr_temp_c"), TEMP_BOUNDS);
    d.best_diff = number(field(row, "best_diff"), DIFF_BOUNDS);
    d.best_session_diff = number(field(row, "best_session_diff"), DIFF_BOUNDS);
    let has_figure = [
        d.hashrate_ghs,
        d.hashrate_avg_ghs,
        d.watts,
        d.temp_c,
        d.vr_temp_c,
        d.best_diff,
        d.best_session_diff,
    ]
    .iter()
    .any(Option::is_some);
    d.ok = ok && has_figure;
    if !d.ok {
        d.hashrate_ghs = None;
        d.hashrate_avg_ghs = None;
        d.watts = None;
        d.temp_c = None;
        d.vr_temp_c = None;
        d.best_diff = None;
        d.best_session_diff = None;
        let mut msg = field(row, "error").as_str().unwrap_or("").to_owned();
        if ok {
            msg = "no figures".to_owned();
        }
        if !KNOWN_ERRORS.contains(&msg.as_str()) && !HTTP_ERROR_RE.is_match(&msg) {
            msg = "unreachable".to_owned();
        }
        d.error = Some(msg);
        return Some(d);
    }
    d.uptime_s = integer(field(row, "uptime_s")).filter(|n| (0..=1_000_000_000).contains(n));
    d.model = text(field(row, "model"), 64);
    d.firmware = text(field(row, "firmware"), 64);
    d.pool_url = pool_url(field(row, "pool_url"), &Value::Null);
    d.pool_user = text(field(row, "pool_user"), 128);
    Some(d)
}

/// Go `SanitizeSnapshot` over an already decoded value (`parse.go:396-430`). `None`
/// when it is not an object. At most 64 rows and errors, one row per target.
pub fn sanitize_snapshot(raw: &Value) -> Option<MinerSnapshot> {
    sanitize_object(raw.as_object()?)
}

/// Go `SanitizeSnapshot` over the raw bytes (`decodeObject` first).
pub fn sanitize_snapshot_bytes(raw: &[u8]) -> Option<MinerSnapshot> {
    sanitize_object(&decode_object(raw)?)
}

fn sanitize_object(obj: &Map<String, Value>) -> Option<MinerSnapshot> {
    let mut snap = MinerSnapshot {
        read_at: timestamp(field(obj, "read_at")),
        errors: Vec::new(),
        devices: Vec::new(),
    };
    if let Some(devices) = obj.get("devices").and_then(Value::as_array) {
        let mut seen = HashSet::new();
        for item in devices.iter().take(MAX_MINER_DEVICES) {
            let empty = Map::new();
            let m = item.as_object().unwrap_or(&empty);
            if let Some(row) = sanitize_row(m)
                && seen.insert(row.target.clone())
            {
                snap.devices.push(row);
            }
        }
    }
    if let Some(errs) = obj.get("errors").and_then(Value::as_array) {
        for item in errs.iter().take(MAX_MINER_DEVICES) {
            if let Some(s) = text(item, 200)
                && !s.is_empty()
            {
                snap.errors.push(s);
            }
        }
    }
    Some(snap)
}

/// Go `startList` (`app_miners.go:58-73`): the list shown before its first read, its
/// errors and no device. A list whose entries were all refused gets a read time.
pub fn start_list(list: &str, now: DateTime<Utc>) -> Option<MinerSnapshot> {
    let (targets, errs) = parse_targets(list);
    if targets.is_empty() && errs.is_empty() {
        return None;
    }
    Some(MinerSnapshot {
        read_at: targets.is_empty().then(|| py_iso(now)),
        errors: errs,
        devices: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// app_miners.go: the reader job.

/// Narrow probe seam for reading LAN miners (Go `minerReader.read`).
pub trait MinerProbe: Send + Sync {
    fn read_all<'a>(
        &'a self,
        targets: &'a [MinerTarget],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot>;
}

/// Revision-tracked LAN miner reader job (F27, Go `minerReader`).
pub struct MinerReader {
    state: Mutex<MinerReaderState>,
    wake: Arc<Notify>,
    probe: Arc<dyn MinerProbe>,
}

struct MinerReaderState {
    list: String,
    rev: u64,
    snap: Option<MinerSnapshot>,
}

impl MinerReader {
    pub fn new(probe: Arc<dyn MinerProbe>) -> Self {
        Self {
            state: Mutex::new(MinerReaderState {
                list: String::new(),
                rev: 0,
                snap: None,
            }),
            wake: Arc::new(Notify::new()),
            probe,
        }
    }

    pub fn snapshot(&self) -> Option<MinerSnapshot> {
        self.state.lock().unwrap().snap.clone()
    }

    /// Settings saved `list`: Go `syncMinerList` (`app_miners.go:75-96`), then
    /// `wakeMinerReader` (`app_miners.go:42-53`, called from `app.go:1650`) when the
    /// list changed, so the reader reads it at once.
    pub fn sync_list(&self, list: &str, now: DateTime<Utc>) -> (u64, bool) {
        let (rev, changed) = self.install_list(list, now);
        if changed {
            self.wake.notify_one();
        }
        (rev, changed)
    }

    /// Go `syncMinerList` alone. The reader's own pass uses this and never wakes itself:
    /// with no miners listed there is no snapshot, so every pass counts as a change,
    /// and a wake there would make the reader loop without pause.
    fn install_list(&self, list: &str, now: DateTime<Utc>) -> (u64, bool) {
        let mut st = self.state.lock().unwrap();
        Self::install_locked(&mut st, list, now)
    }

    fn install_locked(st: &mut MinerReaderState, list: &str, now: DateTime<Utc>) -> (u64, bool) {
        if st.snap.is_some() && st.list == list {
            return (st.rev, false);
        }
        st.rev += 1;
        st.list = list.to_owned();
        st.snap = start_list(list, now);
        (st.rev, true)
    }

    /// Go `readMiners` (`app_miners.go:106-133`): one read, stored only if no list change
    /// came while it ran.
    pub async fn read_once(
        &self,
        list: &str,
        now: DateTime<Utc>,
        cancel: CancellationToken,
    ) -> Option<MinerSnapshot> {
        let (rev, _) = self.install_list(list, now);
        self.read_installed(list.to_owned(), rev, cancel).await
    }

    /// Go `readMiners` with Go's `syncMinerList`: the saved list is read and installed
    /// under the state lock, so a Settings save cannot land between the two and be
    /// replaced by the older list just read (`app_miners.go:76-91`). `get_list` runs
    /// under that lock and must not call back into this reader.
    pub async fn read_once_with(
        &self,
        get_list: &(dyn Fn() -> String + Send + Sync),
        now: DateTime<Utc>,
        cancel: CancellationToken,
    ) -> Option<MinerSnapshot> {
        let (list, rev) = {
            let mut st = self.state.lock().unwrap();
            let list = get_list();
            let (rev, _) = Self::install_locked(&mut st, &list, now);
            (list, rev)
        };
        self.read_installed(list, rev, cancel).await
    }

    async fn read_installed(
        &self,
        list: String,
        rev: u64,
        cancel: CancellationToken,
    ) -> Option<MinerSnapshot> {
        let (targets, errs) = parse_targets(&list);
        if targets.is_empty() {
            return self.snapshot();
        }
        let mut snap = self.probe.read_all(&targets, cancel.clone()).await;
        snap.errors = errs;
        let mut st = self.state.lock().unwrap();
        // A read stopped by a cancel learned nothing: its rows only say it was cut
        // off, so the last completed snapshot stays. A device deadline that ran out on
        // its own is a real `timed out` and is kept.
        if st.rev == rev && !cancel.is_cancelled() {
            st.snap = Some(snap);
        }
        st.snap.clone()
    }

    /// Go `startMinerReader` (`app_miners.go:135-160`).
    pub fn spawn(
        self: &Arc<Self>,
        get_list: Arc<dyn Fn() -> String + Send + Sync>,
        interval: Duration,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let reader = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let _ = reader
                    .read_once_with(get_list.as_ref(), Utc::now(), cancel.clone())
                    .await;
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(interval) => {}
                    _ = reader.wake.notified() => {}
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// read.go

/// Optional custom DNS resolver hook for [`NetworkMinerProbe`] (Go `Reader.Resolve`).
pub type MinerResolver =
    Arc<dyn Fn(&str, u16) -> BoxFuture<'static, Result<Vec<IpAddr>, String>> + Send + Sync>;

/// Why one read failed (Go `readError`, a timeout, or anything else).
#[derive(Debug)]
enum ReadErr {
    /// One of the fixed messages a row may carry.
    Known(String),
    Timeout,
    Other,
}

fn known(msg: impl Into<String>) -> ReadErr {
    ReadErr::Known(msg.into())
}

/// Production LAN miner reader (Go `miners.Reader` with its zero value).
///
/// Resolves a name once and reads it only when every address is private, then
/// connects to the checked address, never to the name again. Follows no redirect,
/// reads every target at once, and caps every answer at 256 KiB.
#[derive(Clone)]
pub struct NetworkMinerProbe {
    http: reqwest::Client,
    resolver: Option<MinerResolver>,
    budget: Duration,
}

impl NetworkMinerProbe {
    pub fn new() -> Result<Self, String> {
        let http = crate::protocol::http_client_builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| format!("failed to build miner HTTP client: {e}"))?;
        Ok(Self {
            http,
            resolver: None,
            budget: MINER_READ_BUDGET,
        })
    }

    pub fn with_resolver(mut self, resolver: MinerResolver) -> Self {
        self.resolver = Some(resolver);
        self
    }

    /// Go `Reader.Budget`: overrides the 10 s device budget.
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// Go `Reader.resolve` (`read.go:54-85`): every address must be allowed.
    pub async fn resolve_checked(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, String> {
        self.resolve(host, port).await.map_err(|e| match e {
            ReadErr::Known(m) => m,
            ReadErr::Timeout => "timed out".to_owned(),
            ReadErr::Other => "unreachable".to_owned(),
        })
    }

    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, ReadErr> {
        let raw_ips: Vec<IpAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![ip]
        } else if let Some(custom) = &self.resolver {
            tokio::time::timeout(MINER_READ_TIMEOUT, custom(host, port))
                .await
                .map_err(|_| ReadErr::Timeout)?
                .map_err(|_| ReadErr::Other)?
        } else {
            tokio::time::timeout(MINER_READ_TIMEOUT, tokio::net::lookup_host((host, port)))
                .await
                .map_err(|_| ReadErr::Timeout)?
                .map_err(|_| ReadErr::Other)?
                .map(|s| s.ip())
                .collect()
        };
        if raw_ips.is_empty() {
            return Err(known("unreachable"));
        }
        if !raw_ips.iter().all(|ip| miner_addr_allowed(*ip)) {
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

    /// Go `AxeOSGet` (`read.go:93-123`).
    async fn axeos_get(&self, ip: IpAddr, port: u16) -> Result<Map<String, Value>, ReadErr> {
        let exchange = async {
            let url = format!("http://{}/api/system/info", netloc(&ip.to_string(), port));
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
                let room = (MAX_MINER_REPLY_BYTES + 1).saturating_sub(body.len());
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if body.len() > MAX_MINER_REPLY_BYTES {
                    return Err(known("too large"));
                }
            }
            decode_object(&body).ok_or_else(|| known("not JSON"))
        };
        tokio::time::timeout(MINER_READ_TIMEOUT, exchange)
            .await
            .map_err(|_| ReadErr::Timeout)?
    }

    /// Go `readAddress` (`read.go:177-202`).
    async fn read_address(
        &self,
        target: &MinerTarget,
        ip: IpAddr,
    ) -> Result<Map<String, Value>, ReadErr> {
        if target.protocol == "axeos" {
            return Ok(parse_axeos(&self.axeos_get(ip, target.port).await?));
        }
        let summary = cgminer_exchange(ip, target.port, "summary").await?;
        // The pool is optional: a miner whose pools answer fails still has a reading.
        let pools = cgminer_exchange(ip, target.port, "pools").await.ok();
        Ok(parse_cgminer(&summary, pools.as_ref()))
    }

    /// Go `readAddresses` (`read.go:236-259`).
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

    /// Go `readTarget` (`read.go:209-234`): the address that answered and the raw row.
    async fn read_target(
        &self,
        target: &MinerTarget,
        cancel: CancellationToken,
    ) -> (Option<IpAddr>, Map<String, Value>) {
        let mut row = Map::new();
        row.insert("target".into(), Value::from(target.url.clone()));
        row.insert("protocol".into(), Value::from(target.protocol.clone()));
        let result = tokio::select! {
            _ = cancel.cancelled() => Err(ReadErr::Timeout),
            res = tokio::time::timeout(self.budget, self.read_addresses(target)) => {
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
}

/// Go `CGMinerExchange` (`read.go:132-175`): one command, the answer ending at its
/// first NUL or when the miner closes the connection.
async fn cgminer_exchange(
    ip: IpAddr,
    port: u16,
    command: &str,
) -> Result<Map<String, Value>, ReadErr> {
    let request: &[u8] = match command {
        "summary" => br#"{"command":"summary"}"#,
        "pools" => br#"{"command":"pools"}"#,
        _ => return Err(ReadErr::Other),
    };
    let exchange = async {
        let mut stream = TcpStream::connect(SocketAddr::new(ip, port))
            .await
            .map_err(|_| ReadErr::Other)?;
        stream
            .write_all(request)
            .await
            .map_err(|_| ReadErr::Other)?;
        let mut body = Vec::with_capacity(8192);
        let mut chunk = [0u8; 8192];
        loop {
            let want = chunk.len().min(MAX_MINER_REPLY_BYTES + 1 - body.len());
            let n = stream
                .read(&mut chunk[..want])
                .await
                .map_err(|_| ReadErr::Other)?;
            if let Some(pos) = chunk[..n].iter().position(|&b| b == 0) {
                body.extend_from_slice(&chunk[..pos]);
                break;
            }
            body.extend_from_slice(&chunk[..n]);
            if body.len() > MAX_MINER_REPLY_BYTES {
                return Err(known("too large"));
            }
            if n == 0 {
                break;
            }
        }
        decode_object(&body).ok_or_else(|| known("not JSON"))
    };
    tokio::time::timeout(MINER_READ_TIMEOUT, exchange)
        .await
        .map_err(|_| ReadErr::Timeout)?
}

/// Go `Reader.ReadAll` (`read.go:261-303`): every target at once. A name and its literal
/// address can name one miner: only the first good reading of an address is kept.
fn read_all_rows(
    rows: Vec<(Option<IpAddr>, Map<String, Value>)>,
    targets: &[MinerTarget],
) -> MinerSnapshot {
    let mut seen = HashSet::new();
    let mut devices = Vec::new();
    for ((ip, raw), target) in rows.into_iter().zip(targets) {
        let Some(row) = sanitize_row(&raw) else {
            continue;
        };
        if row.ok && !seen.insert((target.protocol.clone(), ip, target.port)) {
            continue;
        }
        devices.push(row);
    }
    MinerSnapshot {
        read_at: Some(py_iso(Utc::now())),
        errors: Vec::new(),
        devices,
    }
}

impl MinerProbe for NetworkMinerProbe {
    fn read_all<'a>(
        &'a self,
        targets: &'a [MinerTarget],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot> {
        Box::pin(async move {
            let mut set = tokio::task::JoinSet::new();
            for (i, target) in targets.iter().enumerate() {
                let probe = self.clone();
                let target = target.clone();
                let cancel = cancel.clone();
                set.spawn(async move { (i, probe.read_target(&target, cancel).await) });
            }
            let mut rows: BTreeMap<usize, (Option<IpAddr>, Map<String, Value>)> = BTreeMap::new();
            while let Some(res) = set.join_next().await {
                if let Ok((i, row)) = res {
                    rows.insert(i, row);
                }
            }
            let rows = (0..targets.len())
                .map(|i| rows.remove(&i).unwrap_or_default())
                .collect();
            read_all_rows(rows, targets)
        })
    }
}
