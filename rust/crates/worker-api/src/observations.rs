//! Replay catalog declarations against synthetic observations. See observations.md.
use crate::Fixture;
use axum::{Extension, Json, Router, http::StatusCode, routing::get};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write,
    sync::{Arc, Mutex},
};

pub fn routes() -> Router {
    Router::new()
        .route(
            "/api/payout-addresses",
            get(|Extension(Fixture(f)): Extension<Fixture>| async move {
                project(&f["observations"], "addresses", addresses)
            }),
        )
        .route(
            "/api/node-earnings",
            get(|Extension(Fixture(f)): Extension<Fixture>| async move {
                project(&f["observations"], "nodes", nodes)
            }),
        )
        .route(
            "/api/health-probes",
            get(health).layer(Extension(Arc::new(Mutex::new(Resume::default())))),
        )
}

type Reply = (StatusCode, Json<Value>);

fn project(f: &Value, key: &str, read: impl FnOnce(&Value) -> Vec<Value>) -> Reply {
    let rows = if !f["catalog"].is_array() {
        vec![]
    } else if let Some(message) = f["runtime_error"].as_str() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": message})),
        );
    } else {
        read(f)
    };
    (StatusCode::OK, Json(json!({(key): rows})))
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// The declared command, when it is a non-empty list of strings.
pub fn command(spec: &Value) -> Option<&[Value]> {
    let args = items(&spec["command"]);
    (!args.is_empty() && args.iter().all(Value::is_string)).then_some(args)
}

fn instance(copy: &Value) -> u64 {
    let id = &copy["instance"];
    id.as_u64()
        .or_else(|| id.as_str()?.trim().parse().ok())
        .unwrap_or(1)
        .max(1)
}

fn running<'a>(f: &'a Value, slug: &str) -> Vec<&'a Value> {
    if !f["listings"][slug]["failure"].is_null() {
        return vec![];
    }
    let mut copies: Vec<_> = items(&f["copies"])
        .iter()
        .filter(|c| {
            c["slug"] == slug
                && c["status"] == "running"
                && c["managed"] != false
                && c["proxied"] != true
        })
        .collect();
    copies.sort_by_key(|c| instance(c));
    copies
}

fn elapsed(read: &Value) -> u64 {
    read["elapsed_ms"].as_u64().unwrap_or(0)
}

fn output(read: &Value) -> Result<Option<&str>, &'static str> {
    if read["failure"] == "timeout" || elapsed(read) > 10_000 {
        Err("timed out")
    } else if !read["failure"].is_null() || !read.is_object() {
        Err("read failed")
    } else if read.get("exit_code").is_some_and(|code| code != 0) {
        Ok(None)
    } else {
        Ok(Some(read["output"].as_str().unwrap_or("")))
    }
}

fn capture_regex(raw: &Value) -> Option<Regex> {
    let pattern = Regex::new(raw.as_str()?).ok()?;
    (pattern.captures_len() >= 2).then_some(pattern)
}

/// Group 1 of the first match of `pattern` in `text`.
pub fn capture<'a>(pattern: &Regex, text: &'a str) -> Option<&'a str> {
    Some(pattern.captures(text)?.get(1)?.as_str())
}

fn amount(value: &str) -> Option<f64> {
    let n: f64 = value.trim().parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

fn total(pattern: &Regex, text: &str) -> Option<f64> {
    let mut matches = pattern.captures_iter(text).peekable();
    matches.peek()?;
    let sum = matches.try_fold(0.0, |sum, m| Some(sum + amount(m.get(1)?.as_str())?))?;
    sum.is_finite().then_some(sum)
}

/// A well-formed `collector.node_read` declaration (`app/node_read.py:readers`).
pub struct NodeReader {
    node: Regex,
    balance: Regex,
    lifetime: Regex,
    sums: Option<(Regex, Regex)>,
}

impl NodeReader {
    pub fn from_spec(spec: &Value) -> Option<Self> {
        command(spec)?;
        let single = |key: &str| capture_regex(&spec[key]).filter(|p| p.captures_len() == 2);
        Some(Self {
            node: capture_regex(&spec["node"])?,
            balance: capture_regex(&spec["balance"])?,
            lifetime: capture_regex(&spec["lifetime"])?,
            sums: single("settled_net").zip(single("settled_fees")),
        })
    }

    /// Fill `row` with the node's figures (`app/node_read.py:extract`); `None` when any is missing.
    pub fn figures(&self, text: &str, row: &mut Value) -> Option<()> {
        let node = capture(&self.node, text)?;
        let balance = amount(capture(&self.balance, text)?)?;
        let lifetime = amount(capture(&self.lifetime, text)?)?;
        if lifetime < balance {
            return None;
        }
        row["node"] = json!(node);
        row["balance"] = json!(balance);
        row["lifetime"] = json!(lifetime);
        if let Some((net, fees)) = &self.sums
            && let Some((net, fees)) = total(net, text).zip(total(fees, text))
        {
            row["settled_net"] = json!(net);
            row["settled_fees"] = json!(fees);
        }
        Some(())
    }
}

fn nodes(f: &Value) -> Vec<Value> {
    let readers: BTreeMap<_, _> = items(&f["catalog"])
        .iter()
        .filter_map(|s| {
            Some((
                s["slug"].as_str()?,
                NodeReader::from_spec(&s["collector"]["node_read"])?,
            ))
        })
        .collect();
    let mut rows = vec![];
    for (slug, reader) in readers {
        for copy in running(f, slug) {
            let mut row = json!({"slug": slug, "instance": instance(copy)});
            let result = output(&copy["node_read"]).and_then(|text| {
                text.and_then(|text| reader.figures(text, &mut row))
                    .ok_or("no figures in the node's answer")
            });
            if let Err(error) = result {
                row["error"] = json!(error);
            }
            rows.push(row);
        }
    }
    rows
}

/// The compiled pattern of a well-formed `payout.address_read` declaration.
pub fn address_pattern(spec: &Value) -> Option<Regex> {
    command(spec)?;
    let pattern = spec["pattern"].as_str()?;
    // The Anyone declaration ends in a negative lookahead. Consuming the
    // delimiter is equivalent for a single search returning only group 1.
    let pattern = match pattern.strip_suffix("(?![0-9a-fA-F])") {
        Some(start) => format!("{start}(?:[^0-9a-fA-F]|$)"),
        None => pattern.to_owned(),
    };
    Regex::new(&pattern).ok().filter(|p| p.captures_len() > 1)
}

fn addresses(f: &Value) -> Vec<Value> {
    let mut commands = BTreeMap::new();
    let mut files = BTreeMap::new();
    for service in items(&f["catalog"]) {
        let Some(slug) = service["slug"].as_str() else {
            continue;
        };
        if let Some(pattern) = address_pattern(&service["payout"]["address_read"]) {
            commands.insert(slug, pattern);
        }
        if let Some(file) = FileReader::from_service(service) {
            files.insert(slug, file);
        }
    }
    let mut rows = vec![];
    for (slug, pattern) in &commands {
        for copy in running(f, slug) {
            let mut row = json!({"slug": slug, "instance": instance(copy), "address": null});
            match output(&copy["address_read"]) {
                Ok(text) => row["address"] = json!(text.and_then(|text| capture(pattern, text))),
                Err(error) => row["error"] = json!(error),
            }
            rows.push(row);
        }
    }
    for (slug, reader) in files {
        if commands.contains_key(slug) {
            continue;
        }
        for copy in running(f, slug) {
            let file = &copy["address_file"];
            let mut row = json!({"slug": slug, "instance": instance(copy), "address": null});
            if file["failure"] == "timeout" || elapsed(file) > 10_000 {
                row["error"] = json!("timed out");
            } else if let Some(address) = reader.extract(file) {
                row["address"] = json!(address);
            } else {
                row["error"] = json!("unreadable");
            }
            rows.push(row);
        }
    }
    rows
}

/// A well-formed `payout.address_file` declaration (`app/payout_read.py:file_readers`).
pub struct FileReader<'a> {
    field: &'a str,
    chain: String,
}

// Normalize POSIX components only. No path is opened.
fn components(path: &str) -> Option<Vec<&str>> {
    if !path.starts_with('/') || path.contains('\0') || path.split('/').any(|p| p == "..") {
        return None;
    }
    Some(
        path.split('/')
            .filter(|p| !matches!(*p, "" | "."))
            .collect(),
    )
}

impl<'a> FileReader<'a> {
    pub fn from_service(service: &'a Value) -> Option<Self> {
        let payout = &service["payout"];
        let spec = &payout["address_file"];
        let field = spec["field"].as_str()?;
        let path = components(spec["path"].as_str()?)?;
        let chain = payout["chain"].as_str()?.to_ascii_lowercase();
        if spec.as_object()?.len() != 3
            || spec["format"] != "json"
            || field.trim().is_empty()
            || field.split('.').any(str::is_empty)
            || !matches!(
                chain.as_str(),
                "ethereum" | "ethereum-classic" | "polygon" | "solana" | "bitcoin" | "kaspa"
            )
        {
            return None;
        }
        items(&service["docker"]["critical_volumes"])
            .iter()
            .filter_map(|v| components(v["target"].as_str()?))
            .any(|prefix| prefix.len() < path.len() && path.starts_with(&prefix))
            .then_some(Self { field, chain })
    }

    /// The validated address in one keyfile read (`app/payout_read.py:_read_one_file`).
    pub fn extract(&self, file: &Value) -> Option<String> {
        let raw = file["payload"].as_str()?;
        if !file["failure"].is_null()
            || file["archive_bytes"].as_u64()? > 16_384
            || file["members"] != 1
            || file["kind"] != "file"
            || raw.len() > 8_192
            || file["member_bytes"]
                .as_u64()
                .is_some_and(|size| size > 8_192)
        {
            return None;
        }
        let parsed: Value = serde_json::from_str(raw).ok()?;
        let value = parsed
            .get(self.field)
            .or_else(|| {
                self.field
                    .split('.')
                    .try_fold(&parsed, |v, part| v.get(part))
            })?
            .as_str()?
            .trim();
        valid_address(&self.chain, value).then(|| value.to_owned())
    }
}

const BASE58: &str = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

fn valid_address(chain: &str, text: &str) -> bool {
    match chain {
        "ethereum" | "ethereum-classic" | "polygon" => {
            text.len() == 42
                && text
                    .strip_prefix("0x")
                    .is_some_and(|s| s.bytes().all(|c| c.is_ascii_hexdigit()))
        }
        "solana" => (32..=44).contains(&text.len()) && text.chars().all(|c| BASE58.contains(c)),
        "bitcoin" => bitcoin_base58(text) || base32_checksum(text, false).is_some(),
        "kaspa" => base32_checksum(text, true).is_some(),
        _ => false,
    }
}

fn bitcoin_base58(text: &str) -> bool {
    if text.len() > 35 {
        return false;
    }
    let mut decoded = [0u8; 25];
    for ch in text.chars() {
        let Some(mut carry) = BASE58.find(ch) else {
            return false;
        };
        for byte in decoded.iter_mut().rev() {
            carry += usize::from(*byte) * 58;
            *byte = carry as u8;
            carry >>= 8;
        }
        if carry != 0 {
            return false;
        }
    }
    matches!(decoded[0], 0 | 5)
        && decoded.iter().take_while(|&&b| b == 0).count()
            == text.bytes().take_while(|&b| b == b'1').count()
        && Sha256::digest(Sha256::digest(&decoded[..21]))[..4] == decoded[21..]
}

fn packed_len(groups: &[u8]) -> Option<usize> {
    let bits = groups.len() * 5;
    let pad = bits % 8;
    (pad < 5 && *groups.last()? & ((1u8 << pad) - 1) == 0).then_some(bits / 8)
}

fn base32_checksum(text: &str, kaspa: bool) -> Option<()> {
    if text.len() > 90
        || (!kaspa && text != text.to_ascii_lowercase() && text != text.to_ascii_uppercase())
    {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let payload = if kaspa {
        text.strip_prefix("kaspa:")?
    } else {
        lower.strip_prefix("bc1")?
    };
    let values: Vec<u8> = payload
        .chars()
        .map(|ch| "qpzry9x8gf2tvdw0s3jn54khce6mua7l".find(ch).map(|n| n as u8))
        .collect::<Option<_>>()?;
    let (prefix, generators, shift, expected): (&[u8], [u64; 5], u32, u64) = if kaspa {
        if !matches!(values.len(), 61 | 63) {
            return None;
        }
        let version = (values[0] << 3) | (values[1] >> 2);
        let size = match version {
            0 | 8 => 33,
            1 => 34,
            _ => return None,
        };
        if packed_len(&values[..values.len() - 8])? != size {
            return None;
        }
        (
            &[11, 1, 19, 16, 1, 0],
            [
                0x98F2BC8E61,
                0x79B76D99E2,
                0xF33E5FB3C4,
                0xAE2EABE2A8,
                0x1E4F43E470,
            ],
            35,
            1,
        )
    } else {
        if values.len() < 8 || values[0] > 16 {
            return None;
        }
        let size = packed_len(&values[1..values.len() - 6])?;
        if !(2..=40).contains(&size) || (values[0] == 0 && !matches!(size, 20 | 32)) {
            return None;
        }
        (
            &[3, 3, 0, 2, 3],
            [0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3],
            25,
            if values[0] == 0 { 1 } else { 0x2BC830A3 },
        )
    };
    let mut checksum = 1u64;
    for &value in prefix.iter().chain(&values) {
        let top = checksum >> shift;
        checksum = ((checksum & ((1 << shift) - 1)) << 5) ^ u64::from(value);
        for (bit, generator) in generators.iter().enumerate() {
            if top & (1 << bit) != 0 {
                checksum ^= *generator;
            }
        }
    }
    (checksum == expected).then_some(())
}

/// Where the next health-probe batch starts (`app/health_probe.py:_resume*`).
#[derive(Default)]
pub struct Resume {
    pub service: Option<String>,
    pub copies: BTreeMap<String, usize>,
}

async fn health(
    Extension(Fixture(f)): Extension<Fixture>,
    Extension(cursor): Extension<Arc<Mutex<Resume>>>,
) -> Reply {
    project(&f["observations"], "probes", |f| {
        let mut resume = cursor.lock().unwrap_or_else(|e| e.into_inner());
        probes(f, &mut resume)
    })
}

struct Check {
    pattern: Regex,
    items: Option<Regex>,
    answered: Option<Regex>,
    min: usize,
}

impl Check {
    fn parse(check: &Value) -> Option<Self> {
        let pattern =
            |field: &str| Regex::new(check[field].as_str().filter(|s| !s.is_empty())?).ok();
        let optional = |field: &str| {
            if check[field].is_null() {
                Some(None)
            } else {
                pattern(field).map(Some)
            }
        };
        let min = match check.get("min_matches") {
            None => 1,
            Some(n) => usize::try_from(n.as_u64()?).ok()?,
        };
        if min == 0 || check["means"].as_str()?.trim().is_empty() {
            return None;
        }
        Some(Self {
            min,
            pattern: pattern("pattern")?,
            items: optional("items")?,
            answered: optional("answered")?,
        })
    }

    fn holds(&self, text: &str) -> bool {
        let Some(items) = &self.items else {
            return self.pattern.find_iter(text).take(self.min).count() == self.min;
        };
        let mut n = 0;
        for item in items.find_iter(text) {
            if !self.pattern.is_match(item.as_str()) {
                return false;
            }
            n += 1;
        }
        n >= self.min
    }
}

// Python's float repr: the shortest round-trip digits, fixed notation for a
// decimal point at -4 < point <= 16, otherwise an exponent with a sign and at
// least two digits (1e-07, 1e+16).
struct PythonFloats;

impl serde_json::ser::Formatter for PythonFloats {
    fn write_f64<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        value: f64,
    ) -> std::io::Result<()> {
        let shortest = format!("{value:e}");
        let (mantissa, exponent) = shortest.split_once('e').expect("LowerExp has an exponent");
        let (sign, mantissa) = mantissa
            .strip_prefix('-')
            .map_or(("", mantissa), |rest| ("-", rest));
        let digits = mantissa.replace('.', "");
        let point = exponent.parse::<i32>().expect("LowerExp exponent") + 1;
        let text = if point <= -4 || point > 16 {
            let (first, rest) = digits.split_at(1);
            let rest = if rest.is_empty() {
                String::new()
            } else {
                format!(".{rest}")
            };
            let exponent = point - 1;
            let mark = if exponent < 0 { '-' } else { '+' };
            format!("{sign}{first}{rest}e{mark}{:02}", exponent.abs())
        } else if point <= 0 {
            format!(
                "{sign}0.{}{digits}",
                "0".repeat(point.unsigned_abs() as usize)
            )
        } else if (point as usize) < digits.len() {
            let (whole, fraction) = digits.split_at(point as usize);
            format!("{sign}{whole}.{fraction}")
        } else {
            format!(
                "{sign}{digits}{}.0",
                "0".repeat(point as usize - digits.len())
            )
        };
        writer.write_all(text.as_bytes())
    }
}

// Python json.dumps(..., sort_keys=True, separators=(",", ":")) escapes
// non-ASCII as UTF-16, including surrogate pairs for supplementary characters.
fn fingerprint(spec: &Value) -> String {
    let mut sorted = spec.clone();
    sorted.sort_all_objects();
    let mut compact = Vec::new();
    serde::Serialize::serialize(
        &sorted,
        &mut serde_json::Serializer::with_formatter(&mut compact, PythonFloats),
    )
    .expect("a JSON value serializes");
    let mut encoded = String::new();
    for unit in String::from_utf8(compact)
        .expect("serde_json writes UTF-8")
        .encode_utf16()
    {
        if unit < 127 {
            encoded.push(unit as u8 as char);
        } else {
            write!(encoded, "\\u{unit:04x}").unwrap();
        }
    }
    format!("{:x}", Sha256::digest(encoded.as_bytes()))[..16].to_owned()
}

/// A well-formed `docker.health_probe` declaration (`app/health_probe.py:probes`).
pub struct Probe {
    pub definition: String,
    checks: Vec<Check>,
}

impl Probe {
    pub fn from_spec(spec: &Value) -> Option<Self> {
        let cmd = command(spec)?;
        let seconds = cmd.get(1)?.as_str()?;
        let checks = items(&spec["checks"]);
        if cmd.len() < 3
            || cmd[0] != "timeout"
            || !seconds.bytes().all(|b| b.is_ascii_digit())
            || !(1..15).contains(&seconds.parse::<u64>().ok()?)
            || checks.is_empty()
        {
            return None;
        }
        Some(Self {
            definition: fingerprint(spec),
            checks: checks.iter().map(Check::parse).collect::<Option<_>>()?,
        })
    }

    /// Judge one read (`app/health_probe.py:_read_one` and `_read_error`).
    pub fn judge(&self, read: &Value, row: &mut Value) -> Result<(), &'static str> {
        match read["failure"].as_str() {
            Some("proxy") if read["policy_stale"] == true => {
                return Err(concat!(
                    "the Docker socket proxy refused the read because its policy is older than this ",
                    "worker; update it as the worker's status page shows"
                ));
            }
            Some("proxy") => return Err("the Docker socket proxy refused the read"),
            Some(_) => return Err("read failed"),
            None if !read.is_object() => return Err("read failed"),
            None => {}
        }
        let text = read["output"].as_str().unwrap_or("");
        let failed = read.get("exit_code").is_some_and(|code| code != 0);
        let mut hits = vec![];
        let mut unread = vec![];
        for (i, check) in self.checks.iter().enumerate() {
            if check
                .answered
                .as_ref()
                .map_or(failed, |marker| !marker.is_match(text))
            {
                unread.push(i);
            } else if check.holds(text) {
                hits.push(i);
            }
        }
        if unread.len() == self.checks.len() {
            return Err("the node did not answer");
        }
        row["hits"] = json!(hits);
        row["unread"] = json!(unread);
        Ok(())
    }
}

// Simulate the worker's monotonic deadlines without sleeping or starting tasks.
fn timed_out(observation: &Value, budget: &mut u64) -> bool {
    let left = (*budget).min(15_000);
    let timeout = observation["failure"] == "timeout" || elapsed(observation) > left;
    *budget -= if timeout { left } else { elapsed(observation) };
    timeout
}

fn probes(f: &Value, resume: &mut Resume) -> Vec<Value> {
    let declared: BTreeMap<_, _> = items(&f["catalog"])
        .iter()
        .filter_map(|s| {
            Some((
                s["slug"].as_str()?,
                Probe::from_spec(&s["docker"]["health_probe"])?,
            ))
        })
        .collect();
    let mut declared: Vec<_> = declared.into_iter().collect();
    if let Some(first) = resume.service.take()
        && let Some(index) = declared.iter().position(|(slug, _)| *slug == first)
    {
        declared.rotate_left(index);
    }
    let mut budget = 40_000;
    let mut rows = vec![];
    for (n, (slug, probe)) in declared.iter().enumerate() {
        let slug = *slug;
        let listing = &f["listings"][slug];
        if budget == 0 || listing["busy"] == true {
            resume.service.get_or_insert_with(|| slug.to_owned());
            break;
        }
        if timed_out(listing, &mut budget) {
            resume
                .service
                .get_or_insert_with(|| declared[(n + 1) % declared.len()].0.to_owned());
            break;
        }
        let copies = running(f, slug);
        if copies.is_empty() {
            continue;
        }
        let base = rows.len();
        rows.extend(copies.iter().map(|copy| {
            json!({
                "slug": slug, "instance": instance(copy), "definition": probe.definition
            })
        }));
        let start = resume.copies.remove(slug).unwrap_or(0) % copies.len();
        for i in (start..copies.len()).chain(0..start) {
            let row = &mut rows[base + i];
            let read = &copies[i]["health_probe"];
            if budget == 0 || read["busy"] == true {
                row["error"] = if budget == 0 {
                    json!("not reached in time")
                } else {
                    json!("busy with earlier reads")
                };
                resume.copies.entry(slug.to_owned()).or_insert(i);
                resume.service.get_or_insert_with(|| slug.to_owned());
            } else if timed_out(read, &mut budget) {
                row["error"] = json!("timed out");
            } else if let Err(error) = probe.judge(read, row) {
                row["error"] = json!(error);
            }
        }
    }
    rows
}

#[cfg(test)]
mod fingerprint_tests {
    use super::*;

    #[test]
    fn fingerprint_matches_python_3x_non_ascii_and_floats() {
        let spec = json!({
            "command": ["timeout", "5", "curl", "http://127.0.0.1:8080"],
            "checks": [{
                "pattern": "caf\u{00e9}",
                "means": "Caf\u{00e9} node \u{1f600} failed at 1.0",
                "min_matches": 1
            }],
            "threshold": 1.0,
            "tiny": 1e-5,
            "huge": 1e16,
            "frac": 0.25
        });
        assert_eq!(fingerprint(&spec), "84acedb7934f914d");
    }
}
